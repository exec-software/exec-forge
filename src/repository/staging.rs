// Copyright (C) MMVIII - MMXXVI Execute Software.  All rights reserved.
//! The index pins immutable file contents and Unix executable modes.
use super::*;
use crate::storage::MAX_BLOB_BYTES;
use ignore::WalkBuilder;

/// Paths are sorted, root-relative and may appear in both index and working changes.
#[derive(Default, Debug, Serialize)]
pub struct Status {
    /// All changes staged relative to HEAD.
    pub staged: BTreeSet<String>,
    /// Staged paths classified as additions, modifications or deletions.
    pub staged_kinds: BTreeMap<String, char>,
    /// Tracked files edited after staging.
    pub modified: BTreeSet<String>,
    /// Tracked files missing from the worktree.
    pub deleted: BTreeSet<String>,
    /// Untracked files visible under the ignore policy.
    pub untracked: BTreeSet<String>,
    /// Paths still requiring a merge decision.
    pub conflicts: BTreeSet<String>,
    /// True even after the last conflict was resolved, until commit or abort.
    pub merging: bool,
}

impl Status {
    /// True only for a clean index, worktree and merge state.
    pub fn is_clean(&self) -> bool {
        !self.merging
            && self.staged.is_empty()
            && self.modified.is_empty()
            && self.deleted.is_empty()
            && self.untracked.is_empty()
    }
}

pub(super) fn validate_files(files: &Files) -> Result<()> {
    ensure!(files.len() <= MAX_ENTRIES, "too many files");
    for (name, entry) in files {
        validate_path(name)?;
        entry.id.validate()?;
        ensure!(
            matches!(entry.mode, 0o100644 | 0o100755),
            "invalid blob mode"
        );
        for (offset, _) in name.match_indices('/') {
            ensure!(
                !files.contains_key(&name[..offset]),
                "file/directory conflict at {}",
                &name[..offset]
            );
        }
    }
    Ok(())
}

impl Repository {
    pub(super) fn flatten(&self, root: &ObjectId) -> Result<Files> {
        let mut files = Files::new();
        let mut queue = vec![(String::new(), root.clone())];
        let mut count = 0;
        while let Some((prefix, id)) = queue.pop() {
            let tree = Tree::load(&self.storage, &id)?;
            count += tree.entries.len();
            ensure!(count <= MAX_ENTRIES, "tree expansion exceeds limit");
            for (name, item) in tree.entries {
                let path = format!("{prefix}{name}");
                validate_path(&path)?;
                match item.object_type {
                    ObjectType::Tree => queue.push((format!("{path}/"), item.object_id)),
                    ObjectType::Blob => {
                        files.insert(
                            path,
                            Entry {
                                id: item.object_id,
                                mode: item.mode,
                            },
                        );
                    }
                    ObjectType::Commit => bail!("unexpected commit in tree"),
                }
            }
        }
        validate_files(&files)?;
        Ok(files)
    }

    pub(super) fn head_files(&self) -> Result<Files> {
        match self.head_id()? {
            None => Ok(Files::new()),
            Some(id) => self.flatten(&Commit::load(&self.storage, &id)?.tree),
        }
    }

    pub(super) fn verify_tree(&self, root: &ObjectId) -> Result<()> {
        let mut verified = BTreeSet::new();
        for entry in self.flatten(root)?.into_values() {
            if verified.insert(entry.id.clone()) {
                Blob::load(&self.storage, &entry.id)?;
            }
        }
        Ok(())
    }

    // Each directory is encoded once, after every child has been finalized.
    pub(super) fn store_tree(&self, files: &Files) -> Result<ObjectId> {
        validate_files(files)?;
        let mut dirs = BTreeMap::<String, Tree>::new();
        dirs.insert(String::new(), Tree::new());
        for (name, entry) in files {
            let (parent, base) = name.rsplit_once('/').unwrap_or(("", name));
            dirs.entry(parent.into()).or_default().add(
                base,
                entry.id.clone(),
                ObjectType::Blob,
                entry.mode,
            );
        }
        while let Some((dir, tree)) = dirs.pop_last() {
            let id = tree.store(&self.storage)?;
            if dir.is_empty() {
                return Ok(id);
            }
            let (parent, name) = dir.rsplit_once('/').unwrap_or(("", &dir));
            dirs.entry(parent.into())
                .or_default()
                .add(name, id, ObjectType::Tree, 0o040000);
        }
        bail!("no root tree")
    }

    // Never dereference a worktree link, including one in a parent component.
    pub(super) fn work_meta(&self, name: &str) -> Result<Option<fs::Metadata>> {
        validate_path(name)?;
        let mut path = self.root.clone();
        let mut parts = name.split('/').peekable();
        while let Some(part) = parts.next() {
            path.push(part);
            let Some(info) = inspect(&path)? else {
                return Ok(None);
            };
            ensure!(
                info.is_dir() || info.is_file(),
                "unsupported link or special file: {name:?}"
            );
            if parts.peek().is_none() {
                return Ok(Some(info));
            }
            if !info.is_dir() {
                return Ok(None);
            }
        }
        Ok(None)
    }

    pub(super) fn working_entry(
        &self,
        name: &str,
        store: bool,
        resolving: bool,
    ) -> Result<Option<Entry>> {
        if !self.work_meta(name)?.is_some_and(|info| info.is_file()) {
            return Ok(None);
        }
        let (data, info) = read_regular(&self.root.join(name), MAX_BLOB_BYTES)?;
        if let (true, Ok(text)) = (resolving, std::str::from_utf8(&data)) {
            ensure!(
                !text
                    .lines()
                    .any(|line| line.starts_with("<<<<<<< ") || line.starts_with(">>>>>>> ")),
                "remove conflict markers before staging {name:?}"
            );
        }
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt;
            info.permissions().mode() & 0o111 != 0
        };
        #[cfg(not(unix))]
        let executable = false;
        let mode = if executable { 0o100755 } else { 0o100644 };
        let blob = Blob::new(data);
        let id = if store {
            blob.store(&self.storage)?
        } else {
            blob.hash()
        };
        Ok(Some(Entry { id, mode }))
    }

    fn inventory(&self, snapshot: bool) -> Result<BTreeSet<String>> {
        let mut builder = WalkBuilder::new(&self.root);
        builder
            .standard_filters(false)
            .follow_links(false)
            .filter_entry(|entry| {
                entry.depth() == 0
                    || !(entry.file_name().eq_ignore_ascii_case(".exec")
                        || entry.file_name().eq_ignore_ascii_case(".git"))
            });
        if !snapshot {
            builder
                .require_git(false)
                .git_ignore(true)
                .add_custom_ignore_filename(".forgeignore");
        }
        let mut found = BTreeSet::new();
        for item in builder.build() {
            let entry = item?;
            if let Some(e) = entry.error() {
                bail!("could not apply ignore rules: {e}");
            }
            if entry.file_type().is_some_and(|kind| kind.is_dir()) {
                continue;
            }
            let relative = entry.path().strip_prefix(&self.root)?;
            let name = relative.to_str().context("non-UTF-8 worktree path")?;
            #[cfg(windows)]
            let name = &name.replace('\\', "/");
            validate_path(name)?;
            found.insert(name.to_owned());
            ensure!(found.len() <= MAX_ENTRIES, "too many working files");
        }
        Ok(found)
    }

    /// Compare actual contents and modes against both the index and HEAD.
    pub fn status(&self) -> Result<Status> {
        let _lock = self.lock()?;
        let head = self.head_files()?;
        let idx = self.index()?;
        let files = match &idx {
            Some(i) => self.flatten(&i.tree)?,
            None => head.clone(),
        };
        let mut status = Status::default();
        if let Some(merge) = idx.and_then(|i| i.merge) {
            status.merging = true;
            status.conflicts = merge.conflicts;
        }
        for path in head.keys().chain(files.keys()) {
            let (before, after) = (head.get(path), files.get(path));
            if before != after {
                status.staged.insert(path.clone());
                status.staged_kinds.insert(
                    path.clone(),
                    if before.is_none() {
                        'A'
                    } else if after.is_none() {
                        'D'
                    } else {
                        'M'
                    },
                );
            }
        }
        for (name, staged) in &files {
            match self.working_entry(name, false, false)? {
                None => {
                    status.deleted.insert(name.clone());
                }
                Some(actual) if &actual != staged => {
                    status.modified.insert(name.clone());
                }
                _ => (),
            }
        }
        status.untracked = self
            .inventory(false)?
            .into_iter()
            .filter(|p| !files.contains_key(p))
            .collect();
        Ok(status)
    }

    /// Replace the entire index with the contents of an isolated export.
    /// This operation intentionally ignores ignore rules. Djinn supplies only audited files.
    pub fn snapshot(&self) -> Result<()> {
        let _lock = self.lock()?;
        ensure!(
            inspect(&self.root.join(".git"))?.is_none(),
            "snapshot requires an isolated export without Git metadata"
        );
        ensure!(
            self.index()?.is_none(),
            "snapshot cannot replace a pending index"
        );
        let mut files = Files::new();
        for name in self.inventory(true)? {
            let entry = self
                .working_entry(&name, true, false)?
                .context("snapshot file disappeared")?;
            files.insert(name, entry);
        }
        self.save_index(&Index {
            version: 2,
            base: self.head_id()?,
            tree: self.store_tree(&files)?,
            merge: None,
        })
    }

    /// Stage a path or subtree. Unselected paths keep their previous staged content.
    pub fn add(&self, paths: &[&str]) -> Result<()> {
        ensure!(!paths.is_empty(), "name files or use add --all");
        let _lock = self.lock()?;
        let idx = self.index()?;
        let mut files = match &idx {
            Some(i) => self.flatten(&i.tree)?,
            None => self.head_files()?,
        };
        let mut merge = idx.and_then(|i| i.merge);
        let visible = self.inventory(false)?;
        let mut selected = BTreeSet::new();
        for path in paths {
            let prefix = path.trim_end_matches('/');
            if prefix != "." {
                validate_path(prefix)?;
            }
            let under = |name: &&String| {
                prefix == "."
                    || name.as_str() == prefix
                    || name
                        .strip_prefix(prefix)
                        .is_some_and(|s| s.starts_with('/'))
            };
            let pending = merge.iter().flat_map(|m| m.conflicts.iter());
            let mut matching = visible
                .iter()
                .chain(files.keys())
                .chain(pending)
                .filter(under)
                .peekable();
            ensure!(
                matching.peek().is_some() || prefix == ".",
                "unknown or ignored path: {prefix:?}"
            );
            selected.extend(matching.cloned());
        }
        for name in selected {
            let conflict = merge.as_mut().is_some_and(|m| m.conflicts.remove(&name));
            if let Some(entry) = self.working_entry(&name, true, conflict)? {
                files.insert(name, entry);
            } else {
                files.remove(&name);
            }
        }
        let tree = self.store_tree(&files)?;
        let base = self.head_id()?;
        if merge.is_none()
            && match &base {
                Some(id) => Commit::load(&self.storage, id)?.tree == tree,
                None => files.is_empty(),
            }
        {
            return self.clear_meta(INDEX);
        }
        self.save_index(&Index {
            version: 2,
            base,
            tree,
            merge,
        })
    }

    /// Discard the staging area without removing working files.
    pub fn unstage_all(&self) -> Result<()> {
        let _lock = self.lock()?;
        if let Some(raw) = self.metadata(INDEX)? {
            if let Ok(index) = serde_json::from_slice::<Index>(&raw) {
                ensure!(
                    index.merge.is_none() || index.base != self.head_id()?,
                    "merge pending, use merge --abort"
                );
            }
        }
        self.clear_meta(INDEX)
    }
}
