//! Backend-only deletion authority derived from one complete scan.

use super::model::ScanResult;
use super::store::{open_read_only, read_meta};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// Resolve one existing path into the stable namespace used by scan authority
/// and deletion policy. `dunce` removes Windows verbatim-path prefixes while
/// preserving ordinary disk and UNC paths.
pub fn canonicalize_existing_path(path: &Path) -> io::Result<PathBuf> {
    dunce::canonicalize(path)
}

/// Item kind represented by the scan tree and required at the mutation boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    File,
    Dir,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MetadataKind {
    File,
    Dir,
    Symlink,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ObjectIdentity {
    #[cfg(unix)]
    Unix { device: u64, inode: u64 },
    #[cfg(windows)]
    Windows {
        volume_serial: u64,
        file_id: [u8; 16],
    },
}

/// Metadata fingerprint captured when a completed scan is finalized.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetadataIdentity {
    pub kind: MetadataKind,
    pub metadata_bytes: u64,
    pub modified: (i64, i64),
    pub changed_or_created: (i64, i64),
    pub object: Option<ObjectIdentity>,
}

impl MetadataIdentity {
    /// Volume or filesystem device identifier (`st_dev` on Unix, volume serial
    /// on Windows) used to prevent traversal or deletion from crossing mount
    /// boundaries.
    pub fn device_id(&self) -> Option<u64> {
        match self.object.as_ref()? {
            #[cfg(unix)]
            ObjectIdentity::Unix { device, .. } => Some(*device),
            #[cfg(windows)]
            ObjectIdentity::Windows { volume_serial, .. } => Some(*volume_serial),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AuthorizedItem {
    pub path: PathBuf,
    pub kind: ItemKind,
    pub logical_bytes: u64,
    pub identity: MetadataIdentity,
    pub directory_complete: bool,
    pub permanent_safe: bool,
}

#[derive(Debug, Clone)]
enum AuthorizationSource {
    Memory(Arc<[AuthorizedItem]>),
    Store(PathBuf),
}

/// Outcome classification when re-walking a selected item against the scan snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeValidationError {
    /// Live filesystem state changed since the scan (object metadata, kind, or
    /// directory contents drifted). Callers may skip this item cleanly without
    /// aborting unchanged siblings in the same batch.
    Drift(String),
    /// Authorization, scan-coverage, mount-boundary, or scan-store integrity
    /// failure that must fail closed for the entire batch.
    Fatal(String),
}

impl TreeValidationError {
    pub fn into_message(self) -> String {
        match self {
            Self::Drift(message) | Self::Fatal(message) => message,
        }
    }
}

impl std::fmt::Display for TreeValidationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Drift(message) | Self::Fatal(message) => formatter.write_str(message),
        }
    }
}

/// Latest-only capability set. It never crosses IPC.
#[derive(Debug, Clone)]
pub struct ScanAuthorization {
    scan_id: String,
    /// One sorted, shared path store. Registry leases clone only this `Arc`,
    /// not every path captured during a large scan.
    source: AuthorizationSource,
}

impl ScanAuthorization {
    pub fn from_result(scan_id: String, result: &mut ScanResult) -> Self {
        Self::from_owned_items(scan_id, std::mem::take(&mut result.authorization_items))
    }

    fn from_owned_items(scan_id: String, mut items: Vec<AuthorizedItem>) -> Self {
        items.sort_unstable_by(|left, right| left.path.cmp(&right.path));
        Self {
            scan_id,
            source: AuthorizationSource::Memory(items.into()),
        }
    }

    /// Create an authority that reads identity records from a completed scan
    /// store. The database path is the capability; callers must still match
    /// the latest registry scan id before using it.
    pub fn from_store(scan_id: String, store_path: PathBuf) -> Self {
        Self {
            scan_id,
            source: AuthorizationSource::Store(store_path),
        }
    }

    pub fn scan_id(&self) -> &str {
        &self.scan_id
    }

    /// Open a reusable validation session backed by a single read-only SQLite
    /// connection (or the in-memory slice) so multi-item batches avoid
    /// reopening the store on every item lookup and tree revalidation.
    pub fn open_session(&self) -> Result<AuthorizationSession<'_>, String> {
        match &self.source {
            AuthorizationSource::Memory(items) => Ok(AuthorizationSession {
                authority: self,
                backend: SessionBackend::Memory(items),
            }),
            AuthorizationSource::Store(store_path) => {
                let connection = open_read_only(store_path)?;
                let platform =
                    String::from_utf8(read_meta(&connection, "platform")?).map_err(|error| {
                        format!("scan store platform metadata is not valid UTF-8: {error}")
                    })?;
                Ok(AuthorizationSession {
                    authority: self,
                    backend: SessionBackend::Store {
                        connection,
                        platform,
                    },
                })
            }
        }
    }

    pub fn item(&self, path: &Path) -> Option<AuthorizedItem> {
        self.open_session().ok()?.item(path)
    }

    /// Re-walk a selected directory without following symlinks and prove that
    /// its complete current object set still matches the scan snapshot.
    pub fn validate_item_tree(&self, selected: &AuthorizedItem) -> Result<(), String> {
        self.open_session()?.validate_item_tree(selected)
    }

    #[cfg(test)]
    pub(crate) fn validate_item_tree_receipt(
        &self,
        selected: &AuthorizedItem,
    ) -> Result<TreeValidationReceipt, String> {
        let session = self.open_session()?;
        match &session.backend {
            SessionBackend::Store {
                connection,
                platform,
            } => validate_store_item_tree_receipt(connection, platform, selected),
            SessionBackend::Memory(_) => {
                Err("tree validation receipt requires a disk-backed authority".to_owned())
            }
        }
    }

    fn validate_memory_item_tree(
        &self,
        selected: &AuthorizedItem,
    ) -> Result<(), TreeValidationError> {
        if selected.kind == ItemKind::Dir && !selected.directory_complete {
            return Err(TreeValidationError::Fatal(format!(
                "directory has incomplete scan coverage: {:?}",
                selected.path
            )));
        }

        let items = match &self.source {
            AuthorizationSource::Memory(items) => items,
            AuthorizationSource::Store(_) => unreachable!("store validation is handled above"),
        };
        let expected_count = items
            .iter()
            .filter(|item| item.path == selected.path || item.path.starts_with(&selected.path))
            .count();
        let mut visited = HashSet::new();
        let mut stack = vec![selected.path.clone()];
        let root_device = selected.identity.device_id();
        while let Some(path) = stack.pop() {
            let scanned = self.item(&path).ok_or_else(|| {
                TreeValidationError::Drift(format!("new item appeared after scan: {path:?}"))
            })?;
            let current = read_metadata_identity(&path).map_err(|error| {
                TreeValidationError::Drift(format!("cannot revalidate {path:?}: {error}"))
            })?;
            if root_device.is_some() && current.device_id() != root_device {
                return Err(TreeValidationError::Fatal(format!(
                    "cannot delete across a filesystem mount boundary: {path:?}"
                )));
            }
            if current != scanned.identity {
                return Err(TreeValidationError::Drift(format!(
                    "item identity changed since scan: {path:?}"
                )));
            }
            let current_kind = if current.kind == MetadataKind::Dir {
                ItemKind::Dir
            } else {
                ItemKind::File
            };
            if current_kind != scanned.kind {
                return Err(TreeValidationError::Drift(format!(
                    "item kind changed since scan: {path:?}"
                )));
            }
            if !visited.insert(path.clone()) {
                return Err(TreeValidationError::Fatal(format!(
                    "directory traversal repeated an item: {path:?}"
                )));
            }

            if scanned.kind == ItemKind::Dir {
                let entries = fs::read_dir(&path).map_err(|error| {
                    TreeValidationError::Drift(format!(
                        "cannot revalidate directory {path:?}: {error}"
                    ))
                })?;
                for entry in entries {
                    let entry = entry.map_err(|error| {
                        TreeValidationError::Drift(format!(
                            "cannot revalidate a child of {path:?}: {error}"
                        ))
                    })?;
                    stack.push(entry.path());
                }
            }
        }

        if visited.len() != expected_count {
            return Err(TreeValidationError::Drift(format!(
                "directory contents changed since scan: expected {expected_count} objects, found {}",
                visited.len()
            )));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn from_items(scan_id: &str, items: Vec<AuthorizedItem>) -> Self {
        Self::from_owned_items(scan_id.to_owned(), items)
    }

    #[cfg(test)]
    pub(crate) fn empty(scan_id: &str) -> Self {
        Self::from_items(scan_id, Vec::new())
    }
}

enum SessionBackend<'a> {
    Memory(&'a [AuthorizedItem]),
    Store {
        connection: Connection,
        platform: String,
    },
}

/// Reusable authority session holding one read-only SQLite connection across
/// an entire cleanup preflight and mutation batch.
pub struct AuthorizationSession<'a> {
    authority: &'a ScanAuthorization,
    backend: SessionBackend<'a>,
}

impl AuthorizationSession<'_> {
    pub fn item(&self, path: &Path) -> Option<AuthorizedItem> {
        match &self.backend {
            SessionBackend::Memory(items) => items
                .binary_search_by(|candidate| candidate.path.as_path().cmp(path))
                .ok()
                .map(|index| items[index].clone()),
            SessionBackend::Store {
                connection,
                platform,
            } => load_store_item_with_dir_id(connection, path, platform)
                .ok()
                .flatten()
                .map(|(item, _)| item),
        }
    }

    /// Fast O(1) identity check on the selected root object without a full
    /// recursive subtree walk. Used between preflight and non-mutating
    /// Trash preparation; full [`Self::validate_item_tree`] still runs
    /// immediately before every OS mutation.
    pub fn validate_item_identity(&self, selected: &AuthorizedItem) -> Result<(), String> {
        if selected.kind == ItemKind::Dir && !selected.directory_complete {
            return Err(format!(
                "directory has incomplete scan coverage: {:?}",
                selected.path
            ));
        }
        let current = read_metadata_identity(&selected.path)
            .map_err(|error| format!("cannot revalidate {:?}: {error}", selected.path))?;
        if current != selected.identity {
            return Err(format!(
                "item identity changed since scan: {:?}",
                selected.path
            ));
        }
        let current_kind = if current.kind == MetadataKind::Dir {
            ItemKind::Dir
        } else {
            ItemKind::File
        };
        if current_kind != selected.kind {
            return Err(format!("item kind changed since scan: {:?}", selected.path));
        }
        Ok(())
    }

    /// Re-walk a selected directory without following symlinks and prove that
    /// its complete current object set still matches the scan snapshot.
    pub fn validate_item_tree(&self, selected: &AuthorizedItem) -> Result<(), String> {
        self.validate_item_tree_classified(selected)
            .map_err(TreeValidationError::into_message)
    }

    /// Re-walk a selected item and distinguish live filesystem drift (safe to
    /// skip per item) from fatal coverage, authorization, or mount-boundary
    /// errors (which must fail closed for the whole batch).
    pub fn validate_item_tree_classified(
        &self,
        selected: &AuthorizedItem,
    ) -> Result<(), TreeValidationError> {
        match &self.backend {
            SessionBackend::Store {
                connection,
                platform,
            } => validate_store_item_tree(connection, platform, selected),
            SessionBackend::Memory(_) => self.authority.validate_memory_item_tree(selected),
        }
    }
}

struct RawStoreAuthorizedItem {
    dir_id: Option<i64>,
    path: Option<String>,
    parent_path: Option<String>,
    kind: i64,
    logical_bytes: i64,
    directory_complete: i64,
    permanent_safe: i64,
    metadata_kind: i64,
    metadata_bytes: i64,
    modified_secs: i64,
    modified_nanos: i64,
    changed_secs: i64,
    changed_nanos: i64,
    object_device: Option<Vec<u8>>,
    object_inode: Option<Vec<u8>>,
    object_file_id: Option<Vec<u8>>,
}

fn load_store_item_with_dir_id(
    connection: &Connection,
    path: &Path,
    platform: &str,
) -> Result<Option<(AuthorizedItem, Option<i64>)>, String> {
    let path_text = path.to_string_lossy();
    let raw = connection
        .prepare_cached(
            "SELECT dir_id, path, parent_path, kind, logical_bytes, directory_complete,
                    permanent_safe, metadata_kind, metadata_bytes, modified_secs,
                    modified_nanos, changed_secs, changed_nanos, object_device,
                    object_inode, object_file_id
               FROM entries
              WHERE path = ?1 AND deletion_authorized = 1
              LIMIT 1",
        )
        .map_err(|error| error.to_string())?
        .query_row(params![path_text.as_ref()], raw_store_item_from_row)
        .optional()
        .map_err(|error| error.to_string())?;
    if let Some(raw) = raw {
        let dir_id = raw.dir_id;
        return Ok(Some((
            decode_store_item(raw, platform, None, None)?,
            dir_id,
        )));
    }
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Ok(None);
    };
    let parent_text = parent.to_string_lossy();
    let parent_dir_id: Option<i64> = connection
        .prepare_cached("SELECT dir_id FROM entries WHERE path = ?1 AND kind = 0 LIMIT 1")
        .map_err(|error| error.to_string())?
        .query_row(params![parent_text.as_ref()], |row| row.get(0))
        .optional()
        .map_err(|error| error.to_string())?
        .flatten();
    let Some(parent_dir_id) = parent_dir_id else {
        return Ok(None);
    };
    load_store_child_by_parent(
        connection,
        parent_dir_id,
        parent_text.as_ref(),
        path_text.as_ref(),
        &name.to_string_lossy(),
        platform,
    )
}

fn load_store_child_by_parent(
    connection: &Connection,
    parent_dir_id: i64,
    parent_path: &str,
    child_path: &str,
    child_name: &str,
    platform: &str,
) -> Result<Option<(AuthorizedItem, Option<i64>)>, String> {
    let raw = connection
        .prepare_cached(
            "SELECT dir_id, path, parent_path, kind, logical_bytes, directory_complete,
                    permanent_safe, metadata_kind, metadata_bytes, modified_secs,
                    modified_nanos, changed_secs, changed_nanos, object_device,
                    object_inode, object_file_id
               FROM entries
              WHERE parent_id = ?1 AND name = ?2 AND deletion_authorized = 1
              LIMIT 1",
        )
        .map_err(|error| error.to_string())?
        .query_row(params![parent_dir_id, child_name], raw_store_item_from_row)
        .optional()
        .map_err(|error| error.to_string())?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let dir_id = raw.dir_id;
    Ok(Some((
        decode_store_item(raw, platform, Some(child_path), Some(parent_path))?,
        dir_id,
    )))
}

fn raw_store_item_from_row(row: &Row<'_>) -> rusqlite::Result<RawStoreAuthorizedItem> {
    Ok(RawStoreAuthorizedItem {
        dir_id: row.get(0)?,
        path: row.get(1)?,
        parent_path: row.get(2)?,
        kind: row.get(3)?,
        logical_bytes: row.get(4)?,
        directory_complete: row.get(5)?,
        permanent_safe: row.get(6)?,
        metadata_kind: row.get(7)?,
        metadata_bytes: row.get(8)?,
        modified_secs: row.get(9)?,
        modified_nanos: row.get(10)?,
        changed_secs: row.get(11)?,
        changed_nanos: row.get(12)?,
        object_device: row.get(13)?,
        object_inode: row.get(14)?,
        object_file_id: row.get(15)?,
    })
}

fn decode_store_item(
    raw: RawStoreAuthorizedItem,
    platform: &str,
    fallback_path: Option<&str>,
    fallback_parent_path: Option<&str>,
) -> Result<AuthorizedItem, String> {
    let path = match (raw.path, fallback_path) {
        (Some(path), _) => path,
        (None, Some(path)) => path.to_owned(),
        (None, None) => {
            return Err("scan store authorized entry has no path".to_owned());
        }
    };
    let parent_path = raw
        .parent_path
        .or_else(|| fallback_parent_path.map(str::to_owned));
    validate_metadata_path(&path, "authorized entry path")?;
    if parent_path.is_none() {
        return Err(format!(
            "scan store authorized entry has no parent path: {:?}",
            path
        ));
    }
    validate_parent_path(&path, parent_path.as_deref())?;
    let kind = match raw.kind {
        0 => ItemKind::Dir,
        1 => ItemKind::File,
        value => return Err(format!("scan store has invalid entry kind {value}")),
    };
    let metadata_kind = match raw.metadata_kind {
        0 => MetadataKind::File,
        1 => MetadataKind::Dir,
        2 => MetadataKind::Symlink,
        3 => MetadataKind::Other,
        value => return Err(format!("scan store has invalid metadata kind {value}")),
    };
    let directory_complete = decode_store_bool(raw.directory_complete, "directory completeness")?;
    let permanent_safe = decode_store_bool(raw.permanent_safe, "permanent safety")?;
    let object = decode_store_object_identity(
        platform,
        raw.object_device,
        raw.object_inode,
        raw.object_file_id,
    )?;
    let Some(object) = object else {
        return Err(format!("scan store has no object identity for {:?}", path));
    };
    Ok(AuthorizedItem {
        path: path.into(),
        kind,
        logical_bytes: nonnegative_store_i64(raw.logical_bytes, "logical bytes")?,
        identity: MetadataIdentity {
            kind: metadata_kind,
            metadata_bytes: nonnegative_store_i64(raw.metadata_bytes, "metadata bytes")?,
            modified: (raw.modified_secs, raw.modified_nanos),
            changed_or_created: (raw.changed_secs, raw.changed_nanos),
            object: Some(object),
        },
        directory_complete,
        permanent_safe,
    })
}

fn decode_store_bool(value: i64, label: &str) -> Result<bool, String> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(format!("scan store has invalid {label} value {value}")),
    }
}

fn nonnegative_store_i64(value: i64, label: &str) -> Result<u64, String> {
    u64::try_from(value).map_err(|_| format!("scan store has negative {label}"))
}

pub(crate) fn validate_metadata_path(value: &str, label: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("scan store metadata '{label}' has an empty path"));
    }
    if value.contains('\0') {
        return Err(format!("scan store metadata '{label}' contains a NUL"));
    }
    let path = Path::new(value);
    if !path.is_absolute() {
        return Err(format!(
            "scan store metadata '{label}' is not an absolute path"
        ));
    }
    if path
        .components()
        .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
    {
        return Err(format!(
            "scan store metadata '{label}' contains a dot path component"
        ));
    }
    Ok(())
}

pub(crate) fn validate_parent_path(path: &str, parent: Option<&str>) -> Result<(), String> {
    let expected = Path::new(path)
        .parent()
        .map(|parent| parent.to_string_lossy().into_owned());
    match (expected.as_deref(), parent) {
        (Some(expected), Some(parent)) if expected == parent => Ok(()),
        (_, None) => Ok(()),
        _ => Err(format!(
            "scan store metadata parent path does not match entry path '{path}'"
        )),
    }
}

fn decode_store_u64_blob(value: Option<Vec<u8>>, label: &str) -> Result<Option<u64>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let bytes: [u8; 8] = value
        .try_into()
        .map_err(|_| format!("scan store {label} is not an 8-byte value"))?;
    Ok(Some(u64::from_be_bytes(bytes)))
}

fn decode_store_object_identity(
    platform: &str,
    object_device: Option<Vec<u8>>,
    object_inode: Option<Vec<u8>>,
    object_file_id: Option<Vec<u8>>,
) -> Result<Option<ObjectIdentity>, String> {
    #[cfg(unix)]
    {
        if !matches!(platform, "darwin" | "linux") {
            return Err(format!(
                "scan store platform '{platform}' cannot authorize items on this target"
            ));
        }
        let device = decode_store_u64_blob(object_device, "object device")?;
        let inode = decode_store_u64_blob(object_inode, "object inode")?;
        if object_file_id.is_some() {
            return Err("scan store has a Windows object id on a Unix target".to_owned());
        }
        Ok(device
            .zip(inode)
            .map(|(device, inode)| ObjectIdentity::Unix { device, inode }))
    }

    #[cfg(windows)]
    {
        if platform != "win32" {
            return Err(format!(
                "scan store platform '{platform}' cannot authorize items on this target"
            ));
        }
        if object_inode.is_some() {
            return Err("scan store has a Unix inode on a Windows target".to_owned());
        }
        let volume_serial = decode_store_u64_blob(object_device, "object volume")?;
        let Some(file_id) = object_file_id else {
            return Ok(None);
        };
        let file_id: [u8; 16] = file_id
            .try_into()
            .map_err(|_| "scan store file id is not a 16-byte value".to_owned())?;
        Ok(volume_serial.map(|volume_serial| ObjectIdentity::Windows {
            volume_serial,
            file_id,
        }))
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (platform, object_device, object_inode, object_file_id);
        Ok(None)
    }
}

struct ValidationFrame {
    dir_id: i64,
    path: PathBuf,
    path_text: String,
    entries: fs::ReadDir,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TreeValidationStats {
    expected_count: u64,
    visited_count: u64,
    peak_pending_frames: usize,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TreeValidationReceipt {
    pub expected_count: u64,
    pub visited_count: u64,
    pub peak_pending_frames: usize,
}

fn validate_store_item_tree(
    connection: &Connection,
    platform: &str,
    selected: &AuthorizedItem,
) -> Result<(), TreeValidationError> {
    validate_store_item_tree_inner(connection, platform, selected).map(|_| ())
}

#[cfg(test)]
fn validate_store_item_tree_receipt(
    connection: &Connection,
    platform: &str,
    selected: &AuthorizedItem,
) -> Result<TreeValidationReceipt, String> {
    let stats = validate_store_item_tree_inner(connection, platform, selected)
        .map_err(TreeValidationError::into_message)?;
    Ok(TreeValidationReceipt {
        expected_count: stats.expected_count,
        visited_count: stats.visited_count,
        peak_pending_frames: stats.peak_pending_frames,
    })
}

fn validate_store_item_tree_inner(
    connection: &Connection,
    platform: &str,
    selected: &AuthorizedItem,
) -> Result<TreeValidationStats, TreeValidationError> {
    if selected.kind == ItemKind::Dir && !selected.directory_complete {
        return Err(TreeValidationError::Fatal(format!(
            "directory has incomplete scan coverage: {:?}",
            selected.path
        )));
    }

    let (stored, root_dir_id) = load_store_item_with_dir_id(connection, &selected.path, platform)
        .map_err(TreeValidationError::Fatal)?
        .ok_or_else(|| {
            TreeValidationError::Fatal(format!(
                "path is not authorized by the scan store: {:?}",
                selected.path
            ))
        })?;
    if stored.kind != selected.kind || stored.identity != selected.identity {
        return Err(TreeValidationError::Fatal(format!(
            "scan authority record changed: {:?}",
            selected.path
        )));
    }

    let expected_count = if selected.kind == ItemKind::Dir {
        let dir_id = root_dir_id.ok_or_else(|| {
            TreeValidationError::Fatal(format!(
                "authorized directory is missing its directory id: {:?}",
                selected.path
            ))
        })?;
        store_descendant_count(connection, dir_id).map_err(TreeValidationError::Fatal)?
    } else {
        1
    };
    let root_device = selected.identity.device_id();
    let mut visited_count = 0_u64;
    let mut stack = Vec::new();
    if let Some((dir_id, entries)) = validate_loaded_store_item(
        &selected.path,
        &stored,
        root_dir_id,
        root_device,
        &mut visited_count,
    )? {
        stack.push(ValidationFrame {
            dir_id,
            path_text: selected.path.to_string_lossy().into_owned(),
            path: selected.path.clone(),
            entries,
        });
    }
    let mut peak_pending_frames = stack.len();

    loop {
        let next = {
            let Some(frame) = stack.last_mut() else {
                break;
            };
            frame.entries.next()
        };
        let Some(next) = next else {
            stack.pop();
            continue;
        };
        let (parent_dir_id, parent_path, parent_path_text) = {
            let frame = stack.last().expect("validation frame exists");
            (frame.dir_id, frame.path.clone(), frame.path_text.clone())
        };
        let entry = next.map_err(|error| {
            TreeValidationError::Drift(format!(
                "cannot revalidate a child of {parent_path:?}: {error}"
            ))
        })?;
        let path = entry.path();
        let child_name = entry.file_name();
        let child_path_text = path.to_string_lossy();
        let (scanned, child_dir_id) = load_store_child_by_parent(
            connection,
            parent_dir_id,
            &parent_path_text,
            child_path_text.as_ref(),
            &child_name.to_string_lossy(),
            platform,
        )
        .map_err(TreeValidationError::Fatal)?
        .ok_or_else(|| {
            TreeValidationError::Drift(format!("new item appeared after scan: {path:?}"))
        })?;
        if let Some((dir_id, entries)) = validate_loaded_store_item(
            &path,
            &scanned,
            child_dir_id,
            root_device,
            &mut visited_count,
        )? {
            stack.push(ValidationFrame {
                dir_id,
                path_text: child_path_text.into_owned(),
                path,
                entries,
            });
            peak_pending_frames = peak_pending_frames.max(stack.len());
        }
    }

    if visited_count != expected_count {
        return Err(TreeValidationError::Drift(format!(
            "directory contents changed since scan: expected {expected_count} objects, found {visited_count}"
        )));
    }
    Ok(TreeValidationStats {
        expected_count,
        visited_count,
        peak_pending_frames,
    })
}

fn validate_loaded_store_item(
    path: &Path,
    scanned: &AuthorizedItem,
    dir_id: Option<i64>,
    root_device: Option<u64>,
    visited_count: &mut u64,
) -> Result<Option<(i64, fs::ReadDir)>, TreeValidationError> {
    let current = read_metadata_identity(path).map_err(|error| {
        TreeValidationError::Drift(format!("cannot revalidate {path:?}: {error}"))
    })?;
    if root_device.is_some() && current.device_id() != root_device {
        return Err(TreeValidationError::Fatal(format!(
            "cannot delete across a filesystem mount boundary: {path:?}"
        )));
    }
    if current != scanned.identity {
        return Err(TreeValidationError::Drift(format!(
            "item identity changed since scan: {path:?}"
        )));
    }
    let current_kind = if current.kind == MetadataKind::Dir {
        ItemKind::Dir
    } else {
        ItemKind::File
    };
    if current_kind != scanned.kind {
        return Err(TreeValidationError::Drift(format!(
            "item kind changed since scan: {path:?}"
        )));
    }
    *visited_count = visited_count.checked_add(1).ok_or_else(|| {
        TreeValidationError::Fatal("directory validation count overflow".to_owned())
    })?;

    if scanned.kind == ItemKind::Dir {
        let dir_id = dir_id.ok_or_else(|| {
            TreeValidationError::Fatal(format!(
                "authorized directory is missing its directory id: {path:?}"
            ))
        })?;
        let entries = fs::read_dir(path).map_err(|error| {
            TreeValidationError::Drift(format!("cannot revalidate directory {path:?}: {error}"))
        })?;
        Ok(Some((dir_id, entries)))
    } else {
        Ok(None)
    }
}

fn store_descendant_count(connection: &Connection, root_dir_id: i64) -> Result<u64, String> {
    // Traverse normalized parent_id links so both visible and folded
    // authorized descendants are counted accurately in one indexed CTE.
    // The depth limit guards against infinite loops in a corrupted store.
    let total: i64 = connection
        .prepare_cached(
            "WITH RECURSIVE sub(dir_id, authorized, depth) AS (
                 SELECT dir_id, deletion_authorized, 0
                   FROM entries
                  WHERE dir_id = ?1
                 UNION ALL
                 SELECT e.dir_id, e.deletion_authorized, s.depth + 1
                   FROM entries e
                   JOIN sub s ON e.parent_id = s.dir_id
                  WHERE s.dir_id IS NOT NULL
                    AND s.depth < 1024
             )
             SELECT COUNT(*) FROM sub WHERE authorized = 1",
        )
        .map_err(|error| error.to_string())?
        .query_row(params![root_dir_id], |row| row.get(0))
        .map_err(|error| error.to_string())?;
    nonnegative_store_i64(total, "authorized descendant count")
}

pub fn read_metadata_identity(path: &Path) -> io::Result<MetadataIdentity> {
    let metadata = fs::symlink_metadata(path)?;
    metadata_identity_from_metadata(path, &metadata)
}

pub(crate) fn metadata_identity_from_metadata(
    path: &Path,
    metadata: &fs::Metadata,
) -> io::Result<MetadataIdentity> {
    #[cfg(unix)]
    let _ = path;
    let file_type = metadata.file_type();
    let kind = if file_type.is_symlink() {
        MetadataKind::Symlink
    } else if file_type.is_dir() {
        MetadataKind::Dir
    } else if file_type.is_file() {
        MetadataKind::File
    } else {
        MetadataKind::Other
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        Ok(MetadataIdentity {
            kind,
            metadata_bytes: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed_or_created: (metadata.ctime(), metadata.ctime_nsec()),
            object: Some(ObjectIdentity::Unix {
                device: metadata.dev(),
                inode: metadata.ino(),
            }),
        })
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        Ok(MetadataIdentity {
            kind,
            metadata_bytes: metadata.file_size(),
            modified: (metadata.last_write_time() as i64, 0),
            changed_or_created: (
                metadata.creation_time() as i64,
                metadata.file_attributes() as i64,
            ),
            object: windows_object_identity(path).ok(),
        })
    }
}

#[cfg(any(windows, test))]
pub(crate) fn encode_windows_wide_units(units: &[u16]) -> Vec<u16> {
    const SLASH: u16 = b'/' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    const QUESTION: u16 = b'?' as u16;
    const DOT: u16 = b'.' as u16;
    const COLON: u16 = b':' as u16;
    // Windows legacy directory path limit is 248 UTF-16 code units (MAX_PATH
    // 260 minus an 8.3 filename). Prefix extended-length `\\?\` when paths
    // reach this boundary so raw `CreateFileW` matches `std::fs` long-path
    // behavior.
    const LONG_PATH_THRESHOLD: usize = 248;

    let is_verbatim_or_device = units.len() >= 4
        && units[0] == BACKSLASH
        && units[1] == BACKSLASH
        && (units[2] == QUESTION || units[2] == DOT)
        && units[3] == BACKSLASH;

    if is_verbatim_or_device || units.len() < LONG_PATH_THRESHOLD {
        let mut out = Vec::with_capacity(units.len() + 1);
        out.extend_from_slice(units);
        out.push(0);
        return out;
    }

    let is_unc = units.len() >= 2 && units[0] == BACKSLASH && units[1] == BACKSLASH;
    let is_drive_abs = units.len() >= 3
        && u8::try_from(units[0]).is_ok_and(|b| b.is_ascii_alphabetic())
        && units[1] == COLON
        && (units[2] == BACKSLASH || units[2] == SLASH);

    if is_unc {
        let prefix: [u16; 8] = [
            BACKSLASH,
            BACKSLASH,
            QUESTION,
            BACKSLASH,
            b'U' as u16,
            b'N' as u16,
            b'C' as u16,
            BACKSLASH,
        ];
        let mut out = Vec::with_capacity(prefix.len() + units.len() - 1);
        out.extend_from_slice(&prefix);
        out.extend(
            units[2..]
                .iter()
                .map(|&u| if u == SLASH { BACKSLASH } else { u }),
        );
        out.push(0);
        return out;
    }

    if is_drive_abs {
        let prefix: [u16; 4] = [BACKSLASH, BACKSLASH, QUESTION, BACKSLASH];
        let mut out = Vec::with_capacity(prefix.len() + units.len() + 1);
        out.extend_from_slice(&prefix);
        out.extend(
            units
                .iter()
                .map(|&u| if u == SLASH { BACKSLASH } else { u }),
        );
        out.push(0);
        return out;
    }

    let mut out = Vec::with_capacity(units.len() + 1);
    out.extend_from_slice(units);
    out.push(0);
    out
}

#[cfg(windows)]
pub(crate) fn encode_windows_wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    let units: Vec<u16> = path.as_os_str().encode_wide().collect();
    encode_windows_wide_units(&units)
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_object_identity(path: &Path) -> io::Result<ObjectIdentity> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FileIdInfo, GetFileInformationByHandleEx, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };

    let wide = encode_windows_wide_path(path);
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }

    let mut info = FILE_ID_INFO::default();
    let result = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            (&mut info as *mut FILE_ID_INFO).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    };
    let error = if result == 0 {
        Some(io::Error::last_os_error())
    } else {
        None
    };
    unsafe {
        CloseHandle(handle);
    }
    if let Some(error) = error {
        return Err(error);
    }
    Ok(ObjectIdentity::Windows {
        volume_serial: info.VolumeSerialNumber,
        file_id: info.FileId.Identifier,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::store::StoreQuota;
    use crate::scan::{run_scan, run_scan_to_store, ScanOptions};
    use std::sync::atomic::AtomicBool;
    use tempfile::tempdir;

    fn options(target: PathBuf) -> ScanOptions {
        ScanOptions {
            target,
            stale_secs: 90 * 86_400,
            large_bytes: 1_000,
            preserve_prefixes: Vec::new(),
            now_epoch_secs: 1_700_000_000,
            home_path: String::new(),
            max_entries: 0,
        }
    }

    #[test]
    fn sqlite_authority_matches_memory_and_rejects_changed_trees() {
        let target = tempdir().expect("target directory");
        std::fs::create_dir(target.path().join("cache")).expect("cache directory");
        std::fs::write(target.path().join("cache/item.bin"), [1_u8; 32]).expect("item");
        let target_path = canonicalize_existing_path(target.path()).expect("canonical target");
        let opts = options(target_path.clone());

        let mut memory_result =
            run_scan(&opts, &AtomicBool::new(false), &mut |_| {}).expect("memory scan");
        let memory = ScanAuthorization::from_result("memory".to_owned(), &mut memory_result);

        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("authority.sqlite");
        run_scan_to_store(
            &opts,
            &AtomicBool::new(false),
            &mut |_| {},
            &store_path,
            StoreQuota {
                budget_bytes: 64 * 1024 * 1024,
                protected_reserve_bytes: 0,
            },
        )
        .expect("stored scan");
        let disk = ScanAuthorization::from_store("disk".to_owned(), store_path);

        let directory = target_path.join("cache");
        let memory_item = memory.item(&directory).expect("memory authority");
        let disk_item = disk.item(&directory).expect("sqlite authority");
        assert_eq!(memory_item.kind, disk_item.kind);
        assert_eq!(memory_item.logical_bytes, disk_item.logical_bytes);
        assert_eq!(memory_item.identity, disk_item.identity);
        disk.validate_item_tree(&disk_item)
            .expect("unchanged directory validates");

        std::fs::write(target_path.join("cache/item.bin"), [2_u8; 64]).expect("changed item");
        assert!(disk.validate_item_tree(&disk_item).is_err());
        let session = disk.open_session().expect("session");
        assert!(matches!(
            session.validate_item_tree_classified(&disk_item),
            Err(TreeValidationError::Drift(message)) if message.contains("item identity changed since scan")
        ));

        let mut incomplete = disk_item;
        incomplete.directory_complete = false;
        assert!(matches!(
            session.validate_item_tree_classified(&incomplete),
            Err(TreeValidationError::Fatal(message)) if message.contains("incomplete scan coverage")
        ));
    }

    #[test]
    fn sqlite_authority_validates_wide_directories_with_depth_bounded_frames() {
        let target = tempdir().expect("target directory");
        let wide = target.path().join("wide");
        std::fs::create_dir(&wide).expect("wide directory");
        for index in 0..512 {
            std::fs::write(wide.join(format!("file-{index:04}.bin")), [1_u8; 32])
                .expect("wide file");
        }
        let target_path = canonicalize_existing_path(target.path()).expect("canonical target");
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("wide.sqlite");
        run_scan_to_store(
            &options(target_path.clone()),
            &AtomicBool::new(false),
            &mut |_| {},
            &store_path,
            StoreQuota {
                budget_bytes: 64 * 1024 * 1024,
                protected_reserve_bytes: 0,
            },
        )
        .expect("stored scan");
        let disk = ScanAuthorization::from_store("wide".to_owned(), store_path);
        let item = disk
            .item(&target_path.join("wide"))
            .expect("wide directory authority");

        let receipt = disk
            .validate_item_tree_receipt(&item)
            .expect("wide directory validates");

        assert_eq!(receipt.expected_count, 513);
        assert_eq!(receipt.visited_count, receipt.expected_count);
        assert_eq!(receipt.peak_pending_frames, 1);
    }

    #[test]
    fn encode_windows_wide_units_prefixes_long_drive_and_unc_paths() {
        let decode = |units: Vec<u16>| {
            assert_eq!(units.last(), Some(&0));
            String::from_utf16(&units[..units.len() - 1]).expect("valid UTF-16")
        };

        let short = r"C:\Users\demo\cache";
        let short_units: Vec<u16> = short.encode_utf16().collect();
        assert_eq!(decode(encode_windows_wide_units(&short_units)), short);

        let long_drive = format!(r"C:\Users\demo\{}\file.bin", "d00\\".repeat(70));
        let long_drive_units: Vec<u16> = long_drive.encode_utf16().collect();
        assert_eq!(
            decode(encode_windows_wide_units(&long_drive_units)),
            format!(r"\\?\{long_drive}")
        );

        let long_unc = format!(r"\\server\share\{}\file.bin", "d00\\".repeat(70));
        let long_unc_units: Vec<u16> = long_unc.encode_utf16().collect();
        assert_eq!(
            decode(encode_windows_wide_units(&long_unc_units)),
            format!(r"\\?\UNC\{}", &long_unc[2..])
        );

        let already_verbatim = format!(r"\\?\C:\Users\demo\{}", "d00\\".repeat(70));
        let verbatim_units: Vec<u16> = already_verbatim.encode_utf16().collect();
        assert_eq!(
            decode(encode_windows_wide_units(&verbatim_units)),
            already_verbatim
        );
    }
}
