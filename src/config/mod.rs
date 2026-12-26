//! Layered configuration. Repository overrides never copy the user's global settings.
//! Copyright (C) MMVIII - MMXXVI Execute Software. All rights reserved.

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const MAX_CONFIG: usize = 64 * 1024;
const CONFIG: &str = "config.yaml";

/// Names are relative to a ref namespace. Separate components allow e.g. release/v2.
pub fn validate_ref_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.len() <= 1024
            && !name.starts_with('-')
            && !matches!(name, "HEAD" | "@")
            && !name.contains("..")
            && !name.contains("@{")
            && !name
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || "~^:?*[\\<>|\"".contains(c)),
        "invalid reference name"
    );
    // Full object IDs take precedence over names during revision lookup.
    ensure!(
        crate::object::ObjectId::parse(name).is_err(),
        "object IDs are reserved"
    );
    for part in name.split('/') {
        ensure!(
            !part.is_empty()
                && part.len() <= 255
                && !part.starts_with('.')
                && !part.ends_with('.')
                && !part.ends_with(".lock"),
            "invalid reference component"
        );
    }
    Ok(())
}

/// A metadata directory used for both refs and configuration. Keep the handle alive
/// across reads and publication, including between temporary-file creation and rename.
pub(crate) struct Directory {
    pub(crate) path: PathBuf,
    #[cfg(unix)]
    handle: File,
}

impl Directory {
    pub(crate) fn open(path: &Path, create: bool) -> Result<Option<Self>> {
        #[cfg(unix)]
        {
            let handle = match crate::storage::open_dir(path, create) {
                Ok(dir) => dir,
                Err(error)
                    if !create
                        && error
                            .downcast_ref::<io::Error>()
                            .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
                {
                    return Ok(None)
                }
                Err(error) => return Err(error),
            };
            #[cfg(target_os = "linux")]
            let path = {
                use std::os::fd::AsRawFd;
                PathBuf::from(format!("/proc/self/fd/{}", handle.as_raw_fd()))
            };
            #[cfg(not(target_os = "linux"))]
            let path = path.to_path_buf();
            Ok(Some(Self { path, handle }))
        }
        #[cfg(not(unix))]
        {
            let mut checked = PathBuf::new();
            for component in path.components() {
                checked.push(component);
                match fs::symlink_metadata(&checked) {
                    Ok(info) => ensure!(info.is_dir(), "invalid metadata directory"),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        if !create {
                            return Ok(None);
                        }
                        fs::create_dir(&checked)?;
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            Ok(Some(Self { path: checked }))
        }
    }

    pub(crate) fn create(path: &Path) -> Result<Self> {
        Self::open(path, true)?.context("cannot create metadata directory")
    }

    fn regular_file(&self, name: &str, lock: bool) -> Result<Option<File>> {
        let path = self.path.join(name);
        match fs::symlink_metadata(&path) {
            Ok(info) => ensure!(info.is_file(), "metadata must be a regular file"),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if !lock {
                    return Ok(None);
                }
            }
            Err(e) => return Err(e.into()),
        }
        let mut options = OpenOptions::new();
        options.read(true).write(lock).create(lock);
        #[cfg(unix)]
        {
            use rustix::fs::OFlags;
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
        }
        let file = options.open(path)?;
        let info = file.metadata()?;
        ensure!(info.is_file(), "invalid metadata file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(info.nlink() == 1, "linked metadata file");
        }
        Ok(Some(file))
    }

    pub(crate) fn read(&self, name: &str, limit: usize) -> Result<Option<Vec<u8>>> {
        let Some(file) = self.regular_file(name, false)? else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= limit, "metadata exceeds size limit");
        Ok(Some(bytes))
    }

    pub(crate) fn publish(&self, name: &str, data: &[u8], replace: bool) -> Result<()> {
        let mut file = tempfile::Builder::new()
            .prefix(".forge-pending-")
            .tempfile_in(&self.path)?;
        file.write_all(data)?;
        file.as_file().sync_all()?;
        let path = self.path.join(name);
        // Drop any unpersisted tempfile while the pinned directory is still open.
        if replace {
            file.persist(path).map_err(|failure| failure.error)?;
        } else {
            file.persist_noclobber(path)
                .map_err(|failure| failure.error)?;
        }
        self.sync()
    }

    pub(crate) fn sync(&self) -> Result<()> {
        #[cfg(unix)]
        self.handle.sync_all()?;
        Ok(())
    }
}

/// Values used by repository operations after merging both scopes.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub user_name: Option<String>,
    pub user_email: Option<String>,
    pub default_branch: String,
    pub editor: Option<String>,
    pub compression_level: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            user_name: None,
            user_email: None,
            default_branch: "main".into(),
            editor: None,
            compression_level: 3,
        }
    }
}

/// Keep absence distinct from explicitly setting a value back to its built-in default.
#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Layer {
    #[serde(skip_serializing_if = "Option::is_none")]
    user_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    user_email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    editor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    compression_level: Option<u32>,
}

impl Layer {
    fn read(dir: &Directory) -> Result<Self> {
        let Some(bytes) = dir.read(CONFIG, MAX_CONFIG)? else {
            return Ok(Self::default());
        };
        ensure!(
            !bytes.iter().all(u8::is_ascii_whitespace),
            "empty configuration"
        );
        let layer: Self = serde_yaml::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("invalid configuration YAML"))?;
        layer.validate()?;
        Ok(layer)
    }

    fn validate(&self) -> Result<()> {
        for value in [&self.user_name, &self.user_email, &self.editor]
            .into_iter()
            .flatten()
        {
            ensure!(
                !value.trim().is_empty() && !value.chars().any(char::is_control),
                "configuration values must be nonempty, single-line text"
            );
        }
        if let Some(branch) = &self.default_branch {
            validate_ref_name(branch)?;
        }
        if let Some(level) = self.compression_level {
            ensure!(
                (1..=22).contains(&level),
                "compression must be from 1 through 22"
            );
        }
        Ok(())
    }

    fn apply(self, base: &mut Config) {
        if self.user_name.is_some() {
            base.user_name = self.user_name;
        }
        if self.user_email.is_some() {
            base.user_email = self.user_email;
        }
        if self.editor.is_some() {
            base.editor = self.editor;
        }
        if let Some(value) = self.default_branch {
            base.default_branch = value;
        }
        if let Some(value) = self.compression_level {
            base.compression_level = value;
        }
    }

    fn set(&mut self, key: &str, value: &str) -> Result<()> {
        match key {
            "user.name" => self.user_name = Some(value.to_owned()),
            "user.email" => self.user_email = Some(value.to_owned()),
            "branch.default" => self.default_branch = Some(value.to_owned()),
            "core.editor" => self.editor = Some(value.to_owned()),
            "core.compression" => {
                self.compression_level = Some(value.parse().context("invalid compression level")?)
            }
            _ => bail!("unknown configuration key"),
        }
        self.validate()
    }

    fn update(path: &Path, update: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        let dir = Directory::create(path)?;
        let lock = dir
            .regular_file(".config.lock", true)?
            .context("missing configuration lock")?;
        lock.lock()?;
        let mut local = Self::read(&dir)?;
        update(&mut local)?;
        local.validate()?;
        let encoded = serde_yaml::to_string(&local)?;
        ensure!(
            encoded.len() <= MAX_CONFIG,
            "configuration exceeds size limit"
        );
        dir.publish(CONFIG, encoded.as_bytes(), true)
    }
}

fn global_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(".exec"))
}

impl Config {
    pub fn load(exec_dir: &Path) -> Result<Self> {
        let mut config = Self::load_global()?;
        if let Some(dir) = Directory::open(exec_dir, false)? {
            Layer::read(&dir)
                .context("cannot load repository configuration")?
                .apply(&mut config);
        }
        Ok(config)
    }

    pub fn load_global() -> Result<Self> {
        let mut config = Self::default();
        if let Some(path) = global_dir() {
            if let Some(dir) = Directory::open(&path, false)? {
                Layer::read(&dir)
                    .context("cannot load global configuration")?
                    .apply(&mut config);
            }
        }
        Ok(config)
    }

    /// Update a single repository setting without serializing inherited personal data.
    pub fn set_local(exec_dir: &Path, key: &str, value: &str) -> Result<()> {
        Layer::update(exec_dir, |layer| layer.set(key, value))
    }

    pub fn set_global(key: &str, value: &str) -> Result<()> {
        let path = global_dir().context("an absolute HOME is required for global configuration")?;
        Self::set_local(&path, key, value)
    }

    /// Explicitly save a complete config. For CLI edits use set_local instead.
    pub fn save(&self, exec_dir: &Path) -> Result<()> {
        Layer::update(exec_dir, |layer| {
            *layer = Layer {
                user_name: self.user_name.clone(),
                user_email: self.user_email.clone(),
                default_branch: Some(self.default_branch.clone()),
                editor: self.editor.clone(),
                compression_level: Some(self.compression_level),
            };
            Ok(())
        })
    }

    pub fn set(&mut self, key: &str, value: &str) -> Result<()> {
        let mut change = Layer::default();
        change.set(key, value)?;
        change.apply(self);
        Ok(())
    }

    pub fn get(&self, key: &str) -> Result<String> {
        Ok(match key {
            "user.name" => self.user_name.clone().unwrap_or_default(),
            "user.email" => self.user_email.clone().unwrap_or_default(),
            "branch.default" => self.default_branch.clone(),
            "core.editor" => self.editor.clone().unwrap_or_default(),
            "core.compression" => self.compression_level.to_string(),
            _ => bail!("unknown configuration key"),
        })
    }
}
