//! Append-only deletion journal.
//!
//! Every line is a complete batch snapshot. Readers select the last snapshot
//! for each batch, so each state transition can be flushed before execution
//! continues without replacing the manifest file in place.

use crate::app_identity::{dir_contains_only_entry, is_real_dir, is_real_file};
use crate::deletion::ports::{TrashPreparation, TrashReceipt};
use crate::scan::authority::ItemKind;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{BufRead, BufReader, BufWriter, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MANIFEST_VERSION: u8 = 2;
const MAX_UNRESOLVED_GROUPS: usize = 50;
// Keep the released filename so upgrades do not orphan restore history.
const MANIFEST_FILE: &str = "deletions.jsonl";
const LEGACY_MANIFEST_FILE: &str = "deletion-manifest.jsonl";
const MANIFEST_LOCK_FILE: &str = "deletions.lock";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalMode {
    Trash,
    Permanent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    Pending,
    InFlight,
    Committed,
    Failed,
    Indeterminate,
}

impl ItemState {
    pub fn is_unresolved(self) -> bool {
        matches!(self, Self::Pending | Self::InFlight | Self::Indeterminate)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreState {
    NotRequested,
    Pending,
    Restored,
    Failed,
    Indeterminate,
}

impl RestoreState {
    fn is_unresolved(self) -> bool {
        matches!(self, Self::Pending | Self::Indeterminate)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalItem {
    pub item_id: String,
    pub original_path: PathBuf,
    pub kind: ItemKind,
    pub logical_bytes: u64,
    pub state: ItemState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preparation: Option<TrashPreparation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt: Option<TrashReceipt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub restore_state: RestoreState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restore_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchRecord {
    pub version: u8,
    pub id: String,
    pub created_epoch_secs: u64,
    pub mode: JournalMode,
    #[serde(default)]
    pub group_id: Option<String>,
    pub items: Vec<JournalItem>,
}

#[derive(Debug, Deserialize)]
struct LegacyRecord {
    id: String,
    epoch_secs: u64,
    mode: LegacyMode,
    originals: Vec<PathBuf>,
}

#[derive(Debug, Deserialize)]
enum LegacyMode {
    #[serde(alias = "trash")]
    Trash,
    #[serde(alias = "permanent")]
    Permanent,
}

pub trait Journal {
    fn begin(&self, mode: JournalMode, items: Vec<JournalItem>) -> Result<BatchRecord, String>;
    fn begin_with_group(
        &self,
        mode: JournalMode,
        items: Vec<JournalItem>,
        group_id: Option<&str>,
    ) -> Result<BatchRecord, String> {
        let _ = group_id;
        self.begin(mode, items)
    }
    fn mark_in_flight(
        &self,
        batch_id: &str,
        item_id: &str,
        preparation: Option<TrashPreparation>,
    ) -> Result<(), String>;
    fn mark_terminal(
        &self,
        batch_id: &str,
        item_id: &str,
        state: ItemState,
        receipt: Option<TrashReceipt>,
        error: Option<String>,
    ) -> Result<(), String>;
    fn get(&self, batch_id: &str) -> Result<Option<BatchRecord>, String>;
    fn mark_restore_pending(&self, batch_id: &str, item_id: &str) -> Result<(), String>;
    fn mark_restore_terminal(
        &self,
        batch_id: &str,
        item_id: &str,
        state: RestoreState,
        error: Option<String>,
    ) -> Result<(), String>;
}

#[derive(Debug)]
pub struct Manifest {
    path: PathBuf,
    lock_path: PathBuf,
}

/// Holds the filesystem lock for one complete cleanup, restore, read, or
/// clear transaction. Caching active batch records while holding the exclusive
/// lock avoids O(n^3) full-file rereads on every per-item journal update.
pub struct ManifestOperation<'a> {
    manifest: &'a Manifest,
    _lock: File,
    cache: RefCell<HashMap<String, BatchRecord>>,
}

impl Manifest {
    pub fn open(data_dir: &Path) -> Result<Self, String> {
        fs::create_dir_all(data_dir).map_err(|error| error.to_string())?;
        restrict_dir_permissions(data_dir);
        let manifest = Self {
            path: data_dir.join(MANIFEST_FILE),
            lock_path: data_dir.join(MANIFEST_LOCK_FILE),
        };
        let _lock = manifest.acquire_exclusive_lock()?;
        let legacy_path = data_dir.join(LEGACY_MANIFEST_FILE);
        repair_partial_tail(&legacy_path)?;
        repair_partial_tail(&manifest.path)?;
        migrate_legacy_manifest(&manifest.path, &legacy_path)?;
        ensure_manifest_file(&manifest.path)?;
        Ok(manifest)
    }

    pub fn list(&self) -> Result<Vec<BatchRecord>, String> {
        self.operation()?.list()
    }

    pub fn clear(&self) -> Result<(), String> {
        self.operation()?.clear()
    }

    /// Keep the newest completed cleanup operations and every unresolved
    /// crash-recovery record. Grouped selection windows count as one cleanup
    /// operation, so pruning cannot split a restore group.
    pub fn prune_to_recent(&self, max_completed_batches: usize) -> Result<usize, String> {
        self.operation()?.prune_to_recent(max_completed_batches)
    }

    pub fn operation(&self) -> Result<ManifestOperation<'_>, String> {
        Ok(ManifestOperation {
            manifest: self,
            _lock: self.acquire_exclusive_lock()?,
            cache: RefCell::new(HashMap::new()),
        })
    }

    fn acquire_exclusive_lock(&self) -> Result<File, String> {
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).read(true).write(true);
        configure_private_file_mode(&mut options);
        let file = options
            .open(&self.lock_path)
            .map_err(|error| error.to_string())?;
        restrict_file_permissions(&self.lock_path);
        file.lock().map_err(|error| error.to_string())?;
        Ok(file)
    }
}

impl ManifestOperation<'_> {
    pub fn list(&self) -> Result<Vec<BatchRecord>, String> {
        let records = load_latest(&self.manifest.path)?;
        let mut cache = self.cache.borrow_mut();
        cache.clear();
        for record in &records {
            cache.insert(record.id.clone(), record.clone());
        }
        Ok(records)
    }

    pub fn clear(&self) -> Result<(), String> {
        rewrite_snapshots(&self.manifest.path, &[])?;
        self.cache.borrow_mut().clear();
        Ok(())
    }

    pub fn prune_to_recent(&self, max_completed_batches: usize) -> Result<usize, String> {
        self.prune_to_recent_except(max_completed_batches, None)
    }

    /// Prune completed cleanup operations while retaining an active group as
    /// one indivisible restore unit.
    pub fn prune_to_recent_except(
        &self,
        max_completed_batches: usize,
        protected_group_id: Option<&str>,
    ) -> Result<usize, String> {
        let records = load_latest(&self.manifest.path)?;
        let before = records.len();
        let mut groups = Vec::new();
        let mut group_indexes = HashMap::new();
        for record in records {
            let key = match record.group_id.as_deref() {
                Some(group_id) => format!("group:{group_id}"),
                None => format!("record:{}", record.id),
            };
            let index = match group_indexes.get(&key) {
                Some(index) => *index,
                None => {
                    let index = groups.len();
                    group_indexes.insert(key, index);
                    groups.push(Vec::new());
                    index
                }
            };
            groups[index].push(record);
        }

        let mut completed_to_keep = max_completed_batches;
        let mut unresolved_to_keep = MAX_UNRESOLVED_GROUPS;
        let mut keep_group = vec![false; groups.len()];
        for (index, group) in groups.iter().enumerate().rev() {
            let protected = protected_group_id.is_some_and(|protected_group| {
                group
                    .iter()
                    .any(|record| record.group_id.as_deref() == Some(protected_group))
            });
            let unresolved = group.iter().any(|record| {
                record
                    .items
                    .iter()
                    .any(|item| item.state.is_unresolved() || item.restore_state.is_unresolved())
            });
            if protected {
                keep_group[index] = true;
            } else if unresolved {
                if unresolved_to_keep > 0 {
                    unresolved_to_keep -= 1;
                    keep_group[index] = true;
                }
            } else if completed_to_keep > 0 {
                completed_to_keep -= 1;
                keep_group[index] = true;
            }
        }

        let retained = groups
            .into_iter()
            .enumerate()
            .filter_map(|(index, group)| keep_group[index].then_some(group))
            .flatten()
            .collect::<Vec<_>>();
        rewrite_snapshots(&self.manifest.path, &retained)?;
        self.cache.borrow_mut().clear();
        Ok(before - retained.len())
    }

    fn update(
        &self,
        batch_id: &str,
        update: impl FnOnce(&mut BatchRecord) -> Result<(), String>,
    ) -> Result<(), String> {
        let cached = self.cache.borrow().get(batch_id).cloned();
        let mut record = match cached {
            Some(cached) => cached,
            None => {
                let records = load_latest(&self.manifest.path)?;
                let mut cache = self.cache.borrow_mut();
                for loaded in records {
                    cache.insert(loaded.id.clone(), loaded);
                }
                cache
                    .get(batch_id)
                    .cloned()
                    .ok_or_else(|| format!("manifest entry '{batch_id}' not found"))?
            }
        };
        update(&mut record)?;
        append_snapshot(&self.manifest.path, &record)?;
        self.cache.borrow_mut().insert(record.id.clone(), record);
        Ok(())
    }
}

impl Journal for Manifest {
    fn begin(&self, mode: JournalMode, items: Vec<JournalItem>) -> Result<BatchRecord, String> {
        self.operation()?.begin(mode, items)
    }

    fn begin_with_group(
        &self,
        mode: JournalMode,
        items: Vec<JournalItem>,
        group_id: Option<&str>,
    ) -> Result<BatchRecord, String> {
        self.operation()?.begin_with_group(mode, items, group_id)
    }

    fn mark_in_flight(
        &self,
        batch_id: &str,
        item_id: &str,
        preparation: Option<TrashPreparation>,
    ) -> Result<(), String> {
        self.operation()?
            .mark_in_flight(batch_id, item_id, preparation)
    }

    fn mark_terminal(
        &self,
        batch_id: &str,
        item_id: &str,
        state: ItemState,
        receipt: Option<TrashReceipt>,
        error: Option<String>,
    ) -> Result<(), String> {
        self.operation()?
            .mark_terminal(batch_id, item_id, state, receipt, error)
    }

    fn get(&self, batch_id: &str) -> Result<Option<BatchRecord>, String> {
        self.operation()?.get(batch_id)
    }

    fn mark_restore_pending(&self, batch_id: &str, item_id: &str) -> Result<(), String> {
        self.operation()?.mark_restore_pending(batch_id, item_id)
    }

    fn mark_restore_terminal(
        &self,
        batch_id: &str,
        item_id: &str,
        state: RestoreState,
        error: Option<String>,
    ) -> Result<(), String> {
        self.operation()?
            .mark_restore_terminal(batch_id, item_id, state, error)
    }
}

impl Journal for ManifestOperation<'_> {
    fn begin(&self, mode: JournalMode, items: Vec<JournalItem>) -> Result<BatchRecord, String> {
        self.begin_with_group(mode, items, None)
    }

    fn begin_with_group(
        &self,
        mode: JournalMode,
        items: Vec<JournalItem>,
        group_id: Option<&str>,
    ) -> Result<BatchRecord, String> {
        let record = BatchRecord {
            version: MANIFEST_VERSION,
            id: uuid::Uuid::new_v4().simple().to_string(),
            created_epoch_secs: now_epoch_secs()?,
            mode,
            group_id: group_id.map(str::to_owned),
            items,
        };
        append_snapshot(&self.manifest.path, &record)?;
        self.cache
            .borrow_mut()
            .insert(record.id.clone(), record.clone());
        Ok(record)
    }

    fn mark_in_flight(
        &self,
        batch_id: &str,
        item_id: &str,
        preparation: Option<TrashPreparation>,
    ) -> Result<(), String> {
        self.update(batch_id, |record| {
            let item = find_item(record, item_id)?;
            item.state = ItemState::InFlight;
            item.preparation = preparation;
            item.error = None;
            Ok(())
        })
    }

    fn mark_terminal(
        &self,
        batch_id: &str,
        item_id: &str,
        state: ItemState,
        receipt: Option<TrashReceipt>,
        error: Option<String>,
    ) -> Result<(), String> {
        if !matches!(
            state,
            ItemState::Committed | ItemState::Failed | ItemState::Indeterminate
        ) {
            return Err("terminal item state is required".to_owned());
        }
        self.update(batch_id, |record| {
            let item = find_item(record, item_id)?;
            item.state = state;
            item.receipt = receipt;
            item.error = error;
            Ok(())
        })
    }

    fn get(&self, batch_id: &str) -> Result<Option<BatchRecord>, String> {
        if let Some(cached) = self.cache.borrow().get(batch_id).cloned() {
            return Ok(Some(cached));
        }
        let records = load_latest(&self.manifest.path)?;
        let mut cache = self.cache.borrow_mut();
        for record in records {
            cache.insert(record.id.clone(), record);
        }
        Ok(cache.get(batch_id).cloned())
    }

    fn mark_restore_pending(&self, batch_id: &str, item_id: &str) -> Result<(), String> {
        self.update(batch_id, |record| {
            let item = find_item(record, item_id)?;
            item.restore_state = RestoreState::Pending;
            item.restore_error = None;
            Ok(())
        })
    }

    fn mark_restore_terminal(
        &self,
        batch_id: &str,
        item_id: &str,
        state: RestoreState,
        error: Option<String>,
    ) -> Result<(), String> {
        if !matches!(
            state,
            RestoreState::Restored | RestoreState::Failed | RestoreState::Indeterminate
        ) {
            return Err("terminal restore state is required".to_owned());
        }
        self.update(batch_id, |record| {
            let item = find_item(record, item_id)?;
            item.restore_state = state;
            item.restore_error = error;
            Ok(())
        })
    }
}

fn find_item<'a>(
    record: &'a mut BatchRecord,
    item_id: &str,
) -> Result<&'a mut JournalItem, String> {
    record
        .items
        .iter_mut()
        .find(|item| item.item_id == item_id)
        .ok_or_else(|| format!("manifest item '{item_id}' not found"))
}

fn now_epoch_secs() -> Result<u64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|error| error.to_string())
}

fn append_snapshot(path: &Path, record: &BatchRecord) -> Result<(), String> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    configure_private_file_mode(&mut options);
    let file = options.open(path).map_err(|error| error.to_string())?;
    let mut writer = BufWriter::new(file);
    serde_json::to_writer(&mut writer, record).map_err(|error| error.to_string())?;
    writer.write_all(b"\n").map_err(|error| error.to_string())?;
    writer.flush().map_err(|error| error.to_string())?;
    writer
        .get_ref()
        .sync_all()
        .map_err(|error| error.to_string())
}

fn ensure_manifest_file(path: &Path) -> Result<(), String> {
    if path.exists() {
        restrict_file_permissions(path);
        return Ok(());
    }
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    configure_private_file_mode(&mut options);
    let file = options.open(path).map_err(|error| error.to_string())?;
    file.sync_all().map_err(|error| error.to_string())?;
    sync_parent_directory(path)
}

/// Return `true` when `dir` is a real directory that currently holds at least
/// one manifest file (`deletions.jsonl` or `deletion-manifest.jsonl`).
pub fn has_manifest_files(dir: &Path) -> bool {
    matches!(is_real_dir(dir), Ok(true))
        && (matches!(is_real_file(&dir.join(MANIFEST_FILE)), Ok(true))
            || matches!(is_real_file(&dir.join(LEGACY_MANIFEST_FILE)), Ok(true)))
}

/// Merge any deletion restore journals from a legacy (`v0.1.0`) app-data
/// directory into the canonical app-data directory.
///
/// Canonical records win on duplicate batch IDs. Symlinks and locked legacy
/// manifests (owned by a live legacy instance) are skipped cleanly.
pub fn migrate_legacy_data_dir(
    current_data_dir: &Path,
    legacy_data_dir: &Path,
) -> Result<bool, String> {
    if current_data_dir == legacy_data_dir {
        return Ok(false);
    }
    if !is_real_dir(legacy_data_dir).map_err(|error| error.to_string())? {
        return Ok(false);
    }

    let legacy_v1 = legacy_data_dir.join(LEGACY_MANIFEST_FILE);
    let legacy_v2 = legacy_data_dir.join(MANIFEST_FILE);
    if !is_real_file(&legacy_v1).map_err(|error| error.to_string())?
        && !is_real_file(&legacy_v2).map_err(|error| error.to_string())?
    {
        return Ok(false);
    }

    fs::create_dir_all(current_data_dir).map_err(|error| error.to_string())?;
    restrict_dir_permissions(current_data_dir);

    let current_manifest = Manifest {
        path: current_data_dir.join(MANIFEST_FILE),
        lock_path: current_data_dir.join(MANIFEST_LOCK_FILE),
    };
    let _current_lock = current_manifest.acquire_exclusive_lock()?;

    let legacy_lock_path = legacy_data_dir.join(MANIFEST_LOCK_FILE);
    match fs::symlink_metadata(&legacy_lock_path) {
        Ok(metadata) if metadata.file_type().is_file() => {}
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) if error.kind() == ErrorKind::PermissionDenied => return Ok(false),
        Err(error) => return Err(error.to_string()),
    }

    let mut legacy_lock_options = OpenOptions::new();
    legacy_lock_options
        .create(true)
        .truncate(false)
        .read(true)
        .write(true);
    configure_private_file_mode(&mut legacy_lock_options);
    let legacy_lock = legacy_lock_options
        .open(&legacy_lock_path)
        .map_err(|error| error.to_string())?;
    match legacy_lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(false),
        Err(TryLockError::Error(error)) => return Err(error.to_string()),
    }

    let legacy_v1_present = is_real_file(&legacy_v1).map_err(|error| error.to_string())?;
    let legacy_v2_present = is_real_file(&legacy_v2).map_err(|error| error.to_string())?;
    if !legacy_v1_present && !legacy_v2_present {
        return Ok(false);
    }

    let current_v1 = current_data_dir.join(LEGACY_MANIFEST_FILE);
    let current_v2 = current_manifest.path;
    let current_v1_present = is_real_file(&current_v1).map_err(|error| error.to_string())?;
    let current_v2_present = is_real_file(&current_v2).map_err(|error| error.to_string())?;

    if legacy_v1_present {
        repair_partial_tail(&legacy_v1)?;
    }
    if legacy_v2_present {
        repair_partial_tail(&legacy_v2)?;
    }
    if current_v1_present {
        repair_partial_tail(&current_v1)?;
    }
    if current_v2_present {
        repair_partial_tail(&current_v2)?;
    }

    let mut records_by_id = HashMap::new();
    let mut order = Vec::new();
    for (present, source) in [
        (legacy_v1_present, legacy_v1.as_path()),
        (legacy_v2_present, legacy_v2.as_path()),
        (current_v1_present, current_v1.as_path()),
        (current_v2_present, current_v2.as_path()),
    ] {
        if !present {
            continue;
        }
        for record in load_latest(source)? {
            if !records_by_id.contains_key(&record.id) {
                order.push(record.id.clone());
            }
            // Later sources take precedence so canonical records win on collision.
            records_by_id.insert(record.id.clone(), record);
        }
    }

    let merged = order
        .into_iter()
        .filter_map(|id| records_by_id.remove(&id))
        .collect::<Vec<_>>();

    rewrite_snapshots(&current_v2, &merged)?;

    if current_v1_present {
        fs::remove_file(&current_v1).map_err(|error| error.to_string())?;
    }
    if legacy_v1_present {
        fs::remove_file(&legacy_v1).map_err(|error| error.to_string())?;
    }
    if legacy_v2_present {
        fs::remove_file(&legacy_v2).map_err(|error| error.to_string())?;
    }
    let _ = sync_parent_directory(&legacy_v2);

    drop(legacy_lock);
    if dir_contains_only_entry(legacy_data_dir, MANIFEST_LOCK_FILE) {
        let _ = fs::remove_file(&legacy_lock_path);
    }
    let _ = fs::remove_dir(legacy_data_dir);
    Ok(true)
}

fn migrate_legacy_manifest(path: &Path, legacy_path: &Path) -> Result<(), String> {
    if !legacy_path.exists() {
        return Ok(());
    }

    let legacy_records = load_latest(legacy_path)?;
    let current_records = load_latest(path)?;
    let mut records_by_id = HashMap::new();
    let mut order = Vec::with_capacity(legacy_records.len() + current_records.len());
    for record in legacy_records.into_iter().chain(current_records) {
        if !records_by_id.contains_key(&record.id) {
            order.push(record.id.clone());
        }
        // The canonical file wins when both files contain the same batch id.
        records_by_id.insert(record.id.clone(), record);
    }
    let records = order
        .into_iter()
        .filter_map(|id| records_by_id.remove(&id))
        .collect::<Vec<_>>();

    rewrite_snapshots(path, &records)?;
    fs::remove_file(legacy_path).map_err(|error| error.to_string())?;
    sync_parent_directory(legacy_path)
}

const TAIL_SCAN_CHUNK_BYTES: u64 = 64 * 1024;

fn repair_partial_tail(path: &Path) -> Result<(), String> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    let file_len = file.metadata().map_err(|error| error.to_string())?.len();
    if file_len == 0 {
        return Ok(());
    }

    // Read backward from EOF in bounded chunks to locate the final non-empty
    // line without loading the entire journal into memory.
    let mut ends_with_newline = false;
    let mut content_end: Option<u64> = None;
    let mut line_start: Option<u64> = None;
    let mut cursor = file_len;
    let mut chunk = Vec::new();
    while cursor > 0 && line_start.is_none() {
        let start = cursor.saturating_sub(TAIL_SCAN_CHUNK_BYTES);
        let len = (cursor - start) as usize;
        chunk.resize(len, 0);
        file.seek(SeekFrom::Start(start))
            .map_err(|error| error.to_string())?;
        file.read_exact(&mut chunk)
            .map_err(|error| error.to_string())?;
        if cursor == file_len {
            ends_with_newline = chunk.last() == Some(&b'\n');
        }
        let search_limit = if let Some(end) = content_end {
            end.saturating_sub(start).min(len as u64) as usize
        } else if let Some(pos) = chunk.iter().rposition(|byte| !byte.is_ascii_whitespace()) {
            content_end = Some(start + pos as u64 + 1);
            pos + 1
        } else {
            cursor = start;
            continue;
        };
        if let Some(pos) = chunk[..search_limit]
            .iter()
            .rposition(|byte| *byte == b'\n')
        {
            line_start = Some(start + pos as u64 + 1);
        }
        cursor = start;
    }

    let Some(content_end) = content_end else {
        return Ok(());
    };
    let line_start = line_start.unwrap_or(0);
    let final_len = usize::try_from(content_end.saturating_sub(line_start))
        .map_err(|_| "manifest final line exceeds memory limit".to_owned())?;
    let mut final_line = vec![0_u8; final_len];
    file.seek(SeekFrom::Start(line_start))
        .map_err(|error| error.to_string())?;
    file.read_exact(&mut final_line)
        .map_err(|error| error.to_string())?;
    drop(file);

    match serde_json::from_slice::<serde_json::Value>(&final_line) {
        Ok(_) => {
            let line = std::str::from_utf8(&final_line).map_err(|error| error.to_string())?;
            // A syntactically valid but unsupported record is not a torn write.
            parse_record(line)?;
            if ends_with_newline {
                return Ok(());
            }
            let mut file = OpenOptions::new()
                .append(true)
                .open(path)
                .map_err(|error| error.to_string())?;
            file.write_all(b"\n").map_err(|error| error.to_string())?;
            file.sync_all().map_err(|error| error.to_string())
        }
        Err(_) => {
            let file = OpenOptions::new()
                .write(true)
                .open(path)
                .map_err(|error| error.to_string())?;
            file.set_len(line_start)
                .map_err(|error| error.to_string())?;
            file.sync_all().map_err(|error| error.to_string())
        }
    }
}

fn load_latest(path: &Path) -> Result<Vec<BatchRecord>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string()),
    };
    let mut latest = HashMap::new();
    let mut order = Vec::new();
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|error| error.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let record = parse_record(&line)?;
        if !latest.contains_key(&record.id) {
            order.push(record.id.clone());
        }
        latest.insert(record.id.clone(), record);
    }
    Ok(order
        .into_iter()
        .filter_map(|id| latest.remove(&id))
        .collect())
}

fn parse_record(line: &str) -> Result<BatchRecord, String> {
    let value: serde_json::Value = serde_json::from_str(line).map_err(|error| error.to_string())?;
    if value.get("version").is_some() {
        let record: BatchRecord =
            serde_json::from_value(value).map_err(|error| error.to_string())?;
        if record.version != MANIFEST_VERSION {
            return Err(format!("unsupported manifest version {}", record.version));
        }
        return Ok(record);
    }

    let legacy: LegacyRecord = serde_json::from_value(value).map_err(|error| error.to_string())?;
    let mode = match legacy.mode {
        LegacyMode::Trash => JournalMode::Trash,
        LegacyMode::Permanent => JournalMode::Permanent,
    };
    Ok(BatchRecord {
        version: MANIFEST_VERSION,
        id: legacy.id,
        created_epoch_secs: legacy.epoch_secs,
        mode,
        group_id: None,
        items: legacy
            .originals
            .into_iter()
            .enumerate()
            .map(|(index, original_path)| JournalItem {
                item_id: format!("legacy-{index}"),
                original_path,
                kind: ItemKind::File,
                logical_bytes: 0,
                state: ItemState::Committed,
                preparation: None,
                receipt: (mode == JournalMode::Trash).then_some(TrashReceipt::LegacyPathOnly),
                error: None,
                restore_state: RestoreState::NotRequested,
                restore_error: None,
            })
            .collect(),
    })
}

fn rewrite_snapshots(path: &Path, records: &[BatchRecord]) -> Result<(), String> {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "manifest path has no valid file name".to_owned())?;
    let temp_path = path.with_file_name(format!(
        ".{file_name}.prune-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    configure_private_file_mode(&mut options);
    let file = options
        .open(&temp_path)
        .map_err(|error| error.to_string())?;
    let mut writer = BufWriter::new(file);
    for record in records {
        serde_json::to_writer(&mut writer, record).map_err(|error| error.to_string())?;
        writer.write_all(b"\n").map_err(|error| error.to_string())?;
    }
    writer.flush().map_err(|error| error.to_string())?;
    writer
        .get_ref()
        .sync_all()
        .map_err(|error| error.to_string())?;
    drop(writer);
    let result = replace_file(&temp_path, path);
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

fn configure_private_file_mode(_options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        _options.mode(0o600);
    }
}

fn restrict_dir_permissions(_path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(_path, fs::Permissions::from_mode(0o700));
    }
}

fn restrict_file_permissions(_path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(_path, fs::Permissions::from_mode(0o600));
    }
}

#[cfg(unix)]
fn sync_parent_directory(path: &Path) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "manifest path has no parent".to_owned())?;
    File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| error.to_string())
}

#[cfg(windows)]
fn sync_parent_directory(_path: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(unix)]
fn replace_file(temp_path: &Path, path: &Path) -> Result<(), String> {
    fs::rename(temp_path, path).map_err(|error| error.to_string())?;
    sync_parent_directory(path)
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn replace_file(temp_path: &Path, path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let source: Vec<_> = temp_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let destination: Vec<_> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let result = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        Err(std::io::Error::last_os_error().to_string())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn pending_item(path: &str) -> JournalItem {
        JournalItem {
            item_id: "item-1".to_owned(),
            original_path: PathBuf::from(path),
            kind: ItemKind::File,
            logical_bytes: 42,
            state: ItemState::Pending,
            preparation: None,
            receipt: None,
            error: None,
            restore_state: RestoreState::NotRequested,
            restore_error: None,
        }
    }

    #[test]
    fn persists_pending_in_flight_and_terminal_snapshots() {
        let temp = tempdir().expect("tempdir");
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let batch = manifest
            .begin(JournalMode::Permanent, vec![pending_item("/tmp/item")])
            .expect("begin");

        manifest
            .mark_in_flight(&batch.id, "item-1", None)
            .expect("in flight");
        assert_eq!(
            manifest.get(&batch.id).expect("get").expect("batch").items[0].state,
            ItemState::InFlight
        );

        manifest
            .mark_terminal(&batch.id, "item-1", ItemState::Committed, None, None)
            .expect("committed");
        assert_eq!(
            manifest.get(&batch.id).expect("get").expect("batch").items[0].state,
            ItemState::Committed
        );
    }

    #[test]
    fn reads_legacy_v1_records() {
        let temp = tempdir().expect("tempdir");
        let path = temp.path().join(MANIFEST_FILE);
        fs::write(
            &path,
            b"{\"id\":\"old\",\"epoch_secs\":1,\"mode\":\"Trash\",\"originals\":[\"/tmp/old\"]}\n",
        )
        .expect("legacy manifest");

        let record = Manifest::open(temp.path())
            .expect("manifest")
            .list()
            .expect("list");
        assert_eq!(record.len(), 1);
        assert_eq!(record[0].version, MANIFEST_VERSION);
        assert_eq!(
            record[0].items[0].receipt,
            Some(TrashReceipt::LegacyPathOnly)
        );
    }

    #[test]
    fn migrates_the_previous_manifest_filename_without_losing_history() {
        let temp = tempdir().expect("tempdir");
        let legacy_path = temp.path().join(LEGACY_MANIFEST_FILE);
        fs::write(
            &legacy_path,
            b"{\"id\":\"old\",\"epoch_secs\":1,\"mode\":\"Trash\",\"originals\":[\"/tmp/old\"]}\n",
        )
        .expect("legacy manifest");

        let manifest = Manifest::open(temp.path()).expect("migrate manifest");

        assert_eq!(manifest.list().expect("list").len(), 1);
        assert!(temp.path().join(MANIFEST_FILE).exists());
        assert!(!legacy_path.exists());
    }

    #[test]
    fn merges_both_manifest_filenames_and_prefers_canonical_duplicates() {
        let temp = tempdir().expect("tempdir");
        let legacy_path = temp.path().join(LEGACY_MANIFEST_FILE);
        fs::write(
            &legacy_path,
            b"{\"id\":\"old\",\"epoch_secs\":1,\"mode\":\"Trash\",\"originals\":[\"/tmp/old\"]}\n",
        )
        .expect("legacy manifest");

        let canonical_path = temp.path().join(MANIFEST_FILE);
        let canonical = BatchRecord {
            version: MANIFEST_VERSION,
            id: "old".to_owned(),
            created_epoch_secs: 2,
            mode: JournalMode::Permanent,
            group_id: None,
            items: vec![pending_item("/tmp/current")],
        };
        append_snapshot(&canonical_path, &canonical).expect("canonical manifest");

        let manifest = Manifest::open(temp.path()).expect("merge manifests");
        let records = manifest.list().expect("list");

        assert_eq!(records, vec![canonical]);
        assert!(!legacy_path.exists());
    }

    #[test]
    fn pruning_retains_unresolved_records_beyond_the_completed_limit() {
        let temp = tempdir().expect("tempdir");
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let pending = BatchRecord {
            version: MANIFEST_VERSION,
            id: "pending".to_owned(),
            created_epoch_secs: 0,
            mode: JournalMode::Permanent,
            group_id: None,
            items: vec![pending_item("/tmp/pending")],
        };
        let terminal = BatchRecord {
            version: MANIFEST_VERSION,
            id: "terminal".to_owned(),
            created_epoch_secs: 0,
            mode: JournalMode::Permanent,
            group_id: None,
            items: vec![JournalItem {
                state: ItemState::Committed,
                ..pending_item("/tmp/terminal")
            }],
        };
        append_snapshot(&manifest.path, &pending).expect("pending");
        append_snapshot(&manifest.path, &terminal).expect("terminal");

        assert_eq!(manifest.prune_to_recent(0).expect("prune"), 1);
        let ids: Vec<_> = manifest
            .list()
            .expect("list")
            .into_iter()
            .map(|record| record.id)
            .collect();
        assert_eq!(ids, vec!["pending"]);
    }

    #[test]
    fn pruning_keeps_the_newest_fifty_completed_batches() {
        let temp = tempdir().expect("tempdir");
        let manifest = Manifest::open(temp.path()).expect("manifest");
        for index in 0..55 {
            append_snapshot(
                &manifest.path,
                &BatchRecord {
                    version: MANIFEST_VERSION,
                    id: format!("batch-{index:02}"),
                    created_epoch_secs: index,
                    mode: JournalMode::Permanent,
                    group_id: None,
                    items: vec![JournalItem {
                        state: ItemState::Committed,
                        ..pending_item(&format!("/tmp/{index}"))
                    }],
                },
            )
            .expect("snapshot");
        }

        assert_eq!(manifest.prune_to_recent(50).expect("prune"), 5);
        let ids: Vec<_> = manifest
            .list()
            .expect("list")
            .into_iter()
            .map(|record| record.id)
            .collect();
        assert_eq!(ids.first().map(String::as_str), Some("batch-05"));
        assert_eq!(ids.last().map(String::as_str), Some("batch-54"));
        assert_eq!(ids.len(), 50);
    }

    #[test]
    fn pruning_counts_a_large_group_as_one_cleanup_operation() {
        let temp = tempdir().expect("tempdir");
        let manifest = Manifest::open(temp.path()).expect("manifest");
        for index in 0..55 {
            append_snapshot(
                &manifest.path,
                &BatchRecord {
                    version: MANIFEST_VERSION,
                    id: format!("older-{index:02}"),
                    created_epoch_secs: index,
                    mode: JournalMode::Trash,
                    group_id: None,
                    items: vec![JournalItem {
                        state: ItemState::Committed,
                        receipt: Some(TrashReceipt::LegacyPathOnly),
                        ..pending_item(&format!("/tmp/older-{index}"))
                    }],
                },
            )
            .expect("older snapshot");
        }
        for index in 0..51 {
            append_snapshot(
                &manifest.path,
                &BatchRecord {
                    version: MANIFEST_VERSION,
                    id: format!("selection-{index:02}"),
                    created_epoch_secs: 100 + index,
                    mode: JournalMode::Trash,
                    group_id: Some("selection-group".to_owned()),
                    items: vec![JournalItem {
                        item_id: format!("item-{index:02}"),
                        original_path: format!("/tmp/selection-{index}").into(),
                        state: ItemState::Committed,
                        receipt: Some(TrashReceipt::LegacyPathOnly),
                        ..pending_item(&format!("/tmp/selection-{index}"))
                    }],
                },
            )
            .expect("selection snapshot");
        }

        manifest
            .prune_to_recent(50)
            .expect("grouped prune succeeds");

        let records = manifest.list().expect("list");
        let grouped = records
            .iter()
            .filter(|record| record.group_id.as_deref() == Some("selection-group"))
            .collect::<Vec<_>>();
        assert_eq!(grouped.len(), 51);
        assert_eq!(
            grouped.first().map(|record| record.id.as_str()),
            Some("selection-00")
        );
        assert_eq!(
            grouped.last().map(|record| record.id.as_str()),
            Some("selection-50")
        );
        assert_eq!(records.len(), 100);
    }

    #[test]
    fn pruning_can_protect_the_active_group_even_when_completed() {
        let temp = tempdir().expect("tempdir");
        let manifest = Manifest::open(temp.path()).expect("manifest");
        for index in 0..2 {
            append_snapshot(
                &manifest.path,
                &BatchRecord {
                    version: MANIFEST_VERSION,
                    id: format!("active-{index}"),
                    created_epoch_secs: index,
                    mode: JournalMode::Trash,
                    group_id: Some("active-group".to_owned()),
                    items: vec![JournalItem {
                        item_id: format!("item-{index}"),
                        original_path: format!("/tmp/active-{index}").into(),
                        state: ItemState::Committed,
                        receipt: Some(TrashReceipt::LegacyPathOnly),
                        ..pending_item(&format!("/tmp/active-{index}"))
                    }],
                },
            )
            .expect("active snapshot");
        }

        manifest
            .operation()
            .expect("operation")
            .prune_to_recent_except(0, Some("active-group"))
            .expect("protected prune succeeds");

        assert_eq!(manifest.list().expect("list").len(), 2);
    }

    #[test]
    fn reopening_discards_only_a_torn_final_snapshot() {
        let temp = tempdir().expect("tempdir");
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let batch = manifest
            .begin(JournalMode::Permanent, vec![pending_item("/tmp/item")])
            .expect("begin");
        let mut file = OpenOptions::new()
            .append(true)
            .open(&manifest.path)
            .expect("open tail");
        file.write_all(b"{\"version\":2,\"id\":\"torn")
            .expect("torn write");
        file.sync_all().expect("sync torn tail");

        let reopened = Manifest::open(temp.path()).expect("repair on reopen");

        assert_eq!(reopened.list().expect("list"), vec![batch]);
    }

    #[test]
    fn reopening_discards_a_torn_final_snapshot_even_with_a_newline() {
        let temp = tempdir().expect("tempdir");
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let batch = manifest
            .begin(JournalMode::Permanent, vec![pending_item("/tmp/item")])
            .expect("begin");
        let mut file = OpenOptions::new()
            .append(true)
            .open(&manifest.path)
            .expect("open tail");
        file.write_all(b"{\"version\":2,\"id\":\"torn\n")
            .expect("torn write");
        file.sync_all().expect("sync torn tail");

        let reopened = Manifest::open(temp.path()).expect("repair on reopen");

        assert_eq!(reopened.list().expect("list"), vec![batch]);
    }

    #[test]
    fn reopening_preserves_a_valid_final_snapshot_without_a_newline() {
        let temp = tempdir().expect("tempdir");
        let path = temp.path().join(MANIFEST_FILE);
        fs::write(
            &path,
            b"{\"id\":\"old\",\"epoch_secs\":1,\"mode\":\"Trash\",\"originals\":[\"/tmp/old\"]}",
        )
        .expect("legacy manifest");

        let manifest = Manifest::open(temp.path()).expect("manifest");

        assert_eq!(manifest.list().expect("list").len(), 1);
        assert_eq!(fs::read(&path).expect("bytes").last(), Some(&b'\n'));
    }

    #[test]
    fn reopening_does_not_hide_an_unsupported_final_version() {
        let temp = tempdir().expect("tempdir");
        let path = temp.path().join(MANIFEST_FILE);
        fs::write(
            &path,
            b"{\"version\":99,\"id\":\"future\",\"created_epoch_secs\":1,\"mode\":\"trash\",\"items\":[]}",
        )
        .expect("future manifest");

        let error = Manifest::open(temp.path()).expect_err("unsupported version");

        assert!(error.contains("unsupported manifest version 99"));
    }

    #[test]
    fn pruning_caps_unresolved_groups_to_bound_manifest_growth() {
        let temp = tempdir().expect("tempdir");
        let manifest = Manifest::open(temp.path()).expect("manifest");
        for index in 0..60 {
            append_snapshot(
                &manifest.path,
                &BatchRecord {
                    version: MANIFEST_VERSION,
                    id: format!("unresolved-{index:02}"),
                    created_epoch_secs: index,
                    mode: JournalMode::Trash,
                    group_id: Some(format!("group-{index:02}")),
                    items: vec![JournalItem {
                        state: ItemState::Indeterminate,
                        ..pending_item(&format!("/tmp/unresolved-{index}"))
                    }],
                },
            )
            .expect("unresolved snapshot");
        }

        let pruned = manifest.prune_to_recent(10).expect("prune");
        assert_eq!(pruned, 10);
        let retained = manifest.list().expect("list");
        assert_eq!(retained.len(), MAX_UNRESOLVED_GROUPS);
        assert_eq!(
            retained.first().map(|r| r.id.as_str()),
            Some("unresolved-10")
        );
        assert_eq!(
            retained.last().map(|r| r.id.as_str()),
            Some("unresolved-59")
        );
    }

    #[test]
    fn migrate_legacy_data_dir_merges_manifests_with_canonical_precedence_and_cleans_empty_dir() {
        let temp = tempdir().expect("tempdir");
        let legacy_dir = temp.path().join(crate::app_identity::LEGACY_APP_IDENTIFIER);
        let current_dir = temp.path().join(crate::app_identity::APP_IDENTIFIER);

        // Seed legacy v1 + v2 records (including one batch ID that also exists canonically).
        fs::create_dir_all(&legacy_dir).expect("mkdir legacy");
        fs::write(
            legacy_dir.join(LEGACY_MANIFEST_FILE),
            "{\"id\":\"v1-only\",\"epoch_secs\":1,\"mode\":\"Trash\",\"originals\":[\"/tmp/v1\"]}\n",
        )
        .expect("legacy v1");
        append_snapshot(
            &legacy_dir.join(MANIFEST_FILE),
            &BatchRecord {
                version: MANIFEST_VERSION,
                id: "v2-legacy".to_owned(),
                created_epoch_secs: 2,
                mode: JournalMode::Trash,
                group_id: None,
                items: vec![pending_item("/tmp/v2-legacy")],
            },
        )
        .expect("legacy v2");
        append_snapshot(
            &legacy_dir.join(MANIFEST_FILE),
            &BatchRecord {
                version: MANIFEST_VERSION,
                id: "shared-id".to_owned(),
                created_epoch_secs: 3,
                mode: JournalMode::Trash,
                group_id: None,
                items: vec![pending_item("/tmp/from-legacy")],
            },
        )
        .expect("legacy shared");

        let current = Manifest::open(&current_dir).expect("open current");
        append_snapshot(
            &current.path,
            &BatchRecord {
                version: MANIFEST_VERSION,
                id: "shared-id".to_owned(),
                created_epoch_secs: 4,
                mode: JournalMode::Trash,
                group_id: None,
                items: vec![pending_item("/tmp/from-canonical")],
            },
        )
        .expect("canonical shared");
        assert!(has_manifest_files(&legacy_dir));

        assert!(migrate_legacy_data_dir(&current_dir, &legacy_dir).expect("migrate"));
        assert!(!legacy_dir.exists());
        assert!(!has_manifest_files(&legacy_dir));

        let records = Manifest::open(&current_dir)
            .expect("reopen")
            .list()
            .expect("list");
        let ids = records.iter().map(|r| r.id.as_str()).collect::<Vec<_>>();
        assert_eq!(ids, vec!["v1-only", "v2-legacy", "shared-id"]);
        let shared = records
            .iter()
            .find(|r| r.id == "shared-id")
            .expect("shared record");
        assert_eq!(
            shared.items[0].original_path,
            PathBuf::from("/tmp/from-canonical")
        );
    }

    #[test]
    fn migrate_legacy_data_dir_defers_while_legacy_lock_is_held_and_preserves_unknown_files() {
        let temp = tempdir().expect("tempdir");
        let legacy_dir = temp.path().join(crate::app_identity::LEGACY_APP_IDENTIFIER);
        let current_dir = temp.path().join(crate::app_identity::APP_IDENTIFIER);

        let legacy_manifest = Manifest::open(&legacy_dir).expect("legacy manifest");
        let record = legacy_manifest
            .operation()
            .expect("op")
            .begin(JournalMode::Trash, vec![pending_item("/tmp/deferred")])
            .expect("begin");
        let user_note = legacy_dir.join("keep-me.txt");
        fs::write(&user_note, "preserve").expect("note");

        // Hold legacy lock to simulate a running v0.1.0 instance.
        let held_lock = legacy_manifest.acquire_exclusive_lock().expect("lock");
        assert!(!migrate_legacy_data_dir(&current_dir, &legacy_dir).expect("defer"));
        assert!(has_manifest_files(&legacy_dir));
        assert!(Manifest::open(&current_dir)
            .expect("current")
            .list()
            .expect("empty")
            .is_empty());
        drop(held_lock);

        // Once unlocked, migration completes without deleting unrelated files.
        assert!(migrate_legacy_data_dir(&current_dir, &legacy_dir).expect("migrate"));
        let migrated = Manifest::open(&current_dir)
            .expect("current")
            .list()
            .expect("list");
        assert_eq!(migrated.len(), 1);
        assert_eq!(migrated[0].id, record.id);
        assert!(user_note.exists());
        assert!(!has_manifest_files(&legacy_dir));
    }

    #[cfg(unix)]
    #[test]
    fn migrate_legacy_data_dir_ignores_symlinked_legacy_manifest() {
        let temp = tempdir().expect("tempdir");
        let outside_dir = temp.path().join("outside");
        fs::create_dir_all(&outside_dir).expect("mkdir outside");
        let outside_file = outside_dir.join(MANIFEST_FILE);
        append_snapshot(
            &outside_file,
            &BatchRecord {
                version: MANIFEST_VERSION,
                id: "outside-id".to_owned(),
                created_epoch_secs: 1,
                mode: JournalMode::Trash,
                group_id: None,
                items: vec![pending_item("/tmp/outside")],
            },
        )
        .expect("outside snapshot");

        let legacy_dir = temp.path().join(crate::app_identity::LEGACY_APP_IDENTIFIER);
        let current_dir = temp.path().join(crate::app_identity::APP_IDENTIFIER);
        fs::create_dir_all(&legacy_dir).expect("mkdir legacy");
        std::os::unix::fs::symlink(&outside_file, legacy_dir.join(MANIFEST_FILE)).expect("symlink");

        assert!(!has_manifest_files(&legacy_dir));
        assert!(!migrate_legacy_data_dir(&current_dir, &legacy_dir).expect("skip symlink"));
        assert!(outside_file.exists());
        assert!(!current_dir.exists());
    }
}
