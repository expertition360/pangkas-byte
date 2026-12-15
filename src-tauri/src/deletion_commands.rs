//! Thin Tauri commands for scan-authorized cleanup and exact restore.

use crate::deletion::manifest::{BatchRecord, ItemState, JournalMode, Manifest, RestoreState};
use crate::deletion::os::{OsFileDeleter, OsOwnerProbe, OsTrashPort};
use crate::deletion::{
    execute_batch, execute_batch_grouped, restore_manifest, BackendRules, BatchItem, BatchReport,
    BatchRequest, DeletionMode, ItemFailure,
};
use crate::scan::authority::ItemKind;
use crate::scan::results::{ResultSelection, ScanResultStore};
use crate::scan_commands::{
    canonical_paths_target, canonical_selection_fingerprint, ReviewTokenTarget, ScanRegistry,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

const MANIFEST_MAX_BATCHES: usize = 50;
pub(crate) const PERMANENT_DELETE_CANCELLED_ERROR: &str = "Permanent deletion cancelled by user";
const CLEAR_MANIFEST_CANCELLED_ERROR: &str = "Clearing cleanup history was cancelled by user";

#[derive(Debug, Deserialize)]
pub struct ExecuteBatchIpcRequest {
    pub scan_id: String,
    pub mode: DeletionMode,
    pub items: Vec<BatchItem>,
    #[serde(default)]
    pub review_token: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionCleanupRequest {
    pub scan_id: String,
    pub selection: ResultSelection,
    pub mode: DeletionMode,
    #[serde(default)]
    pub review_token: String,
}

fn format_human_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;
    let value = bytes as f64;
    if value >= TB {
        format!("{:.1} TB", value / TB)
    } else if value >= GB {
        format!("{:.1} GB", value / GB)
    } else if value >= MB {
        format!("{:.1} MB", value / MB)
    } else if value >= KB {
        format!("{:.1} KB", value / KB)
    } else {
        format!("{bytes} B")
    }
}

fn confirm_native_permanent_deletion(
    app: &AppHandle,
    item_count: u64,
    estimated_bytes: u64,
) -> Result<(), String> {
    let noun = if item_count == 1 { "item" } else { "items" };
    let size_note = if estimated_bytes > 0 {
        format!(" (~{})", format_human_bytes(estimated_bytes))
    } else {
        String::new()
    };
    let mut dialog = app
        .dialog()
        .message(format!(
            "Permanently delete {item_count} {noun}{size_note}? This bypasses the operating system Trash and cannot be undone."
        ))
        .title("Confirm Permanent Deletion")
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Permanently Delete".to_owned(),
            "Cancel".to_owned(),
        ));
    if let Some(window) = app.get_webview_window("main") {
        dialog = dialog.parent(&window);
    }
    if dialog.blocking_show() {
        Ok(())
    } else {
        Err(PERMANENT_DELETE_CANCELLED_ERROR.to_owned())
    }
}

fn confirm_native_clear_manifest(app: &AppHandle) -> Result<(), String> {
    let mut dialog = app
        .dialog()
        .message(
            "Clear Pangkas Byte's cleanup history and restore receipts? Items already in Trash remain there, but automatic one-click restore will no longer be available.",
        )
        .title("Clear Cleanup History")
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Clear History".to_owned(),
            "Cancel".to_owned(),
        ));
    if let Some(window) = app.get_webview_window("main") {
        dialog = dialog.parent(&window);
    }
    if dialog.blocking_show() {
        Ok(())
    } else {
        Err(CLEAR_MANIFEST_CANCELLED_ERROR.to_owned())
    }
}

#[derive(Debug, Serialize)]
pub struct SelectionCleanupReport {
    pub requested: usize,
    pub processed: usize,
    pub succeeded: usize,
    pub failure_count: usize,
    pub retryable_failures: usize,
    pub failures: Vec<ItemFailure>,
    pub skipped_count: usize,
    pub skipped: Vec<ItemFailure>,
    pub bytes_affected: u64,
    pub group_id: String,
    pub incomplete: bool,
    pub incomplete_reason: Option<String>,
    pub warning: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetrySelectionCleanupRequest {
    pub scan_id: String,
    pub group_id: String,
}

fn selection_batch_items(
    batch: crate::scan::results::CleanupReviewBatch,
) -> Result<Vec<BatchItem>, String> {
    batch
        .items
        .into_iter()
        .map(|item| {
            if !item.item.deletion_authorized {
                return Err(format!(
                    "cleanup path is not authorized by the latest scan: {:?}",
                    item.item.path
                ));
            }
            let kind = match item.item.kind.as_str() {
                "file" => ItemKind::File,
                "dir" => ItemKind::Dir,
                other => return Err(format!("cleanup item has invalid kind '{other}'")),
            };
            Ok(BatchItem {
                path: item.item.path.into(),
                kind,
            })
        })
        .collect()
}

fn merge_selection_report(
    report: &mut SelectionCleanupReport,
    batch: BatchReport,
) -> Result<(), String> {
    report.processed = report
        .processed
        .checked_add(batch.requested)
        .ok_or_else(|| "selection processed count overflow".to_owned())?;
    report.succeeded = report
        .succeeded
        .checked_add(batch.succeeded_count)
        .ok_or_else(|| "selection success count overflow".to_owned())?;
    report.failure_count = report
        .failure_count
        .checked_add(batch.failure_count)
        .ok_or_else(|| "selection failure count overflow".to_owned())?;
    report.retryable_failures = report
        .retryable_failures
        .checked_add(batch.retryable_failures)
        .ok_or_else(|| "selection retryable failure count overflow".to_owned())?;
    report.skipped_count = report
        .skipped_count
        .checked_add(batch.skipped_count)
        .ok_or_else(|| "selection skipped count overflow".to_owned())?;
    report.bytes_affected = report.bytes_affected.saturating_add(batch.bytes_affected);
    if let Some(warning) = batch.warning {
        append_warning(&mut report.warning, warning);
    }
    for failure in batch.failures {
        if report.failures.len() < crate::deletion::REPORT_DETAIL_LIMIT {
            report.failures.push(failure);
        }
    }
    for skipped in batch.skipped {
        if report.skipped.len() < crate::deletion::REPORT_DETAIL_LIMIT {
            report.skipped.push(skipped);
        }
    }
    Ok(())
}

fn append_warning(slot: &mut Option<String>, warning: String) {
    *slot = Some(match slot.take() {
        Some(existing) => format!("{existing}; {warning}"),
        None => warning,
    });
}

trait RetentionAwareReport {
    fn add_warning(&mut self, warning: String);
}

impl RetentionAwareReport for BatchReport {
    fn add_warning(&mut self, warning: String) {
        append_warning(&mut self.warning, warning);
    }
}

impl RetentionAwareReport for SelectionCleanupReport {
    fn add_warning(&mut self, warning: String) {
        append_warning(&mut self.warning, warning);
    }
}

fn mark_selection_incomplete(report: &mut SelectionCleanupReport, error: String) {
    report.incomplete = true;
    report.incomplete_reason = Some(format!(
        "Cleanup stopped after {} of {} items: {error}",
        report.processed, report.requested
    ));
}

fn merge_selection_batch_or_stop(
    report: &mut SelectionCleanupReport,
    batch: Result<BatchReport, String>,
) -> Result<bool, String> {
    match batch {
        Ok(batch) => {
            merge_selection_report(report, batch)?;
            Ok(true)
        }
        Err(error) => {
            mark_selection_incomplete(report, error);
            Ok(false)
        }
    }
}

fn merge_restore_reports(
    reports: impl IntoIterator<Item = Result<BatchReport, String>>,
) -> Result<BatchReport, String> {
    let mut merged = BatchReport::new(DeletionMode::Trash, 0, None);
    for report in reports {
        match report {
            Ok(report) => merged.merge_from(report)?,
            Err(error) if merged.requested > 0 => {
                append_warning(
                    &mut merged.warning,
                    format!(
                        "Restore stopped after {} requested items: {error}",
                        merged.requested
                    ),
                );
                return Ok(merged);
            }
            Err(error) => return Err(error),
        }
    }
    Ok(merged)
}

fn retryable_group_items(
    records: &[BatchRecord],
    group_id: &str,
) -> Result<(DeletionMode, Vec<BatchItem>), String> {
    let mut mode = None;
    for record in records {
        if record.group_id.as_deref() != Some(group_id) {
            continue;
        }
        if let Some(existing) = mode {
            if existing != record.mode {
                return Err("cleanup group contains mixed deletion modes".to_owned());
            }
        } else {
            mode = Some(record.mode);
        }
    }
    let mode = mode.ok_or_else(|| "cleanup group does not exist".to_owned())?;
    let mut committed_paths = HashSet::new();
    for record in records {
        if record.mode != mode || record.group_id.as_deref() != Some(group_id) {
            continue;
        }
        for item in &record.items {
            if item.state == ItemState::Committed {
                committed_paths.insert(item.original_path.clone());
            }
        }
    }

    let mut seen = HashSet::new();
    let items = records
        .iter()
        .filter(|record| record.mode == mode && record.group_id.as_deref() == Some(group_id))
        .flat_map(|record| record.items.iter())
        .filter(|item| {
            item.state == ItemState::Failed
                && item.receipt.is_none()
                && !committed_paths.contains(&item.original_path)
                && seen.insert(item.original_path.clone())
        })
        .map(|item| BatchItem {
            path: item.original_path.clone(),
            kind: item.kind,
        })
        .collect();
    Ok((
        match mode {
            JournalMode::Trash => DeletionMode::Trash,
            JournalMode::Permanent => DeletionMode::Permanent,
        },
        items,
    ))
}

fn validate_retry_authority(
    session: &crate::scan::authority::AuthorizationSession<'_>,
    item: &BatchItem,
) -> Result<(), String> {
    let authorized = session.item(&item.path).ok_or_else(|| {
        format!(
            "retry unavailable: the current scan does not authorize {:?}",
            item.path
        )
    })?;
    if authorized.kind != item.kind {
        return Err(format!(
            "retry unavailable: the current scan reports a different item kind for {:?}",
            item.path
        ));
    }
    session
        .validate_item_tree(&authorized)
        .map_err(|error| format!("retry unavailable: current scan authority changed: {error}"))
}

fn reconcile_retry_report(
    report: &mut SelectionCleanupReport,
    records: &[BatchRecord],
    group_id: &str,
) -> Result<(), String> {
    let (_, remaining) = retryable_group_items(records, group_id)?;
    let non_retryable_failures = report
        .failure_count
        .checked_sub(report.retryable_failures)
        .ok_or_else(|| "retry report has invalid failure totals".to_owned())?;
    report.retryable_failures = remaining.len();
    report.failure_count = non_retryable_failures
        .checked_add(remaining.len())
        .ok_or_else(|| "retry failure count overflow".to_owned())?;

    // Preserve real failure reasons from this retry attempt first, then fill in
    // any remaining unprocessed retryable paths from the manifest.
    let mut details: Vec<ItemFailure> = Vec::with_capacity(
        report
            .failures
            .len()
            .max(remaining.len())
            .min(crate::deletion::REPORT_DETAIL_LIMIT),
    );
    for failure in std::mem::take(&mut report.failures) {
        if details.len() >= crate::deletion::REPORT_DETAIL_LIMIT {
            break;
        }
        if !details.iter().any(|detail| detail.path == failure.path) {
            details.push(failure);
        }
    }
    for item in remaining {
        if details.len() >= crate::deletion::REPORT_DETAIL_LIMIT {
            break;
        }
        if !details.iter().any(|detail| detail.path == item.path) {
            details.push(ItemFailure {
                path: item.path,
                reason: "cleanup failure remains retryable after this attempt".to_owned(),
            });
        }
    }
    report.failures = details;
    Ok(())
}

fn execute_retry_batches<F>(
    items: &[BatchItem],
    report: &mut SelectionCleanupReport,
    mut execute: F,
) -> Result<(), String>
where
    F: FnMut(&[BatchItem]) -> Result<BatchReport, String>,
{
    for chunk in items.chunks(crate::deletion::MAX_BATCH_ITEMS) {
        let batch = match execute(chunk) {
            Ok(batch) => batch,
            Err(error) if report.processed > 0 => {
                report.incomplete = true;
                report.incomplete_reason = Some(format!(
                    "Retry stopped after {} of {} failed items: {error}",
                    report.processed, report.requested
                ));
                break;
            }
            Err(error) => return Err(error),
        };
        merge_selection_report(report, batch)?;
    }
    Ok(())
}

fn restorable_cleanup_records(records: &[BatchRecord]) -> Result<Vec<BatchRecord>, String> {
    let latest = records
        .iter()
        .rev()
        .find(|batch| {
            batch.mode == JournalMode::Trash
                && batch.items.iter().any(|item| {
                    matches!(
                        item.state,
                        ItemState::Committed | ItemState::InFlight | ItemState::Indeterminate
                    ) && item.restore_state != RestoreState::Restored
                })
        })
        .cloned()
        .ok_or_else(|| "no restorable cleanup manifest exists".to_owned())?;
    let group_id = latest.group_id.clone();
    Ok(records
        .iter()
        .filter(|candidate| {
            candidate.mode == JournalMode::Trash
                && match group_id.as_deref() {
                    Some(group_id) => candidate.group_id.as_deref() == Some(group_id),
                    None => candidate.id == latest.id,
                }
                && candidate.items.iter().any(|item| {
                    matches!(
                        item.state,
                        ItemState::Committed | ItemState::InFlight | ItemState::Indeterminate
                    ) && item.restore_state != RestoreState::Restored
                })
        })
        .cloned()
        .collect())
}

fn finish_with_retention<T>(
    result: Result<T, String>,
    retention: Result<usize, String>,
) -> Result<T, String>
where
    T: RetentionAwareReport,
{
    match (result, retention) {
        (Ok(value), Ok(_)) => Ok(value),
        (Err(error), Ok(_)) => Err(error),
        (Ok(mut value), Err(error)) => {
            value.add_warning(format!(
                "Operation completed, but deletion-history retention could not be persisted: {error}"
            ));
            Ok(value)
        }
        (Err(operation_error), Err(retention_error)) => Err(format!(
            "{operation_error}; deletion-history retention also failed: {retention_error}"
        )),
    }
}

fn manifest_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map_err(|error| format!("cannot resolve app-data dir: {error}"))
}

fn production_rules(app: &AppHandle) -> Result<BackendRules, String> {
    let mut app_dirs = Vec::new();
    if let Ok(config_dir) = app.path().app_config_dir() {
        app_dirs.push(config_dir);
    }
    if let Ok(data_dir) = app.path().app_data_dir() {
        if let Some(legacy_data_dir) = crate::app_identity::legacy_sibling_dir(&data_dir) {
            if crate::deletion::manifest::has_manifest_files(&legacy_data_dir) {
                app_dirs.push(legacy_data_dir);
            }
        }
        app_dirs.push(data_dir);
    }
    if let Ok(cache_dir) = app.path().app_cache_dir() {
        app_dirs.push(cache_dir);
    }
    Ok(BackendRules::production()?.with_protected_paths(app_dirs))
}

struct ChangedPathTracker {
    paths: Vec<PathBuf>,
    overflowed: bool,
}

impl ChangedPathTracker {
    fn new() -> Self {
        Self {
            paths: Vec::new(),
            overflowed: false,
        }
    }

    fn observe_batch(&mut self, batch: &BatchReport) {
        if batch.failure_count > 0
            || batch.succeeded_count != batch.succeeded.len()
            || batch.skipped_count != batch.skipped.len()
        {
            self.overflowed = true;
            return;
        }
        if self.overflowed {
            return;
        }
        for path in batch
            .succeeded
            .iter()
            .map(|item| &item.path)
            .chain(batch.skipped.iter().map(|item| &item.path))
        {
            if self.paths.len() >= crate::scan::refresh::MAX_INCREMENTAL_REFRESH_PATHS {
                self.overflowed = true;
                self.paths.clear();
                return;
            }
            self.paths.push(path.clone());
        }
    }

    fn publish(self, registry: &ScanRegistry, incomplete: bool) {
        if self.overflowed || incomplete || self.paths.is_empty() {
            registry.clear_changed_paths();
        } else {
            registry.record_changed_paths(self.paths);
        }
    }
}

/// Execute one all-or-nothing-authorized deletion batch.
#[tauri::command]
pub async fn execute_deletion_batch(
    app: AppHandle,
    request: ExecuteBatchIpcRequest,
) -> Result<BatchReport, String> {
    let dir = manifest_dir(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        let registry = app.state::<ScanRegistry>();
        let _operation = registry.acquire_operation()?;
        let authority = registry.latest_authorization(&request.scan_id)?;
        let item_paths: Vec<String> = request
            .items
            .iter()
            .map(|item| item.path.to_string_lossy().into_owned())
            .collect();
        let token_target = canonical_paths_target(&item_paths);
        registry.validate_review_token(&request.review_token, &request.scan_id, &token_target)?;
        if request.mode == DeletionMode::Permanent {
            let count = u64::try_from(request.items.len()).unwrap_or(u64::MAX);
            confirm_native_permanent_deletion(&app, count, 0)?;
        }
        registry.consume_review_token(&request.review_token, &request.scan_id, &token_target)?;
        let manifest = Manifest::open(&dir)?;
        let operation = manifest.operation()?;
        operation.prune_to_recent(MANIFEST_MAX_BATCHES)?;
        let mut deleter = OsFileDeleter::default();
        let rules = production_rules(&app)?;
        let batch_request = BatchRequest {
            scan_id: request.scan_id,
            mode: request.mode,
            items: request.items,
        };
        let result = execute_batch(
            batch_request,
            &authority,
            &mut deleter,
            &OsOwnerProbe,
            &operation,
            &rules,
        );
        if let Ok(report) = &result {
            if report.succeeded_count > 0 || report.failure_count > 0 || report.skipped_count > 0 {
                registry.invalidate_authority();
                let mut tracker = ChangedPathTracker::new();
                tracker.observe_batch(report);
                tracker.publish(&registry, false);
            }
        }
        let retention = operation.prune_to_recent(MANIFEST_MAX_BATCHES);
        finish_with_retention(result, retention)
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Execute a compact selection without crossing the IPC boundary with all
/// selected items. The native result store supplies one 100-item window at a
/// time, and each window gets a grouped manifest for exact restore coverage.
#[tauri::command]
pub async fn execute_selection_cleanup(
    app: AppHandle,
    request: SelectionCleanupRequest,
) -> Result<SelectionCleanupReport, String> {
    let dir = manifest_dir(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        let registry = app.state::<ScanRegistry>();
        let _operation = registry.acquire_operation()?;
        let authority = registry.latest_authorization(&request.scan_id)?;
        let token_target =
            ReviewTokenTarget::Selection(canonical_selection_fingerprint(&request.selection));
        registry.validate_review_token(&request.review_token, &request.scan_id, &token_target)?;
        let store_path = registry.latest_store_path(&request.scan_id)?;
        let store = ScanResultStore::open(&store_path)?;
        let manifest = Manifest::open(&dir)?;
        let operation = manifest.operation()?;
        operation.prune_to_recent(MANIFEST_MAX_BATCHES)?;
        let rules = production_rules(&app)?;
        let mut deleter = OsFileDeleter::default();
        let group_id = uuid::Uuid::new_v4().simple().to_string();
        let mut report = SelectionCleanupReport {
            requested: 0,
            processed: 0,
            succeeded: 0,
            failure_count: 0,
            retryable_failures: 0,
            failures: Vec::new(),
            skipped_count: 0,
            skipped: Vec::new(),
            bytes_affected: 0,
            group_id: group_id.clone(),
            incomplete: false,
            incomplete_reason: None,
            warning: None,
        };
        // Materialize and sort the normalized cleanup selection once, then
        // stream 100-item chunks in O(1) per chunk instead of re-normalizing
        // and re-sorting every batch.
        let mut first_batch = true;
        let mut tracker = ChangedPathTracker::new();
        let stream_result = store.for_each_selection_review_batch(&request.selection, |review| {
            if first_batch {
                first_batch = false;
                if request.mode == DeletionMode::Permanent && !review.permanent_allowed {
                    let message = if review.has_review_items {
                        "permanent deletion is not allowed for Review-first selection items"
                    } else {
                        "permanent deletion is only allowed for named Safe to clean catalog items"
                    };
                    return Err(message.to_owned());
                }
                if review.total > 0 {
                    if request.mode == DeletionMode::Permanent {
                        confirm_native_permanent_deletion(
                            &app,
                            review.total,
                            review.estimated_bytes,
                        )?;
                    }
                    registry.consume_review_token(
                        &request.review_token,
                        &request.scan_id,
                        &token_target,
                    )?;
                }
            }
            if review.items.is_empty() {
                if review.next_offset.is_some() {
                    let error = "cleanup selection returned an empty non-terminal batch".to_owned();
                    if report.processed > 0 {
                        mark_selection_incomplete(&mut report, error);
                        return Ok(false);
                    }
                    return Err(error);
                }
                if report.requested == 0 {
                    return Err("no authorized cleanup items remain in this selection".to_owned());
                }
                return Ok(false);
            }
            let review_total = match usize::try_from(review.total) {
                Ok(total) => total,
                Err(error) if report.processed > 0 => {
                    mark_selection_incomplete(
                        &mut report,
                        format!("cleanup selection total exceeds usize: {error}"),
                    );
                    return Ok(false);
                }
                Err(error) => {
                    return Err(format!("cleanup selection total exceeds usize: {error}"))
                }
            };
            if report.requested == 0 {
                report.requested = review_total;
            } else if report.requested != review_total {
                let error = "cleanup selection total changed during execution".to_owned();
                mark_selection_incomplete(&mut report, error);
                return Ok(false);
            }
            let has_more = review.next_offset.is_some();
            let items = match selection_batch_items(review) {
                Ok(items) => items,
                Err(error) if report.processed > 0 => {
                    mark_selection_incomplete(&mut report, error);
                    return Ok(false);
                }
                Err(error) => return Err(error),
            };
            let batch = execute_batch_grouped(
                BatchRequest {
                    scan_id: request.scan_id.clone(),
                    mode: request.mode,
                    items,
                },
                &authority,
                &mut deleter,
                &OsOwnerProbe,
                &operation,
                &rules,
                &group_id,
            );
            if let Ok(ref batch_report) = batch {
                tracker.observe_batch(batch_report);
            }
            if !merge_selection_batch_or_stop(&mut report, batch)? {
                return Ok(false);
            }
            Ok(has_more)
        });
        if let Err(error) = stream_result {
            if report.processed > 0 {
                mark_selection_incomplete(&mut report, error);
            } else {
                return Err(error);
            }
        }
        if report.succeeded > 0
            || report.failure_count > 0
            || report.skipped_count > 0
            || report.incomplete
        {
            registry.invalidate_authority();
            tracker.publish(&registry, report.incomplete);
        }
        let retention = operation.prune_to_recent_except(MANIFEST_MAX_BATCHES, Some(&group_id));
        finish_with_retention(Ok(report), retention)
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Retry only failed items recorded for one grouped selection. The current
/// scan remains the authority; the old review page is never trusted as the
/// retry source.
#[tauri::command]
pub async fn retry_selection_cleanup(
    app: AppHandle,
    request: RetrySelectionCleanupRequest,
) -> Result<SelectionCleanupReport, String> {
    let dir = manifest_dir(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        let registry = app.state::<ScanRegistry>();
        let _operation = registry.acquire_operation()?;
        let authority = registry
            .latest_authorization(&request.scan_id)
            .map_err(|error| format!("retry unavailable: {error}"))?;
        let manifest = Manifest::open(&dir)?;
        let operation = manifest.operation()?;
        let records = operation.list()?;
        let (mode, items) = retryable_group_items(&records, &request.group_id)?;
        if items.is_empty() {
            return Err(
                "retry unavailable: no retryable failures remain for this cleanup group".to_owned(),
            );
        }
        let retry_session = authority
            .open_session()
            .map_err(|error| format!("retry unavailable: {error}"))?;
        for item in &items {
            validate_retry_authority(&retry_session, item)?;
        }
        drop(retry_session);
        if mode == DeletionMode::Permanent {
            let count = u64::try_from(items.len()).unwrap_or(u64::MAX);
            confirm_native_permanent_deletion(&app, count, 0)?;
        }

        let rules = production_rules(&app)?;
        let mut deleter = OsFileDeleter::default();
        let mut report = SelectionCleanupReport {
            requested: items.len(),
            processed: 0,
            succeeded: 0,
            failure_count: 0,
            retryable_failures: 0,
            failures: Vec::new(),
            skipped_count: 0,
            skipped: Vec::new(),
            bytes_affected: 0,
             group_id: request.group_id.clone(),
             incomplete: false,
             incomplete_reason: None,
             warning: None,
         };
        let mut tracker = ChangedPathTracker::new();
        execute_retry_batches(&items, &mut report, |chunk| {
            let batch = execute_batch_grouped(
                BatchRequest {
                    scan_id: request.scan_id.clone(),
                    mode,
                    items: chunk.to_vec(),
                },
                &authority,
                &mut deleter,
                &OsOwnerProbe,
                &operation,
                &rules,
                &request.group_id,
            );
            if let Ok(ref batch_report) = batch {
                tracker.observe_batch(batch_report);
            }
            batch
        })
        .map_err(|error| format!("retry unavailable: {error}"))?;
        if report.succeeded > 0
            || report.failure_count > 0
            || report.skipped_count > 0
            || report.incomplete
        {
            registry.invalidate_authority();
            tracker.publish(&registry, report.incomplete);
        }
        if let Err(error) = operation.list().and_then(|records| {
            reconcile_retry_report(&mut report, &records, &request.group_id)
        }) {
            append_warning(
                &mut report.warning,
                format!(
                    "Retry outcome completed, but outstanding failure state could not be refreshed: {error}"
                ),
            );
        }
        let retention =
            operation.prune_to_recent_except(MANIFEST_MAX_BATCHES, Some(&request.group_id));
        finish_with_retention(Ok(report), retention)
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Restore the newest Trash batch that still has a committed receipt.
#[tauri::command]
pub async fn restore_last_cleanup(app: AppHandle) -> Result<BatchReport, String> {
    let dir = manifest_dir(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        let registry = app.state::<ScanRegistry>();
        let _operation = registry.acquire_operation()?;
        let manifest = Manifest::open(&dir)?;
        let operation = manifest.operation()?;
        let all_records = operation.list()?;
        let records = restorable_cleanup_records(&all_records)?;
        let result = merge_restore_reports(
            records
                .into_iter()
                .rev()
                .map(|record| restore_manifest(&record.id, &operation, &OsTrashPort)),
        );
        if let Ok(report) = &result {
            registry.invalidate_authority();
            let mut tracker = ChangedPathTracker::new();
            tracker.observe_batch(report);
            tracker.publish(&registry, false);
        }
        let retention = operation.prune_to_recent(MANIFEST_MAX_BATCHES);
        finish_with_retention(result, retention)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn get_deletion_manifest(app: AppHandle) -> Result<Vec<BatchRecord>, String> {
    let dir = manifest_dir(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        let registry = app.state::<ScanRegistry>();
        let _operation = registry.acquire_read_operation()?;
        let manifest = Manifest::open(&dir)?;
        manifest.operation()?.list()
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn clear_deletion_manifest(app: AppHandle) -> Result<(), String> {
    let dir = manifest_dir(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        let registry = app.state::<ScanRegistry>();
        let _operation = registry.acquire_operation()?;
        confirm_native_clear_manifest(&app)?;
        let manifest = Manifest::open(&dir)?;
        manifest.operation()?.clear()
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deletion::manifest::{Journal, JournalItem};
    use crate::deletion::ports::{RestoreRecovery, TrashPort, TrashReceipt, TrashRecovery};
    use std::cell::RefCell;
    use std::path::Path;
    use tempfile::tempdir;

    fn item(path: &Path, state: ItemState, receipt: Option<TrashReceipt>) -> JournalItem {
        JournalItem {
            item_id: path.to_string_lossy().into_owned(),
            original_path: path.to_path_buf(),
            kind: ItemKind::File,
            logical_bytes: 1,
            state,
            preparation: None,
            receipt,
            error: None,
            restore_state: RestoreState::NotRequested,
            restore_error: None,
        }
    }

    fn report() -> SelectionCleanupReport {
        SelectionCleanupReport {
            requested: 0,
            processed: 0,
            succeeded: 0,
            failure_count: 0,
            retryable_failures: 0,
            failures: Vec::new(),
            skipped_count: 0,
            skipped: Vec::new(),
            bytes_affected: 0,
            group_id: "group".to_owned(),
            incomplete: false,
            incomplete_reason: None,
            warning: None,
        }
    }

    #[test]
    fn selection_report_preserves_totals_and_bounds_details() {
        let mut batch = BatchReport::new(DeletionMode::Trash, 202, None);
        for index in 0..=crate::deletion::REPORT_DETAIL_LIMIT {
            batch
                .record_failure(
                    ItemFailure {
                        path: format!("/failure-{index}").into(),
                        reason: "failed".to_owned(),
                    },
                    true,
                )
                .expect("failure");
            batch
                .record_skipped(ItemFailure {
                    path: format!("/skipped-{index}").into(),
                    reason: "skipped".to_owned(),
                })
                .expect("skipped");
        }

        let mut selection_report = report();
        merge_selection_report(&mut selection_report, batch).expect("merge");

        assert_eq!(selection_report.processed, 202);
        assert_eq!(selection_report.failure_count, 101);
        assert_eq!(selection_report.retryable_failures, 101);
        assert_eq!(selection_report.skipped_count, 101);
        assert_eq!(
            selection_report.failures.len(),
            crate::deletion::REPORT_DETAIL_LIMIT
        );
        assert_eq!(
            selection_report.skipped.len(),
            crate::deletion::REPORT_DETAIL_LIMIT
        );
    }

    #[test]
    fn partial_selection_report_explains_the_stop_after_completed_work() {
        let mut selection_report = report();
        selection_report.requested = 250;
        selection_report.processed = 100;

        mark_selection_incomplete(
            &mut selection_report,
            "the next review window could not be authorized".to_owned(),
        );

        assert!(selection_report.incomplete);
        assert_eq!(
            selection_report.incomplete_reason.as_deref(),
            Some(
                "Cleanup stopped after 100 of 250 items: the next review window could not be authorized"
            )
        );
    }

    #[test]
    fn first_selection_batch_preflight_failure_returns_a_truthful_report() {
        let mut selection_report = report();
        selection_report.requested = 1;

        let should_continue = merge_selection_batch_or_stop(
            &mut selection_report,
            Err("item identity changed before the Trash mutation".to_owned()),
        )
        .expect("report the stopped cleanup");

        assert!(!should_continue);
        assert_eq!(selection_report.processed, 0);
        assert_eq!(selection_report.succeeded, 0);
        assert!(selection_report.incomplete);
        assert_eq!(
            selection_report.incomplete_reason.as_deref(),
            Some(
                "Cleanup stopped after 0 of 1 items: item identity changed before the Trash mutation"
            )
        );
    }

    #[test]
    fn retention_failure_keeps_completed_cleanup_and_restore_reports() {
        let mut selection_report = report();
        selection_report.requested = 1;
        selection_report.processed = 1;
        selection_report.succeeded = 1;
        let selection_report = finish_with_retention(
            Ok(selection_report),
            Err("injected retention failure".to_owned()),
        )
        .expect("completed cleanup report");
        assert_eq!(selection_report.succeeded, 1);
        assert!(selection_report
            .warning
            .as_deref()
            .is_some_and(|warning| warning.contains("injected retention failure")));

        let mut restore_report =
            BatchReport::new(DeletionMode::Trash, 1, Some("restore".to_owned()));
        restore_report
            .record_success(crate::deletion::SucceededItem {
                path: "/tmp/restored".into(),
                logical_bytes: 1,
            })
            .expect("success");
        let restore_report = finish_with_retention(
            Ok(restore_report),
            Err("injected restore retention failure".to_owned()),
        )
        .expect("completed restore report");
        assert_eq!(restore_report.succeeded_count, 1);
        assert!(restore_report
            .warning
            .as_deref()
            .is_some_and(|warning| warning.contains("injected restore retention failure")));
    }

    #[test]
    fn restore_report_merge_keeps_completed_batches_when_a_later_batch_fails() {
        let mut completed = BatchReport::new(DeletionMode::Trash, 1, Some("first".to_owned()));
        completed
            .record_success(crate::deletion::SucceededItem {
                path: "/tmp/restored-first".into(),
                logical_bytes: 1,
            })
            .expect("success");

        let merged = merge_restore_reports([
            Ok(completed),
            Err("injected restore batch failure".to_owned()),
        ])
        .expect("partial restore report");

        assert_eq!(merged.requested, 1);
        assert_eq!(merged.succeeded_count, 1);
        assert!(merged
            .warning
            .as_deref()
            .is_some_and(|warning| warning.contains("injected restore batch failure")));
    }

    #[test]
    fn retryable_group_items_preserve_permanent_mode_and_skip_committed_paths() {
        let retry = PathBuf::from("/tmp/retry");
        let already_done = PathBuf::from("/tmp/already-done");
        let records = vec![
            BatchRecord {
                version: 2,
                id: "first".to_owned(),
                created_epoch_secs: 1,
                mode: JournalMode::Permanent,
                group_id: Some("group".to_owned()),
                items: vec![
                    item(&retry, ItemState::Failed, None),
                    item(&already_done, ItemState::Committed, None),
                ],
            },
            BatchRecord {
                version: 2,
                id: "second".to_owned(),
                created_epoch_secs: 2,
                mode: JournalMode::Permanent,
                group_id: Some("group".to_owned()),
                items: vec![item(&already_done, ItemState::Failed, None)],
            },
        ];

        let (mode, items) = retryable_group_items(&records, "group").expect("retry items");

        assert_eq!(mode, DeletionMode::Permanent);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, retry);
    }

    #[test]
    fn partial_retry_report_keeps_unprocessed_persisted_failures() {
        let paths: Vec<_> = (0..150)
            .map(|index| PathBuf::from(format!("/tmp/retry-{index}")))
            .collect();
        let original = BatchRecord {
            version: 2,
            id: "original".to_owned(),
            created_epoch_secs: 1,
            mode: JournalMode::Trash,
            group_id: Some("group".to_owned()),
            items: paths
                .iter()
                .map(|path| item(path, ItemState::Failed, None))
                .collect(),
        };
        let first_retry = BatchRecord {
            version: 2,
            id: "first-retry".to_owned(),
            created_epoch_secs: 2,
            mode: JournalMode::Trash,
            group_id: Some("group".to_owned()),
            items: paths
                .iter()
                .take(100)
                .map(|path| item(path, ItemState::Committed, None))
                .collect(),
        };
        let records = vec![original, first_retry];
        let mut report = report();
        report.requested = 150;
        report.processed = 100;
        report.succeeded = 100;
        report.incomplete = true;
        report.incomplete_reason = Some(
            "Retry stopped after 100 of 150 failed items: second chunk preflight failed".to_owned(),
        );

        reconcile_retry_report(&mut report, &records, "group").expect("reconcile retry report");

        assert_eq!(report.failure_count, 50);
        assert_eq!(report.retryable_failures, 50);
        assert_eq!(report.failures.len(), 50);
        assert_eq!(report.failures[0].path, paths[100]);
        assert_eq!(
            report.incomplete_reason.as_deref(),
            Some("Retry stopped after 100 of 150 failed items: second chunk preflight failed")
        );
    }

    #[test]
    fn retry_batches_stop_at_the_second_preflight_and_keep_the_stopped_reason() {
        let items: Vec<_> = (0..150)
            .map(|index| BatchItem {
                path: format!("/tmp/retry-{index}").into(),
                kind: ItemKind::File,
            })
            .collect();
        let mut report = report();
        report.requested = items.len();
        let mut calls = 0;

        execute_retry_batches(&items, &mut report, |chunk| {
            calls += 1;
            if calls > 1 {
                return Err("second chunk preflight failed".to_owned());
            }
            let mut batch = BatchReport::new(DeletionMode::Trash, chunk.len(), None);
            for item in chunk {
                batch
                    .record_success(crate::deletion::SucceededItem {
                        path: item.path.clone(),
                        logical_bytes: 1,
                    })
                    .expect("success");
            }
            Ok(batch)
        })
        .expect("partial retry report");

        assert_eq!(calls, 2);
        assert_eq!(report.processed, 100);
        assert_eq!(report.succeeded, 100);
        assert!(report.incomplete);
        assert_eq!(
            report.incomplete_reason.as_deref(),
            Some("Retry stopped after 100 of 150 failed items: second chunk preflight failed")
        );
    }

    struct RecordingTrash {
        restored: RefCell<Vec<std::path::PathBuf>>,
    }

    impl TrashPort for RecordingTrash {
        fn recover_interrupted_trash(
            &self,
            _preparation: &crate::deletion::ports::TrashPreparation,
            _original_path: &Path,
        ) -> Result<TrashRecovery, String> {
            unreachable!("test records already have receipts")
        }

        fn reconcile_restore(
            &self,
            _receipt: &TrashReceipt,
            _original_path: &Path,
        ) -> Result<RestoreRecovery, String> {
            Ok(RestoreRecovery::InTrash)
        }

        fn restore_exact(
            &self,
            _receipt: &TrashReceipt,
            original_path: &Path,
        ) -> Result<(), String> {
            self.restored.borrow_mut().push(original_path.to_path_buf());
            Ok(())
        }
    }

    #[test]
    fn restorable_group_selection_restores_all_51_chunks() {
        let temp = tempdir().expect("manifest directory");
        let manifest = Manifest::open(temp.path()).expect("manifest");
        for index in 0..51 {
            let path = temp.path().join(format!("missing-{index}"));
            manifest
                .operation()
                .expect("operation")
                .begin_with_group(
                    JournalMode::Trash,
                    vec![item(
                        &path,
                        ItemState::Committed,
                        Some(TrashReceipt::LegacyPathOnly),
                    )],
                    Some("group"),
                )
                .expect("chunk");
        }

        let records = restorable_cleanup_records(&manifest.list().expect("list")).expect("group");
        assert_eq!(records.len(), 51);
        assert_eq!(
            records[0].items[0].original_path.file_name(),
            Some("missing-0".as_ref())
        );
        assert_eq!(
            records[50].items[0].original_path.file_name(),
            Some("missing-50".as_ref())
        );

        let trash = RecordingTrash {
            restored: RefCell::new(Vec::new()),
        };
        for record in records.iter().rev() {
            restore_manifest(&record.id, &manifest, &trash).expect("restore chunk");
        }

        let restored = trash.restored.borrow();
        assert_eq!(restored.len(), 51);
        assert!(restored.contains(&temp.path().join("missing-0")));
        assert!(restored.contains(&temp.path().join("missing-50")));
        assert!(manifest
            .list()
            .expect("list after restore")
            .iter()
            .all(|record| record.items[0].restore_state == RestoreState::Restored));
    }

    #[test]
    fn reconcile_retry_report_preserves_specific_failure_reasons_first() {
        let failed_path = PathBuf::from("/tmp/locked.bin");
        let record = BatchRecord {
            version: 2,
            id: "b1".to_owned(),
            created_epoch_secs: 1,
            mode: JournalMode::Trash,
            group_id: Some("grp".to_owned()),
            items: vec![item(&failed_path, ItemState::Failed, None)],
        };
        let mut report = SelectionCleanupReport {
            requested: 1,
            processed: 1,
            succeeded: 0,
            failure_count: 1,
            retryable_failures: 1,
            failures: vec![ItemFailure {
                path: failed_path.clone(),
                reason: "permission denied by OS".to_owned(),
            }],
            skipped_count: 0,
            skipped: Vec::new(),
            bytes_affected: 0,
            group_id: "grp".to_owned(),
            incomplete: false,
            incomplete_reason: None,
            warning: None,
        };
        reconcile_retry_report(&mut report, &[record], "grp").expect("reconcile");
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].reason, "permission denied by OS");
    }

    #[test]
    fn changed_path_tracker_includes_skipped_paths_for_incremental_refresh() {
        let mut batch = BatchReport::new(DeletionMode::Permanent, 2, None);
        batch
            .record_success(crate::deletion::SucceededItem {
                path: "/tmp/bun-cache".into(),
                logical_bytes: 128,
            })
            .expect("success");
        batch
            .record_skipped(ItemFailure {
                path: "/tmp/chrome-cache".into(),
                reason: "item identity changed since scan".to_owned(),
            })
            .expect("skipped");

        let mut tracker = ChangedPathTracker::new();
        tracker.observe_batch(&batch);

        assert!(!tracker.overflowed);
        assert_eq!(
            tracker.paths,
            vec![
                PathBuf::from("/tmp/bun-cache"),
                PathBuf::from("/tmp/chrome-cache"),
            ]
        );
    }
}
