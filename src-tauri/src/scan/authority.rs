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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataKind {
    File,
    Dir,
    Symlink,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataIdentity {
    pub kind: MetadataKind,
    pub metadata_bytes: u64,
    pub modified: (i64, i64),
    pub changed_or_created: (i64, i64),
    pub object: Option<ObjectIdentity>,
}

#[derive(Debug, Clone)]
pub struct AuthorizedItem {
    pub path: PathBuf,
    pub kind: ItemKind,
    pub logical_bytes: u64,
    pub identity: MetadataIdentity,
    pub directory_complete: bool,
}

#[derive(Debug, Clone)]
enum AuthorizationSource {
    Memory(Arc<[AuthorizedItem]>),
    Store(PathBuf),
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

    pub fn item(&self, path: &Path) -> Option<AuthorizedItem> {
        match &self.source {
            AuthorizationSource::Memory(items) => items
                .binary_search_by(|candidate| candidate.path.as_path().cmp(path))
                .ok()
                .map(|index| items[index].clone()),
            AuthorizationSource::Store(store_path) => {
                let connection = open_read_only(store_path).ok()?;
                load_store_item(&connection, path).ok().flatten()
            }
        }
    }

    /// Re-walk a selected directory without following symlinks and prove that
    /// its complete current object set still matches the scan snapshot.
    pub fn validate_item_tree(&self, selected: &AuthorizedItem) -> Result<(), String> {
        if let AuthorizationSource::Store(store_path) = &self.source {
            return validate_store_item_tree(store_path, selected);
        }

        self.validate_memory_item_tree(selected)
    }

    #[cfg(test)]
    pub(crate) fn validate_item_tree_receipt(
        &self,
        selected: &AuthorizedItem,
    ) -> Result<TreeValidationReceipt, String> {
        match &self.source {
            AuthorizationSource::Store(store_path) => {
                validate_store_item_tree_receipt(store_path, selected)
            }
            AuthorizationSource::Memory(_) => {
                Err("tree validation receipt requires a disk-backed authority".to_owned())
            }
        }
    }

    fn validate_memory_item_tree(&self, selected: &AuthorizedItem) -> Result<(), String> {
        if selected.kind == ItemKind::Dir && !selected.directory_complete {
            return Err(format!(
                "directory has incomplete scan coverage: {:?}",
                selected.path
            ));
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
        while let Some(path) = stack.pop() {
            let scanned = self
                .item(&path)
                .ok_or_else(|| format!("new item appeared after scan: {path:?}"))?;
            let current = read_metadata_identity(&path)
                .map_err(|error| format!("cannot revalidate {path:?}: {error}"))?;
            if current != scanned.identity {
                return Err(format!("item identity changed since scan: {path:?}"));
            }
            let current_kind = if current.kind == MetadataKind::Dir {
                ItemKind::Dir
            } else {
                ItemKind::File
            };
            if current_kind != scanned.kind {
                return Err(format!("item kind changed since scan: {path:?}"));
            }
            if !visited.insert(path.clone()) {
                return Err(format!("directory traversal repeated an item: {path:?}"));
            }

            if scanned.kind == ItemKind::Dir {
                let entries = fs::read_dir(&path)
                    .map_err(|error| format!("cannot revalidate directory {path:?}: {error}"))?;
                for entry in entries {
                    let entry = entry.map_err(|error| {
                        format!("cannot revalidate a child of {path:?}: {error}")
                    })?;
                    stack.push(entry.path());
                }
            }
        }

        if visited.len() != expected_count {
            return Err(format!(
                "directory contents changed since scan: expected {expected_count} objects, found {}",
                visited.len()
            ));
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

struct RawStoreAuthorizedItem {
    path: String,
    parent_path: Option<String>,
    kind: i64,
    logical_bytes: i64,
    directory_complete: i64,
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

fn load_store_item(connection: &Connection, path: &Path) -> Result<Option<AuthorizedItem>, String> {
    let platform = String::from_utf8(read_meta(connection, "platform")?)
        .map_err(|error| format!("scan store platform metadata is not valid UTF-8: {error}"))?;
    load_store_item_with_platform(connection, path, &platform)
}

fn load_store_item_with_platform(
    connection: &Connection,
    path: &Path,
    platform: &str,
) -> Result<Option<AuthorizedItem>, String> {
    let path_text = path.to_string_lossy();
    let raw = connection
        .query_row(
            "SELECT path, parent_path, kind, logical_bytes, directory_complete,
                    metadata_kind, metadata_bytes, modified_secs, modified_nanos,
                    changed_secs, changed_nanos, object_device, object_inode,
                    object_file_id
               FROM entries
              WHERE path = ?1 AND deletion_authorized = 1
              LIMIT 1",
            params![path_text.as_ref()],
            raw_store_item_from_row,
        )
        .optional()
        .map_err(|error| error.to_string())?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    decode_store_item(raw, platform).map(Some)
}

fn raw_store_item_from_row(row: &Row<'_>) -> rusqlite::Result<RawStoreAuthorizedItem> {
    Ok(RawStoreAuthorizedItem {
        path: row.get(0)?,
        parent_path: row.get(1)?,
        kind: row.get(2)?,
        logical_bytes: row.get(3)?,
        directory_complete: row.get(4)?,
        metadata_kind: row.get(5)?,
        metadata_bytes: row.get(6)?,
        modified_secs: row.get(7)?,
        modified_nanos: row.get(8)?,
        changed_secs: row.get(9)?,
        changed_nanos: row.get(10)?,
        object_device: row.get(11)?,
        object_inode: row.get(12)?,
        object_file_id: row.get(13)?,
    })
}

fn decode_store_item(
    raw: RawStoreAuthorizedItem,
    platform: &str,
) -> Result<AuthorizedItem, String> {
    validate_metadata_path(&raw.path, "authorized entry path")?;
    if raw.parent_path.is_none() {
        return Err(format!(
            "scan store authorized entry has no parent path: {:?}",
            raw.path
        ));
    }
    validate_parent_path(&raw.path, raw.parent_path.as_deref())?;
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
    let object = decode_store_object_identity(
        platform,
        raw.object_device,
        raw.object_inode,
        raw.object_file_id,
    )?;
    let Some(object) = object else {
        return Err(format!(
            "scan store has no object identity for {:?}",
            raw.path
        ));
    };
    Ok(AuthorizedItem {
        path: raw.path.into(),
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
    path: PathBuf,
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

fn validate_store_item_tree(store_path: &Path, selected: &AuthorizedItem) -> Result<(), String> {
    validate_store_item_tree_inner(store_path, selected).map(|_| ())
}

#[cfg(test)]
fn validate_store_item_tree_receipt(
    store_path: &Path,
    selected: &AuthorizedItem,
) -> Result<TreeValidationReceipt, String> {
    let stats = validate_store_item_tree_inner(store_path, selected)?;
    Ok(TreeValidationReceipt {
        expected_count: stats.expected_count,
        visited_count: stats.visited_count,
        peak_pending_frames: stats.peak_pending_frames,
    })
}

fn validate_store_item_tree_inner(
    store_path: &Path,
    selected: &AuthorizedItem,
) -> Result<TreeValidationStats, String> {
    if selected.kind == ItemKind::Dir && !selected.directory_complete {
        return Err(format!(
            "directory has incomplete scan coverage: {:?}",
            selected.path
        ));
    }

    let connection = open_read_only(store_path)?;
    let platform = String::from_utf8(read_meta(&connection, "platform")?)
        .map_err(|error| format!("scan store platform metadata is not valid UTF-8: {error}"))?;
    let stored = load_store_item_with_platform(&connection, &selected.path, &platform)?
        .ok_or_else(|| {
            format!(
                "path is not authorized by the scan store: {:?}",
                selected.path
            )
        })?;
    if stored.kind != selected.kind || stored.identity != selected.identity {
        return Err(format!(
            "scan authority record changed: {:?}",
            selected.path
        ));
    }

    let expected_count = if selected.kind == ItemKind::Dir {
        store_descendant_count(&connection, &selected.path)?
    } else {
        1
    };
    let mut visited_count = 0_u64;
    let mut stack = Vec::new();
    if let Some(entries) =
        validate_store_path(&connection, &platform, &selected.path, &mut visited_count)?
    {
        stack.push(ValidationFrame {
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
        let parent_path = stack
            .last()
            .map(|frame| frame.path.clone())
            .unwrap_or_else(|| selected.path.clone());
        let entry =
            next.map_err(|error| format!("cannot revalidate a child of {parent_path:?}: {error}"))?;
        let path = entry.path();
        if let Some(entries) =
            validate_store_path(&connection, &platform, &path, &mut visited_count)?
        {
            stack.push(ValidationFrame { path, entries });
            peak_pending_frames = peak_pending_frames.max(stack.len());
        }
    }

    if visited_count != expected_count {
        return Err(format!(
            "directory contents changed since scan: expected {expected_count} objects, found {visited_count}"
        ));
    }
    Ok(TreeValidationStats {
        expected_count,
        visited_count,
        peak_pending_frames,
    })
}

fn validate_store_path(
    connection: &Connection,
    platform: &str,
    path: &Path,
    visited_count: &mut u64,
) -> Result<Option<fs::ReadDir>, String> {
    let scanned = load_store_item_with_platform(connection, path, platform)?
        .ok_or_else(|| format!("new item appeared after scan: {path:?}"))?;
    let current = read_metadata_identity(path)
        .map_err(|error| format!("cannot revalidate {path:?}: {error}"))?;
    if current != scanned.identity {
        return Err(format!("item identity changed since scan: {path:?}"));
    }
    let current_kind = if current.kind == MetadataKind::Dir {
        ItemKind::Dir
    } else {
        ItemKind::File
    };
    if current_kind != scanned.kind {
        return Err(format!("item kind changed since scan: {path:?}"));
    }
    *visited_count = visited_count
        .checked_add(1)
        .ok_or_else(|| "directory validation count overflow".to_owned())?;

    if scanned.kind == ItemKind::Dir {
        fs::read_dir(path)
            .map(Some)
            .map_err(|error| format!("cannot revalidate directory {path:?}: {error}"))
    } else {
        Ok(None)
    }
}

fn descendant_range_bounds(parent_path: &str) -> Result<(String, String), String> {
    let separator = if parent_path.contains('\\') && !parent_path.contains('/') {
        '\\'
    } else {
        '/'
    };
    let mut lower = parent_path.to_owned();
    if !lower.ends_with(separator) {
        lower.push(separator);
    }
    let mut upper_bytes = lower.clone().into_bytes();
    let last = upper_bytes
        .last_mut()
        .ok_or_else(|| "authority range bound is empty".to_owned())?;
    *last = last
        .checked_add(1)
        .ok_or_else(|| "authority range bound overflowed".to_owned())?;
    let upper = String::from_utf8(upper_bytes)
        .map_err(|error| format!("authority range bound is not UTF-8: {error}"))?;
    Ok((lower, upper))
}

fn store_descendant_count(connection: &Connection, path: &Path) -> Result<u64, String> {
    let path_text = path.to_string_lossy();
    let (lower, upper) = descendant_range_bounds(&path_text)?;
    // Use exact UTF-8 binary range bounds so SQLite seeks `entries_path`
    // directly and preserves case-sensitive boundaries on Linux.
    let self_count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM entries
              WHERE path = ?1 AND deletion_authorized = 1",
            params![path_text.as_ref()],
            |row| row.get(0),
        )
        .map_err(|error| error.to_string())?;
    let descendant_count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM entries
              WHERE path >= ?1 AND path < ?2 AND path != ?3
                AND deletion_authorized = 1",
            params![lower, upper, path_text.as_ref()],
            |row| row.get(0),
        )
        .map_err(|error| error.to_string())?;
    let total = self_count
        .checked_add(descendant_count)
        .ok_or_else(|| "authorized descendant count overflow".to_owned())?;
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

#[cfg(windows)]
fn windows_object_identity(path: &Path) -> io::Result<ObjectIdentity> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FileIdInfo, GetFileInformationByHandleEx, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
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
}
