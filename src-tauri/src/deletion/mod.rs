//! Scan-authorized cleanup orchestration.

pub mod manifest;
pub mod os;
pub mod ports;

use crate::deletion::manifest::{ItemState, Journal, JournalItem, JournalMode, RestoreState};
use crate::deletion::ports::{FileDeleter, OwnerProbe, RestoreRecovery, TrashPort, TrashRecovery};
use crate::scan::authority::{
    canonicalize_existing_path, AuthorizationSession, AuthorizedItem, ItemKind, ScanAuthorization,
    TreeValidationError,
};
use crate::scan::classifier::{
    contains_cloud_run, embedded_rule_pack, path_segments_lower, RuntimeClassifierConfig,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Measured safety window: one manual or streamed mutation request handles at
/// most 100 items. A compact selection can contain more windows; its explicit
/// included/excluded path arrays are still caller-sized and are not constant
/// bounded.
pub(crate) const MAX_BATCH_ITEMS: usize = 100;
pub(crate) const REPORT_DETAIL_LIMIT: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeletionMode {
    Trash,
    Permanent,
}

impl From<DeletionMode> for JournalMode {
    fn from(mode: DeletionMode) -> Self {
        match mode {
            DeletionMode::Trash => Self::Trash,
            DeletionMode::Permanent => Self::Permanent,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct BatchItem {
    pub path: PathBuf,
    pub kind: ItemKind,
}

#[derive(Debug, Deserialize)]
pub struct BatchRequest {
    pub scan_id: String,
    pub mode: DeletionMode,
    pub items: Vec<BatchItem>,
}

#[derive(Debug, Serialize)]
pub struct ItemFailure {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Debug, Serialize)]
pub struct SucceededItem {
    pub path: PathBuf,
    pub logical_bytes: u64,
}

#[derive(Debug, Serialize)]
pub struct BatchReport {
    pub mode: DeletionMode,
    pub requested: usize,
    pub succeeded: Vec<SucceededItem>,
    pub succeeded_count: usize,
    pub failures: Vec<ItemFailure>,
    pub failure_count: usize,
    pub retryable_failures: usize,
    pub skipped: Vec<ItemFailure>,
    pub skipped_count: usize,
    pub bytes_affected: u64,
    pub manifest_id: Option<String>,
    pub warning: Option<String>,
}

impl BatchReport {
    pub(crate) fn new(mode: DeletionMode, requested: usize, manifest_id: Option<String>) -> Self {
        Self {
            mode,
            requested,
            succeeded: Vec::new(),
            succeeded_count: 0,
            failures: Vec::new(),
            failure_count: 0,
            retryable_failures: 0,
            skipped: Vec::new(),
            skipped_count: 0,
            bytes_affected: 0,
            manifest_id,
            warning: None,
        }
    }

    pub(crate) fn record_success(&mut self, item: SucceededItem) -> Result<(), String> {
        self.succeeded_count = self
            .succeeded_count
            .checked_add(1)
            .ok_or_else(|| "success count overflow".to_owned())?;
        if self.succeeded.len() < REPORT_DETAIL_LIMIT {
            self.succeeded.push(item);
        }
        Ok(())
    }

    pub(crate) fn record_failure(
        &mut self,
        failure: ItemFailure,
        retryable: bool,
    ) -> Result<(), String> {
        self.failure_count = self
            .failure_count
            .checked_add(1)
            .ok_or_else(|| "failure count overflow".to_owned())?;
        if retryable {
            self.retryable_failures = self
                .retryable_failures
                .checked_add(1)
                .ok_or_else(|| "retryable failure count overflow".to_owned())?;
        }
        self.record_failure_detail(failure);
        Ok(())
    }

    pub(crate) fn record_skipped(&mut self, skipped: ItemFailure) -> Result<(), String> {
        self.skipped_count = self
            .skipped_count
            .checked_add(1)
            .ok_or_else(|| "skipped count overflow".to_owned())?;
        self.record_skipped_detail(skipped);
        Ok(())
    }

    pub(crate) fn record_failure_detail(&mut self, failure: ItemFailure) {
        if self.failures.len() < REPORT_DETAIL_LIMIT {
            self.failures.push(failure);
        }
    }

    pub(crate) fn record_skipped_detail(&mut self, skipped: ItemFailure) {
        if self.skipped.len() < REPORT_DETAIL_LIMIT {
            self.skipped.push(skipped);
        }
    }

    pub(crate) fn merge_from(&mut self, other: BatchReport) -> Result<(), String> {
        let other_warning = other.warning;
        self.requested = self
            .requested
            .checked_add(other.requested)
            .ok_or_else(|| "requested count overflow".to_owned())?;
        self.succeeded_count = self
            .succeeded_count
            .checked_add(other.succeeded_count)
            .ok_or_else(|| "success count overflow".to_owned())?;
        self.failure_count = self
            .failure_count
            .checked_add(other.failure_count)
            .ok_or_else(|| "failure count overflow".to_owned())?;
        self.retryable_failures = self
            .retryable_failures
            .checked_add(other.retryable_failures)
            .ok_or_else(|| "retryable failure count overflow".to_owned())?;
        self.skipped_count = self
            .skipped_count
            .checked_add(other.skipped_count)
            .ok_or_else(|| "skipped count overflow".to_owned())?;
        for item in other.succeeded {
            if self.succeeded.len() < REPORT_DETAIL_LIMIT {
                self.succeeded.push(item);
            }
        }
        for failure in other.failures {
            self.record_failure_detail(failure);
        }
        for skipped in other.skipped {
            self.record_skipped_detail(skipped);
        }
        self.bytes_affected = self.bytes_affected.saturating_add(other.bytes_affected);
        self.manifest_id = other.manifest_id.or(self.manifest_id.take());
        if let Some(warning) = other_warning {
            self.warning = Some(match self.warning.take() {
                Some(existing) => format!("{existing}; {warning}"),
                None => warning,
            });
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
pub struct RestoreRequest {
    pub manifest_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CategoryRating {
    Safe,
    Caution,
    Risky,
}

impl CategoryRating {
    fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "safe" => Ok(Self::Safe),
            "caution" => Ok(Self::Caution),
            "risky" => Ok(Self::Risky),
            other => Err(format!("unsupported rule pack category rating '{other}'")),
        }
    }
}

#[derive(Debug, Clone)]
pub struct BackendRules {
    categories: Vec<ResolvedCategory>,
    protected_paths: Vec<PathBuf>,
    protected_system_paths: Vec<PathBuf>,
    cloud_sync_runs: Vec<Vec<String>>,
}

#[derive(Debug, Clone)]
struct ResolvedCategory {
    rating: CategoryRating,
    owner_process_names: Vec<String>,
    paths: Vec<PathBuf>,
}

impl BackendRules {
    pub fn load(home: PathBuf) -> Result<Self, String> {
        Self::load_with_runtime(home, &RuntimeClassifierConfig::default())
    }

    pub fn load_with_runtime(
        home: PathBuf,
        runtime: &RuntimeClassifierConfig,
    ) -> Result<Self, String> {
        let pack = embedded_rule_pack();
        if pack.version != 1 {
            return Err(format!(
                "unsupported deletion rule pack version {}",
                pack.version
            ));
        }
        if !crate::scan::classifier::is_valid_home_path(&home) {
            return Err(format!(
                "home directory {:?} is invalid or points to a filesystem root",
                home
            ));
        }
        let canonical_home = canonicalize_existing_path(&home)
            .map_err(|error| format!("home directory cannot be resolved for policy: {error}"))?;
        if !crate::scan::classifier::is_valid_home_path(&canonical_home) {
            return Err(format!(
                "canonical home directory {:?} points to a filesystem root",
                canonical_home
            ));
        }
        let mut home_roots = vec![home];
        if !home_roots.contains(&canonical_home) {
            home_roots.push(canonical_home);
        }
        let mut protected_paths = Vec::new();
        for relative in pack
            .protected_home_relative
            .iter()
            .chain(pack.cloud_sync_prefixes.iter())
        {
            for home_root in &home_roots {
                let configured = home_root.join(relative);
                if !protected_paths.contains(&configured) {
                    protected_paths.push(configured.clone());
                }
                if let Ok(resolved) = canonicalize_existing_path(&configured) {
                    if !protected_paths.contains(&resolved) {
                        protected_paths.push(resolved);
                    }
                }
            }
        }
        let mut protected_system_paths = Vec::new();
        #[cfg(windows)]
        let system_rules = if !pack.protected_windows_system_absolute.is_empty() {
            &pack.protected_windows_system_absolute
        } else {
            &pack.protected_system_absolute
        };
        #[cfg(not(windows))]
        let system_rules = &pack.protected_system_absolute;
        for raw_configured in system_rules {
            let configured = PathBuf::from(raw_configured);
            if !protected_system_paths.contains(&configured) {
                protected_system_paths.push(configured.clone());
            }
            if let Ok(resolved) = canonicalize_existing_path(&configured) {
                if !protected_system_paths.contains(&resolved) {
                    protected_system_paths.push(resolved);
                }
            }
        }
        let cloud_sync_runs = pack
            .cloud_sync_prefixes
            .iter()
            .map(|prefix| path_segments_lower(Path::new(prefix)))
            .filter(|segments| !segments.is_empty())
            .collect();
        let mut categories = Vec::with_capacity(pack.categories.len());
        for category in &pack.categories {
            let rating = CategoryRating::parse(&category.rating)?;
            let mut paths = Vec::new();
            for relative in &category.home_relative_paths {
                for home_root in &home_roots {
                    let configured = home_root.join(relative);
                    if !paths.contains(&configured) {
                        paths.push(configured);
                    }
                }
            }
            for system_path in &category.system_absolute_paths {
                let configured = PathBuf::from(system_path);
                if !paths.contains(&configured) {
                    paths.push(configured.clone());
                }
                if let Ok(resolved) = canonicalize_existing_path(&configured) {
                    if !paths.contains(&resolved) {
                        paths.push(resolved);
                    }
                }
            }
            for (override_id, override_path) in &runtime.category_absolute_overrides {
                if override_id != &category.id {
                    continue;
                }
                let platform = crate::scan::compile_target_platform();
                let is_safe_override = |candidate: &str, candidate_path: &Path| {
                    home_roots.iter().all(|home_root| {
                        let home_str = home_root.to_string_lossy();
                        crate::scan::classifier::is_safe_runtime_override_path(
                            candidate,
                            Some(home_str.as_ref()),
                            platform,
                            pack,
                        ) && !path_contains(home_root, candidate_path)
                    }) && !protected_paths
                        .iter()
                        .any(|protected| paths_overlap(candidate_path, protected))
                        && !protected_system_paths
                            .iter()
                            .any(|protected| system_paths_overlap(candidate_path, protected))
                };
                let configured = PathBuf::from(override_path);
                if !is_safe_override(override_path, &configured) {
                    continue;
                }
                if let Ok(resolved) = canonicalize_existing_path(&configured) {
                    let resolved_str = resolved.to_string_lossy();
                    if !is_safe_override(resolved_str.as_ref(), &resolved) {
                        continue;
                    }
                    if !paths.contains(&configured) {
                        paths.push(configured);
                    }
                    if !paths.contains(&resolved) {
                        paths.push(resolved);
                    }
                } else if !paths.contains(&configured) {
                    paths.push(configured);
                }
            }
            categories.push(ResolvedCategory {
                rating,
                owner_process_names: category.owner_process_names.clone(),
                paths,
            });
        }
        Ok(Self {
            categories,
            protected_paths,
            protected_system_paths,
            cloud_sync_runs,
        })
    }

    pub fn production() -> Result<Self, String> {
        let home = crate::scan::classifier::resolve_os_home_dir().ok_or_else(|| {
            "home directory could not be resolved to a valid user profile path".to_owned()
        })?;
        Self::load_with_runtime(home, &RuntimeClassifierConfig::from_host_env())
    }

    /// Add runtime-owned application directories (such as active scan stores
    /// and deletion manifests) to the backend protected set so cleanup cannot
    /// delete Pangkas Byte's own active storage.
    pub fn with_protected_paths(mut self, extra: impl IntoIterator<Item = PathBuf>) -> Self {
        for configured in extra {
            if configured.as_os_str().is_empty() {
                continue;
            }
            if !self.protected_paths.contains(&configured) {
                self.protected_paths.push(configured.clone());
            }
            if let Ok(resolved) = canonicalize_existing_path(&configured) {
                if !self.protected_paths.contains(&resolved) {
                    self.protected_paths.push(resolved);
                }
            }
        }
        self
    }

    fn matching_category(&self, path: &Path) -> Option<&ResolvedCategory> {
        self.categories.iter().find(|category| {
            category
                .paths
                .iter()
                .any(|catalog_path| path_contains(path, catalog_path))
        })
    }

    fn owner_process_names(&self, path: &Path) -> Vec<String> {
        self.categories
            .iter()
            .filter(|category| {
                category
                    .paths
                    .iter()
                    .any(|catalog_path| paths_overlap(path, catalog_path))
            })
            .flat_map(|category| category.owner_process_names.iter().cloned())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect()
    }

    fn is_protected(&self, path: &Path) -> bool {
        let lower_segments = path_segments_lower(path);
        let in_os_trash = crate::scan::classifier::contains_os_trash_segment(&lower_segments);
        let in_cloud_sync = self
            .cloud_sync_runs
            .iter()
            .any(|run| contains_cloud_run(&lower_segments, run));
        in_os_trash
            || in_cloud_sync
            || self
                .protected_paths
                .iter()
                .any(|protected| paths_overlap(path, protected))
            || self
                .protected_system_paths
                .iter()
                .any(|protected| system_paths_overlap(path, protected))
    }
}

fn path_contains(path: &Path, parent: &Path) -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    {
        let child_key = case_folded_path_key(path);
        let parent_key = case_folded_path_key(parent);
        normalized_path_contains(&child_key, &parent_key)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        path == parent || path.starts_with(parent)
    }
}

fn paths_overlap(first: &Path, second: &Path) -> bool {
    path_contains(first, second) || path_contains(second, first)
}

#[cfg(any(windows, target_os = "macos", test))]
fn case_folded_path_key(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let stripped = raw
        .strip_prefix("//?/UNC/")
        .or_else(|| raw.strip_prefix("//?/unc/"))
        .or_else(|| raw.strip_prefix("//?/"))
        .unwrap_or(&raw);
    let mut key = stripped.to_lowercase();
    while key.len() > 1 && key.ends_with('/') {
        key.pop();
    }
    key
}

#[cfg(windows)]
fn system_paths_overlap(first: &Path, second: &Path) -> bool {
    windows_system_paths_overlap(first, second)
}

#[cfg(not(windows))]
fn system_paths_overlap(first: &Path, second: &Path) -> bool {
    paths_overlap(first, second)
}

#[cfg(any(windows, test))]
fn windows_system_paths_overlap(first: &Path, second: &Path) -> bool {
    let first = windows_system_path_key(first);
    let second = windows_system_path_key(second);
    normalized_path_contains(&first, &second) || normalized_path_contains(&second, &first)
}

#[cfg(any(windows, test))]
fn windows_system_path_key(path: &Path) -> String {
    let mut key = case_folded_path_key(path);
    if key.as_bytes().get(1) == Some(&b':') {
        key.drain(..2);
        if !key.starts_with('/') {
            key.insert(0, '/');
        }
    }
    key
}

#[cfg(any(windows, target_os = "macos", test))]
fn normalized_path_contains(path: &str, parent: &str) -> bool {
    parent == "/"
        || path == parent
        || path
            .strip_prefix(parent)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

struct PreflightItem {
    requested: BatchItem,
    authorized: AuthorizedItem,
    owner_process_names: Vec<String>,
    skip_reason: Option<String>,
}

pub fn execute_batch<D: FileDeleter, P: OwnerProbe, J: Journal>(
    request: BatchRequest,
    authority: &ScanAuthorization,
    deleter: &mut D,
    owner_probe: &P,
    journal: &J,
    rules: &BackendRules,
) -> Result<BatchReport, String> {
    execute_batch_with_limit(
        request,
        authority,
        deleter,
        owner_probe,
        journal,
        rules,
        BatchExecutionOptions {
            max_items: MAX_BATCH_ITEMS,
            group_id: None,
        },
    )
}

/// Execute a selection of any size while keeping each mutation loop bounded.
/// The full request is preflighted before the first filesystem mutation.
pub fn execute_batches<D: FileDeleter, P: OwnerProbe, J: Journal>(
    request: BatchRequest,
    authority: &ScanAuthorization,
    deleter: &mut D,
    owner_probe: &P,
    journal: &J,
    rules: &BackendRules,
) -> Result<BatchReport, String> {
    execute_batch_with_limit(
        request,
        authority,
        deleter,
        owner_probe,
        journal,
        rules,
        BatchExecutionOptions {
            max_items: usize::MAX,
            group_id: None,
        },
    )
}

/// Execute one bounded item batch and associate its manifest with a larger
/// selection operation. Each call still preflights and mutates at most 100
/// items, while restore can identify all chunks from the same operation.
pub fn execute_batch_grouped<D: FileDeleter, P: OwnerProbe, J: Journal>(
    request: BatchRequest,
    authority: &ScanAuthorization,
    deleter: &mut D,
    owner_probe: &P,
    journal: &J,
    rules: &BackendRules,
    group_id: &str,
) -> Result<BatchReport, String> {
    execute_batch_with_limit(
        request,
        authority,
        deleter,
        owner_probe,
        journal,
        rules,
        BatchExecutionOptions {
            max_items: MAX_BATCH_ITEMS,
            group_id: Some(group_id),
        },
    )
}

#[derive(Debug, Clone, Copy)]
struct BatchExecutionOptions<'a> {
    max_items: usize,
    group_id: Option<&'a str>,
}

fn execute_batch_with_limit<D: FileDeleter, P: OwnerProbe, J: Journal>(
    request: BatchRequest,
    authority: &ScanAuthorization,
    deleter: &mut D,
    owner_probe: &P,
    journal: &J,
    rules: &BackendRules,
    options: BatchExecutionOptions<'_>,
) -> Result<BatchReport, String> {
    if request.scan_id != authority.scan_id() {
        return Err("scan_id is stale or unknown".to_owned());
    }
    let session = authority.open_session()?;
    let preflight = preflight_batch(&request, &session, owner_probe, rules, options.max_items)?;

    let pending_items = preflight
        .iter()
        .enumerate()
        .filter(|(_, item)| item.skip_reason.is_none())
        .map(|(index, item)| JournalItem {
            item_id: format!("item-{index}"),
            original_path: item.requested.path.clone(),
            kind: item.requested.kind,
            logical_bytes: item.authorized.logical_bytes,
            state: ItemState::Pending,
            preparation: None,
            receipt: None,
            error: None,
            restore_state: RestoreState::NotRequested,
            restore_error: None,
        })
        .collect::<Vec<_>>();
    let skipped = preflight
        .iter()
        .filter_map(|item| {
            item.skip_reason.as_ref().map(|reason| ItemFailure {
                path: item.requested.path.clone(),
                reason: reason.clone(),
            })
        })
        .collect::<Vec<_>>();
    if pending_items.is_empty() {
        let mut report = BatchReport::new(request.mode, request.items.len(), None);
        for skipped in skipped {
            report.record_skipped(skipped)?;
        }
        return Ok(report);
    }
    let batch = journal.begin_with_group(request.mode.into(), pending_items, options.group_id)?;

    let mut report = BatchReport::new(request.mode, request.items.len(), Some(batch.id.clone()));
    for skipped in skipped {
        report.record_skipped(skipped)?;
    }

    for (chunk_index, chunk) in preflight.chunks(MAX_BATCH_ITEMS).enumerate() {
        for (item_index, item) in chunk.iter().enumerate() {
            if item.skip_reason.is_some() {
                continue;
            }
            let index = chunk_index * MAX_BATCH_ITEMS + item_index;
            let item_id = format!("item-{index}");
            // Fast O(1) root identity check before non-mutating preparation;
            // full recursive tree validation runs below immediately before
            // the OS mutation seam.
            if let Err(reason) = session.validate_item_identity(&item.authorized) {
                let persistence_error = journal
                    .mark_terminal(
                        &batch.id,
                        &item_id,
                        ItemState::Failed,
                        None,
                        Some(reason.clone()),
                    )
                    .err();
                let reason = match persistence_error {
                    Some(error) => format!("{reason}; journal update also failed: {error}"),
                    None => reason,
                };
                report.record_failure(
                    ItemFailure {
                        path: item.requested.path.clone(),
                        reason,
                    },
                    true,
                )?;
                continue;
            }
            let preparation = if request.mode == DeletionMode::Trash {
                match deleter.prepare_trash(&item.authorized) {
                    Ok(preparation) => Some(preparation),
                    Err(reason) => {
                        let persistence_error = journal
                            .mark_terminal(
                                &batch.id,
                                &item_id,
                                ItemState::Failed,
                                None,
                                Some(reason.clone()),
                            )
                            .err();
                        let reason = match persistence_error {
                            Some(error) => format!(
                                "Trash preparation failed: {reason}; journal update also failed: {error}"
                            ),
                            None => format!("Trash preparation failed: {reason}"),
                        };
                        report.record_failure(
                            ItemFailure {
                                path: item.requested.path.clone(),
                                reason,
                            },
                            true,
                        )?;
                        continue;
                    }
                }
            } else {
                None
            };
            if let Err(reason) = journal.mark_in_flight(&batch.id, &item_id, preparation.clone()) {
                report.record_failure(
                    ItemFailure {
                        path: item.requested.path.clone(),
                        reason: format!(
                            "failed to persist in-flight state before mutation: {reason}"
                        ),
                    },
                    true,
                )?;
                continue;
            }

            if let Err(reason) = session.validate_item_tree(&item.authorized) {
                let persistence_error = journal
                    .mark_terminal(
                        &batch.id,
                        &item_id,
                        ItemState::Failed,
                        None,
                        Some(reason.clone()),
                    )
                    .err();
                let reason = match persistence_error {
                    Some(error) => format!("{reason}; journal update also failed: {error}"),
                    None => reason,
                };
                report.record_failure(
                    ItemFailure {
                        path: item.requested.path.clone(),
                        reason,
                    },
                    true,
                )?;
                continue;
            }

            let mutation = match request.mode {
                DeletionMode::Trash => deleter
                    .trash(
                        &item.authorized,
                        preparation
                            .as_ref()
                            .expect("Trash preparation is present after preflight"),
                    )
                    .map(Some),
                DeletionMode::Permanent => deleter.permanent(&item.authorized).map(|()| None),
            };

            match mutation {
                Ok(receipt) => {
                    if let Err(reason) = journal.mark_terminal(
                        &batch.id,
                        &item_id,
                        ItemState::Committed,
                        receipt.clone(),
                        None,
                    ) {
                        let indeterminate = format!(
                            "filesystem mutation succeeded but the committed receipt could not be persisted: {reason}"
                        );
                        let _ = journal.mark_terminal(
                            &batch.id,
                            &item_id,
                            ItemState::Indeterminate,
                            receipt,
                            Some(indeterminate.clone()),
                        );
                        report.record_failure(
                            ItemFailure {
                                path: item.requested.path.clone(),
                                reason: indeterminate,
                            },
                            false,
                        )?;
                        continue;
                    }
                    report.record_success(SucceededItem {
                        path: item.requested.path.clone(),
                        logical_bytes: item.authorized.logical_bytes,
                    })?;
                    report.bytes_affected = report
                        .bytes_affected
                        .saturating_add(item.authorized.logical_bytes);
                }
                Err(failure) => {
                    let state = if failure.indeterminate {
                        ItemState::Indeterminate
                    } else {
                        ItemState::Failed
                    };
                    let persistence_error = journal
                        .mark_terminal(
                            &batch.id,
                            &item_id,
                            state,
                            None,
                            Some(failure.reason.clone()),
                        )
                        .err();
                    let reason = match persistence_error {
                        Some(journal_error) => format!(
                            "{}; terminal journal state could not be persisted: {journal_error}",
                            failure.reason
                        ),
                        None => failure.reason,
                    };
                    report.record_failure(
                        ItemFailure {
                            path: item.requested.path.clone(),
                            reason,
                        },
                        !failure.indeterminate,
                    )?;
                }
            }
        }
    }

    Ok(report)
}

fn preflight_batch<P: OwnerProbe>(
    request: &BatchRequest,
    session: &AuthorizationSession<'_>,
    owner_probe: &P,
    rules: &BackendRules,
    max_items: usize,
) -> Result<Vec<PreflightItem>, String> {
    if request.items.is_empty() {
        return Err("cleanup batch must contain at least one item".to_owned());
    }
    if request.items.len() > max_items {
        return Err(format!(
            "cleanup batch exceeds the {max_items}-item safety cap"
        ));
    }

    let mut paths = HashSet::new();
    for item in &request.items {
        if !item.path.is_absolute() {
            return Err(format!("cleanup path must be absolute: {:?}", item.path));
        }
        if !paths.insert(item.path.clone()) {
            return Err(format!("duplicate cleanup path: {:?}", item.path));
        }
    }
    let paths: Vec<_> = paths.into_iter().collect();
    for (index, path) in paths.iter().enumerate() {
        for other in paths.iter().skip(index + 1) {
            if path.starts_with(other) || other.starts_with(path) {
                return Err(format!(
                    "cleanup batch contains overlapping paths: {path:?} and {other:?}"
                ));
            }
        }
    }

    let mut owners_to_check = HashSet::new();
    let mut preflight = Vec::with_capacity(request.items.len());
    for item in &request.items {
        let authorized = session
            .item(&item.path)
            .ok_or_else(|| format!("path is not authorized by the latest scan: {:?}", item.path))?;
        if item.kind != authorized.kind {
            return Err(format!("item kind changed since scan: {:?}", item.path));
        }
        if authorized.kind == ItemKind::Dir && !authorized.directory_complete {
            return Err(format!(
                "directory has incomplete scan coverage: {:?}",
                authorized.path
            ));
        }

        if rules.is_protected(&item.path) {
            return Err(format!(
                "cleanup path is protected by the backend rule pack: {:?}",
                item.path
            ));
        }
        let category = rules.matching_category(&item.path);
        if request.mode == DeletionMode::Permanent
            && (!authorized.permanent_safe
                || !category.is_some_and(|category| category.rating == CategoryRating::Safe))
        {
            return Err(format!(
                "permanent deletion is not allowed by the backend rule pack: {:?}",
                item.path
            ));
        }
        let owner_process_names = rules.owner_process_names(&item.path);
        owners_to_check.extend(owner_process_names.iter().cloned());
        preflight.push(PreflightItem {
            requested: item.clone(),
            authorized,
            owner_process_names,
            skip_reason: None,
        });
    }

    let owner_names: Vec<_> = owners_to_check.into_iter().collect();
    let running_owners = owner_probe.running(&owner_names)?;
    for item in &mut preflight {
        if let Some(owner) = item
            .owner_process_names
            .iter()
            .find(|owner| running_owners.contains(*owner))
        {
            item.skip_reason = Some(format!("owning application is running: {owner}"));
            continue;
        }
        match session.validate_item_tree_classified(&item.authorized) {
            Ok(()) => {}
            Err(TreeValidationError::Drift(reason)) => {
                item.skip_reason = Some(reason);
            }
            Err(TreeValidationError::Fatal(reason)) => return Err(reason),
        }
    }

    Ok(preflight)
}

pub fn restore_manifest<T: TrashPort, J: Journal>(
    manifest_id: &str,
    journal: &J,
    trash_port: &T,
) -> Result<BatchReport, String> {
    let batch = journal
        .get(manifest_id)?
        .ok_or_else(|| format!("manifest entry '{manifest_id}' not found"))?;
    if batch.mode != JournalMode::Trash {
        return Err("only Trash batches can be restored".to_owned());
    }

    let restorable_count = batch
        .items
        .iter()
        .filter(|item| !(item.state == ItemState::Failed && item.receipt.is_none()))
        .count();
    let mut report = BatchReport::new(
        DeletionMode::Trash,
        restorable_count,
        Some(batch.id.clone()),
    );
    for item in batch.items {
        if item.state == ItemState::Failed && item.receipt.is_none() {
            // Item failed before moving to Trash, so there is nothing to restore.
            continue;
        }
        if item.restore_state == RestoreState::Restored {
            report.record_skipped(ItemFailure {
                path: item.original_path,
                reason: "item was already restored".to_owned(),
            })?;
            continue;
        }

        let receipt = match item.receipt.clone() {
            Some(receipt) => receipt,
            None if matches!(item.state, ItemState::InFlight | ItemState::Indeterminate)
                && item.preparation.is_some() =>
            {
                match trash_port.recover_interrupted_trash(
                    item.preparation
                        .as_ref()
                        .expect("checked preparation presence"),
                    &item.original_path,
                ) {
                    Ok(TrashRecovery::InTrash(receipt)) => receipt,
                    Ok(TrashRecovery::Unchanged) => {
                        let reason = "interrupted Trash operation left the original item unchanged"
                            .to_owned();
                        let persistence_error = journal
                            .mark_terminal(
                                &batch.id,
                                &item.item_id,
                                ItemState::Failed,
                                None,
                                Some(reason.clone()),
                            )
                            .err();
                        report.record_skipped(ItemFailure {
                            path: item.original_path,
                            reason: persistence_error.map_or(reason.clone(), |error| {
                                format!("{reason}; recovery state could not be persisted: {error}")
                            }),
                        })?;
                        continue;
                    }
                    Err(reason) => {
                        let reason = format!(
                            "could not recover an interrupted Trash receipt; outcome is indeterminate: {reason}"
                        );
                        let persistence_error = journal
                            .mark_terminal(
                                &batch.id,
                                &item.item_id,
                                ItemState::Indeterminate,
                                None,
                                Some(reason.clone()),
                            )
                            .err();
                        report.record_failure(
                            ItemFailure {
                                path: item.original_path,
                                reason: persistence_error.map_or(reason.clone(), |error| {
                                    format!(
                                        "{reason}; indeterminate state could not be persisted: {error}"
                                    )
                                }),
                            },
                            false,
                        )?;
                        continue;
                    }
                }
            }
            None => {
                report.record_skipped(ItemFailure {
                    path: item.original_path,
                    reason: format!(
                        "journal item has no exact restore receipt ({:?})",
                        item.state
                    ),
                })?;
                continue;
            }
        };
        if item.state != ItemState::Committed {
            if let Err(reason) = journal.mark_terminal(
                &batch.id,
                &item.item_id,
                ItemState::Committed,
                Some(receipt.clone()),
                None,
            ) {
                report.record_skipped(ItemFailure {
                    path: item.original_path,
                    reason: format!("recovered receipt could not be persisted: {reason}"),
                })?;
                continue;
            }
        }

        match trash_port.reconcile_restore(&receipt, &item.original_path) {
            Ok(RestoreRecovery::AtDestination) => {
                match journal.mark_restore_terminal(
                    &batch.id,
                    &item.item_id,
                    RestoreState::Restored,
                    None,
                ) {
                    Ok(()) => {
                        report.bytes_affected =
                            report.bytes_affected.saturating_add(item.logical_bytes);
                        report.record_success(SucceededItem {
                            path: item.original_path,
                            logical_bytes: item.logical_bytes,
                        })?;
                    }
                    Err(reason) => report.record_failure(
                        ItemFailure {
                            path: item.original_path,
                            reason: format!(
                                "completed restore was found but could not be persisted: {reason}"
                            ),
                        },
                        false,
                    )?,
                }
                continue;
            }
            Ok(RestoreRecovery::InTrash) => {}
            Err(reason) => {
                let reason = format!("could not reconcile the exact restore receipt: {reason}");
                let persistence_error = journal
                    .mark_restore_terminal(
                        &batch.id,
                        &item.item_id,
                        RestoreState::Indeterminate,
                        Some(reason.clone()),
                    )
                    .err();
                report.record_failure(
                    ItemFailure {
                        path: item.original_path,
                        reason: persistence_error.map_or(reason.clone(), |error| {
                            format!("{reason}; indeterminate state could not be persisted: {error}")
                        }),
                    },
                    false,
                )?;
                continue;
            }
        }

        if std::fs::symlink_metadata(&item.original_path).is_ok() {
            let reason = "restore destination already exists".to_owned();
            let _ = journal.mark_restore_terminal(
                &batch.id,
                &item.item_id,
                RestoreState::Failed,
                Some(reason.clone()),
            );
            report.record_failure(
                ItemFailure {
                    path: item.original_path,
                    reason,
                },
                false,
            )?;
            continue;
        }
        if let Err(reason) = journal.mark_restore_pending(&batch.id, &item.item_id) {
            report.record_failure(
                ItemFailure {
                    path: item.original_path,
                    reason: format!("failed to persist pending restore state: {reason}"),
                },
                false,
            )?;
            continue;
        }

        match trash_port.restore_exact(&receipt, &item.original_path) {
            Ok(()) => match journal.mark_restore_terminal(
                &batch.id,
                &item.item_id,
                RestoreState::Restored,
                None,
            ) {
                Ok(()) => {
                    report.bytes_affected =
                        report.bytes_affected.saturating_add(item.logical_bytes);
                    report.record_success(SucceededItem {
                        path: item.original_path,
                        logical_bytes: item.logical_bytes,
                    })?;
                }
                Err(reason) => report.record_failure(
                    ItemFailure {
                        path: item.original_path,
                        reason: format!(
                            "restore succeeded but its terminal receipt could not be persisted: {reason}"
                        ),
                    },
                    false,
                )?,
            },
            Err(native_reason) => match trash_port.reconcile_restore(&receipt, &item.original_path) {
                Ok(RestoreRecovery::AtDestination) => {
                    match journal.mark_restore_terminal(
                        &batch.id,
                        &item.item_id,
                        RestoreState::Restored,
                        None,
                    ) {
                        Ok(()) => {
                            report.bytes_affected =
                                report.bytes_affected.saturating_add(item.logical_bytes);
                            report.record_success(SucceededItem {
                                path: item.original_path,
                                logical_bytes: item.logical_bytes,
                            })?;
                        }
                        Err(reason) => report.record_failure(
                            ItemFailure {
                                path: item.original_path,
                                reason: format!(
                                    "restore completed despite a native error, but its terminal receipt could not be persisted: {reason}"
                                ),
                            },
                            false,
                        )?,
                    }
                }
                Ok(RestoreRecovery::InTrash) => {
                    let persistence_error = journal
                        .mark_restore_terminal(
                            &batch.id,
                            &item.item_id,
                            RestoreState::Failed,
                            Some(native_reason.clone()),
                        )
                        .err();
                    report.record_failure(
                        ItemFailure {
                            path: item.original_path,
                            reason: persistence_error.map_or(native_reason.clone(), |error| {
                                format!(
                                    "{native_reason}; restore failure could not be persisted: {error}"
                                )
                            }),
                        },
                        false,
                    )?;
                }
                Err(reconcile_reason) => {
                    let reason = format!(
                        "restore outcome is indeterminate after native error '{native_reason}': {reconcile_reason}"
                    );
                    let persistence_error = journal
                        .mark_restore_terminal(
                            &batch.id,
                            &item.item_id,
                            RestoreState::Indeterminate,
                            Some(reason.clone()),
                        )
                        .err();
                    report.record_failure(
                        ItemFailure {
                            path: item.original_path,
                            reason: persistence_error.map_or(reason.clone(), |error| {
                                format!(
                                    "{reason}; indeterminate state could not be persisted: {error}"
                                )
                            }),
                        },
                        false,
                    )?;
                }
            },
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deletion::manifest::{BatchRecord, Manifest};
    use crate::deletion::os::OsFileDeleter;
    use crate::deletion::ports::{
        MutationFailure, RestoreRecovery, TrashPreparation, TrashReceipt, TrashRecovery,
    };
    use crate::scan::authority::{read_metadata_identity, AuthorizedItem};
    use crate::scan::store::StoreQuota;
    use crate::scan::{run_scan, run_scan_to_store, ScanOptions};
    use std::cell::{Cell, RefCell};
    use std::fs;
    use std::sync::atomic::AtomicBool;
    use tempfile::tempdir;

    #[derive(Default)]
    struct FakeDeleter {
        preparations: usize,
        mutations: Vec<PathBuf>,
    }

    impl FileDeleter for FakeDeleter {
        fn prepare_trash(&mut self, _item: &AuthorizedItem) -> Result<TrashPreparation, String> {
            self.preparations += 1;
            Ok(test_preparation())
        }

        fn trash(
            &mut self,
            item: &AuthorizedItem,
            _preparation: &TrashPreparation,
        ) -> Result<TrashReceipt, MutationFailure> {
            self.mutations.push(item.path.clone());
            Ok(test_receipt())
        }

        fn permanent(&mut self, item: &AuthorizedItem) -> Result<(), MutationFailure> {
            self.mutations.push(item.path.clone());
            Ok(())
        }
    }

    struct ReplacingOsDeleter {
        inner: OsFileDeleter,
        backup: PathBuf,
    }

    impl FileDeleter for ReplacingOsDeleter {
        fn prepare_trash(&mut self, item: &AuthorizedItem) -> Result<TrashPreparation, String> {
            self.inner.prepare_trash(item)
        }

        fn trash(
            &mut self,
            item: &AuthorizedItem,
            preparation: &TrashPreparation,
        ) -> Result<TrashReceipt, MutationFailure> {
            self.inner.trash(item, preparation)
        }

        fn permanent(&mut self, item: &AuthorizedItem) -> Result<(), MutationFailure> {
            fs::rename(&item.path, &self.backup).expect("move authorized object out of the way");
            fs::write(&item.path, b"replacement").expect("install replacement object");
            self.inner.permanent(item)
        }
    }

    struct FakeProbe(bool);

    impl OwnerProbe for FakeProbe {
        fn running(&self, process_names: &[String]) -> Result<HashSet<String>, String> {
            Ok(if self.0 {
                process_names.iter().cloned().collect()
            } else {
                HashSet::new()
            })
        }
    }

    #[derive(Default)]
    struct FakeTrash {
        receipts: RefCell<Vec<TrashReceipt>>,
    }

    impl TrashPort for FakeTrash {
        fn recover_interrupted_trash(
            &self,
            _preparation: &TrashPreparation,
            _original_path: &Path,
        ) -> Result<TrashRecovery, String> {
            Ok(TrashRecovery::InTrash(test_receipt()))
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
            receipt: &TrashReceipt,
            _original_path: &Path,
        ) -> Result<(), String> {
            self.receipts.borrow_mut().push(receipt.clone());
            Ok(())
        }
    }

    #[cfg(target_os = "macos")]
    fn test_preparation() -> TrashPreparation {
        TrashPreparation::MacOs {
            item_bookmark: "item".to_owned(),
            original_parent_bookmark: "parent".to_owned(),
            original_name: "file".to_owned(),
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn test_preparation() -> TrashPreparation {
        TrashPreparation::OsLimited { identity: None }
    }

    #[cfg(target_os = "macos")]
    fn test_receipt() -> TrashReceipt {
        test_receipt_with_id("trash")
    }

    #[cfg(target_os = "macos")]
    fn test_receipt_with_id(id: &str) -> TrashReceipt {
        TrashReceipt::MacOs {
            resulting_url: id.to_owned(),
            item_bookmark: "item".to_owned(),
            original_parent_bookmark: "parent".to_owned(),
            original_name: "file".to_owned(),
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn test_receipt() -> TrashReceipt {
        test_receipt_with_id("id")
    }

    #[cfg(not(target_os = "macos"))]
    fn test_receipt_with_id(id: &str) -> TrashReceipt {
        TrashReceipt::OsLimited {
            id: id.to_owned(),
            name: "file".to_owned(),
            original_parent: "/tmp".to_owned(),
            time_deleted: 1,
        }
    }

    fn authorize(scan_id: &str, path: &Path, kind: ItemKind, bytes: u64) -> ScanAuthorization {
        let mut items = vec![AuthorizedItem {
            path: path.to_path_buf(),
            kind,
            logical_bytes: bytes,
            identity: read_metadata_identity(path).expect("identity"),
            directory_complete: true,
            permanent_safe: true,
        }];
        if kind == ItemKind::Dir {
            let mut stack = vec![path.to_path_buf()];
            while let Some(directory) = stack.pop() {
                for entry in fs::read_dir(directory).expect("read directory") {
                    let child = entry.expect("directory entry").path();
                    let identity = read_metadata_identity(&child).expect("child identity");
                    let child_kind = if identity.kind == crate::scan::authority::MetadataKind::Dir {
                        ItemKind::Dir
                    } else {
                        ItemKind::File
                    };
                    if child_kind == ItemKind::Dir {
                        stack.push(child.clone());
                    }
                    items.push(AuthorizedItem {
                        path: child,
                        kind: child_kind,
                        logical_bytes: identity.metadata_bytes,
                        identity,
                        directory_complete: true,
                        permanent_safe: true,
                    });
                }
            }
        }
        ScanAuthorization::from_items(scan_id, items)
    }

    fn request(scan_id: &str, path: &Path, mode: DeletionMode, kind: ItemKind) -> BatchRequest {
        BatchRequest {
            scan_id: scan_id.to_owned(),
            mode,
            items: vec![BatchItem {
                path: path.to_path_buf(),
                kind,
            }],
        }
    }

    #[test]
    fn unknown_or_mixed_unauthorized_batch_makes_zero_mutations() {
        let temp = tempdir().expect("tempdir");
        let allowed = temp.path().join("allowed");
        let unknown = temp.path().join("unknown");
        fs::write(&allowed, b"a").expect("allowed");
        fs::write(&unknown, b"b").expect("unknown");
        let authority = authorize("scan", &allowed, ItemKind::File, 1);
        let request = BatchRequest {
            scan_id: "scan".to_owned(),
            mode: DeletionMode::Trash,
            items: vec![
                BatchItem {
                    path: allowed,
                    kind: ItemKind::File,
                },
                BatchItem {
                    path: unknown,
                    kind: ItemKind::File,
                },
            ],
        };
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let mut deleter = FakeDeleter::default();

        let error = execute_batch(
            request,
            &authority,
            &mut deleter,
            &FakeProbe(false),
            &manifest,
            &BackendRules::load(temp.path().to_path_buf()).expect("rules"),
        )
        .expect_err("unauthorized");

        assert!(error.contains("not authorized"));
        assert!(deleter.mutations.is_empty());
        assert!(manifest.list().expect("list").is_empty());
    }

    #[test]
    fn stale_scan_id_and_batch_cap_fail_before_mutation() {
        let temp = tempdir().expect("tempdir");
        let path = temp.path().join("item");
        fs::write(&path, b"a").expect("item");
        let authority = authorize("latest", &path, ItemKind::File, 1);
        let mut deleter = FakeDeleter::default();
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let rules = BackendRules::load(temp.path().to_path_buf()).expect("rules");

        let stale = execute_batch(
            request("old", &path, DeletionMode::Trash, ItemKind::File),
            &authority,
            &mut deleter,
            &FakeProbe(false),
            &manifest,
            &rules,
        )
        .expect_err("stale");
        assert!(stale.contains("stale"));

        let capped = BatchRequest {
            scan_id: "latest".to_owned(),
            mode: DeletionMode::Trash,
            items: (0..=MAX_BATCH_ITEMS)
                .map(|_| BatchItem {
                    path: path.clone(),
                    kind: ItemKind::File,
                })
                .collect(),
        };
        let error = execute_batch(
            capped,
            &authority,
            &mut deleter,
            &FakeProbe(false),
            &manifest,
            &rules,
        )
        .expect_err("cap");
        assert!(error.contains("safety cap"));
        assert!(deleter.mutations.is_empty());
    }

    #[test]
    fn large_selection_is_preflighted_once_and_mutated_in_bounded_chunks() {
        let target = tempdir().expect("target");
        let files = (0..101)
            .map(|index| target.path().join(format!("item-{index:03}")))
            .collect::<Vec<_>>();
        for path in &files {
            fs::write(path, b"item").expect("file");
        }
        let authority = ScanAuthorization::from_items(
            "scan",
            files
                .iter()
                .map(|path| AuthorizedItem {
                    path: path.clone(),
                    kind: ItemKind::File,
                    logical_bytes: 4,
                    identity: read_metadata_identity(path).expect("identity"),
                    directory_complete: true,
                    permanent_safe: true,
                })
                .collect(),
        );
        let request = BatchRequest {
            scan_id: "scan".to_owned(),
            mode: DeletionMode::Trash,
            items: files
                .iter()
                .map(|path| BatchItem {
                    path: path.clone(),
                    kind: ItemKind::File,
                })
                .collect(),
        };
        let manifest_dir = tempdir().expect("manifest directory");
        let manifest = Manifest::open(manifest_dir.path()).expect("manifest");
        let rules = BackendRules::load(target.path().to_path_buf()).expect("rules");
        let mut deleter = FakeDeleter::default();

        let report = execute_batches(
            request,
            &authority,
            &mut deleter,
            &FakeProbe(false),
            &manifest,
            &rules,
        )
        .expect("large selection");

        assert_eq!(report.requested, 101);
        assert_eq!(report.succeeded_count, 101);
        assert_eq!(report.succeeded.len(), REPORT_DETAIL_LIMIT);
        assert_eq!(report.bytes_affected, 101 * 4);
        assert_eq!(deleter.mutations.len(), 101);
        assert_eq!(manifest.list().expect("manifest list").len(), 1);
    }

    #[test]
    fn sqlite_authority_is_accepted_by_deletion_preflight() {
        let target = tempfile::Builder::new()
            .prefix("pangkas-sqlite-authority-")
            .tempdir_in(std::env::current_dir().expect("workspace"))
            .expect("target");
        let path = target.path().join("cache-item");
        fs::write(&path, b"item").expect("item");
        let target_path = canonicalize_existing_path(target.path()).expect("canonical target");
        let path = target_path.join("cache-item");
        let options = ScanOptions {
            target: target_path,
            stale_secs: 90 * 86_400,
            large_bytes: 1,
            preserve_prefixes: Vec::new(),
            home_path: String::new(),
            now_epoch_secs: 1_700_000_000,
            max_entries: 0,
        };
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("authority.sqlite");
        run_scan_to_store(
            &options,
            &AtomicBool::new(false),
            &mut |_| {},
            &store_path,
            StoreQuota {
                budget_bytes: 64 * 1024 * 1024,
                protected_reserve_bytes: 0,
            },
        )
        .expect("stored scan");
        let authority = ScanAuthorization::from_store("scan".to_owned(), store_path);
        let manifest_dir = tempdir().expect("manifest directory");
        let rules_home = tempdir().expect("rules home");
        let manifest = Manifest::open(manifest_dir.path()).expect("manifest");
        let rules = BackendRules::load(rules_home.path().to_path_buf()).expect("rules");
        let mut deleter = FakeDeleter::default();

        let report = execute_batch(
            request("scan", &path, DeletionMode::Trash, ItemKind::File),
            &authority,
            &mut deleter,
            &FakeProbe(false),
            &manifest,
            &rules,
        )
        .expect("sqlite-authorized item is deletable");

        assert_eq!(report.succeeded.len(), 1);
        assert_eq!(deleter.preparations, 1);
        assert_eq!(deleter.mutations, vec![path]);
    }

    #[test]
    fn replaced_object_skips_and_kind_mismatch_fails_before_mutation() {
        let temp = tempdir().expect("tempdir");
        let path = temp.path().join("item");
        fs::write(&path, b"old").expect("old");
        let authority = authorize("scan", &path, ItemKind::File, 3);
        fs::rename(&path, temp.path().join("old-item")).expect("rename old");
        fs::write(&path, b"new").expect("new");
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let rules = BackendRules::load(temp.path().to_path_buf()).expect("rules");
        let mut deleter = FakeDeleter::default();

        let replaced = execute_batch(
            request("scan", &path, DeletionMode::Trash, ItemKind::File),
            &authority,
            &mut deleter,
            &FakeProbe(false),
            &manifest,
            &rules,
        )
        .expect("replacement becomes a structured per-item skip");
        assert!(replaced.succeeded.is_empty());
        assert_eq!(replaced.skipped.len(), 1);
        assert!(replaced.skipped[0].reason.contains("identity changed"));
        assert!(replaced.manifest_id.is_none());
        assert_eq!(deleter.preparations, 0);

        let mismatch = execute_batch(
            request("scan", &path, DeletionMode::Trash, ItemKind::Dir),
            &authority,
            &mut deleter,
            &FakeProbe(false),
            &manifest,
            &rules,
        )
        .expect_err("kind mismatch");
        assert!(mismatch.contains("kind changed"));
        assert!(deleter.mutations.is_empty());
    }

    #[test]
    fn replacement_at_os_mutation_seam_is_not_deleted() {
        let home = tempdir().expect("home");
        let manifest_dir = tempdir().expect("manifest dir");
        let path = home.path().join(".npm/cache.bin");
        let backup = home.path().join("authorized-object-backup.bin");
        fs::create_dir_all(path.parent().expect("cache parent")).expect("cache directory");
        fs::write(&path, b"authorized").expect("authorized object");
        let authority = authorize("scan", &path, ItemKind::File, 10);
        let manifest = Manifest::open(manifest_dir.path()).expect("manifest");
        let mut deleter = ReplacingOsDeleter {
            inner: OsFileDeleter::default(),
            backup: backup.clone(),
        };

        let report = execute_batch(
            request("scan", &path, DeletionMode::Permanent, ItemKind::File),
            &authority,
            &mut deleter,
            &FakeProbe(false),
            &manifest,
            &BackendRules::load(home.path().to_path_buf()).expect("rules"),
        )
        .expect("identity mismatch is an item failure");

        assert!(report.succeeded.is_empty());
        assert_eq!(report.failures.len(), 1);
        assert!(report.failures[0].reason.contains("identity changed"));
        assert_eq!(
            fs::read(&path).expect("replacement survives"),
            b"replacement"
        );
        assert_eq!(
            fs::read(&backup).expect("authorized object survives"),
            b"authorized"
        );
        let record = manifest
            .get(report.manifest_id.as_deref().expect("manifest id"))
            .expect("read manifest")
            .expect("batch record");
        assert_eq!(record.items[0].state, ItemState::Failed);
        assert!(record.items[0].receipt.is_none());
    }

    #[test]
    fn changed_directory_descendant_skips_directory_without_mutation() {
        let temp = tempdir().expect("tempdir");
        let directory = temp.path().join("cache");
        let child = directory.join("nested.bin");
        fs::create_dir_all(&directory).expect("directory");
        fs::write(&child, b"before").expect("child");
        let authority = authorize("scan", &directory, ItemKind::Dir, 6);
        fs::write(&child, b"after with different bytes").expect("replace contents");
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let mut deleter = FakeDeleter::default();

        let report = execute_batch(
            request("scan", &directory, DeletionMode::Trash, ItemKind::Dir),
            &authority,
            &mut deleter,
            &FakeProbe(false),
            &manifest,
            &BackendRules::load(temp.path().to_path_buf()).expect("rules"),
        )
        .expect("descendant drift becomes a structured per-item skip");

        assert!(report.succeeded.is_empty());
        assert_eq!(report.skipped.len(), 1);
        assert!(report.skipped[0].reason.contains("identity changed"));
        assert!(report.manifest_id.is_none());
        assert_eq!(deleter.preparations, 0);
        assert!(deleter.mutations.is_empty());
    }

    #[test]
    fn changed_directory_does_not_block_unchanged_siblings_in_same_batch() {
        let home = tempdir().expect("home");
        let manifest_dir = tempdir().expect("manifest dir");
        let changed_dir = home.path().join(".cache/uv");
        let changed_child = changed_dir.join("index.rkyv");
        let unchanged_dir = home.path().join(".bun/install/cache");
        let unchanged_child = unchanged_dir.join("pkg.tgz");
        fs::create_dir_all(&changed_dir).expect("changed dir");
        fs::create_dir_all(&unchanged_dir).expect("unchanged dir");
        fs::write(&changed_child, b"before").expect("changed child");
        fs::write(&unchanged_child, b"stable").expect("unchanged child");

        let authority = ScanAuthorization::from_items(
            "scan",
            vec![
                AuthorizedItem {
                    path: changed_dir.clone(),
                    kind: ItemKind::Dir,
                    logical_bytes: 6,
                    identity: read_metadata_identity(&changed_dir).expect("changed dir id"),
                    directory_complete: true,
                    permanent_safe: true,
                },
                AuthorizedItem {
                    path: changed_child.clone(),
                    kind: ItemKind::File,
                    logical_bytes: 6,
                    identity: read_metadata_identity(&changed_child).expect("changed child id"),
                    directory_complete: true,
                    permanent_safe: true,
                },
                AuthorizedItem {
                    path: unchanged_dir.clone(),
                    kind: ItemKind::Dir,
                    logical_bytes: 6,
                    identity: read_metadata_identity(&unchanged_dir).expect("unchanged dir id"),
                    directory_complete: true,
                    permanent_safe: true,
                },
                AuthorizedItem {
                    path: unchanged_child.clone(),
                    kind: ItemKind::File,
                    logical_bytes: 6,
                    identity: read_metadata_identity(&unchanged_child).expect("unchanged child id"),
                    directory_complete: true,
                    permanent_safe: true,
                },
            ],
        );
        fs::write(&changed_child, b"mutated after scan").expect("mutate child");
        let manifest = Manifest::open(manifest_dir.path()).expect("manifest");
        let mut deleter = FakeDeleter::default();

        let report = execute_batch(
            BatchRequest {
                scan_id: "scan".to_owned(),
                mode: DeletionMode::Permanent,
                items: vec![
                    BatchItem {
                        path: changed_dir.clone(),
                        kind: ItemKind::Dir,
                    },
                    BatchItem {
                        path: unchanged_dir.clone(),
                        kind: ItemKind::Dir,
                    },
                ],
            },
            &authority,
            &mut deleter,
            &FakeProbe(false),
            &manifest,
            &BackendRules::load(home.path().to_path_buf()).expect("rules"),
        )
        .expect("mixed drift batch should clean unchanged siblings");

        assert_eq!(report.succeeded_count, 1);
        assert_eq!(report.succeeded[0].path, unchanged_dir);
        assert_eq!(report.skipped_count, 1);
        assert_eq!(report.skipped[0].path, changed_dir);
        assert!(report.skipped[0].reason.contains("identity changed"));
        assert_eq!(report.failure_count, 0);
        assert_eq!(deleter.mutations, vec![unchanged_dir]);
    }

    #[test]
    fn running_owner_skip_runs_before_tree_revalidation_when_owned_cache_mutated() {
        let home = tempdir().expect("home");
        let manifest_dir = tempdir().expect("manifest dir");
        let chrome_dir = home.path().join("Library/Caches/Google/Chrome");
        let cache_file = chrome_dir.join("Profile 1/Cache/Cache_Data/data_0");
        let bun_dir = home.path().join(".bun/install/cache");
        let bun_file = bun_dir.join("pkg.tgz");
        fs::create_dir_all(cache_file.parent().expect("cache parent")).expect("chrome dir");
        fs::create_dir_all(&bun_dir).expect("bun dir");
        fs::write(&cache_file, b"v1").expect("chrome cache");
        fs::write(&bun_file, b"pkg").expect("bun cache");

        let mut items = Vec::new();
        for dir in [
            chrome_dir.clone(),
            chrome_dir.join("Profile 1"),
            chrome_dir.join("Profile 1/Cache"),
            chrome_dir.join("Profile 1/Cache/Cache_Data"),
            bun_dir.clone(),
        ] {
            items.push(AuthorizedItem {
                identity: read_metadata_identity(&dir).expect("dir id"),
                path: dir,
                kind: ItemKind::Dir,
                logical_bytes: 3,
                directory_complete: true,
                permanent_safe: true,
            });
        }
        for file in [cache_file.clone(), bun_file.clone()] {
            items.push(AuthorizedItem {
                identity: read_metadata_identity(&file).expect("file id"),
                path: file,
                kind: ItemKind::File,
                logical_bytes: 3,
                directory_complete: true,
                permanent_safe: true,
            });
        }
        let authority = ScanAuthorization::from_items("scan", items);
        // Simulate Chrome actively writing to its cache after scan.
        fs::write(&cache_file, b"v2 written by live chrome").expect("live chrome write");
        let manifest = Manifest::open(manifest_dir.path()).expect("manifest");
        let mut deleter = FakeDeleter::default();

        let report = execute_batch(
            BatchRequest {
                scan_id: "scan".to_owned(),
                mode: DeletionMode::Permanent,
                items: vec![
                    BatchItem {
                        path: chrome_dir.clone(),
                        kind: ItemKind::Dir,
                    },
                    BatchItem {
                        path: bun_dir.clone(),
                        kind: ItemKind::Dir,
                    },
                ],
            },
            &authority,
            &mut deleter,
            &FakeProbe(true),
            &manifest,
            &BackendRules::load(home.path().to_path_buf()).expect("rules"),
        )
        .expect("running owner skips before drift check");

        assert_eq!(report.succeeded_count, 1);
        assert_eq!(report.succeeded[0].path, bun_dir);
        assert_eq!(report.skipped_count, 1);
        assert_eq!(report.skipped[0].path, chrome_dir);
        assert!(report.skipped[0].reason.contains("owning application"));
        assert_eq!(deleter.mutations, vec![bun_dir]);
    }

    #[test]
    fn incomplete_directory_and_overlapping_selection_fail_closed() {
        let temp = tempdir().expect("tempdir");
        let parent = temp.path().join("parent");
        let child = parent.join("child");
        fs::create_dir_all(&parent).expect("parent");
        fs::write(&child, b"child").expect("child");
        let parent_item = AuthorizedItem {
            path: parent.clone(),
            kind: ItemKind::Dir,
            logical_bytes: 5,
            identity: read_metadata_identity(&parent).expect("identity"),
            directory_complete: false,
            permanent_safe: false,
        };
        let child_item = AuthorizedItem {
            path: child.clone(),
            kind: ItemKind::File,
            logical_bytes: 5,
            identity: read_metadata_identity(&child).expect("identity"),
            directory_complete: true,
            permanent_safe: false,
        };
        let authority = ScanAuthorization::from_items("scan", vec![parent_item, child_item]);
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let rules = BackendRules::load(temp.path().to_path_buf()).expect("rules");
        let mut deleter = FakeDeleter::default();

        let incomplete = execute_batch(
            request("scan", &parent, DeletionMode::Trash, ItemKind::Dir),
            &authority,
            &mut deleter,
            &FakeProbe(false),
            &manifest,
            &rules,
        )
        .expect_err("incomplete");
        assert!(incomplete.contains("incomplete scan coverage"));

        let overlap = execute_batch(
            BatchRequest {
                scan_id: "scan".to_owned(),
                mode: DeletionMode::Trash,
                items: vec![
                    BatchItem {
                        path: parent,
                        kind: ItemKind::Dir,
                    },
                    BatchItem {
                        path: child,
                        kind: ItemKind::File,
                    },
                ],
            },
            &authority,
            &mut deleter,
            &FakeProbe(false),
            &manifest,
            &rules,
        )
        .expect_err("overlap");
        assert!(overlap.contains("overlapping"));
        assert!(deleter.mutations.is_empty());
    }

    #[test]
    fn backend_owner_rules_become_structured_skips() {
        let temp = tempdir().expect("tempdir");
        let path = temp
            .path()
            .join("Library/Caches/Google/Chrome/Default/Cache/item");
        fs::create_dir_all(path.parent().expect("parent")).expect("cache dir");
        fs::write(&path, b"cache").expect("cache");
        let authority = authorize("scan", &path, ItemKind::File, 5);
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let mut deleter = FakeDeleter::default();

        let report = execute_batch(
            request("scan", &path, DeletionMode::Permanent, ItemKind::File),
            &authority,
            &mut deleter,
            &FakeProbe(true),
            &manifest,
            &BackendRules::load(temp.path().to_path_buf()).expect("rules"),
        )
        .expect("owner conflict is a per-item skip");

        assert_eq!(report.succeeded.len(), 0);
        assert_eq!(report.skipped.len(), 1);
        assert!(report.skipped[0].reason.contains("owning application"));
        assert!(report.manifest_id.is_none());
        assert!(deleter.mutations.is_empty());
        assert!(manifest.list().expect("list").is_empty());
    }

    #[test]
    fn owner_conflict_does_not_block_an_unowned_sibling() {
        let temp = tempdir().expect("tempdir");
        let owned = temp
            .path()
            .join("Library/Caches/Google/Chrome/Default/Cache/item");
        let unowned = temp.path().join("external-cache");
        fs::create_dir_all(owned.parent().expect("parent")).expect("cache dir");
        fs::write(&owned, b"owned").expect("owned");
        fs::write(&unowned, b"unowned").expect("unowned");
        let authority = ScanAuthorization::from_items(
            "scan",
            vec![
                AuthorizedItem {
                    path: owned.clone(),
                    kind: ItemKind::File,
                    logical_bytes: 5,
                    identity: read_metadata_identity(&owned).expect("owned identity"),
                    directory_complete: true,
                    permanent_safe: true,
                },
                AuthorizedItem {
                    path: unowned.clone(),
                    kind: ItemKind::File,
                    logical_bytes: 7,
                    identity: read_metadata_identity(&unowned).expect("unowned identity"),
                    directory_complete: true,
                    permanent_safe: true,
                },
            ],
        );
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let mut deleter = FakeDeleter::default();

        let report = execute_batch(
            BatchRequest {
                scan_id: "scan".to_owned(),
                mode: DeletionMode::Trash,
                items: vec![
                    BatchItem {
                        path: owned.clone(),
                        kind: ItemKind::File,
                    },
                    BatchItem {
                        path: unowned.clone(),
                        kind: ItemKind::File,
                    },
                ],
            },
            &authority,
            &mut deleter,
            &FakeProbe(true),
            &manifest,
            &BackendRules::load(temp.path().to_path_buf()).expect("rules"),
        )
        .expect("mixed owner batch");

        assert_eq!(report.succeeded.len(), 1);
        assert_eq!(report.succeeded[0].path, unowned);
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].path, owned);
        assert_eq!(deleter.mutations, vec![report.succeeded[0].path.clone()]);
    }

    #[test]
    fn protected_user_content_is_rejected_even_for_trash() {
        let temp = tempdir().expect("tempdir");
        let path = temp.path().join("Documents/important.txt");
        fs::create_dir_all(path.parent().expect("parent")).expect("documents");
        fs::write(&path, b"important").expect("file");
        let authority = authorize("scan", &path, ItemKind::File, 9);
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let mut deleter = FakeDeleter::default();

        let error = execute_batch(
            request("scan", &path, DeletionMode::Trash, ItemKind::File),
            &authority,
            &mut deleter,
            &FakeProbe(false),
            &manifest,
            &BackendRules::load(temp.path().to_path_buf()).expect("rules"),
        )
        .expect_err("unsafe path");

        assert!(error.contains("protected by the backend rule pack"));
        assert_eq!(deleter.preparations, 0);
        assert!(deleter.mutations.is_empty());
    }

    #[test]
    fn scan_target_alias_cannot_grant_deletion_authority_to_protected_content() {
        let home = tempdir().expect("home");
        let manifest_dir = tempdir().expect("manifest dir");
        let npm = home.path().join(".npm");
        let documents = home.path().join("Documents");
        let protected = documents.join("important.txt");
        fs::create_dir_all(&npm).expect("npm cache");
        fs::create_dir_all(&documents).expect("documents");
        fs::write(&protected, b"important").expect("protected file");

        let alias_target = npm.join("..").join("Documents");
        let mut result = run_scan(
            &ScanOptions {
                target: alias_target.clone(),
                stale_secs: 0,
                large_bytes: 0,
                preserve_prefixes: Vec::new(),
                now_epoch_secs: 0,
                home_path: home.path().to_string_lossy().into_owned(),
                max_entries: 0,
            },
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .expect("scan through alias");
        let scanned_item = result
            .authorization_items
            .iter()
            .find(|item| {
                item.path
                    .file_name()
                    .is_some_and(|name| name == "important.txt")
            })
            .expect("protected item was scanned")
            .path
            .clone();
        assert_eq!(
            scanned_item,
            canonicalize_existing_path(&protected).expect("canonical protected path")
        );
        let authority = ScanAuthorization::from_result("scan".to_owned(), &mut result);
        let manifest = Manifest::open(manifest_dir.path()).expect("manifest");
        let mut deleter = OsFileDeleter::default();

        let error = execute_batch(
            request(
                "scan",
                &scanned_item,
                DeletionMode::Permanent,
                ItemKind::File,
            ),
            &authority,
            &mut deleter,
            &FakeProbe(false),
            &manifest,
            &BackendRules::load(home.path().to_path_buf()).expect("rules"),
        )
        .expect_err("protected content must not inherit npm deletion authority");

        assert!(error.contains("protected by the backend rule pack"));
        assert!(protected.exists());
        assert!(manifest.list().expect("list").is_empty());
    }

    #[test]
    fn selected_ancestor_of_protected_content_is_rejected() {
        let home = tempdir().expect("home");
        let manifest_dir = tempdir().expect("manifest dir");
        let protected = home.path().join("Documents/important.txt");
        fs::create_dir_all(protected.parent().expect("parent")).expect("documents");
        fs::write(&protected, b"important").expect("file");
        let authority = authorize("scan", home.path(), ItemKind::Dir, 9);
        let manifest = Manifest::open(manifest_dir.path()).expect("manifest");
        let mut deleter = FakeDeleter::default();

        let error = execute_batch(
            request("scan", home.path(), DeletionMode::Trash, ItemKind::Dir),
            &authority,
            &mut deleter,
            &FakeProbe(false),
            &manifest,
            &BackendRules::load(home.path().to_path_buf()).expect("rules"),
        )
        .expect_err("protected descendant");

        assert!(error.contains("protected by the backend rule pack"));
        assert_eq!(deleter.preparations, 0);
        assert!(deleter.mutations.is_empty());
    }

    #[test]
    fn selected_ancestor_of_an_owned_category_checks_its_owner() {
        let home = tempdir().expect("home");
        let manifest_dir = tempdir().expect("manifest dir");
        let selected = home.path().join("Library/Caches");
        let owned = selected.join("Google/Chrome/Default/Cache/item");
        fs::create_dir_all(owned.parent().expect("parent")).expect("cache dir");
        fs::write(&owned, b"cache").expect("cache");
        let authority = authorize("scan", &selected, ItemKind::Dir, 5);
        let manifest = Manifest::open(manifest_dir.path()).expect("manifest");
        let mut deleter = FakeDeleter::default();

        let report = execute_batch(
            request("scan", &selected, DeletionMode::Trash, ItemKind::Dir),
            &authority,
            &mut deleter,
            &FakeProbe(true),
            &manifest,
            &BackendRules::load(home.path().to_path_buf()).expect("rules"),
        )
        .expect("owner conflict is a per-item skip");

        assert_eq!(report.skipped.len(), 1);
        assert!(report.skipped[0].reason.contains("owning application"));
        assert!(report.manifest_id.is_none());
        assert!(deleter.mutations.is_empty());
    }

    #[test]
    fn windows_drive_qualified_system_paths_match_root_relative_rules() {
        assert!(windows_system_paths_overlap(
            Path::new(r"C:\Windows\System32"),
            Path::new("/windows"),
        ));
        assert!(windows_system_paths_overlap(
            Path::new(r"D:\Program Files\Vendor"),
            Path::new("/Program Files"),
        ));
        assert!(!windows_system_paths_overlap(
            Path::new(r"C:\Windows.old"),
            Path::new("/Windows"),
        ));
    }

    #[test]
    fn authorized_external_volume_item_can_move_to_trash() {
        let home = tempdir().expect("home");
        let volume = tempdir().expect("volume");
        let path = volume.path().join("cache.bin");
        fs::write(&path, b"external cache").expect("file");
        let authority = authorize("scan", &path, ItemKind::File, 14);
        let manifest = Manifest::open(home.path()).expect("manifest");
        let mut deleter = FakeDeleter::default();

        let report = execute_batch(
            request("scan", &path, DeletionMode::Trash, ItemKind::File),
            &authority,
            &mut deleter,
            &FakeProbe(false),
            &manifest,
            &BackendRules::load(home.path().to_path_buf()).expect("rules"),
        )
        .expect("authorized external Trash move");

        assert_eq!(report.succeeded.len(), 1);
        assert_eq!(report.bytes_affected, 14);
        assert_eq!(deleter.mutations, vec![path]);
    }

    #[test]
    fn reports_scan_time_logical_bytes_and_persists_receipt() {
        let temp = tempdir().expect("tempdir");
        let path = temp.path().join("item");
        fs::write(&path, b"runtime-size").expect("item");
        let authority = authorize("scan", &path, ItemKind::File, 777);
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let mut deleter = FakeDeleter::default();

        let report = execute_batch(
            request("scan", &path, DeletionMode::Trash, ItemKind::File),
            &authority,
            &mut deleter,
            &FakeProbe(false),
            &manifest,
            &BackendRules::load(temp.path().to_path_buf()).expect("rules"),
        )
        .expect("batch");

        assert_eq!(report.bytes_affected, 777);
        assert_eq!(report.succeeded[0].logical_bytes, 777);
        let record = manifest
            .get(report.manifest_id.as_deref().expect("manifest id"))
            .expect("get")
            .expect("record");
        assert_eq!(record.items[0].state, ItemState::Committed);
        assert_eq!(record.items[0].receipt, Some(test_receipt()));
    }

    #[test]
    fn directory_report_uses_recursive_scan_total() {
        let temp = tempdir().expect("tempdir");
        let path = temp.path().join(".npm/cache");
        fs::create_dir_all(&path).expect("cache");
        fs::write(path.join("nested"), b"nested bytes").expect("nested");
        let authority = authorize("scan", &path, ItemKind::Dir, 4_096);
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let mut deleter = FakeDeleter::default();

        let report = execute_batch(
            request("scan", &path, DeletionMode::Permanent, ItemKind::Dir),
            &authority,
            &mut deleter,
            &FakeProbe(false),
            &manifest,
            &BackendRules::load(temp.path().to_path_buf()).expect("rules"),
        )
        .expect("batch");

        assert_eq!(report.bytes_affected, 4_096);
        assert_eq!(report.succeeded[0].path, path);
    }

    #[test]
    fn restore_uses_exact_receipt_and_rejects_destination_collision() {
        let temp = tempdir().expect("tempdir");
        let destination = temp.path().join("restored");
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let batch = manifest
            .begin(
                JournalMode::Trash,
                vec![JournalItem {
                    item_id: "item-0".to_owned(),
                    original_path: destination.clone(),
                    kind: ItemKind::File,
                    logical_bytes: 12,
                    state: ItemState::Committed,
                    preparation: Some(test_preparation()),
                    receipt: Some(test_receipt()),
                    error: None,
                    restore_state: RestoreState::NotRequested,
                    restore_error: None,
                }],
            )
            .expect("begin");
        let trash = FakeTrash::default();

        let restored = restore_manifest(&batch.id, &manifest, &trash).expect("restore");
        assert_eq!(restored.bytes_affected, 12);
        assert_eq!(*trash.receipts.borrow(), vec![test_receipt()]);

        let collision_batch = manifest
            .begin(
                JournalMode::Trash,
                vec![JournalItem {
                    item_id: "item-0".to_owned(),
                    original_path: destination.clone(),
                    kind: ItemKind::File,
                    logical_bytes: 12,
                    state: ItemState::Committed,
                    preparation: Some(test_preparation()),
                    receipt: Some(test_receipt()),
                    error: None,
                    restore_state: RestoreState::NotRequested,
                    restore_error: None,
                }],
            )
            .expect("collision begin");
        fs::write(&destination, b"occupied").expect("collision");
        let collision = restore_manifest(&collision_batch.id, &manifest, &trash).expect("report");
        assert_eq!(collision.failures.len(), 1);
        assert!(collision.failures[0].reason.contains("already exists"));
        assert_eq!(trash.receipts.borrow().len(), 1);
    }

    #[test]
    fn duplicate_filenames_restore_only_the_selected_exact_receipt() {
        let temp = tempdir().expect("tempdir");
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let first = temp.path().join("one/cache.db");
        let second = temp.path().join("two/cache.db");
        let first_batch = manifest
            .begin(
                JournalMode::Trash,
                vec![JournalItem {
                    item_id: "item-0".to_owned(),
                    original_path: first,
                    kind: ItemKind::File,
                    logical_bytes: 1,
                    state: ItemState::Committed,
                    preparation: Some(test_preparation()),
                    receipt: Some(test_receipt_with_id("first-native-id")),
                    error: None,
                    restore_state: RestoreState::NotRequested,
                    restore_error: None,
                }],
            )
            .expect("first batch");
        let second_batch = manifest
            .begin(
                JournalMode::Trash,
                vec![JournalItem {
                    item_id: "item-0".to_owned(),
                    original_path: second,
                    kind: ItemKind::File,
                    logical_bytes: 1,
                    state: ItemState::Committed,
                    preparation: Some(test_preparation()),
                    receipt: Some(test_receipt_with_id("second-native-id")),
                    error: None,
                    restore_state: RestoreState::NotRequested,
                    restore_error: None,
                }],
            )
            .expect("second batch");
        let trash = FakeTrash::default();

        restore_manifest(&second_batch.id, &manifest, &trash).expect("restore second");

        assert_eq!(
            *trash.receipts.borrow(),
            vec![test_receipt_with_id("second-native-id")]
        );
        assert_eq!(
            manifest
                .get(&first_batch.id)
                .expect("get")
                .expect("first")
                .items[0]
                .restore_state,
            RestoreState::NotRequested
        );
    }

    #[test]
    fn restart_recovers_in_flight_receipt_before_exact_restore() {
        let temp = tempdir().expect("tempdir");
        let destination = temp.path().join("recovered");
        let batch_id = {
            let manifest = Manifest::open(temp.path()).expect("manifest");
            let batch = manifest
                .begin(
                    JournalMode::Trash,
                    vec![JournalItem {
                        item_id: "item-0".to_owned(),
                        original_path: destination,
                        kind: ItemKind::File,
                        logical_bytes: 9,
                        state: ItemState::Pending,
                        preparation: None,
                        receipt: None,
                        error: None,
                        restore_state: RestoreState::NotRequested,
                        restore_error: None,
                    }],
                )
                .expect("begin");
            manifest
                .mark_in_flight(&batch.id, "item-0", Some(test_preparation()))
                .expect("in flight");
            batch.id
        };

        let reopened = Manifest::open(temp.path()).expect("reopen after restart");
        let trash = FakeTrash::default();
        let report = restore_manifest(&batch_id, &reopened, &trash).expect("recover and restore");

        assert_eq!(report.succeeded.len(), 1);
        let item = &reopened.get(&batch_id).expect("get").expect("batch").items[0];
        assert_eq!(item.state, ItemState::Committed);
        assert_eq!(item.restore_state, RestoreState::Restored);
        assert_eq!(item.receipt, Some(test_receipt()));
    }

    #[test]
    fn restart_resolves_an_in_flight_trash_that_never_moved() {
        struct UnchangedTrash;
        impl TrashPort for UnchangedTrash {
            fn recover_interrupted_trash(
                &self,
                _preparation: &TrashPreparation,
                _original_path: &Path,
            ) -> Result<TrashRecovery, String> {
                Ok(TrashRecovery::Unchanged)
            }

            fn reconcile_restore(
                &self,
                _receipt: &TrashReceipt,
                _original_path: &Path,
            ) -> Result<RestoreRecovery, String> {
                unreachable!()
            }

            fn restore_exact(
                &self,
                _receipt: &TrashReceipt,
                _original_path: &Path,
            ) -> Result<(), String> {
                unreachable!()
            }
        }

        let temp = tempdir().expect("tempdir");
        let destination = temp.path().join("unchanged");
        fs::write(&destination, b"still here").expect("destination");
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let batch = manifest
            .begin(
                JournalMode::Trash,
                vec![JournalItem {
                    item_id: "item-0".to_owned(),
                    original_path: destination,
                    kind: ItemKind::File,
                    logical_bytes: 10,
                    state: ItemState::InFlight,
                    preparation: Some(test_preparation()),
                    receipt: None,
                    error: None,
                    restore_state: RestoreState::NotRequested,
                    restore_error: None,
                }],
            )
            .expect("batch");

        let report = restore_manifest(&batch.id, &manifest, &UnchangedTrash).expect("reconcile");

        assert!(report.succeeded.is_empty());
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(
            manifest.get(&batch.id).expect("get").expect("batch").items[0].state,
            ItemState::Failed
        );
    }

    #[test]
    fn restart_keeps_an_unrecoverable_in_flight_trash_indeterminate() {
        struct UnknownTrash;
        impl TrashPort for UnknownTrash {
            fn recover_interrupted_trash(
                &self,
                _preparation: &TrashPreparation,
                _original_path: &Path,
            ) -> Result<TrashRecovery, String> {
                Err("native Trash identity is unavailable".to_owned())
            }

            fn reconcile_restore(
                &self,
                _receipt: &TrashReceipt,
                _original_path: &Path,
            ) -> Result<RestoreRecovery, String> {
                unreachable!()
            }

            fn restore_exact(
                &self,
                _receipt: &TrashReceipt,
                _original_path: &Path,
            ) -> Result<(), String> {
                unreachable!()
            }
        }

        let temp = tempdir().expect("tempdir");
        let destination = temp.path().join("unknown-trash");
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let batch = manifest
            .begin(
                JournalMode::Trash,
                vec![JournalItem {
                    item_id: "item-0".to_owned(),
                    original_path: destination,
                    kind: ItemKind::File,
                    logical_bytes: 10,
                    state: ItemState::InFlight,
                    preparation: Some(test_preparation()),
                    receipt: None,
                    error: None,
                    restore_state: RestoreState::NotRequested,
                    restore_error: None,
                }],
            )
            .expect("batch");

        let report = restore_manifest(&batch.id, &manifest, &UnknownTrash).expect("report");

        assert_eq!(report.failures.len(), 1);
        assert!(report.failures[0].reason.contains("indeterminate"));
        assert_eq!(
            manifest.get(&batch.id).expect("get").expect("batch").items[0].state,
            ItemState::Indeterminate
        );
    }

    #[test]
    fn restart_recognizes_a_restore_completed_before_terminal_persistence() {
        struct CompletedRestoreTrash;
        impl TrashPort for CompletedRestoreTrash {
            fn recover_interrupted_trash(
                &self,
                _preparation: &TrashPreparation,
                _original_path: &Path,
            ) -> Result<TrashRecovery, String> {
                unreachable!()
            }

            fn reconcile_restore(
                &self,
                _receipt: &TrashReceipt,
                _original_path: &Path,
            ) -> Result<RestoreRecovery, String> {
                Ok(RestoreRecovery::AtDestination)
            }

            fn restore_exact(
                &self,
                _receipt: &TrashReceipt,
                _original_path: &Path,
            ) -> Result<(), String> {
                panic!("an already completed restore must not run again")
            }
        }

        let temp = tempdir().expect("tempdir");
        let destination = temp.path().join("restored-before-crash");
        fs::write(&destination, b"restored").expect("destination");
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let batch = manifest
            .begin(
                JournalMode::Trash,
                vec![JournalItem {
                    item_id: "item-0".to_owned(),
                    original_path: destination,
                    kind: ItemKind::File,
                    logical_bytes: 8,
                    state: ItemState::Committed,
                    preparation: Some(test_preparation()),
                    receipt: Some(test_receipt()),
                    error: None,
                    restore_state: RestoreState::Pending,
                    restore_error: None,
                }],
            )
            .expect("batch");

        let report = restore_manifest(&batch.id, &manifest, &CompletedRestoreTrash)
            .expect("reconcile completed restore");

        assert_eq!(report.succeeded.len(), 1);
        assert_eq!(report.bytes_affected, 8);
        assert_eq!(
            manifest.get(&batch.id).expect("get").expect("batch").items[0].restore_state,
            RestoreState::Restored
        );
    }

    #[test]
    fn ambiguous_native_restore_error_stays_indeterminate() {
        struct AmbiguousRestoreTrash {
            reconciliations: Cell<usize>,
        }
        impl TrashPort for AmbiguousRestoreTrash {
            fn recover_interrupted_trash(
                &self,
                _preparation: &TrashPreparation,
                _original_path: &Path,
            ) -> Result<TrashRecovery, String> {
                unreachable!()
            }

            fn reconcile_restore(
                &self,
                _receipt: &TrashReceipt,
                _original_path: &Path,
            ) -> Result<RestoreRecovery, String> {
                let call = self.reconciliations.get();
                self.reconciliations.set(call + 1);
                if call == 0 {
                    Ok(RestoreRecovery::InTrash)
                } else {
                    Err("exact object identity cannot be proven".to_owned())
                }
            }

            fn restore_exact(
                &self,
                _receipt: &TrashReceipt,
                _original_path: &Path,
            ) -> Result<(), String> {
                Err("native API returned an error after moving the item".to_owned())
            }
        }

        let temp = tempdir().expect("tempdir");
        let destination = temp.path().join("ambiguous-restore");
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let batch = manifest
            .begin(
                JournalMode::Trash,
                vec![JournalItem {
                    item_id: "item-0".to_owned(),
                    original_path: destination,
                    kind: ItemKind::File,
                    logical_bytes: 8,
                    state: ItemState::Committed,
                    preparation: Some(test_preparation()),
                    receipt: Some(test_receipt()),
                    error: None,
                    restore_state: RestoreState::NotRequested,
                    restore_error: None,
                }],
            )
            .expect("batch");
        let trash = AmbiguousRestoreTrash {
            reconciliations: Cell::new(0),
        };

        let report = restore_manifest(&batch.id, &manifest, &trash).expect("restore report");

        assert_eq!(report.failures.len(), 1);
        assert!(report.failures[0].reason.contains("indeterminate"));
        assert_eq!(
            manifest.get(&batch.id).expect("get").expect("batch").items[0].restore_state,
            RestoreState::Indeterminate
        );
    }

    #[test]
    fn restore_manifest_ignores_originally_failed_items_without_false_issues() {
        let temp = tempdir().expect("tempdir");
        let moved_path = temp.path().join("moved.log");
        let failed_path = temp.path().join("locked.log");
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let batch = manifest
            .begin(
                JournalMode::Trash,
                vec![
                    JournalItem {
                        item_id: "item-0".to_owned(),
                        original_path: moved_path,
                        kind: ItemKind::File,
                        logical_bytes: 256,
                        state: ItemState::Committed,
                        preparation: Some(test_preparation()),
                        receipt: Some(test_receipt()),
                        error: None,
                        restore_state: RestoreState::NotRequested,
                        restore_error: None,
                    },
                    JournalItem {
                        item_id: "item-1".to_owned(),
                        original_path: failed_path,
                        kind: ItemKind::File,
                        logical_bytes: 512,
                        state: ItemState::Failed,
                        preparation: None,
                        receipt: None,
                        error: Some("file is locked by another process".to_owned()),
                        restore_state: RestoreState::NotRequested,
                        restore_error: None,
                    },
                ],
            )
            .expect("begin");
        let trash = FakeTrash::default();

        let report = restore_manifest(&batch.id, &manifest, &trash).expect("restore");

        assert_eq!(report.requested, 1);
        assert_eq!(report.succeeded_count, 1);
        assert_eq!(report.bytes_affected, 256);
        assert_eq!(report.failure_count, 0);
        assert_eq!(report.skipped_count, 0);
        assert!(report.failures.is_empty());
        assert!(report.skipped.is_empty());
        assert_eq!(*trash.receipts.borrow(), vec![test_receipt()]);
    }

    #[test]
    fn manifest_begin_failure_makes_zero_mutations() {
        struct FailingJournal;
        impl Journal for FailingJournal {
            fn begin(
                &self,
                _mode: JournalMode,
                _items: Vec<JournalItem>,
            ) -> Result<BatchRecord, String> {
                Err("disk full".to_owned())
            }
            fn mark_in_flight(
                &self,
                _: &str,
                _: &str,
                _: Option<TrashPreparation>,
            ) -> Result<(), String> {
                unreachable!()
            }
            fn mark_terminal(
                &self,
                _: &str,
                _: &str,
                _: ItemState,
                _: Option<TrashReceipt>,
                _: Option<String>,
            ) -> Result<(), String> {
                unreachable!()
            }
            fn get(&self, _: &str) -> Result<Option<BatchRecord>, String> {
                unreachable!()
            }
            fn mark_restore_pending(&self, _: &str, _: &str) -> Result<(), String> {
                unreachable!()
            }
            fn mark_restore_terminal(
                &self,
                _: &str,
                _: &str,
                _: RestoreState,
                _: Option<String>,
            ) -> Result<(), String> {
                unreachable!()
            }
        }

        let temp = tempdir().expect("tempdir");
        let path = temp.path().join("item");
        fs::write(&path, b"item").expect("item");
        let authority = authorize("scan", &path, ItemKind::File, 4);
        let mut deleter = FakeDeleter::default();
        let error = execute_batch(
            request("scan", &path, DeletionMode::Trash, ItemKind::File),
            &authority,
            &mut deleter,
            &FakeProbe(false),
            &FailingJournal,
            &BackendRules::load(temp.path().to_path_buf()).expect("rules"),
        )
        .expect_err("manifest failure");
        assert!(error.contains("disk full"));
        assert_eq!(deleter.preparations, 0);
        assert!(deleter.mutations.is_empty());
    }

    #[test]
    fn mixed_runtime_outcomes_keep_per_item_terminal_states() {
        struct MixedDeleter {
            fail: PathBuf,
        }
        impl FileDeleter for MixedDeleter {
            fn prepare_trash(
                &mut self,
                _item: &AuthorizedItem,
            ) -> Result<TrashPreparation, String> {
                Ok(test_preparation())
            }
            fn trash(
                &mut self,
                item: &AuthorizedItem,
                _preparation: &TrashPreparation,
            ) -> Result<TrashReceipt, MutationFailure> {
                if item.path == self.fail {
                    Err(MutationFailure::unchanged("native rejection"))
                } else {
                    Ok(test_receipt())
                }
            }
            fn permanent(&mut self, _item: &AuthorizedItem) -> Result<(), MutationFailure> {
                unreachable!()
            }
        }

        let temp = tempdir().expect("tempdir");
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        fs::write(&first, b"first").expect("first");
        fs::write(&second, b"second").expect("second");
        let authority = ScanAuthorization::from_items(
            "scan",
            vec![
                AuthorizedItem {
                    path: first.clone(),
                    kind: ItemKind::File,
                    logical_bytes: 5,
                    identity: read_metadata_identity(&first).expect("first identity"),
                    directory_complete: true,
                    permanent_safe: true,
                },
                AuthorizedItem {
                    path: second.clone(),
                    kind: ItemKind::File,
                    logical_bytes: 6,
                    identity: read_metadata_identity(&second).expect("second identity"),
                    directory_complete: true,
                    permanent_safe: true,
                },
            ],
        );
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let report = execute_batch(
            BatchRequest {
                scan_id: "scan".to_owned(),
                mode: DeletionMode::Trash,
                items: vec![
                    BatchItem {
                        path: first.clone(),
                        kind: ItemKind::File,
                    },
                    BatchItem {
                        path: second.clone(),
                        kind: ItemKind::File,
                    },
                ],
            },
            &authority,
            &mut MixedDeleter {
                fail: second.clone(),
            },
            &FakeProbe(false),
            &manifest,
            &BackendRules::load(temp.path().to_path_buf()).expect("rules"),
        )
        .expect("mixed batch");

        assert_eq!(report.succeeded[0].path, first);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.bytes_affected, 5);
        let record = manifest
            .get(report.manifest_id.as_deref().expect("id"))
            .expect("get")
            .expect("record");
        assert_eq!(record.items[0].state, ItemState::Committed);
        assert_eq!(record.items[1].state, ItemState::Failed);
    }

    #[test]
    fn post_mutation_persistence_failure_is_reported_as_indeterminate() {
        struct FailCommitted<'a> {
            inner: &'a Manifest,
        }
        impl Journal for FailCommitted<'_> {
            fn begin(
                &self,
                mode: JournalMode,
                items: Vec<JournalItem>,
            ) -> Result<BatchRecord, String> {
                self.inner.begin(mode, items)
            }
            fn mark_in_flight(
                &self,
                batch_id: &str,
                item_id: &str,
                preparation: Option<TrashPreparation>,
            ) -> Result<(), String> {
                self.inner.mark_in_flight(batch_id, item_id, preparation)
            }
            fn mark_terminal(
                &self,
                batch_id: &str,
                item_id: &str,
                state: ItemState,
                receipt: Option<TrashReceipt>,
                error: Option<String>,
            ) -> Result<(), String> {
                if state == ItemState::Committed {
                    Err("simulated receipt write failure".to_owned())
                } else {
                    self.inner
                        .mark_terminal(batch_id, item_id, state, receipt, error)
                }
            }
            fn get(&self, batch_id: &str) -> Result<Option<BatchRecord>, String> {
                self.inner.get(batch_id)
            }
            fn mark_restore_pending(&self, batch_id: &str, item_id: &str) -> Result<(), String> {
                self.inner.mark_restore_pending(batch_id, item_id)
            }
            fn mark_restore_terminal(
                &self,
                batch_id: &str,
                item_id: &str,
                state: RestoreState,
                error: Option<String>,
            ) -> Result<(), String> {
                self.inner
                    .mark_restore_terminal(batch_id, item_id, state, error)
            }
        }

        let temp = tempdir().expect("tempdir");
        let path = temp.path().join("item");
        fs::write(&path, b"item").expect("item");
        let authority = authorize("scan", &path, ItemKind::File, 4);
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let mut deleter = FakeDeleter::default();
        let report = execute_batch(
            request("scan", &path, DeletionMode::Trash, ItemKind::File),
            &authority,
            &mut deleter,
            &FakeProbe(false),
            &FailCommitted { inner: &manifest },
            &BackendRules::load(temp.path().to_path_buf()).expect("rules"),
        )
        .expect("honest report");

        assert!(report.succeeded.is_empty());
        assert_eq!(report.failures.len(), 1);
        assert!(report.failures[0].reason.contains("mutation succeeded"));
        let record = manifest
            .get(report.manifest_id.as_deref().expect("id"))
            .expect("get")
            .expect("record");
        assert_eq!(record.items[0].state, ItemState::Indeterminate);
    }

    #[test]
    fn backend_rules_block_verbatim_windows_system_and_cloud_sync_variants() {
        let temp = tempdir().expect("tempdir");
        let rules = BackendRules::load(temp.path().to_path_buf()).expect("rules");

        assert!(windows_system_paths_overlap(
            Path::new(r"\\?\C:\Windows\System32\cmd.exe"),
            Path::new("/Windows"),
        ));
        assert!(rules.is_protected(&temp.path().join("OneDrive - Acme Corp/contract.pdf")));
        assert!(rules.is_protected(
            &temp
                .path()
                .join("Library/Mobile Documents/com~apple~CloudDocs/doc.txt")
        ));
        #[cfg(target_os = "macos")]
        {
            assert!(rules.is_protected(&temp.path().join("documents/secret.pdf")));
            assert!(rules.is_protected(Path::new("/private/etc/hosts")));
        }

        // Expanded protected user-data zones and fixed thumbnail owner policy.
        assert!(rules.is_protected(&temp.path().join("Videos/family.mp4")));
        assert!(rules.is_protected(&temp.path().join(".config/git/config")));
        assert!(rules.is_protected(&temp.path().join(".local/share/Trash/files/a")));
        assert!(rules.is_protected(&temp.path().join("AppData/Roaming/Code/User/settings.json")));
        assert!(rules.is_protected(&temp.path().join(".ssh/id_ed25519")));
        assert!(rules.is_protected(&temp.path().join(".gnupg/private-keys-v1.d/key")));
        assert!(rules.is_protected(&temp.path().join(".aws/credentials")));
        assert!(rules.is_protected(&temp.path().join("Library/Keychains/login.keychain-db")));
        assert!(rules.is_protected(&temp.path().join("Library/QuickLook/QLMarkdown.qlgenerator")));
        assert!(rules
            .matching_category(&temp.path().join("Library/QuickLook/QLMarkdown.qlgenerator"))
            .is_none());
        assert!(rules
            .matching_category(
                &temp
                    .path()
                    .join("AppData/Local/Microsoft/Windows/Explorer/thumbcache_256.db")
            )
            .is_none());
        assert!(rules
            .owner_process_names(&temp.path().join(".cache/thumbnails/normal/thumb.png"))
            .is_empty());
        assert_eq!(
            rules
                .matching_category(&temp.path().join(".cache/thumbnails/normal/thumb.png"))
                .map(|c| c.rating),
            Some(CategoryRating::Safe)
        );
        assert!(!windows_system_paths_overlap(
            Path::new(r"C:\dev\my-project\file.bin"),
            Path::new("/Windows"),
        ));

        // Env-overridden safe cache paths are honored by BackendRules.
        let custom_npm = temp.path().join("custom-npm-cache");
        fs::create_dir_all(&custom_npm).expect("mkdir");
        let runtime = RuntimeClassifierConfig {
            category_absolute_overrides: vec![(
                "npm-cache".to_owned(),
                custom_npm.to_string_lossy().into_owned(),
            )],
            ..RuntimeClassifierConfig::default()
        };
        let rules_with_env =
            BackendRules::load_with_runtime(temp.path().to_path_buf(), &runtime).expect("rules");
        let matched = rules_with_env
            .matching_category(&custom_npm.join("_cacache/blob"))
            .expect("custom npm-cache should match");
        assert_eq!(matched.rating, CategoryRating::Safe);

        // Poisoned overrides pointing at root, $HOME, or protected ancestors must be rejected.
        let poisoned = RuntimeClassifierConfig {
            category_absolute_overrides: vec![
                ("npm-cache".to_owned(), "/".to_owned()),
                (
                    "npm-cache".to_owned(),
                    temp.path().to_string_lossy().into_owned(),
                ),
                (
                    "npm-cache".to_owned(),
                    temp.path()
                        .join("Documents/cache")
                        .to_string_lossy()
                        .into_owned(),
                ),
            ],
            ..RuntimeClassifierConfig::default()
        };
        let poisoned_rules =
            BackendRules::load_with_runtime(temp.path().to_path_buf(), &poisoned).expect("rules");
        assert!(poisoned_rules
            .matching_category(&temp.path().join("Downloads/file.zip"))
            .is_none());

        // App-owned runtime directories passed via with_protected_paths are protected
        // without blocking sibling caches.
        let app_cache = temp
            .path()
            .join("Library/Caches")
            .join(crate::app_identity::APP_IDENTIFIER);
        let rules_with_app = rules.with_protected_paths([app_cache.clone()]);
        assert!(rules_with_app.is_protected(&app_cache.join("scans/active.sqlite")));
        assert!(!rules_with_app.is_protected(&temp.path().join("Library/Caches/pip/wheel.whl")));
    }

    #[test]
    fn backend_rules_reject_filesystem_root_home_and_execute_batch_requires_permanent_safe() {
        let root_err = BackendRules::load(PathBuf::from("/"))
            .expect_err("filesystem root must never be accepted as home");
        assert!(root_err.contains("filesystem root"));

        let temp = tempdir().expect("tempdir");
        let npm_file = temp.path().join(".npm/_cacache/item.bin");
        fs::create_dir_all(npm_file.parent().expect("parent")).expect("mkdir");
        fs::write(&npm_file, b"cache").expect("write");
        let authority = ScanAuthorization::from_items(
            "scan",
            vec![AuthorizedItem {
                path: npm_file.clone(),
                kind: ItemKind::File,
                logical_bytes: 5,
                identity: read_metadata_identity(&npm_file).expect("identity"),
                directory_complete: true,
                permanent_safe: false,
            }],
        );
        let manifest = Manifest::open(temp.path()).expect("manifest");
        let rules = BackendRules::load(temp.path().to_path_buf()).expect("rules");
        let mut deleter = FakeDeleter::default();

        let err = execute_batch(
            request("scan", &npm_file, DeletionMode::Permanent, ItemKind::File),
            &authority,
            &mut deleter,
            &FakeProbe(false),
            &manifest,
            &rules,
        )
        .expect_err("permanent_safe=false must block Permanent deletion");
        assert!(err.contains("permanent deletion is not allowed"));
        assert!(deleter.mutations.is_empty());
    }
}
