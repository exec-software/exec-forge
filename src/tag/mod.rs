//! Lightweight refs and complete annotated tags live under .exec/tags.
//! Copyright (C) MMVIII - MMXXVI Execute Software. All rights reserved.

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{validate_ref_name, Directory};
pub use crate::object::Person;
use crate::object::{ObjectId, ObjectType};

const MAX_TAG: usize = 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tag {
    pub name: String,
    pub target: ObjectId,
    pub target_type: ObjectType,
    pub tagger: Option<Person>,
    pub message: Option<String>,
}

impl Tag {
    fn validate(&self, name: &str) -> Result<()> {
        ensure!(self.name == name, "tag name does not match reference");
        ObjectId::parse(self.target.as_str())?;
        if let Some(person) = &self.tagger {
            for field in [&person.name, &person.email] {
                ensure!(
                    !field.trim().is_empty() && !field.chars().any(char::is_control),
                    "invalid tagger identity"
                );
            }
        }
        ensure!(
            !self.message.as_deref().is_some_and(|m| m.contains('\0')),
            "invalid tag message"
        );
        Ok(())
    }
}

/// Repository callers hold the writer lock while resolving a target and creating or
/// deleting its tag. Publication itself never replaces another writer's tag.
pub struct TagStore {
    tags_dir: PathBuf,
}

impl TagStore {
    pub fn new(tags_dir: PathBuf) -> Self {
        Self { tags_dir }
    }

    fn location<'a>(&self, name: &'a str, create: bool) -> Result<(Directory, &'a str)> {
        validate_ref_name(name)?;
        let (parents, leaf) = name.rsplit_once('/').unwrap_or(("", name));
        let dir =
            Directory::open(&self.tags_dir.join(parents), create)?.context("tag not found")?;
        Ok((dir, leaf))
    }

    pub fn create_lightweight(&self, name: &str, target: &ObjectId) -> Result<()> {
        ObjectId::parse(target.as_str())?;
        let (dir, leaf) = self.location(name, true)?;
        dir.publish(leaf, format!("{target}\n").as_bytes(), false)
            .context("could not create lightweight tag")
    }

    pub fn create_annotated(
        &self,
        name: &str,
        target: &ObjectId,
        target_type: ObjectType,
        tagger: Option<Person>,
        message: Option<String>,
    ) -> Result<()> {
        let tag = Tag {
            name: name.into(),
            target: target.clone(),
            target_type,
            tagger,
            message,
        };
        tag.validate(name)?;
        let data = serde_yaml::to_string(&tag)?;
        ensure!(data.len() <= MAX_TAG, "tag annotation exceeds size limit");
        let (dir, leaf) = self.location(name, true)?;
        dir.publish(leaf, data.as_bytes(), false)
            .context("could not create annotated tag")
    }

    fn read(&self, name: &str) -> Result<(ObjectId, Option<Tag>)> {
        let (dir, leaf) = self.location(name, false)?;
        let data = dir.read(leaf, MAX_TAG)?.context("tag not found")?;
        let text = std::str::from_utf8(&data).context("invalid tag encoding")?;
        let line = text.strip_suffix('\n').unwrap_or(text);
        if !line.contains('\n') && line.len() == 64 {
            return Ok((ObjectId::parse(line)?, None));
        }
        let tag: Tag =
            serde_yaml::from_slice(&data).map_err(|_| anyhow::anyhow!("invalid annotated tag"))?;
        tag.validate(name)?;
        Ok((tag.target.clone(), Some(tag)))
    }

    /// Resolve either representation directly to its target, including for GC roots.
    pub fn get(&self, name: &str) -> Result<ObjectId> {
        Ok(self.read(name)?.0)
    }

    /// None means an existing lightweight tag. Missing or malformed tags are errors.
    pub fn get_annotated(&self, name: &str) -> Result<Option<Tag>> {
        Ok(self.read(name)?.1)
    }

    pub fn list(&self) -> Result<Vec<String>> {
        let mut names = Vec::new();
        let Some(root) = Directory::open(&self.tags_dir, false)? else {
            return Ok(names);
        };
        for entry in walkdir::WalkDir::new(&root.path).min_depth(1) {
            let entry = entry?;
            if entry.file_type().is_dir() {
                continue;
            }
            ensure!(entry.file_type().is_file(), "invalid tag file");
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(".forge-pending-")
            {
                continue;
            }
            let path = entry.path().strip_prefix(&root.path)?;
            let name = path
                .to_str()
                .context("invalid tag encoding")?
                .replace(std::path::MAIN_SEPARATOR, "/");
            self.read(&name)?;
            names.push(name);
        }
        names.sort();
        Ok(names)
    }

    pub fn delete(&self, name: &str) -> Result<()> {
        let (dir, leaf) = self.location(name, false)?;
        dir.read(leaf, MAX_TAG)?.context("tag not found")?;
        fs::remove_file(dir.path.join(leaf))?;
        dir.sync()?;
        // A later tag named "v1" must work after removing the last tag below "v1/".
        let mut relative = Path::new(name);
        while let Some(parent) = relative.parent().filter(|p| !p.as_os_str().is_empty()) {
            let ancestor = parent.parent().context("invalid tag directory")?;
            let Some(dir) = Directory::open(&self.tags_dir.join(ancestor), false)? else {
                break;
            };
            match fs::remove_dir(
                dir.path
                    .join(parent.file_name().context("invalid tag name")?),
            ) {
                Ok(()) => dir.sync()?,
                Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => break,
                Err(e) => return Err(e.into()),
            }
            relative = parent;
        }
        Ok(())
    }
}
