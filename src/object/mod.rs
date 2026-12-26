// Copyright (C) MMVIII - MMXXVI Execute Software.  All rights reserved.
//! Object model — Blob, Tree, Commit, and the Object trait.
//!
//! Every object is content-addressable via SHA-256 and stored with zstd compression.

use anyhow::{anyhow, ensure, Context, Result};
use serde::de::{Error, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fmt;

use crate::storage::{Storage, MAX_BLOB_BYTES};

const MAX_REFERENCES: usize = 65_536;

/// A content hash (SHA-256 hex string).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct ObjectId(String);

impl TryFrom<String> for ObjectId {
    type Error = anyhow::Error;

    fn try_from(value: String) -> Result<Self> {
        let id = Self(value);
        id.validate()?;
        Ok(id)
    }
}

impl ObjectId {
    /// Create from raw bytes (32 bytes of SHA-256 output).
    pub fn from_bytes(bytes: &[u8; 32]) -> Self {
        Self(hex::encode(bytes))
    }

    /// Parse an untrusted reference, path component or command-line argument.
    pub fn parse(hex: &str) -> Result<Self> {
        ensure!(hex.len() == 64, "expected a 64-digit SHA-256 object ID");
        Self::try_from(hex.to_owned())
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.0.len() == 64 && self.0.bytes().all(lower_hex),
            "expected a lowercase SHA-256 object ID"
        );
        Ok(())
    }

    /// Legacy constructor for trusted callers. All I/O validates IDs independently.
    /// Use parse for external data.
    pub fn from_hex(hex: &str) -> Self {
        Self(hex.to_string())
    }

    /// The hex string representation.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The first 2 characters (used as directory prefix in storage).
    pub fn prefix(&self) -> &str {
        self.0.get(..2).unwrap_or_default()
    }
}

fn lower_hex(byte: u8) -> bool {
    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
}

impl fmt::Display for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Object type stored in the repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectType {
    Blob,
    Tree,
    Commit,
}

impl fmt::Display for ObjectType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ObjectType::Blob => write!(f, "blob"),
            ObjectType::Tree => write!(f, "tree"),
            ObjectType::Commit => write!(f, "commit"),
        }
    }
}

/// Trait implemented by all object types.
pub trait Object: Serialize + for<'de> Deserialize<'de> {
    /// The object type.
    fn object_type(&self) -> ObjectType;

    /// Validate local metadata. Reference traversal is the repository's responsibility.
    fn validate(&self) -> Result<()> {
        Ok(())
    }

    /// Canonical version 0.1 bytes. Never hash compressed data or the envelope.
    fn encode(&self) -> Result<Vec<u8>> {
        Ok(serde_yaml::to_string(self)?.into_bytes())
    }

    /// Compute the content hash. The built-in object types serialize infallibly.
    fn hash(&self) -> ObjectId {
        Storage::hash_data(&self.encode().expect("failed to serialize object"))
    }

    /// Serialize once so the persisted bytes and their address cannot diverge.
    fn store(&self, storage: &Storage) -> Result<ObjectId> {
        self.validate()?;
        let bytes = self.encode()?;
        let id = Storage::hash_data(&bytes);
        storage.store(self.object_type(), &id, &bytes)?;
        Ok(id)
    }

    /// Load an object of this type from storage.
    fn load(storage: &Storage, id: &ObjectId) -> Result<Self>
    where
        Self: Sized;
}

/// Restrict structured data to the exact schema and encoding Forge emits. This
/// rejects duplicate keys, aliases and hidden extra documents, including when a
/// deserializer would silently collapse them. Raw YAML errors can contain content.
fn load_metadata<T: Object>(storage: &Storage, kind: ObjectType, id: &ObjectId) -> Result<T> {
    let bytes = storage.load(kind, id)?;
    let value: T =
        serde_yaml::from_slice(&bytes).map_err(|_| anyhow!("invalid {kind} metadata in {id}"))?;
    value.validate()?;
    ensure!(
        value.encode()? == bytes,
        "noncanonical {kind} metadata in {id}"
    );
    Ok(value)
}

// ─── Blob ────────────────────────────────────────────────────────────────────

/// A blob stores raw file content (text or binary).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Blob {
    /// Raw file bytes.
    #[serde(with = "serde_bytes")]
    pub data: Vec<u8>,
    /// MIME type (auto-detected).
    pub mime_type: String,
    /// File size in bytes.
    pub size: u64,
}

impl Blob {
    /// Create a blob from raw bytes.
    pub fn new(data: Vec<u8>) -> Self {
        let mime_type = detect_mime_type(&data);
        let size = data.len() as u64;
        Self {
            data,
            mime_type,
            size,
        }
    }
}

/// Detect MIME type from content.
fn detect_mime_type(data: &[u8]) -> String {
    if data.is_empty() {
        return "application/octet-stream".to_string();
    }
    // Check for common binary signatures
    if data.starts_with(b"\x89PNG") {
        "image/png".to_string()
    } else if data.starts_with(b"\xFF\xD8\xFF") {
        "image/jpeg".to_string()
    } else if data.starts_with(b"GIF8") {
        "image/gif".to_string()
    } else if data.starts_with(b"%PDF") {
        "application/pdf".to_string()
    } else if data.starts_with(b"{") || data.starts_with(b"[") {
        "application/json".to_string()
    } else if data.starts_with(b"<?xml") {
        "application/xml".to_string()
    } else if data
        .iter()
        .all(|&b| b > 0x1F || b == 0x09 || b == 0x0A || b == 0x0D)
    {
        "text/plain".to_string()
    } else {
        "application/octet-stream".to_string()
    }
}

impl Object for Blob {
    fn object_type(&self) -> ObjectType {
        ObjectType::Blob
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.data.len() <= MAX_BLOB_BYTES,
            "blob exceeds file size limit"
        );
        ensure!(
            self.size == self.data.len() as u64,
            "blob size does not match its data"
        );
        ensure!(
            self.mime_type == detect_mime_type(&self.data),
            "blob MIME type does not match its data"
        );
        Ok(())
    }

    fn load(storage: &Storage, id: &ObjectId) -> Result<Self> {
        // Parse the fixed 0.1 blob grammar directly. A file may have a 256 MiB
        // scalar. Avoid building a general YAML document or a second hex copy.
        let bytes = storage.load(ObjectType::Blob, id)?;
        let raw = std::str::from_utf8(&bytes).context("invalid blob encoding")?;
        let (data, tail) = raw
            .strip_prefix("data: ")
            .and_then(|s| s.split_once("\nmime_type: "))
            .context("invalid blob data field")?;
        let (mime, size) = tail
            .strip_suffix('\n')
            .and_then(|s| s.split_once("\nsize: "))
            .context("invalid blob metadata")?;
        ensure!(
            mime.len() <= 32 && size.len() <= 9,
            "oversized blob metadata"
        );
        let declared = size.parse::<usize>().context("invalid blob size")?;
        ensure!(
            declared <= MAX_BLOB_BYTES && declared.to_string() == size,
            "invalid blob size"
        );
        let digits = if let Some(quote @ ('\'' | '"')) = data.chars().next() {
            data[1..]
                .strip_suffix(quote)
                .context("invalid quoted blob data")?
        } else {
            ensure!(!data.is_empty(), "missing blob data");
            data
        };
        ensure!(
            digits.len() == 2 * declared && digits.bytes().all(lower_hex),
            "invalid blob hex or size"
        );
        let blob = Self {
            data: hex::decode(digits)?,
            mime_type: mime.to_owned(),
            size: declared as u64,
        };
        blob.validate()?;
        Ok(blob)
    }
}

// ─── Tree ────────────────────────────────────────────────────────────────────

/// A tree entry represents a single file or subdirectory in a tree.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TreeEntry {
    /// Entry name (file or directory name).
    pub name: String,
    /// Object ID of the referenced object.
    pub object_id: ObjectId,
    /// Object type of the referenced object.
    pub object_type: ObjectType,
    /// File mode (e.g., 0100644 for regular file, 040000 for directory).
    pub mode: u32,
}

/// A tree represents a directory structure.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tree {
    /// Entries sorted by name for deterministic hashing.
    #[serde(deserialize_with = "tree_entries")]
    pub entries: BTreeMap<String, TreeEntry>,
}

// Enforce collection bounds while reading, before YAML aliases or repeated
// keys can allocate an oversized map. Apply the same limits to in-memory trees.
fn tree_entries<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, TreeEntry>, D::Error> {
    struct Entries;

    impl<'de> Visitor<'de> for Entries {
        type Value = BTreeMap<String, TreeEntry>;

        fn expecting(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
            fmt.write_str("a map of tree entries")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut entries = BTreeMap::new();
            while let Some((key, entry)) = map.next_entry::<String, TreeEntry>()? {
                if entries.len() == MAX_REFERENCES || key.len() > 255 || key != entry.name {
                    return Err(M::Error::custom("invalid or oversized tree"));
                }
                if entries.insert(key, entry).is_some() {
                    return Err(M::Error::custom("duplicate tree entry"));
                }
            }
            Ok(entries)
        }
    }

    deserializer.deserialize_map(Entries)
}

impl Tree {
    /// Create an empty tree.
    pub fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }

    /// Add or update an entry.
    pub fn add(&mut self, name: &str, object_id: ObjectId, object_type: ObjectType, mode: u32) {
        self.entries.insert(
            name.to_string(),
            TreeEntry {
                name: name.to_string(),
                object_id,
                object_type,
                mode,
            },
        );
    }

    /// Get an entry by name.
    pub fn get(&self, name: &str) -> Option<&TreeEntry> {
        self.entries.get(name)
    }
}

impl Object for Tree {
    fn object_type(&self) -> ObjectType {
        ObjectType::Tree
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.entries.len() <= MAX_REFERENCES,
            "too many entries in a tree"
        );
        for (key, entry) in &self.entries {
            ensure!(
                key == &entry.name
                    && !key.is_empty()
                    && key.len() <= 255
                    && !matches!(key.as_str(), "." | "..")
                    && !key.eq_ignore_ascii_case(".git")
                    && !key.eq_ignore_ascii_case(".exec")
                    && !key.contains(['/', '\\', '\n', '\r', '\0']),
                "invalid or reserved tree entry name"
            );
            entry.object_id.validate()?;
            ensure!(
                matches!(
                    (entry.object_type, entry.mode),
                    (ObjectType::Blob, 0o100644 | 0o100755) | (ObjectType::Tree, 0o040000)
                ),
                "invalid tree entry type or mode"
            );
        }
        Ok(())
    }

    fn load(storage: &Storage, id: &ObjectId) -> Result<Self> {
        load_metadata(storage, ObjectType::Tree, id)
    }
}

// ─── Commit ──────────────────────────────────────────────────────────────────

/// Author or committer information.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Person {
    /// Name.
    pub name: String,
    /// Email.
    pub email: String,
    /// Timestamp.
    pub timestamp: chrono::DateTime<chrono::Utc>,
}

/// Optional AI metadata attached to a commit.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiMetadata {
    /// AI model identifier (e.g., "claude-sonnet-4").
    pub model: Option<String>,
    /// Prompt text.
    pub prompt: Option<String>,
    /// Agent session reference.
    pub session_id: Option<String>,
}

/// A commit represents a snapshot of the repository at a point in time.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Commit {
    /// Hash of the root tree.
    pub tree: ObjectId,
    /// Parent commit hashes (empty for initial commit).
    #[serde(deserialize_with = "parent_ids")]
    pub parents: Vec<ObjectId>,
    /// Author information.
    pub author: Person,
    /// Committer information.
    pub committer: Person,
    /// Commit message.
    pub message: String,
    /// Optional AI metadata.
    pub ai_metadata: Option<AiMetadata>,
}

fn parent_ids<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<ObjectId>, D::Error> {
    struct Parents;

    impl<'de> Visitor<'de> for Parents {
        type Value = Vec<ObjectId>;

        fn expecting(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
            fmt.write_str("a sequence of parent commit IDs")
        }

        fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
            let mut parents = Vec::new();
            while let Some(id) = seq.next_element()? {
                if parents.len() == MAX_REFERENCES {
                    return Err(S::Error::custom("too many commit parents"));
                }
                parents.push(id);
            }
            Ok(parents)
        }
    }

    deserializer.deserialize_seq(Parents)
}

impl Commit {
    /// Create a new commit.
    pub fn new(
        tree: ObjectId,
        parents: Vec<ObjectId>,
        author: Person,
        committer: Person,
        message: String,
        ai_metadata: Option<AiMetadata>,
    ) -> Self {
        Self {
            tree,
            parents,
            author,
            committer,
            message,
            ai_metadata,
        }
    }

    /// Create the initial commit (no parents).
    pub fn initial(tree: ObjectId, author: Person, message: String) -> Self {
        Self::new(tree, vec![], author.clone(), author, message, None)
    }
}

impl Object for Commit {
    fn object_type(&self) -> ObjectType {
        ObjectType::Commit
    }

    fn validate(&self) -> Result<()> {
        self.tree.validate()?;
        ensure!(
            self.parents.len() <= MAX_REFERENCES,
            "too many commit parents"
        );
        let mut parents = HashSet::new();
        for parent in &self.parents {
            parent.validate()?;
            ensure!(parents.insert(parent), "duplicate commit parent");
        }
        for person in [&self.author, &self.committer] {
            ensure!(
                (0..=9999).contains(&chrono::Datelike::year(&person.timestamp)),
                "invalid commit timestamp"
            );
            for field in [&person.name, &person.email] {
                ensure!(
                    !field.trim().is_empty() && !field.chars().any(char::is_control),
                    "invalid commit identity"
                );
            }
        }
        ensure!(
            !self.message.trim().is_empty() && !self.message.contains('\0'),
            "invalid commit message"
        );
        if let Some(ai) = &self.ai_metadata {
            for text in [&ai.model, &ai.prompt, &ai.session_id]
                .into_iter()
                .flatten()
            {
                ensure!(!text.contains('\0'), "invalid AI metadata");
            }
        }
        Ok(())
    }

    fn load(storage: &Storage, id: &ObjectId) -> Result<Self> {
        load_metadata(storage, ObjectType::Commit, id)
    }
}

// ─── serde helpers ───────────────────────────────────────────────────────────

mod serde_bytes {
    use serde::{self, Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(data: &[u8], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&hex::encode(data))
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let hex = String::deserialize(deserializer)?;
        if hex.len() > 2 * super::MAX_BLOB_BYTES || !hex.bytes().all(super::lower_hex) {
            return Err(serde::de::Error::custom("invalid blob hex data"));
        }
        hex::decode(&hex).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Storage;
    use tempfile::TempDir;

    fn test_storage() -> (Storage, TempDir) {
        let dir = TempDir::new().unwrap();
        let storage = Storage::new(dir.path().to_path_buf());
        (storage, dir)
    }

    #[test]
    fn test_blob_hash_consistency() {
        let data = b"hello world".to_vec();
        let blob1 = Blob::new(data.clone());
        let blob2 = Blob::new(data);
        assert_eq!(blob1.hash(), blob2.hash());
    }

    #[test]
    fn test_blob_roundtrip() {
        let (storage, _dir) = test_storage();
        let data = b"hello world".to_vec();
        let blob = Blob::new(data.clone());
        let id = blob.store(&storage).unwrap();
        let loaded = Blob::load(&storage, &id).unwrap();
        assert_eq!(blob.data, loaded.data);
        assert_eq!(blob.mime_type, loaded.mime_type);
    }

    #[test]
    fn test_tree_deterministic_hash() {
        let tree1 = {
            let mut t = Tree::new();
            t.add("b", Storage::hash_data(b"111"), ObjectType::Blob, 0o100644);
            t.add("a", Storage::hash_data(b"222"), ObjectType::Blob, 0o100644);
            t
        };
        let tree2 = {
            let mut t = Tree::new();
            t.add("a", Storage::hash_data(b"222"), ObjectType::Blob, 0o100644);
            t.add("b", Storage::hash_data(b"111"), ObjectType::Blob, 0o100644);
            t
        };
        assert_eq!(tree1.hash(), tree2.hash());
    }

    #[test]
    fn test_commit_roundtrip() {
        let (storage, _dir) = test_storage();
        let tree_id = Storage::hash_data(b"abc123");
        let now = chrono::Utc::now();
        let author = Person {
            name: "Test".to_string(),
            email: "test@example.invalid".to_string(),
            timestamp: now,
        };
        let commit = Commit::initial(tree_id, author, "initial commit".to_string());
        let id = commit.store(&storage).unwrap();
        let loaded = Commit::load(&storage, &id).unwrap();
        assert_eq!(commit.message, loaded.message);
        assert_eq!(commit.tree, loaded.tree);
    }
}
