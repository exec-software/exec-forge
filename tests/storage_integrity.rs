// Copyright (C) MMVIII - MMXXVI Execute Software.  All rights reserved.
//! Raw 0.1 envelope compatibility, typed object validation and local I/O failures.
use exec_forge::object::{Blob, Commit, Object, ObjectId, ObjectType, Person, Tree};
use exec_forge::storage::{Storage, MAX_BLOB_BYTES};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Barrier;
use std::time::{Duration, SystemTime};
use tempfile::{tempdir, TempDir};

fn store() -> (TempDir, Storage) {
    let dir = tempdir().unwrap();
    let storage = Storage::new(dir.path().join("objects"));
    (dir, storage)
}

fn path(root: &Path, id: &ObjectId) -> PathBuf {
    root.join("objects").join(id.prefix()).join(id.as_str())
}

fn raw(storage: &Storage, kind: ObjectType, bytes: &[u8]) -> ObjectId {
    let id = Storage::hash_data(bytes);
    storage.store(kind, &id, bytes).unwrap();
    id
}

fn legacy_frame(tag: u8, bytes: &[u8]) -> Vec<u8> {
    let mut frame = vec![tag];
    frame.extend((bytes.len() as u32).to_le_bytes());
    frame.extend(zstd::encode_all(bytes, 3).unwrap());
    frame
}

#[test]
fn malformed_ids_never_reach_the_filesystem() {
    let (dir, storage) = store();
    for value in [
        "",
        ".",
        "..",
        "../x",
        "€",
        &"0".repeat(63),
        &"0".repeat(65),
        &"A".repeat(64),
        &"x".repeat(64),
    ] {
        assert!(ObjectId::parse(value).is_err());
        assert!(serde_json::from_str::<ObjectId>(&format!("{value:?}")).is_err());
        let id = ObjectId::from_hex(value);
        let _ = id.prefix();
        assert!(storage.store(ObjectType::Blob, &id, b"wrong").is_err());
        assert!(storage.load(ObjectType::Blob, &id).is_err());
        assert!(!storage.exists(&id));
        assert!(storage.gc(&[id]).is_err());
    }
    let id = Storage::hash_data(b"right");
    assert_eq!(ObjectId::parse(id.as_str()).unwrap(), id);
    assert!(storage.store(ObjectType::Blob, &id, b"wrong").is_err());
    assert!(storage.verify(&id).is_err());
    assert!(!dir.path().join("objects").exists());
}

#[test]
fn reads_legacy_frames_and_preserves_existing_objects() {
    let (dir, storage) = store();
    for bytes in [
        b"".as_slice(),
        b"hello world",
        &[0, 255],
        &[0x0b, 0x01],
        b"{",
        b"%PDF",
    ] {
        let blob = Blob::new(bytes.to_vec());
        let yaml = serde_yaml::to_string(&blob).unwrap();
        let id = Storage::hash_data(yaml.as_bytes());
        let file = path(dir.path(), &id);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let original = legacy_frame(b'b', yaml.as_bytes());
        fs::write(&file, &original).unwrap();
        assert_eq!(Blob::load(&storage, &id).unwrap().data, bytes);
        assert_eq!(blob.store(&storage).unwrap(), id);
        assert!(storage
            .store(ObjectType::Tree, &id, yaml.as_bytes())
            .is_err());
        assert!(storage.load(ObjectType::Tree, &id).is_err());
        assert_eq!(fs::read(file).unwrap(), original);
    }
}

#[test]
fn framing_size_and_digest_errors_fail_closed() {
    let (dir, storage) = store();
    let original = b"original";
    let id = raw(&storage, ObjectType::Blob, original);
    let file = path(dir.path(), &id);
    let frame = legacy_frame(b'b', original);
    let mut too_short = frame.clone();
    too_short[1..5].copy_from_slice(&1u32.to_le_bytes());
    let mut too_long = frame.clone();
    too_long[1..5].copy_from_slice(&9u32.to_le_bytes());
    let mut huge = frame.clone();
    huge[1..5].copy_from_slice(&u32::MAX.to_le_bytes());
    let mut bomb = legacy_frame(b'b', &vec![0; 2 * 1024 * 1024]);
    bomb[1..5].copy_from_slice(&1u32.to_le_bytes());
    let mut duplicate = frame.clone();
    duplicate.extend(zstd::encode_all(&[][..], 3).unwrap());
    let mut trailing = frame.clone();
    trailing.push(0);
    for invalid in [
        vec![],
        vec![b'b', 0],
        legacy_frame(b'?', original),
        frame[..frame.len() - 1].to_vec(),
        legacy_frame(b'b', b"modified"),
        too_short,
        too_long,
        huge,
        bomb,
        duplicate,
        trailing,
    ] {
        fs::write(&file, &invalid).unwrap();
        assert!(storage.verify(&id).is_err());
        assert!(!storage.exists(&id));
        assert!(storage.load(ObjectType::Blob, &id).is_err());
        assert!(storage.store(ObjectType::Blob, &id, original).is_err());
        assert_eq!(fs::read(&file).unwrap(), invalid);
    }
}

#[test]
fn compression_levels_and_concurrent_publication() {
    let (dir, storage) = store();
    let payload = b"concurrent writes of the same immutable bytes";
    let id = Storage::hash_data(payload);
    let barrier = Barrier::new(6);
    std::thread::scope(|scope| {
        for level in [1, 2, 3, 4, 5, 22] {
            let root = dir.path().join("objects");
            let barrier = &barrier;
            let id = &id;
            scope.spawn(move || {
                let storage = Storage::with_compression(root, level);
                barrier.wait();
                storage.store(ObjectType::Blob, id, payload).unwrap();
                assert_eq!(storage.load(ObjectType::Blob, id).unwrap(), payload);
            });
        }
    });
    assert_eq!(storage.list().unwrap(), vec![id.clone()]);
    assert_eq!(
        fs::read_dir(path(dir.path(), &id).parent().unwrap())
            .unwrap()
            .count(),
        1
    );
    for level in [0, 23, u32::MAX] {
        let invalid = Storage::with_compression(dir.path().join("objects"), level);
        assert!(invalid.store(ObjectType::Blob, &id, payload).is_err());
    }
}

#[cfg(unix)]
#[test]
fn links_and_special_files_are_never_followed_or_replaced() {
    use std::os::unix::fs::symlink;
    let (dir, storage) = store();
    let data = b"outside data";
    let id = raw(&storage, ObjectType::Blob, data);
    let file = path(dir.path(), &id);
    let bucket = file.parent().unwrap();
    let external = dir.path().join("other");
    let moved = dir.path().join("moved");
    fs::rename(&file, &external).unwrap();
    let refuse = || {
        assert!(storage.load(ObjectType::Blob, &id).is_err());
        assert!(storage.store(ObjectType::Blob, &id, data).is_err());
        assert!(storage.list().is_err());
        assert!(storage.gc(&[]).is_err());
    };
    symlink(&external, &file).unwrap();
    refuse();
    fs::remove_file(&file).unwrap();
    fs::hard_link(&external, &file).unwrap();
    refuse();
    fs::remove_file(&file).unwrap();
    rustix::fs::mkfifoat(rustix::fs::CWD, &file, rustix::fs::Mode::RUSR).unwrap();
    refuse();
    fs::remove_file(&file).unwrap();
    fs::rename(&external, &file).unwrap();
    for linked in [bucket, bucket.parent().unwrap()] {
        fs::rename(linked, &moved).unwrap();
        symlink(&moved, linked).unwrap();
        refuse();
        fs::remove_file(linked).unwrap();
        fs::rename(&moved, linked).unwrap();
    }
    assert_eq!(storage.load(ObjectType::Blob, &id).unwrap(), data);
}

#[test]
fn gc_keeps_complete_ids_and_observes_retention() {
    let (dir, storage) = store();
    let keep = raw(&storage, ObjectType::Blob, b"reachable");
    let expired = raw(&storage, ObjectType::Blob, b"expired");
    let recent = raw(&storage, ObjectType::Blob, b"recent");
    let expired_file = fs::File::options()
        .write(true)
        .open(path(dir.path(), &expired))
        .unwrap();
    expired_file
        .set_modified(SystemTime::now() - Duration::from_secs(7200))
        .unwrap();
    drop(expired_file);
    let live = std::slice::from_ref(&keep);
    assert_eq!(
        storage
            .gc_older_than(live, Duration::from_secs(3600))
            .unwrap(),
        1
    );
    assert!(storage.exists(&keep));
    assert!(storage.exists(&recent));
    assert!(!storage.exists(&expired));
    assert_eq!(storage.gc(live).unwrap(), 1);
    assert_eq!(storage.list().unwrap(), vec![keep]);
}

#[test]
fn gc_preflights_corruption_missing_roots_and_unknown_entries() {
    let (dir, storage) = store();
    let valid = raw(&storage, ObjectType::Blob, b"candidate");
    assert!(storage.gc(&[Storage::hash_data(b"missing")]).is_err());
    assert!(storage.exists(&valid));
    let stray = path(dir.path(), &valid).with_file_name("notes.txt");
    fs::write(&stray, b"leave me alone").unwrap();
    assert!(storage.gc(&[]).is_err());
    assert_eq!(fs::read(&stray).unwrap(), b"leave me alone");
    fs::remove_file(&stray).unwrap();
    let corrupt = raw(&storage, ObjectType::Blob, b"bad");
    fs::write(path(dir.path(), &corrupt), b"invalid").unwrap();
    assert!(storage.gc(&[]).is_err());
    assert!(storage.exists(&valid));
}

#[test]
fn blobs_require_exact_metadata_and_lowercase_hex() {
    let (_dir, storage) = store();
    let mut blob = Blob::new(vec![0xab]);
    blob.size = 0;
    assert!(blob.store(&storage).is_err());
    for yaml in [
        "data: ab\nmime_type: text/plain\nsize: 2\n",
        "data: AB\nmime_type: text/plain\nsize: 1\n",
        "data: ab\nmime_type: text/plain\nsize: 01\n",
        "data: ab\nmime_type: image/jpeg\nsize: 1\n",
        "data: ab\nmime_type: text/plain\nsize: 1\nextra: 1\n",
    ] {
        let id = raw(&storage, ObjectType::Blob, yaml.as_bytes());
        assert!(Blob::load(&storage, &id).is_err());
    }
}

#[test]
fn trees_validate_every_path_mode_and_reference() {
    let (_dir, storage) = store();
    let blob_id = Blob::new(vec![42]).store(&storage).unwrap();
    let mut tree = Tree::new();
    for name in [
        "",
        ".",
        "..",
        "a/b",
        "a\\b",
        ".exec",
        ".Git",
        "a\n",
        "a\0",
        &"é".repeat(128),
    ] {
        tree.entries.clear();
        tree.add(name, blob_id.clone(), ObjectType::Blob, 0o100644);
        assert!(tree.store(&storage).is_err(), "{name:?}");
    }
    tree.entries.clear();
    for (kind, mode) in [
        (ObjectType::Tree, 0o100644),
        (ObjectType::Commit, 0o040000),
        (ObjectType::Blob, 0o120000),
    ] {
        tree.add("bin", blob_id.clone(), kind, mode);
        assert!(tree.store(&storage).is_err());
    }
    tree.add("bin", ObjectId::from_hex("abc"), ObjectType::Blob, 0o100755);
    assert!(tree.store(&storage).is_err());
    tree.add("bin", blob_id, ObjectType::Blob, 0o100755);
    let id = tree.store(&storage).unwrap();
    assert_eq!(Tree::load(&storage, &id).unwrap().hash(), id);
    let yaml = serde_yaml::to_string(&tree).unwrap();
    let duplicate = format!("{}{}", yaml, yaml.strip_prefix("entries:\n").unwrap());
    for invalid in [
        duplicate,
        yaml.replace("name: bin", "name: other"),
        format!("{yaml}extra: true\n"),
    ] {
        let id = raw(&storage, ObjectType::Tree, invalid.as_bytes());
        assert!(Tree::load(&storage, &id).is_err());
    }
}

#[test]
fn commits_require_valid_distinct_parents_and_identity() {
    let (_dir, storage) = store();
    let tree = Tree::new().store(&storage).unwrap();
    let author = Person {
        name: "Fixture".into(),
        email: "fixture@example.invalid".into(),
        timestamp: chrono::Utc::now(),
    };
    let mut commit = Commit::initial(tree, author, "First line\n\nMore details • ☕".into());
    let first = commit.store(&storage).unwrap();
    assert_eq!(Commit::load(&storage, &first).unwrap().hash(), first);
    commit.parents = vec![first.clone(), first.clone()];
    assert!(commit.store(&storage).is_err());
    commit.parents = vec![ObjectId::from_hex("not an ID")];
    let id = raw(&storage, ObjectType::Commit, &commit.encode().unwrap());
    assert!(Commit::load(&storage, &id).is_err());
    commit.parents = vec![first];
    commit.author.name.push('\n');
    assert!(commit.store(&storage).is_err());
}

#[test]
#[ignore = "100 MiB release-mode compatibility check"]
fn standalone_large_binary_roundtrip() {
    let (_dir, storage) = store();
    let len = 100 * 1024 * 1024;
    assert!(MAX_BLOB_BYTES >= len);
    let original = Blob::new(vec![0x5a; len]);
    let id = original.store(&storage).unwrap();
    drop(original);
    let decoded = Blob::load(&storage, &id).unwrap();
    assert_eq!(decoded.data.len(), len);
    assert!(decoded.data.iter().all(|b| *b == 0x5a));
}
