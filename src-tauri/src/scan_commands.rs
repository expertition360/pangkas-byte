//! Tauri command layer for the scan engine.
//!
//! Scan lifecycle and IPC contract:
//!
//! - One live scan at a time. Starting a new scan cancels the running one.
//! - Progress events (`scan://progress`) coalesce: never more often than
//!   250 ms apart, in addition to the engine's own 5,000-entry batching.
//! - Native scans retain terminal results in a bounded SQLite store and return
//!   a JSON handle; the legacy in-memory test path still exercises bincode.
//! - The cancel flag lives in [`ScanRegistry`]; its key never enters a
//!   build artifact or log.

use crate::app_identity::{dir_contains_only_entry, is_real_dir};
use crate::scan::authority::ScanAuthorization;
use crate::scan::classifier::RuntimeClassifierConfig;
use crate::scan::model::ScanResult;
use crate::scan::refresh::{refresh_store_subtrees, SubtreeRefreshOutcome};
use crate::scan::results::{
    CleanupReviewBatch, HierarchicalTreemapView, ResultFilter, ResultPage, ResultReadySnapshot,
    ResultSelection, ResultSelectionView, ResultTreeChildPage, ResultTreeChildrenQuery,
    ResultTreeQuery, ResultTreeReveal, ResultTreeSelectionStatus, ResultTreeSelectionView,
    ResultTreeWindow, ScanResultStore, ScanResultStorePool, TreemapDetail,
};
#[cfg(test)]
use crate::scan::run_scan;
use crate::scan::store::{remove_store_files, StoreQuota, STORE_SIDECAR_SUFFIXES};
use crate::scan::{run_scan_to_store_with_runtime, Progress, ScanOptions};
use serde::Serialize;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};

/// How often progress events may reach the webview, on top of the engine's
/// entry-count batching.
pub const PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(250);
const MAX_IPC_PRESERVE_PREFIXES: usize = 256;
const MAX_IPC_PATHS: usize = 10_000;
const MAX_IPC_EXPANDED_PATHS: usize = 4_096;
const MAX_ACTIVE_REVIEW_TOKENS: usize = 16;
const INSTANCE_DIR_PREFIX: &str = "instance-";
const INSTANCE_LOCK_FILE: &str = ".owner.lock";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReviewTokenTarget {
    Selection(String),
    Paths(Vec<String>),
}

#[derive(Debug, Clone)]
struct ReviewTokenGrant {
    scan_id: String,
    target: ReviewTokenTarget,
    issued_at: Instant,
}

struct InstanceStoreOwner {
    dir: PathBuf,
    _lock: File,
}

pub(crate) fn canonical_selection_fingerprint(selection: &ResultSelection) -> String {
    let mut filters: Vec<&'static str> = selection
        .matching_filters
        .iter()
        .map(|filter| match filter {
            ResultFilter::All => "all",
            ResultFilter::Safe => "safe",
            ResultFilter::Review => "review",
            ResultFilter::Large => "large",
            ResultFilter::Stale => "stale",
        })
        .collect();
    filters.sort_unstable();
    filters.dedup();

    let mut included = selection.included_paths.clone();
    included.sort();
    included.dedup();

    let mut excluded = selection.excluded_paths.clone();
    excluded.sort();
    excluded.dedup();

    serde_json::to_string(&(filters, included, excluded)).unwrap_or_default()
}

pub(crate) fn canonical_paths_target(paths: &[String]) -> ReviewTokenTarget {
    let mut normalized = paths.to_vec();
    normalized.sort();
    normalized.dedup();
    ReviewTokenTarget::Paths(normalized)
}

#[derive(Debug, Default, PartialEq, Eq)]
enum PendingRefreshState {
    /// Store matches disk; no mutations have occurred since the last full scan
    /// or completed incremental refresh.
    #[default]
    Clean,
    /// Bounded, confirmed mutated paths eligible for incremental refresh.
    Paths(Vec<PathBuf>),
    /// Store is dirty in a way that requires a full rescan (overflowed > 256
    /// paths, partial failure, incomplete batch, or declined incremental
    /// refresh). Sticky until a full scan completes cleanly.
    NeedsFullRescan,
}

#[derive(Default)]
struct ScanState {
    active: Option<Arc<AtomicBool>>,
    latest: Option<StoredScan>,
    authority: Option<ScanAuthorization>,
    pending_refresh: PendingRefreshState,
    review_tokens: HashMap<String, ReviewTokenGrant>,
    instance_owner: Option<InstanceStoreOwner>,
}

#[derive(Clone)]
struct StoredScan {
    scan_id: String,
    store_path: PathBuf,
    pool: Arc<ScanResultStorePool>,
}

impl StoredScan {
    fn new(scan_id: String, store_path: PathBuf) -> Self {
        let pool = ScanResultStorePool::new(store_path.clone());
        Self {
            scan_id,
            store_path,
            pool,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanHandle {
    pub scan_id: String,
    pub cancelled: bool,
}

/// Registry of the live scan, latest deletion authority, and native operation
/// lease shared by scan, cleanup, and restore. Read-only result queries take a
/// shared read lease while scans, cleanup, and restore take an exclusive write
/// lease.
#[derive(Default)]
pub struct ScanRegistry {
    state: Mutex<ScanState>,
    operation: RwLock<()>,
}

impl ScanRegistry {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, ScanState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Register a new scan as active, cancelling any previous one
    /// ("a new scan cancels the old"). Returns this scan's cancel flag.
    pub fn begin(&self) -> Arc<AtomicBool> {
        let mut guard = self.lock_state();
        if let Some(previous) = guard.active.as_ref() {
            previous.store(true, Ordering::Relaxed);
        }
        let flag = Arc::new(AtomicBool::new(false));
        guard.active = Some(flag.clone());
        if let Some(previous_session) = guard.latest.take() {
            previous_session.pool.close();
        }
        guard.authority = None;
        guard.pending_refresh = PendingRefreshState::Clean;
        guard.review_tokens.clear();
        flag
    }

    /// Cancel the live scan. Returns false when nothing is running.
    pub fn cancel_current(&self) -> bool {
        let guard = self.lock_state();
        match guard.active.as_ref() {
            Some(flag) => {
                flag.store(true, Ordering::Relaxed);
                true
            }
            None => false,
        }
    }

    /// Clear the registry slot when this scan's own flag finishes, so a stale
    /// finished flag cannot be cancelled meaningfully later.
    #[cfg(test)]
    pub fn finish(&self, flag: &Arc<AtomicBool>) -> bool {
        let mut guard = self.lock_state();
        if let Some(active) = guard.active.as_ref() {
            if Arc::ptr_eq(active, flag) {
                guard.active = None;
                return true;
            }
        }
        false
    }

    /// Run `action` when `flag` owns the live registry slot. The registry lock
    /// is released before invoking `action` so IPC emissions never run under a
    /// mutex.
    pub fn with_active(&self, flag: &Arc<AtomicBool>, action: impl FnOnce()) -> bool {
        let active = {
            let guard = self.lock_state();
            guard
                .active
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, flag))
        };
        if active {
            action();
            true
        } else {
            false
        }
    }

    pub fn is_active(&self, flag: &Arc<AtomicBool>) -> bool {
        let guard = self.lock_state();
        guard
            .active
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, flag))
    }

    /// Currently active flag, if any. Test helper.
    #[cfg(test)]
    pub fn active_flag(&self) -> Option<Arc<AtomicBool>> {
        self.lock_state().active.clone()
    }

    pub fn acquire_operation(&self) -> Result<RwLockWriteGuard<'_, ()>, String> {
        self.operation
            .write()
            .map_err(|_| "native operation lease is poisoned".to_owned())
    }

    pub fn acquire_read_operation(&self) -> Result<RwLockReadGuard<'_, ()>, String> {
        self.operation
            .read()
            .map_err(|_| "native operation lease is poisoned".to_owned())
    }

    pub fn latest_authorization(&self, scan_id: &str) -> Result<ScanAuthorization, String> {
        let guard = self
            .state
            .lock()
            .map_err(|_| "scan registry is poisoned".to_owned())?;
        let authority = guard
            .authority
            .as_ref()
            .ok_or_else(|| "no complete latest scan authorizes deletion".to_owned())?;
        if authority.scan_id() != scan_id {
            return Err("scan_id is stale or unknown".to_owned());
        }
        Ok(authority.clone())
    }

    fn latest_session(&self, scan_id: &str) -> Result<StoredScan, String> {
        let guard = self
            .state
            .lock()
            .map_err(|_| "scan registry is poisoned".to_owned())?;
        let session = guard
            .latest
            .as_ref()
            .ok_or_else(|| "no completed latest scan is available".to_owned())?;
        if session.scan_id != scan_id {
            return Err("scan_id is stale or unknown".to_owned());
        }
        Ok(session.clone())
    }

    pub fn latest_store_path(&self, scan_id: &str) -> Result<PathBuf, String> {
        Ok(self.latest_session(scan_id)?.store_path)
    }

    pub fn invalidate_authority(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.authority = None;
            guard.review_tokens.clear();
        }
    }

    pub(crate) fn issue_review_token(&self, scan_id: &str, target: ReviewTokenTarget) -> String {
        let mut guard = self.lock_state();
        if guard.review_tokens.len() >= MAX_ACTIVE_REVIEW_TOKENS {
            if let Some(oldest_key) = guard
                .review_tokens
                .iter()
                .min_by_key(|(_, grant)| grant.issued_at)
                .map(|(key, _)| key.clone())
            {
                guard.review_tokens.remove(&oldest_key);
            }
        }
        let token = uuid::Uuid::new_v4().simple().to_string();
        guard.review_tokens.insert(
            token.clone(),
            ReviewTokenGrant {
                scan_id: scan_id.to_owned(),
                target,
                issued_at: Instant::now(),
            },
        );
        token
    }

    pub(crate) fn validate_review_token(
        &self,
        token: &str,
        scan_id: &str,
        expected: &ReviewTokenTarget,
    ) -> Result<(), String> {
        if token.trim().is_empty() {
            return Err("cleanup requires a fresh review confirmation token".to_owned());
        }
        let guard = self.lock_state();
        let grant = guard.review_tokens.get(token).ok_or_else(|| {
            "cleanup review token is missing, expired, or already used".to_owned()
        })?;
        if grant.scan_id != scan_id || &grant.target != expected {
            return Err("cleanup review token does not match the reviewed selection".to_owned());
        }
        Ok(())
    }

    pub(crate) fn consume_review_token(
        &self,
        token: &str,
        scan_id: &str,
        expected: &ReviewTokenTarget,
    ) -> Result<(), String> {
        if token.trim().is_empty() {
            return Err("cleanup requires a fresh review confirmation token".to_owned());
        }
        let mut guard = self.lock_state();
        let matches = guard
            .review_tokens
            .get(token)
            .is_some_and(|grant| grant.scan_id == scan_id && &grant.target == expected);
        if !matches {
            return Err("cleanup review token is missing, expired, or does not match the reviewed selection".to_owned());
        }
        guard.review_tokens.remove(token);
        Ok(())
    }

    /// Ensure this process holds an exclusive lock on its own subdirectory
    /// under `scans_root` so concurrent app instances can never unlink each
    /// other's active SQLite scan stores.
    pub(crate) fn ensure_instance_store_dir(&self, scans_root: &Path) -> Result<PathBuf, String> {
        let mut guard = self.lock_state();
        if let Some(owner) = guard.instance_owner.as_ref() {
            if owner.dir.starts_with(scans_root) && owner.dir.is_dir() {
                return Ok(owner.dir.clone());
            }
        }
        fs::create_dir_all(scans_root).map_err(|error| error.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = fs::set_permissions(scans_root, fs::Permissions::from_mode(0o700));
        }
        let dir = scans_root.join(format!(
            "{INSTANCE_DIR_PREFIX}{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        }
        let lock_path = dir.join(INSTANCE_LOCK_FILE);
        let lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|error| format!("cannot open instance scan lock {lock_path:?}: {error}"))?;
        lock_file
            .try_lock()
            .map_err(|error| format!("cannot lock instance scan directory {dir:?}: {error}"))?;
        guard.instance_owner = Some(InstanceStoreOwner {
            dir: dir.clone(),
            _lock: lock_file,
        });
        Ok(dir)
    }

    pub fn record_changed_paths(&self, paths: Vec<PathBuf>) {
        let mut guard = self.lock_state();
        if guard.latest.is_none() {
            guard.pending_refresh = PendingRefreshState::Clean;
            return;
        }
        if paths.is_empty() || paths.len() > crate::scan::refresh::MAX_INCREMENTAL_REFRESH_PATHS {
            guard.pending_refresh = PendingRefreshState::NeedsFullRescan;
            return;
        }
        match &mut guard.pending_refresh {
            PendingRefreshState::Clean => {
                guard.pending_refresh = PendingRefreshState::Paths(paths);
            }
            PendingRefreshState::Paths(existing) => {
                if existing.len().saturating_add(paths.len())
                    > crate::scan::refresh::MAX_INCREMENTAL_REFRESH_PATHS
                {
                    guard.pending_refresh = PendingRefreshState::NeedsFullRescan;
                } else {
                    existing.extend(paths);
                }
            }
            PendingRefreshState::NeedsFullRescan => {
                // Sticky taint: once a prior mutation requires a full rescan,
                // a later small mutation (such as Restore) must never clear it.
            }
        }
    }

    pub fn clear_changed_paths(&self) {
        let mut guard = self.lock_state();
        guard.pending_refresh = if guard.latest.is_some() {
            PendingRefreshState::NeedsFullRescan
        } else {
            PendingRefreshState::Clean
        };
    }

    fn take_pending_refresh_target(&self) -> Option<(PathBuf, Vec<PathBuf>, String)> {
        let mut guard = self.lock_state();
        if guard.active.is_some() {
            return None;
        }
        let changed_paths = match std::mem::replace(
            &mut guard.pending_refresh,
            PendingRefreshState::NeedsFullRescan,
        ) {
            PendingRefreshState::Paths(paths) => paths,
            PendingRefreshState::Clean => {
                guard.pending_refresh = PendingRefreshState::Clean;
                return None;
            }
            PendingRefreshState::NeedsFullRescan => return None,
        };
        let Some(previous) = guard.latest.take() else {
            guard.pending_refresh = PendingRefreshState::Clean;
            return None;
        };
        previous.pool.close();
        guard.authority = None;
        Some((previous.store_path, changed_paths, previous.scan_id))
    }

    #[cfg(test)]
    fn install_authority(&self, authority: ScanAuthorization) {
        self.state.lock().expect("registry").authority = Some(authority);
    }

    #[cfg(test)]
    fn has_authority(&self, scan_id: &str) -> bool {
        self.latest_authorization(scan_id).is_ok()
    }
}

#[cfg(test)]
fn finish_registered_scan<T>(
    registry: &ScanRegistry,
    flag: &Arc<AtomicBool>,
    outcome: Result<T, String>,
    authority: Option<ScanAuthorization>,
    on_success: impl FnOnce(),
) -> Result<T, String> {
    finish_registered_scan_with_session(registry, flag, outcome, None, authority, on_success)
}

fn finish_registered_scan_with_session<T>(
    registry: &ScanRegistry,
    flag: &Arc<AtomicBool>,
    outcome: Result<T, String>,
    session: Option<StoredScan>,
    authority: Option<ScanAuthorization>,
    on_success: impl FnOnce(),
) -> Result<T, String> {
    let should_notify = {
        let mut guard = registry.lock_state();
        if !guard
            .active
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, flag))
        {
            return Err("scan superseded by a newer scan".to_owned());
        }

        let ok = outcome.is_ok();
        if ok {
            guard.latest = session;
            guard.authority = authority;
            guard.pending_refresh = PendingRefreshState::Clean;
        } else {
            guard.latest = None;
            guard.pending_refresh = PendingRefreshState::Clean;
        }
        guard.active = None;
        ok
    };
    if should_notify {
        on_success();
    }
    outcome
}

/// Time-gated pass-through deciding whether a progress snapshot may be sent.
///
/// The first observation always passes; afterwards an observation passes only
/// when at least [`PROGRESS_MIN_INTERVAL`] has elapsed since the last pass.
#[derive(Debug)]
pub struct ProgressThrottle {
    last_emit: Option<Instant>,
    min_interval: Duration,
}

impl ProgressThrottle {
    pub fn new(min_interval: Duration) -> Self {
        ProgressThrottle {
            last_emit: None,
            min_interval,
        }
    }

    pub fn allow(&mut self, now: Instant) -> bool {
        let allowed = match self.last_emit {
            None => true,
            Some(last) => now.duration_since(last) >= self.min_interval,
        };
        if allowed {
            self.last_emit = Some(now);
        }
        allowed
    }
}

/// Outcome of running one scan through the command layer: the decoded result
/// plus its bincode-1.x-compatible wire form (used by wire contract tests).
#[cfg(test)]
pub struct ExecutedScan {
    /// Kept alongside `encoded` so tests and callers can assert on semantics
    /// without decoding.
    pub result: ScanResult,
    pub encoded: Vec<u8>,
    pub authorization: Option<ScanAuthorization>,
}

/// Drive one scan to completion, forwarding throttled progress snapshots.
///
/// Testable without a Tauri runtime: callers inject the progress sink.
#[cfg(test)]
pub fn execute_scan(
    options: ScanOptions,
    cancel: Arc<AtomicBool>,
    on_progress: &mut dyn FnMut(&Progress),
) -> Result<ExecutedScan, String> {
    let mut throttle = ProgressThrottle::new(PROGRESS_MIN_INTERVAL);
    let mut result = run_scan(&options, &cancel, &mut |progress| {
        if throttle.allow(Instant::now()) {
            on_progress(progress);
        }
    })
    .map_err(|err| format!("{err:?}"))?;

    // Walking is complete, but a large tree still needs serialization before
    // IPC can return it. Emit this stage unthrottled so the UI never appears
    // stuck between the last directory and the results screen.
    on_progress(&Progress {
        entries_seen: result.entries_seen,
        bytes_seen: result.root.logical_bytes,
        current_dir: result.root.path.clone(),
        phase: "finalizing",
    });

    let authorization = if result.cancelled {
        None
    } else {
        let scan_id = uuid::Uuid::new_v4().simple().to_string();
        result.scan_id = Some(scan_id.clone());
        Some(ScanAuthorization::from_result(scan_id, &mut result))
    };

    let encoded = encode_wire_result(&result)?;
    Ok(ExecutedScan {
        result,
        encoded,
        authorization,
    })
}

/// Decode helper mirroring `execute_scan`'s encoding. Lives beside the
/// encoder so the wire format has exactly one definition each side. The
/// frontend adapter owns the matching JS decoder.
#[cfg(test)]
pub fn decode_result(bytes: &[u8]) -> Result<ScanResult, String> {
    decode_wire_result(bytes)
}

#[cfg(test)]
fn encode_wire_result(result: &ScanResult) -> Result<Vec<u8>, String> {
    use crate::scan::model::{DirNode, FileNode, Gap, GapStatus, TreeNode};

    fn write_u8(buf: &mut Vec<u8>, value: u8) {
        buf.push(value);
    }
    fn write_bool(buf: &mut Vec<u8>, value: bool) {
        write_u8(buf, u8::from(value));
    }
    fn write_u32(buf: &mut Vec<u8>, value: u32) {
        buf.extend_from_slice(&value.to_le_bytes());
    }
    fn write_u64(buf: &mut Vec<u8>, value: u64) {
        buf.extend_from_slice(&value.to_le_bytes());
    }
    fn write_i64(buf: &mut Vec<u8>, value: i64) {
        buf.extend_from_slice(&value.to_le_bytes());
    }
    fn write_str(buf: &mut Vec<u8>, value: &str) {
        write_u64(buf, value.len() as u64);
        buf.extend_from_slice(value.as_bytes());
    }
    fn write_path(buf: &mut Vec<u8>, path: &std::path::Path) -> Result<(), String> {
        let text = path
            .to_str()
            .ok_or_else(|| format!("wire path is not valid UTF-8: {path:?}"))?;
        write_str(buf, text);
        Ok(())
    }
    fn write_file(buf: &mut Vec<u8>, file: &FileNode) -> Result<(), String> {
        write_path(buf, &file.path)?;
        write_u64(buf, file.logical_bytes);
        match file.allocated_bytes {
            None => write_u8(buf, 0),
            Some(bytes) => {
                write_u8(buf, 1);
                write_u64(buf, bytes);
            }
        }
        write_i64(buf, file.modified_time);
        write_bool(buf, file.is_symlink);
        write_bool(buf, file.duplicate_link);
        write_bool(buf, file.counts_toward_unique);
        Ok(())
    }
    fn write_dir(buf: &mut Vec<u8>, dir: &DirNode) -> Result<(), String> {
        write_path(buf, &dir.path)?;
        write_u64(buf, dir.logical_bytes);
        write_u64(buf, dir.allocated_bytes);
        write_bool(buf, dir.allocated_known);
        write_u64(buf, dir.notable_files);
        write_u64(buf, dir.directories);
        write_u64(buf, dir.folded_files);
        write_u64(buf, dir.folded_bytes);
        for band in &dir.age_bands {
            write_u64(buf, band.files);
            write_u64(buf, band.bytes);
        }
        write_u64(buf, dir.unknown_gaps);
        write_bool(buf, dir.estimated);
        write_u64(buf, dir.children.len() as u64);
        for child in &dir.children {
            match child {
                TreeNode::Dir(node) => {
                    write_u32(buf, 0);
                    write_dir(buf, node)?;
                }
                TreeNode::File(node) => {
                    write_u32(buf, 1);
                    write_file(buf, node)?;
                }
            }
        }
        Ok(())
    }
    fn write_gap(buf: &mut Vec<u8>, gap: &Gap) -> Result<(), String> {
        write_path(buf, &gap.path)?;
        let variant = match gap.status {
            GapStatus::PermissionDenied => 0_u32,
            GapStatus::ReadError => 1_u32,
            GapStatus::ExcludedMount => 2_u32,
        };
        write_u32(buf, variant);
        Ok(())
    }

    let mut buf = Vec::new();
    write_dir(&mut buf, &result.root)?;
    write_bool(&mut buf, result.cancelled);
    write_u64(&mut buf, result.entries_seen);
    write_u64(&mut buf, result.policy_skips);
    write_u64(&mut buf, result.duration_ms);
    write_u64(&mut buf, result.gaps.len() as u64);
    for gap in &result.gaps {
        write_gap(&mut buf, gap)?;
    }
    write_u64(&mut buf, result.gap_overflow);
    match &result.scan_id {
        None => write_u8(&mut buf, 0),
        Some(id) => {
            write_u8(&mut buf, 1);
            write_str(&mut buf, id);
        }
    }
    Ok(buf)
}

#[cfg(test)]
fn decode_wire_result(bytes: &[u8]) -> Result<ScanResult, String> {
    use crate::scan::model::{AgeBand, DirNode, FileNode, Gap, GapStatus, TreeNode};

    struct Reader<'a> {
        bytes: &'a [u8],
        offset: usize,
    }
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
            let end = self
                .offset
                .checked_add(n)
                .ok_or_else(|| "wire decode offset overflow".to_owned())?;
            if end > self.bytes.len() {
                return Err(format!(
                    "wire decode overrun: need {n} bytes at {}, have {}",
                    self.offset,
                    self.bytes.len()
                ));
            }
            let slice = &self.bytes[self.offset..end];
            self.offset = end;
            Ok(slice)
        }
        fn u8(&mut self) -> Result<u8, String> {
            Ok(self.take(1)?[0])
        }
        fn bool(&mut self) -> Result<bool, String> {
            match self.u8()? {
                0 => Ok(false),
                1 => Ok(true),
                other => Err(format!("wire decode: invalid bool {other}")),
            }
        }
        fn u32(&mut self) -> Result<u32, String> {
            Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
        }
        fn u64(&mut self) -> Result<u64, String> {
            Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
        }
        fn i64(&mut self) -> Result<i64, String> {
            Ok(i64::from_le_bytes(self.take(8)?.try_into().unwrap()))
        }
        fn string(&mut self) -> Result<String, String> {
            let len = usize::try_from(self.u64()?)
                .map_err(|_| "wire decode string length overflow".to_owned())?;
            let raw = self.take(len)?;
            std::str::from_utf8(raw)
                .map(str::to_owned)
                .map_err(|error| format!("wire decode invalid UTF-8: {error}"))
        }
        fn file(&mut self) -> Result<FileNode, String> {
            let path = PathBuf::from(self.string()?);
            let logical_bytes = self.u64()?;
            let allocated_bytes = match self.u8()? {
                0 => None,
                1 => Some(self.u64()?),
                other => return Err(format!("wire decode: invalid option tag {other}")),
            };
            let modified_time = self.i64()?;
            let is_symlink = self.bool()?;
            let duplicate_link = self.bool()?;
            let counts_toward_unique = self.bool()?;
            Ok(FileNode {
                path,
                logical_bytes,
                allocated_bytes,
                modified_time,
                is_symlink,
                duplicate_link,
                counts_toward_unique,
            })
        }
        fn dir(&mut self) -> Result<DirNode, String> {
            let path = PathBuf::from(self.string()?);
            let logical_bytes = self.u64()?;
            let allocated_bytes = self.u64()?;
            let allocated_known = self.bool()?;
            let notable_files = self.u64()?;
            let directories = self.u64()?;
            let folded_files = self.u64()?;
            let folded_bytes = self.u64()?;
            let age_bands = [
                AgeBand {
                    files: self.u64()?,
                    bytes: self.u64()?,
                },
                AgeBand {
                    files: self.u64()?,
                    bytes: self.u64()?,
                },
            ];
            let unknown_gaps = self.u64()?;
            let estimated = self.bool()?;
            let child_count = usize::try_from(self.u64()?)
                .map_err(|_| "wire decode child count overflow".to_owned())?;
            let mut children = Vec::with_capacity(child_count);
            for _ in 0..child_count {
                match self.u32()? {
                    0 => children.push(TreeNode::Dir(self.dir()?)),
                    1 => children.push(TreeNode::File(self.file()?)),
                    other => return Err(format!("wire decode: unknown tree node tag {other}")),
                }
            }
            Ok(DirNode {
                path,
                logical_bytes,
                allocated_bytes,
                allocated_known,
                notable_files,
                directories,
                folded_files,
                folded_bytes,
                age_bands,
                unknown_gaps,
                estimated,
                children,
                subtree_mask: 0,
                self_mask: 0,
            })
        }
        fn gap(&mut self) -> Result<Gap, String> {
            let path = PathBuf::from(self.string()?);
            let status = match self.u32()? {
                0 => GapStatus::PermissionDenied,
                1 => GapStatus::ReadError,
                2 => GapStatus::ExcludedMount,
                other => return Err(format!("wire decode: unknown gap status {other}")),
            };
            Ok(Gap { path, status })
        }
    }

    let mut reader = Reader { bytes, offset: 0 };
    let root = reader.dir()?;
    let cancelled = reader.bool()?;
    let entries_seen = reader.u64()?;
    let policy_skips = reader.u64()?;
    let duration_ms = reader.u64()?;
    let gap_count =
        usize::try_from(reader.u64()?).map_err(|_| "wire decode gap count overflow".to_owned())?;
    let mut gaps = Vec::with_capacity(gap_count);
    for _ in 0..gap_count {
        gaps.push(reader.gap()?);
    }
    let gap_overflow = reader.u64()?;
    let scan_id = match reader.u8()? {
        0 => None,
        1 => Some(reader.string()?),
        other => return Err(format!("wire decode: invalid scan_id option {other}")),
    };
    if reader.offset != reader.bytes.len() {
        return Err(format!(
            "wire decode: {} trailing bytes remain",
            reader.bytes.len() - reader.offset
        ));
    }
    Ok(ScanResult {
        root,
        cancelled,
        entries_seen,
        policy_skips,
        duration_ms,
        gaps,
        gap_overflow,
        authorization_items: Vec::new(),
        scan_id,
    })
}

fn execute_scan_to_store(
    options: ScanOptions,
    runtime_classifier: RuntimeClassifierConfig,
    cancel: Arc<AtomicBool>,
    store_path: PathBuf,
    quota: StoreQuota,
    on_progress: &mut dyn FnMut(&Progress),
) -> Result<ScanResult, String> {
    let mut throttle = ProgressThrottle::new(PROGRESS_MIN_INTERVAL);
    let mut emitted_finalizing = false;
    let result = run_scan_to_store_with_runtime(
        &options,
        runtime_classifier,
        &cancel,
        &mut |progress| {
            if progress.phase == "finalizing" {
                emitted_finalizing = true;
                on_progress(progress);
            } else if throttle.allow(Instant::now()) {
                on_progress(progress);
            }
        },
        store_path,
        quota,
    )
    .map_err(|error| error.to_string())?;
    if !emitted_finalizing {
        on_progress(&Progress {
            entries_seen: result.entries_seen,
            bytes_seen: result.root.logical_bytes,
            current_dir: result.root.path.clone(),
            phase: "finalizing",
        });
    }
    Ok(result)
}

fn scan_store_directory(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app
        .path()
        .app_cache_dir()
        .map_err(|error| format!("cannot resolve app-cache dir: {error}"))?
        .join("scans"))
}

/// Reclaim dead SQLite scan stores left behind in a legacy (`v0.1.0`) app-cache
/// directory. Active instance directories locked by a running legacy process,
/// symlinks, and unknown files are left untouched.
pub(crate) fn cleanup_legacy_cache_dir(legacy_cache_dir: &Path) -> Result<bool, String> {
    if !is_real_dir(legacy_cache_dir).map_err(|error| error.to_string())? {
        return Ok(false);
    }

    let legacy_scans_dir = legacy_cache_dir.join("scans");
    if !is_real_dir(&legacy_scans_dir).map_err(|error| error.to_string())? {
        let _ = fs::remove_dir(legacy_cache_dir);
        return Ok(false);
    }

    let mut removed_any = false;
    let mut entries = Vec::new();
    for entry in fs::read_dir(&legacy_scans_dir).map_err(|error| error.to_string())? {
        entries.push(entry.map_err(|error| error.to_string())?.path());
    }
    entries.sort();

    for path in entries {
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if metadata.file_type().is_dir() && file_name.starts_with(INSTANCE_DIR_PREFIX) {
            if cleanup_dead_legacy_instance_dir(&path) {
                removed_any = true;
            }
            continue;
        }
        if metadata.file_type().is_file() && cleanup_legacy_store_artifact(&path)? {
            removed_any = true;
        }
    }

    let _ = fs::remove_dir(&legacy_scans_dir);
    let _ = fs::remove_dir(legacy_cache_dir);
    Ok(removed_any)
}

fn cleanup_dead_legacy_instance_dir(dir: &Path) -> bool {
    let lock_path = dir.join(INSTANCE_LOCK_FILE);
    match fs::symlink_metadata(&lock_path) {
        Ok(metadata) if metadata.file_type().is_file() => {}
        Ok(_) => return false,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return false,
    }
    let Ok(lock_file) = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
    else {
        return false;
    };
    if lock_file.try_lock().is_err() {
        return false;
    }

    let mut removed_any = false;
    let mut children = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            children.push(entry.path());
        }
    }
    children.sort();

    for path in children {
        if path == lock_path {
            continue;
        }
        if let Ok(true) = cleanup_legacy_store_artifact(&path) {
            removed_any = true;
        }
    }

    drop(lock_file);
    if dir_contains_only_entry(dir, INSTANCE_LOCK_FILE) {
        let _ = fs::remove_file(&lock_path);
        if fs::remove_dir(dir).is_ok() {
            removed_any = true;
        }
    }
    removed_any
}

fn cleanup_legacy_store_artifact(path: &Path) -> Result<bool, String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.to_string()),
    };
    if !metadata.file_type().is_file() {
        return Ok(false);
    }

    if path.extension().and_then(|extension| extension.to_str()) == Some("sqlite") {
        remove_store_files(path)?;
        return Ok(true);
    }

    if sidecar_base(path).is_some() {
        match fs::remove_file(path) {
            Ok(()) => return Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.to_string()),
        }
    }

    Ok(false)
}

fn cleanup_stale_stores(directory: &Path, keep: &Path) -> Result<(), String> {
    fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    let keep_dir = keep.parent();
    for entry in fs::read_dir(directory).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        if path == keep {
            continue;
        }
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if file_name.starts_with(INSTANCE_DIR_PREFIX) {
            if keep_dir == Some(path.as_path()) {
                cleanup_stale_stores_in_owned_dir(&path, keep)?;
                continue;
            }
            cleanup_dead_instance_dir(&path);
            continue;
        }
        cleanup_stale_store_file(&path, keep)?;
    }
    Ok(())
}

fn cleanup_stale_stores_in_owned_dir(directory: &Path, keep: &Path) -> Result<(), String> {
    for entry in fs::read_dir(directory).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        if path == keep
            || path.file_name().and_then(|name| name.to_str()) == Some(INSTANCE_LOCK_FILE)
        {
            continue;
        }
        cleanup_stale_store_file(&path, keep)?;
    }
    Ok(())
}

fn cleanup_dead_instance_dir(dir: &Path) {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return;
    };
    if !meta.file_type().is_dir() {
        return;
    }
    let lock_path = dir.join(INSTANCE_LOCK_FILE);
    let Ok(lock_file) = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
    else {
        return;
    };
    if lock_file.try_lock().is_err() {
        // Another live Pangkas Byte instance owns this scan store directory.
        return;
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path == lock_path {
                continue;
            }
            let _ = remove_store_files(&path);
            let _ = fs::remove_file(&path);
        }
    }
    drop(lock_file);
    let _ = fs::remove_file(&lock_path);
    let _ = fs::remove_dir(dir);
}

fn cleanup_stale_store_file(path: &Path, keep: &Path) -> Result<(), String> {
    if path.extension().and_then(|extension| extension.to_str()) == Some("sqlite") {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.to_string()),
        };
        if metadata.file_type().is_file() {
            remove_store_files(path)?;
        }
        return Ok(());
    }

    let Some(base) = sidecar_base(path) else {
        return Ok(());
    };
    if base == keep {
        return Ok(());
    }
    match fs::symlink_metadata(&base) {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    if metadata.file_type().is_file() {
        fs::remove_file(path).map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn sidecar_base(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    STORE_SIDECAR_SUFFIXES.iter().find_map(|suffix| {
        let base_name = name.strip_suffix(suffix)?;
        if Path::new(base_name)
            .extension()
            .and_then(|extension| extension.to_str())
            == Some("sqlite")
        {
            Some(path.with_file_name(base_name))
        } else {
            None
        }
    })
}

fn cleanup_failed_store(registry: &ScanRegistry, path: &Path) -> Result<(), String> {
    let _operation = registry.acquire_operation()?;
    remove_store_files(path)
}

fn failure_with_store_cleanup(registry: &ScanRegistry, path: &Path, error: String) -> String {
    match cleanup_failed_store(registry, path) {
        Ok(()) => error,
        Err(cleanup_error) => {
            format!("{error}; failed to remove failed scan store: {cleanup_error}")
        }
    }
}

fn with_result_store<T>(
    registry: &ScanRegistry,
    scan_id: &str,
    action: impl FnOnce(&ScanResultStore) -> Result<T, String>,
) -> Result<T, String> {
    let _operation = registry.acquire_read_operation()?;
    let session = registry.latest_session(scan_id)?;
    let store = session.pool.checkout()?;
    action(&store)
}

async fn query_result_store<T, F>(app: AppHandle, scan_id: String, action: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&ScanResultStore) -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(move || {
        let registry = app.state::<ScanRegistry>();
        with_result_store(&registry, &scan_id, action)
    })
    .await
    .map_err(|error| error.to_string())?
}

fn validate_ipc_path_limit(len: usize, limit: usize, label: &str) -> Result<(), String> {
    if len > limit {
        return Err(format!("{label} exceeds maximum limit of {limit} items"));
    }
    Ok(())
}

fn validate_ipc_selection(selection: &ResultSelection) -> Result<(), String> {
    let clause_count = selection
        .included_paths
        .len()
        .saturating_add(selection.excluded_paths.len());
    validate_ipc_path_limit(clause_count, MAX_IPC_PATHS, "selection path list")
}

/// Start a scan and await its completion. Progress streams to the webview on
/// the `scan://progress` event while this command runs; the terminal result is
/// retained in a bounded SQLite store and this command returns its handle.
#[tauri::command]
pub async fn start_scan(
    app: AppHandle,
    registry: State<'_, ScanRegistry>,
    mut options: ScanOptions,
) -> Result<ScanHandle, String> {
    validate_ipc_path_limit(
        options.preserve_prefixes.len(),
        MAX_IPC_PRESERVE_PREFIXES,
        "preserve_prefixes",
    )?;
    // Derive security-sensitive classification anchors on the backend rather
    // than trusting IPC-supplied values.
    const DEFAULT_IPC_MAX_ENTRIES_TRIPWIRE: u64 = 50_000_000;
    let system_info = crate::settings_commands::current_system_info(Vec::new());
    options.home_path = system_info.home_path;
    options.now_epoch_secs = i64::try_from(system_info.now_epoch_secs).unwrap_or(i64::MAX);
    options.stale_secs = crate::settings_commands::clamp_stale_secs(options.stale_secs);
    options.large_bytes = crate::settings_commands::clamp_large_bytes(options.large_bytes);
    if options.max_entries == 0 || options.max_entries > DEFAULT_IPC_MAX_ENTRIES_TRIPWIRE {
        options.max_entries = DEFAULT_IPC_MAX_ENTRIES_TRIPWIRE;
    }

    if options.target.as_os_str().is_empty()
        || !options.target.is_absolute()
        || options
            .target
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err(format!(
            "scan target {:?} must be an absolute path without parent traversal",
            options.target
        ));
    }

    let scans_dir = scan_store_directory(&app)?;
    // Pre-validate the target directory and metadata quota before calling
    // `registry.begin()` so an invalid request never destroys an existing scan.
    let target_check = options.target.clone();
    let quota_dir = scans_dir.clone();
    let preflight_quota =
        tauri::async_runtime::spawn_blocking(move || -> Result<StoreQuota, String> {
            let meta = fs::symlink_metadata(&target_check).map_err(|error| {
                format!("scan target {:?} is not readable: {error}", target_check)
            })?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(format!("scan target {:?} is not a directory", target_check));
            }
            fs::create_dir_all(&quota_dir).map_err(|error| {
                format!(
                    "cannot prepare scan cache directory {:?}: {error}",
                    quota_dir
                )
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let _ = fs::set_permissions(&quota_dir, fs::Permissions::from_mode(0o700));
            }
            StoreQuota::for_path(&quota_dir)
        })
        .await
        .map_err(|error| error.to_string())??;

    let scan_id = uuid::Uuid::new_v4().simple().to_string();
    let instance_dir = registry.ensure_instance_store_dir(&scans_dir)?;
    let session = StoredScan::new(
        scan_id.clone(),
        instance_dir.join(format!("{scan_id}.sqlite")),
    );
    let flag = registry.begin();
    let emit_app = app.clone();
    let thread_flag = flag.clone();
    let worker_session = session.clone();

    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let registry = emit_app.state::<ScanRegistry>();
        let _operation = registry.acquire_operation()?;
        if !registry.is_active(&thread_flag) {
            return Err("scan superseded by a newer scan".to_owned());
        }
        cleanup_stale_stores(&scans_dir, &worker_session.store_path)?;
        let quota = StoreQuota::for_path(&scans_dir).unwrap_or(preflight_quota);
        let runtime_classifier = RuntimeClassifierConfig::detect_host();
        for prefix in runtime_classifier.preserve_prefixes() {
            if !options.preserve_prefixes.contains(&prefix) {
                options.preserve_prefixes.push(prefix);
            }
        }
        let progress_flag = thread_flag.clone();
        execute_scan_to_store(
            options,
            runtime_classifier,
            thread_flag,
            worker_session.store_path.clone(),
            quota,
            &mut |progress| {
                let registry = emit_app.state::<ScanRegistry>();
                registry.with_active(&progress_flag, || {
                    let _ = emit_app.emit("scan://progress", progress);
                });
            },
        )
    })
    .await
    .map_err(|err| err.to_string())
    .and_then(|result| result);

    let authority = outcome
        .as_ref()
        .ok()
        .filter(|result| !result.cancelled)
        .map(|_| {
            ScanAuthorization::from_store(session.scan_id.clone(), session.store_path.clone())
        });
    let published_session = outcome.as_ref().ok().map(|_| session.clone());
    let finished = finish_registered_scan_with_session(
        registry.inner(),
        &flag,
        outcome,
        published_session,
        authority,
        || {
            let _ = app.emit("scan://completed", ());
        },
    );
    let outcome = match finished {
        Ok(result) => result,
        Err(error) => {
            let cleanup_app = app.clone();
            let cleanup_path = session.store_path.clone();
            let message = tauri::async_runtime::spawn_blocking(move || {
                let registry = cleanup_app.state::<ScanRegistry>();
                failure_with_store_cleanup(&registry, &cleanup_path, error)
            })
            .await
            .unwrap_or_else(|join_error| join_error.to_string());
            return Err(message);
        }
    };
    Ok(ScanHandle {
        scan_id,
        cancelled: outcome.cancelled,
    })
}

/// Incrementally refresh the latest completed scan store for the exact paths
/// mutated by the most recent confirmed cleanup or restore. Returns `Ok(None)`
/// whenever a full scan is required (clock drift, changed running owners or
/// env overrides, hardlinks, >256 changed paths, or no recorded mutation).
#[tauri::command]
pub async fn refresh_scan_subtrees(
    app: AppHandle,
    mut options: ScanOptions,
) -> Result<Option<ScanHandle>, String> {
    validate_ipc_path_limit(
        options.preserve_prefixes.len(),
        MAX_IPC_PRESERVE_PREFIXES,
        "preserve_prefixes",
    )?;
    let system_info = crate::settings_commands::current_system_info(Vec::new());
    options.home_path = system_info.home_path;
    options.now_epoch_secs = i64::try_from(system_info.now_epoch_secs).unwrap_or(i64::MAX);
    options.stale_secs = crate::settings_commands::clamp_stale_secs(options.stale_secs);
    options.large_bytes = crate::settings_commands::clamp_large_bytes(options.large_bytes);

    tauri::async_runtime::spawn_blocking(move || {
        let registry = app.state::<ScanRegistry>();
        let _operation = registry.acquire_operation()?;
        let Some((store_path, changed_paths, previous_scan_id)) =
            registry.take_pending_refresh_target()
        else {
            return Ok(None);
        };

        let runtime_classifier = RuntimeClassifierConfig::detect_host();
        for prefix in runtime_classifier.preserve_prefixes() {
            if !options.preserve_prefixes.contains(&prefix) {
                options.preserve_prefixes.push(prefix);
            }
        }

        match refresh_store_subtrees(&store_path, &changed_paths, &options, &runtime_classifier) {
            Ok(SubtreeRefreshOutcome::Refreshed) => {
                let new_scan_id = uuid::Uuid::new_v4().simple().to_string();
                let session = StoredScan::new(new_scan_id.clone(), store_path.clone());
                let authority = ScanAuthorization::from_store(new_scan_id.clone(), store_path);
                {
                    let mut guard = registry.lock_state();
                    guard.latest = Some(session);
                    guard.authority = Some(authority);
                    guard.pending_refresh = PendingRefreshState::Clean;
                }
                let _ = app.emit("scan://completed", ());
                Ok(Some(ScanHandle {
                    scan_id: new_scan_id,
                    cancelled: false,
                }))
            }
            Ok(SubtreeRefreshOutcome::NeedsFullRescan(_)) => {
                // Restore a fresh read pool over the untouched previous store
                // while keeping the sticky NeedsFullRescan taint so a later
                // small mutation cannot bypass a required full rescan.
                let restored_session = StoredScan::new(previous_scan_id, store_path);
                let mut guard = registry.lock_state();
                guard.latest = Some(restored_session);
                guard.pending_refresh = PendingRefreshState::NeedsFullRescan;
                Ok(None)
            }
            Err(error) => {
                // Restore the untouched previous store pool while preserving
                // the sticky NeedsFullRescan taint until a full scan succeeds.
                let restored_session = StoredScan::new(previous_scan_id, store_path);
                let mut guard = registry.lock_state();
                guard.latest = Some(restored_session);
                guard.pending_refresh = PendingRefreshState::NeedsFullRescan;
                Err(error)
            }
        }
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn get_scan_result_initial(
    app: AppHandle,
    scan_id: String,
) -> Result<ResultReadySnapshot, String> {
    let requested_scan_id = scan_id.clone();
    query_result_store(app, scan_id, move |store| store.initial(&requested_scan_id)).await
}

#[tauri::command]
pub async fn get_scan_result_page(
    app: AppHandle,
    scan_id: String,
    filter: ResultFilter,
    page_index: i64,
) -> Result<ResultPage, String> {
    query_result_store(app, scan_id, move |store| store.page(filter, page_index)).await
}

#[tauri::command]
pub async fn get_scan_result_selection_view(
    app: AppHandle,
    scan_id: String,
    selection: ResultSelection,
    paths: Vec<String>,
) -> Result<ResultSelectionView, String> {
    validate_ipc_selection(&selection)?;
    validate_ipc_path_limit(paths.len(), MAX_IPC_PATHS, "paths")?;
    query_result_store(app, scan_id, move |store| {
        store.selection_view(&selection, &paths)
    })
    .await
}

#[tauri::command]
pub async fn get_scan_result_receipt(
    app: AppHandle,
    scan_id: String,
    path: String,
) -> Result<Option<crate::scan::classifier::TriageItem>, String> {
    let token_app = app.clone();
    let token_scan_id = scan_id.clone();
    let mut item = query_result_store(app, scan_id, move |store| store.receipt(&path)).await?;
    if let Some(ref mut receipt_item) = item {
        if receipt_item.deletion_authorized {
            let registry = token_app.state::<ScanRegistry>();
            let target = canonical_paths_target(std::slice::from_ref(&receipt_item.path));
            receipt_item.review_token = Some(registry.issue_review_token(&token_scan_id, target));
        }
    }
    Ok(item)
}

#[tauri::command]
pub async fn get_scan_cleanup_review(
    app: AppHandle,
    scan_id: String,
    paths: Vec<String>,
) -> Result<Vec<crate::scan::classifier::CleanupReviewItem>, String> {
    validate_ipc_path_limit(paths.len(), MAX_IPC_PATHS, "paths")?;
    query_result_store(app, scan_id, move |store| store.review(&paths)).await
}

#[tauri::command]
pub async fn get_scan_cleanup_review_chunk(
    app: AppHandle,
    scan_id: String,
    paths: Vec<String>,
    offset: i64,
) -> Result<CleanupReviewBatch, String> {
    validate_ipc_path_limit(paths.len(), MAX_IPC_PATHS, "paths")?;
    let token_app = app.clone();
    let token_scan_id = scan_id.clone();
    let token_paths = paths.clone();
    let mut batch = query_result_store(app, scan_id, move |store| {
        store.review_chunk(&paths, offset)
    })
    .await?;
    if offset == 0 && batch.total > 0 {
        let registry = token_app.state::<ScanRegistry>();
        batch.review_token =
            Some(registry.issue_review_token(&token_scan_id, canonical_paths_target(&token_paths)));
    }
    Ok(batch)
}

#[tauri::command]
pub async fn get_scan_cleanup_review_selection_chunk(
    app: AppHandle,
    scan_id: String,
    selection: ResultSelection,
    offset: i64,
) -> Result<CleanupReviewBatch, String> {
    validate_ipc_selection(&selection)?;
    let token_app = app.clone();
    let token_scan_id = scan_id.clone();
    let fingerprint = canonical_selection_fingerprint(&selection);
    let mut batch = query_result_store(app, scan_id, move |store| {
        store.review_selection_chunk(&selection, offset)
    })
    .await?;
    if offset == 0 && batch.total > 0 {
        let registry = token_app.state::<ScanRegistry>();
        batch.review_token = Some(
            registry.issue_review_token(&token_scan_id, ReviewTokenTarget::Selection(fingerprint)),
        );
    }
    Ok(batch)
}

#[tauri::command]
pub async fn get_scan_result_treemap(
    app: AppHandle,
    scan_id: String,
    path: String,
    detail: TreemapDetail,
) -> Result<HierarchicalTreemapView, String> {
    query_result_store(app, scan_id, move |store| store.treemap(&path, detail)).await
}

#[tauri::command]
pub async fn get_scan_result_tree_window(
    app: AppHandle,
    scan_id: String,
    query: ResultTreeQuery,
) -> Result<ResultTreeWindow, String> {
    validate_ipc_selection(&query.selection)?;
    validate_ipc_path_limit(
        query.expanded_paths.len(),
        MAX_IPC_EXPANDED_PATHS,
        "expanded_paths",
    )?;
    query_result_store(app, scan_id, move |store| store.tree_window(&query)).await
}

#[tauri::command]
pub async fn get_scan_result_tree_children(
    app: AppHandle,
    scan_id: String,
    query: ResultTreeChildrenQuery,
) -> Result<ResultTreeChildPage, String> {
    query_result_store(app, scan_id, move |store| store.tree_children(&query)).await
}

#[tauri::command]
pub async fn get_scan_result_tree_selection(
    app: AppHandle,
    scan_id: String,
    selection: ResultSelection,
    paths: Vec<String>,
) -> Result<ResultTreeSelectionView, String> {
    validate_ipc_selection(&selection)?;
    validate_ipc_path_limit(paths.len(), MAX_IPC_PATHS, "paths")?;
    query_result_store(app, scan_id, move |store| {
        store.tree_selection_view(&selection, &paths)
    })
    .await
}

/// Status-only companion to `get_scan_result_tree_selection`. It skips the
/// global summary, so the webview can reuse a cached summary and refresh only
/// the displayed path statuses.
#[tauri::command]
pub async fn get_scan_result_tree_selection_statuses(
    app: AppHandle,
    scan_id: String,
    selection: ResultSelection,
    paths: Vec<String>,
) -> Result<Vec<ResultTreeSelectionStatus>, String> {
    validate_ipc_selection(&selection)?;
    validate_ipc_path_limit(paths.len(), MAX_IPC_PATHS, "paths")?;
    query_result_store(app, scan_id, move |store| {
        store.tree_selection_statuses(&selection, &paths)
    })
    .await
}

#[tauri::command]
pub async fn get_scan_result_tree_reveal(
    app: AppHandle,
    scan_id: String,
    path: String,
    filter: ResultFilter,
) -> Result<ResultTreeReveal, String> {
    query_result_store(app, scan_id, move |store| store.tree_reveal(&path, filter)).await
}

/// Cancel the live scan, if any.
#[tauri::command]
pub fn cancel_scan(registry: State<'_, ScanRegistry>) -> bool {
    registry.cancel_current()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::store::{store_sidecar_path, ScanStore};
    use std::fs;
    use std::path::PathBuf;

    fn temp_tree(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pangkas-cmd-{tag}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(dir.join("a.bin"), vec![0u8; 512]).expect("file");
        dir
    }

    #[test]
    fn throttle_passes_first_then_gates_by_interval() {
        let start = Instant::now();
        let mut throttle = ProgressThrottle::new(Duration::from_millis(250));

        assert!(throttle.allow(start));
        assert!(!throttle.allow(start + Duration::from_millis(100)));
        assert!(!throttle.allow(start + Duration::from_millis(249)));
        assert!(throttle.allow(start + Duration::from_millis(250)));
        assert!(!throttle.allow(start + Duration::from_millis(300)));
        assert!(throttle.allow(start + Duration::from_millis(500)));
    }

    #[test]
    fn registry_cancels_previous_on_begin() {
        let registry = ScanRegistry::default();
        let first = registry.begin();
        assert!(!first.load(Ordering::Relaxed));
        assert!(registry.active_flag().is_some());

        let second = registry.begin();
        // Beginning the second scan cancels the first.
        assert!(first.load(Ordering::Relaxed));
        assert!(!second.load(Ordering::Relaxed));
        assert!(!registry.is_active(&first));
        assert!(registry.is_active(&second));

        // Finishing the second clears the slot only for itself.
        registry.finish(&second);
        assert!(registry.active_flag().is_none());
    }

    #[test]
    fn cancel_current_is_false_when_idle() {
        let registry = ScanRegistry::default();
        assert!(!registry.cancel_current());
        let flag = registry.begin();
        assert!(registry.cancel_current());
        assert!(flag.load(Ordering::Relaxed));
    }

    #[test]
    fn finish_ignores_foreign_flags() {
        let registry = ScanRegistry::default();
        let live = registry.begin();
        let foreign = Arc::new(AtomicBool::new(false));
        registry.finish(&foreign);
        assert!(registry.active_flag().is_some());
        registry.finish(&live);
        assert!(registry.active_flag().is_none());
    }

    #[test]
    fn registered_scan_errors_always_clear_their_slot() {
        let registry = ScanRegistry::default();
        let flag = registry.begin();

        let outcome: Result<(), String> =
            finish_registered_scan(&registry, &flag, Err("scan failed".to_owned()), None, || {});

        assert_eq!(outcome.expect_err("error preserved"), "scan failed");
        assert!(registry.active_flag().is_none());
    }

    #[test]
    fn superseded_scan_cannot_clear_or_complete_the_new_scan() {
        let registry = ScanRegistry::default();
        let first = registry.begin();
        let second = registry.begin();

        let completed = std::cell::Cell::new(false);
        let outcome =
            finish_registered_scan(&registry, &first, Ok(()), None, || completed.set(true));

        assert_eq!(
            outcome.expect_err("superseded scan rejected"),
            "scan superseded by a newer scan"
        );
        assert!(!completed.get());
        assert!(registry.is_active(&second));
    }

    #[test]
    fn beginning_a_new_scan_immediately_invalidates_old_authority() {
        let registry = ScanRegistry::default();
        registry.install_authority(ScanAuthorization::empty("old"));
        assert!(registry.has_authority("old"));

        registry.begin();

        assert!(!registry.has_authority("old"));
    }

    #[test]
    fn only_the_latest_successful_complete_scan_can_publish_authority() {
        let registry = ScanRegistry::default();
        let first = registry.begin();
        let second = registry.begin();

        let superseded = finish_registered_scan(
            &registry,
            &first,
            Ok(()),
            Some(ScanAuthorization::empty("superseded")),
            || {},
        );
        assert!(superseded.is_err());
        assert!(!registry.has_authority("superseded"));

        finish_registered_scan(
            &registry,
            &second,
            Ok(()),
            Some(ScanAuthorization::empty("latest")),
            || {},
        )
        .expect("latest scan finishes");
        assert!(registry.has_authority("latest"));
    }

    #[test]
    fn cancelled_complete_result_publishes_no_authority() {
        let registry = ScanRegistry::default();
        let flag = registry.begin();

        finish_registered_scan(&registry, &flag, Ok(()), None, || {})
            .expect("cancelled result finishes");

        assert!(!registry.has_authority("cancelled"));
    }

    #[test]
    fn native_operation_lease_serializes_scan_cleanup_and_restore() {
        let registry = ScanRegistry::default();
        let first = registry.acquire_operation().expect("first lease");

        assert!(registry.operation.try_write().is_err());
        assert!(registry.operation.try_read().is_err());

        drop(first);
        let read_a = registry.acquire_read_operation().expect("read lease a");
        let read_b = registry.acquire_read_operation().expect("read lease b");
        assert!(registry.operation.try_write().is_err());
        drop((read_a, read_b));
        assert!(registry.operation.try_write().is_ok());
    }

    #[test]
    fn completed_store_session_is_published_with_its_authority() {
        let registry = ScanRegistry::default();
        let flag = registry.begin();
        let session = StoredScan::new("latest".to_owned(), PathBuf::from("/tmp/latest.sqlite"));
        finish_registered_scan_with_session(
            &registry,
            &flag,
            Ok(()),
            Some(session.clone()),
            Some(ScanAuthorization::empty("latest")),
            || {},
        )
        .expect("session publishes");

        assert_eq!(
            registry.latest_session("latest").unwrap().store_path,
            session.store_path
        );
        assert!(registry.has_authority("latest"));
    }

    #[test]
    fn stale_store_cleanup_removes_databases_and_orphan_sidecars() {
        let directory = tempfile::tempdir().expect("store directory");
        let old = directory.path().join("old.sqlite");
        let keep = directory.path().join("keep.sqlite");
        fs::write(&old, b"old").expect("old store");
        for (suffix, contents) in STORE_SIDECAR_SUFFIXES.iter().zip([
            b"journal".as_slice(),
            b"wal".as_slice(),
            b"shm".as_slice(),
        ]) {
            fs::write(store_sidecar_path(&old, suffix), contents).expect("old sidecar");
        }
        fs::write(&keep, b"keep").expect("current store");
        for suffix in STORE_SIDECAR_SUFFIXES {
            fs::write(store_sidecar_path(&keep, suffix), b"keep sidecar").expect("current sidecar");
        }
        let orphan = directory.path().join("orphan.sqlite");
        for suffix in STORE_SIDECAR_SUFFIXES {
            fs::write(store_sidecar_path(&orphan, suffix), b"orphan sidecar")
                .expect("orphan sidecar");
        }
        fs::write(directory.path().join("notes.txt"), b"keep me").expect("other file");

        cleanup_stale_stores(directory.path(), &keep).expect("cleanup");

        assert!(!old.exists());
        for suffix in STORE_SIDECAR_SUFFIXES {
            assert!(!store_sidecar_path(&old, suffix).exists());
            assert!(!store_sidecar_path(&orphan, suffix).exists());
            assert!(store_sidecar_path(&keep, suffix).exists());
        }
        assert!(keep.exists());
        assert!(directory.path().join("notes.txt").exists());
    }

    #[test]
    fn failed_store_cleanup_removes_quota_store_and_sidecars() {
        let directory = tempfile::tempdir().expect("store directory");
        let path = directory.path().join("failed.sqlite");
        let outcome = ScanStore::create(
            path.clone(),
            StoreQuota {
                budget_bytes: 1,
                protected_reserve_bytes: 0,
            },
        );
        assert!(outcome.is_err(), "quota must fail during store setup");
        assert!(path.exists(), "failed store should exist before cleanup");
        for suffix in STORE_SIDECAR_SUFFIXES {
            fs::write(store_sidecar_path(&path, suffix), b"sidecar").expect("sidecar");
        }

        let registry = ScanRegistry::default();
        let error = failure_with_store_cleanup(&registry, &path, "quota failure".to_owned());

        assert_eq!(error, "quota failure");
        assert!(!path.exists());
        for suffix in STORE_SIDECAR_SUFFIXES {
            assert!(!store_sidecar_path(&path, suffix).exists());
        }
    }

    #[test]
    fn superseded_store_cleanup_does_not_clear_newer_scan() {
        let directory = tempfile::tempdir().expect("store directory");
        let path = directory.path().join("superseded.sqlite");
        fs::write(&path, b"store").expect("store");
        for suffix in STORE_SIDECAR_SUFFIXES {
            fs::write(store_sidecar_path(&path, suffix), b"sidecar").expect("sidecar");
        }

        let registry = ScanRegistry::default();
        let first = registry.begin();
        let second = registry.begin();
        let error = finish_registered_scan_with_session(
            &registry,
            &first,
            Ok(()),
            Some(StoredScan::new("superseded".to_owned(), path.clone())),
            None,
            || {},
        )
        .expect_err("superseded scan must not publish");
        let error = failure_with_store_cleanup(&registry, &path, error);

        assert_eq!(error, "scan superseded by a newer scan");
        assert!(!path.exists());
        for suffix in STORE_SIDECAR_SUFFIXES {
            assert!(!store_sidecar_path(&path, suffix).exists());
        }
        assert!(registry.is_active(&second));
        registry.finish(&second);
    }

    #[test]
    fn execute_roundtrips_result_through_bincode() {
        let target = temp_tree("roundtrip");
        let options = ScanOptions {
            target,
            stale_secs: 90 * 86_400,
            large_bytes: 1_000,
            preserve_prefixes: Vec::new(),
            home_path: String::new(),
            now_epoch_secs: 1_700_000_000,
            max_entries: 0,
        };
        let cancel = Arc::new(AtomicBool::new(false));

        let phases = std::cell::RefCell::new(Vec::new());
        let executed = execute_scan(options, cancel, &mut |progress| {
            phases.borrow_mut().push(progress.phase);
        })
        .expect("scan executes");

        assert_eq!(executed.result.root.logical_bytes, 512);
        assert!(!executed.result.cancelled);
        assert!(executed.result.scan_id.is_some());
        assert!(executed.result.authorization_items.is_empty());
        assert!(executed.authorization.is_some());
        let folded_file = executed.result.root.path.join("a.bin");
        let authorized = executed
            .authorization
            .as_ref()
            .and_then(|authority| authority.item(&folded_file))
            .expect("folded file remains backend-authorized");
        assert_eq!(authorized.logical_bytes, 512);
        assert!(!executed.encoded.is_empty());
        assert_eq!(phases.borrow().as_slice(), ["walking", "finalizing"]);

        let decoded = decode_result(&executed.encoded).expect("decodes");
        assert_eq!(decoded.root.logical_bytes, 512);
        assert_eq!(decoded.entries_seen, executed.result.entries_seen);
        assert!(decoded.authorization_items.is_empty());
    }

    #[test]
    fn execute_surfaces_target_errors() {
        let options = ScanOptions {
            target: PathBuf::from("/nonexistent/pangkas/xyz"),
            stale_secs: 1,
            large_bytes: 1,
            preserve_prefixes: Vec::new(),
            home_path: String::new(),
            now_epoch_secs: 0,
            max_entries: 0,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let outcome = execute_scan(options, cancel, &mut |_| {});
        assert!(outcome.is_err());
    }

    /// Deterministic wire value consumed by the Rust and TypeScript decoder
    /// tests. It is built by hand so every byte is stable across machines.
    fn sample_wire_result() -> ScanResult {
        use crate::scan::model::{AgeBand, DirNode, FileNode, Gap, GapStatus, TreeNode};

        let cache_dir = DirNode {
            path: PathBuf::from("/Users/demo/.cache"),
            logical_bytes: 512,
            allocated_bytes: 512,
            allocated_known: true,
            notable_files: 0,
            directories: 0,
            folded_files: 1,
            folded_bytes: 512,
            age_bands: [
                AgeBand {
                    files: 1,
                    bytes: 512,
                },
                AgeBand::default(),
            ],
            unknown_gaps: 0,
            estimated: false,
            children: vec![TreeNode::File(FileNode {
                path: PathBuf::from("/Users/demo/.cache/tiny.json"),
                logical_bytes: 512,
                allocated_bytes: Some(512),
                modified_time: 1_700_000_000,
                is_symlink: false,
                duplicate_link: false,
                counts_toward_unique: true,
            })],
            ..DirNode::empty(PathBuf::from("/Users/demo/.cache"))
        };

        let big_file = FileNode {
            path: PathBuf::from("/Users/demo/big.bin"),
            logical_bytes: 1_024,
            allocated_bytes: Some(1_024),
            modified_time: 1_699_999_000,
            is_symlink: false,
            duplicate_link: false,
            counts_toward_unique: true,
        };

        let root = DirNode {
            path: PathBuf::from("/Users/demo"),
            logical_bytes: 1_536,
            allocated_bytes: 1_536,
            allocated_known: true,
            notable_files: 1,
            directories: 1,
            folded_files: 0,
            folded_bytes: 0,
            age_bands: [AgeBand::default(); 2],
            unknown_gaps: 1,
            estimated: false,
            children: vec![TreeNode::Dir(cache_dir), TreeNode::File(big_file)],
            ..DirNode::empty(PathBuf::from("/Users/demo"))
        };

        ScanResult {
            root,
            policy_skips: 0,
            cancelled: false,
            entries_seen: 7,
            duration_ms: 42,
            gaps: vec![Gap {
                path: PathBuf::from("/Users/demo/.Trash"),
                status: GapStatus::ExcludedMount,
            }],
            gap_overflow: 0,
            authorization_items: Vec::new(),
            scan_id: Some("scan-fixture-v1".to_owned()),
        }
    }

    #[test]
    fn wire_fixture_matches_committed_bytes() {
        let committed = include_bytes!("../fixtures/sample-scan.bincode");
        let encoded = encode_wire_result(&sample_wire_result()).expect("fixture encodes");

        assert_eq!(encoded.as_slice(), committed);

        let decoded: ScanResult = decode_result(committed).expect("fixture decodes");
        assert_eq!(decoded.entries_seen, 7);
        assert_eq!(decoded.root.logical_bytes, 1_536);
    }

    #[test]
    fn sticky_full_rescan_taint_blocks_incremental_refresh_after_later_small_mutation() {
        let registry = ScanRegistry::default();
        let flag = registry.begin();
        let store_path = PathBuf::from("/tmp/sticky-taint.sqlite");
        finish_registered_scan_with_session(
            &registry,
            &flag,
            Ok(()),
            Some(StoredScan::new("scan-1".to_owned(), store_path.clone())),
            None,
            || {},
        )
        .expect("publish scan");

        // Mutation 1 fails partially or overflows -> taints store as NeedsFullRescan.
        registry.clear_changed_paths();
        assert_eq!(
            registry.lock_state().pending_refresh,
            PendingRefreshState::NeedsFullRescan
        );

        // Mutation 2 (e.g. Restore of 1 item before a full scan runs) must NOT
        // clear the sticky taint or re-enable incremental refresh.
        registry.record_changed_paths(vec![PathBuf::from("/tmp/root/restored.bin")]);
        assert_eq!(
            registry.lock_state().pending_refresh,
            PendingRefreshState::NeedsFullRescan
        );
        assert!(registry.take_pending_refresh_target().is_none());

        // Only a newly completed full scan resets the taint to Clean.
        let next_flag = registry.begin();
        finish_registered_scan_with_session(
            &registry,
            &next_flag,
            Ok(()),
            Some(StoredScan::new("scan-2".to_owned(), store_path.clone())),
            None,
            || {},
        )
        .expect("publish second scan");
        assert_eq!(
            registry.lock_state().pending_refresh,
            PendingRefreshState::Clean
        );

        // Clean small mutations accumulate until overflow.
        registry.record_changed_paths(vec![PathBuf::from("/tmp/root/a.bin")]);
        registry.record_changed_paths(vec![PathBuf::from("/tmp/root/b.bin")]);
        let taken = registry
            .take_pending_refresh_target()
            .expect("incremental paths available");
        assert_eq!(taken.0, store_path);
        assert_eq!(
            taken.1,
            vec![
                PathBuf::from("/tmp/root/a.bin"),
                PathBuf::from("/tmp/root/b.bin")
            ]
        );
        assert_eq!(taken.2, "scan-2");
        assert_eq!(
            registry.lock_state().pending_refresh,
            PendingRefreshState::NeedsFullRescan
        );
    }

    #[test]
    fn overflowed_changed_paths_taint_registry_until_full_scan() {
        let registry = ScanRegistry::default();
        let flag = registry.begin();
        finish_registered_scan_with_session(
            &registry,
            &flag,
            Ok(()),
            Some(StoredScan::new(
                "scan-overflow".to_owned(),
                PathBuf::from("/tmp/overflow.sqlite"),
            )),
            None,
            || {},
        )
        .expect("publish scan");

        let too_many: Vec<PathBuf> = (0..=crate::scan::refresh::MAX_INCREMENTAL_REFRESH_PATHS)
            .map(|i| PathBuf::from(format!("/tmp/root/file-{i}.bin")))
            .collect();
        registry.record_changed_paths(too_many);
        assert_eq!(
            registry.lock_state().pending_refresh,
            PendingRefreshState::NeedsFullRescan
        );
        // Subsequent single-path mutation must still require a full rescan.
        registry.record_changed_paths(vec![PathBuf::from("/tmp/root/single.bin")]);
        assert!(registry.take_pending_refresh_target().is_none());
    }

    #[test]
    fn cleanup_stale_stores_preserves_locked_sibling_instance_and_reaps_dead_ones() {
        let base_dir = tempfile::tempdir().expect("base scans dir");
        let scans_dir = base_dir.path();

        // Live instance A holds an exclusive lock on its instance directory.
        let registry_a = ScanRegistry::default();
        let dir_a = registry_a
            .ensure_instance_store_dir(scans_dir)
            .expect("instance A dir");
        let store_a = dir_a.join("scan-a.sqlite");
        fs::write(&store_a, b"active-a").expect("write store A");

        // Dead instance B has no holder on its lock file.
        let dir_b = scans_dir.join("instance-999999-dead");
        fs::create_dir_all(&dir_b).expect("dead dir");
        let store_b = dir_b.join("scan-b.sqlite");
        fs::write(&store_b, b"dead-b").expect("write store B");
        fs::write(dir_b.join(INSTANCE_LOCK_FILE), b"").expect("dead lock");

        // Live instance C creates its own store and sweeps stale stores.
        let registry_c = ScanRegistry::default();
        let dir_c = registry_c
            .ensure_instance_store_dir(scans_dir)
            .expect("instance C dir");
        let old_c = dir_c.join("old-c.sqlite");
        let keep_c = dir_c.join("keep-c.sqlite");
        fs::write(&old_c, b"old-c").expect("write old C");
        fs::write(&keep_c, b"keep-c").expect("write keep C");

        cleanup_stale_stores(scans_dir, &keep_c).expect("cleanup stale stores");

        assert!(
            store_a.exists(),
            "active sibling instance store must remain intact while locked"
        );
        assert!(
            !dir_b.exists(),
            "unlocked dead instance directory must be reaped"
        );
        assert!(
            !old_c.exists(),
            "stale store inside current instance directory must be cleaned"
        );
        assert!(keep_c.exists(), "current kept store must remain intact");
    }

    #[test]
    fn review_tokens_match_canonical_targets_and_are_one_shot() {
        let registry = ScanRegistry::default();
        let selection_a = ResultSelection {
            matching_filters: vec![ResultFilter::Safe, ResultFilter::Large],
            included_paths: vec!["/tmp/b".to_owned(), "/tmp/a".to_owned()],
            excluded_paths: vec!["/tmp/x".to_owned()],
        };
        let selection_a_reordered = ResultSelection {
            matching_filters: vec![ResultFilter::Large, ResultFilter::Safe, ResultFilter::Safe],
            included_paths: vec![
                "/tmp/a".to_owned(),
                "/tmp/b".to_owned(),
                "/tmp/a".to_owned(),
            ],
            excluded_paths: vec!["/tmp/x".to_owned()],
        };
        let selection_b = ResultSelection {
            matching_filters: vec![ResultFilter::Safe],
            included_paths: vec!["/tmp/a".to_owned()],
            excluded_paths: Vec::new(),
        };

        let target_a = ReviewTokenTarget::Selection(canonical_selection_fingerprint(&selection_a));
        let target_a_reordered =
            ReviewTokenTarget::Selection(canonical_selection_fingerprint(&selection_a_reordered));
        let target_b = ReviewTokenTarget::Selection(canonical_selection_fingerprint(&selection_b));

        let token = registry.issue_review_token("scan-1", target_a);
        assert!(registry
            .validate_review_token("", "scan-1", &target_a_reordered)
            .is_err());
        assert!(registry
            .validate_review_token(&token, "scan-2", &target_a_reordered)
            .is_err());
        assert!(registry
            .validate_review_token(&token, "scan-1", &target_b)
            .is_err());
        assert!(registry
            .validate_review_token(&token, "scan-1", &target_a_reordered)
            .is_ok());

        // Consuming once succeeds; replaying the same token fails.
        registry
            .consume_review_token(&token, "scan-1", &target_a_reordered)
            .expect("first consume succeeds");
        assert!(registry
            .consume_review_token(&token, "scan-1", &target_a_reordered)
            .is_err());

        // Paths tokens are canonicalized and cleared by invalidate_authority / begin.
        let path_target = canonical_paths_target(&["/tmp/z".to_owned(), "/tmp/a".to_owned()]);
        let path_target_reordered = canonical_paths_target(&[
            "/tmp/a".to_owned(),
            "/tmp/z".to_owned(),
            "/tmp/a".to_owned(),
        ]);
        let path_token = registry.issue_review_token("scan-1", path_target);
        assert!(registry
            .validate_review_token(&path_token, "scan-1", &path_target_reordered)
            .is_ok());

        registry.invalidate_authority();
        assert!(registry
            .validate_review_token(&path_token, "scan-1", &path_target_reordered)
            .is_err());

        let token_before_begin =
            registry.issue_review_token("scan-1", path_target_reordered.clone());
        let _flag = registry.begin();
        assert!(registry
            .validate_review_token(&token_before_begin, "scan-1", &path_target_reordered)
            .is_err());
    }

    #[test]
    fn cleanup_legacy_cache_dir_reclaims_dead_stores_and_respects_live_locks_and_unknown_files() {
        let temp = tempfile::tempdir().expect("tempdir");
        let legacy_cache = temp.path().join(crate::app_identity::LEGACY_APP_IDENTIFIER);
        let legacy_scans = legacy_cache.join("scans");
        let dead_instance = legacy_scans.join("instance-100-dead");
        let live_instance = legacy_scans.join("instance-200-live");
        fs::create_dir_all(&dead_instance).expect("dead dir");
        fs::create_dir_all(&live_instance).expect("live dir");

        let loose_db = legacy_scans.join("loose.sqlite");
        fs::write(&loose_db, b"db").expect("loose db");
        fs::write(legacy_scans.join("loose.sqlite-wal"), b"wal").expect("loose wal");
        fs::write(legacy_scans.join("orphan.sqlite-shm"), b"shm").expect("orphan shm");

        let dead_db = dead_instance.join("scan.sqlite");
        fs::write(&dead_db, b"dead").expect("dead db");
        fs::write(dead_instance.join("scan.sqlite-wal"), b"dead-wal").expect("dead wal");
        fs::write(dead_instance.join(INSTANCE_LOCK_FILE), b"").expect("dead lock");

        let live_db = live_instance.join("active.sqlite");
        fs::write(&live_db, b"live").expect("live db");
        let live_lock = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(live_instance.join(INSTANCE_LOCK_FILE))
            .expect("open live lock");
        live_lock.lock().expect("lock live instance");

        let unknown_file = legacy_scans.join("notes.txt");
        fs::write(&unknown_file, b"keep").expect("unknown");

        assert!(cleanup_legacy_cache_dir(&legacy_cache).expect("cleanup while live"));
        assert!(!loose_db.exists());
        assert!(!legacy_scans.join("loose.sqlite-wal").exists());
        assert!(!legacy_scans.join("orphan.sqlite-shm").exists());
        assert!(!dead_instance.exists());
        assert!(live_db.exists());
        assert!(unknown_file.exists());

        // Releasing the live lock and removing the unknown file lets the legacy
        // cache tree collapse completely.
        drop(live_lock);
        fs::remove_file(&unknown_file).expect("remove unknown");
        assert!(cleanup_legacy_cache_dir(&legacy_cache).expect("cleanup after release"));
        assert!(!live_instance.exists());
        assert!(!legacy_scans.exists());
        assert!(!legacy_cache.exists());
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_legacy_cache_dir_ignores_symlinked_cache_root_and_store_files() {
        let temp = tempfile::tempdir().expect("tempdir");
        let outside = temp.path().join("outside.sqlite");
        fs::write(&outside, b"important").expect("outside db");

        let legacy_cache = temp.path().join(crate::app_identity::LEGACY_APP_IDENTIFIER);
        let legacy_scans = legacy_cache.join("scans");
        fs::create_dir_all(&legacy_scans).expect("mkdir scans");
        std::os::unix::fs::symlink(&outside, legacy_scans.join("linked.sqlite")).expect("symlink");

        assert!(!cleanup_legacy_cache_dir(&legacy_cache).expect("skip symlinked store"));
        assert!(outside.exists());

        let symlinked_root = temp.path().join("symlinked-legacy");
        std::os::unix::fs::symlink(&legacy_cache, &symlinked_root).expect("symlink root");
        assert!(!cleanup_legacy_cache_dir(&symlinked_root).expect("skip symlinked root"));
        assert!(outside.exists());
    }

    #[test]
    #[ignore = "explicit fixture regeneration writes the tracked wire fixture"]
    fn regenerate_wire_fixture() {
        let encoded = encode_wire_result(&sample_wire_result()).expect("fixture encodes");
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures")
            .join("sample-scan.bincode");
        fs::write(path, encoded).expect("fixture write");
    }
}
