// Copyright (C) MMVIII - MMXXVI Execute Software.  All rights reserved.
//! Exercise the real repository API with a fresh home and worktree per scenario.
use anyhow::{ensure, Result};
use exec_forge::{
    object::ObjectId,
    repository::{MergeOutcome, Repository},
};
use std::{collections::BTreeSet, env, fs, process::Command};
use tempfile::tempdir;

// HOME is process-global. Run each case under a private home instead of changing
// the environment of other tests, or reading a developer's real configuration.
fn isolated(name: &str, scenario: impl FnOnce(&Repository) -> Result<()>) -> Result<()> {
    const CASE: &str = "FORGE_ISOLATED_BRANCH_CASE";
    if env::var(CASE).as_deref() == Ok(name) {
        let project = tempdir()?;
        let repo = Repository::init(project.path())?;
        return scenario(&repo);
    }
    let home = tempdir()?;
    let run = Command::new(env::current_exe()?)
        .args(["--exact", name, "--nocapture"])
        .env_clear()
        .env(CASE, name)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("TMPDIR", home.path())
        .current_dir(home.path())
        .output()?;
    let stdout = String::from_utf8_lossy(&run.stdout);
    ensure!(
        run.status.success() && stdout.contains("1 passed"),
        "{stdout}{}",
        String::from_utf8_lossy(&run.stderr)
    );
    Ok(())
}

macro_rules! scenario {
    ($name:ident, |$repo:ident| $body:block) => {
        #[test]
        fn $name() -> Result<()> {
            isolated(stringify!($name), |$repo| $body)
        }
    };
}

fn record(repo: &Repository, path: &str, contents: &[u8], message: &str) -> Result<ObjectId> {
    let dest = repo.root().join(path);
    fs::create_dir_all(dest.parent().unwrap())?;
    fs::write(dest, contents)?;
    repo.add(&[path])?;
    repo.commit(message, None, None)
}

scenario!(branch_lifecycle_preserves_work_and_fast_forwards, |repo| {
    assert_eq!(repo.current_branch()?, "main");
    assert_eq!(repo.head_id()?, None);
    assert!(repo.branch_create("topic").is_err());
    let base = record(repo, "dir/file", b"base", "root")?;
    assert!(Repository::init(repo.root()).is_err());
    assert_eq!(repo.head_id()?, Some(base.clone()));
    let topic = "feature/one";
    repo.branch_create(topic)?;
    assert!(repo.branch_create(topic).is_err());
    assert_eq!(repo.branch_list()?, [topic, "main"]);
    assert_eq!(repo.current_branch()?, "main");
    assert!(repo.branch_delete("main").is_err());

    let file = repo.root().join("dir/file");
    fs::write(&file, "uncommitted")?;
    assert!(repo.checkout(topic).is_err());
    repo.add(&["dir"])?;
    assert!(repo.checkout(topic).is_err());
    assert_eq!(fs::read(&file)?, b"uncommitted");
    repo.unstage_all()?;
    fs::write(&file, "base")?;
    repo.checkout(topic)?;
    fs::remove_file(&file)?;
    repo.add(&["dir"])?;
    let tip = record(repo, "next/deep/new", b"topic", "replace file")?;
    assert!(repo.branch_delete(topic).is_err());
    repo.checkout("main")?;
    assert_eq!(repo.head_id()?, Some(base.clone()));
    assert!(repo.branch_delete(topic).is_err());
    assert_eq!(fs::read(&file)?, b"base");
    let incoming = repo.root().join("next/deep/new");
    assert!(!incoming.exists());

    fs::create_dir_all(incoming.parent().unwrap())?;
    fs::write(&incoming, b"untracked")?;
    assert!(repo.checkout(topic).is_err());
    assert!(repo.integrate(topic).is_err());
    assert_eq!(repo.head_id()?, Some(base));
    assert_eq!(fs::read(&file)?, b"base");
    assert_eq!(fs::read(&incoming)?, b"untracked");
    fs::remove_file(&incoming)?;
    assert!(
        matches!(repo.integrate(topic)?, MergeOutcome::FastForward { revision } if revision == tip)
    );
    assert!(
        matches!(repo.integrate(topic)?, MergeOutcome::UpToDate { revision } if revision == tip)
    );
    assert_eq!(repo.current_branch()?, "main");
    assert_eq!(repo.head_id()?, Some(tip));
    assert!(!file.exists());
    assert_eq!(fs::read(incoming)?, b"topic");
    assert!(repo.status()?.is_clean());
    repo.branch_delete(topic)?;
    assert_eq!(repo.branch_list()?, ["main"]);
    Ok(())
});

scenario!(repeated_merge_follows_second_parent_ancestry, |repo| {
    let base = record(repo, "doc", b"start\n2\n3\n4\nend\n", "base")?;
    repo.branch_create("side")?;
    let ours = record(repo, "doc", b"first\n2\n3\n4\nend\n", "edit top")?;
    repo.checkout("side")?;
    let theirs = record(repo, "doc", b"start\n2\n3\n4\nlast\n", "edit bottom")?;
    repo.checkout("main")?;
    let MergeOutcome::Merged { revision: first } = repo.integrate("side")? else {
        panic!("independent edits must merge");
    };
    assert_eq!(repo.head()?.parents, [ours.clone(), theirs.clone()]);
    assert_eq!(
        fs::read(repo.root().join("doc"))?,
        b"first\n2\n3\n4\nlast\n"
    );
    assert!(
        matches!(repo.integrate("side")?, MergeOutcome::UpToDate { revision } if revision == first)
    );

    // Editing the same line again would cause a spurious conflict if the
    // algorithm used the root instead of the already-merged side tip.
    repo.checkout("side")?;
    let next = record(repo, "doc", b"start\n2\n3\n4\nfinal\n", "edit bottom again")?;
    repo.checkout("main")?;
    let MergeOutcome::Merged { revision: second } = repo.integrate("side")? else {
        panic!("expected second successful merge");
    };
    assert_eq!(repo.head()?.parents, [first.clone(), next.clone()]);
    assert_eq!(
        fs::read(repo.root().join("doc"))?,
        b"first\n2\n3\n4\nfinal\n"
    );
    let graph: Vec<_> = repo
        .history(100, true)?
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(graph.len(), 6);
    assert_eq!(
        graph.into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([
            base.clone(),
            ours.clone(),
            theirs,
            first.clone(),
            next,
            second.clone()
        ])
    );
    let linear: Vec<_> = repo
        .history(100, false)?
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(linear, [second, first, ours, base]);
    repo.branch_delete("side")?;
    assert!(repo.status()?.is_clean());
    Ok(())
});

scenario!(
    text_conflict_survives_reopen_abort_and_explicit_resolution,
    |repo| {
        record(repo, "doc", b"base\n", "base")?;
        repo.branch_create("side")?;
        let ours = record(repo, "doc", b"our edit\n", "ours")?;
        repo.checkout("side")?;
        record(repo, "doc", b"their edit\n", "theirs")?;
        let other = record(repo, "side-only", b"incoming\n", "new sibling")?;
        repo.checkout("main")?;
        let doc = repo.root().join("doc");
        let incoming = repo.root().join("side-only");
        let expected = BTreeSet::from(["doc".to_owned()]);
        assert!(
            matches!(repo.integrate("side")?, MergeOutcome::Conflicts { paths } if paths == expected)
        );
        let repo = Repository::open(repo.root())?;
        assert_eq!(repo.head_id()?, Some(ours.clone()));
        let status = repo.status()?;
        assert!(status.merging);
        assert_eq!(status.conflicts, expected);
        let markers = fs::read_to_string(&doc)?;
        for text in ["<<<<<<<", "our edit", "=======", "their edit", ">>>>>>>"] {
            assert!(markers.contains(text), "{markers:?}");
        }
        assert!(repo.commit("premature", None, None).is_err());
        assert!(repo.add(&["doc"]).is_err());
        assert!(repo.checkout("side").is_err());
        assert!(repo.unstage_all().is_err());
        assert_eq!(fs::read(&incoming)?, b"incoming\n");
        repo.abort_merge()?;
        assert_eq!(fs::read(&doc)?, b"our edit\n");
        assert!(!incoming.exists());
        assert_eq!(repo.head_id()?, Some(ours.clone()));
        assert!(repo.status()?.is_clean());
        assert!(repo.abort_merge().is_err());

        assert!(matches!(
            repo.integrate("side")?,
            MergeOutcome::Conflicts { .. }
        ));
        fs::write(&doc, "chosen\n")?;
        assert!(repo.abort_merge().is_err());
        assert_eq!(fs::read(&doc)?, b"chosen\n");
        repo.add(&["doc"])?;
        let status = repo.status()?;
        assert!(status.merging && status.conflicts.is_empty());
        repo.commit("resolved", None, None)?;
        assert_eq!(repo.head()?.parents, [ours, other]);
        assert_eq!(fs::read(&doc)?, b"chosen\n");
        assert_eq!(fs::read(incoming)?, b"incoming\n");
        assert!(repo.status()?.is_clean());
        Ok(())
    }
);

scenario!(
    binary_conflict_keeps_our_bytes_until_explicitly_resolved,
    |repo| {
        let path = "media/image";
        record(repo, path, b"\0base", "base")?;
        repo.branch_create("side")?;
        let ours = record(repo, path, b"\0ours\xff", "ours")?;
        repo.checkout("side")?;
        let other = record(repo, path, b"\0theirs\xff", "theirs")?;
        repo.checkout("main")?;
        assert!(
            matches!(repo.integrate("side")?, MergeOutcome::Conflicts { paths }
        if paths == BTreeSet::from([path.to_owned()]))
        );
        assert_eq!(fs::read(repo.root().join(path))?, b"\0ours\xff");
        assert_eq!(repo.head_id()?, Some(ours.clone()));
        assert!(!repo.status()?.is_clean());
        assert!(repo.commit("premature", None, None).is_err());
        // Choosing ours explicitly is meaningful even if the tree is unchanged.
        repo.add(&[path])?;
        let status = repo.status()?;
        assert!(status.conflicts.is_empty() && status.staged.is_empty() && status.merging);
        repo.commit("keep local image", None, None)?;
        assert_eq!(repo.head()?.parents, [ours, other]);
        assert_eq!(fs::read(repo.root().join(path))?, b"\0ours\xff");
        assert!(repo.status()?.is_clean());
        Ok(())
    }
);
