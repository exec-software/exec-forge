// Copyright (C) MMVIII - MMXXVI Execute Software.  All rights reserved.
//! Native Forge repositories. A ref names a complete, immutable commit.
//! A local index names a separate complete tree and records its base revision.

mod history;
mod staging;
mod worktree;

use crate::config::{validate_ref_name, Config, Directory};
use crate::object::{Blob, Commit, Object, ObjectId, ObjectType, Person, Tree};
use crate::storage::Storage;
use crate::tag::TagStore;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use tempfile::NamedTempFile;

pub use history::Verification;
pub use staging::Status;
pub use worktree::MergeOutcome;

const INDEX: &str = "index";
const JOURNAL: &str = "worktree-transaction";
const META_LIMIT: usize = 16 * 1024 * 1024;
const MAX_ENTRIES: usize = 1_000_000;
type Files = BTreeMap<String, Entry>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: ObjectId,
    mode: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Merge {
    other: ObjectId,
    conflicts: BTreeSet<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    version: u32,
    base: Option<ObjectId>,
    tree: ObjectId,
    merge: Option<Merge>,
}

/// A repository rooted at an absolute canonical working directory.
pub struct Repository {
    root: PathBuf,
    exec_dir: PathBuf,
    storage: Storage,
    tags: TagStore,
    config: Config,
}

fn inspect(path: &Path) -> Result<Option<fs::Metadata>> {
    match path.symlink_metadata() {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn safe_dir(path: &Path, create: bool) -> Result<()> {
    if create && inspect(path)?.is_none() {
        fs::create_dir(path)?;
    }
    ensure!(
        inspect(path)?.is_some_and(|m| m.is_dir()),
        "expected a real directory: {}",
        path.display()
    );
    Ok(())
}

fn sync_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    Ok(())
}

fn read_regular(path: &Path, limit: usize) -> Result<(Vec<u8>, fs::Metadata)> {
    let parent = Directory::open(path.parent().context("missing parent")?, false)?
        .context("missing parent directory")?;
    let path = parent
        .path
        .join(path.file_name().context("missing file name")?);
    let before = path.symlink_metadata()?;
    ensure!(
        before.is_file() && before.len() <= limit as u64,
        "expected a bounded regular file: {}",
        path.display()
    );
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    }
    let mut file = options.open(&path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= limit as u64,
        "invalid file type or size"
    );
    let mut bytes = Vec::new();
    (&mut file).take(limit as u64 + 1).read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    ensure!(
        bytes.len() as u64 == meta.len()
            && after.len() == meta.len()
            && after.modified()? == meta.modified()?,
        "file changed while reading: {}",
        path.display()
    );
    Ok((bytes, meta))
}

// Linux provides an atomic no-replace directory rename. Other targets
// check again just before publishing the prepared directory.
fn publish_directory(source: &Path, destination: &Path) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{renameat_with, RenameFlags, CWD};
        renameat_with(CWD, source, CWD, destination, RenameFlags::NOREPLACE)?;
    }
    #[cfg(not(target_os = "linux"))]
    {
        ensure!(
            inspect(destination)?.is_none(),
            "destination already exists"
        );
        fs::rename(source, destination)?;
    }
    Ok(())
}

fn atomic(path: &Path, data: &[u8], replace: bool, mode: Option<u32>) -> Result<()> {
    let pinned = Directory::open(path.parent().context("missing parent")?, false)?
        .context("missing parent directory")?;
    let parent = &pinned.path;
    let path = &parent.join(path.file_name().context("missing file name")?);
    if let Some(meta) = inspect(path)? {
        ensure!(
            replace && meta.is_file(),
            "unexpected existing path: {}",
            path.display()
        );
    }
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(data)?;
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(mode & 0o777))?;
    }
    tmp.as_file().sync_all()?;
    if replace {
        tmp.persist(path)?;
    } else {
        tmp.persist_noclobber(path)?;
    }
    sync_dir(parent)
}

impl Repository {
    /// Initialize a new repository. Never reset an existing store.
    pub fn init(path: &Path) -> Result<Self> {
        fs::create_dir_all(path)?;
        let root = path.canonicalize()?;
        let exec = root.join(".exec");
        ensure!(inspect(&exec)?.is_none(), "Forge metadata already exists");
        let pending = tempfile::Builder::new()
            .prefix(".forge-init-")
            .tempdir_in(&root)?;
        let config = Config::load(pending.path())?;
        validate_ref_name(&config.default_branch)?;
        for dir in ["refs", "refs/heads", "objects", "tags"] {
            fs::create_dir(pending.path().join(dir))?;
        }
        atomic(
            &pending.path().join("refs/HEAD"),
            format!("ref: heads/{}\n", config.default_branch).as_bytes(),
            false,
            None,
        )?;
        sync_dir(pending.path())?;
        publish_directory(pending.path(), &exec)?;
        sync_dir(&root)?;
        Self::open(&root)
    }

    /// Open local metadata without changing the checked-out branch.
    pub fn open(path: &Path) -> Result<Self> {
        let root = path.canonicalize()?;
        let exec_dir = root.join(".exec");
        safe_dir(&exec_dir, false)?;
        safe_dir(&exec_dir.join("refs"), false)?;
        for path in ["refs/heads", "objects", "tags"] {
            let folder = exec_dir.join(path);
            if inspect(&folder)?.is_some() {
                safe_dir(&folder, false)?;
            }
        }
        let config = Config::load(&exec_dir)?;
        let repo = Self {
            storage: Storage::with_compression(exec_dir.join("objects"), config.compression_level),
            tags: TagStore::new(exec_dir.join("tags")),
            root,
            exec_dir,
            config,
        };
        repo.current_branch()?;
        Ok(repo)
    }

    /// Discover the nearest enclosing Forge worktree.
    pub fn discover(start: &Path) -> Result<Self> {
        let start = start.canonicalize()?;
        for dir in start.ancestors() {
            if inspect(&dir.join(".exec"))?.is_some() {
                return Self::open(dir);
            }
            if inspect(&dir.join(".git"))?.is_some() {
                break;
            }
        }
        bail!("no Forge repository found")
    }

    /// The checked content store.
    pub fn storage(&self) -> &Storage {
        &self.storage
    }
    /// The effective configuration.
    pub fn config(&self) -> &Config {
        &self.config
    }
    /// Local lightweight and annotated tags.
    pub fn tags(&self) -> &TagStore {
        &self.tags
    }
    /// Canonical project root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn acquire(&self) -> Result<File> {
        #[cfg(unix)]
        let file = crate::storage::open_dir(&self.exec_dir, false)?;
        #[cfg(not(unix))]
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.exec_dir.join("write.lock"))?;
        file.try_lock()
            .context("another Forge operation holds the repository lock")?;
        Ok(file)
    }

    /// Serialize mutations, including CLI tag changes, with checkout and collection.
    pub fn lock(&self) -> Result<File> {
        let lock = self.acquire()?;
        ensure!(
            inspect(&self.exec_dir.join(JOURNAL))?.is_none(),
            "interrupted operation, run exec-forge recover"
        );
        Ok(lock)
    }

    fn metadata(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let (parent, base) = name.rsplit_once('/').unwrap_or(("", name));
        let dir = Directory::open(&self.exec_dir.join(parent), false)?
            .context("missing metadata directory")?;
        dir.read(base, META_LIMIT)
    }

    fn write_meta(&self, name: &str, bytes: &[u8]) -> Result<()> {
        ensure!(bytes.len() <= META_LIMIT, "metadata exceeds 16 MiB");
        atomic(&self.exec_dir.join(name), bytes, true, None)
    }

    fn clear_meta(&self, name: &str) -> Result<()> {
        let path = self.exec_dir.join(name);
        if let Some(m) = inspect(&path)? {
            ensure!(m.is_file(), "invalid metadata");
            fs::remove_file(path)?;
            sync_dir(&self.exec_dir)?;
        }
        Ok(())
    }

    fn branch_path(&self, name: &str, create: bool) -> Result<PathBuf> {
        validate_ref_name(name)?;
        let mut path = self.exec_dir.join("refs");
        for part in
            std::iter::once("heads").chain(name.split('/').take(name.split('/').count() - 1))
        {
            path.push(part);
            if create || inspect(&path)?.is_some() {
                safe_dir(&path, create)?;
            }
        }
        path.push(name.rsplit('/').next().context("invalid branch")?);
        Ok(path)
    }

    fn branch_id(&self, name: &str) -> Result<Option<ObjectId>> {
        let path = self.branch_path(name, false)?;
        let Some(parent) = Directory::open(path.parent().context("invalid branch")?, false)? else {
            return Ok(None);
        };
        let Some(bytes) =
            parent.read(name.rsplit('/').next().context("invalid branch name")?, 65)?
        else {
            return Ok(None);
        };
        let line = std::str::from_utf8(&bytes)?
            .strip_suffix('\n')
            .context("invalid branch pointer")?;
        Ok(Some(ObjectId::parse(line)?))
    }

    fn set_branch(&self, name: &str, id: &ObjectId, replace: bool) -> Result<()> {
        id.validate()?;
        atomic(
            &self.branch_path(name, true)?,
            format!("{id}\n").as_bytes(),
            replace,
            None,
        )
    }

    /// The current symbolic branch, including an unborn branch.
    pub fn current_branch(&self) -> Result<String> {
        let raw = self.metadata("refs/HEAD")?.context("missing HEAD")?;
        let name = std::str::from_utf8(&raw)?
            .strip_prefix("ref: heads/")
            .and_then(|s| s.strip_suffix('\n'))
            .context("invalid symbolic HEAD")?;
        validate_ref_name(name)?;
        Ok(name.to_owned())
    }

    /// Current commit address. Only an unborn branch yields None.
    pub fn head_id(&self) -> Result<Option<ObjectId>> {
        self.branch_id(&self.current_branch()?)
    }

    /// Load the current commit, checking its address and type.
    pub fn head(&self) -> Result<Commit> {
        Commit::load(&self.storage, &self.head_id()?.context("no commits yet")?)
    }

    /// Resolve a full commit ID, HEAD, branch or tag.
    pub fn resolve(&self, name: &str) -> Result<ObjectId> {
        let id = if name == "HEAD" {
            self.head_id()?.context("no commits yet")?
        } else if let Ok(id) = ObjectId::parse(name) {
            id
        } else if let Some(id) = self.branch_id(name)? {
            id
        } else {
            self.tags.get(name)?
        };
        Commit::load(&self.storage, &id)?;
        Ok(id)
    }

    fn index(&self) -> Result<Option<Index>> {
        let Some(raw) = self.metadata(INDEX)? else {
            return Ok(None);
        };
        let idx: Index = serde_json::from_slice(&raw).context(
            "unreadable or legacy path-only index; inspect and unstage --all before restaging",
        )?;
        ensure!(
            idx.version == 2 && idx.base == self.head_id()?,
            "index belongs to another revision; inspect before unstage --all"
        );
        if let Some(merge) = &idx.merge {
            merge.other.validate()?;
            for path in &merge.conflicts {
                validate_path(path)?;
            }
        }
        idx.tree.validate()?;
        Ok(Some(idx))
    }

    fn save_index(&self, idx: &Index) -> Result<()> {
        self.write_meta(INDEX, &serde_json::to_vec(idx)?)
    }

    fn person(&self, name: Option<&str>, email: Option<&str>) -> Person {
        Person {
            name: name
                .or(self.config.user_name.as_deref())
                .unwrap_or("Unknown")
                .into(),
            email: email
                .or(self.config.user_email.as_deref())
                .unwrap_or("unknown@example.invalid")
                .into(),
            timestamp: chrono::Utc::now(),
        }
    }

    /// Publish exactly the stored index, never a second read of working files.
    pub fn commit(
        &self,
        message: &str,
        author: Option<&str>,
        email: Option<&str>,
    ) -> Result<ObjectId> {
        let _lock = self.lock()?;
        ensure!(!message.trim().is_empty(), "empty commit message");
        let index = self.index()?.context("no staged changes")?;
        let mut parents = vec![];
        if let Some(base) = index.base {
            let previous = Commit::load(&self.storage, &base)?;
            ensure!(
                previous.tree != index.tree || index.merge.is_some(),
                "nothing changed"
            );
            parents.push(base);
        }
        if let Some(merge) = index.merge {
            ensure!(
                merge.conflicts.is_empty(),
                "resolve all merge conflicts before committing"
            );
            Commit::load(&self.storage, &merge.other)?;
            parents.push(merge.other);
        }
        self.verify_tree(&index.tree)?;
        let person = self.person(author, email);
        let commit = Commit::new(
            index.tree,
            parents,
            person.clone(),
            person,
            message.into(),
            None,
        );
        let id = commit.store(&self.storage)?;
        self.set_branch(&self.current_branch()?, &id, true)?;
        self.clear_meta(INDEX)
            .context("commit recorded; inspect and unstage --all to clear stale index")?;
        Ok(id)
    }
}

fn validate_path(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.len() <= 4095
            && !name.contains(['\\', '\n', '\r', '\0'])
            && name.split('/').count() <= 128
            && name.split('/').all(|s| !s.is_empty()
                && s.len() <= 255
                && !matches!(s, "." | "..")
                && !s.eq_ignore_ascii_case(".git")
                && !s.eq_ignore_ascii_case(".exec"))
            && Path::new(name)
                .components()
                .all(|p| matches!(p, Component::Normal(_))),
        "invalid or reserved repository-relative path"
    );
    Ok(())
}
