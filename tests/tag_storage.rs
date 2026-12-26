// Copyright (C) MMVIII - MMXXVI Execute Software. All rights reserved.
use exec_forge::object::{ObjectId, ObjectType};
use exec_forge::tag::{Person, TagStore};
use std::fs;
use tempfile::tempdir;

#[test]
fn annotated_and_lightweight_tags_round_trip_to_their_targets() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("tags");
    let store = TagStore::new(path.clone());
    let id = ObjectId::from_bytes(&[3; 32]);
    assert!(store.list().unwrap().is_empty());
    assert!(!path.exists());
    store.create_lightweight("v1.0", &id).unwrap();
    let tagger = Person {
        name: "Tag fixture".into(),
        email: "test@example.invalid".into(),
        timestamp: chrono::Utc::now(),
    };
    store
        .create_annotated(
            "releases/v2",
            &id,
            ObjectType::Commit,
            Some(tagger.clone()),
            Some("Title\n\nDetails λ".into()),
        )
        .unwrap();
    let store = TagStore::new(path);
    assert_eq!(store.list().unwrap(), ["releases/v2", "v1.0"]);
    assert!(store.get_annotated("v1.0").unwrap().is_none());
    let tag = store.get_annotated("releases/v2").unwrap().unwrap();
    assert_eq!(tag.target_type, ObjectType::Commit);
    assert_eq!(tag.tagger.unwrap().timestamp, tagger.timestamp);
    assert_eq!(tag.message.as_deref(), Some("Title\n\nDetails λ"));
    for name in ["releases/v2", "v1.0"] {
        assert_eq!(store.get(name).unwrap(), id);
        let alternate = ObjectId::from_bytes(&[4; 32]);
        assert!(store.create_lightweight(name, &alternate).is_err());
        assert!(store
            .create_annotated(name, &alternate, ObjectType::Tree, None, None)
            .is_err());
        assert_eq!(store.get(name).unwrap(), id);
        store.delete(name).unwrap();
        assert!(store.get(name).is_err());
    }
    assert!(store.list().unwrap().is_empty());
    store.create_lightweight("releases", &id).unwrap();
}

#[test]
fn malformed_and_unsafe_tags_are_not_accepted() {
    let dir = tempdir().unwrap();
    let store = TagStore::new(dir.path().to_path_buf());
    for name in ["../outside", ".hidden", "bad//ref", "refs/.."] {
        assert!(store
            .create_lightweight(name, &ObjectId::from_bytes(&[1; 32]))
            .is_err());
        assert!(store.get(name).is_err());
        assert!(store.delete(name).is_err());
    }
    assert!(store
        .create_lightweight("invalid", &ObjectId::from_hex("short"))
        .is_err());
    fs::write(dir.path().join("v1"), b"invalid ref\n").unwrap();
    assert!(store.get("v1").is_err());
    assert!(store.list().is_err());
}

#[cfg(unix)]
#[test]
fn linked_tag_files_and_directories_are_refused() {
    use std::os::unix::fs::symlink;
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("tags");
    fs::create_dir(&path).unwrap();
    let store = TagStore::new(path.clone());
    let other = tmp.path().join("other");
    fs::create_dir(&other).unwrap();
    let id = ObjectId::from_bytes(&[1; 32]);
    fs::write(other.join("release"), id.to_string()).unwrap();
    symlink(&other, path.join("series")).unwrap();
    symlink(other.join("release"), path.join("alias")).unwrap();
    assert!(store.get("alias").is_err());
    assert!(store.get("series/release").is_err());
    assert!(store.delete("series/release").is_err());
    assert!(store.create_lightweight("series/next", &id).is_err());
    assert!(store.list().is_err());
    assert!(!other.join("next").exists());
    assert!(other.join("release").is_file());
}
