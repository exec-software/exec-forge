// Copyright (C) MMVIII - MMXXVI Execute Software. All rights reserved.
use exec_forge::diff::{Diff, FileChange};
use exec_forge::object::{Blob, Object, ObjectId, ObjectType, Tree};
use exec_forge::storage::Storage;
use tempfile::tempdir;

fn leaf(storage: &Storage, name: &str, data: &[u8], mode: u32) -> Tree {
    let mut tree = Tree::new();
    tree.add(
        name,
        Blob::new(data.to_vec()).store(storage).unwrap(),
        ObjectType::Blob,
        mode,
    );
    tree
}

fn nested(storage: &Storage, name: &str, tree: &Tree) -> Tree {
    let mut parent = Tree::new();
    parent.add(
        name,
        tree.store(storage).unwrap(),
        ObjectType::Tree,
        0o040000,
    );
    parent
}

#[test]
fn nested_file_directory_transitions_include_every_leaf_in_both_directions() {
    let tmp = tempdir().unwrap();
    let storage = Storage::new(tmp.path().join("objects"));
    let old = nested(
        &storage,
        "src",
        &leaf(&storage, "item", b"before\n", 0o100644),
    );
    let child = leaf(&storage, "leaf", b"after\n", 0o100755);
    let new = nested(&storage, "src", &nested(&storage, "item", &child));
    for (a, b, expected) in [
        (&old, &new, ["D  src/item", "A  src/item/leaf"]),
        (&new, &old, ["D  src/item/leaf", "A  src/item"]),
    ] {
        let diff = Diff::compute(a, b, &storage).unwrap();
        assert_eq!(
            diff.changes
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            expected
        );
        let text = diff.to_string();
        assert!(text.contains("--- /dev/null"));
        assert!(text.contains("+++ /dev/null"));
    }
}

#[test]
fn binary_changes_are_visible_without_disclosing_bytes() {
    let tmp = tempdir().unwrap();
    let storage = Storage::new(tmp.path().join("objects"));
    let a = leaf(&storage, "fixture", b"binary\0body", 0o100644);
    let b = leaf(&storage, "fixture", &[255, 254, 0, 1], 0o100644);
    let empty = Tree::new();
    for (before, after) in [(&a, &b), (&empty, &a), (&b, &empty)] {
        let out = Diff::compute(before, after, &storage).unwrap().to_string();
        assert!(out.contains("Binary files"));
        assert!(out.contains("fixture"));
        assert!(!out.contains("body"));
    }
}

#[test]
fn mode_only_and_text_changes_have_named_patches() {
    let tmp = tempdir().unwrap();
    let storage = Storage::new(tmp.path().join("objects"));
    let a = leaf(&storage, "run", b"one\n", 0o100644);
    let b = leaf(&storage, "run", b"one\n", 0o100755);
    let c = leaf(&storage, "run", b"two\n", 0o100755);
    assert!(Diff::compute(&a, &a, &storage).unwrap().is_empty());
    let mode = Diff::compute(&a, &b, &storage).unwrap();
    assert!(matches!(
        mode.changes[0],
        FileChange::Modified {
            old_mode: 0o100644,
            new_mode: 0o100755,
            ..
        }
    ));
    let summary = mode.to_string();
    assert!(summary.contains("old mode 100644\nnew mode 100755"));
    assert!(!summary.contains("Binary"));
    let text = Diff::compute(&a, &c, &storage).unwrap().to_string();
    assert!(text.contains("--- a/run\n+++ b/run\n"));
    assert!(text.contains("-one\n+two\n"));
}

#[test]
fn missing_blob_or_tree_is_an_error() {
    let tmp = tempdir().unwrap();
    let storage = Storage::new(tmp.path().join("objects"));
    let valid = leaf(&storage, "file", b"ok", 0o100644);
    for (kind, mode) in [(ObjectType::Tree, 0o040000), (ObjectType::Blob, 0o100644)] {
        let mut broken = Tree::new();
        broken.add("file", ObjectId::from_bytes(&[8; 32]), kind, mode);
        assert!(Diff::compute(&valid, &broken, &storage).is_err());
        assert!(Diff::compute(&broken, &Tree::new(), &storage).is_err());
    }
}

#[test]
fn terminal_paths_are_escaped_and_machine_paths_are_preserved() {
    let tmp = tempdir().unwrap();
    let storage = Storage::new(tmp.path().join("objects"));
    let name = "test\tfile\x1b[0m";
    let old = leaf(&storage, name, b"before\r\n", 0o100644);
    let new = leaf(&storage, name, b"after\r\n", 0o100644);
    let empty = Tree::new();
    for (a, b) in [(&empty, &old), (&new, &empty), (&old, &new)] {
        let diff = Diff::compute(a, b, &storage).unwrap();
        assert_eq!(
            serde_json::to_value(&diff).unwrap()["changes"][0]["path"],
            name
        );
        for output in [diff.to_string(), diff.changes[0].to_string()] {
            assert!(!output.contains(['\x1b', '\t']));
            assert!(output.contains("test\\tfile"));
        }
        assert!(!diff.to_string().contains("Binary"));
    }
    for bytes in ["\u{009b}31m", "text\roverwrite", "\x1b[0m"] {
        let special = leaf(&storage, "control", bytes.as_bytes(), 0o100644);
        let diff = Diff::compute(&empty, &special, &storage).unwrap();
        assert!(diff.to_string().contains("Binary files"));
        assert!(!diff.to_string().contains(bytes));
    }
}

#[test]
fn deep_diff_reports_excessive_paths() {
    let tmp = tempdir().unwrap();
    let storage = Storage::new(tmp.path().join("objects"));
    let name = "d".repeat(255);
    let mut tree = leaf(&storage, "file", b"body", 0o100644);
    for _ in 0..16 {
        tree = nested(&storage, &name, &tree);
    }
    let err = Diff::compute(&Tree::new(), &tree, &storage).unwrap_err();
    assert!(err.to_string().contains("path limit"));
}
