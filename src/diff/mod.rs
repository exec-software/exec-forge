//! Compare committed trees, including binary files, directory transitions and mode changes.
//! Copyright (C) MMVIII - MMXXVI Execute Software. All rights reserved.

use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt;

use crate::object::{Blob, Object, ObjectId, ObjectType, Tree, TreeEntry};
use crate::storage::{Storage, MAX_BLOB_BYTES};

/// Keep the raw path in machine output. Terminal headers must be single-line
/// strings without tabs, cursor controls or escape sequences.
fn display_path(path: &str) -> Cow<'_, str> {
    if path.chars().any(char::is_control) {
        Cow::Owned(path.chars().flat_map(char::escape_debug).collect())
    } else {
        Cow::Borrowed(path)
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum FileChange {
    Added {
        path: String,
        blob_id: ObjectId,
        mode: u32,
        content: Option<String>,
    },
    Removed {
        path: String,
        blob_id: ObjectId,
        mode: u32,
        content: Option<String>,
    },
    Modified {
        path: String,
        old_blob_id: ObjectId,
        new_blob_id: ObjectId,
        old_mode: u32,
        new_mode: u32,
        diff: Option<String>,
    },
    Renamed {
        old_path: String,
        new_path: String,
        blob_id: ObjectId,
    },
}

impl fmt::Display for FileChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Added { path, .. } => write!(f, "A  {}", display_path(path)),
            Self::Removed { path, .. } => write!(f, "D  {}", display_path(path)),
            Self::Modified { path, .. } => write!(f, "M  {}", display_path(path)),
            Self::Renamed {
                old_path, new_path, ..
            } => write!(
                f,
                "R  {} -> {}",
                display_path(old_path),
                display_path(new_path)
            ),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Diff {
    pub changes: Vec<FileChange>,
}

// A tree may be referenced under many paths. Count expanded entries and
// decoded input bytes, including repeated references to identical objects.
struct Budget {
    entries: usize,
    bytes: usize,
}

impl Budget {
    fn content(&mut self, storage: &Storage, id: &ObjectId) -> Result<Option<String>> {
        let blob = Blob::load(storage, id).context("cannot load diff input")?;
        self.bytes = self
            .bytes
            .checked_sub(blob.data.len())
            .context("diff exceeds decoded byte limit")?;
        let Ok(text) = String::from_utf8(blob.data) else {
            return Ok(None);
        };
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch.is_control()
                && !matches!(ch, '\n' | '\t')
                && !(ch == '\r' && chars.peek() == Some(&'\n'))
            {
                return Ok(None);
            }
        }
        Ok(Some(text))
    }
}

fn patch(left: String, right: String, before: &str, after: &str) -> String {
    diffy::DiffOptions::new()
        .set_original_filename(left)
        .set_modified_filename(right)
        .create_patch(before, after)
        .to_string()
}

fn subtree(storage: &Storage, entry: Option<&TreeEntry>) -> Result<Tree> {
    match entry.filter(|e| e.object_type == ObjectType::Tree) {
        Some(dir) => Tree::load(storage, &dir.object_id).context("cannot load diff subtree"),
        None => Ok(Tree::new()),
    }
}

impl Diff {
    pub fn compute(old_tree: &Tree, new_tree: &Tree, storage: &Storage) -> Result<Self> {
        old_tree.validate()?;
        new_tree.validate()?;
        let mut diff = Self::default();
        let mut budget = Budget {
            entries: 1_000_000,
            bytes: 2 * MAX_BLOB_BYTES,
        };
        diff.compare(storage, old_tree, new_tree, "", 0, &mut budget)?;
        Ok(diff)
    }

    /// Use the same traversal at every level. For a type transition, emit all
    /// removals before the replacement, including the old directory's descendants.
    fn compare(
        &mut self,
        storage: &Storage,
        old: &Tree,
        new: &Tree,
        prefix: &str,
        depth: usize,
        budget: &mut Budget,
    ) -> Result<()> {
        ensure!(
            depth <= 256 && prefix.len() <= 4096,
            "diff exceeds tree depth or path limit"
        );
        let names: BTreeSet<_> = old.entries.keys().chain(new.entries.keys()).collect();
        budget.entries = budget
            .entries
            .checked_sub(names.len())
            .context("diff exceeds tree expansion limit")?;
        for name in names {
            let before = old.get(name);
            let after = new.get(name);
            let path = format!("{prefix}{name}");
            ensure!(path.len() <= 4095, "diff exceeds path limit");
            if let (Some(a), Some(b)) = (before, after) {
                if a.object_type == b.object_type && a.object_id == b.object_id && a.mode == b.mode
                {
                    continue;
                }
                if a.object_type == ObjectType::Blob && b.object_type == ObjectType::Blob {
                    let left = budget.content(storage, &a.object_id)?;
                    let diff = if a.object_id == b.object_id {
                        None
                    } else {
                        let right = budget.content(storage, &b.object_id)?;
                        left.zip(right).map(|(left, right)| {
                            let path = display_path(&path);
                            patch(format!("a/{path}"), format!("b/{path}"), &left, &right)
                        })
                    };
                    self.changes.push(FileChange::Modified {
                        path,
                        old_blob_id: a.object_id.clone(),
                        new_blob_id: b.object_id.clone(),
                        old_mode: a.mode,
                        new_mode: b.mode,
                        diff,
                    });
                    continue;
                }
            }
            if let Some(entry) = before.filter(|e| e.object_type == ObjectType::Blob) {
                self.changes.push(FileChange::Removed {
                    path: path.clone(),
                    blob_id: entry.object_id.clone(),
                    mode: entry.mode,
                    content: budget.content(storage, &entry.object_id)?,
                });
            }
            if [before, after]
                .into_iter()
                .flatten()
                .any(|e| e.object_type == ObjectType::Tree)
            {
                self.compare(
                    storage,
                    &subtree(storage, before)?,
                    &subtree(storage, after)?,
                    &format!("{path}/"),
                    depth + 1,
                    budget,
                )?;
            }
            if let Some(entry) = after.filter(|e| e.object_type == ObjectType::Blob) {
                self.changes.push(FileChange::Added {
                    path,
                    blob_id: entry.object_id.clone(),
                    mode: entry.mode,
                    content: budget.content(storage, &entry.object_id)?,
                });
            }
        }
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }
}

impl fmt::Display for Diff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for change in &self.changes {
            match change {
                FileChange::Added {
                    path,
                    mode,
                    content,
                    ..
                } => {
                    let path = display_path(path);
                    writeln!(f, "diff --git a/{path} b/{path}\nnew file mode {mode:06o}")?;
                    if let Some(text) = content {
                        write!(
                            f,
                            "{}",
                            patch("/dev/null".into(), format!("b/{path}"), "", text)
                        )?;
                    } else {
                        writeln!(f, "Binary files /dev/null and b/{path} differ")?;
                    }
                }
                FileChange::Removed {
                    path,
                    mode,
                    content,
                    ..
                } => {
                    let path = display_path(path);
                    writeln!(
                        f,
                        "diff --git a/{path} b/{path}\ndeleted file mode {mode:06o}"
                    )?;
                    if let Some(text) = content {
                        write!(
                            f,
                            "{}",
                            patch(format!("a/{path}"), "/dev/null".into(), text, "")
                        )?;
                    } else {
                        writeln!(f, "Binary files a/{path} and /dev/null differ")?;
                    }
                }
                FileChange::Modified {
                    path,
                    old_mode,
                    new_mode,
                    old_blob_id,
                    new_blob_id,
                    diff,
                } => {
                    let path = display_path(path);
                    writeln!(f, "diff --git a/{path} b/{path}")?;
                    if old_mode != new_mode {
                        writeln!(f, "old mode {old_mode:06o}\nnew mode {new_mode:06o}")?;
                    }
                    if let Some(text) = diff {
                        write!(f, "{text}")?;
                    } else if old_blob_id != new_blob_id {
                        writeln!(f, "Binary files a/{path} and b/{path} differ")?;
                    }
                }
                FileChange::Renamed {
                    old_path, new_path, ..
                } => {
                    writeln!(
                        f,
                        "rename from {}\nrename to {}",
                        display_path(old_path),
                        display_path(new_path)
                    )?;
                }
            }
        }
        Ok(())
    }
}
