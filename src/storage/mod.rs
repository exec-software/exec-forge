// Copyright (C) MMVIII - MMXXVI Execute Software.  All rights reserved.
//! Content-addressed storage. The 0.1 wire format is a type byte, a little-endian
//! u32 payload length and a single zstd frame. The filename repeats the bucket
//! prefix, so the path is `objects/<first two digits>/<full SHA-256>`.

use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use crate::object::{ObjectId, ObjectType};

/// File bytes, before 0.1's hexadecimal YAML encoding.
pub const MAX_BLOB_BYTES: usize = 128 * 1024 * 1024;
const MAX_METADATA_BYTES: usize = 16 * 1024 * 1024;
const HEADER_LEN: usize = 5;

fn payload_limit(kind: ObjectType) -> usize {
    match kind {
        ObjectType::Blob => 2 * MAX_BLOB_BYTES + 256,
        ObjectType::Tree | ObjectType::Commit => MAX_METADATA_BYTES,
    }
}

/// Storage engine for content-addressable objects.
pub struct Storage {
    objects_dir: PathBuf,
    level: u32,
}

impl Storage {
    /// Open lazily so a missing or linked directory cannot be silently created by a read.
    pub fn new(objects_dir: PathBuf) -> Self {
        Self::with_compression(objects_dir, 3)
    }

    pub fn with_compression(objects_dir: PathBuf, level: u32) -> Self {
        Self { objects_dir, level }
    }

    /// Publish a complete, durable object once. An existing object must verify,
    /// including its type, even when the caller already knows its digest.
    pub fn store(&self, kind: ObjectType, id: &ObjectId, data: &[u8]) -> Result<()> {
        id.validate()?;
        ensure!(
            (1..=22).contains(&self.level),
            "invalid zstd compression level"
        );
        ensure!(
            data.len() <= payload_limit(kind),
            "{kind} exceeds size limit"
        );
        ensure!(
            Self::hash_data(data) == *id,
            "object ID does not match its content"
        );
        let root = open_dir(&self.objects_dir, true)?;
        let bucket = disk::bucket(&root, id.prefix(), true)?;
        if let Some(file) = disk::object(&bucket, id)? {
            return read_checked(file, id, Some(kind), false).map(|_| ());
        }

        let published = disk::publish(&bucket, id, |mut file| {
            let tag = match kind {
                ObjectType::Blob => b'b',
                ObjectType::Tree => b't',
                ObjectType::Commit => b'c',
            };
            file.write_all(&[tag])?;
            file.write_all(&u32::try_from(data.len())?.to_le_bytes())?;
            let mut encoder = zstd::stream::write::Encoder::new(file, self.level as i32)?;
            encoder.set_pledged_src_size(Some(data.len() as u64))?;
            encoder.write_all(data)?;
            encoder.finish()?;
            Ok(())
        })?;
        if !published {
            // A concurrent writer won. A corrupt, wrong-type or linked winner
            // is an error, and must never be overwritten or trusted.
            let file = disk::object(&bucket, id)?.context("published object disappeared")?;
            read_checked(file, id, Some(kind), false)?;
        }
        Ok(())
    }

    fn open(&self, id: &ObjectId) -> Result<File> {
        id.validate()?;
        let root = open_dir(&self.objects_dir, false)?;
        let bucket = disk::bucket(&root, id.prefix(), false)?;
        disk::object(&bucket, id)?.with_context(|| format!("missing object {id}"))
    }

    /// Decode a checked physical object. Object::load additionally validates its schema.
    pub fn load(&self, kind: ObjectType, id: &ObjectId) -> Result<Vec<u8>> {
        read_checked(self.open(id)?, id, Some(kind), true).map(|(_, bytes)| bytes)
    }

    /// Verify a physical object without retaining the decompressed payload.
    pub fn verify(&self, id: &ObjectId) -> Result<ObjectType> {
        read_checked(self.open(id)?, id, None, false).map(|(kind, _)| kind)
    }

    /// Only intact objects count as present. Use verify for diagnostics.
    pub fn exists(&self, id: &ObjectId) -> bool {
        self.verify(id).is_ok()
    }

    pub fn hash_data(data: &[u8]) -> ObjectId {
        ObjectId::from_bytes(&Sha256::digest(data).into())
    }

    /// Enumerate only well-formed, unlinked, regular object files, in digest order.
    pub fn list(&self) -> Result<Vec<ObjectId>> {
        list(&open_dir(&self.objects_dir, false)?)
    }

    pub fn gc(&self, reachable: &[ObjectId]) -> Result<usize> {
        self.gc_older_than(reachable, Duration::ZERO)
    }

    /// The repository holds its writer lock and supplies the full reachable closure.
    /// Preflight every file and root before deleting anything. Never interpret junk,
    /// stale temporary files, broken links or a partial traversal as collectable.
    pub fn gc_older_than(&self, reachable: &[ObjectId], age: Duration) -> Result<usize> {
        for id in reachable {
            id.validate()?;
        }
        let root = open_dir(&self.objects_dir, false)?;
        let mut keep: HashSet<_> = reachable.iter().collect();
        let now = SystemTime::now();
        let mut expired = Vec::new();
        for id in list(&root)? {
            let bucket = disk::bucket(&root, id.prefix(), false)?;
            let file =
                disk::object(&bucket, &id)?.context("object disappeared during collection")?;
            let info = file.metadata()?;
            read_checked(file, &id, None, false)?;
            if !keep.remove(&id)
                && now
                    .duration_since(info.modified()?)
                    .is_ok_and(|elapsed| elapsed >= age)
            {
                expired.push((id, info));
            }
        }
        ensure!(
            keep.is_empty(),
            "reachable object missing; collection aborted"
        );
        for (id, info) in &expired {
            disk::remove(&root, id, info)?;
        }
        Ok(expired.len())
    }
}

fn read_checked(
    file: File,
    id: &ObjectId,
    expected: Option<ObjectType>,
    collect: bool,
) -> Result<(ObjectType, Vec<u8>)> {
    let length = file.metadata()?.len();
    let mut input = BufReader::new(file.take(length.saturating_add(1)));
    let mut header = [0; HEADER_LEN];
    input
        .read_exact(&mut header)
        .context("truncated object header")?;
    let kind = match header[0] {
        b'b' => ObjectType::Blob,
        b't' => ObjectType::Tree,
        b'c' => ObjectType::Commit,
        _ => bail!("unknown object type"),
    };
    if let Some(expected) = expected {
        ensure!(
            kind == expected,
            "object type mismatch: expected {expected}, got {kind}"
        );
    }
    let size = u32::from_le_bytes(header[1..].try_into()?) as usize;
    ensure!(size <= payload_limit(kind), "{kind} exceeds size limit");
    ensure!(
        length <= (HEADER_LEN + zstd::zstd_safe::compress_bound(size)) as u64,
        "compressed object exceeds size limit"
    );
    // Disallow skippable frames, concatenated frames and trailing data.
    ensure!(
        input.fill_buf()?.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]),
        "invalid zstd frame"
    );
    let mut decoder = zstd::stream::read::Decoder::with_buffer(input)?.single_frame();
    // Older streaming writers used a 2 MiB window even for small objects.
    // Reject instructions to allocate large windows for tiny declared sizes.
    decoder.window_log_max(size.next_power_of_two().ilog2().clamp(23, 27))?;
    let mut bytes = Vec::new();
    if collect {
        bytes.try_reserve_exact(size)?;
    }
    let mut digest = Sha256::new();
    let mut remaining = size;
    let mut chunk = [0; 32 * 1024];
    loop {
        let n = decoder.read(&mut chunk[..(remaining + 1).min(32 * 1024)])?;
        if n == 0 {
            break;
        }
        ensure!(n <= remaining, "object larger than declared size");
        digest.update(&chunk[..n]);
        if collect {
            bytes.extend_from_slice(&chunk[..n]);
        }
        remaining -= n;
    }
    ensure!(remaining == 0, "object smaller than declared size");
    let mut input = decoder.finish();
    ensure!(
        input.fill_buf()?.is_empty() && input.get_ref().limit() == 1,
        "unexpected object length or trailing data"
    );
    ensure!(
        ObjectId::from_bytes(&digest.finalize().into()) == *id,
        "object {id} content mismatch"
    );
    Ok((kind, bytes))
}

pub(crate) use disk::open_dir;

#[cfg(unix)]
mod disk {
    use super::*;
    use rustix::fs::{self, AtFlags, Dir, FileType, Mode, OFlags};
    use rustix::io::Errno;
    use std::ffi::OsStr;
    use std::fs::Metadata;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Component, Path};
    use std::sync::atomic::{AtomicU64, Ordering};

    pub(super) type Directory = File;

    fn dir_flags() -> OFlags {
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW
    }

    /// Pin each component before following the next. No path-based check/open gap.
    pub(crate) fn open_dir(path: &Path, create: bool) -> Result<File> {
        ensure!(!path.as_os_str().is_empty(), "empty directory path");
        let start = if path.is_absolute() { "/" } else { "." };
        let mut dir: File = fs::open(start, dir_flags(), Mode::empty())
            .map_err(io::Error::from)?
            .into();
        for part in path.components() {
            match part {
                Component::CurDir | Component::RootDir => (),
                Component::Normal(name) => dir = child(&dir, name, create)?,
                Component::ParentDir => dir = child(&dir, OsStr::new(".."), false)?,
                Component::Prefix(_) => bail!("unsupported directory prefix"),
            }
        }
        Ok(dir)
    }

    fn child(dir: &File, name: &OsStr, create: bool) -> Result<File> {
        let open = || fs::openat(dir, name, dir_flags(), Mode::empty());
        match open() {
            Err(Errno::NOENT) if create => {
                match fs::mkdirat(dir, name, Mode::RWXU) {
                    Ok(()) => dir.sync_all()?,
                    Err(Errno::EXIST) => (),
                    Err(err) => return Err(io::Error::from(err).into()),
                }
                Ok(open().map_err(io::Error::from)?.into())
            }
            result => Ok(result.map_err(io::Error::from)?.into()),
        }
    }

    pub(super) fn bucket(root: &File, prefix: &str, create: bool) -> Result<File> {
        child(root, OsStr::new(prefix), create)
    }

    /// Refuse devices and FIFOs before opening them, then check the opened inode too.
    pub(super) fn object(bucket: &File, id: &ObjectId) -> Result<Option<File>> {
        let stat = match fs::statat(bucket, id.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => stat,
            Err(Errno::NOENT) => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        ensure!(
            FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile && stat.st_nlink == 1,
            "unsafe object file {id}"
        );
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let file: File = fs::openat(bucket, id.as_str(), flags, Mode::empty())?.into();
        let info = file.metadata()?;
        ensure!(
            info.is_file()
                && info.nlink() == 1
                && info.ino() == stat.st_ino as u64
                && info.dev() == stat.st_dev as u64,
            "object file changed during open"
        );
        Ok(Some(file))
    }

    struct Temporary<'a> {
        dir: &'a File,
        name: String,
        cleanup: bool,
    }

    impl Drop for Temporary<'_> {
        fn drop(&mut self) {
            if self.cleanup {
                let _ = fs::unlinkat(self.dir, self.name.as_str(), AtFlags::empty());
            }
        }
    }

    pub(super) fn publish(
        bucket: &File,
        id: &ObjectId,
        write: impl FnOnce(&File) -> Result<()>,
    ) -> Result<bool> {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let (mut temp, file) = loop {
            let name = format!(
                ".tmp-{}-{}",
                std::process::id(),
                SERIAL.fetch_add(1, Ordering::Relaxed)
            );
            match fs::openat(bucket, name.as_str(), flags, Mode::RUSR | Mode::WUSR) {
                Ok(fd) => {
                    break (
                        Temporary {
                            dir: bucket,
                            name,
                            cleanup: true,
                        },
                        File::from(fd),
                    )
                }
                Err(Errno::EXIST) => continue,
                Err(err) => return Err(err.into()),
            }
        };
        write(&file)?;
        file.sync_all()?;
        let name = temp.name.as_str();
        let staged = fs::statat(bucket, name, AtFlags::SYMLINK_NOFOLLOW)?;
        let written = file.metadata()?;
        ensure!(
            written.nlink() == 1
                && written.dev() == staged.st_dev as u64
                && written.ino() == staged.st_ino as u64,
            "temporary file changed before publication"
        );
        #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
        let result = fs::renameat_with(
            bucket,
            name,
            bucket,
            id.as_str(),
            fs::RenameFlags::NOREPLACE,
        );
        #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
        let result = fs::linkat(bucket, name, bucket, id.as_str(), AtFlags::empty());
        let published = match result {
            Ok(()) => true,
            Err(Errno::EXIST) => false,
            Err(err) => return Err(err.into()),
        };
        // After a successful rename the temporary name is no longer ours.
        if published
            && cfg!(any(
                target_os = "linux",
                target_os = "android",
                target_vendor = "apple"
            ))
        {
            temp.cleanup = false;
        }
        drop(temp);
        bucket.sync_all()?;
        if published {
            let current = object(bucket, id)?
                .context("published object disappeared")?
                .metadata()?;
            ensure!(
                current.dev() == written.dev() && current.ino() == written.ino(),
                "published object changed"
            );
        }
        Ok(published)
    }

    pub(super) fn names(dir: &File) -> Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in Dir::read_from(dir)? {
            let entry = entry?;
            let name = entry.file_name().to_str()?;
            if name != "." && name != ".." {
                names.push(name.to_owned());
            }
        }
        Ok(names)
    }

    pub(super) fn remove(root: &File, id: &ObjectId, previous: &Metadata) -> Result<()> {
        let bucket = bucket(root, id.prefix(), false)?;
        let current = object(&bucket, id)?
            .context("object disappeared during collection")?
            .metadata()?;
        ensure!(
            current.dev() == previous.dev()
                && current.ino() == previous.ino()
                && current.len() == previous.len()
                && current.modified()? == previous.modified()?,
            "object changed during collection"
        );
        fs::unlinkat(&bucket, id.as_str(), AtFlags::empty())?;
        bucket.sync_all()?;
        Ok(())
    }
}

fn list(root: &disk::Directory) -> Result<Vec<ObjectId>> {
    let mut ids = Vec::new();
    for prefix in disk::names(root)? {
        ensure!(
            prefix.len() == 2
                && prefix
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "invalid object bucket"
        );
        let dir = disk::bucket(root, &prefix, false)?;
        for name in disk::names(&dir)? {
            if name
                .strip_prefix(".tmp-")
                .and_then(|s| s.split_once('-'))
                .is_some_and(|(pid, n)| pid.parse::<u32>().is_ok() && n.parse::<u64>().is_ok())
            {
                continue;
            }
            let id = ObjectId::parse(&name)?;
            ensure!(id.prefix() == prefix, "object in incorrect bucket");
            disk::object(&dir, &id)?.context("object disappeared during traversal")?;
            ids.push(id);
        }
    }
    ids.sort_unstable();
    Ok(ids)
}

// Platforms without openat use checked path components and a same-directory
// no-clobber temporary file. Never follow a link or Windows reparse point.
#[cfg(not(unix))]
mod disk {
    use super::*;
    use std::fs::{self, Metadata};
    use std::path::{Component, Path};

    pub(super) type Directory = Path;

    fn plain(meta: &Metadata) -> bool {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const REPARSE_POINT: u32 = 0x0400;
            if meta.file_attributes() & REPARSE_POINT != 0 {
                return false;
            }
        }
        !meta.is_symlink()
    }

    pub(crate) fn open_dir(path: &Path, create: bool) -> Result<PathBuf> {
        ensure!(!path.as_os_str().is_empty(), "empty directory path");
        let mut checked = PathBuf::new();
        for part in path.components() {
            checked.push(part);
            if matches!(
                part,
                Component::Prefix(_) | Component::RootDir | Component::CurDir
            ) {
                continue;
            }
            let info = match fs::symlink_metadata(&checked) {
                Ok(info) => info,
                Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                    if let Err(e) = fs::create_dir(&checked) {
                        if e.kind() != io::ErrorKind::AlreadyExists {
                            return Err(e.into());
                        }
                    }
                    fs::symlink_metadata(&checked)?
                }
                Err(e) => return Err(e.into()),
            };
            ensure!(plain(&info) && info.is_dir(), "unsafe object directory");
        }
        Ok(checked)
    }

    pub(super) fn bucket(root: &Path, prefix: &str, create: bool) -> Result<PathBuf> {
        open_dir(&root.join(prefix), create)
    }

    pub(super) fn object(bucket: &Path, id: &ObjectId) -> Result<Option<File>> {
        let path = bucket.join(id.as_str());
        let info = match fs::symlink_metadata(&path) {
            Ok(info) => info,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        ensure!(plain(&info) && info.is_file(), "unsafe object file");
        let mut opts = File::options();
        opts.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            opts.custom_flags(OPEN_REPARSE_POINT);
        }
        let file = opts.open(path)?;
        let opened = file.metadata()?;
        ensure!(
            plain(&opened)
                && opened.is_file()
                && opened.len() == info.len()
                && opened.modified()? == info.modified()?,
            "object changed during open"
        );
        Ok(Some(file))
    }

    pub(super) fn publish(
        bucket: &Path,
        id: &ObjectId,
        write: impl FnOnce(&File) -> Result<()>,
    ) -> Result<bool> {
        let temp = tempfile::NamedTempFile::new_in(bucket)?;
        write(temp.as_file())?;
        temp.as_file().sync_all()?;
        match temp.persist_noclobber(bucket.join(id.as_str())) {
            Ok(_) => Ok(true),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(e.error.into()),
        }
    }

    pub(super) fn names(dir: &Path) -> Result<Vec<String>> {
        fs::read_dir(dir)?
            .map(|e| {
                e?.file_name()
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("invalid object filename"))
            })
            .collect()
    }

    pub(super) fn remove(root: &Path, id: &ObjectId, previous: &Metadata) -> Result<()> {
        let bucket = bucket(root, id.prefix(), false)?;
        let info = object(&bucket, id)?
            .context("object disappeared during collection")?
            .metadata()?;
        ensure!(
            info.len() == previous.len() && info.modified()? == previous.modified()?,
            "object changed during collection"
        );
        fs::remove_file(bucket.join(id.as_str()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn test_storage() -> (Storage, TempDir) {
        let dir = TempDir::new().unwrap();
        let storage = Storage::new(dir.path().join("objects"));
        (storage, dir)
    }

    #[test]
    fn test_store_and_load() {
        let (storage, _dir) = test_storage();
        let data = b"hello world";
        let id = Storage::hash_data(data);

        storage.store(ObjectType::Blob, &id, data).unwrap();
        let loaded = storage.load(ObjectType::Blob, &id).unwrap();
        assert_eq!(loaded, data);
    }

    #[test]
    fn test_exists() {
        let (storage, _dir) = test_storage();
        let id = Storage::hash_data(b"test");

        assert!(!storage.exists(&id));
        storage.store(ObjectType::Blob, &id, b"test").unwrap();
        assert!(storage.exists(&id));
    }

    #[test]
    fn test_hash_data() {
        let id1 = Storage::hash_data(b"hello");
        let id2 = Storage::hash_data(b"hello");
        assert_eq!(id1, id2);

        let id3 = Storage::hash_data(b"world");
        assert_ne!(id1, id3);
    }
}
