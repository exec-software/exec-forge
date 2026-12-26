// Copyright (C) MMVIII - MMXXVI Execute Software.  All rights reserved.
//! Safe tree transitions. Prepare and verify the destination before publishing
//! a reference. An interrupted operation leaves a recoverable local journal.

use super::staging::validate_files;
use super::*;

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
/// A conflicted merge does not advance the branch.
pub enum MergeOutcome {
    /// No incoming changes.
    UpToDate { revision: ObjectId },
    /// Advanced to an existing descendant.
    FastForward { revision: ObjectId },
    /// New two-parent revision.
    Merged { revision: ObjectId },
    /// Resolve these paths, add them and commit, or abort the merge.
    Conflicts { paths: BTreeSet<String> },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    branch: String,
    head: Option<ObjectId>,
    index: Option<ObjectId>,
    before: ObjectId,
    after: ObjectId,
}

fn changed(a: &Files, b: &Files) -> BTreeSet<String> {
    a.keys()
        .chain(b.keys())
        .filter(|p| a.get(*p) != b.get(*p))
        .cloned()
        .collect()
}

fn output_file(root: &Path, name: &str, bytes: &[u8], mode: u32, replace: bool) -> Result<()> {
    validate_path(name)?;
    let mut dir = root.to_owned();
    let mut parts = name.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            return atomic(&dir.join(part), bytes, replace, Some(mode));
        }
        dir.push(part);
        safe_dir(&dir, true)?;
    }
    bail!("invalid worktree path")
}

impl Repository {
    fn require_clean(&self, files: &Files) -> Result<()> {
        ensure!(
            self.index()?.is_none(),
            "finish or unstage pending changes first"
        );
        for (path, entry) in files {
            ensure!(
                self.working_entry(path, false, false)?.as_ref() == Some(entry),
                "working changes would be lost: {path:?}"
            );
        }
        Ok(())
    }

    // Only paths that are in the plan may be overwritten or removed. Never
    // recursively delete directories, even ignored ones.
    fn preflight(&self, old: &Files, new: &Files, recovering: bool) -> Result<()> {
        validate_files(old)?;
        validate_files(new)?;
        for name in changed(old, new) {
            let current = self.working_entry(&name, false, false)?;
            let before = old.get(&name);
            let after = new.get(&name);
            ensure!(
                current.as_ref() == before || (recovering && current.as_ref() == after),
                "local or untracked content would be overwritten: {name:?}"
            );
            if let Some(entry) = after {
                Blob::load(&self.storage, &entry.id)?;
                for (n, _) in name.match_indices('/') {
                    let ancestor = &name[..n];
                    if self.work_meta(ancestor)?.is_some_and(|m| m.is_file()) {
                        ensure!(
                            old.contains_key(ancestor),
                            "untracked file blocks directory: {ancestor:?}"
                        );
                    }
                }
                if self.work_meta(&name)?.is_some_and(|m| m.is_dir()) {
                    let prefix = format!("{name}/");
                    ensure!(
                        old.keys().any(|p| p.starts_with(&prefix)),
                        "untracked directory blocks file: {name:?}"
                    );
                    for item in walkdir::WalkDir::new(self.root.join(&name)).min_depth(1) {
                        let item = item?;
                        let rel = item
                            .path()
                            .strip_prefix(&self.root)?
                            .to_str()
                            .context("invalid path")?;
                        if item.file_type().is_dir() {
                            let prefix = format!("{rel}/");
                            ensure!(
                                old.keys().any(|p| p.starts_with(&prefix)),
                                "untracked directory: {rel:?}"
                            );
                        } else {
                            ensure!(
                                item.file_type().is_file() && old.contains_key(rel),
                                "untracked file at {rel:?}"
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn apply_files(&self, old: &Files, new: &Files, recovering: bool) -> Result<()> {
        let delta = changed(old, new);
        for name in delta.iter().filter(|p| !new.contains_key(*p)) {
            let actual = self.working_entry(name, false, false)?;
            if recovering && actual.is_none() {
                continue;
            }
            ensure!(
                actual.as_ref() == old.get(name),
                "working file changed during checkout"
            );
            let path = self.root.join(name);
            fs::remove_file(&path)?;
            let mut dir = path.parent().context("invalid file path")?;
            sync_dir(dir)?;
            while dir != self.root && fs::read_dir(dir)?.next().is_none() {
                fs::remove_dir(dir)?;
                dir = dir.parent().context("invalid directory")?;
                sync_dir(dir)?;
            }
        }
        for name in delta.iter().filter(|p| new.contains_key(*p)) {
            let actual = self.working_entry(name, false, false)?;
            if recovering && actual.as_ref() == new.get(name) {
                continue;
            }
            ensure!(
                actual.as_ref() == old.get(name),
                "working file changed during checkout"
            );
            let entry = &new[name];
            let blob = Blob::load(&self.storage, &entry.id)?;
            output_file(&self.root, name, &blob.data, entry.mode, actual.is_some())?;
        }
        Ok(())
    }

    fn index_digest(&self) -> Result<Option<ObjectId>> {
        Ok(self
            .metadata(INDEX)?
            .map(|bytes| Storage::hash_data(&bytes)))
    }

    fn transition(
        &self,
        old: &Files,
        new: &Files,
        finish: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.preflight(old, new, false)?;
        let journal = Journal {
            branch: self.current_branch()?,
            head: self.head_id()?,
            index: self.index_digest()?,
            before: self.store_tree(old)?,
            after: self.store_tree(new)?,
        };
        self.verify_tree(&journal.before)?;
        self.verify_tree(&journal.after)?;
        self.write_meta(JOURNAL, &serde_json::to_vec(&journal)?)?;
        if let Err(e) = self.apply_files(old, new, false).and_then(|_| finish()) {
            self.recover_locked()
                .context("transition interrupted, inspect worktree and run recover")?;
            return Err(e);
        }
        self.clear_meta(JOURNAL)
    }

    fn recover_locked(&self) -> Result<()> {
        let raw = self
            .metadata(JOURNAL)?
            .context("no interrupted operation")?;
        let journal: Journal = serde_json::from_slice(&raw)?;
        let before = self.flatten(&journal.before)?;
        let after = self.flatten(&journal.after)?;
        let same = self.current_branch()? == journal.branch
            && self.head_id()? == journal.head
            && self.index_digest()? == journal.index;
        if same {
            // Unpublished transition: roll back only files still matching one of
            // the two verified states. A manual edit requires human review.
            self.preflight(&after, &before, true)?;
            self.apply_files(&after, &before, true)?;
        } else {
            let published = match self.index()? {
                Some(idx) => self.flatten(&idx.tree)?,
                None => self.head_files()?,
            };
            ensure!(
                published == after,
                "metadata changed outside the interrupted operation"
            );
            for path in changed(&before, &after) {
                ensure!(
                    self.working_entry(&path, false, false)?.as_ref() == after.get(&path),
                    "unexpected edit during recovery: {path:?}"
                );
            }
        }
        self.clear_meta(JOURNAL)
    }

    /// Roll back a partial worktree update or finish cleanup after publication.
    pub fn recover(&self) -> Result<()> {
        let _lock = self.acquire()?;
        self.recover_locked()
    }

    /// Export a verified commit to a new directory, without requiring a live worktree.
    pub fn export(&self, revision: &str, dest: &Path) -> Result<()> {
        let _lock = self.lock()?;
        ensure!(
            inspect(dest)?.is_none(),
            "export destination already exists"
        );
        let parent = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .canonicalize()?;
        ensure!(
            !parent.starts_with(&self.exec_dir),
            "cannot export inside repository metadata"
        );
        let pending = tempfile::Builder::new()
            .prefix(".forge-export-")
            .tempdir_in(&parent)?;
        let id = self.resolve(revision)?;
        let files = self.flatten(&Commit::load(&self.storage, &id)?.tree)?;
        for (name, entry) in files {
            let blob = Blob::load(&self.storage, &entry.id)?;
            output_file(pending.path(), &name, &blob.data, entry.mode, false)?;
        }
        ensure!(
            inspect(dest)?.is_none(),
            "destination appeared during export"
        );
        publish_directory(pending.path(), dest)?;
        sync_dir(&parent)
    }

    /// Switch branches only when tracked files match and no local data would be lost.
    pub fn checkout(&self, name: &str) -> Result<()> {
        let _lock = self.lock()?;
        let id = self.branch_id(name)?.context("branch not found")?;
        let old = self.head_files()?;
        self.require_clean(&old)?;
        let new = self.flatten(&Commit::load(&self.storage, &id)?.tree)?;
        self.transition(&old, &new, || {
            self.write_meta("refs/HEAD", format!("ref: heads/{name}\n").as_bytes())
        })
    }

    fn merge_file(&self, base: &Entry, ours: &Entry, theirs: &Entry) -> Result<(Entry, bool)> {
        let mode = if ours.mode == base.mode {
            theirs.mode
        } else {
            ours.mode
        };
        let mut result = Entry {
            mode,
            id: ours.id.clone(),
        };
        if ours.id == base.id {
            result.id = theirs.id.clone();
        } else if theirs.id != base.id && ours.id != theirs.id {
            let load = |e: &Entry| Blob::load(&self.storage, &e.id).map(|blob| blob.data);
            let (b, a, t) = (load(base)?, load(ours)?, load(theirs)?);
            // Binary and large content require an explicit side selection.
            if [&b, &a, &t].iter().any(|s| {
                s.len() > 2 * 1024 * 1024 || s.contains(&0) || std::str::from_utf8(s).is_err()
            }) {
                return Ok((ours.clone(), true));
            }
            let (bytes, conflict) = match diffy::merge_bytes(&b, &a, &t) {
                Ok(v) => (v, false),
                Err(v) => (v, true),
            };
            result.id = Blob::new(bytes).store(&self.storage)?;
            return Ok((result, conflict));
        }
        Ok((result, false))
    }

    /// Three-way merge from a verified graph base. Preserve our bytes on binary conflicts.
    pub fn integrate(&self, branch: &str) -> Result<MergeOutcome> {
        let _lock = self.lock()?;
        let current = self.current_branch()?;
        let a = self.resolve("HEAD")?;
        let b = self.branch_id(branch)?.context("branch not found")?;
        let ours = self.head_files()?;
        self.require_clean(&ours)?;
        let base = self.merge_base(&a, &b)?;
        if base == b {
            return Ok(MergeOutcome::UpToDate { revision: a });
        }
        let theirs = self.flatten(&Commit::load(&self.storage, &b)?.tree)?;
        if base == a {
            self.transition(&ours, &theirs, || self.set_branch(&current, &b, true))?;
            return Ok(MergeOutcome::FastForward { revision: b });
        }
        let original = self.flatten(&Commit::load(&self.storage, &base)?.tree)?;
        let mut merged = Files::new();
        let mut conflicts = BTreeSet::new();
        for path in original
            .keys()
            .chain(ours.keys())
            .chain(theirs.keys())
            .collect::<BTreeSet<_>>()
        {
            let (old, left, right) = (original.get(path), ours.get(path), theirs.get(path));
            let chosen = if left == right || right == old {
                left.cloned()
            } else if left == old {
                right.cloned()
            } else if let (Some(common), Some(one), Some(two)) = (old, left, right) {
                let (file, conflict) = self.merge_file(common, one, two)?;
                if conflict {
                    conflicts.insert(path.clone());
                }
                Some(file)
            } else {
                conflicts.insert(path.clone());
                left.cloned()
            };
            if let Some(entry) = chosen {
                merged.insert(path.clone(), entry);
            }
        }
        let tree = self.store_tree(&merged)?;
        if !conflicts.is_empty() {
            let index = Index {
                version: 2,
                base: Some(a),
                tree,
                merge: Some(Merge {
                    other: b,
                    conflicts: conflicts.clone(),
                }),
            };
            self.transition(&ours, &merged, || self.save_index(&index))?;
            return Ok(MergeOutcome::Conflicts { paths: conflicts });
        }
        let person = self.person(None, None);
        let id = Commit::new(
            tree,
            vec![a, b],
            person.clone(),
            person,
            format!("Merge branch '{branch}'"),
            None,
        )
        .store(&self.storage)?;
        self.transition(&ours, &merged, || self.set_branch(&current, &id, true))?;
        Ok(MergeOutcome::Merged { revision: id })
    }

    /// API compatibility for callers that only need the final revision.
    pub fn merge(&self, branch: &str) -> Result<ObjectId> {
        match self.integrate(branch)? {
            MergeOutcome::Conflicts { .. } => bail!("merge has unresolved paths"),
            MergeOutcome::Merged { revision }
            | MergeOutcome::UpToDate { revision }
            | MergeOutcome::FastForward { revision } => Ok(revision),
        }
    }

    /// Discard recorded merge resolutions. Preserve any subsequent working edits.
    pub fn abort_merge(&self) -> Result<()> {
        let _lock = self.lock()?;
        let index = self
            .index()?
            .filter(|i| i.merge.is_some())
            .context("no pending merge")?;
        let old = self.flatten(&index.tree)?;
        let target = self.head_files()?;
        self.transition(&old, &target, || self.clear_meta(INDEX))
    }
}
