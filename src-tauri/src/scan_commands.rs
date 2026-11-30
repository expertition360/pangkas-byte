//! Tauri command layer for the scan engine.
//!
//! Contract wiring per SPEC.md §4 and §11:
//!
//! - One live scan at a time. Starting a new scan cancels the running one.
//! - Progress events (`scan://progress`) coalesce: never more often than
//!   250 ms apart, in addition to the engine's own 5,000-entry batching.
//! - Native scans retain terminal results in a bounded SQLite store and return
//!   a JSON handle; the legacy in-memory test path still exercises bincode.
//! - The cancel flag lives in [`ScanRegistry`]; its key never enters a
//!   build artifact or log.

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
use crate::scan::store::{remove_store_files, StoreQuota, STORE_SIDECAR_SUFFIXES};
use crate::scan::{run_scan, run_scan_to_store_with_runtime, Progress, ScanOptions};
use serde::Serialize;
use std::fs;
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
        }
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
/// plus its bincode-encoded wire form.
#[allow(dead_code)]
pub struct ExecutedScan {
    /// Kept alongside `encoded` so tests and callers can assert on semantics
    /// without decoding.
    #[allow(dead_code)]
    pub result: ScanResult,
    pub encoded: Vec<u8>,
    pub authorization: Option<ScanAuthorization>,
}

/// Drive one scan to completion, forwarding throttled progress snapshots.
///
/// Testable without a Tauri runtime: callers inject the progress sink.
#[allow(dead_code)]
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

    // bincode 1.x serializes serde types straight into compact binary.
    let encoded = bincode::serialize(&result).map_err(|err| err.to_string())?;
    Ok(ExecutedScan {
        result,
        encoded,
        authorization,
    })
}

/// Decode helper mirroring `execute_scan`'s encoding. Lives beside the
/// encoder so the wire format has exactly one definition each side. The
/// frontend adapter owns the matching JS decoder.
#[allow(dead_code)]
pub fn decode_result(bytes: &[u8]) -> Result<ScanResult, String> {
    bincode::deserialize(bytes).map_err(|err| err.to_string())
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

fn cleanup_stale_stores(directory: &Path, keep: &Path) -> Result<(), String> {
    fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    for entry in fs::read_dir(directory).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        if path == keep {
            continue;
        }
        if path.extension().and_then(|extension| extension.to_str()) == Some("sqlite") {
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.to_string()),
            };
            if metadata.file_type().is_file() {
                remove_store_files(&path)?;
            }
            continue;
        }

        let Some(base) = sidecar_base(&path) else {
            continue;
        };
        if base == keep {
            continue;
        }
        match fs::symlink_metadata(&base) {
            Ok(_) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.to_string()),
        };
        if metadata.file_type().is_file() {
            fs::remove_file(&path).map_err(|error| error.to_string())?;
        }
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
    let system_info = crate::settings_commands::get_system_info();
    options.home_path = system_info.home_path;
    options.now_epoch_secs = i64::try_from(system_info.now_epoch_secs).unwrap_or(i64::MAX);
    options.stale_secs = crate::settings_commands::clamp_stale_secs(options.stale_secs);
    options.large_bytes = crate::settings_commands::clamp_large_bytes(options.large_bytes);

    let scans_dir = scan_store_directory(&app)?;
    // Pre-validate the target directory and metadata quota before calling
    // `registry.begin()` so an invalid request never destroys an existing scan.
    let target_check = options.target.clone();
    let quota_dir = scans_dir.clone();
    let preflight_quota =
        tauri::async_runtime::spawn_blocking(move || -> Result<StoreQuota, String> {
            let meta = fs::metadata(&target_check).map_err(|error| {
                format!("scan target {:?} is not readable: {error}", target_check)
            })?;
            if !meta.is_dir() {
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
    let session = StoredScan::new(scan_id.clone(), scans_dir.join(format!("{scan_id}.sqlite")));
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
    let system_info = crate::settings_commands::get_system_info();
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
    query_result_store(app, scan_id, move |store| store.receipt(&path)).await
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
    query_result_store(app, scan_id, move |store| {
        store.review_chunk(&paths, offset)
    })
    .await
}

#[tauri::command]
pub async fn get_scan_cleanup_review_selection_chunk(
    app: AppHandle,
    scan_id: String,
    selection: ResultSelection,
    offset: i64,
) -> Result<CleanupReviewBatch, String> {
    validate_ipc_selection(&selection)?;
    query_result_store(app, scan_id, move |store| {
        store.review_selection_chunk(&selection, offset)
    })
    .await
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
        let encoded = bincode::serialize(&sample_wire_result()).expect("fixture encodes");

        assert_eq!(encoded.as_slice(), committed);

        let decoded: ScanResult = bincode::deserialize(committed).expect("fixture decodes");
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
    #[ignore = "explicit fixture regeneration writes the tracked wire fixture"]
    fn regenerate_wire_fixture() {
        let encoded = bincode::serialize(&sample_wire_result()).expect("fixture encodes");
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures")
            .join("sample-scan.bincode");
        fs::write(path, encoded).expect("fixture write");
    }
}
