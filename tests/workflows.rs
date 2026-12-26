// Copyright (C) MMVIII - MMXXVI Execute Software.  All rights reserved.
//! Black-box release checks. Every HOME, worktree, identity and payload is disposable.
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

struct Case {
    dir: TempDir,
    root: PathBuf,
}
impl Case {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("working copy");
        fs::create_dir(dir.path().join("home")).unwrap();
        let case = Self { dir, root };
        case.run_at(case.dir.path(), &["init", "working copy"], 0);
        case
    }
    fn run_at(&self, cwd: &Path, args: &[&str], expected: i32) -> String {
        let result = Command::new(env!("CARGO_BIN_EXE_exec-forge"))
            .args(args)
            .env_clear()
            .env("HOME", self.dir.path().join("home"))
            .current_dir(cwd)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&result.stdout);
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert_eq!(
            result.status.code(),
            Some(expected),
            "{args:?}: {stdout} {stderr}"
        );
        assert!(!stderr.contains("panicked"));
        if expected == 0 {
            stdout.into_owned()
        } else {
            stderr.into_owned()
        }
    }
    fn run(&self, args: &[&str]) -> String {
        self.run_at(&self.root, args, 0)
    }
    fn fail(&self, args: &[&str]) -> String {
        self.run_at(&self.root, args, 1)
    }
    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.run(args)).unwrap()
    }
    fn write(&self, name: &str, data: &[u8]) {
        let file = self.root.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, data).unwrap();
    }
    fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.root.join(name)).unwrap()
    }
    fn commit(&self) -> String {
        self.run(&["add", "--all"]);
        self.json(&["commit", "-m", "disposable revision", "--json"])["revision"]
            .as_str()
            .unwrap()
            .into()
    }
    fn tip(&self) -> String {
        self.json(&["status", "--json"])["revision"]
            .as_str()
            .unwrap()
            .into()
    }
}

#[test]
fn stage_pins_bytes_preserves_siblings_and_handles_last_deletion() {
    let t = Case::new();
    assert_eq!(t.run(&["status"]).trim(), "working tree clean");
    t.write("src/nested/file.txt", b"initial");
    t.write("sibling.bin", &[0, 255, 128, 1]);
    let old = t.commit();
    t.fail(&["init"]);
    t.write("src/nested/file.txt", b"staged");
    t.run_at(&t.root.join("src"), &["add", "nested"], 0);
    t.write("src/nested/file.txt", b"edited after staging");
    let status = t.json(&["status", "--json"]);
    assert_eq!(status["staged_kinds"]["src/nested/file.txt"], "M");
    assert_eq!(status["modified"][0], "src/nested/file.txt");
    t.run(&["commit", "-m", "partial"]);
    t.run(&["export", "../restored"]);
    assert_eq!(t.read("../restored/src/nested/file.txt"), b"staged");
    assert_eq!(t.read("../restored/sibling.bin"), [0, 255, 128, 1]);
    assert_eq!(t.read("src/nested/file.txt"), b"edited after staging");
    t.fail(&["export", "../restored"]);
    t.fail(&["commit", "-m", "nothing staged"]);
    fs::remove_file(t.root.join("src/nested/file.txt")).unwrap();
    fs::remove_file(t.root.join("sibling.bin")).unwrap();
    assert_eq!(
        t.json(&["status", "--json"])["deleted"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    t.commit();
    t.run(&["export", "../empty"]);
    assert_eq!(fs::read_dir(t.root.join("../empty")).unwrap().count(), 0);
    t.run(&["export", "../original", "--revision", &old]);
    assert_eq!(t.read("../original/src/nested/file.txt"), b"initial");
    assert_eq!(t.run(&["status"]).trim(), "working tree clean");
}

#[test]
fn exclusions_and_invalid_operands_never_publish_a_partial_index() {
    let t = Case::new();
    t.write(".git/HEAD", b"fixture");
    t.write(".gitignore", b"/scratch/\n");
    t.write(".forgeignore", b"local.tmp\n");
    t.write("scratch/ignore", b"scratch");
    t.write("local.tmp", b"local");
    t.write(".visible", b"ordinary");
    t.write("nested/.git/config", b"fixture");
    t.write("-leaf", b"literal");
    t.run(&["add", "--", "-leaf"]);
    let old = t.read(".exec/index");
    for args in [
        &["add", ".visible", "not-here"][..],
        &["add", "../outside"],
        &["add", ".git/HEAD"],
        &["add", ".exec/refs/HEAD"],
        &["add", "scratch"],
        &["add", "--snapshot"],
    ] {
        t.fail(args);
        assert_eq!(t.read(".exec/index"), old);
    }
    t.commit();
    t.run(&["export", "../public"]);
    for path in [".git", "scratch", "local.tmp", ".exec", "nested/.git"] {
        assert!(!t.dir.path().join("public").join(path).exists());
    }
    assert_eq!(t.read("../public/.visible"), b"ordinary");
    t.write(".gitignore", b".visible\n");
    t.write(".visible", b"tracked");
    t.run(&["add", ".visible"]);
    assert_eq!(
        t.json(&["status", "--json"])["staged_kinds"][".visible"],
        "M"
    );
}

#[test]
fn config_tags_graph_and_gc_preserve_every_live_root() {
    let t = Case::new();
    t.run(&["config", "--global", "set", "user.name", "Global Example"]);
    t.run(&["config-set", "user.email", "person@example.invalid"]);
    assert_eq!(
        t.run(&["config", "get", "user.name"]).trim(),
        "Global Example"
    );
    assert!(!String::from_utf8(t.read(".exec/config.yaml"))
        .unwrap()
        .contains("Global Example"));
    t.write("data", b"base");
    let first = t.commit();
    t.run(&["branch-create", "topic/v1"]);
    t.run(&["checkout", "topic/v1"]);
    t.write("data", b"other");
    let topic = t.commit();
    t.run(&["tag", "stable/v1", "-m", "verified fixture"]);
    t.run(&["checkout", "main"]);
    t.write("data", b"other direction");
    t.commit();
    t.write("pending", b"version to collect");
    t.run(&["add", "pending"]);
    t.write("pending", b"staged version");
    t.run(&["add", "pending"]);
    let before = t.json(&["gc", "--json"]);
    assert!(before["unreachable"].as_u64().unwrap() >= 2);
    assert_eq!(before["removed"], 0);
    let retained = t.json(&["gc", "--prune", "--json"]);
    assert_eq!(retained["removed"], 0);
    let report = t.json(&["gc", "--prune", "--retain-days", "0", "--json"]);
    assert_eq!(report["removed"], before["unreachable"]);
    assert_eq!(t.json(&["fsck", "--json"])["unreachable"], 0);
    t.run(&["commit", "-m", "post-GC"]);
    t.run(&["export", "../saved", "--revision", "stable/v1"]);
    assert_eq!(t.read("../saved/data"), b"other");
    assert!(t.run(&["show", "stable/v1"]).contains(&topic));
    assert!(t.run(&["show", &first]).contains("Global Example"));
    let diff = t.run(&["diff", &first, "topic/v1"]);
    assert!(diff.contains("other"));
    t.fail(&["tag-create", "stable/v1", &first]);
    t.fail(&["tag", "bad", &"0".repeat(64)]);
    t.fail(&["config-set", "unknown", "x"]);
    t.fail(&["branch-create", "../outside"]);
    t.fail(&["show", "x"]);
    t.run(&["tag-delete", "stable/v1"]);
    assert_eq!(t.run(&["tag-list"]), "");
}

#[test]
fn empty_carried_store_and_legacy_index_are_handled_explicitly() {
    let t = Case::new();
    fs::remove_dir(t.root.join(".exec/objects")).unwrap();
    fs::remove_dir(t.root.join(".exec/refs/heads")).unwrap();
    fs::remove_dir(t.root.join(".exec/tags")).unwrap();
    assert_eq!(t.json(&["fsck", "--json"])["reachable"], 0);
    t.write("source", b"fixture");
    t.write(".exec/index", b"source\n");
    assert!(t.fail(&["commit", "-m", "refuse"]).contains("legacy"));
    assert!(!t.root.join(".exec/refs/heads/main").exists());
    t.run(&["unstage", "--all"]);
    t.commit();
    t.run(&["fsck"]);
}

#[test]
fn corrupt_history_refuses_gc_or_silent_history_truncation() {
    let t = Case::new();
    t.write("source", b"v1");
    let id = t.commit();
    t.write("source", b"v2");
    let second = t.commit();
    let old = format!(".exec/objects/{}/{id}", &id[..2]);
    let original = t.read(&old);
    t.write(&old, b"damaged");
    t.fail(&["log"]);
    t.fail(&["fsck"]);
    t.fail(&["gc", "--prune", "--retain-days", "0"]);
    t.write(&old, &original);
    assert_eq!(t.tip(), second);
    t.run(&["fsck"]);
    t.write(".exec/refs/HEAD", b"ref: heads/../../external\n");
    t.fail(&["status"]);
    t.fail(&["commit", "-m", "refuse"]);
}

#[cfg(unix)]
#[test]
fn mode_round_trip_and_links_are_never_followed() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let t = Case::new();
    t.write("nested/start", b"ordinary");
    let old = t.commit();
    fs::set_permissions(
        t.root.join("nested/start"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    assert_eq!(t.json(&["status", "--json"])["modified"][0], "nested/start");
    t.commit();
    t.run(&["export", "../new"]);
    t.run(&["export", "../old", "--revision", &old]);
    for (path, mode) in [
        ("../new/nested/start", 0o755),
        ("../old/nested/start", 0o644),
    ] {
        assert_eq!(
            t.root.join(path).metadata().unwrap().permissions().mode() & 0o777,
            mode
        );
    }
    let elsewhere = t.dir.path().join("outside");
    fs::create_dir(&elsewhere).unwrap();
    fs::write(elsewhere.join("private"), b"do not touch").unwrap();
    symlink(&elsewhere, t.root.join("linked")).unwrap();
    t.fail(&["add", "linked"]);
    t.fail(&["add", "linked/private"]);
    symlink(&elsewhere, t.root.join(".exec/refs/heads/divert")).unwrap();
    t.fail(&["branch-create", "divert/new"]);
    assert!(!elsewhere.join("new").exists());
    assert_eq!(
        fs::read(elsewhere.join("private")).unwrap(),
        b"do not touch"
    );
}

#[test]
fn interrupted_checkout_recovers_only_known_states() {
    let t = Case::new();
    t.write("a", b"first");
    t.write("b", b"first");
    let first = t.commit();
    t.run(&["branch", "other"]);
    t.run(&["checkout", "other"]);
    t.write("a", b"second");
    t.write("b", b"second");
    let second = t.commit();
    let log = t.json(&["log", "--json"]);
    let journal = serde_json::json!({"head":first,"branch":"main","index":null,
        "before":log["commits"][1]["commit"]["tree"],"after":log["commits"][0]["commit"]["tree"]});
    t.run(&["checkout", "main"]);
    // Simulate a stop after one file has been written, before HEAD moves.
    let record = ".exec/worktree-transaction";
    t.write(record, journal.to_string().as_bytes());
    t.write("a", b"second");
    t.fail(&["gc", "--prune", "--retain-days", "0"]);
    t.fail(&["checkout", "other"]);
    t.write("b", b"subsequent user edit");
    t.fail(&["recover"]);
    assert_eq!(t.read("b"), b"subsequent user edit");
    assert_eq!(t.read("a"), b"second");
    t.write("b", b"first");
    t.run(&["recover"]);
    assert_eq!(t.read("a"), b"first");
    assert_eq!(t.tip(), first);
    assert!(!t.root.join(record).exists());
    // A stop after publishing HEAD must retain the completed worktree.
    t.run(&["checkout", "other"]);
    t.write(record, journal.to_string().as_bytes());
    t.run(&["recover"]);
    assert_eq!(t.read("a"), b"second");
    assert_eq!(t.tip(), second);
}

#[test]
fn file_directory_transitions_protect_untracked_entries() {
    let t = Case::new();
    t.write("item", b"flat");
    t.commit();
    t.run(&["branch", "flat"]);
    fs::remove_file(t.root.join("item")).unwrap();
    t.write("item/child", b"nested");
    let nested = t.commit();
    t.write("item/extra", b"user file");
    t.fail(&["checkout", "flat"]);
    assert_eq!(t.read("item/extra"), b"user file");
    assert_eq!(t.tip(), nested);
    fs::remove_file(t.root.join("item/extra")).unwrap();
    t.run(&["checkout", "flat"]);
    assert_eq!(t.read("item"), b"flat");
    t.run(&["checkout", "main"]);
    assert_eq!(t.read("item/child"), b"nested");
}

#[test]
fn collection_retains_tag_only_history_and_refuses_unknown_refs() {
    let t = Case::new();
    t.write("a", b"base");
    t.commit();
    t.run(&["branch", "topic"]);
    t.run(&["checkout", "topic"]);
    t.write("a", b"tag only");
    let tag = t.commit();
    t.run(&["tag", "pinned", "-m", "tag only reference"]);
    t.run(&["checkout", "main"]);
    fs::remove_file(t.root.join(".exec/refs/heads/topic")).unwrap();
    t.write(".exec/refs/other/test", tag.as_bytes());
    t.fail(&["gc", "--prune", "--retain-days", "0"]);
    fs::remove_file(t.root.join(".exec/refs/other/test")).unwrap();
    fs::remove_dir(t.root.join(".exec/refs/other")).unwrap();
    t.run(&["gc", "--prune", "--retain-days", "0"]);
    assert!(t.run(&["show", "pinned"]).contains(&tag));
    t.run(&["tag", "-d", "pinned"]);
    let gc = t.json(&["gc", "--prune", "--retain-days", "0", "--json"]);
    assert_eq!(gc["removed"], 3);
    t.fail(&["show", &tag]);
    t.run(&["fsck"]);
}

#[test]
#[cfg(unix)]
fn concurrent_writer_blocks_publication_and_collection() {
    let t = Case::new();
    t.write("a", b"bytes");
    t.run(&["add", "a"]);
    let lock = fs::File::open(t.root.join(".exec")).unwrap();
    lock.lock().unwrap();
    t.fail(&["commit", "-m", "blocked"]);
    t.fail(&["gc", "--prune"]);
    drop(lock);
    t.run(&["commit", "-m", "serialized"]);
    t.run(&["fsck"]);
}
