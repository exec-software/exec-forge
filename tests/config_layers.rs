// Copyright (C) MMVIII - MMXXVI Execute Software. All rights reserved.
use exec_forge::config::{validate_ref_name, Config};
use std::fs;
use tempfile::tempdir;

#[test]
fn invalid_updates_leave_the_previous_configuration_intact() {
    let mut cfg = Config::default();
    cfg.set("user.name", "Fixture").unwrap();
    assert_eq!(cfg.get("user.name").unwrap(), "Fixture");
    for (key, bad) in [
        ("user.name", "two\nnames"),
        ("user.email", ""),
        ("core.editor", "\0"),
        ("core.compression", "23"),
        ("core.compression", "0"),
        ("branch.default", "../elsewhere"),
        ("unknown", "value"),
    ] {
        let old = cfg.clone();
        assert!(cfg.set(key, bad).is_err());
        assert_eq!(cfg, old);
    }
    assert!(cfg.get("unknown").is_err());
}

#[test]
fn missing_configuration_is_created_but_malformed_input_is_not_overwritten() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    Config::set_local(dir.path(), "core.compression", "22").unwrap();
    Config::set_local(dir.path(), "branch.default", "release/one").unwrap();
    let content = fs::read_to_string(&path).unwrap();
    assert!(!content.contains("user_name"));
    let saved: Config = serde_yaml::from_str(&content).unwrap();
    assert_eq!(saved.compression_level, 22);
    assert_eq!(saved.default_branch, "release/one");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
    }
    for bad in [
        "",
        "wrong: 1",
        "compression_level: 99",
        "user_name: [",
        "user_email: a\nuser_email: b",
    ] {
        fs::write(&path, bad).unwrap();
        assert!(Config::set_local(dir.path(), "user.name", "Fixture").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), bad);
    }
}

#[test]
fn distinct_concurrent_edits_both_persist() {
    let dir = tempdir().unwrap();
    std::thread::scope(|scope| {
        for (key, value) in [("core.compression", "8"), ("user.name", "Fixture")] {
            let path = dir.path();
            scope.spawn(move || Config::set_local(path, key, value).unwrap());
        }
    });
    let saved: Config =
        serde_yaml::from_slice(&fs::read(dir.path().join("config.yaml")).unwrap()).unwrap();
    assert_eq!(saved.compression_level, 8);
    assert_eq!(saved.user_name.as_deref(), Some("Fixture"));
}

#[test]
fn branch_and_tag_names_are_relative_nonempty_components() {
    for ok in ["main", "v1.0", "topic/issue-1", "feature/λ"] {
        validate_ref_name(ok).unwrap();
    }
    assert!(validate_ref_name(&"a".repeat(64)).is_err());
    validate_ref_name(&format!("release/{}", "a".repeat(64))).unwrap();
    for name in [
        "",
        "/",
        "/a",
        "../b",
        ".",
        "topic/..",
        "main.lock",
        "foo//bar",
        "a/./b",
        "HEAD",
        "a\\b",
        "a\nb",
        ".exec",
        "topic/hidden.",
        "x:y",
        "-option",
        "x@{a",
    ] {
        assert!(validate_ref_name(name).is_err(), "{name:?}");
    }
}

#[cfg(unix)]
#[test]
fn linked_config_is_never_read_or_replaced() {
    use std::os::unix::fs::symlink;
    let dir = tempdir().unwrap();
    let elsewhere = dir.path().join("original");
    fs::write(&elsewhere, "user_name: Protected\n").unwrap();
    let link = dir.path().join("config.yaml");
    symlink(&elsewhere, &link).unwrap();
    assert!(Config::set_local(dir.path(), "user.name", "Fixture").is_err());
    assert!(link.is_symlink());
    assert_eq!(
        fs::read_to_string(&elsewhere).unwrap(),
        "user_name: Protected\n"
    );
}
