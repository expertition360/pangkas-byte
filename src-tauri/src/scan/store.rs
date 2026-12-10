//! Bounded, disk-backed storage for native scan results.
//!
//! The store is write-through: disk is the source of truth from the first
//! observed entry. SQLite's page cache is bounded, temporary query data stays
//! on disk, and memory use is independent of the retained entry count. Query
//! indexes are built only after ingest so every observed entry pays one table
//! write instead of maintaining several result indexes in the scan hot path.

use rusqlite::{params, Connection, OpenFlags};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

const GIB: u64 = 1024 * 1024 * 1024;
const PROTECTED_RESERVE_MIN_BYTES: u64 = 5 * GIB;
const PROTECTED_RESERVE_TOTAL_PERCENT: u64 = 2;
const MAX_STORE_BUDGET_BYTES: u64 = 8 * GIB;
const QUOTA_CHECK_ENTRIES: u64 = 4_096;
const WRITE_BATCH_ENTRIES: u64 = 65_536;
const SQLITE_CACHE_KIB: u64 = 64 * 1024;
pub(crate) const STALE_SELECTION_RECEIPT_VERSION: u64 = 1;
pub(crate) const STALE_SELECTION_RECEIPT_VERSION_KEY: &str = "stale_selection_summary_version";
pub(crate) const STALE_SELECTION_RECEIPT_COUNT_KEY: &str = "stale_selection_summary_selected_count";
pub(crate) const STALE_SELECTION_RECEIPT_BYTES_KEY: &str = "stale_selection_summary_cleanup_bytes";
pub(crate) const STALE_SELECTION_RECEIPT_FOLDERS_KEY: &str = "stale_selection_summary_folder_count";
pub(crate) const SUBTREE_MASK_VALID_KEY: &str = "subtree_mask_valid";
pub(crate) const RUNTIME_CLASSIFIER_META_KEY: &str = "runtime_classifier_json";
pub(crate) const PRESERVE_PREFIXES_META_KEY: &str = "preserve_prefixes_json";
pub(crate) const PADDED_U64_WIDTH: usize = 20;

pub(crate) const INSERT_ENTRY_SQL: &str = "INSERT INTO entries (
   dir_id, parent_id, name, path, parent_path, sequence, kind, visible,
   deletion_authorized, logical_bytes, cleanup_bytes, allocated_bytes,
   modified_epoch, is_symlink, duplicate_link, counts_toward_unique,
   directory_complete, estimated, notable_files, directories, folded_files,
   folded_bytes, age0_files, age0_bytes, age1_files, age1_bytes, unknown_gaps,
   metadata_kind, metadata_bytes, modified_secs, modified_nanos,
   changed_secs, changed_nanos, object_device, object_inode,
   object_file_id, verdict, large, stale, subtree_mask, permanent_safe,
   category_index, non_utf8
 ) VALUES (
   ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
   ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30,
   ?31, ?32, ?33, ?34, ?35, ?36, ?37, ?38, ?39, ?40, ?41, ?42, ?43
 )";
const INSERT_HARDLINK_SQL: &str = "INSERT OR IGNORE INTO hardlink_identities(
  platform, object_identity
) VALUES (?1, ?2)";
const INSERT_GAP_SQL: &str = "INSERT INTO gaps (sequence, path, status) VALUES (?1, ?2, ?3)";

/// Terminal state written to the scan store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanCompletion {
    Complete,
    Cancelled,
    Failed,
}

impl ScanCompletion {
    fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }
}

/// Scan counters persisted with the store metadata.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScanSummary {
    pub entries_seen: u64,
    pub policy_skips: u64,
    pub duration_ms: u64,
    pub gap_count: u64,
    pub gap_overflow: u64,
    pub root_logical_bytes: u64,
    pub root_allocated_bytes: u64,
    pub root_allocated_known: bool,
    pub root_notable_files: u64,
    pub root_directories: u64,
    pub root_folded_files: u64,
    pub root_folded_bytes: u64,
    pub root_age0_files: u64,
    pub root_age0_bytes: u64,
    pub root_age1_files: u64,
    pub root_age1_bytes: u64,
    pub root_unknown_gaps: u64,
    pub root_estimated: bool,
}

/// Free-space policy captured before one scan starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreQuota {
    pub budget_bytes: u64,
    pub protected_reserve_bytes: u64,
}

impl StoreQuota {
    /// Keep the larger of 5 GiB or 2% of the volume untouched. A scan store is
    /// also capped at 8 GiB so a metadata cache cannot consume an otherwise
    /// healthy disk. These are tripwires, not capacity estimates.
    pub fn for_volume(total_bytes: u64, available_bytes: u64) -> Result<Self, String> {
        let ratio_reserve = total_bytes
            .checked_mul(PROTECTED_RESERVE_TOTAL_PERCENT)
            .ok_or_else(|| "volume size overflows reserve calculation".to_owned())?
            / 100;
        let protected_reserve_bytes = PROTECTED_RESERVE_MIN_BYTES.max(ratio_reserve);
        let budget_bytes = available_bytes
            .saturating_sub(protected_reserve_bytes)
            .min(MAX_STORE_BUDGET_BYTES);
        if budget_bytes == 0 {
            return Err(format!(
                "not enough free space for scan metadata: {} bytes available, {} bytes protected",
                available_bytes, protected_reserve_bytes
            ));
        }
        Ok(Self {
            budget_bytes,
            protected_reserve_bytes,
        })
    }

    pub fn for_path(path: &Path) -> Result<Self, String> {
        let probe = existing_ancestor(path).ok_or_else(|| {
            format!(
                "cannot inspect free space for {:?}: no existing parent directory",
                path
            )
        })?;
        let (total, available) = volume_space(probe).map_err(|error| error.to_string())?;
        Self::for_volume(total, available)
    }
}

fn existing_ancestor(path: &Path) -> Option<&Path> {
    path.ancestors()
        .find(|candidate| !candidate.as_os_str().is_empty() && candidate.exists())
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn volume_space(path: &Path) -> io::Result<(u64, u64)> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let cstr = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))?;
    // SAFETY: `statvfs` writes into the zeroed stack struct when passed a valid
    // NUL-terminated path pointer and returns 0 on success.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(cstr.as_ptr(), &mut stat) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    #[allow(clippy::unnecessary_cast)]
    let block_size = {
        let frsize = stat.f_frsize as u64;
        let bsize = stat.f_bsize as u64;
        if frsize > 0 {
            frsize
        } else {
            bsize
        }
    };
    #[allow(clippy::unnecessary_cast)]
    let total = block_size.saturating_mul(stat.f_blocks as u64);
    #[allow(clippy::unnecessary_cast)]
    let available = block_size.saturating_mul(stat.f_bavail as u64);
    Ok((total, available))
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn volume_space(path: &Path) -> io::Result<(u64, u64)> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let wide = super::authority::encode_windows_wide_path(path);
    let mut free_available = 0_u64;
    let mut total_bytes = 0_u64;
    let mut total_free = 0_u64;
    // SAFETY: `wide` is NUL-terminated UTF-16 and all out-pointers are valid
    // writable `u64` stack locals.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_available,
            &mut total_bytes,
            &mut total_free,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((total_bytes, free_available))
}

#[cfg(not(any(unix, windows)))]
fn volume_space(_path: &Path) -> io::Result<(u64, u64)> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "volume free-space queries are unsupported on this target",
    ))
}

/// One stored result or authorization record.
#[derive(Debug)]
pub struct StoredEntry<'a> {
    pub dir_id: Option<i64>,
    pub parent_id: Option<i64>,
    pub name: &'a str,
    pub path: Option<&'a str>,
    pub parent_path: Option<&'a str>,
    pub sequence: u64,
    pub kind: i64,
    pub visible: bool,
    pub deletion_authorized: bool,
    pub logical_bytes: u64,
    pub cleanup_bytes: u64,
    pub allocated_bytes: Option<u64>,
    pub modified_epoch: Option<i64>,
    pub is_symlink: bool,
    pub duplicate_link: bool,
    pub counts_toward_unique: bool,
    pub directory_complete: bool,
    pub estimated: bool,
    pub notable_files: u64,
    pub directories: u64,
    pub folded_files: u64,
    pub folded_bytes: u64,
    pub age0_files: u64,
    pub age0_bytes: u64,
    pub age1_files: u64,
    pub age1_bytes: u64,
    pub unknown_gaps: u64,
    pub metadata_kind: i64,
    pub metadata_bytes: u64,
    pub modified_secs: i64,
    pub modified_nanos: i64,
    pub changed_secs: i64,
    pub changed_nanos: i64,
    pub object_device: Option<u64>,
    pub object_inode: Option<u64>,
    pub object_file_id: Option<&'a [u8]>,
    pub verdict: i64,
    pub large: bool,
    pub stale: bool,
    pub subtree_mask: u8,
    pub permanent_safe: bool,
    pub category_index: Option<u8>,
    pub non_utf8: bool,
}

/// SQLite scan store. The connection is used by one scan thread at a time.
pub struct ScanStore {
    path: PathBuf,
    connection: Connection,
    quota: StoreQuota,
    writes: u64,
    result_counts: ResultCounts,
    any_rollup_saturated: bool,
    transaction_open: bool,
    finalized: bool,
}

#[derive(Debug, Default)]
struct ResultCounts {
    total: u64,
    safe: u64,
    review: u64,
    large: u64,
    stale: u64,
    stale_selectable: u64,
    stale_selectable_cleanup_bytes: u64,
    stale_selectable_folders: u64,
}

impl ResultCounts {
    fn observe(&mut self, entry: &StoredEntry<'_>) -> Result<(), String> {
        if !entry.visible {
            return Ok(());
        }
        self.total = checked_increment(self.total, "visible result count")?;
        if entry.verdict == 1 {
            self.safe = checked_increment(self.safe, "safe result count")?;
        } else {
            self.review = checked_increment(self.review, "review result count")?;
        }
        if entry.large {
            self.large = checked_increment(self.large, "large result count")?;
        }
        if entry.stale {
            self.stale = checked_increment(self.stale, "stale result count")?;
            if entry.deletion_authorized {
                self.stale_selectable =
                    checked_increment(self.stale_selectable, "selectable stale result count")?;
                self.stale_selectable_cleanup_bytes = self
                    .stale_selectable_cleanup_bytes
                    .saturating_add(entry.cleanup_bytes)
                    .min(i64::MAX as u64);
                if entry.kind == 0 {
                    self.stale_selectable_folders = checked_increment(
                        self.stale_selectable_folders,
                        "selectable stale folder count",
                    )?;
                }
            }
        }
        Ok(())
    }
}

fn checked_increment(value: u64, label: &str) -> Result<u64, String> {
    value
        .checked_add(1)
        .ok_or_else(|| format!("{label} overflow"))
}

/// Hardware-derived SQLite ingest tuning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreTuning {
    pub cache_kib: u64,
    pub sorter_threads: u32,
}

impl Default for StoreTuning {
    fn default() -> Self {
        Self {
            cache_kib: SQLITE_CACHE_KIB,
            sorter_threads: 4,
        }
    }
}

/// Owned batch item sent from walker threads to the dedicated SQLite writer.
#[derive(Debug)]
pub struct OwnedStoredEntry {
    pub dir_id: Option<i64>,
    pub parent_id: Option<i64>,
    pub name: String,
    pub path: Option<String>,
    pub parent_path: Option<String>,
    pub sequence: u64,
    pub kind: i64,
    pub visible: bool,
    pub deletion_authorized: bool,
    pub logical_bytes: u64,
    pub cleanup_bytes: u64,
    pub allocated_bytes: Option<u64>,
    pub modified_epoch: Option<i64>,
    pub is_symlink: bool,
    pub duplicate_link: bool,
    pub counts_toward_unique: bool,
    pub directory_complete: bool,
    pub estimated: bool,
    pub notable_files: u64,
    pub directories: u64,
    pub folded_files: u64,
    pub folded_bytes: u64,
    pub age0_files: u64,
    pub age0_bytes: u64,
    pub age1_files: u64,
    pub age1_bytes: u64,
    pub unknown_gaps: u64,
    pub metadata_kind: i64,
    pub metadata_bytes: u64,
    pub modified_secs: i64,
    pub modified_nanos: i64,
    pub changed_secs: i64,
    pub changed_nanos: i64,
    pub object_device: Option<u64>,
    pub object_inode: Option<u64>,
    pub object_file_id: Option<Vec<u8>>,
    pub verdict: i64,
    pub large: bool,
    pub stale: bool,
    pub subtree_mask: u8,
    pub permanent_safe: bool,
    pub category_index: Option<u8>,
    pub non_utf8: bool,
}

impl OwnedStoredEntry {
    pub fn as_stored(&self) -> StoredEntry<'_> {
        StoredEntry {
            dir_id: self.dir_id,
            parent_id: self.parent_id,
            name: &self.name,
            path: self.path.as_deref(),
            parent_path: self.parent_path.as_deref(),
            sequence: self.sequence,
            kind: self.kind,
            visible: self.visible,
            deletion_authorized: self.deletion_authorized,
            logical_bytes: self.logical_bytes,
            cleanup_bytes: self.cleanup_bytes,
            allocated_bytes: self.allocated_bytes,
            modified_epoch: self.modified_epoch,
            is_symlink: self.is_symlink,
            duplicate_link: self.duplicate_link,
            counts_toward_unique: self.counts_toward_unique,
            directory_complete: self.directory_complete,
            estimated: self.estimated,
            notable_files: self.notable_files,
            directories: self.directories,
            folded_files: self.folded_files,
            folded_bytes: self.folded_bytes,
            age0_files: self.age0_files,
            age0_bytes: self.age0_bytes,
            age1_files: self.age1_files,
            age1_bytes: self.age1_bytes,
            unknown_gaps: self.unknown_gaps,
            metadata_kind: self.metadata_kind,
            metadata_bytes: self.metadata_bytes,
            modified_secs: self.modified_secs,
            modified_nanos: self.modified_nanos,
            changed_secs: self.changed_secs,
            changed_nanos: self.changed_nanos,
            object_device: self.object_device,
            object_inode: self.object_inode,
            object_file_id: self.object_file_id.as_deref(),
            verdict: self.verdict,
            large: self.large,
            stale: self.stale,
            subtree_mask: self.subtree_mask,
            permanent_safe: self.permanent_safe,
            category_index: self.category_index,
            non_utf8: self.non_utf8,
        }
    }
}

/// Open a scan store without ever creating or modifying the database file.
/// Query connections are short-lived and owned by one result or authority
/// operation, so SQLite's no-mutex mode is sufficient here.
pub fn open_read_only(path: &Path) -> Result<Connection, String> {
    open_read_only_with_cache(path, 8_192)
}

/// Open a read-only connection with a hardware-scaled SQLite page cache.
pub fn open_read_only_with_cache(path: &Path, cache_kib: u64) -> Result<Connection, String> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| error.to_string())?;
    let cache_kib = cache_kib.clamp(1_024, 65_536);
    connection
        .execute_batch(&format!(
            "PRAGMA temp_store=FILE;
             PRAGMA cache_size=-{cache_kib};
             PRAGMA mmap_size=0;"
        ))
        .map_err(|error| error.to_string())?;
    Ok(connection)
}

/// Read one required metadata value from a scan store.
pub fn read_meta(connection: &Connection, key: &str) -> Result<Vec<u8>, String> {
    connection
        .query_row(
            "SELECT value FROM scan_meta WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )
        .map_err(|error| format!("scan store metadata '{key}' is unavailable: {error}"))
}

impl ScanStore {
    pub fn create(path: PathBuf, quota: StoreQuota) -> Result<Self, String> {
        Self::create_with_tuning(path, quota, StoreTuning::default())
    }

    pub fn create_with_tuning(
        path: PathBuf,
        quota: StoreQuota,
        tuning: StoreTuning,
    ) -> Result<Self, String> {
        let parent = path
            .parent()
            .ok_or_else(|| "scan-store path has no parent".to_owned())?;
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).map_err(|error| {
                format!("cannot restrict scan store directory permissions on {parent:?}: {error}")
            })?;
            remove_store_files(&path)?;
            // Pre-create the database file with 0600 permissions before SQLite
            // opens it so scan metadata is never world-readable while scanning.
            fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&path)
                .map_err(|error| error.to_string())?;
        }
        #[cfg(not(unix))]
        {
            remove_store_files(&path)?;
        }
        let connection = Connection::open(&path).map_err(|error| error.to_string())?;
        let cache_kib = tuning.cache_kib.clamp(4 * 1024, 256 * 1024);
        let sorter_threads = tuning.sorter_threads.clamp(1, 8);
        connection
            .execute_batch(&format!(
                // A scan store is unpublished until its terminal marker is
                // written. A crash can therefore discard or corrupt this
                // disposable database without granting deletion authority.
                // Turning off the rollback journal removes an fsync and a
                // second page write from every ingest batch while retaining
                // fail-closed publication semantics.
                "PRAGMA page_size=16384;
                 PRAGMA journal_mode=OFF;
                 PRAGMA synchronous=OFF;
                 PRAGMA locking_mode=EXCLUSIVE;
                 PRAGMA temp_store=FILE;
                 PRAGMA cache_size=-{cache_kib};
                 PRAGMA mmap_size=0;
                 PRAGMA cache_spill=ON;
                 PRAGMA threads={sorter_threads};
                 PRAGMA foreign_keys=ON;
                 CREATE TABLE scan_meta (
                   key TEXT PRIMARY KEY,
                   value BLOB NOT NULL
                 ) WITHOUT ROWID;
                 CREATE TABLE entries (
                   id INTEGER PRIMARY KEY,
                   dir_id INTEGER,
                   parent_id INTEGER,
                   name TEXT NOT NULL,
                   path TEXT,
                   parent_path TEXT,
                   sequence INTEGER NOT NULL,
                   kind INTEGER NOT NULL,
                   visible INTEGER NOT NULL,
                   deletion_authorized INTEGER NOT NULL,
                   logical_bytes INTEGER NOT NULL,
                   cleanup_bytes INTEGER NOT NULL,
                   allocated_bytes INTEGER,
                   modified_epoch INTEGER,
                   is_symlink INTEGER NOT NULL,
                   duplicate_link INTEGER NOT NULL,
                   counts_toward_unique INTEGER NOT NULL,
                   directory_complete INTEGER NOT NULL,
                   estimated INTEGER NOT NULL,
                   notable_files INTEGER NOT NULL,
                   directories INTEGER NOT NULL,
                   folded_files INTEGER NOT NULL,
                   folded_bytes INTEGER NOT NULL,
                   age0_files INTEGER NOT NULL,
                   age0_bytes INTEGER NOT NULL,
                   age1_files INTEGER NOT NULL,
                   age1_bytes INTEGER NOT NULL,
                   unknown_gaps INTEGER NOT NULL,
                   metadata_kind INTEGER NOT NULL,
                   metadata_bytes INTEGER NOT NULL,
                   modified_secs INTEGER NOT NULL,
                   modified_nanos INTEGER NOT NULL,
                   changed_secs INTEGER NOT NULL,
                   changed_nanos INTEGER NOT NULL,
                   object_device BLOB,
                   object_inode BLOB,
                   object_file_id BLOB,
                   verdict INTEGER NOT NULL,
                   large INTEGER NOT NULL,
                   stale INTEGER NOT NULL,
                   subtree_mask INTEGER NOT NULL DEFAULT 0,
                   permanent_safe INTEGER NOT NULL DEFAULT 0,
                   category_index INTEGER,
                   non_utf8 INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE gaps (
                   sequence INTEGER PRIMARY KEY,
                   path TEXT NOT NULL,
                   status INTEGER NOT NULL
                 );
                 CREATE TABLE hardlink_identities (
                   platform TEXT NOT NULL,
                   object_identity BLOB NOT NULL,
                   PRIMARY KEY (platform, object_identity)
                 ) WITHOUT ROWID;"
            ))
            .map_err(|error| error.to_string())?;
        connection
            .execute(
                "INSERT INTO scan_meta(key, value) VALUES (?1, ?2), (?3, ?4)",
                params!["complete", vec![0_u8], "status", b"running".as_slice()],
            )
            .map_err(|error| error.to_string())?;
        let mut store = Self {
            path,
            connection,
            quota,
            writes: 0,
            result_counts: ResultCounts::default(),
            any_rollup_saturated: false,
            transaction_open: false,
            finalized: false,
        };
        let setup_result = store
            .initialize_selection_receipts()
            .and_then(|()| store.check_quota());
        if let Err(error) = setup_result {
            let metadata_result = store.write_final_metadata(
                ScanCompletion::Failed,
                false,
                &ScanSummary::default(),
                Some(&error),
            );
            return match metadata_result {
                Ok(()) => Err(error),
                Err(metadata_error) => Err(format!(
                    "{error}; failed to persist store setup error: {metadata_error}"
                )),
            };
        }
        store.begin_transaction()?;
        Ok(store)
    }

    fn initialize_selection_receipts(&self) -> Result<(), String> {
        // Reserve fixed-width metadata before the first quota check. Final
        // values replace equal-width text, so publishing the receipt cannot
        // grow the store after its final quota check.
        self.put_meta_u64(STALE_SELECTION_RECEIPT_VERSION_KEY, 0)?;
        self.put_meta_u64_padded(STALE_SELECTION_RECEIPT_COUNT_KEY, 0)?;
        self.put_meta_u64_padded(STALE_SELECTION_RECEIPT_BYTES_KEY, 0)?;
        self.put_meta_u64_padded(STALE_SELECTION_RECEIPT_FOLDERS_KEY, 0)?;
        self.put_meta_bool(SUBTREE_MASK_VALID_KEY, false)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Persist the normalized scan inputs before the first entry is written.
    pub fn set_scan_context(
        &mut self,
        target: &str,
        home_path: &str,
        platform: &str,
        now_epoch_secs: i64,
        stale_secs: u64,
        large_bytes: u64,
    ) -> Result<(), String> {
        self.put_meta_text("target", target)?;
        self.put_meta_text("home_path", home_path)?;
        self.put_meta_text("platform", platform)?;
        self.put_meta_i64("now_epoch_secs", now_epoch_secs)?;
        self.put_meta_u64("stale_secs", stale_secs)?;
        self.put_meta_u64("large_bytes", large_bytes)
    }

    /// Persist runtime classifier overrides and running-owner snapshot so
    /// subsequent read-only result queries match the indexed verdicts.
    pub fn set_runtime_classifier_config(
        &mut self,
        config: &super::classifier::RuntimeClassifierConfig,
    ) -> Result<(), String> {
        if config.is_empty() {
            return Ok(());
        }
        let encoded = serde_json::to_string(config)
            .map_err(|error| format!("cannot encode runtime classifier config: {error}"))?;
        self.put_meta_text(RUNTIME_CLASSIFIER_META_KEY, &encoded)
    }

    /// Persist normalized preserve prefixes so incremental refresh can verify
    /// fold-boundary parity before mutating the store in place.
    pub fn set_preserve_prefixes(&mut self, preserve_prefixes: &[PathBuf]) -> Result<(), String> {
        let mut normalized: Vec<String> = preserve_prefixes
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        normalized.sort();
        normalized.dedup();
        let encoded = serde_json::to_string(&normalized)
            .map_err(|error| format!("cannot encode preserve prefixes: {error}"))?;
        self.put_meta_text(PRESERVE_PREFIXES_META_KEY, &encoded)
    }

    pub fn insert_entry(&mut self, entry: &StoredEntry<'_>) -> Result<(), String> {
        let saturated = {
            let mut statement = self
                .connection
                .prepare_cached(INSERT_ENTRY_SQL)
                .map_err(|error| error.to_string())?;
            execute_insert_entry(&mut statement, entry)?
        };
        self.any_rollup_saturated |= saturated;
        self.result_counts.observe(entry)?;
        self.finish_write()
    }

    /// Insert a batch of owned entries reusing one cached SQLite statement
    /// across the whole batch to avoid per-row statement lookup overhead.
    pub fn insert_owned_batch(&mut self, entries: &[OwnedStoredEntry]) -> Result<(), String> {
        let mut cursor = 0;
        while cursor < entries.len() {
            let until_commit = WRITE_BATCH_ENTRIES - (self.writes % WRITE_BATCH_ENTRIES);
            let until_quota = QUOTA_CHECK_ENTRIES - (self.writes % QUOTA_CHECK_ENTRIES);
            let step = usize::try_from(until_commit.min(until_quota))
                .unwrap_or(usize::MAX)
                .min(entries.len() - cursor)
                .max(1);
            let chunk = &entries[cursor..cursor + step];
            {
                let mut statement = self
                    .connection
                    .prepare_cached(INSERT_ENTRY_SQL)
                    .map_err(|error| error.to_string())?;
                for owned in chunk {
                    let stored = owned.as_stored();
                    self.any_rollup_saturated |= execute_insert_entry(&mut statement, &stored)?;
                    self.result_counts.observe(&stored)?;
                }
            }
            self.writes += chunk.len() as u64;
            if self.writes.is_multiple_of(WRITE_BATCH_ENTRIES) {
                self.commit_batch()?;
            } else if self.writes.is_multiple_of(QUOTA_CHECK_ENTRIES) {
                self.check_quota()?;
            }
            cursor += chunk.len();
        }
        Ok(())
    }

    /// Register a multi-link object in SQLite and return whether this is its
    /// first observation in the scan. Single-link entries never need a row.
    pub fn register_hardlink(
        &mut self,
        platform: &str,
        hardlink_count: Option<u64>,
        object_identity: Option<(u64, u64)>,
    ) -> Result<bool, String> {
        if hardlink_count.is_some_and(|count| count <= 1) {
            return Ok(true);
        }
        let Some((device, inode)) = object_identity else {
            return Ok(true);
        };
        let mut identity = Vec::with_capacity(16);
        identity.extend_from_slice(&device.to_be_bytes());
        identity.extend_from_slice(&inode.to_be_bytes());
        let inserted = {
            let mut statement = self
                .connection
                .prepare_cached(INSERT_HARDLINK_SQL)
                .map_err(|error| error.to_string())?;
            statement
                .execute(params![platform, identity])
                .map_err(|error| error.to_string())?
        };
        self.finish_write()?;
        Ok(inserted == 1)
    }

    pub fn insert_gap(&mut self, sequence: u64, path: &str, status: i64) -> Result<(), String> {
        {
            let mut statement = self
                .connection
                .prepare_cached(INSERT_GAP_SQL)
                .map_err(|error| error.to_string())?;
            statement
                .execute(params![sql_i64(sequence, "gap sequence")?, path, status])
                .map_err(|error| error.to_string())?;
        }
        self.finish_write()
    }

    fn finish_write(&mut self) -> Result<(), String> {
        self.writes += 1;
        if self.writes.is_multiple_of(WRITE_BATCH_ENTRIES) {
            self.commit_batch()?;
        } else if self.writes.is_multiple_of(QUOTA_CHECK_ENTRIES) {
            self.check_quota()?;
        }
        Ok(())
    }

    /// Finalize one scan. The complete marker is written only after all rows,
    /// indexes, and quota checks succeed.
    pub fn finalize(
        &mut self,
        completion: ScanCompletion,
        summary: &mut ScanSummary,
        started: Instant,
    ) -> Result<(), String> {
        let cancel = AtomicBool::new(false);
        self.finalize_cancellable(completion, summary, started, &cancel)
    }

    /// Finalize one scan while observing cooperative cancellation between
    /// optional index builds.
    pub fn finalize_cancellable(
        &mut self,
        completion: ScanCompletion,
        summary: &mut ScanSummary,
        started: Instant,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        if self.finalized {
            return Ok(());
        }

        self.commit_open_transaction()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(0o600));
        }
        let build_optional =
            completion == ScanCompletion::Complete && !cancel.load(Ordering::Relaxed);
        let infrastructure_error = if completion == ScanCompletion::Failed {
            None
        } else {
            self.create_indexes_with_cancel(build_optional, cancel)
                .and_then(|()| self.check_quota())
                .err()
        };
        let status = if infrastructure_error.is_some() {
            ScanCompletion::Failed
        } else if completion == ScanCompletion::Complete && cancel.load(Ordering::Relaxed) {
            ScanCompletion::Cancelled
        } else {
            completion
        };
        let complete = status == ScanCompletion::Complete;
        summary.duration_ms = started.elapsed().as_millis() as u64;
        let metadata_result =
            self.write_final_metadata(status, complete, summary, infrastructure_error.as_deref());

        if let Err(error) = metadata_result {
            let detail = infrastructure_error
                .map(|cause| format!("{cause}; finalization metadata failed: {error}"))
                .unwrap_or(error);
            return Err(detail);
        }
        self.finalized = true;

        if let Some(error) = infrastructure_error {
            return Err(error);
        }
        Ok(())
    }

    /// Compatibility helper for store unit tests and callers that already
    /// know the scan is complete.
    pub fn finish(mut self) -> Result<PathBuf, String> {
        let mut summary = ScanSummary::default();
        self.finalize(ScanCompletion::Complete, &mut summary, Instant::now())?;
        Ok(self.path.clone())
    }

    pub fn used_bytes(&self) -> Result<u64, String> {
        store_file_bytes(&self.path)
    }

    fn commit_batch(&mut self) -> Result<(), String> {
        self.commit_open_transaction()?;
        self.check_quota()?;
        self.begin_transaction()
    }

    fn begin_transaction(&mut self) -> Result<(), String> {
        self.connection
            .execute_batch("BEGIN IMMEDIATE;")
            .map_err(|error| error.to_string())?;
        self.transaction_open = true;
        Ok(())
    }

    fn commit_open_transaction(&mut self) -> Result<(), String> {
        if self.transaction_open {
            self.connection
                .execute_batch("COMMIT;")
                .map_err(|error| error.to_string())?;
            self.transaction_open = false;
        }
        Ok(())
    }

    fn create_indexes_with_cancel(
        &self,
        include_optional: bool,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        self.create_mandatory_indexes()?;
        if include_optional && !cancel.load(Ordering::Relaxed) {
            self.create_optional_indexes_cancellable(cancel)?;
            // The optional phase switches to a memory journal so a rejected index
            // can roll back without leaving pages behind. Restore the ingest mode
            // best-effort; the store is still unpublished at this point.
            let _ = self.connection.execute_batch("PRAGMA journal_mode=OFF;");
        }
        self.connection
            .execute_batch("PRAGMA optimize;")
            .map_err(|error| error.to_string())
    }

    fn create_mandatory_indexes(&self) -> Result<(), String> {
        // Build compact normalized indexes. Folded non-visible files store
        // (parent_id, name) instead of duplicating full path strings, cutting
        // store size and index build time by more than 3x while keeping every
        // tree, flat-list, and authority lookup indexed.
        for sql in [
            "CREATE UNIQUE INDEX entries_path
               ON entries(path, non_utf8)
            WHERE path IS NOT NULL;",
            "CREATE UNIQUE INDEX entries_dir_id
               ON entries(dir_id)
            WHERE dir_id IS NOT NULL;",
            "CREATE UNIQUE INDEX entries_parent_name
               ON entries(parent_id, name, non_utf8)
            WHERE parent_id IS NOT NULL;",
            "CREATE INDEX entries_parent_cleanup
               ON entries(parent_id, cleanup_bytes DESC)
            WHERE visible = 1 AND parent_id IS NOT NULL;",
            "CREATE INDEX entries_parent_tree
               ON entries(parent_id, logical_bytes DESC, name ASC)
            WHERE parent_id IS NOT NULL;",
            "CREATE INDEX entries_visible_all
               ON entries(logical_bytes DESC, path ASC)
            WHERE visible = 1;",
            "CREATE INDEX entries_visible_verdict
               ON entries(verdict, logical_bytes DESC, path ASC)
            WHERE visible = 1;",
            "CREATE INDEX entries_visible_large
               ON entries(logical_bytes DESC, path ASC)
            WHERE visible = 1 AND large = 1;",
            "CREATE INDEX entries_visible_stale
               ON entries(logical_bytes DESC, path ASC)
            WHERE visible = 1 AND stale = 1;",
        ] {
            self.connection
                .execute_batch(sql)
                .map_err(|error| error.to_string())?;
            self.check_quota()?;
        }
        Ok(())
    }

    /// Path-ordered flag indexes make filtered child, reveal, and summary
    /// probes seek instead of scanning a verdict partition or the whole path
    /// range. They are performance-only: queries stay correct without them.
    /// Each index is created inside a savepoint and kept only when the
    /// accounted quota still holds, so a tight budget skips it without leaving
    /// pages or an oversized file behind.
    #[cfg(test)]
    fn create_optional_indexes(&self) -> Result<(), String> {
        self.create_optional_indexes_cancellable(&AtomicBool::new(false))
    }

    fn create_optional_indexes_cancellable(&self, cancel: &AtomicBool) -> Result<(), String> {
        self.connection
            .execute_batch("PRAGMA journal_mode=MEMORY;")
            .map_err(|error| error.to_string())?;
        for (name, sql) in [
            (
                "entries_visible_verdict_path",
                "CREATE INDEX entries_visible_verdict_path
                   ON entries(verdict, path)
                WHERE visible = 1;",
            ),
            (
                "entries_visible_large_path",
                "CREATE INDEX entries_visible_large_path
                   ON entries(path)
                WHERE visible = 1 AND large = 1;",
            ),
            (
                "entries_visible_stale_path",
                "CREATE INDEX entries_visible_stale_path
                   ON entries(path, cleanup_bytes, kind, deletion_authorized)
                WHERE visible = 1 AND stale = 1;",
            ),
        ] {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let savepoint = format!("optional_index_{name}");
            self.connection
                .execute_batch(&format!("SAVEPOINT {savepoint};"))
                .map_err(|error| error.to_string())?;
            self.connection
                .execute_batch(sql)
                .map_err(|error| error.to_string())?;
            if !cancel.load(Ordering::Relaxed) && self.check_quota().is_ok() {
                self.connection
                    .execute_batch(&format!("RELEASE {savepoint};"))
                    .map_err(|error| error.to_string())?;
            } else {
                self.connection
                    .execute_batch(&format!("ROLLBACK TO {savepoint}; RELEASE {savepoint};"))
                    .map_err(|error| error.to_string())?;
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
            }
        }
        Ok(())
    }

    fn write_final_metadata(
        &mut self,
        status: ScanCompletion,
        complete: bool,
        summary: &ScanSummary,
        finalization_error: Option<&str>,
    ) -> Result<(), String> {
        self.begin_transaction()?;
        if !complete {
            self.connection
                .execute("UPDATE entries SET deletion_authorized = 0", [])
                .map_err(|error| error.to_string())?;
        }
        self.put_meta_bool("complete", complete)?;
        self.put_meta_text("status", status.as_str())?;
        self.put_meta_bool("cancelled", status == ScanCompletion::Cancelled)?;
        self.put_meta_u64("entries_seen", summary.entries_seen)?;
        self.put_meta_u64("policy_skips", summary.policy_skips)?;
        self.put_meta_u64("duration_ms", summary.duration_ms)?;
        self.put_meta_u64("gap_count", summary.gap_count)?;
        self.put_meta_u64("gap_overflow", summary.gap_overflow)?;
        self.put_meta_u64("root_logical_bytes", summary.root_logical_bytes)?;
        self.put_meta_u64("root_allocated_bytes", summary.root_allocated_bytes)?;
        self.put_meta_bool("root_allocated_known", summary.root_allocated_known)?;
        self.put_meta_u64("root_notable_files", summary.root_notable_files)?;
        self.put_meta_u64("root_directories", summary.root_directories)?;
        self.put_meta_u64("root_folded_files", summary.root_folded_files)?;
        self.put_meta_u64("root_folded_bytes", summary.root_folded_bytes)?;
        self.put_meta_u64("root_age0_files", summary.root_age0_files)?;
        self.put_meta_u64("root_age0_bytes", summary.root_age0_bytes)?;
        self.put_meta_u64("root_age1_files", summary.root_age1_files)?;
        self.put_meta_u64("root_age1_bytes", summary.root_age1_bytes)?;
        self.put_meta_u64("root_unknown_gaps", summary.root_unknown_gaps)?;
        self.put_meta_bool(
            "root_estimated",
            summary.root_estimated
                || self.any_rollup_saturated
                || summary.root_logical_bytes > i64::MAX as u64,
        )?;
        self.put_meta_u64("result_total", self.result_counts.total)?;
        self.put_meta_u64("result_safe", self.result_counts.safe)?;
        self.put_meta_u64("result_review", self.result_counts.review)?;
        self.put_meta_u64("result_large", self.result_counts.large)?;
        self.put_meta_u64("result_stale", self.result_counts.stale)?;
        if complete {
            self.put_meta_u64_padded(
                STALE_SELECTION_RECEIPT_COUNT_KEY,
                self.result_counts.stale_selectable,
            )?;
            self.put_meta_u64_padded(
                STALE_SELECTION_RECEIPT_BYTES_KEY,
                self.result_counts.stale_selectable_cleanup_bytes,
            )?;
            self.put_meta_u64_padded(
                STALE_SELECTION_RECEIPT_FOLDERS_KEY,
                self.result_counts.stale_selectable_folders,
            )?;
            // Publish the version last. The surrounding transaction makes the
            // values and trust marker visible atomically.
            self.put_meta_u64(
                STALE_SELECTION_RECEIPT_VERSION_KEY,
                STALE_SELECTION_RECEIPT_VERSION,
            )?;
        }
        if status != ScanCompletion::Failed {
            self.put_meta_bool(SUBTREE_MASK_VALID_KEY, true)?;
            // Any subsequent raw SQL update to filter flags invalidates the
            // cached directory subtree bitmasks so queries fall back cleanly.
            self.connection
                .execute_batch(
                    "CREATE TRIGGER IF NOT EXISTS entries_invalidate_subtree_mask
                     AFTER UPDATE OF visible, verdict, large, stale ON entries
                     BEGIN
                       UPDATE scan_meta SET value = X'00' WHERE key = 'subtree_mask_valid';
                     END;",
                )
                .map_err(|error| error.to_string())?;
        }
        if let Some(error) = finalization_error {
            self.put_meta_text("finalization_error", error)?;
        }
        self.commit_open_transaction()
    }

    fn put_meta_text(&self, key: &str, value: &str) -> Result<(), String> {
        self.connection
            .execute(
                "INSERT OR REPLACE INTO scan_meta(key, value) VALUES (?1, ?2)",
                params![key, value.as_bytes()],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn put_meta_bool(&self, key: &str, value: bool) -> Result<(), String> {
        self.put_meta_bytes(key, &[u8::from(value)])
    }

    fn put_meta_i64(&self, key: &str, value: i64) -> Result<(), String> {
        self.put_meta_text(key, &value.to_string())
    }

    fn put_meta_u64(&self, key: &str, value: u64) -> Result<(), String> {
        self.put_meta_text(key, &value.to_string())
    }

    fn put_meta_u64_padded(&self, key: &str, value: u64) -> Result<(), String> {
        self.put_meta_text(key, &format!("{value:0PADDED_U64_WIDTH$}"))
    }

    fn put_meta_bytes(&self, key: &str, value: &[u8]) -> Result<(), String> {
        self.connection
            .execute(
                "INSERT OR REPLACE INTO scan_meta(key, value) VALUES (?1, ?2)",
                params![key, value],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn check_quota(&self) -> Result<(), String> {
        // SQLite can hold dirty pages in its bounded cache until commit. Page
        // count includes those pages, while filesystem metadata does not, so
        // use the larger projected footprint for both quota decisions.
        let used = self.used_bytes()?;
        let page_count: i64 = self
            .connection
            .query_row("PRAGMA page_count", [], |row| row.get(0))
            .map_err(|error| error.to_string())?;
        let page_size: i64 = self
            .connection
            .query_row("PRAGMA page_size", [], |row| row.get(0))
            .map_err(|error| error.to_string())?;
        let page_count = u64::try_from(page_count)
            .map_err(|_| "scan store has a negative page count".to_owned())?;
        let page_size = u64::try_from(page_size)
            .map_err(|_| "scan store has a negative page size".to_owned())?;
        let projected_database_bytes = page_count
            .checked_mul(page_size)
            .ok_or_else(|| "scan store projected byte total overflow".to_owned())?;
        let database_bytes = fs::symlink_metadata(&self.path)
            .map_err(|error| error.to_string())?
            .len();
        let projected = used
            .checked_sub(database_bytes)
            .and_then(|sidecars| sidecars.checked_add(projected_database_bytes.max(database_bytes)))
            .ok_or_else(|| "scan store projected byte total overflow".to_owned())?;
        if projected > self.quota.budget_bytes {
            return Err(format!(
                "scan metadata exceeded its {} byte disk budget (used {})",
                self.quota.budget_bytes, projected
            ));
        }
        let (_, available) = volume_space(
            self.path
                .parent()
                .ok_or_else(|| "scan-store path has no parent".to_owned())?,
        )
        .map_err(|error| error.to_string())?;
        let pending_bytes = projected.saturating_sub(used);
        let available_after_flush = available.saturating_sub(pending_bytes);
        if available_after_flush < self.quota.protected_reserve_bytes {
            return Err(format!(
                "scan metadata stopped to protect free space: {} bytes would remain, {} bytes are reserved",
                available_after_flush, self.quota.protected_reserve_bytes
            ));
        }
        Ok(())
    }
}

impl Drop for ScanStore {
    fn drop(&mut self) {
        if self.transaction_open {
            let _ = self.connection.execute_batch("ROLLBACK;");
            self.transaction_open = false;
        }
    }
}

pub(crate) fn execute_insert_entry(
    statement: &mut rusqlite::CachedStatement<'_>,
    entry: &StoredEntry<'_>,
) -> Result<bool, String> {
    let mut saturated = false;
    let mut clamp = |value: u64| -> i64 {
        let (clamped, overflowed) = saturating_sql_i64(value);
        saturated |= overflowed;
        clamped
    };
    let logical_bytes = clamp(entry.logical_bytes);
    let cleanup_bytes = clamp(entry.cleanup_bytes);
    let allocated_bytes = entry.allocated_bytes.map(&mut clamp);
    let notable_files = clamp(entry.notable_files);
    let directories = clamp(entry.directories);
    let folded_files = clamp(entry.folded_files);
    let folded_bytes = clamp(entry.folded_bytes);
    let age0_files = clamp(entry.age0_files);
    let age0_bytes = clamp(entry.age0_bytes);
    let age1_files = clamp(entry.age1_files);
    let age1_bytes = clamp(entry.age1_bytes);
    let unknown_gaps = clamp(entry.unknown_gaps);
    let metadata_bytes = clamp(entry.metadata_bytes);
    let estimated = entry.estimated || saturated;

    statement
        .execute(params![
            entry.dir_id,
            entry.parent_id,
            entry.name,
            entry.path,
            entry.parent_path,
            sql_i64(entry.sequence, "sequence")?,
            entry.kind,
            entry.visible,
            entry.deletion_authorized,
            logical_bytes,
            cleanup_bytes,
            allocated_bytes,
            entry.modified_epoch,
            entry.is_symlink,
            entry.duplicate_link,
            entry.counts_toward_unique,
            entry.directory_complete,
            estimated,
            notable_files,
            directories,
            folded_files,
            folded_bytes,
            age0_files,
            age0_bytes,
            age1_files,
            age1_bytes,
            unknown_gaps,
            entry.metadata_kind,
            metadata_bytes,
            entry.modified_secs,
            entry.modified_nanos,
            entry.changed_secs,
            entry.changed_nanos,
            entry.object_device.map(u64::to_be_bytes),
            entry.object_inode.map(u64::to_be_bytes),
            entry.object_file_id,
            entry.verdict,
            entry.large,
            entry.stale,
            i64::from(entry.subtree_mask),
            i64::from(entry.permanent_safe),
            entry.category_index.map(i64::from),
            i64::from(entry.non_utf8),
        ])
        .map_err(|error| error.to_string())?;
    Ok(saturated)
}

pub(crate) fn saturating_sql_i64(value: u64) -> (i64, bool) {
    match i64::try_from(value) {
        Ok(converted) => (converted, false),
        Err(_) => (i64::MAX, true),
    }
}

pub(crate) fn sql_i64(value: u64, label: &str) -> Result<i64, String> {
    i64::try_from(value).map_err(|_| format!("{label} exceeds SQLite's signed integer range"))
}

pub(crate) const STORE_SIDECAR_SUFFIXES: [&str; 3] = ["-journal", "-wal", "-shm"];

pub(crate) fn store_sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    let mut sidecar = path.as_os_str().to_os_string();
    sidecar.push(suffix);
    sidecar.into()
}

pub(crate) fn remove_store_files(path: &Path) -> Result<(), String> {
    remove_file_if_present(path)?;
    for suffix in STORE_SIDECAR_SUFFIXES {
        remove_file_if_present(&store_sidecar_path(path, suffix))?;
    }
    Ok(())
}

fn remove_file_if_present(path: &Path) -> Result<(), String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    let file_type = metadata.file_type();
    if !file_type.is_file() && !file_type.is_symlink() {
        return Err(format!("scan store component is not a file: {path:?}"));
    }
    fs::remove_file(path).map_err(|error| error.to_string())
}

fn store_file_bytes(path: &Path) -> Result<u64, String> {
    let mut total = 0_u64;
    for candidate in [
        path.to_path_buf(),
        store_sidecar_path(path, "-journal"),
        store_sidecar_path(path, "-wal"),
        store_sidecar_path(path, "-shm"),
    ] {
        match fs::symlink_metadata(&candidate) {
            Ok(metadata) if metadata.file_type().is_file() => {
                total = total
                    .checked_add(metadata.len())
                    .ok_or_else(|| format!("scan store byte total overflow at {candidate:?}"))?;
            }
            Ok(_) => return Err(format!("scan store component is not a file: {candidate:?}")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn representative_entry<'a>(path: &'a str, parent: &'a str, sequence: u64) -> StoredEntry<'a> {
        let name = path.rsplit('/').next().unwrap_or(path);
        StoredEntry {
            dir_id: Some(i64::try_from(sequence + 2).expect("dir id")),
            parent_id: Some(1),
            name,
            path: Some(path),
            parent_path: Some(parent),
            sequence,
            kind: 0,
            visible: true,
            deletion_authorized: true,
            logical_bytes: 4_096,
            cleanup_bytes: 4_096,
            allocated_bytes: Some(4_096),
            modified_epoch: Some(1_700_000_000),
            is_symlink: false,
            duplicate_link: false,
            counts_toward_unique: true,
            directory_complete: true,
            estimated: false,
            notable_files: 0,
            directories: 0,
            folded_files: 0,
            folded_bytes: 0,
            age0_files: 0,
            age0_bytes: 0,
            age1_files: 0,
            age1_bytes: 0,
            unknown_gaps: 0,
            metadata_kind: 0,
            metadata_bytes: 4_096,
            modified_secs: 1_700_000_000,
            modified_nanos: 0,
            changed_secs: 1_700_000_000,
            changed_nanos: 0,
            object_device: Some(1),
            object_inode: Some(sequence),
            object_file_id: None,
            verdict: 1,
            large: false,
            stale: false,
            subtree_mask: 0,
            permanent_safe: true,
            category_index: Some(0),
            non_utf8: false,
        }
    }

    #[test]
    fn five_hundred_gib_volume_with_twenty_gib_free_keeps_ten_gib_untouched() {
        let quota = StoreQuota::for_volume(500 * GIB, 20 * GIB).expect("quota");

        assert_eq!(quota.protected_reserve_bytes, 10 * GIB);
        assert_eq!(quota.budget_bytes, 8 * GIB);
    }

    #[test]
    fn quota_reserve_calculation_rejects_volume_size_overflow() {
        let error = StoreQuota::for_volume(u64::MAX, u64::MAX)
            .expect_err("reserve calculation must fail closed");

        assert!(error.contains("reserve calculation"));
    }

    #[test]
    fn representative_store_footprint_stays_below_the_capacity_tripwire() {
        const ENTRIES: u64 = 20_000;
        const BYTES_PER_ENTRY_TRIPWIRE: u64 = 2_048;
        let temp = tempdir().expect("tempdir");
        let path = temp.path().join("footprint.sqlite3");
        let quota = StoreQuota {
            budget_bytes: 128 * 1024 * 1024,
            protected_reserve_bytes: 0,
        };
        let mut store = ScanStore::create(path.clone(), quota).expect("store");
        for sequence in 0..ENTRIES {
            let parent = format!(
                "/Users/example/Library/Caches/application-{}/nested",
                sequence % 128
            );
            let child = format!("{parent}/cache-record-{sequence:08}.binary");
            store
                .insert_entry(&representative_entry(&child, &parent, sequence))
                .expect("insert");
        }
        let path = store.finish().expect("finish");
        let bytes = store_file_bytes(&path).expect("size");
        let bytes_per_entry = bytes.div_ceil(ENTRIES);
        eprintln!(
            "scan-store footprint receipt: {bytes} bytes for {ENTRIES} entries ({bytes_per_entry} bytes/entry)"
        );

        assert!(
            bytes_per_entry <= BYTES_PER_ENTRY_TRIPWIRE,
            "{bytes_per_entry} bytes/entry exceeded the {BYTES_PER_ENTRY_TRIPWIRE} byte tripwire"
        );
    }

    #[test]
    fn store_stops_before_crossing_its_budget() {
        let temp = tempdir().expect("tempdir");
        let path = temp.path().join("quota.sqlite3");
        let quota = StoreQuota {
            budget_bytes: 256 * 1024,
            protected_reserve_bytes: 0,
        };
        let mut store = ScanStore::create(path, quota).expect("store");
        let mut stopped = false;
        for sequence in 0..20_000 {
            let parent = "/quota/representative-parent";
            let child = format!("{parent}/entry-{sequence:08}-with-a-realistic-name");
            if store
                .insert_entry(&representative_entry(&child, parent, sequence))
                .is_err()
            {
                stopped = true;
                break;
            }
        }

        assert!(stopped, "the bounded store accepted data beyond its budget");
    }

    #[test]
    fn store_rejects_values_outside_sqlite_integer_range() {
        let temp = tempdir().expect("tempdir");
        let path = temp.path().join("overflow.sqlite3");
        let mut store = ScanStore::create(
            path,
            StoreQuota {
                budget_bytes: 128 * 1024 * 1024,
                protected_reserve_bytes: 0,
            },
        )
        .expect("store");
        let mut entry = representative_entry("/quota/entry", "/quota", 1);
        entry.sequence = u64::MAX;

        let error = store
            .insert_entry(&entry)
            .expect_err("u64 sequence values must not wrap into SQLite integers");

        assert!(error.contains("signed integer range"));
    }

    #[test]
    fn query_indexes_are_deferred_and_count_toward_quota() {
        let temp = tempdir().expect("tempdir");
        let path = temp.path().join("indexed.sqlite3");
        let mut store = ScanStore::create(
            path.clone(),
            StoreQuota {
                budget_bytes: 128 * 1024 * 1024,
                protected_reserve_bytes: 0,
            },
        )
        .expect("store");

        let index_count: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_schema
                  WHERE type = 'index' AND name LIKE 'entries_%'",
                [],
                |row| row.get(0),
            )
            .expect("index count");
        assert_eq!(index_count, 0);
        for sequence in 0..256 {
            let parent = "/quota/representative-parent";
            let child = format!("{parent}/entry-{sequence:08}");
            store
                .insert_entry(&representative_entry(&child, parent, sequence))
                .expect("insert");
        }
        let ingest_bytes = store.used_bytes().expect("ingest footprint");
        assert!(ingest_bytes > 0);

        // Set the tripwire at the table-only footprint. Finalization must count
        // deferred indexes and fail before publishing completion.
        store.quota.budget_bytes = ingest_bytes;
        let error = store.finish().expect_err("indexed footprint must count");
        assert!(error.contains("disk budget"));

        let connection = Connection::open(path).expect("failed store");
        let status: Vec<u8> = connection
            .query_row(
                "SELECT value FROM scan_meta WHERE key = 'status'",
                [],
                |row| row.get(0),
            )
            .expect("status");
        assert_eq!(status, b"failed");
        let complete: Vec<u8> = connection
            .query_row(
                "SELECT value FROM scan_meta WHERE key = 'complete'",
                [],
                |row| row.get(0),
            )
            .expect("complete marker");
        assert_eq!(complete, vec![0]);
    }

    fn optional_index_fixture(path: std::path::PathBuf) -> (ScanStore, u64) {
        let mut store = ScanStore::create(
            path,
            StoreQuota {
                budget_bytes: 512 * 1024 * 1024,
                protected_reserve_bytes: 0,
            },
        )
        .expect("store");
        for sequence in 0..20_000 {
            let parent = format!("/fixture/dir-{:03}", sequence % 200);
            let child = format!("{parent}/entry-{sequence:08}.binary");
            let mut entry = representative_entry(&child, &parent, sequence);
            entry.stale = true;
            store.insert_entry(&entry).expect("insert");
        }
        store
            .commit_open_transaction()
            .expect("commit ingest transaction");
        store.create_mandatory_indexes().expect("mandatory indexes");
        let bytes = store.used_bytes().expect("bytes");
        (store, bytes)
    }

    #[test]
    fn optional_index_skipped_under_tight_budget_leaves_file_unchanged() {
        let temp = tempdir().expect("tempdir");
        let (mut store, bytes_before) =
            optional_index_fixture(temp.path().join("optional-skip.sqlite3"));
        let pages_before: i64 = store
            .connection
            .query_row("PRAGMA page_count", [], |row| row.get(0))
            .expect("pages");
        store.quota.budget_bytes = bytes_before;
        store.create_optional_indexes().expect("optional indexes");

        let bytes_after = store.used_bytes().expect("bytes");
        let pages_after: i64 = store
            .connection
            .query_row("PRAGMA page_count", [], |row| row.get(0))
            .expect("pages");
        assert_eq!(
            bytes_after, bytes_before,
            "a rejected optional index must not grow the file"
        );
        assert_eq!(
            pages_after, pages_before,
            "a rejected optional index must not leave pages behind"
        );
        let stale_index: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_schema
                  WHERE type = 'index' AND name = 'entries_visible_stale_path'",
                [],
                |row| row.get(0),
            )
            .expect("index count");
        assert_eq!(stale_index, 0);
    }

    #[test]
    fn optional_index_created_when_budget_allows() {
        let temp = tempdir().expect("tempdir");
        let (store, bytes_before) =
            optional_index_fixture(temp.path().join("optional-keep.sqlite3"));
        store.create_optional_indexes().expect("optional indexes");
        let bytes_after = store.used_bytes().expect("bytes");
        assert!(bytes_after > bytes_before);
        let stale_index: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_schema
                  WHERE type = 'index' AND name = 'entries_visible_stale_path'",
                [],
                |row| row.get(0),
            )
            .expect("index count");
        assert_eq!(stale_index, 1);
    }

    #[test]
    fn finish_with_tight_budget_completes_within_accounted_budget() {
        let temp = tempdir().expect("tempdir");
        let (calibration, bytes_base) =
            optional_index_fixture(temp.path().join("optional-calibration.sqlite3"));
        drop(calibration);

        let path = temp.path().join("optional-tight.sqlite3");
        let mut store = ScanStore::create(
            path.clone(),
            StoreQuota {
                budget_bytes: 512 * 1024 * 1024,
                protected_reserve_bytes: 0,
            },
        )
        .expect("store");
        for sequence in 0..20_000 {
            let parent = format!("/fixture/dir-{:03}", sequence % 200);
            let child = format!("{parent}/entry-{sequence:08}.binary");
            let mut entry = representative_entry(&child, &parent, sequence);
            entry.stale = true;
            store.insert_entry(&entry).expect("insert");
        }
        let page_size: i64 = store
            .connection
            .query_row("PRAGMA page_size", [], |row| row.get(0))
            .expect("page size");
        let page_size = u64::try_from(page_size).expect("page size is positive");
        store.quota.budget_bytes = bytes_base + page_size * 8;
        let finished = store.finish().expect("tight-budget finish");

        let connection = Connection::open(&finished).expect("open finished");
        let status: Vec<u8> = connection
            .query_row(
                "SELECT value FROM scan_meta WHERE key = 'status'",
                [],
                |row| row.get(0),
            )
            .expect("status");
        assert_eq!(status, b"complete");
        drop(connection);
        let bytes = store_file_bytes(&finished).expect("finished bytes");
        assert!(
            bytes <= bytes_base + page_size * 8 + page_size,
            "finished store grew beyond its accounted budget: {bytes} > {bytes_base} + 9 pages"
        );
        let connection = Connection::open(&finished).expect("open finished");
        let stale_index: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_schema
                  WHERE type = 'index' AND name = 'entries_visible_stale_path'",
                [],
                |row| row.get(0),
            )
            .expect("index count");
        assert_eq!(
            stale_index, 0,
            "the over-budget optional index must be skipped"
        );
    }

    #[test]
    fn hardlink_identity_table_skips_single_links_and_deduplicates_objects() {
        let temp = tempdir().expect("tempdir");
        let mut store = ScanStore::create(
            temp.path().join("hardlinks.sqlite3"),
            StoreQuota {
                budget_bytes: 128 * 1024 * 1024,
                protected_reserve_bytes: 0,
            },
        )
        .expect("store");

        assert!(store
            .register_hardlink("darwin", Some(1), Some((7, 11)))
            .expect("single link"));
        assert!(store
            .register_hardlink("darwin", Some(2), Some((7, 11)))
            .expect("first hardlink"));
        assert!(!store
            .register_hardlink("darwin", Some(2), Some((7, 11)))
            .expect("duplicate hardlink"));

        let identity_count: i64 = store
            .connection
            .query_row("SELECT COUNT(*) FROM hardlink_identities", [], |row| {
                row.get(0)
            })
            .expect("identity count");
        assert_eq!(identity_count, 1);
    }

    #[test]
    fn quota_for_nonexistent_nested_cache_path_uses_nearest_existing_ancestor() {
        let temp = tempdir().expect("tempdir");
        let fresh_install_scans_dir = temp
            .path()
            .join(crate::app_identity::APP_IDENTIFIER)
            .join("scans");
        assert!(!fresh_install_scans_dir.exists());

        let quota = StoreQuota::for_path(&fresh_install_scans_dir)
            .expect("quota should inspect the nearest existing parent directory");
        assert!(quota.budget_bytes > 0);
    }

    #[test]
    fn cancelled_finalize_skips_optional_indexes_while_keeping_mandatory_queries() {
        let temp = tempdir().expect("tempdir");
        let path = temp.path().join("cancelled-finalize.sqlite3");
        let mut store = ScanStore::create(
            path.clone(),
            StoreQuota {
                budget_bytes: 256 * 1024 * 1024,
                protected_reserve_bytes: 0,
            },
        )
        .expect("store");
        for sequence in 0..256 {
            let parent = "/fixture/dir";
            let child = format!("{parent}/entry-{sequence:04}.bin");
            let mut entry = representative_entry(&child, parent, sequence);
            entry.stale = true;
            store.insert_entry(&entry).expect("insert");
        }
        let cancel = AtomicBool::new(true);
        let mut summary = ScanSummary::default();
        store
            .finalize_cancellable(
                ScanCompletion::Complete,
                &mut summary,
                Instant::now(),
                &cancel,
            )
            .expect("cancelled finalize succeeds");
        drop(store);

        let connection = Connection::open(&path).expect("open store");
        let status: Vec<u8> = connection
            .query_row(
                "SELECT value FROM scan_meta WHERE key = 'status'",
                [],
                |row| row.get(0),
            )
            .expect("status");
        assert_eq!(status, b"cancelled");
        let optional_count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_schema
                  WHERE type = 'index' AND name LIKE 'entries_visible%_path'",
                [],
                |row| row.get(0),
            )
            .expect("optional indexes");
        assert_eq!(optional_count, 0);
        let mandatory_large: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_schema
                  WHERE type = 'index' AND name = 'entries_visible_large'",
                [],
                |row| row.get(0),
            )
            .expect("mandatory large index");
        assert_eq!(mandatory_large, 1);
    }

    #[test]
    fn saturating_rollup_beyond_i64_max_marks_estimated_without_failing_store() {
        let temp = tempdir().expect("tempdir");
        let path = temp.path().join("overflow-rollup.sqlite3");
        let mut store = ScanStore::create(
            path.clone(),
            StoreQuota {
                budget_bytes: 256 * 1024 * 1024,
                protected_reserve_bytes: 0,
            },
        )
        .expect("store");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
            assert_eq!(
                mode, 0o600,
                "store DB must be mode 0600 immediately at creation"
            );
        }
        let mut huge = representative_entry("/fixture/huge-dir", "/fixture", 1);
        huge.logical_bytes = (i64::MAX as u64) + 1;
        huge.cleanup_bytes = (i64::MAX as u64) + 1;
        huge.allocated_bytes = Some((i64::MAX as u64) + 1);
        huge.stale = true;
        store.insert_entry(&huge).expect("overflow entry saturates");

        // H10: identical display strings with different non_utf8 flag do not collide on UNIQUE.
        let mut utf8_literal = representative_entry("/fixture/bad [non-utf8:ff]", "/fixture", 2);
        utf8_literal.non_utf8 = false;
        store.insert_entry(&utf8_literal).expect("utf8 insert");
        let mut non_utf8 = representative_entry("/fixture/bad [non-utf8:ff]", "/fixture", 3);
        non_utf8.non_utf8 = true;
        non_utf8.deletion_authorized = false;
        store.insert_entry(&non_utf8).expect("non_utf8 insert");

        let mut summary = ScanSummary {
            root_logical_bytes: (i64::MAX as u64) + 1,
            ..ScanSummary::default()
        };
        store
            .finalize(ScanCompletion::Complete, &mut summary, Instant::now())
            .expect("finalize succeeds");
        drop(store);

        let connection = Connection::open(&path).expect("open");
        let (stored_bytes, estimated): (i64, i64) = connection
            .query_row(
                "SELECT logical_bytes, estimated FROM entries WHERE path = '/fixture/huge-dir'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("huge row");
        assert_eq!(stored_bytes, i64::MAX);
        assert_eq!(estimated, 1);
    }
}
