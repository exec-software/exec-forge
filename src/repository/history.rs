// Copyright (C) MMVIII - MMXXVI Execute Software.  All rights reserved.
//! Graph traversal, branch lifecycle and reachability-based maintenance.
use super::*;
use crate::diff::Diff;
use std::collections::VecDeque;
use std::time::Duration;

#[derive(Debug, Serialize)]
/// Results of checking all local references and stored objects.
pub struct Verification {
    /// Number of distinct typed objects reachable from refs and staging.
    pub reachable: usize,
    /// Stored objects not referenced by any root.
    pub unreachable: usize,
    /// Physical objects actually removed, after retention checks.
    pub removed: usize,
}

impl Repository {
    /// First-parent history, including original stored IDs.
    pub fn history(&self, limit: usize, graph: bool) -> Result<Vec<(ObjectId, Commit)>> {
        let mut result = Vec::new();
        let mut visited = BTreeSet::new();
        let mut queue = VecDeque::from_iter(self.head_id()?);
        while result.len() < limit {
            let Some(id) = queue.pop_front() else { break };
            if !visited.insert(id.clone()) {
                continue;
            }
            let commit = Commit::load(&self.storage, &id)?;
            queue.extend(
                commit
                    .parents
                    .iter()
                    .take(if graph { usize::MAX } else { 1 })
                    .cloned(),
            );
            result.push((id, commit));
        }
        Ok(result)
    }

    /// Traditional first-parent commit list.
    pub fn log(&self, limit: usize) -> Result<Vec<Commit>> {
        Ok(self
            .history(limit, false)?
            .into_iter()
            .map(|(_, c)| c)
            .collect())
    }

    fn ancestors(&self, start: &ObjectId) -> Result<BTreeMap<ObjectId, Vec<ObjectId>>> {
        let mut graph = BTreeMap::new();
        let mut stack = vec![start.clone()];
        while let Some(id) = stack.pop() {
            if graph.contains_key(&id) {
                continue;
            }
            let commit = Commit::load(&self.storage, &id)?;
            stack.extend(commit.parents.iter().cloned());
            graph.insert(id, commit.parents);
        }
        Ok(graph)
    }

    // A common commit is a best base exactly when it is not the parent of
    // another common commit. Refuse criss-cross histories needing a virtual base.
    pub(super) fn merge_base(&self, a: &ObjectId, b: &ObjectId) -> Result<ObjectId> {
        let ours = self.ancestors(a)?;
        let theirs = self.ancestors(b)?;
        let mut bases: BTreeSet<_> = ours
            .keys()
            .filter(|id| theirs.contains_key(*id))
            .cloned()
            .collect();
        for (id, parents) in &ours {
            if theirs.contains_key(id) {
                for parent in parents {
                    bases.remove(parent);
                }
            }
        }
        ensure!(!bases.is_empty(), "unrelated histories");
        ensure!(
            bases.len() == 1,
            "multiple merge bases require manual reconciliation"
        );
        bases.pop_first().context("missing merge base")
    }

    /// Create a branch at the current revision without switching to it.
    pub fn branch_create(&self, name: &str) -> Result<()> {
        let _lock = self.lock()?;
        let id = self.resolve("HEAD")?;
        self.set_branch(name, &id, false)
    }

    /// Delete a non-current branch only if its tip is merged.
    pub fn branch_delete(&self, name: &str) -> Result<()> {
        let _lock = self.lock()?;
        ensure!(
            name != self.current_branch()?,
            "cannot delete the current branch"
        );
        let target = self.branch_id(name)?.context("branch not found")?;
        ensure!(
            self.ancestors(&self.resolve("HEAD")?)?
                .contains_key(&target),
            "branch is not merged"
        );
        let path = self.branch_path(name, false)?;
        fs::remove_file(&path)?;
        let root = self.exec_dir.join("refs/heads");
        let mut parent = path.parent().context("invalid branch")?;
        while parent != root && fs::read_dir(parent)?.next().is_none() {
            fs::remove_dir(parent)?;
            parent = parent.parent().context("invalid namespace")?;
        }
        sync_dir(parent)
    }

    /// List all branch names, including nested namespaces, in stable order.
    pub fn branch_list(&self) -> Result<Vec<String>> {
        let root = self.exec_dir.join("refs/heads");
        if inspect(&root)?.is_none() {
            return Ok(vec![]);
        }
        let mut names = Vec::new();
        for entry in walkdir::WalkDir::new(&root).follow_links(false) {
            let entry = entry?;
            if entry.file_type().is_dir() {
                continue;
            }
            ensure!(entry.file_type().is_file(), "invalid branch metadata");
            let name = entry
                .path()
                .strip_prefix(&root)?
                .to_str()
                .context("invalid branch name")?;
            #[cfg(windows)]
            let name = &name.replace('\\', "/");
            validate_ref_name(name)?;
            names.push(name.to_owned());
        }
        names.sort();
        Ok(names)
    }

    /// Show typed content and a first-parent diff for commits.
    pub fn show(&self, id: &ObjectId) -> Result<String> {
        match self.storage.verify(id)? {
            ObjectType::Blob => {
                let blob = Blob::load(&self.storage, id)?;
                if !blob.data.contains(&0) {
                    if let Ok(text) = std::str::from_utf8(&blob.data) {
                        return Ok(text.to_owned());
                    }
                }
                Ok(format!(
                    "[binary blob {id}, {} bytes, {}]",
                    blob.size, blob.mime_type
                ))
            }
            ObjectType::Tree => Ok(serde_yaml::to_string(&Tree::load(&self.storage, id)?)?),
            ObjectType::Commit => {
                let c = Commit::load(&self.storage, id)?;
                let before = if let Some(parent) = c.parents.first() {
                    Tree::load(&self.storage, &Commit::load(&self.storage, parent)?.tree)?
                } else {
                    Tree::new()
                };
                let changes =
                    Diff::compute(&before, &Tree::load(&self.storage, &c.tree)?, &self.storage)?;
                Ok(format!(
                    "commit {id}\ntree {}\nauthor {} <{}>\n\n{}\n\n{changes}",
                    c.tree, c.author.name, c.author.email, c.message
                ))
            }
        }
    }

    /// Compare two complete commit trees.
    pub fn diff(&self, a: &ObjectId, b: &ObjectId) -> Result<Diff> {
        let tree = |id| Tree::load(&self.storage, &Commit::load(&self.storage, id)?.tree);
        Diff::compute(&tree(a)?, &tree(b)?, &self.storage)
    }

    fn reachable(&self) -> Result<BTreeSet<ObjectId>> {
        let mut todo = vec![];
        // Refuse unsupported namespaces rather than treating their contents as garbage.
        for item in fs::read_dir(self.exec_dir.join("refs"))? {
            let item = item?;
            match item.file_name().to_str() {
                Some("HEAD" | "heads") => (),
                Some("tags")
                    if item.file_type()?.is_dir()
                        && fs::read_dir(item.path())?.next().is_none() => {}
                _ => bail!("unrecognized reference namespace, cannot establish reachability"),
            }
        }
        let branches = self.branch_list()?;
        ensure!(
            branches.is_empty() || branches.contains(&self.current_branch()?),
            "current branch reference is missing"
        );
        for branch in branches {
            todo.push((
                self.branch_id(&branch)?.context("missing branch")?,
                ObjectType::Commit,
            ));
        }
        for name in self.tags.list()? {
            let kind = self
                .tags
                .get_annotated(&name)?
                .map_or(ObjectType::Commit, |t| t.target_type);
            todo.push((self.tags.get(&name)?, kind));
        }
        if let Some(index) = self.index()? {
            todo.push((index.tree, ObjectType::Tree));
            if let Some(merge) = index.merge {
                todo.push((merge.other, ObjectType::Commit));
            }
        }
        let mut seen = BTreeMap::new();
        while let Some((id, kind)) = todo.pop() {
            if let Some(known) = seen.get(&id) {
                ensure!(*known == kind, "wrong object type at {id}");
                continue;
            }
            match kind {
                ObjectType::Commit => {
                    let c = Commit::load(&self.storage, &id)?;
                    todo.push((c.tree, ObjectType::Tree));
                    todo.extend(c.parents.into_iter().map(|p| (p, ObjectType::Commit)));
                }
                ObjectType::Tree => {
                    let tree = Tree::load(&self.storage, &id)?;
                    todo.extend(
                        tree.entries
                            .into_values()
                            .map(|e| (e.object_id, e.object_type)),
                    );
                }
                ObjectType::Blob => {
                    Blob::load(&self.storage, &id)?;
                }
            }
            seen.insert(id, kind);
        }
        Ok(seen.into_keys().collect())
    }

    /// Verify every object. Removing unreachable data requires an explicit retention duration.
    pub fn verify(&self, prune: Option<Duration>) -> Result<Verification> {
        let _lock = self.lock()?;
        let live = self.reachable()?;
        if live.is_empty() && inspect(&self.exec_dir.join("objects"))?.is_none() {
            return Ok(Verification {
                reachable: 0,
                unreachable: 0,
                removed: 0,
            });
        }
        let all = self.storage.list()?;
        let mut unreachable = 0;
        for id in all.iter().filter(|id| !live.contains(id)) {
            match self.storage.verify(id)? {
                ObjectType::Blob => {
                    Blob::load(&self.storage, id)?;
                }
                ObjectType::Tree => {
                    Tree::load(&self.storage, id)?;
                }
                ObjectType::Commit => {
                    Commit::load(&self.storage, id)?;
                }
            }
            unreachable += 1;
        }
        ensure!(all.len() == live.len() + unreachable, "missing objects");
        let reachable = live.len();
        let removed = if let Some(age) = prune {
            ensure!(
                reachable > 0 || all.is_empty(),
                "no live refs or index, refusing to discard the entire store"
            );
            self.storage
                .gc_older_than(&live.into_iter().collect::<Vec<_>>(), age)?
        } else {
            0
        };
        Ok(Verification {
            reachable,
            unreachable,
            removed,
        })
    }
}
