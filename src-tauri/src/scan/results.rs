//! Bounded result queries over one completed or cancelled scan store.

use super::authority::{validate_metadata_path, validate_parent_path};
pub use super::classifier::CleanupReviewItem;
use super::classifier::{Classifier, RuntimeClassifierConfig, TriageItem};
use super::hardware::HardwareProfile;
use super::model::{Gap, GapStatus};
use super::store::{
    open_read_only, open_read_only_with_cache, read_meta, RUNTIME_CLASSIFIER_META_KEY,
    STALE_SELECTION_RECEIPT_BYTES_KEY, STALE_SELECTION_RECEIPT_COUNT_KEY,
    STALE_SELECTION_RECEIPT_FOLDERS_KEY, STALE_SELECTION_RECEIPT_VERSION,
    STALE_SELECTION_RECEIPT_VERSION_KEY, SUBTREE_MASK_VALID_KEY,
};
use rusqlite::{params, Connection, Row};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

pub const RESULTS_PAGE_SIZE: u64 = 100;
pub const CLEANUP_REVIEW_BATCH_SIZE: u64 = 100;
pub const MAX_RESULT_TREE_DEPTH: u64 = 16_384;
pub const TREEMAP_VIEW_WIDTH: f64 = 1_000.0;
pub const TREEMAP_VIEW_HEIGHT: f64 = 460.0;
pub const TREEMAP_CELL_GAP: f64 = 2.0;
pub const TREEMAP_FOLDER_HEADER_HEIGHT: f64 = 28.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ResultFilter {
    All,
    Safe,
    Review,
    Large,
    Stale,
}

impl ResultFilter {
    fn predicate(self) -> &'static str {
        match self {
            Self::All => "visible = 1",
            Self::Safe => "visible = 1 AND verdict = 1",
            Self::Review => "visible = 1 AND verdict = 0",
            Self::Large => "visible = 1 AND large = 1",
            Self::Stale => "visible = 1 AND stale = 1",
        }
    }

    fn index_name(self) -> &'static str {
        match self {
            Self::All => "entries_visible_all",
            Self::Safe | Self::Review => "entries_visible_verdict",
            Self::Large => "entries_visible_large",
            Self::Stale => "entries_visible_stale",
        }
    }

    fn subtree_mask_bit(self) -> u8 {
        match self {
            Self::All => super::model::SUBTREE_MASK_HAS_CHILD,
            Self::Safe => super::model::SUBTREE_MASK_SAFE,
            Self::Review => super::model::SUBTREE_MASK_REVIEW,
            Self::Large => super::model::SUBTREE_MASK_LARGE,
            Self::Stale => super::model::SUBTREE_MASK_STALE,
        }
    }

    fn count_meta_key(self) -> &'static str {
        match self {
            Self::All => "result_total",
            Self::Safe => "result_safe",
            Self::Review => "result_review",
            Self::Large => "result_large",
            Self::Stale => "result_stale",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TreemapDetail {
    Low,
    Medium,
    High,
}

impl TreemapDetail {
    fn config(self) -> TreemapConfig {
        match self {
            Self::Low => TreemapConfig {
                max_cells: 80,
                children_per_folder: 14,
                minimum_area: 320.0,
            },
            Self::Medium => TreemapConfig {
                max_cells: 140,
                children_per_folder: 24,
                minimum_area: 130.0,
            },
            Self::High => TreemapConfig {
                max_cells: 220,
                children_per_folder: 40,
                minimum_area: 48.0,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultRow {
    pub path: String,
    pub name: String,
    pub kind: String,
    pub deletion_authorized: bool,
    pub logical_bytes: u64,
    pub estimated_cleanup_bytes: u64,
    pub verdict: String,
    pub large: bool,
    pub stale: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultPage {
    pub rows: Vec<ResultRow>,
    pub page_index: u64,
    pub page_count: u64,
    pub from: u64,
    pub to: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultSelection {
    pub matching_filters: Vec<ResultFilter>,
    pub included_paths: Vec<String>,
    pub excluded_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultSelectionSummary {
    pub selected_count: u64,
    pub estimated_cleanup_bytes: u64,
    pub folder_count: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultSelectionStatus {
    pub path: String,
    pub state: String,
    pub included_by_path: Option<String>,
    pub included_by_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultSelectionView {
    pub summary: ResultSelectionSummary,
    pub statuses: Vec<ResultSelectionStatus>,
}

/// Independent per-path selection status over the tree selection expression.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultTreeSelectionStatus {
    pub path: String,
    /// "selected" | "included" | "mixed" | "unselected"
    pub state: String,
    pub included_by_path: Option<String>,
    pub included_by_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultTreeSelectionView {
    pub summary: ResultSelectionSummary,
    pub statuses: Vec<ResultTreeSelectionStatus>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultTreeQuery {
    pub filter: ResultFilter,
    pub expanded_paths: Vec<String>,
    pub page_index: u64,
    pub selection: ResultSelection,
    pub reveal_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultTreeRow {
    pub path: String,
    pub parent_path: Option<String>,
    pub name: String,
    pub kind: String,
    pub depth: u64,
    pub logical_bytes: u64,
    pub allocated_bytes: Option<u64>,
    pub allocated_known: bool,
    pub modified_time: Option<i64>,
    pub visible: bool,
    pub deletion_authorized: bool,
    pub selectable: bool,
    pub context_only: bool,
    pub selection_state: String,
    pub included_by_path: Option<String>,
    pub included_by_name: Option<String>,
    pub estimated_cleanup_bytes: u64,
    pub verdict: String,
    pub large: bool,
    pub stale: bool,
    pub reason: String,
    pub has_children: bool,
    pub children_complete: bool,
    pub omitted_children_count: Option<u64>,
    pub omitted_children_bytes: Option<u64>,
    pub omission_reason: Option<String>,
    pub directory_complete: bool,
    pub estimated: bool,
    pub unknown_gaps: u64,
    pub notable_files: u64,
    pub directories: u64,
    pub folded_files: u64,
    pub folded_bytes: u64,
    pub percent_of_parent: Option<f64>,
    pub is_symlink: bool,
    pub duplicate_link: bool,
    pub counts_toward_unique: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultTreeReveal {
    pub path: String,
    pub ancestor_paths: Vec<String>,
    pub relative_index: Option<u64>,
    pub visible_index: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultTreeWindow {
    pub root: ResultTreeRow,
    /// Rows are bounded to RESULTS_PAGE_SIZE; root is separate metadata.
    pub rows: Vec<ResultTreeRow>,
    pub filter: ResultFilter,
    pub expanded_paths: Vec<String>,
    pub page_index: u64,
    pub page_count: u64,
    pub from: u64,
    pub to: u64,
    pub total: u64,
    pub reveal: Option<ResultTreeReveal>,
}

/// Immutable per-folder child row. Selection state is fetched separately.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultTreeChildRow {
    pub path: String,
    pub parent_path: Option<String>,
    pub name: String,
    pub kind: String,
    pub depth: u64,
    pub logical_bytes: u64,
    pub allocated_bytes: Option<u64>,
    pub allocated_known: bool,
    pub modified_time: Option<i64>,
    pub visible: bool,
    pub deletion_authorized: bool,
    pub selectable: bool,
    pub context_only: bool,
    pub estimated_cleanup_bytes: u64,
    pub verdict: String,
    pub large: bool,
    pub stale: bool,
    pub reason: String,
    pub has_children: bool,
    pub children_complete: bool,
    pub omitted_children_count: Option<u64>,
    pub omitted_children_bytes: Option<u64>,
    pub omission_reason: Option<String>,
    pub directory_complete: bool,
    pub estimated: bool,
    pub unknown_gaps: u64,
    pub notable_files: u64,
    pub directories: u64,
    pub folded_files: u64,
    pub folded_bytes: u64,
    pub percent_of_parent: Option<f64>,
    pub is_symlink: bool,
    pub duplicate_link: bool,
    pub counts_toward_unique: bool,
}

impl From<ResultTreeRow> for ResultTreeChildRow {
    fn from(row: ResultTreeRow) -> Self {
        Self {
            path: row.path,
            parent_path: row.parent_path,
            name: row.name,
            kind: row.kind,
            depth: row.depth,
            logical_bytes: row.logical_bytes,
            allocated_bytes: row.allocated_bytes,
            allocated_known: row.allocated_known,
            modified_time: row.modified_time,
            visible: row.visible,
            deletion_authorized: row.deletion_authorized,
            selectable: row.selectable,
            context_only: row.context_only,
            estimated_cleanup_bytes: row.estimated_cleanup_bytes,
            verdict: row.verdict,
            large: row.large,
            stale: row.stale,
            reason: row.reason,
            has_children: row.has_children,
            children_complete: row.children_complete,
            omitted_children_count: row.omitted_children_count,
            omitted_children_bytes: row.omitted_children_bytes,
            omission_reason: row.omission_reason,
            directory_complete: row.directory_complete,
            estimated: row.estimated,
            unknown_gaps: row.unknown_gaps,
            notable_files: row.notable_files,
            directories: row.directories,
            folded_files: row.folded_files,
            folded_bytes: row.folded_bytes,
            percent_of_parent: row.percent_of_parent,
            is_symlink: row.is_symlink,
            duplicate_link: row.duplicate_link,
            counts_toward_unique: row.counts_toward_unique,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ResultTreeChildSort {
    #[default]
    BytesDescNameAsc,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultTreeChildrenQuery {
    pub parent_path: String,
    pub filter: ResultFilter,
    pub page_index: u64,
    #[serde(default)]
    pub sort: ResultTreeChildSort,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultTreeChildPage {
    pub parent_path: String,
    /// Metadata row for parent_path itself (root row when parent is the scan root).
    pub parent: ResultTreeChildRow,
    pub rows: Vec<ResultTreeChildRow>,
    pub filter: ResultFilter,
    pub page_index: u64,
    pub page_count: u64,
    pub from: u64,
    pub to: u64,
    /// Number of children of parent_path visible under filter (the logical child count).
    pub total: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultSummary {
    pub total: u64,
    pub safe: u64,
    pub review: u64,
    pub large: u64,
    pub stale: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultReadySnapshot {
    pub scan_id: Option<String>,
    pub summary: ResultSummary,
    pub page: ResultPage,
    pub treemap: HierarchicalTreemapView,
    pub gaps: Vec<Gap>,
    pub gap_total: u64,
    pub unknown_gap_total: u64,
    pub policy_skips: u64,
    pub cancelled: bool,
    pub incomplete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupReviewCategorySummary {
    pub label: String,
    pub is_categorized: bool,
    pub verdict: String,
    pub count: u64,
    pub estimated_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupReviewBatch {
    pub items: Vec<CleanupReviewItem>,
    pub offset: u64,
    pub next_offset: Option<u64>,
    pub total: u64,
    pub requested_paths: u64,
    pub estimated_bytes: u64,
    pub has_review_items: bool,
    pub permanent_allowed: bool,
    pub categories: Vec<CleanupReviewCategorySummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_token: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HierarchicalTreemapCell {
    pub path: String,
    pub parent_path: String,
    pub name: String,
    pub kind: String,
    pub logical_bytes: u64,
    pub depth: u64,
    pub verdict: String,
    pub has_children: bool,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TreemapAncestor {
    pub path: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HierarchicalTreemapView {
    pub root_path: String,
    pub root_name: String,
    pub logical_bytes: u64,
    pub detail: TreemapDetail,
    pub cells: Vec<HierarchicalTreemapCell>,
    pub ancestors: Vec<TreemapAncestor>,
    pub hidden_items: u64,
}

const ENTRY_COLUMNS: &str = "path, parent_path, kind, visible, logical_bytes, cleanup_bytes,
    allocated_bytes, modified_epoch, is_symlink, duplicate_link, counts_toward_unique,
    directory_complete, estimated, notable_files, directories, folded_files, folded_bytes,
    unknown_gaps, verdict, large, stale, deletion_authorized, dir_id, parent_id, name,
    subtree_mask";

#[derive(Debug, Clone)]
struct EntryRecord {
    dir_id: Option<i64>,
    parent_id: Option<i64>,
    name: String,
    subtree_mask: u8,
    path: String,
    parent_path: Option<String>,
    is_dir: bool,
    visible: bool,
    logical_bytes: u64,
    cleanup_bytes: u64,
    allocated_bytes: Option<u64>,
    allocated_known: bool,
    modified_time: Option<i64>,
    is_symlink: bool,
    duplicate_link: bool,
    counts_toward_unique: bool,
    directory_complete: bool,
    estimated: bool,
    verdict_safe: bool,
    large: bool,
    stale: bool,
    deletion_authorized: bool,
    notable_files: u64,
    directories: u64,
    folded_files: u64,
    folded_bytes: u64,
    unknown_gaps: u64,
    has_visible_children: bool,
    selection_selected: bool,
    selection_mixed: bool,
    selection_root: Option<String>,
}

#[derive(Debug)]
struct TreeFrame {
    parent_dir_id: i64,
    parent_path: String,
    parent_logical_bytes: u64,
    depth: u64,
    next_offset: u64,
    children: Vec<EntryRecord>,
    child_index: usize,
    exhausted: bool,
}

impl TreeFrame {
    fn new(parent_dir_id: i64, parent_path: String, parent_logical_bytes: u64, depth: u64) -> Self {
        Self {
            parent_dir_id,
            parent_path,
            parent_logical_bytes,
            depth,
            next_offset: 0,
            children: Vec::new(),
            child_index: 0,
            exhausted: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct TreeOmission {
    children_complete: bool,
    omitted_children_count: Option<u64>,
    omitted_children_bytes: Option<u64>,
    omission_reason: Option<&'static str>,
}

#[derive(Debug)]
struct TreeProjection {
    rows: Vec<ResultTreeRow>,
    total: u64,
    reveal_index: Option<u64>,
}

#[derive(Debug)]
struct TreeRowContext {
    parent_path: Option<String>,
    depth: u64,
    context_only: bool,
    selection_state: String,
    included_by_path: Option<String>,
    has_children: bool,
    parent_logical_bytes: Option<u64>,
}

struct RawEntryRecord {
    path: Option<String>,
    parent_path: Option<String>,
    kind: i64,
    visible: i64,
    logical_bytes: i64,
    cleanup_bytes: i64,
    allocated_bytes: Option<i64>,
    modified_time: Option<i64>,
    is_symlink: i64,
    duplicate_link: i64,
    counts_toward_unique: i64,
    directory_complete: i64,
    estimated: i64,
    notable_files: i64,
    directories: i64,
    folded_files: i64,
    folded_bytes: i64,
    unknown_gaps: i64,
    verdict: i64,
    large: i64,
    stale: i64,
    deletion_authorized: i64,
    dir_id: Option<i64>,
    parent_id: Option<i64>,
    name: String,
    subtree_mask: i64,
}

#[derive(Debug, Clone, Copy)]
struct TreemapConfig {
    max_cells: u64,
    children_per_folder: u64,
    minimum_area: f64,
}

#[derive(Debug, Clone)]
struct Candidate {
    path: String,
    name: String,
    kind: CandidateKind,
    logical_bytes: u64,
    verdict: String,
    directory: Option<EntryRecord>,
    source_items: u64,
    has_children: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CandidateKind {
    Dir,
    File,
    Aggregate,
}

struct CandidateSet {
    positive: Vec<Candidate>,
    positive_count: u64,
    positive_bytes: u64,
    positive_source_items: u64,
    zero_size_items: u64,
}

#[derive(Debug, Clone)]
struct LayoutItem {
    path: String,
    size: u64,
    area: f64,
}

struct LayoutRect {
    path: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[derive(Debug, Clone, Copy)]
struct Bounds {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

fn add_hidden_items(hidden_items: &mut u64, value: u64) -> Result<(), String> {
    *hidden_items = hidden_items
        .checked_add(value)
        .ok_or_else(|| "treemap hidden-item count overflow".to_owned())?;
    Ok(())
}

fn hidden_candidate_items(source_items: u64) -> Result<u64, String> {
    source_items
        .checked_sub(1)
        .ok_or_else(|| "treemap candidate source-item count is invalid".to_owned())
}

#[derive(Clone)]
struct SharedStoreMetadata {
    classifier: Arc<Classifier>,
    root_path: String,
    cancelled: bool,
    subtree_mask_valid: bool,
    policy_skips: u64,
    gap_count: u64,
    gap_overflow: u64,
    root_unknown_gaps: u64,
}

impl SharedStoreMetadata {
    fn load(connection: &Connection) -> Result<Self, String> {
        let status = meta_text(connection, "status")?;
        let complete = meta_bool(connection, "complete")?;
        let cancelled = meta_bool(connection, "cancelled")?;
        let expected_complete = status == "complete";
        let expected_cancelled = status == "cancelled";
        if (!expected_complete && !expected_cancelled) || complete != expected_complete {
            return Err("scan store is not a queryable terminal result".to_owned());
        }
        if cancelled != expected_cancelled {
            return Err("scan store cancellation metadata is inconsistent".to_owned());
        }

        let root_path = meta_text(connection, "target")?;
        let home_path = meta_text(connection, "home_path")?;
        validate_metadata_path(&root_path, "target")?;
        if !home_path.is_empty() {
            validate_metadata_path(&home_path, "home_path")?;
        }
        let platform = meta_text(connection, "platform")?;
        if !matches!(platform.as_str(), "darwin" | "linux" | "win32") {
            return Err(format!("scan store has unsupported platform '{platform}'"));
        }
        let now_epoch_secs = meta_i64(connection, "now_epoch_secs")?;
        let now_epoch_secs = u64::try_from(now_epoch_secs)
            .map_err(|_| "scan store has a negative now_epoch_secs".to_owned())?;
        let stale_secs = meta_u64(connection, "stale_secs")?;
        let large_bytes = meta_u64(connection, "large_bytes")?;
        let policy_skips = meta_u64(connection, "policy_skips")?;
        let gap_count = meta_u64(connection, "gap_count")?;
        let gap_overflow = meta_u64(connection, "gap_overflow")?;
        let root_unknown_gaps = meta_u64(connection, "root_unknown_gaps")?;
        let subtree_mask_valid = meta_bool(connection, SUBTREE_MASK_VALID_KEY).unwrap_or(false);
        let runtime_classifier =
            match optional_meta_text(connection, RUNTIME_CLASSIFIER_META_KEY)? {
                Some(encoded) => serde_json::from_str::<RuntimeClassifierConfig>(&encoded)
                    .map_err(|error| {
                        format!("scan store runtime classifier metadata is invalid: {error}")
                    })?,
                None => RuntimeClassifierConfig::default(),
            };

        Ok(Self {
            classifier: Arc::new(Classifier::with_runtime_config(
                home_path,
                platform,
                now_epoch_secs,
                stale_secs,
                large_bytes,
                &runtime_classifier,
            )),
            root_path,
            cancelled,
            subtree_mask_valid,
            policy_skips,
            gap_count,
            gap_overflow,
            root_unknown_gaps,
        })
    }
}

/// Bounded read-only SQLite connection pool sharing parsed metadata and one
/// compiled [`Classifier`] across UI IPC queries for a single scan store.
pub struct ScanResultStorePool {
    store_path: PathBuf,
    max_idle: usize,
    max_open: usize,
    read_cache_kib: u64,
    state: Mutex<ResultStorePoolState>,
    available: Condvar,
}

struct ResultStorePoolState {
    closed: bool,
    open_count: usize,
    metadata: Option<Arc<SharedStoreMetadata>>,
    idle: Vec<ScanResultStore>,
}

/// Checked-out read-only result store that returns to its pool on drop.
pub struct PooledResultStore {
    pool: Arc<ScanResultStorePool>,
    store: Option<ScanResultStore>,
}

impl Deref for PooledResultStore {
    type Target = ScanResultStore;

    fn deref(&self) -> &Self::Target {
        self.store.as_ref().expect("pooled result store is present")
    }
}

impl Drop for PooledResultStore {
    fn drop(&mut self) {
        if let Some(store) = self.store.take() {
            self.pool.checkin(store);
        }
    }
}

impl ScanResultStorePool {
    pub fn new(store_path: PathBuf) -> Arc<Self> {
        let profile = HardwareProfile::detect_host();
        Self::with_limits(store_path, profile.read_pool_size, profile.read_cache_kib)
    }

    pub fn with_limits(store_path: PathBuf, max_idle: usize, read_cache_kib: u64) -> Arc<Self> {
        let clamped_idle = max_idle.clamp(1, 4);
        let max_open = clamped_idle.clamp(4, 8);
        Arc::new(Self {
            store_path,
            max_idle: clamped_idle,
            max_open,
            read_cache_kib,
            state: Mutex::new(ResultStorePoolState {
                closed: false,
                open_count: 0,
                metadata: None,
                idle: Vec::new(),
            }),
            available: Condvar::new(),
        })
    }

    /// Borrow a warm read-only store handle, opening a new SQLite connection
    /// only when all pooled handles are busy and total open connections are
    /// below `max_open`.
    pub fn checkout(self: &Arc<Self>) -> Result<PooledResultStore, String> {
        let cached_meta = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            loop {
                if guard.closed {
                    return Err("scan result store pool is closed".to_owned());
                }
                if let Some(store) = guard.idle.pop() {
                    return Ok(PooledResultStore {
                        pool: Arc::clone(self),
                        store: Some(store),
                    });
                }
                if guard.open_count < self.max_open {
                    guard.open_count += 1;
                    break guard.metadata.clone();
                }
                guard = self
                    .available
                    .wait(guard)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        };

        let open_result = (|| -> Result<ScanResultStore, String> {
            let connection = open_read_only_with_cache(&self.store_path, self.read_cache_kib)?;
            let metadata = match cached_meta {
                Some(metadata) => metadata,
                None => {
                    let loaded = Arc::new(SharedStoreMetadata::load(&connection)?);
                    let mut guard = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if guard.closed {
                        return Err("scan result store pool is closed".to_owned());
                    }
                    if let Some(existing) = guard.metadata.clone() {
                        existing
                    } else {
                        guard.metadata = Some(Arc::clone(&loaded));
                        loaded
                    }
                }
            };
            Ok(ScanResultStore::from_shared(connection, metadata))
        })();

        match open_result {
            Ok(store) => Ok(PooledResultStore {
                pool: Arc::clone(self),
                store: Some(store),
            }),
            Err(error) => {
                self.release_slot();
                Err(error)
            }
        }
    }

    /// Release all idle SQLite file handles so the store file can be safely
    /// replaced or removed (critical on Windows where open handles block unlink).
    pub fn close(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.closed = true;
        let dropped = guard.idle.len();
        guard.idle.clear();
        guard.open_count = guard.open_count.saturating_sub(dropped);
        guard.metadata = None;
        self.available.notify_all();
    }

    fn release_slot(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.open_count = guard.open_count.saturating_sub(1);
        self.available.notify_one();
    }

    fn checkin(&self, store: ScanResultStore) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !guard.closed && guard.idle.len() < self.max_idle {
            guard.idle.push(store);
        } else {
            drop(store);
            guard.open_count = guard.open_count.saturating_sub(1);
        }
        self.available.notify_one();
    }
}

/// A read-only view of one scan store. It owns no scan-sized collection.
pub struct ScanResultStore {
    connection: Connection,
    classifier: Arc<Classifier>,
    root_path: String,
    cancelled: bool,
    subtree_mask_valid: bool,
    policy_skips: u64,
    gap_count: u64,
    gap_overflow: u64,
    root_unknown_gaps: u64,
}

impl ScanResultStore {
    pub fn open(path: &Path) -> Result<Self, String> {
        let connection = open_read_only(path)?;
        let metadata = Arc::new(SharedStoreMetadata::load(&connection)?);
        Ok(Self::from_shared(connection, metadata))
    }

    fn from_shared(connection: Connection, metadata: Arc<SharedStoreMetadata>) -> Self {
        Self {
            connection,
            classifier: Arc::clone(&metadata.classifier),
            root_path: metadata.root_path.clone(),
            cancelled: metadata.cancelled,
            subtree_mask_valid: metadata.subtree_mask_valid,
            policy_skips: metadata.policy_skips,
            gap_count: metadata.gap_count,
            gap_overflow: metadata.gap_overflow,
            root_unknown_gaps: metadata.root_unknown_gaps,
        }
    }

    pub fn initial(&self, scan_id: &str) -> Result<ResultReadySnapshot, String> {
        let summary = self.summary()?;
        let page = self.page(ResultFilter::All, 0)?;
        let treemap = self.treemap(&self.root_path, TreemapDetail::Medium)?;
        let gaps = self.gaps()?;
        let unknown_gap_total = self.unknown_gap_total()?;
        Ok(ResultReadySnapshot {
            scan_id: (!self.cancelled).then(|| scan_id.to_owned()),
            summary,
            page,
            treemap,
            gaps,
            gap_total: unknown_gap_total,
            unknown_gap_total,
            policy_skips: self.policy_skips,
            cancelled: self.cancelled,
            incomplete: self.cancelled,
        })
    }

    pub fn page(&self, filter: ResultFilter, requested_page: i64) -> Result<ResultPage, String> {
        let total = self.count_filter(filter)?;
        let page_count = total.div_ceil(RESULTS_PAGE_SIZE).max(1);
        let last_page = page_count.saturating_sub(1);
        let page_index = requested_page.clamp(0, i64::try_from(last_page).unwrap_or(i64::MAX));
        let page_index = u64::try_from(page_index).map_err(|_| "invalid page index".to_owned())?;
        let offset = page_index
            .checked_mul(RESULTS_PAGE_SIZE)
            .ok_or_else(|| "result page offset is too large".to_owned())?;
        let offset_sql = sql_i64(offset, "result page offset")?;
        let sql = format!(
            "SELECT {ENTRY_COLUMNS} FROM entries INDEXED BY {} WHERE {}\n             ORDER BY logical_bytes DESC, path ASC LIMIT 100 OFFSET ?1",
            filter.index_name(),
            filter.predicate(),
        );
        let mut statement = self
            .connection
            .prepare(&sql)
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map(params![offset_sql], raw_entry_from_row)
            .map_err(|error| error.to_string())?;
        let mut result_rows = Vec::new();
        for row in rows {
            let record = decode_entry(row.map_err(|error| error.to_string())?, &self.root_path)?;
            result_rows.push(self.to_result_row(&record)?);
        }
        let from = if total == 0 {
            0
        } else {
            offset
                .checked_add(1)
                .ok_or_else(|| "result page start overflow".to_owned())?
        };
        let row_count = u64::try_from(result_rows.len())
            .map_err(|_| "result page row count exceeds u64".to_owned())?;
        let to = offset
            .checked_add(row_count)
            .ok_or_else(|| "result page end overflow".to_owned())?;
        Ok(ResultPage {
            rows: result_rows,
            page_index,
            page_count,
            from,
            to,
            total,
        })
    }

    pub fn receipt(&self, path: &str) -> Result<Option<TriageItem>, String> {
        let sql = format!(
            "SELECT {ENTRY_COLUMNS} FROM entries\n             WHERE path = ?1 AND visible = 1 LIMIT 1"
        );
        let raw = self
            .connection
            .query_row(&sql, params![path], raw_entry_from_row)
            .optional()
            .map_err(|error| error.to_string())?;
        raw.map(|raw| {
            let record = decode_entry(raw, &self.root_path)?;
            self.to_triage_item(&record)
        })
        .transpose()
    }

    pub fn review(&self, paths: &[String]) -> Result<Vec<CleanupReviewItem>, String> {
        let batch = self.review_chunk(paths, 0)?;
        if batch.total > CLEANUP_REVIEW_BATCH_SIZE {
            return Err(format!(
                "Cleanup review has {} items after normalization; request batches of at most {}.",
                batch.total, CLEANUP_REVIEW_BATCH_SIZE
            ));
        }
        Ok(batch.items)
    }

    pub fn review_chunk(
        &self,
        paths: &[String],
        requested_offset: i64,
    ) -> Result<CleanupReviewBatch, String> {
        if requested_offset < 0 {
            return Err("Cleanup review offset must be a non-negative integer.".to_owned());
        }
        let requested_paths = requested_path_count(paths)?;
        let requested_offset = u64::try_from(requested_offset)
            .map_err(|_| "Cleanup review offset must be a non-negative integer.".to_owned())?;
        with_selected_paths(&self.connection, paths, |connection| {
            let summary = summarize_normalized_review_groups(
                connection,
                &self.classifier,
                self.subtree_mask_valid,
            )?;
            let total = summary.total;
            let estimated_bytes = summary.estimated_bytes;
            let offset = requested_offset.min(total);
            let offset_sql = sql_i64(offset, "cleanup review offset")?;
            let sql = format!(
                "{}\n             SELECT {ENTRY_COLUMNS} FROM normalized\n             ORDER BY cleanup_bytes DESC, path ASC LIMIT {} OFFSET ?1",
                review_normalized_cte(),
                CLEANUP_REVIEW_BATCH_SIZE
            );
            let mut statement = connection
                .prepare(&sql)
                .map_err(|error| error.to_string())?;
            let rows = statement
                .query_map(params![offset_sql], raw_entry_from_row)
                .map_err(|error| error.to_string())?;
            let mut items = Vec::new();
            for row in rows {
                let record =
                    decode_entry(row.map_err(|error| error.to_string())?, &self.root_path)?;
                items.push(self.to_cleanup_review_item(&record)?);
            }
            let item_count = u64::try_from(items.len())
                .map_err(|_| "cleanup review item count exceeds u64".to_owned())?;
            let next = offset
                .checked_add(item_count)
                .ok_or_else(|| "cleanup review offset overflow".to_owned())?;
            Ok(CleanupReviewBatch {
                items,
                offset,
                next_offset: (next < total).then_some(next),
                total,
                requested_paths,
                estimated_bytes,
                has_review_items: summary.has_review_items,
                permanent_allowed: summary.permanent_allowed,
                categories: summary.categories,
                review_token: None,
            })
        })
    }

    pub fn selection_view(
        &self,
        selection: &ResultSelection,
        paths: &[String],
    ) -> Result<ResultSelectionView, String> {
        validate_selection_inputs(selection, paths)?;
        if selection_is_empty(selection) {
            return Ok(ResultSelectionView {
                summary: empty_selection_summary(),
                statuses: unselected_selection_statuses(paths),
            });
        }
        let index_hint = selection_index_hint(&self.connection, selection)?;
        self.with_selection_status_sets(selection, || {
            let summary = self.selection_summary_scoped(selection, index_hint)?;
            let filters = selection.matching_filters.as_slice();
            let mut statuses = Vec::with_capacity(paths.len());
            for path in paths {
                let Some(record) = self.entry(path)? else {
                    statuses.push(ResultSelectionStatus {
                        path: path.clone(),
                        state: "unselected".to_owned(),
                        included_by_path: None,
                        included_by_name: None,
                    });
                    continue;
                };
                if !record.visible {
                    statuses.push(ResultSelectionStatus {
                        path: path.clone(),
                        state: "unselected".to_owned(),
                        included_by_path: None,
                        included_by_name: None,
                    });
                    continue;
                }
                let root = if summary.folder_count == 0 {
                    None
                } else {
                    self.selection_root_scoped(path, filters)?
                };
                if let Some(included_by_path) = root {
                    validate_metadata_path(&included_by_path, "included selection parent")?;
                    let included_by_name = path_name(&included_by_path);
                    statuses.push(ResultSelectionStatus {
                        path: path.clone(),
                        state: "included".to_owned(),
                        included_by_path: Some(included_by_path),
                        included_by_name: Some(included_by_name),
                    });
                } else if self.selection_selected_scoped(path, filters)? {
                    statuses.push(ResultSelectionStatus {
                        path: path.clone(),
                        state: "selected".to_owned(),
                        included_by_path: None,
                        included_by_name: None,
                    });
                } else {
                    statuses.push(ResultSelectionStatus {
                        path: path.clone(),
                        state: "unselected".to_owned(),
                        included_by_path: None,
                        included_by_name: None,
                    });
                }
            }
            Ok(ResultSelectionView { summary, statuses })
        })
    }

    pub fn review_selection_chunk(
        &self,
        selection: &ResultSelection,
        requested_offset: i64,
    ) -> Result<CleanupReviewBatch, String> {
        if requested_offset < 0 {
            return Err("Cleanup review offset must be a non-negative integer.".to_owned());
        }
        let requested_paths = u64::try_from(selection.included_paths.len())
            .map_err(|_| "requested path count exceeds u64".to_owned())?;
        let requested_offset = u64::try_from(requested_offset)
            .map_err(|_| "Cleanup review offset must be a non-negative integer.".to_owned())?;
        if selection_is_empty(selection) {
            validate_selection_inputs(selection, &[])?;
            return Ok(CleanupReviewBatch {
                items: Vec::new(),
                offset: 0,
                next_offset: None,
                total: 0,
                requested_paths,
                estimated_bytes: 0,
                has_review_items: false,
                permanent_allowed: false,
                categories: Vec::new(),
                review_token: None,
            });
        }
        let index_hint = selection_index_hint(&self.connection, selection)?;
        self.with_selection_status_sets(selection, || {
            let summary = self.selection_summary_scoped(selection, index_hint)?;
            let total = summary.selected_count;
            let estimated_bytes = summary.estimated_cleanup_bytes;
            if total == 0 {
                return Ok(CleanupReviewBatch {
                    items: Vec::new(),
                    offset: 0,
                    next_offset: None,
                    total: 0,
                    requested_paths,
                    estimated_bytes: 0,
                    has_review_items: false,
                    permanent_allowed: false,
                    categories: Vec::new(),
                    review_token: None,
                });
            }
            let offset = requested_offset.min(total);
            let (has_review_items, permanent_allowed, categories, records) =
                if summary.folder_count == 0 {
                    // No directory is selected, so no selected item can be an
                    // ancestor of another: skip ancestor normalization completely.
                    let review_summary =
                        self.selection_candidates_review_summary(selection, index_hint)?;
                    let page_records = self.selection_candidates_page(
                        selection,
                        index_hint,
                        CLEANUP_REVIEW_BATCH_SIZE,
                        offset,
                    )?;
                    (
                        review_summary.has_review_items,
                        review_summary.permanent_allowed,
                        review_summary.categories,
                        page_records,
                    )
                } else {
                    self.with_materialized_review_roots(selection, index_hint, || {
                        let review_summary = summarize_review_table_groups(
                            &self.connection,
                            "temp.review_normalized_roots",
                            &self.classifier,
                            self.subtree_mask_valid,
                        )?;
                        let page_records =
                            self.read_materialized_review_page(CLEANUP_REVIEW_BATCH_SIZE, offset)?;
                        Ok((
                            review_summary.has_review_items,
                            review_summary.permanent_allowed,
                            review_summary.categories,
                            page_records,
                        ))
                    })?
                };
            let mut items = Vec::with_capacity(records.len());
            for record in records {
                items.push(self.to_cleanup_review_item(&record)?);
            }
            let item_count = u64::try_from(items.len())
                .map_err(|_| "cleanup review item count exceeds u64".to_owned())?;
            let next = offset
                .checked_add(item_count)
                .ok_or_else(|| "cleanup review offset overflow".to_owned())?;
            Ok(CleanupReviewBatch {
                items,
                offset,
                next_offset: (next < total).then_some(next),
                total,
                requested_paths,
                estimated_bytes,
                has_review_items,
                permanent_allowed,
                categories,
                review_token: None,
            })
        })
    }

    /// Normalize and sort a cleanup selection once, then stream bounded chunks
    /// via keyset pagination so multi-batch execution stays O(N) instead of
    /// re-normalizing and re-sorting every 100 items.
    pub fn for_each_selection_review_batch(
        &self,
        selection: &ResultSelection,
        mut on_batch: impl FnMut(CleanupReviewBatch) -> Result<bool, String>,
    ) -> Result<(), String> {
        let requested_paths = u64::try_from(selection.included_paths.len())
            .map_err(|_| "requested path count exceeds u64".to_owned())?;
        if selection_is_empty(selection) {
            validate_selection_inputs(selection, &[])?;
            let _ = on_batch(CleanupReviewBatch {
                items: Vec::new(),
                offset: 0,
                next_offset: None,
                total: 0,
                requested_paths,
                estimated_bytes: 0,
                has_review_items: false,
                permanent_allowed: false,
                categories: Vec::new(),
                review_token: None,
            })?;
            return Ok(());
        }
        let index_hint = selection_index_hint(&self.connection, selection)?;
        self.with_selection_status_sets(selection, || {
            let summary = self.selection_summary_scoped(selection, index_hint)?;
            let total = summary.selected_count;
            let estimated_bytes = summary.estimated_cleanup_bytes;
            if total == 0 {
                let _ = on_batch(CleanupReviewBatch {
                    items: Vec::new(),
                    offset: 0,
                    next_offset: None,
                    total: 0,
                    requested_paths,
                    estimated_bytes: 0,
                    has_review_items: false,
                    permanent_allowed: false,
                    categories: Vec::new(),
                    review_token: None,
                })?;
                return Ok(());
            }
            self.with_ordered_review_roots(selection, index_hint, summary.folder_count == 0, || {
                let subtree_valid = i64::from(self.subtree_mask_valid);
                let has_review_items = self
                    .connection
                    .query_row(
                        "SELECT EXISTS(
                             SELECT 1 FROM temp.review_ordered
                              WHERE verdict = 0
                                 OR (?1 != 0 AND kind = 0 AND (subtree_mask & 2) != 0)
                              LIMIT 1
                         )",
                        params![subtree_valid],
                        |row| row.get::<_, i64>(0),
                    )
                    .map(|value| value != 0)
                    .map_err(|error| error.to_string())?;
                let permanent_allowed = if has_review_items {
                    false
                } else {
                    self.connection
                        .query_row(
                            "SELECT EXISTS(
                                 SELECT 1 FROM temp.review_ordered
                                  WHERE permanent_safe = 0
                                  LIMIT 1
                             )",
                            [],
                            |row| row.get::<_, i64>(0),
                        )
                        .map(|value| value == 0)
                        .map_err(|error| error.to_string())?
                };
                let mut offset = 0_u64;
                loop {
                    let start_seq = sql_i64(offset, "ordered review offset")?;
                    let end_seq = sql_i64(
                        offset.saturating_add(CLEANUP_REVIEW_BATCH_SIZE),
                        "ordered review batch end",
                    )?;
                    let sql = format!(
                        "SELECT {SELECTED_ENTRY_COLUMNS}
                           FROM temp.review_ordered ordered
                           JOIN entries ON entries.id = ordered.entry_id
                          WHERE ordered.seq > ?1 AND ordered.seq <= ?2
                          ORDER BY ordered.seq ASC"
                    );
                    let mut statement = self
                        .connection
                        .prepare_cached(&sql)
                        .map_err(|error| error.to_string())?;
                    let rows = statement
                        .query_map(params![start_seq, end_seq], raw_entry_from_row)
                        .map_err(|error| error.to_string())?;
                    let mut items = Vec::new();
                    for row in rows {
                        let record =
                            decode_entry(row.map_err(|error| error.to_string())?, &self.root_path)?;
                        items.push(self.to_cleanup_review_item(&record)?);
                    }
                    let item_count = u64::try_from(items.len())
                        .map_err(|_| "cleanup review item count exceeds u64".to_owned())?;
                    let next = offset
                        .checked_add(item_count)
                        .ok_or_else(|| "cleanup review offset overflow".to_owned())?;
                    let next_offset = (next < total).then_some(next);
                    let should_continue = on_batch(CleanupReviewBatch {
                        items,
                        offset,
                        next_offset,
                        total,
                        requested_paths,
                        estimated_bytes,
                        has_review_items,
                        permanent_allowed,
                        categories: Vec::new(),
                        review_token: None,
                    })?;
                    if !should_continue || next_offset.is_none() {
                        break;
                    }
                    offset = next;
                }
                Ok(())
            })
        })
    }

    fn review_candidate_source_sql(
        &self,
        selection: &ResultSelection,
        index_hint: Option<&str>,
    ) -> String {
        let filters = selection.matching_filters.as_slice();
        let has_includes = !selection.included_paths.is_empty();
        let predicate = selection_conditions_sql(filters, "entries");
        let hint = index_hint
            .or(match filters {
                [ResultFilter::Safe | ResultFilter::Review] => Some("entries_visible_verdict"),
                [ResultFilter::Large] => Some("entries_visible_large"),
                [ResultFilter::Stale] => Some("entries_visible_stale"),
                _ => None,
            })
            .map(|name| format!(" INDEXED BY {name}"))
            .unwrap_or_default();

        match (predicate, has_includes) {
            (Some(predicate), false) => format!(
                "SELECT entries.id AS entry_id, entries.cleanup_bytes, entries.path, entries.verdict,
                        entries.permanent_safe, entries.category_index, entries.subtree_mask,
                        entries.kind, entries.dir_id, entries.parent_id
                   FROM entries{hint}
                  WHERE entries.visible = 1
                    AND entries.deletion_authorized = 1
                    AND ({predicate})
                    AND NOT EXISTS (
                        SELECT 1 FROM temp.result_tree_excluded excluded
                         WHERE excluded.path = entries.path
                    )"
            ),
            (Some(predicate), true) => format!(
                "SELECT entries.id AS entry_id, entries.cleanup_bytes, entries.path, entries.verdict,
                        entries.permanent_safe, entries.category_index, entries.subtree_mask,
                        entries.kind, entries.dir_id, entries.parent_id
                   FROM temp.result_tree_included included
                  CROSS JOIN entries ON entries.path = included.path
                  WHERE entries.visible = 1
                    AND entries.deletion_authorized = 1
                 UNION
                 SELECT entries.id AS entry_id, entries.cleanup_bytes, entries.path, entries.verdict,
                        entries.permanent_safe, entries.category_index, entries.subtree_mask,
                        entries.kind, entries.dir_id, entries.parent_id
                   FROM entries{hint}
                  WHERE entries.visible = 1
                    AND entries.deletion_authorized = 1
                    AND ({predicate})
                    AND NOT EXISTS (
                        SELECT 1 FROM temp.result_tree_excluded excluded
                         WHERE excluded.path = entries.path
                    )"
            ),
            (None, _) => "SELECT entries.id AS entry_id, entries.cleanup_bytes, entries.path, entries.verdict,
                        entries.permanent_safe, entries.category_index, entries.subtree_mask,
                        entries.kind, entries.dir_id, entries.parent_id
                   FROM temp.result_tree_included included
                  CROSS JOIN entries ON entries.path = included.path
                  WHERE entries.visible = 1
                    AND entries.deletion_authorized = 1"
                .to_owned(),
        }
    }

    fn selection_candidates_review_summary(
        &self,
        selection: &ResultSelection,
        index_hint: Option<&str>,
    ) -> Result<ReviewGroupSummary, String> {
        let source = self.review_candidate_source_sql(selection, index_hint);
        let sql = format!(
            "SELECT c.category_index,
                    c.verdict,
                    COUNT(*),
                    TOTAL(c.cleanup_bytes),
                    MIN(c.permanent_safe),
                    0
               FROM ({source}) c
              GROUP BY c.category_index, c.verdict"
        );
        query_review_group_summary(&self.connection, &sql, &self.classifier, false)
    }

    fn selection_candidates_page(
        &self,
        selection: &ResultSelection,
        index_hint: Option<&str>,
        limit: u64,
        offset: u64,
    ) -> Result<Vec<EntryRecord>, String> {
        let source = self.review_candidate_source_sql(selection, index_hint);
        let sql = format!(
            "SELECT {SELECTED_ENTRY_COLUMNS}
               FROM (
                   SELECT entry_id, cleanup_bytes, path
                     FROM ({source})
                    ORDER BY cleanup_bytes DESC, path ASC
                    LIMIT ?1 OFFSET ?2
               ) page
               JOIN entries ON entries.id = page.entry_id
              ORDER BY page.cleanup_bytes DESC, page.path ASC"
        );
        let mut statement = self
            .connection
            .prepare(&sql)
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map(
                params![
                    sql_i64(limit, "cleanup review limit")?,
                    sql_i64(offset, "cleanup review offset")?
                ],
                raw_entry_from_row,
            )
            .map_err(|error| error.to_string())?;
        let mut records = Vec::new();
        for row in rows {
            records.push(decode_entry(
                row.map_err(|error| error.to_string())?,
                &self.root_path,
            )?);
        }
        Ok(records)
    }

    fn populate_materialized_review_roots(
        &self,
        selection: &ResultSelection,
        index_hint: Option<&str>,
    ) -> Result<(), String> {
        let filters = selection.matching_filters.as_slice();
        if !filters.is_empty()
            && filters
                .iter()
                .all(|filter| matches!(filter, ResultFilter::All | ResultFilter::Review))
        {
            // Dense selection: top-down walk stops at every selected root.
            let has_includes = !selection.included_paths.is_empty();
            let selected_expr = |alias: &str| -> String {
                let included = format!(
                    "EXISTS (SELECT 1 FROM temp.result_tree_included included
                              WHERE included.path = {alias}.path)"
                );
                match selection_conditions_sql(filters, alias) {
                    Some(predicate) if has_includes => format!(
                        "({alias}.visible = 1
                          AND {alias}.deletion_authorized = 1
                          AND ({included} OR (({predicate}) AND NOT EXISTS (
                              SELECT 1 FROM temp.result_tree_excluded excluded
                               WHERE excluded.path = {alias}.path
                          ))))"
                    ),
                    Some(predicate) => format!(
                        "({alias}.visible = 1
                          AND {alias}.deletion_authorized = 1
                          AND ({predicate})
                          AND NOT EXISTS (
                              SELECT 1 FROM temp.result_tree_excluded excluded
                               WHERE excluded.path = {alias}.path
                          ))"
                    ),
                    None => included,
                }
            };
            let sql = format!(
                "WITH RECURSIVE walk(
                     entry_id, dir_id, cleanup_bytes, path, verdict, permanent_safe,
                     category_index, kind, subtree_mask, selected
                 ) AS (
                     SELECT entries.id, entries.dir_id, entries.cleanup_bytes, entries.path,
                            entries.verdict, entries.permanent_safe, entries.category_index,
                            entries.kind, entries.subtree_mask, {}
                       FROM entries
                      WHERE entries.parent_id IS NULL
                     UNION ALL
                     SELECT e.id, e.dir_id, e.cleanup_bytes, e.path, e.verdict,
                            e.permanent_safe, e.category_index, e.kind, e.subtree_mask, {}
                       FROM walk w
                      CROSS JOIN entries e ON e.parent_id = w.dir_id
                      WHERE w.selected = 0 AND w.dir_id IS NOT NULL
                 )
                 INSERT INTO temp.review_normalized_roots(
                     entry_id, cleanup_bytes, path, verdict, permanent_safe,
                     category_index, kind, subtree_mask
                 )
                 SELECT entry_id, cleanup_bytes, path, verdict, permanent_safe,
                        category_index, kind, subtree_mask
                   FROM walk
                  WHERE selected = 1",
                selected_expr("entries"),
                selected_expr("e")
            );
            self.connection
                .execute(&sql, [])
                .map_err(|error| error.to_string())?;
            return Ok(());
        }

        // Sparse or mixed folder selection: materialize only selected directory
        // IDs, then filter candidates by walking integer parent_id links.
        let source = self.review_candidate_source_sql(selection, index_hint);
        self.connection
            .execute_batch(
                "DROP TABLE IF EXISTS temp.review_selected_dirs;
                 CREATE TEMP TABLE review_selected_dirs (
                   dir_id INTEGER PRIMARY KEY
                 ) WITHOUT ROWID;",
            )
            .map_err(|error| error.to_string())?;
        let populate_res = (|| {
            let dir_sql = format!(
                "INSERT OR IGNORE INTO temp.review_selected_dirs(dir_id)
                 SELECT c.dir_id FROM ({source}) c
                  WHERE c.kind = 0 AND c.dir_id IS NOT NULL"
            );
            self.connection
                .execute(&dir_sql, [])
                .map_err(|error| error.to_string())?;
            let roots_sql = format!(
                "INSERT OR IGNORE INTO temp.review_normalized_roots(
                     entry_id, cleanup_bytes, path, verdict, permanent_safe,
                     category_index, kind, subtree_mask
                 )
                 SELECT c.entry_id, c.cleanup_bytes, c.path, c.verdict, c.permanent_safe,
                        c.category_index, c.kind, c.subtree_mask
                   FROM ({source}) c
                  WHERE NOT EXISTS (
                      WITH RECURSIVE anc(pid, depth) AS (
                          SELECT c.parent_id, 0
                          UNION ALL
                          SELECT p.parent_id, anc.depth + 1
                            FROM anc
                            JOIN entries p ON p.dir_id = anc.pid
                           WHERE anc.pid IS NOT NULL
                             AND anc.depth < 1024
                             AND NOT EXISTS (
                                 SELECT 1 FROM temp.review_selected_dirs sd
                                  WHERE sd.dir_id = anc.pid
                             )
                      )
                      SELECT 1
                        FROM anc
                        JOIN temp.review_selected_dirs sd ON sd.dir_id = anc.pid
                       LIMIT 1
                  )"
            );
            self.connection
                .execute(&roots_sql, [])
                .map_err(|error| error.to_string())?;
            Ok(())
        })();
        let drop_res = self
            .connection
            .execute_batch("DROP TABLE IF EXISTS temp.review_selected_dirs;")
            .map_err(|error| error.to_string());
        match (populate_res, drop_res) {
            (Ok(()), Ok(())) => Ok(()),
            (Ok(()), Err(error)) => Err(error),
            (Err(error), _) => Err(error),
        }
    }

    fn with_materialized_review_roots<T>(
        &self,
        selection: &ResultSelection,
        index_hint: Option<&str>,
        action: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        self.connection
            .execute_batch(
                "DROP TABLE IF EXISTS temp.review_normalized_roots;
                 CREATE TEMP TABLE review_normalized_roots (
                   entry_id INTEGER PRIMARY KEY,
                   cleanup_bytes INTEGER NOT NULL,
                   path TEXT NOT NULL,
                   verdict INTEGER NOT NULL,
                   permanent_safe INTEGER NOT NULL,
                   category_index INTEGER,
                   kind INTEGER NOT NULL,
                   subtree_mask INTEGER NOT NULL
                 ) WITHOUT ROWID;",
            )
            .map_err(|error| error.to_string())?;
        let result = self
            .populate_materialized_review_roots(selection, index_hint)
            .and_then(|()| action());
        let cleanup = self
            .connection
            .execute_batch("DROP TABLE IF EXISTS temp.review_normalized_roots;")
            .map_err(|error| error.to_string());
        match (result, cleanup) {
            (Ok(value), Ok(())) => Ok(value),
            (Ok(_), Err(error)) => Err(error),
            (Err(error), _) => Err(error),
        }
    }

    fn read_materialized_review_page(
        &self,
        limit: u64,
        offset: u64,
    ) -> Result<Vec<EntryRecord>, String> {
        let sql = format!(
            "SELECT {SELECTED_ENTRY_COLUMNS}
               FROM (
                   SELECT entry_id, cleanup_bytes, path
                     FROM temp.review_normalized_roots
                    ORDER BY cleanup_bytes DESC, path ASC
                    LIMIT ?1 OFFSET ?2
               ) page
               JOIN entries ON entries.id = page.entry_id
              ORDER BY page.cleanup_bytes DESC, page.path ASC"
        );
        let mut statement = self
            .connection
            .prepare(&sql)
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map(
                params![
                    sql_i64(limit, "cleanup review limit")?,
                    sql_i64(offset, "cleanup review offset")?
                ],
                raw_entry_from_row,
            )
            .map_err(|error| error.to_string())?;
        let mut records = Vec::new();
        for row in rows {
            records.push(decode_entry(
                row.map_err(|error| error.to_string())?,
                &self.root_path,
            )?);
        }
        Ok(records)
    }

    fn with_ordered_review_roots<T>(
        &self,
        selection: &ResultSelection,
        index_hint: Option<&str>,
        no_folders_selected: bool,
        action: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        self.connection
            .execute_batch(
                "DROP TABLE IF EXISTS temp.review_ordered;
                 CREATE TEMP TABLE review_ordered (
                   seq INTEGER PRIMARY KEY AUTOINCREMENT,
                   entry_id INTEGER NOT NULL,
                   verdict INTEGER NOT NULL,
                   permanent_safe INTEGER NOT NULL,
                   kind INTEGER NOT NULL,
                   subtree_mask INTEGER NOT NULL
                 );",
            )
            .map_err(|error| error.to_string())?;
        let populate = if no_folders_selected {
            let source = self.review_candidate_source_sql(selection, index_hint);
            let sql = format!(
                "INSERT INTO temp.review_ordered(entry_id, verdict, permanent_safe, kind, subtree_mask)
                 SELECT entry_id, verdict, permanent_safe, kind, subtree_mask
                   FROM ({source})
                  ORDER BY cleanup_bytes DESC, path ASC"
            );
            self.connection
                .execute(&sql, [])
                .map(|_| ())
                .map_err(|error| error.to_string())
        } else {
            self.with_materialized_review_roots(selection, index_hint, || {
                self.connection
                    .execute(
                        "INSERT INTO temp.review_ordered(entry_id, verdict, permanent_safe, kind, subtree_mask)
                         SELECT entry_id, verdict, permanent_safe, kind, subtree_mask
                           FROM temp.review_normalized_roots
                          ORDER BY cleanup_bytes DESC, path ASC",
                        [],
                    )
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            })
        };
        let result = populate.and_then(|()| action());
        let cleanup = self
            .connection
            .execute_batch("DROP TABLE IF EXISTS temp.review_ordered;")
            .map_err(|error| error.to_string());
        match (result, cleanup) {
            (Ok(value), Ok(())) => Ok(value),
            (Ok(_), Err(error)) => Err(error),
            (Err(error), _) => Err(error),
        }
    }

    pub fn treemap(
        &self,
        requested_root_path: &str,
        detail: TreemapDetail,
    ) -> Result<HierarchicalTreemapView, String> {
        let requested = self.entry(requested_root_path)?;
        let root = match requested {
            Some(record) if record.is_dir => record,
            _ => self
                .entry(&self.root_path)?
                .filter(|record| record.is_dir)
                .ok_or_else(|| "scan store root directory is missing".to_owned())?,
        };
        let config = detail.config();
        let mut cells = Vec::new();
        let mut hidden_items = 0_u64;
        self.layout_directory(
            &root,
            Bounds {
                x: 0.0,
                y: 0.0,
                width: TREEMAP_VIEW_WIDTH,
                height: TREEMAP_VIEW_HEIGHT,
            },
            1,
            config,
            &mut cells,
            &mut hidden_items,
        )?;
        Ok(HierarchicalTreemapView {
            root_path: root.path.clone(),
            root_name: path_name(&root.path),
            logical_bytes: root.logical_bytes,
            detail,
            cells,
            ancestors: self.ancestors(&root)?,
            hidden_items,
        })
    }

    pub fn tree_window(&self, query: &ResultTreeQuery) -> Result<ResultTreeWindow, String> {
        let mut expanded_paths = HashSet::with_capacity(query.expanded_paths.len());
        for path in &query.expanded_paths {
            let record = self.validate_tree_path(path, true)?;
            if record.path != self.root_path {
                expanded_paths.insert(record.path);
            }
        }
        let mut normalized_expanded_paths = expanded_paths.iter().cloned().collect::<Vec<_>>();
        normalized_expanded_paths.sort();
        let reveal_path = query
            .reveal_path
            .as_deref()
            .map(|path| {
                self.validate_tree_path(path, false)
                    .map(|record| record.path)
            })
            .transpose()?;

        self.with_tree_filter(query.filter, |store| {
            store.with_tree_selection(&query.selection, |store| {
                store.tree_window_inner(
                    query.filter,
                    &expanded_paths,
                    normalized_expanded_paths,
                    query.page_index,
                    reveal_path.as_deref(),
                )
            })
        })
    }

    /// Immutable, bounded children of one folder under one filter. Selection
    /// state is not part of this query; call `tree_selection_view` separately.
    pub fn tree_children(
        &self,
        query: &ResultTreeChildrenQuery,
    ) -> Result<ResultTreeChildPage, String> {
        let parent = self.validate_tree_path(&query.parent_path, true)?;
        let parent_depth = u64::try_from(self.tree_ancestors(&parent.path)?.len())
            .map_err(|_| "result tree depth exceeds u64".to_owned())?;
        self.tree_children_inner(query, &parent, parent_depth)
    }

    /// Authoritative per-path selection status over the tree selection
    /// expression. This is the status source for rows returned by
    /// `tree_children`, which carries no selection fields.
    pub fn tree_selection_view(
        &self,
        selection: &ResultSelection,
        paths: &[String],
    ) -> Result<ResultTreeSelectionView, String> {
        for path in paths {
            validate_metadata_path(path, "tree selection path")?;
        }
        if selection_is_empty(selection) {
            validate_selection_inputs(selection, &[])?;
            return Ok(ResultTreeSelectionView {
                summary: empty_selection_summary(),
                statuses: paths
                    .iter()
                    .map(|path| ResultTreeSelectionStatus {
                        path: path.clone(),
                        state: "unselected".to_owned(),
                        included_by_path: None,
                        included_by_name: None,
                    })
                    .collect(),
            });
        }
        let filters = selection.matching_filters.as_slice();
        let index_hint = if filters.len() == 1 && selection.included_paths.is_empty() {
            selection_index_hint(&self.connection, selection)?
        } else {
            None
        };
        self.with_selection_status_sets(selection, || {
            let summary = self.selection_summary_scoped(selection, index_hint)?;
            let mut fully_selected = Vec::new();
            let mut statuses = Vec::with_capacity(paths.len());
            for path in paths {
                statuses.push(self.tree_selection_status_scoped(
                    path,
                    filters,
                    index_hint,
                    &mut fully_selected,
                )?);
            }
            Ok(ResultTreeSelectionView { summary, statuses })
        })
    }

    /// Status-only selection query. It evaluates each requested path against
    /// the selection expression without materializing the global selected set,
    /// so a path window stays cheap while a matching filter selects millions.
    /// The caller keeps the global `tree_selection_view` summary for the
    /// selection identity and uses this query for later path windows.
    pub fn tree_selection_statuses(
        &self,
        selection: &ResultSelection,
        paths: &[String],
    ) -> Result<Vec<ResultTreeSelectionStatus>, String> {
        for path in paths {
            validate_metadata_path(path, "tree selection path")?;
        }
        if selection_is_empty(selection) {
            validate_selection_inputs(selection, &[])?;
            return Ok(paths
                .iter()
                .map(|path| tree_selection_status_row(path, "unselected", None))
                .collect());
        }
        let filters = selection.matching_filters.as_slice();
        let index_hint = if filters.len() == 1 && selection.included_paths.is_empty() {
            selection_index_hint(&self.connection, selection)?
        } else {
            None
        };
        self.with_selection_status_sets(selection, || {
            let mut fully_selected = Vec::new();
            let mut statuses = Vec::with_capacity(paths.len());
            for path in paths {
                statuses.push(self.tree_selection_status_scoped(
                    path,
                    filters,
                    index_hint,
                    &mut fully_selected,
                )?);
            }
            Ok(statuses)
        })
    }

    /// Materializes the explicit include and exclude sets for scoped selection
    /// evaluation. The global selected set is never built here.
    fn with_selection_status_sets<T>(
        &self,
        selection: &ResultSelection,
        action: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        with_selection_expression(&self.connection, selection, &[], |_| {
            self.connection
                .execute_batch(
                    "DROP TABLE IF EXISTS temp.result_tree_included;
                     DROP TABLE IF EXISTS temp.result_tree_excluded;
                     CREATE TEMP TABLE result_tree_included (
                       path TEXT PRIMARY KEY
                     ) WITHOUT ROWID;
                     CREATE TEMP TABLE result_tree_excluded (
                       path TEXT PRIMARY KEY
                     ) WITHOUT ROWID;",
                )
                .map_err(|error| error.to_string())?;
            let populate = (|| {
                self.connection
                    .execute(
                        "WITH RECURSIVE included(path, dir_id) AS (
                             SELECT entries.path, entries.dir_id
                               FROM temp.selection_includes requested
                              CROSS JOIN entries ON requested.path = entries.path
                              WHERE entries.visible = 1
                                AND entries.deletion_authorized = 1
                             UNION
                             SELECT child.path, child.dir_id
                               FROM included parent
                              CROSS JOIN entries child ON child.parent_id = parent.dir_id
                              WHERE parent.dir_id IS NOT NULL
                                AND child.visible = 1
                                AND child.deletion_authorized = 1
                         )
                         INSERT OR IGNORE INTO temp.result_tree_included(path)
                         SELECT path FROM included",
                        [],
                    )
                    .map_err(|error| error.to_string())?;
                self.connection
                    .execute(
                        "WITH RECURSIVE excluded(path, dir_id) AS (
                             SELECT entries.path, entries.dir_id
                               FROM temp.selection_excludes requested
                              CROSS JOIN entries ON requested.path = entries.path
                              WHERE entries.visible = 1
                             UNION
                             SELECT child.path, child.dir_id
                               FROM excluded parent
                              CROSS JOIN entries child ON child.parent_id = parent.dir_id
                              WHERE parent.dir_id IS NOT NULL
                                AND child.visible = 1
                         )
                         INSERT OR IGNORE INTO temp.result_tree_excluded(path)
                         SELECT path FROM excluded",
                        [],
                    )
                    .map_err(|error| error.to_string())?;
                Ok::<(), String>(())
            })();
            let result = match populate {
                Ok(()) => action(),
                Err(error) => Err(error),
            };
            let cleanup = self
                .connection
                .execute_batch(
                    "DROP TABLE IF EXISTS temp.result_tree_included;
                     DROP TABLE IF EXISTS temp.result_tree_excluded;",
                )
                .map_err(|error| error.to_string());
            match (result, cleanup) {
                (Ok(value), Ok(())) => Ok(value),
                (Ok(_), Err(error)) => {
                    Err(format!("failed to clear tree selection status: {error}"))
                }
                (Err(error), Ok(())) => Err(error),
                (Err(error), Err(cleanup_error)) => Err(format!(
                    "{error}; failed to clear tree selection status: {cleanup_error}"
                )),
            }
        })
    }

    /// Normalized summary without materializing every selected entry. Each
    /// candidate checks its ancestors with an early-stopping recursive walk,
    /// so a dense filter normally stops one level up and a sparse filter never
    /// builds an ancestor-pair table.
    /// Normalized summary for a dense selection. The walk descends the tree
    /// and stops at the first selected entry on each branch, so the selected
    /// count is the number of normalized roots. The selected expression is
    /// evaluated per visited node, which makes the cost track the skipped
    /// (non-selected) branches rather than the match count.
    fn selection_summary_top_down(
        &self,
        selection: &ResultSelection,
        filters: &[ResultFilter],
    ) -> Result<ResultSelectionSummary, String> {
        let has_includes = !selection.included_paths.is_empty();
        let selected_expr = |alias: &str| -> String {
            let included = format!(
                "EXISTS (SELECT 1 FROM temp.result_tree_included included
                          WHERE included.path = {alias}.path)"
            );
            match selection_conditions_sql(filters, alias) {
                Some(predicate) if has_includes => format!(
                    "({alias}.visible = 1
                      AND {alias}.deletion_authorized = 1
                      AND ({included} OR (({predicate}) AND NOT EXISTS (
                          SELECT 1 FROM temp.result_tree_excluded excluded
                           WHERE excluded.path = {alias}.path
                      ))))"
                ),
                Some(predicate) => format!(
                    "({alias}.visible = 1
                      AND {alias}.deletion_authorized = 1
                      AND ({predicate})
                      AND NOT EXISTS (
                          SELECT 1 FROM temp.result_tree_excluded excluded
                           WHERE excluded.path = {alias}.path
                      ))"
                ),
                None => included,
            }
        };
        let sql = format!(
            "WITH RECURSIVE walk(dir_id, cleanup_bytes, kind, selected) AS (
                 SELECT entries.dir_id,
                        entries.cleanup_bytes,
                        entries.kind,
                        {}
                   FROM entries
                  WHERE entries.parent_id IS NULL
                 UNION ALL
                 SELECT e.dir_id, e.cleanup_bytes, e.kind, {}
                   FROM walk w
                  CROSS JOIN entries e ON e.parent_id = w.dir_id
                  WHERE w.selected = 0 AND w.dir_id IS NOT NULL
             )
             SELECT COUNT(*),
                    TOTAL(cleanup_bytes),
                    COALESCE(SUM(CASE WHEN kind = 0 THEN 1 ELSE 0 END), 0)
               FROM walk
              WHERE selected = 1",
            selected_expr("entries"),
            selected_expr("e")
        );
        let (selected_count, estimated_cleanup_bytes, folder_count): (i64, f64, i64) = self
            .connection
            .query_row(&sql, [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(|error| error.to_string())?;
        Ok(ResultSelectionSummary {
            selected_count: nonnegative_i64(selected_count, "selection count")?,
            estimated_cleanup_bytes: nonnegative_sql_total_bytes(
                estimated_cleanup_bytes,
                "selection cleanup estimate",
            )?,
            folder_count: nonnegative_i64(folder_count, "selection folder count")?,
        })
    }

    fn selection_summary_scoped(
        &self,
        selection: &ResultSelection,
        index_hint: Option<&str>,
    ) -> Result<ResultSelectionSummary, String> {
        let filters = selection.matching_filters.as_slice();
        if let Some(summary) = self.canonical_stale_selection_receipt(selection)? {
            return Ok(summary);
        }
        if !filters.is_empty()
            && filters
                .iter()
                .all(|filter| matches!(filter, ResultFilter::All | ResultFilter::Review))
        {
            return self.selection_summary_top_down(selection, filters);
        }
        let has_includes = !selection.included_paths.is_empty();
        let hint = index_hint
            .map(|name| format!(" INDEXED BY {name}"))
            .unwrap_or_default();
        // Candidates stream from the narrowest source. Explicit includes use
        // the materialized include set; a filter uses its path index and
        // excludes included rows so the union stays disjoint.
        let filter_candidates = |predicate: String| {
            format!(
                "SELECT s.path
                   FROM entries s{hint}
                  WHERE s.visible = 1
                    AND s.deletion_authorized = 1
                    AND ({predicate})"
            )
        };
        let conditions = selection_conditions_sql(filters, "s");
        let candidates = match (has_includes, conditions.as_deref()) {
            (true, Some(predicate)) => format!(
                "SELECT s.path FROM temp.result_tree_included s
                 UNION ALL
                 SELECT s.path
                   FROM ({}) s
                  WHERE NOT EXISTS (
                      SELECT 1 FROM temp.result_tree_included included
                       WHERE included.path = s.path
                  )
                    AND NOT EXISTS (
                        SELECT 1 FROM temp.result_tree_excluded excluded
                         WHERE excluded.path = s.path
                    )",
                filter_candidates(predicate.to_owned())
            ),
            (true, None) => "SELECT s.path FROM temp.result_tree_included s".to_owned(),
            (false, Some(predicate)) => format!(
                "{} AND NOT EXISTS (
                     SELECT 1 FROM temp.result_tree_excluded excluded
                      WHERE excluded.path = s.path
                 )",
                filter_candidates(predicate.to_owned())
            ),
            (false, None) => "SELECT s.path FROM temp.result_tree_included s".to_owned(),
        };
        let ancestor_conditions = selection_conditions_sql(filters, "ae");
        let ancestor = match (has_includes, ancestor_conditions.as_deref()) {
            (true, Some(predicate)) => format!(
                "ae.visible = 1
                 AND ae.deletion_authorized = 1
                 AND (
                     EXISTS (SELECT 1 FROM temp.result_tree_included included
                              WHERE included.path = ae.path)
                     OR (
                         ({predicate}) AND NOT EXISTS (
                             SELECT 1 FROM temp.result_tree_excluded excluded
                              WHERE excluded.path = ae.path
                         )
                     )
                 )"
            ),
            (true, None) => "EXISTS (SELECT 1 FROM temp.result_tree_included included
                                      WHERE included.path = a.ancestor_path)"
                .to_owned(),
            (false, Some(predicate)) => format!(
                "ae.visible = 1
                 AND ae.deletion_authorized = 1
                 AND ({predicate})
                 AND NOT EXISTS (
                     SELECT 1 FROM temp.result_tree_excluded excluded
                      WHERE excluded.path = ae.path
                 )"
            ),
            (false, None) => "0 = 1".to_owned(),
        };
        // Only a selected directory can cover another selected entry. When no
        // candidate is a directory, the normalized set is the candidate set and
        // the ancestor walk is unnecessary. One aggregate serves both answers.
        let candidate_totals = |this: &Self| {
            this.connection
                .query_row(
                    &format!(
                        "SELECT COUNT(*),
                                TOTAL(entries.cleanup_bytes),
                                COALESCE(SUM(CASE WHEN entries.kind = 0 THEN 1 ELSE 0 END), 0)
                           FROM ({candidates}) s
                          CROSS JOIN entries ON entries.path = s.path"
                    ),
                    [],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, f64>(1)?,
                            row.get::<_, i64>(2)?,
                        ))
                    },
                )
                .map_err(|error| error.to_string())
        };
        let (selected_count, estimated_cleanup_bytes, folder_count) = candidate_totals(self)?;
        if folder_count == 0 {
            return Ok(ResultSelectionSummary {
                selected_count: nonnegative_i64(selected_count, "selection count")?,
                estimated_cleanup_bytes: nonnegative_sql_total_bytes(
                    estimated_cleanup_bytes,
                    "selection cleanup estimate",
                )?,
                folder_count: nonnegative_i64(folder_count, "selection folder count")?,
            });
        }
        let sql = format!(
            "SELECT COUNT(*),
                    TOTAL(entries.cleanup_bytes),
                    COALESCE(SUM(CASE WHEN entries.kind = 0 THEN 1 ELSE 0 END), 0)
               FROM ({candidates}) s
              CROSS JOIN entries ON entries.path = s.path
              WHERE NOT EXISTS (
                  WITH RECURSIVE ancestors(ancestor_path) AS (
                      SELECT entries.parent_path
                        FROM entries
                       WHERE entries.path = s.path
                      UNION
                      SELECT entries.parent_path
                        FROM ancestors
                        JOIN entries ON entries.path = ancestors.ancestor_path
                       WHERE entries.parent_path IS NOT NULL
                  )
                  SELECT 1
                    FROM ancestors a
                   CROSS JOIN entries ae ON ae.path = a.ancestor_path
                   WHERE {ancestor}
                   LIMIT 1
              )"
        );
        let (selected_count, estimated_cleanup_bytes, folder_count): (i64, f64, i64) = self
            .connection
            .query_row(&sql, [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(|error| error.to_string())?;
        Ok(ResultSelectionSummary {
            selected_count: nonnegative_i64(selected_count, "selection count")?,
            estimated_cleanup_bytes: nonnegative_sql_total_bytes(
                estimated_cleanup_bytes,
                "selection cleanup estimate",
            )?,
            folder_count: nonnegative_i64(folder_count, "selection folder count")?,
        })
    }

    fn canonical_stale_selection_receipt(
        &self,
        selection: &ResultSelection,
    ) -> Result<Option<ResultSelectionSummary>, String> {
        if selection.matching_filters.as_slice() != [ResultFilter::Stale]
            || !selection.included_paths.is_empty()
            || !selection.excluded_paths.is_empty()
        {
            return Ok(None);
        }
        let Some(version) =
            optional_meta_u64(&self.connection, STALE_SELECTION_RECEIPT_VERSION_KEY)
        else {
            return Ok(None);
        };
        if version != STALE_SELECTION_RECEIPT_VERSION {
            return Ok(None);
        }
        let Some(selected_count) =
            optional_meta_u64(&self.connection, STALE_SELECTION_RECEIPT_COUNT_KEY)
        else {
            return Ok(None);
        };
        let Some(estimated_cleanup_bytes) =
            optional_meta_u64(&self.connection, STALE_SELECTION_RECEIPT_BYTES_KEY)
        else {
            return Ok(None);
        };
        let Some(folder_count) =
            optional_meta_u64(&self.connection, STALE_SELECTION_RECEIPT_FOLDERS_KEY)
        else {
            return Ok(None);
        };
        // The current classifier cannot mark directories stale because stored
        // directories have no modified time. If that invariant changes, fall
        // back to normalized ancestor evaluation instead of trusting a raw
        // candidate aggregate.
        if folder_count != 0 || estimated_cleanup_bytes > i64::MAX as u64 {
            return Ok(None);
        }
        Ok(Some(ResultSelectionSummary {
            selected_count,
            estimated_cleanup_bytes,
            folder_count,
        }))
    }

    /// Ancestor chain and parent-relative index for one path under one filter.
    /// The caller computes `visible_index` from its own projection.
    pub fn tree_reveal(
        &self,
        path: &str,
        filter: ResultFilter,
    ) -> Result<ResultTreeReveal, String> {
        let target = self.validate_tree_path(path, false)?;
        if filter == ResultFilter::All {
            return self.tree_reveal_inner(&target, filter);
        }
        self.tree_reveal_scoped_inner(&target, filter)
    }

    fn tree_children_inner(
        &self,
        query: &ResultTreeChildrenQuery,
        parent: &EntryRecord,
        parent_depth: u64,
    ) -> Result<ResultTreeChildPage, String> {
        let order = match query.sort {
            ResultTreeChildSort::BytesDescNameAsc => "entries.logical_bytes DESC, entries.name ASC",
        };
        let total = self.tree_children_count(parent, query.filter)?;
        let page_count = total.div_ceil(RESULTS_PAGE_SIZE).max(1);
        let page_index = query.page_index.min(page_count.saturating_sub(1));
        let offset = page_index
            .checked_mul(RESULTS_PAGE_SIZE)
            .ok_or_else(|| "result tree child page offset is too large".to_owned())?;
        let records = self.tree_children_rows(parent, query.filter, order, offset)?;
        let mut rows = Vec::with_capacity(records.len());
        let child_depth = parent_depth
            .checked_add(1)
            .ok_or_else(|| "result tree depth overflow".to_owned())?;
        if child_depth > MAX_RESULT_TREE_DEPTH {
            return Err(format!(
                "result tree exceeds the maximum depth of {MAX_RESULT_TREE_DEPTH}"
            ));
        }
        for record in &records {
            let context_only = query.filter != ResultFilter::All
                && !self.tree_filter_matches(record, query.filter);
            rows.push(self.to_tree_child_row(
                record,
                TreeRowContext {
                    parent_path: Some(parent.path.clone()),
                    depth: child_depth,
                    context_only,
                    selection_state: "unselected".to_owned(),
                    included_by_path: None,
                    has_children: record.has_visible_children,
                    parent_logical_bytes: Some(parent.logical_bytes),
                },
            )?);
        }
        let parent_row = self.tree_child_parent_row(parent, query.filter, parent_depth)?;
        let row_count = u64::try_from(rows.len())
            .map_err(|_| "result tree child row count exceeds u64".to_owned())?;
        let from = if total == 0 {
            0
        } else {
            offset
                .checked_add(1)
                .ok_or_else(|| "result tree child page start overflow".to_owned())?
        };
        let to = offset
            .checked_add(row_count)
            .ok_or_else(|| "result tree child page end overflow".to_owned())?;
        Ok(ResultTreeChildPage {
            parent_path: parent.path.clone(),
            parent: parent_row,
            rows,
            filter: query.filter,
            page_index,
            page_count,
            from,
            to,
            total,
        })
    }

    fn tree_children_count(
        &self,
        parent: &EntryRecord,
        filter: ResultFilter,
    ) -> Result<u64, String> {
        let Some(parent_dir_id) = parent.dir_id else {
            return Ok(0);
        };
        let sql = if filter == ResultFilter::All {
            "SELECT COUNT(*) FROM entries WHERE entries.parent_id = ?1".to_owned()
        } else if self.subtree_mask_valid {
            let predicate = filter_predicate_sql(filter, "entries");
            let bit = filter.subtree_mask_bit();
            format!(
                "SELECT COUNT(*) FROM entries
                  WHERE entries.parent_id = ?1
                    AND ({predicate} OR (entries.subtree_mask & {bit}) != 0)"
            )
        } else {
            let predicate = filter_predicate_sql(filter, "entries");
            let below = descendant_match_exists_sql(filter, "entries.path");
            format!(
                "SELECT COUNT(*) FROM entries
                  WHERE entries.parent_id = ?1
                    AND ({predicate} OR {below})"
            )
        };
        let count: i64 = self
            .connection
            .query_row(&sql, params![parent_dir_id], |row| row.get(0))
            .map_err(|error| error.to_string())?;
        nonnegative_i64(count, "result tree child count")
    }

    fn tree_children_rows(
        &self,
        parent: &EntryRecord,
        filter: ResultFilter,
        order: &str,
        offset: u64,
    ) -> Result<Vec<EntryRecord>, String> {
        let Some(parent_dir_id) = parent.dir_id else {
            return Ok(Vec::new());
        };
        let offset = sql_i64(offset, "result tree child offset")?;
        let sql = if filter == ResultFilter::All {
            let has_child_expr = if self.subtree_mask_valid {
                format!(
                    "(entries.subtree_mask & {}) != 0",
                    filter.subtree_mask_bit()
                )
            } else {
                "EXISTS (SELECT 1 FROM entries child WHERE child.parent_id = entries.dir_id)"
                    .to_owned()
            };
            format!(
                "SELECT {ENTRY_COLUMNS},
                        {has_child_expr} AS has_tree_children
                   FROM entries
                  WHERE entries.parent_id = ?1
                  ORDER BY {order}
                  LIMIT ?2 OFFSET ?3"
            )
        } else if self.subtree_mask_valid {
            let predicate = filter_predicate_sql(filter, "entries");
            let bit = filter.subtree_mask_bit();
            format!(
                "SELECT {ENTRY_COLUMNS},
                        (entries.subtree_mask & {bit}) != 0 AS has_tree_children
                   FROM entries
                  WHERE entries.parent_id = ?1
                    AND ({predicate} OR (entries.subtree_mask & {bit}) != 0)
                  ORDER BY {order}
                  LIMIT ?2 OFFSET ?3"
            )
        } else {
            let predicate = filter_predicate_sql(filter, "entries");
            let below = descendant_match_exists_sql(filter, "entries.path");
            format!(
                "SELECT {ENTRY_COLUMNS},
                        {below} AS has_tree_children
                   FROM entries
                  WHERE entries.parent_id = ?1
                    AND ({predicate} OR {below})
                  ORDER BY {order}
                  LIMIT ?2 OFFSET ?3"
            )
        };
        let mut statement = self
            .connection
            .prepare(&sql)
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map(
                params![
                    parent_dir_id,
                    sql_i64(RESULTS_PAGE_SIZE, "result tree page size")?,
                    offset
                ],
                raw_entry_with_children_from_row,
            )
            .map_err(|error| error.to_string())?;
        let mut records = Vec::new();
        for row in rows {
            let (raw, has_children) = row.map_err(|error| error.to_string())?;
            let mut record = decode_entry_with_parent(raw, &self.root_path, Some(&parent.path))?;
            record.has_visible_children = decode_bool(has_children, "tree child flag")?;
            records.push(record);
        }
        Ok(records)
    }

    fn tree_child_parent_row(
        &self,
        parent: &EntryRecord,
        filter: ResultFilter,
        parent_depth: u64,
    ) -> Result<ResultTreeChildRow, String> {
        let mut record = parent.clone();
        record.has_visible_children = self.tree_has_filtered_children(parent, filter)?;
        let parent_logical_bytes = match parent.parent_path.as_deref() {
            Some(grandparent) => Some(
                self.entry(grandparent)?
                    .ok_or_else(|| format!("result tree ancestor is missing: {grandparent}"))?
                    .logical_bytes,
            ),
            None => None,
        };
        let context_only = parent.path == self.root_path
            || (filter != ResultFilter::All && !self.tree_filter_matches(parent, filter));
        self.to_tree_child_row(
            &record,
            TreeRowContext {
                parent_path: parent.parent_path.clone(),
                depth: parent_depth,
                context_only,
                selection_state: "unselected".to_owned(),
                included_by_path: None,
                has_children: record.has_visible_children,
                parent_logical_bytes,
            },
        )
    }

    /// True when `parent` has a direct child that matches `filter` or has a
    /// matching descendant.
    fn tree_has_filtered_children(
        &self,
        parent: &EntryRecord,
        filter: ResultFilter,
    ) -> Result<bool, String> {
        if self.subtree_mask_valid {
            return Ok((parent.subtree_mask & filter.subtree_mask_bit()) != 0);
        }
        let Some(parent_dir_id) = parent.dir_id else {
            return Ok(false);
        };
        if filter == ResultFilter::All {
            let sql = "SELECT EXISTS(
                         SELECT 1 FROM entries child
                          WHERE child.parent_id = ?1
                     )";
            return self
                .connection
                .query_row(sql, params![parent_dir_id], |row| row.get::<_, i64>(0))
                .map(|value| value != 0)
                .map_err(|error| error.to_string());
        }
        let predicate = filter_predicate_sql(filter, "child");
        let below = descendant_match_exists_sql(filter, "child.path");
        let sql = format!(
            "SELECT EXISTS(
                 SELECT 1 FROM entries child
                  WHERE child.parent_id = ?1
                    AND ({predicate} OR {below})
             )"
        );
        self.connection
            .query_row(&sql, params![parent_dir_id], |row| row.get::<_, i64>(0))
            .map(|value| value != 0)
            .map_err(|error| error.to_string())
    }

    fn to_tree_child_row(
        &self,
        record: &EntryRecord,
        context: TreeRowContext,
    ) -> Result<ResultTreeChildRow, String> {
        Ok(ResultTreeChildRow::from(self.to_tree_row(record, context)?))
    }

    fn tree_selection_status_scoped(
        &self,
        path: &str,
        filters: &[ResultFilter],
        index_hint: Option<&str>,
        fully_selected: &mut Vec<String>,
    ) -> Result<ResultTreeSelectionStatus, String> {
        if self.selection_selected_scoped(path, filters)? {
            if self.selection_has_unselected_descendant_scoped(
                path,
                filters,
                index_hint,
                fully_selected,
            )? {
                return Ok(tree_selection_status_row(path, "mixed", None));
            }
            if let Some(root) = self.selection_root_scoped(path, filters)? {
                return Ok(tree_selection_status_row(path, "included", Some(root)));
            }
            return Ok(tree_selection_status_row(path, "selected", None));
        }
        if self.selection_has_selected_descendant_scoped(path, filters, index_hint)? {
            return Ok(tree_selection_status_row(path, "mixed", None));
        }
        Ok(tree_selection_status_row(path, "unselected", None))
    }

    fn selection_selected_scoped(
        &self,
        path: &str,
        filters: &[ResultFilter],
    ) -> Result<bool, String> {
        let Some(record) = self.entry(path)? else {
            return Ok(false);
        };
        if !record.visible || !record.deletion_authorized {
            return Ok(false);
        }
        if self.selection_included_contains(path)? {
            return Ok(true);
        }
        if !self.record_matches_filters(&record, filters) {
            return Ok(false);
        }
        Ok(!self.selection_excluded_contains(path)?)
    }

    fn record_matches_filters(&self, record: &EntryRecord, filters: &[ResultFilter]) -> bool {
        filters
            .iter()
            .any(|filter| self.tree_filter_matches(record, *filter))
    }

    fn selection_included_contains(&self, path: &str) -> Result<bool, String> {
        self.connection
            .query_row(
                "SELECT EXISTS (
                     SELECT 1 FROM temp.result_tree_included included
                      WHERE included.path = ?1
                 )",
                params![path],
                |row| row.get::<_, i64>(0),
            )
            .map(|value| value != 0)
            .map_err(|error| error.to_string())
    }

    fn selection_excluded_contains(&self, path: &str) -> Result<bool, String> {
        self.connection
            .query_row(
                "SELECT EXISTS (
                     SELECT 1 FROM temp.result_tree_excluded excluded
                      WHERE excluded.path = ?1
                 )",
                params![path],
                |row| row.get::<_, i64>(0),
            )
            .map(|value| value != 0)
            .map_err(|error| error.to_string())
    }

    fn selection_has_selected_descendant_scoped(
        &self,
        path: &str,
        filters: &[ResultFilter],
        index_hint: Option<&str>,
    ) -> Result<bool, String> {
        let (lower, upper) = descendant_bounds(path)?;
        let Some(predicate) = selection_conditions_sql(filters, "descendant") else {
            return self
                .connection
                .query_row(
                    "SELECT EXISTS (
                         SELECT 1 FROM temp.result_tree_included included
                          WHERE included.path >= ?1 AND included.path < ?2
                     )",
                    params![&lower, &upper],
                    |row| row.get::<_, i64>(0),
                )
                .map(|value| value != 0)
                .map_err(|error| error.to_string());
        };
        let excluded = "NOT EXISTS (
                            SELECT 1 FROM temp.result_tree_excluded excluded
                             WHERE excluded.path = descendant.path
                        )";
        // Only an include-free selection can use the filter's partial index,
        // and it does not contain the include branch the planner cannot prove.
        let (hint, selector) = match index_hint {
            Some(name) => (
                format!(" INDEXED BY {name}"),
                format!("({predicate}) AND {excluded}"),
            ),
            None => (
                String::new(),
                format!(
                    "EXISTS (
                         SELECT 1 FROM temp.result_tree_included included
                          WHERE included.path = descendant.path
                     )
                     OR (({predicate}) AND {excluded})"
                ),
            ),
        };
        let sql = format!(
            "SELECT EXISTS (
                 SELECT 1 FROM entries descendant{hint}
                  WHERE descendant.path >= ?1
                    AND descendant.path < ?2
                    AND descendant.visible = 1
                    AND descendant.deletion_authorized = 1
                    AND ({selector})
                  LIMIT 1
             )"
        );
        self.connection
            .query_row(&sql, params![&lower, &upper], |row| row.get::<_, i64>(0))
            .map(|value| value != 0)
            .map_err(|error| error.to_string())
    }

    fn selection_has_unselected_descendant_scoped(
        &self,
        path: &str,
        filters: &[ResultFilter],
        index_hint: Option<&str>,
        fully_selected: &mut Vec<String>,
    ) -> Result<bool, String> {
        if fully_selected
            .iter()
            .any(|known| path_is_strict_descendant(path, known))
        {
            return Ok(false);
        }
        let (lower, upper) = descendant_bounds(path)?;
        let single = if filters.len() == 1 {
            filters.first().copied()
        } else {
            None
        };
        // A verdict complement scan is the only acceptable way to prove the
        // absence of an unselected descendant when the matching verdict is
        // dense, because the complement is rare and separately indexed.
        let complement = match single {
            Some(ResultFilter::Safe) => Some("descendant.verdict = 0"),
            Some(ResultFilter::Review) => Some("descendant.verdict = 1"),
            _ => None,
        };
        if let (Some(hint), Some(complement)) = (index_hint, complement) {
            let sql = format!(
                "SELECT EXISTS (
                     SELECT 1 FROM entries descendant INDEXED BY {hint}
                      WHERE descendant.path >= ?1
                        AND descendant.path < ?2
                        AND descendant.visible = 1
                        AND descendant.deletion_authorized = 1
                        AND {complement}
                      LIMIT 1
                 )
                 OR EXISTS (
                     SELECT 1 FROM temp.result_tree_excluded excluded
                      JOIN entries descendant ON descendant.path = excluded.path
                      WHERE excluded.path >= ?1
                        AND excluded.path < ?2
                        AND descendant.visible = 1
                        AND descendant.deletion_authorized = 1
                        AND NOT EXISTS (
                            SELECT 1 FROM temp.result_tree_included included
                             WHERE included.path = descendant.path
                        )
                      LIMIT 1
                 )"
            );
            let unselected = self
                .connection
                .query_row(&sql, params![&lower, &upper], |row| row.get::<_, i64>(0))
                .map(|value| value != 0)
                .map_err(|error| error.to_string())?;
            if !unselected {
                fully_selected.push(path.to_owned());
            }
            return Ok(unselected);
        }
        // `All` selects every eligible entry, so only an explicit exclusion
        // can leave a selectable descendant unselected.
        if filters.len() == 1 && filters[0] == ResultFilter::All {
            let sql = "SELECT EXISTS (
                     SELECT 1 FROM temp.result_tree_excluded excluded
                      JOIN entries descendant ON descendant.path = excluded.path
                      WHERE excluded.path >= ?1
                        AND excluded.path < ?2
                        AND descendant.visible = 1
                        AND descendant.deletion_authorized = 1
                        AND NOT EXISTS (
                            SELECT 1 FROM temp.result_tree_included included
                             WHERE included.path = descendant.path
                        )
                      LIMIT 1
                 )";
            let unselected = self
                .connection
                .query_row(sql, params![&lower, &upper], |row| row.get::<_, i64>(0))
                .map(|value| value != 0)
                .map_err(|error| error.to_string())?;
            if !unselected {
                fully_selected.push(path.to_owned());
            }
            return Ok(unselected);
        }
        let unselected_clause = match selection_conditions_sql(filters, "descendant") {
            Some(predicate) => format!(
                "NOT ({predicate})
                 OR EXISTS (
                     SELECT 1 FROM temp.result_tree_excluded excluded
                      WHERE excluded.path = descendant.path
                 )"
            ),
            None => "1 = 1".to_owned(),
        };
        let sql = format!(
            "SELECT EXISTS (
                 SELECT 1 FROM entries descendant INDEXED BY entries_path
                  WHERE descendant.path >= ?1
                    AND descendant.path < ?2
                    AND descendant.visible = 1
                    AND descendant.deletion_authorized = 1
                    AND NOT EXISTS (
                        SELECT 1 FROM temp.result_tree_included included
                         WHERE included.path = descendant.path
                    )
                    AND ({unselected_clause})
                  LIMIT 1
             )"
        );
        let unselected = self
            .connection
            .query_row(&sql, params![&lower, &upper], |row| row.get::<_, i64>(0))
            .map(|value| value != 0)
            .map_err(|error| error.to_string())?;
        if !unselected {
            fully_selected.push(path.to_owned());
        }
        Ok(unselected)
    }

    fn selection_root_scoped(
        &self,
        path: &str,
        filters: &[ResultFilter],
    ) -> Result<Option<String>, String> {
        let mut root = None;
        let Some(mut cursor) = self.entry(path)?.and_then(|record| record.parent_path) else {
            return Ok(None);
        };
        while let Some(record) = self.entry(&cursor)? {
            if record.visible
                && record.deletion_authorized
                && (self.selection_included_contains(&cursor)?
                    || (self.record_matches_filters(&record, filters)
                        && !self.selection_excluded_contains(&cursor)?))
            {
                root = Some(cursor.clone());
            }
            match record.parent_path {
                Some(parent) => cursor = parent,
                None => break,
            }
        }
        Ok(root)
    }

    fn tree_reveal_inner(
        &self,
        target: &EntryRecord,
        filter: ResultFilter,
    ) -> Result<ResultTreeReveal, String> {
        let visible = self.tree_path_is_visible(&target.path, filter)?;
        let relative_index = if visible {
            self.tree_relative_index(target, filter)?
        } else {
            None
        };
        Ok(ResultTreeReveal {
            path: target.path.clone(),
            ancestor_paths: self.tree_ancestors(&target.path)?,
            relative_index,
            visible_index: None,
        })
    }

    /// Filtered reveal without a whole-store context. A path is visible under
    /// one filter when it matches or has a matching descendant; the relative
    /// index counts qualifying siblings before the target.
    fn tree_reveal_scoped_inner(
        &self,
        target: &EntryRecord,
        filter: ResultFilter,
    ) -> Result<ResultTreeReveal, String> {
        let visible = self.tree_filter_matches(target, filter)
            || self.filter_descendant_exists(target, filter)?;
        let relative_index = if visible {
            self.tree_relative_index_scoped(target, filter)?
        } else {
            None
        };
        Ok(ResultTreeReveal {
            path: target.path.clone(),
            ancestor_paths: self.tree_ancestors(&target.path)?,
            relative_index,
            visible_index: None,
        })
    }

    fn filter_descendant_exists(
        &self,
        record: &EntryRecord,
        filter: ResultFilter,
    ) -> Result<bool, String> {
        if self.subtree_mask_valid {
            return Ok((record.subtree_mask & filter.subtree_mask_bit()) != 0);
        }
        let sql = format!("SELECT {}", descendant_match_exists_sql(filter, "?1"));
        self.connection
            .query_row(&sql, params![&record.path], |row| row.get::<_, i64>(0))
            .map(|value| value != 0)
            .map_err(|error| error.to_string())
    }

    fn tree_relative_index_scoped(
        &self,
        record: &EntryRecord,
        filter: ResultFilter,
    ) -> Result<Option<u64>, String> {
        let Some(parent_id) = record.parent_id else {
            return Ok(None);
        };
        let predicate = filter_predicate_sql(filter, "sibling");
        let sql = if self.subtree_mask_valid {
            let bit = filter.subtree_mask_bit();
            format!(
                "SELECT COUNT(*) FROM entries sibling
                  WHERE sibling.parent_id = ?1
                    AND ({predicate} OR (sibling.subtree_mask & {bit}) != 0)
                    AND (sibling.logical_bytes > ?2
                         OR (sibling.logical_bytes = ?2 AND sibling.name < ?3))"
            )
        } else {
            let below = descendant_match_exists_sql(filter, "sibling.path");
            format!(
                "SELECT COUNT(*) FROM entries sibling
                  WHERE sibling.parent_id = ?1
                    AND ({predicate} OR {below})
                    AND (sibling.logical_bytes > ?2
                         OR (sibling.logical_bytes = ?2 AND sibling.name < ?3))"
            )
        };
        let count: i64 = self
            .connection
            .query_row(
                &sql,
                params![
                    parent_id,
                    sql_i64(record.logical_bytes, "tree logical bytes")?,
                    &record.name
                ],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())?;
        Ok(Some(nonnegative_i64(count, "tree relative index")?))
    }

    fn summary(&self) -> Result<ResultSummary, String> {
        Ok(ResultSummary {
            total: meta_u64(&self.connection, "result_total")?,
            safe: meta_u64(&self.connection, "result_safe")?,
            review: meta_u64(&self.connection, "result_review")?,
            large: meta_u64(&self.connection, "result_large")?,
            stale: meta_u64(&self.connection, "result_stale")?,
        })
    }

    fn tree_window_inner(
        &self,
        filter: ResultFilter,
        expanded_paths: &HashSet<String>,
        normalized_expanded_paths: Vec<String>,
        requested_page: u64,
        reveal_path: Option<&str>,
    ) -> Result<ResultTreeWindow, String> {
        let root = self.tree_entry(&self.root_path, filter)?;
        let root_selection = self.tree_selection_info(&root);
        let mut projection = self.collect_tree_projection(
            filter,
            expanded_paths,
            &root,
            requested_page.saturating_mul(RESULTS_PAGE_SIZE),
            reveal_path,
        )?;
        let page_count = projection.total.div_ceil(RESULTS_PAGE_SIZE).max(1);
        let page_index = requested_page.min(page_count.saturating_sub(1));
        if page_index != requested_page {
            projection = self.collect_tree_projection(
                filter,
                expanded_paths,
                &root,
                page_index
                    .checked_mul(RESULTS_PAGE_SIZE)
                    .ok_or_else(|| "result tree page offset is too large".to_owned())?,
                reveal_path,
            )?;
        }

        // Queryable children under the active filter; omission stays in the
        // separate children_complete/omitted_* fields.
        let root_has_children = root.has_visible_children;
        let root_row = self.to_tree_row(
            &root,
            TreeRowContext {
                parent_path: None,
                depth: 0,
                context_only: true,
                selection_state: root_selection.0,
                included_by_path: root_selection.1,
                has_children: root_has_children,
                parent_logical_bytes: None,
            },
        )?;
        let reveal = reveal_path
            .map(|path| -> Result<ResultTreeReveal, String> {
                let target = self.validate_tree_path(path, false)?;
                let visible = self.tree_path_is_visible(&target.path, filter)?;
                let relative_index = if visible {
                    self.tree_relative_index(&target, filter)?
                } else {
                    None
                };
                Ok(ResultTreeReveal {
                    path: target.path.clone(),
                    ancestor_paths: self.tree_ancestors(&target.path)?,
                    relative_index,
                    visible_index: projection.reveal_index,
                })
            })
            .transpose()?;
        let from = if projection.total == 0 {
            0
        } else {
            page_index
                .checked_mul(RESULTS_PAGE_SIZE)
                .and_then(|value| value.checked_add(1))
                .ok_or_else(|| "result tree page start overflow".to_owned())?
        };
        let row_count = u64::try_from(projection.rows.len())
            .map_err(|_| "result tree row count exceeds u64".to_owned())?;
        let to = page_index
            .checked_mul(RESULTS_PAGE_SIZE)
            .and_then(|value| value.checked_add(row_count))
            .ok_or_else(|| "result tree page end overflow".to_owned())?;
        Ok(ResultTreeWindow {
            root: root_row,
            rows: projection.rows,
            filter,
            expanded_paths: normalized_expanded_paths,
            page_index,
            page_count,
            from,
            to,
            total: projection.total,
            reveal,
        })
    }

    fn collect_tree_projection(
        &self,
        filter: ResultFilter,
        expanded_paths: &HashSet<String>,
        root: &EntryRecord,
        page_start: u64,
        reveal_path: Option<&str>,
    ) -> Result<TreeProjection, String> {
        let page_end = page_start.saturating_add(RESULTS_PAGE_SIZE);
        let Some(root_dir_id) = root.dir_id else {
            return Ok(TreeProjection {
                rows: Vec::new(),
                total: 0,
                reveal_index: None,
            });
        };
        let mut frames = vec![TreeFrame::new(
            root_dir_id,
            self.root_path.clone(),
            root.logical_bytes,
            0,
        )];
        let mut rows = Vec::new();
        let mut total = 0_u64;
        let mut reveal_index = None;

        while let Some(frame_index) = frames.len().checked_sub(1) {
            if frames[frame_index].child_index >= frames[frame_index].children.len() {
                if frames[frame_index].exhausted {
                    frames.pop();
                    continue;
                }
                let parent_dir_id = frames[frame_index].parent_dir_id;
                let parent_path = frames[frame_index].parent_path.clone();
                let offset = frames[frame_index].next_offset;
                let children = self.tree_child_page(parent_dir_id, &parent_path, filter, offset)?;
                if children.is_empty() {
                    frames[frame_index].exhausted = true;
                    continue;
                }
                let child_count = u64::try_from(children.len())
                    .map_err(|_| "result tree child count exceeds u64".to_owned())?;
                frames[frame_index].next_offset = offset
                    .checked_add(child_count)
                    .ok_or_else(|| "result tree child offset overflow".to_owned())?;
                frames[frame_index].exhausted = children.len() < RESULTS_PAGE_SIZE as usize;
                frames[frame_index].children = children;
                frames[frame_index].child_index = 0;
                continue;
            }

            let record = frames[frame_index].children[frames[frame_index].child_index].clone();
            frames[frame_index].child_index += 1;
            let row_depth = frames[frame_index]
                .depth
                .checked_add(1)
                .ok_or_else(|| "result tree depth overflow".to_owned())?;
            if row_depth > MAX_RESULT_TREE_DEPTH {
                return Err(format!(
                    "result tree exceeds the maximum depth of {MAX_RESULT_TREE_DEPTH}"
                ));
            }
            if reveal_path.is_some_and(|path| path == record.path) {
                reveal_index = Some(total);
            }
            if total >= page_start && total < page_end {
                let selection = self.tree_selection_info(&record);
                rows.push(self.to_tree_row(
                    &record,
                    TreeRowContext {
                        parent_path: Some(frames[frame_index].parent_path.clone()),
                        depth: row_depth,
                        context_only: filter != ResultFilter::All
                            && !self.tree_filter_matches(&record, filter),
                        selection_state: selection.0,
                        included_by_path: selection.1,
                        has_children: record.has_visible_children,
                        parent_logical_bytes: Some(frames[frame_index].parent_logical_bytes),
                    },
                )?);
            }
            total = total
                .checked_add(1)
                .ok_or_else(|| "result tree row count overflow".to_owned())?;

            if record.is_dir && expanded_paths.contains(&record.path) && record.has_visible_children
            {
                if row_depth >= MAX_RESULT_TREE_DEPTH {
                    return Err(format!(
                        "result tree exceeds the maximum depth of {MAX_RESULT_TREE_DEPTH}"
                    ));
                }
                if let Some(child_dir_id) = record.dir_id {
                    frames.push(TreeFrame::new(
                        child_dir_id,
                        record.path,
                        record.logical_bytes,
                        row_depth,
                    ));
                }
            }
        }

        Ok(TreeProjection {
            rows,
            total,
            reveal_index,
        })
    }

    fn tree_child_page(
        &self,
        parent_dir_id: i64,
        parent_path: &str,
        filter: ResultFilter,
        offset: u64,
    ) -> Result<Vec<EntryRecord>, String> {
        let offset = sql_i64(offset, "result tree child offset")?;
        let context_predicate = if filter == ResultFilter::All {
            "1 = 1"
        } else {
            "EXISTS (SELECT 1 FROM temp.result_tree_context context
                     WHERE context.path = entries.path)"
        };
        let child_context_predicate = if filter == ResultFilter::All {
            "1 = 1"
        } else {
            "EXISTS (SELECT 1 FROM temp.result_tree_context context
                     WHERE context.path = child.path)"
        };
        let has_children_expr = if filter == ResultFilter::All && self.subtree_mask_valid {
            format!(
                "(entries.subtree_mask & {}) != 0",
                filter.subtree_mask_bit()
            )
        } else {
            format!(
                "EXISTS (
                    SELECT 1 FROM entries child
                     WHERE child.parent_id = entries.dir_id
                       AND {child_context_predicate}
                )"
            )
        };
        let sql = format!(
            "SELECT {ENTRY_COLUMNS},
                    {has_children_expr} AS has_tree_children,
                    EXISTS (
                        SELECT 1 FROM temp.result_tree_selected selected
                         WHERE selected.path = entries.path
                    ) AS selection_selected,
                    EXISTS (
                        SELECT 1 FROM temp.result_tree_mixed mixed
                         WHERE mixed.path = entries.path
                    ) AS selection_mixed,
                    (
                        SELECT coverage.root_path
                          FROM temp.result_tree_coverage coverage
                         WHERE coverage.path = entries.path
                         LIMIT 1
                    ) AS selection_root
               FROM entries
              WHERE entries.parent_id = ?1
                AND {context_predicate}
              ORDER BY entries.logical_bytes DESC, entries.name ASC
              LIMIT ?2 OFFSET ?3"
        );
        let mut statement = self
            .connection
            .prepare(&sql)
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map(
                params![
                    parent_dir_id,
                    sql_i64(RESULTS_PAGE_SIZE, "result tree page size")?,
                    offset
                ],
                raw_tree_entry_from_row,
            )
            .map_err(|error| error.to_string())?;
        let mut result = Vec::new();
        for row in rows {
            let (raw, has_children, selected, mixed, selection_root) =
                row.map_err(|error| error.to_string())?;
            let mut record = decode_entry_with_parent(raw, &self.root_path, Some(parent_path))?;
            record.has_visible_children = decode_bool(has_children, "tree child flag")?;
            record.selection_selected = decode_bool(selected, "tree selection flag")?;
            record.selection_mixed = decode_bool(mixed, "tree mixed-selection flag")?;
            record.selection_root = selection_root;
            result.push(record);
        }
        Ok(result)
    }

    fn tree_has_children_query(
        &self,
        record: &EntryRecord,
        filter: ResultFilter,
    ) -> Result<bool, String> {
        let Some(dir_id) = record.dir_id else {
            return Ok(false);
        };
        if filter == ResultFilter::All && self.subtree_mask_valid {
            return Ok((record.subtree_mask & filter.subtree_mask_bit()) != 0);
        }
        let context_predicate = if filter == ResultFilter::All {
            "1 = 1"
        } else {
            "EXISTS (SELECT 1 FROM temp.result_tree_context context
                     WHERE context.path = child.path)"
        };
        let sql = format!(
            "SELECT EXISTS(
                 SELECT 1 FROM entries child
                  WHERE child.parent_id = ?1
                    AND {context_predicate}
             )"
        );
        self.connection
            .query_row(&sql, params![dir_id], |row| row.get::<_, i64>(0))
            .map(|value| value != 0)
            .map_err(|error| error.to_string())
    }

    fn tree_entry(&self, path: &str, filter: ResultFilter) -> Result<EntryRecord, String> {
        let mut record = self
            .entry(path)?
            .ok_or_else(|| format!("scan store tree entry is missing: {path}"))?;
        record.has_visible_children = self.tree_has_children_query(&record, filter)?;
        self.populate_tree_selection(&mut record)?;
        Ok(record)
    }

    fn populate_tree_selection(&self, record: &mut EntryRecord) -> Result<(), String> {
        let (selected, mixed, root): (i64, i64, Option<String>) = self
            .connection
            .query_row(
                "SELECT EXISTS(
                            SELECT 1 FROM temp.result_tree_selected
                             WHERE path = ?1
                        ),
                        EXISTS(
                            SELECT 1 FROM temp.result_tree_mixed
                             WHERE path = ?1
                        ),
                        (
                            SELECT root_path FROM temp.result_tree_coverage
                             WHERE path = ?1 LIMIT 1
                        )",
                params![&record.path],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(|error| error.to_string())?;
        record.selection_selected = decode_bool(selected, "tree selection flag")?;
        record.selection_mixed = decode_bool(mixed, "tree mixed-selection flag")?;
        record.selection_root = root;
        Ok(())
    }

    fn tree_selection_info(&self, record: &EntryRecord) -> (String, Option<String>) {
        if record.selection_mixed {
            return ("mixed".to_owned(), None);
        }
        match (&record.selection_root, record.selection_selected) {
            (Some(root), _) if root != &record.path => ("included".to_owned(), Some(root.clone())),
            (_, true) => ("selected".to_owned(), None),
            _ => ("unselected".to_owned(), None),
        }
    }

    fn tree_filter_matches(&self, record: &EntryRecord, filter: ResultFilter) -> bool {
        match filter {
            ResultFilter::All => true,
            ResultFilter::Safe => record.visible && record.verdict_safe,
            ResultFilter::Review => record.visible && !record.verdict_safe,
            ResultFilter::Large => record.visible && record.large,
            ResultFilter::Stale => record.visible && record.stale,
        }
    }

    fn tree_path_is_visible(&self, path: &str, filter: ResultFilter) -> Result<bool, String> {
        if filter == ResultFilter::All {
            return Ok(true);
        }
        self.connection
            .query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM temp.result_tree_context WHERE path = ?1
                 )",
                params![path],
                |row| row.get::<_, i64>(0),
            )
            .map(|value| value != 0)
            .map_err(|error| error.to_string())
    }

    fn tree_omission(&self, record: &EntryRecord) -> Result<TreeOmission, String> {
        if !record.is_dir {
            return Ok(TreeOmission {
                children_complete: true,
                omitted_children_count: Some(0),
                omitted_children_bytes: Some(0),
                omission_reason: None,
            });
        }
        if !record.directory_complete {
            return Ok(TreeOmission {
                children_complete: false,
                omitted_children_count: None,
                omitted_children_bytes: None,
                omission_reason: Some("incomplete"),
            });
        }
        let Some(dir_id) = record.dir_id else {
            return Ok(TreeOmission {
                children_complete: true,
                omitted_children_count: Some(0),
                omitted_children_bytes: Some(0),
                omission_reason: None,
            });
        };
        let (
            represented_bytes,
            child_folded_files,
            direct_folded_files,
            child_folded_bytes,
            direct_folded_bytes,
        ): (f64, i64, i64, f64, f64) = self
            .connection
            .query_row(
                "SELECT TOTAL(
                            CASE
                                WHEN kind = 0 OR counts_toward_unique != 0
                                THEN logical_bytes
                                ELSE 0
                            END
                        ),
                        COALESCE(SUM(CASE WHEN kind = 0 THEN folded_files ELSE 0 END), 0),
                        COALESCE(SUM(CASE WHEN kind = 1 AND visible = 0 THEN 1 ELSE 0 END), 0),
                        TOTAL(CASE WHEN kind = 0 THEN folded_bytes ELSE 0 END),
                        TOTAL(
                            CASE
                                WHEN kind = 1 AND visible = 0 AND counts_toward_unique != 0
                                THEN logical_bytes
                                ELSE 0
                            END
                        )
                   FROM entries
                  WHERE parent_id = ?1",
                params![dir_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .map_err(|error| error.to_string())?;
        let represented_bytes =
            nonnegative_sql_total_bytes(represented_bytes, "tree represented bytes")?;
        let child_folded_files = nonnegative_i64(child_folded_files, "tree child folded files")?;
        let direct_folded_files = nonnegative_i64(direct_folded_files, "tree direct folded files")?;
        let child_folded_bytes =
            nonnegative_sql_total_bytes(child_folded_bytes, "tree child folded bytes")?;
        let direct_folded_bytes =
            nonnegative_sql_total_bytes(direct_folded_bytes, "tree direct folded bytes")?;
        let expected_folded_files = child_folded_files
            .checked_add(direct_folded_files)
            .ok_or_else(|| "result tree folded-file count overflow".to_owned())?;
        let expected_folded_bytes = child_folded_bytes
            .saturating_add(direct_folded_bytes)
            .min(i64::MAX as u64);
        if record.folded_files != expected_folded_files {
            return Err(format!(
                "result tree folded-file count is inconsistent at {}",
                record.path
            ));
        }
        let check_exact_folded = !record.estimated
            && record.folded_bytes <= MAX_EXACT_SQL_TOTAL_BYTES
            && expected_folded_bytes <= MAX_EXACT_SQL_TOTAL_BYTES;
        if check_exact_folded && record.folded_bytes != expected_folded_bytes {
            return Err(format!(
                "result tree folded-byte total is inconsistent at {}",
                record.path
            ));
        }
        let check_exact_logical = !record.estimated
            && record.logical_bytes <= MAX_EXACT_SQL_TOTAL_BYTES
            && represented_bytes <= MAX_EXACT_SQL_TOTAL_BYTES;
        if check_exact_logical && record.logical_bytes != represented_bytes {
            return Err(format!(
                "result tree logical-byte total is inconsistent at {}",
                record.path
            ));
        }
        Ok(TreeOmission {
            children_complete: true,
            omitted_children_count: Some(0),
            omitted_children_bytes: Some(0),
            omission_reason: None,
        })
    }

    fn to_tree_row(
        &self,
        record: &EntryRecord,
        context: TreeRowContext,
    ) -> Result<ResultTreeRow, String> {
        let item = self.to_triage_item(record)?;
        let reason = self.classifier.reason_for(&item.receipt);
        let omission = self.tree_omission(record)?;
        // Queryable children only; omission is reported by the separate
        // children_complete/omitted_* fields below.
        let has_children = context.has_children;
        let included_by_name = context.included_by_path.as_deref().map(path_name);
        let selectable = context.parent_path.is_some()
            && record.visible
            && record.deletion_authorized
            && !context.context_only;
        let percent_of_parent = context
            .parent_logical_bytes
            .filter(|value| *value > 0)
            .map(|value| (record.logical_bytes as f64 / value as f64) * 100.0);
        Ok(ResultTreeRow {
            path: record.path.clone(),
            parent_path: context.parent_path,
            name: path_name(&record.path),
            kind: item.kind,
            depth: context.depth,
            logical_bytes: record.logical_bytes,
            allocated_bytes: record.allocated_bytes,
            allocated_known: record.allocated_known,
            modified_time: record.modified_time,
            visible: record.visible,
            deletion_authorized: record.deletion_authorized,
            selectable,
            context_only: context.context_only,
            selection_state: context.selection_state,
            included_by_path: context.included_by_path,
            included_by_name,
            estimated_cleanup_bytes: record.cleanup_bytes,
            verdict: item.receipt.verdict.clone(),
            large: item.receipt.flags.large,
            stale: item.receipt.flags.stale,
            reason,
            has_children,
            children_complete: omission.children_complete,
            omitted_children_count: omission.omitted_children_count,
            omitted_children_bytes: omission.omitted_children_bytes,
            omission_reason: omission.omission_reason.map(str::to_owned),
            directory_complete: record.directory_complete,
            estimated: record.estimated,
            unknown_gaps: record.unknown_gaps,
            notable_files: record.notable_files,
            directories: record.directories,
            folded_files: record.folded_files,
            folded_bytes: record.folded_bytes,
            percent_of_parent,
            is_symlink: record.is_symlink,
            duplicate_link: record.duplicate_link,
            counts_toward_unique: record.counts_toward_unique,
        })
    }

    fn tree_relative_index(
        &self,
        record: &EntryRecord,
        filter: ResultFilter,
    ) -> Result<Option<u64>, String> {
        let Some(parent_id) = record.parent_id else {
            return Ok(None);
        };
        let context_predicate = if filter == ResultFilter::All {
            "1 = 1"
        } else {
            "EXISTS (SELECT 1 FROM temp.result_tree_context context
                     WHERE context.path = entries.path)"
        };
        if !self.tree_path_is_visible(&record.path, filter)? {
            return Ok(None);
        }
        let sql = format!(
            "SELECT COUNT(*) FROM entries
              WHERE parent_id = ?1
                AND {context_predicate}
                AND (logical_bytes > ?2
                     OR (logical_bytes = ?2 AND name < ?3))"
        );
        let count: i64 = self
            .connection
            .query_row(
                &sql,
                params![
                    parent_id,
                    sql_i64(record.logical_bytes, "tree logical bytes")?,
                    &record.name
                ],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())?;
        Ok(Some(nonnegative_i64(count, "tree relative index")?))
    }

    fn tree_ancestors(&self, path: &str) -> Result<Vec<String>, String> {
        let mut ancestors = Vec::new();
        let mut cursor = path.to_owned();
        for _ in 0..=MAX_RESULT_TREE_DEPTH {
            if cursor == self.root_path {
                ancestors.reverse();
                return Ok(ancestors);
            }
            let record = self
                .entry(&cursor)?
                .ok_or_else(|| format!("result tree ancestor is missing: {cursor}"))?;
            let parent_path = record
                .parent_path
                .ok_or_else(|| format!("result tree path is detached from its root: {cursor}"))?;
            ancestors.push(parent_path.clone());
            cursor = parent_path;
        }
        Err(format!(
            "result tree exceeds the maximum depth of {MAX_RESULT_TREE_DEPTH}"
        ))
    }

    fn validate_tree_path(&self, path: &str, directory_only: bool) -> Result<EntryRecord, String> {
        validate_metadata_path(path, "tree path")?;
        let record = self
            .entry(path)?
            .ok_or_else(|| format!("result tree path is outside the scanned result: {path}"))?;
        if directory_only && !record.is_dir {
            return Err(format!(
                "result tree expansion path is not a directory: {path}"
            ));
        }
        self.validate_tree_ancestry(path)?;
        Ok(record)
    }

    fn validate_tree_ancestry(&self, path: &str) -> Result<(), String> {
        let mut cursor = path.to_owned();
        let mut visited = HashSet::new();
        for _ in 0..=MAX_RESULT_TREE_DEPTH {
            if cursor == self.root_path {
                return Ok(());
            }
            if !visited.insert(cursor.clone()) {
                return Err(format!("result tree contains a parent cycle at {cursor}"));
            }
            let record = self
                .entry(&cursor)?
                .ok_or_else(|| format!("result tree parent is missing for: {cursor}"))?;
            let parent_path = record
                .parent_path
                .ok_or_else(|| format!("result tree path is detached from its root: {cursor}"))?;
            let parent = self
                .entry(&parent_path)?
                .ok_or_else(|| format!("result tree parent is missing: {parent_path}"))?;
            if !parent.is_dir {
                return Err(format!(
                    "result tree parent is not a directory: {parent_path}"
                ));
            }
            cursor = parent_path;
        }
        Err(format!(
            "result tree exceeds the maximum depth of {MAX_RESULT_TREE_DEPTH}"
        ))
    }

    fn with_tree_filter<T>(
        &self,
        filter: ResultFilter,
        action: impl FnOnce(&Self) -> Result<T, String>,
    ) -> Result<T, String> {
        if filter == ResultFilter::All {
            return action(self);
        }
        self.connection
            .execute_batch(
                "DROP TABLE IF EXISTS temp.result_tree_context;
                 CREATE TEMP TABLE result_tree_context (
                   path TEXT PRIMARY KEY
                 ) WITHOUT ROWID;",
            )
            .map_err(|error| error.to_string())?;
        let populate = (|| {
            let sql = format!(
                "WITH RECURSIVE
                 matching(path) AS (
                     SELECT path FROM entries WHERE {}
                 ),
                 context(path) AS (
                     SELECT path FROM matching
                     UNION
                     SELECT entries.parent_path
                       FROM entries
                       JOIN context ON context.path = entries.path
                      WHERE entries.parent_path IS NOT NULL
                 )
                 INSERT OR IGNORE INTO temp.result_tree_context(path)
                 SELECT path FROM context",
                filter.predicate()
            );
            self.connection
                .execute(&sql, [])
                .map_err(|error| error.to_string())?;
            Ok::<(), String>(())
        })();
        let result = match populate {
            Ok(()) => action(self),
            Err(error) => Err(error),
        };
        let cleanup = self
            .connection
            .execute_batch("DROP TABLE IF EXISTS temp.result_tree_context;")
            .map_err(|error| error.to_string());
        match (result, cleanup) {
            (Ok(value), Ok(())) => Ok(value),
            (Ok(_), Err(error)) => Err(format!("failed to clear result tree context: {error}")),
            (Err(error), Ok(())) => Err(error),
            (Err(error), Err(cleanup_error)) => Err(format!(
                "{error}; failed to clear result tree context: {cleanup_error}"
            )),
        }
    }

    /// Materializes the selected paths plus the normalized roots. Shared by the
    /// full tree-window selection view and the lean status view.
    fn populate_tree_selection_sets(&self, selection: &ResultSelection) -> Result<(), String> {
        if selection_is_empty(selection) {
            return Ok(());
        }
        let predicate = selection_predicate(selection);
        let index_hint = selection_index_hint(&self.connection, selection)?;
        let selected_sql = format!(
            "{} INSERT INTO temp.result_tree_selected(path, parent_path)
             SELECT path, parent_path FROM selected",
            selection_normalized_cte(predicate.as_deref(), index_hint)
        );
        self.connection
            .execute(&selected_sql, [])
            .map_err(|error| error.to_string())?;
        self.connection
            .execute(
                "WITH RECURSIVE
                     selected_ancestors(selected_path, ancestor_path) AS (
                         SELECT selected.path, selected.parent_path
                           FROM temp.result_tree_selected selected
                          WHERE selected.parent_path IS NOT NULL
                         UNION
                         SELECT selected_ancestors.selected_path, entries.parent_path
                           FROM selected_ancestors
                           JOIN entries ON entries.path = selected_ancestors.ancestor_path
                          WHERE selected_ancestors.ancestor_path IS NOT NULL
                            AND entries.parent_path IS NOT NULL
                     )
                     INSERT OR IGNORE INTO temp.result_tree_roots(path)
                     SELECT selected.path
                       FROM temp.result_tree_selected selected
                      WHERE NOT EXISTS (
                          SELECT 1
                            FROM selected_ancestors
                            JOIN temp.result_tree_selected ancestor
                              ON ancestor.path = selected_ancestors.ancestor_path
                           WHERE selected_ancestors.selected_path = selected.path
                      )",
                [],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn with_tree_selection<T>(
        &self,
        selection: &ResultSelection,
        action: impl FnOnce(&Self) -> Result<T, String>,
    ) -> Result<T, String> {
        with_selection_expression(&self.connection, selection, &[], |_| {
            self.connection
                .execute_batch(
                    "DROP TABLE IF EXISTS temp.result_tree_selected;
                     DROP TABLE IF EXISTS temp.result_tree_roots;
                     DROP TABLE IF EXISTS temp.result_tree_mixed;
                     DROP TABLE IF EXISTS temp.result_tree_coverage;
                     CREATE TEMP TABLE result_tree_selected (
                       path TEXT PRIMARY KEY,
                       parent_path TEXT
                     ) WITHOUT ROWID;
                     CREATE TEMP TABLE result_tree_roots (
                       path TEXT PRIMARY KEY
                     ) WITHOUT ROWID;
                     CREATE TEMP TABLE result_tree_mixed (
                       path TEXT PRIMARY KEY
                     ) WITHOUT ROWID;
                     CREATE TEMP TABLE result_tree_coverage (
                       path TEXT PRIMARY KEY,
                       root_path TEXT
                     ) WITHOUT ROWID;",
                )
                .map_err(|error| error.to_string())?;
            let populate = self.populate_tree_selection_sets(selection).and_then(|()| {
                if selection_is_empty(selection) {
                    return Ok(());
                }
                let coverage_sql = "WITH RECURSIVE
                     ancestors(selected_path, ancestor_path) AS (
                         SELECT path, path FROM temp.result_tree_selected
                         UNION
                         SELECT ancestors.selected_path, entries.parent_path
                           FROM ancestors
                           JOIN entries ON entries.path = ancestors.ancestor_path
                          WHERE entries.parent_path IS NOT NULL
                     )
                     INSERT INTO temp.result_tree_coverage(path, root_path)
                     SELECT selected.path,
                            (
                                SELECT roots.path
                                  FROM ancestors
                                  JOIN temp.result_tree_roots roots
                                    ON roots.path = ancestors.ancestor_path
                                 WHERE ancestors.selected_path = selected.path
                                 LIMIT 1
                            )
                       FROM temp.result_tree_selected selected";
                self.connection
                    .execute(coverage_sql, [])
                    .map_err(|error| error.to_string())?;
                let mixed_sql = "WITH RECURSIVE
                     selected_ancestors(path, selected_path) AS (
                         SELECT path, path FROM temp.result_tree_selected
                         UNION
                         SELECT entries.parent_path, selected_ancestors.selected_path
                           FROM entries
                           JOIN selected_ancestors
                             ON entries.path = selected_ancestors.path
                          WHERE entries.parent_path IS NOT NULL
                     ),
                     unselected_ancestors(path) AS (
                         SELECT parent.path
                           FROM temp.result_tree_selected parent
                           JOIN entries parent_entry ON parent_entry.path = parent.path
                          CROSS JOIN entries ON entries.parent_id = parent_entry.dir_id
                          WHERE parent_entry.dir_id IS NOT NULL
                            AND entries.visible = 1
                            AND entries.deletion_authorized = 1
                            AND NOT EXISTS (
                                SELECT 1 FROM temp.result_tree_selected selected
                                 WHERE selected.path = entries.path
                            )
                         UNION
                         SELECT entries.parent_path
                           FROM entries
                           JOIN unselected_ancestors
                             ON entries.path = unselected_ancestors.path
                          WHERE entries.parent_path IS NOT NULL
                     )
                     INSERT OR IGNORE INTO temp.result_tree_mixed(path)
                     SELECT selected_ancestors.path
                       FROM selected_ancestors
                      WHERE selected_ancestors.path != selected_ancestors.selected_path
                        AND NOT EXISTS (
                            SELECT 1 FROM temp.result_tree_selected selected
                             WHERE selected.path = selected_ancestors.path
                        )
                     UNION
                     SELECT unselected_ancestors.path
                       FROM unselected_ancestors
                      WHERE EXISTS (
                          SELECT 1 FROM temp.result_tree_selected selected
                           WHERE selected.path = unselected_ancestors.path
                      )";
                self.connection
                    .execute(mixed_sql, [])
                    .map_err(|error| error.to_string())?;
                Ok(())
            });
            let result = match populate {
                Ok(()) => action(self),
                Err(error) => Err(error),
            };
            let cleanup = self
                .connection
                .execute_batch(
                    "DROP TABLE IF EXISTS temp.result_tree_selected;
                     DROP TABLE IF EXISTS temp.result_tree_roots;
                     DROP TABLE IF EXISTS temp.result_tree_mixed;
                     DROP TABLE IF EXISTS temp.result_tree_coverage;",
                )
                .map_err(|error| error.to_string());
            match (result, cleanup) {
                (Ok(value), Ok(())) => Ok(value),
                (Ok(_), Err(error)) => {
                    Err(format!("failed to clear result tree selection: {error}"))
                }
                (Err(error), Ok(())) => Err(error),
                (Err(error), Err(cleanup_error)) => Err(format!(
                    "{error}; failed to clear result tree selection: {cleanup_error}"
                )),
            }
        })
    }

    fn count_filter(&self, filter: ResultFilter) -> Result<u64, String> {
        meta_u64(&self.connection, filter.count_meta_key())
    }

    fn gaps(&self) -> Result<Vec<Gap>, String> {
        let mut statement = self
            .connection
            .prepare("SELECT path, status FROM gaps ORDER BY sequence ASC LIMIT 100")
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(|error| error.to_string())?;
        let mut gaps = Vec::new();
        for row in rows {
            let (path, status) = row.map_err(|error| error.to_string())?;
            let status = match status {
                0 => GapStatus::PermissionDenied,
                1 => GapStatus::ReadError,
                2 => GapStatus::ExcludedMount,
                _ => return Err(format!("scan store has invalid gap status {status}")),
            };
            gaps.push(Gap {
                path: path.into(),
                status,
            });
        }
        Ok(gaps)
    }

    fn unknown_gap_total(&self) -> Result<u64, String> {
        let listed = self
            .gap_count
            .checked_add(self.gap_overflow)
            .ok_or_else(|| "unknown gap total overflow".to_owned())?;
        Ok(self.root_unknown_gaps.max(listed))
    }

    fn entry(&self, path: &str) -> Result<Option<EntryRecord>, String> {
        let sql = format!("SELECT {ENTRY_COLUMNS} FROM entries WHERE path = ?1 LIMIT 1");
        if let Some(raw) = self
            .connection
            .query_row(&sql, params![path], raw_entry_from_row)
            .optional()
            .map_err(|error| error.to_string())?
        {
            return decode_entry(raw, &self.root_path).map(Some);
        }
        let path_ref = Path::new(path);
        let (Some(parent), Some(name)) = (path_ref.parent(), path_ref.file_name()) else {
            return Ok(None);
        };
        let parent_text = parent.to_string_lossy();
        let parent_dir_id: Option<i64> = self
            .connection
            .query_row(
                "SELECT dir_id FROM entries WHERE path = ?1 AND kind = 0 LIMIT 1",
                params![parent_text.as_ref()],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| error.to_string())?
            .flatten();
        let Some(parent_dir_id) = parent_dir_id else {
            return Ok(None);
        };
        let child_sql = format!(
            "SELECT {ENTRY_COLUMNS} FROM entries WHERE parent_id = ?1 AND name = ?2 LIMIT 1"
        );
        self.connection
            .query_row(
                &child_sql,
                params![parent_dir_id, name.to_string_lossy().as_ref()],
                raw_entry_from_row,
            )
            .optional()
            .map_err(|error| error.to_string())?
            .map(|raw| decode_entry_with_parent(raw, &self.root_path, Some(parent_text.as_ref())))
            .transpose()
    }

    fn to_result_row(&self, record: &EntryRecord) -> Result<ResultRow, String> {
        let item = self.to_triage_item(record)?;
        Ok(ResultRow {
            path: record.path.clone(),
            name: path_name(&record.path),
            kind: item.kind.clone(),
            deletion_authorized: record.deletion_authorized,
            logical_bytes: record.logical_bytes,
            estimated_cleanup_bytes: record.cleanup_bytes,
            verdict: item.receipt.verdict.clone(),
            large: item.receipt.flags.large,
            stale: item.receipt.flags.stale,
            reason: self.classifier.reason_for(&item.receipt),
        })
    }

    fn to_triage_item(&self, record: &EntryRecord) -> Result<TriageItem, String> {
        let mut item = self.classifier.build_triage_item(
            &record.path,
            record.logical_bytes,
            record.modified_time,
            record.is_dir,
        );
        item.deletion_authorized = record.deletion_authorized;
        Ok(item)
    }

    fn to_cleanup_review_item(&self, record: &EntryRecord) -> Result<CleanupReviewItem, String> {
        let mut item = self.classifier.build_cleanup_review_item(
            &record.path,
            record.logical_bytes,
            record.modified_time,
            record.is_dir,
            record.cleanup_bytes,
        );
        item.item.deletion_authorized = record.deletion_authorized;
        Ok(item)
    }

    fn candidates_for(&self, directory: &EntryRecord) -> Result<CandidateSet, String> {
        let Some(dir_id) = directory.dir_id else {
            return Ok(CandidateSet {
                positive: Vec::new(),
                positive_count: 0,
                positive_bytes: 0,
                positive_source_items: 0,
                zero_size_items: 0,
            });
        };
        let source_expression =
            "CASE WHEN kind = 0 THEN 1 + directories + notable_files + folded_files ELSE 1 END";
        let stats_sql = format!(
            "SELECT COUNT(*),
                    COALESCE(SUM(CASE WHEN cleanup_bytes > 0 THEN 1 ELSE 0 END), 0),
                    TOTAL(CASE WHEN cleanup_bytes > 0 THEN cleanup_bytes ELSE 0 END),
                    COALESCE(SUM(CASE WHEN cleanup_bytes > 0 THEN {source_expression} ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN cleanup_bytes <= 0 THEN {source_expression} ELSE 0 END), 0),
                    COALESCE(SUM({source_expression}), 0)
               FROM entries WHERE parent_id = ?1 AND visible = 1"
        );
        let (
            _visible_count,
            positive_count,
            positive_bytes,
            positive_source_items,
            zero_size_items,
            represented_source_items,
        ): (i64, i64, f64, i64, i64, i64) = self
            .connection
            .query_row(&stats_sql, params![dir_id], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            })
            .map_err(|error| error.to_string())?;
        let positive_count = nonnegative_i64(positive_count, "treemap positive count")?;
        let positive_bytes = nonnegative_sql_total_bytes(positive_bytes, "treemap positive bytes")?;
        let positive_source_items =
            nonnegative_i64(positive_source_items, "treemap positive source items")?;
        let zero_size_items = nonnegative_i64(zero_size_items, "treemap zero-size items")?;
        let represented_source_items =
            nonnegative_i64(represented_source_items, "treemap represented source items")?;

        let (child_folded_files, child_folded_bytes): (i64, f64) = self
            .connection
            .query_row(
                "SELECT COALESCE(SUM(folded_files), 0),
                        TOTAL(folded_bytes)
                   FROM entries
                  WHERE parent_id = ?1 AND kind = 0 AND visible = 1",
                params![dir_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|error| error.to_string())?;
        let child_folded_files = nonnegative_i64(child_folded_files, "child folded files")?;
        let child_folded_bytes =
            nonnegative_sql_total_bytes(child_folded_bytes, "child folded bytes")?;
        let direct_folded_files = directory
            .folded_files
            .checked_sub(child_folded_files)
            .ok_or_else(|| {
                format!(
                    "treemap folded-file count is inconsistent at {:?}",
                    directory.path
                )
            })?;
        let approximate_bytes = directory.estimated
            || directory.logical_bytes > MAX_EXACT_SQL_TOTAL_BYTES
            || positive_bytes > MAX_EXACT_SQL_TOTAL_BYTES
            || directory.folded_bytes > MAX_EXACT_SQL_TOTAL_BYTES
            || child_folded_bytes > MAX_EXACT_SQL_TOTAL_BYTES;
        let direct_folded_bytes = if approximate_bytes {
            directory.folded_bytes.saturating_sub(child_folded_bytes)
        } else {
            directory
                .folded_bytes
                .checked_sub(child_folded_bytes)
                .ok_or_else(|| {
                    format!(
                        "treemap folded-byte total is inconsistent at {:?}",
                        directory.path
                    )
                })?
        };

        let folded_candidate = direct_folded_files > 0 && direct_folded_bytes > 0;
        let represented_bytes = if approximate_bytes {
            positive_bytes
                .saturating_add(direct_folded_bytes)
                .min(i64::MAX as u64)
        } else {
            positive_bytes
                .checked_add(direct_folded_bytes)
                .ok_or_else(|| {
                    format!(
                        "treemap represented-byte total overflow at {:?}",
                        directory.path
                    )
                })?
        };
        let remainder_bytes = if approximate_bytes {
            directory.logical_bytes.saturating_sub(represented_bytes)
        } else {
            directory
                .logical_bytes
                .checked_sub(represented_bytes)
                .ok_or_else(|| {
                    format!(
                        "treemap logical-byte total is inconsistent at {:?}",
                        directory.path
                    )
                })?
        };
        let remainder_candidate = remainder_bytes > 0;
        let synthetic_positive_count = u64::from(folded_candidate)
            .checked_add(u64::from(remainder_candidate))
            .ok_or_else(|| format!("treemap candidate count overflow at {:?}", directory.path))?;
        let total_positive_count = positive_count
            .checked_add(synthetic_positive_count)
            .ok_or_else(|| format!("treemap positive count overflow at {:?}", directory.path))?;
        let total_positive_bytes = if approximate_bytes {
            positive_bytes
                .saturating_add(if folded_candidate {
                    direct_folded_bytes
                } else {
                    0
                })
                .saturating_add(if remainder_candidate {
                    remainder_bytes
                } else {
                    0
                })
                .min(i64::MAX as u64)
        } else {
            positive_bytes
                .checked_add(if folded_candidate {
                    direct_folded_bytes
                } else {
                    0
                })
                .and_then(|value| {
                    value.checked_add(if remainder_candidate {
                        remainder_bytes
                    } else {
                        0
                    })
                })
                .ok_or_else(|| {
                    format!(
                        "treemap positive-byte total overflow at {:?}",
                        directory.path
                    )
                })?
        };
        let total_positive_source_items = positive_source_items
            .checked_add(if folded_candidate {
                direct_folded_files
            } else {
                0
            })
            .and_then(|value| value.checked_add(u64::from(remainder_candidate)))
            .ok_or_else(|| {
                format!(
                    "treemap positive source-item count overflow at {:?}",
                    directory.path
                )
            })?;
        let represented_items = represented_source_items
            .checked_add(if folded_candidate {
                direct_folded_files
            } else {
                0
            })
            .and_then(|value| value.checked_add(u64::from(remainder_candidate)))
            .ok_or_else(|| {
                format!(
                    "treemap represented-item count overflow at {:?}",
                    directory.path
                )
            })?;
        let expected_items = directory
            .directories
            .checked_add(directory.notable_files)
            .and_then(|value| value.checked_add(directory.folded_files))
            .ok_or_else(|| format!("treemap source-item count overflow at {:?}", directory.path))?;
        let omitted_items = expected_items
            .checked_sub(represented_items)
            .ok_or_else(|| {
                format!(
                    "treemap represented-item count is inconsistent at {:?}",
                    directory.path
                )
            })?;
        let zero_size_items = zero_size_items
            .checked_add(omitted_items)
            .ok_or_else(|| format!("treemap zero-size count overflow at {:?}", directory.path))?;

        let has_visible_children_expr = if self.subtree_mask_valid {
            "(entries.subtree_mask & 3) != 0"
        } else {
            "EXISTS (
                SELECT 1 FROM entries child
                 WHERE child.parent_id = entries.dir_id
                   AND child.visible = 1
            )"
        };
        let mut statement = self
            .connection
            .prepare(&format!(
                "SELECT {ENTRY_COLUMNS},
                        {has_visible_children_expr} AS has_visible_children
                   FROM entries
                  WHERE parent_id = ?1 AND visible = 1 AND cleanup_bytes > 0
                  ORDER BY cleanup_bytes DESC, name ASC
                  LIMIT ?2"
            ))
            .map_err(|error| error.to_string())?;
        let limit = sql_i64(
            TreemapDetail::High.config().children_per_folder,
            "treemap child limit",
        )?;
        let rows = statement
            .query_map(params![dir_id, limit], raw_entry_with_children_from_row)
            .map_err(|error| error.to_string())?;
        let mut positive = Vec::new();
        for row in rows {
            let record = decode_entry_with_children(
                row.map_err(|error| error.to_string())?,
                &self.root_path,
            )?;
            let source_items = self.source_items(&record)?;
            positive.push(Candidate {
                path: record.path.clone(),
                name: path_name(&record.path),
                kind: if record.is_dir {
                    CandidateKind::Dir
                } else {
                    CandidateKind::File
                },
                logical_bytes: if record.is_dir {
                    record.logical_bytes
                } else {
                    record.cleanup_bytes
                },
                verdict: if record.verdict_safe {
                    "safe".to_owned()
                } else {
                    "review".to_owned()
                },
                has_children: record.has_visible_children || record.folded_files > 0,
                directory: record.is_dir.then_some(record),
                source_items,
            });
        }

        if folded_candidate {
            positive.push(Candidate {
                path: format!("{}\u{0}folded-files", directory.path),
                name: format!("[{} folded files]", grouped_number(direct_folded_files)),
                kind: CandidateKind::Aggregate,
                logical_bytes: direct_folded_bytes,
                verdict: "other".to_owned(),
                directory: None,
                source_items: direct_folded_files,
                has_children: false,
            });
        }
        if remainder_candidate {
            positive.push(Candidate {
                path: format!("{}\u{0}rollup-remainder", directory.path),
                name: "Other files in folder".to_owned(),
                kind: CandidateKind::Aggregate,
                logical_bytes: remainder_bytes,
                verdict: "other".to_owned(),
                directory: None,
                source_items: 1,
                has_children: false,
            });
        }
        positive.sort_by(candidate_order);

        Ok(CandidateSet {
            positive,
            positive_count: total_positive_count,
            positive_bytes: total_positive_bytes,
            positive_source_items: total_positive_source_items,
            zero_size_items,
        })
    }

    fn source_items(&self, directory: &EntryRecord) -> Result<u64, String> {
        1_u64
            .checked_add(directory.directories)
            .and_then(|value| value.checked_add(directory.notable_files))
            .and_then(|value| value.checked_add(directory.folded_files))
            .ok_or_else(|| format!("treemap source count overflow at {:?}", directory.path))
    }

    fn layout_directory(
        &self,
        root: &EntryRecord,
        root_bounds: Bounds,
        root_depth: u64,
        config: TreemapConfig,
        cells: &mut Vec<HierarchicalTreemapCell>,
        hidden_items: &mut u64,
    ) -> Result<(), String> {
        let mut queue = std::collections::VecDeque::new();
        queue.push_back((root.clone(), root_bounds, root_depth, 0_u64));

        while let Some((directory, bounds, depth, pending_descendants)) = queue.pop_front() {
            if cells.len() as u64 >= config.max_cells {
                add_hidden_items(hidden_items, pending_descendants)?;
                continue;
            }
            let candidates = self.candidates_for(&directory)?;
            add_hidden_items(hidden_items, candidates.zero_size_items)?;
            if candidates.positive_count == 0 {
                continue;
            }

            let remaining_budget = config.max_cells.saturating_sub(cells.len() as u64);
            let mut visible_limit = config
                .children_per_folder
                .min(remaining_budget)
                .min(candidates.positive_count);
            if visible_limit < candidates.positive_count && visible_limit == remaining_budget {
                visible_limit = visible_limit.saturating_sub(1);
            }
            let visible_limit = usize::try_from(visible_limit).unwrap_or(usize::MAX);
            let visible = candidates.positive.iter().take(visible_limit);
            let approximate_visible =
                directory.estimated || candidates.positive_bytes > MAX_EXACT_SQL_TOTAL_BYTES;
            let visible_bytes = if approximate_visible {
                visible
                    .clone()
                    .map(|candidate| candidate.logical_bytes)
                    .fold(0_u64, |total, value| {
                        total.saturating_add(value).min(i64::MAX as u64)
                    })
            } else {
                visible
                    .clone()
                    .map(|candidate| candidate.logical_bytes)
                    .try_fold(0_u64, |total, value| {
                        total
                            .checked_add(value)
                            .ok_or_else(|| "treemap visible-byte total overflow".to_owned())
                    })?
            };
            let visible_source_items = visible
                .clone()
                .map(|candidate| candidate.source_items)
                .try_fold(0_u64, |total, value| {
                    total
                        .checked_add(value)
                        .ok_or_else(|| "treemap visible source-item count overflow".to_owned())
                })?;
            let omitted_bytes = if approximate_visible {
                candidates.positive_bytes.saturating_sub(visible_bytes)
            } else {
                candidates
                    .positive_bytes
                    .checked_sub(visible_bytes)
                    .ok_or_else(|| "treemap visible-byte total is inconsistent".to_owned())?
            };
            let omitted_source_items = candidates
                .positive_source_items
                .checked_sub(visible_source_items)
                .ok_or_else(|| "treemap visible source-item count is inconsistent".to_owned())?;
            add_hidden_items(hidden_items, omitted_source_items)?;

            let mut layout_candidates = candidates
                .positive
                .iter()
                .take(visible_limit)
                .cloned()
                .collect::<Vec<_>>();
            if omitted_bytes > 0 {
                layout_candidates.push(Candidate {
                    path: format!("{}\u{0}detail-threshold", directory.path),
                    name: "Below detail threshold".to_owned(),
                    kind: CandidateKind::Aggregate,
                    logical_bytes: omitted_bytes,
                    verdict: "other".to_owned(),
                    directory: None,
                    source_items: 0,
                    has_children: false,
                });
            }

            let layout_items = layout_candidates
                .iter()
                .map(|candidate| LayoutItem {
                    path: candidate.path.clone(),
                    size: candidate.logical_bytes,
                    area: 0.0,
                })
                .collect::<Vec<_>>();
            let rects = squarify(layout_items, bounds.width, bounds.height);
            for rect in rects {
                let Some(candidate) = layout_candidates
                    .iter()
                    .find(|candidate| candidate.path == rect.path)
                else {
                    continue;
                };
                if cells.len() as u64 >= config.max_cells {
                    add_hidden_items(hidden_items, candidate.source_items)?;
                    continue;
                }

                let width = (rect.width - TREEMAP_CELL_GAP).max(0.0);
                let height = (rect.height - TREEMAP_CELL_GAP).max(0.0);
                let area = width * height;
                let has_children = candidate.has_children;
                if area < config.minimum_area
                    || width < 4.0
                    || height < 4.0
                    || (has_children
                        && (width < TREEMAP_FOLDER_HEADER_HEIGHT
                            || height < TREEMAP_FOLDER_HEADER_HEIGHT))
                {
                    add_hidden_items(hidden_items, candidate.source_items)?;
                    continue;
                }

                let (kind, verdict) = match candidate.kind {
                    CandidateKind::Dir => ("dir", candidate.verdict.clone()),
                    CandidateKind::File => ("file", candidate.verdict.clone()),
                    CandidateKind::Aggregate => ("aggregate", "other".to_owned()),
                };
                let cell = HierarchicalTreemapCell {
                    path: candidate.path.clone(),
                    parent_path: directory.path.clone(),
                    name: candidate.name.clone(),
                    kind: kind.to_owned(),
                    logical_bytes: candidate.logical_bytes,
                    depth,
                    verdict,
                    has_children,
                    x: bounds.x + rect.x,
                    y: bounds.y + rect.y,
                    width,
                    height,
                };
                cells.push(cell);

                if candidate.kind == CandidateKind::Aggregate {
                    add_hidden_items(hidden_items, candidate.source_items)?;
                    continue;
                }
                let Some(child_directory) = candidate.directory.as_ref() else {
                    continue;
                };
                let descendant_items = hidden_candidate_items(candidate.source_items)?;
                if !has_children {
                    add_hidden_items(hidden_items, descendant_items)?;
                    continue;
                }
                if width >= 92.0 && height >= 58.0 {
                    queue.push_back((
                        child_directory.clone(),
                        Bounds {
                            x: bounds.x + rect.x + TREEMAP_CELL_GAP,
                            y: bounds.y + rect.y + TREEMAP_FOLDER_HEADER_HEIGHT,
                            width: (width - TREEMAP_CELL_GAP * 2.0).max(0.0),
                            height: (height - TREEMAP_FOLDER_HEADER_HEIGHT - TREEMAP_CELL_GAP)
                                .max(0.0),
                        },
                        depth
                            .checked_add(1)
                            .ok_or_else(|| "treemap depth overflow".to_owned())?,
                        descendant_items,
                    ));
                } else {
                    add_hidden_items(hidden_items, descendant_items)?;
                }
            }
        }
        Ok(())
    }

    fn ancestors(&self, root: &EntryRecord) -> Result<Vec<TreemapAncestor>, String> {
        let mut ancestors = Vec::new();
        let mut cursor = Some(root.path.clone());
        let mut visited = HashSet::new();
        while let Some(path) = cursor {
            if !visited.insert(path.clone()) {
                return Err("scan store directory parents contain a cycle".to_owned());
            }
            let Some(record) = self.entry(&path)? else {
                break;
            };
            if !record.is_dir {
                break;
            }
            ancestors.push(TreemapAncestor {
                path: path.clone(),
                name: path_name(&path),
            });
            cursor = record.parent_path;
        }
        ancestors.reverse();
        Ok(ancestors)
    }
}

const SELECTED_ENTRY_COLUMNS: &str =
    "entries.path, entries.parent_path, entries.kind, entries.visible,
        entries.logical_bytes, entries.cleanup_bytes, entries.allocated_bytes,
        entries.modified_epoch, entries.is_symlink, entries.duplicate_link,
        entries.counts_toward_unique, entries.directory_complete, entries.estimated,
        entries.notable_files, entries.directories, entries.folded_files,
        entries.folded_bytes, entries.unknown_gaps, entries.verdict,
        entries.large, entries.stale, entries.deletion_authorized,
        entries.dir_id, entries.parent_id, entries.name, entries.subtree_mask";

/// Builds the selection expression. Explicit includes drive their own branch,
/// so one small include never scans the whole entries table. The filter branch
/// exists only when the selection has matching filters, and it receives a
/// concrete predicate so the planner can pick a partial index.
fn selection_normalized_cte(predicate: Option<&str>, index_hint: Option<&str>) -> String {
    let excluded_cte = if predicate.is_some() {
        "excluded(path, dir_id) AS (
             SELECT entries.path, entries.dir_id
               FROM temp.selection_excludes requested
              CROSS JOIN entries ON requested.path = entries.path
              WHERE entries.visible = 1
             UNION
             SELECT child.path, child.dir_id
               FROM excluded parent
              CROSS JOIN entries child ON child.parent_id = parent.dir_id
              WHERE parent.dir_id IS NOT NULL
                AND child.visible = 1
         ),
         "
    } else {
        ""
    };
    let index_hint = index_hint
        .map(|name| format!(" INDEXED BY {name}"))
        .unwrap_or_default();
    let filter_branch = match predicate {
        Some(predicate) => format!(
            " UNION
             SELECT {SELECTED_ENTRY_COLUMNS}
               FROM entries{index_hint}
              WHERE entries.visible = 1
                AND entries.deletion_authorized = 1
                AND ({predicate})
                AND NOT EXISTS (
                    SELECT 1 FROM excluded
                     WHERE excluded.path = entries.path
                )"
        ),
        None => String::new(),
    };
    format!(
        "WITH RECURSIVE
         included(path, dir_id) AS (
             SELECT entries.path, entries.dir_id
               FROM temp.selection_includes requested
              CROSS JOIN entries ON requested.path = entries.path
              WHERE entries.visible = 1
                AND entries.deletion_authorized = 1
             UNION
             SELECT child.path, child.dir_id
               FROM included parent
              CROSS JOIN entries child ON child.parent_id = parent.dir_id
              WHERE parent.dir_id IS NOT NULL
                AND child.visible = 1
                AND child.deletion_authorized = 1
         ),
         {excluded_cte}selected AS (
             SELECT {SELECTED_ENTRY_COLUMNS}
               FROM included
              CROSS JOIN entries ON entries.path = included.path
              WHERE entries.visible = 1
                AND entries.deletion_authorized = 1{filter_branch}
         ),
         ancestors(selected_path, ancestor_path) AS (
             SELECT selected.path, selected.parent_path
               FROM selected
              WHERE selected.parent_path IS NOT NULL
             UNION
             SELECT ancestors.selected_path, entries.parent_path
               FROM ancestors
               JOIN entries ON entries.path = ancestors.ancestor_path
              WHERE ancestors.ancestor_path IS NOT NULL
                AND entries.parent_path IS NOT NULL
         ),
         normalized AS (
             SELECT selected.*
               FROM selected
              WHERE NOT EXISTS (
                  SELECT 1
                    FROM ancestors
                    JOIN selected ancestor_entry
                      ON ancestor_entry.path = ancestors.ancestor_path
                   WHERE ancestors.selected_path = selected.path
              )
         )"
    )
}

#[cfg(test)]
fn selection_summary(
    connection: &Connection,
    predicate: Option<&str>,
    index_hint: Option<&str>,
) -> Result<ResultSelectionSummary, String> {
    let sql = format!(
        "{}\n         SELECT COUNT(*), TOTAL(cleanup_bytes),
                COALESCE(SUM(CASE WHEN kind = 0 THEN 1 ELSE 0 END), 0)
           FROM normalized",
        selection_normalized_cte(predicate, index_hint)
    );
    let (selected_count, estimated_cleanup_bytes, folder_count): (i64, f64, i64) = connection
        .query_row(&sql, [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .map_err(|error| error.to_string())?;
    Ok(ResultSelectionSummary {
        selected_count: nonnegative_i64(selected_count, "selection count")?,
        estimated_cleanup_bytes: nonnegative_sql_total_bytes(
            estimated_cleanup_bytes,
            "selection cleanup estimate",
        )?,
        folder_count: nonnegative_i64(folder_count, "selection folder count")?,
    })
}

/// A selection with no filters and no included paths selects nothing. The
/// excluded paths only subtract from filter matches, so they cannot make an
/// otherwise-empty selection select anything.
fn selection_is_empty(selection: &ResultSelection) -> bool {
    selection.matching_filters.is_empty() && selection.included_paths.is_empty()
}

fn empty_selection_summary() -> ResultSelectionSummary {
    ResultSelectionSummary {
        selected_count: 0,
        estimated_cleanup_bytes: 0,
        folder_count: 0,
    }
}

fn unselected_selection_statuses(paths: &[String]) -> Vec<ResultSelectionStatus> {
    paths
        .iter()
        .map(|path| ResultSelectionStatus {
            path: path.clone(),
            state: "unselected".to_owned(),
            included_by_path: None,
            included_by_name: None,
        })
        .collect()
}

fn tree_selection_status_row(
    path: &str,
    state: &str,
    included_by_path: Option<String>,
) -> ResultTreeSelectionStatus {
    let included_by_name = included_by_path.as_deref().map(path_name);
    ResultTreeSelectionStatus {
        path: path.to_owned(),
        state: state.to_owned(),
        included_by_path,
        included_by_name,
    }
}

fn validate_selection_inputs(
    selection: &ResultSelection,
    requested_paths: &[String],
) -> Result<(), String> {
    for path in selection
        .included_paths
        .iter()
        .chain(selection.excluded_paths.iter())
        .chain(requested_paths.iter())
    {
        validate_metadata_path(path, "selection path")?;
    }
    Ok(())
}

/// Concrete SQL predicate for the matching filters, or `None` when no filter
/// participates. A concrete predicate lets SQLite use the verdict index instead
/// of re-evaluating a correlated `EXISTS` over the filter rows for every entry.
fn selection_predicate(selection: &ResultSelection) -> Option<String> {
    if selection.matching_filters.is_empty() {
        return None;
    }
    if selection.matching_filters.contains(&ResultFilter::All) {
        return Some("1 = 1".to_owned());
    }
    let mut conditions = Vec::new();
    for filter in &selection.matching_filters {
        let condition = match filter {
            ResultFilter::All => "1 = 1",
            ResultFilter::Safe => "entries.verdict = 1",
            ResultFilter::Review => "entries.verdict = 0",
            ResultFilter::Large => "entries.large = 1",
            ResultFilter::Stale => "entries.stale = 1",
        };
        if !conditions.contains(&condition) {
            conditions.push(condition);
        }
    }
    Some(conditions.join(" OR "))
}

/// Dedicated path-ordered flag index for one filter, when the store has one.
/// The planner does not always choose it for the compound selection, so the
/// filter branch names it explicitly. Stores without the index keep the
/// correct fallback plan.
fn selection_index_hint(
    connection: &Connection,
    selection: &ResultSelection,
) -> Result<Option<&'static str>, String> {
    let [filter] = selection.matching_filters.as_slice() else {
        return Ok(None);
    };
    let name = match filter {
        ResultFilter::Safe | ResultFilter::Review => "entries_visible_verdict_path",
        ResultFilter::Large => "entries_visible_large_path",
        ResultFilter::Stale => "entries_visible_stale_path",
        ResultFilter::All => return Ok(None),
    };
    let exists: i64 = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'index' AND name = ?1)",
            params![name],
            |row| row.get(0),
        )
        .map_err(|error| error.to_string())?;
    Ok((exists != 0).then_some(name))
}

fn with_selection_expression<T>(
    connection: &Connection,
    selection: &ResultSelection,
    requested_paths: &[String],
    action: impl FnOnce(&Connection) -> Result<T, String>,
) -> Result<T, String> {
    validate_selection_inputs(selection, requested_paths)?;
    connection
        .execute_batch(
            "DROP TABLE IF EXISTS temp.selection_includes;
             DROP TABLE IF EXISTS temp.selection_excludes;
             DROP TABLE IF EXISTS temp.selection_requested;
             CREATE TEMP TABLE selection_includes (
               path TEXT PRIMARY KEY
             ) WITHOUT ROWID;
             CREATE TEMP TABLE selection_excludes (
               path TEXT PRIMARY KEY
             ) WITHOUT ROWID;
             CREATE TEMP TABLE selection_requested (
               path TEXT PRIMARY KEY
             ) WITHOUT ROWID;",
        )
        .map_err(|error| error.to_string())?;

    let population = (|| {
        let transaction = connection
            .unchecked_transaction()
            .map_err(|error| error.to_string())?;
        {
            let mut includes = transaction
                .prepare("INSERT OR IGNORE INTO temp.selection_includes(path) VALUES (?1)")
                .map_err(|error| error.to_string())?;
            for path in &selection.included_paths {
                includes
                    .execute(params![path])
                    .map_err(|error| error.to_string())?;
            }
        }
        {
            let mut excludes = transaction
                .prepare("INSERT OR IGNORE INTO temp.selection_excludes(path) VALUES (?1)")
                .map_err(|error| error.to_string())?;
            for path in &selection.excluded_paths {
                excludes
                    .execute(params![path])
                    .map_err(|error| error.to_string())?;
            }
        }
        {
            let mut requested = transaction
                .prepare("INSERT OR IGNORE INTO temp.selection_requested(path) VALUES (?1)")
                .map_err(|error| error.to_string())?;
            for path in requested_paths {
                requested
                    .execute(params![path])
                    .map_err(|error| error.to_string())?;
            }
        }
        transaction.commit().map_err(|error| error.to_string())
    })();

    let result = match population {
        Ok(()) => action(connection),
        Err(error) => Err(error),
    };
    let cleanup = connection
        .execute_batch(
            "DROP TABLE IF EXISTS temp.selection_includes;
             DROP TABLE IF EXISTS temp.selection_excludes;
             DROP TABLE IF EXISTS temp.selection_requested;",
        )
        .map_err(|error| error.to_string());

    match (result, cleanup) {
        (Ok(value), Ok(())) => Ok(value),
        (Ok(_), Err(error)) => Err(format!("failed to clear selection clauses: {error}")),
        (Err(error), Ok(())) => Err(error),
        (Err(error), Err(cleanup_error)) => Err(format!(
            "{error}; failed to clear selection clauses: {cleanup_error}"
        )),
    }
}

fn review_normalized_cte() -> &'static str {
    "WITH RECURSIVE
    requested(path) AS (
        SELECT path FROM temp.selected_paths
    ),
     selected AS (
         SELECT DISTINCT entries.path, entries.parent_path, entries.kind, entries.visible,
                entries.logical_bytes, entries.cleanup_bytes, entries.allocated_bytes,
                entries.modified_epoch, entries.is_symlink, entries.duplicate_link,
                entries.counts_toward_unique, entries.directory_complete, entries.estimated,
                entries.notable_files, entries.directories, entries.folded_files,
                entries.folded_bytes, entries.unknown_gaps, entries.verdict,
                entries.large, entries.stale, entries.deletion_authorized,
                entries.dir_id, entries.parent_id, entries.name, entries.subtree_mask,
                entries.permanent_safe, entries.category_index
           FROM entries
           JOIN requested ON requested.path = entries.path
          WHERE entries.visible = 1
    ),
    ancestors(selected_path, ancestor_path, seen) AS (
        SELECT selected.path, selected.parent_path,
               char(0) || selected.path || char(0)
          FROM selected
         WHERE selected.parent_path IS NOT NULL
        UNION ALL
        SELECT ancestors.selected_path, entries.parent_path,
               ancestors.seen || entries.path || char(0)
          FROM ancestors
          JOIN entries ON entries.path = ancestors.ancestor_path
         WHERE ancestors.ancestor_path IS NOT NULL
           AND instr(ancestors.seen, char(0) || entries.path || char(0)) = 0
    ),
    normalized AS (
        SELECT selected.*
          FROM selected
         WHERE NOT EXISTS (
             SELECT 1
               FROM ancestors
               JOIN requested ON requested.path = ancestors.ancestor_path
               JOIN entries ancestor_entry
                 ON ancestor_entry.path = ancestors.ancestor_path
                AND ancestor_entry.visible = 1
              WHERE ancestors.selected_path = selected.path
         )
     )"
}

struct ReviewGroupSummary {
    total: u64,
    estimated_bytes: u64,
    has_review_items: bool,
    permanent_allowed: bool,
    categories: Vec<CleanupReviewCategorySummary>,
}

fn summarize_normalized_review_groups(
    connection: &Connection,
    classifier: &Classifier,
    subtree_mask_valid: bool,
) -> Result<ReviewGroupSummary, String> {
    let sql = format!(
        "{}\n         SELECT category_index,
                verdict,
                COUNT(*),
                TOTAL(cleanup_bytes),
                MIN(permanent_safe),
                MAX(CASE WHEN kind = 0 AND (subtree_mask & 2) != 0 THEN 1 ELSE 0 END)
           FROM normalized
          GROUP BY category_index, verdict",
        review_normalized_cte()
    );
    query_review_group_summary(connection, &sql, classifier, subtree_mask_valid)
}

fn summarize_review_table_groups(
    connection: &Connection,
    table: &str,
    classifier: &Classifier,
    subtree_mask_valid: bool,
) -> Result<ReviewGroupSummary, String> {
    let sql = format!(
        "SELECT category_index,
                verdict,
                COUNT(*),
                TOTAL(cleanup_bytes),
                MIN(permanent_safe),
                MAX(CASE WHEN kind = 0 AND (subtree_mask & 2) != 0 THEN 1 ELSE 0 END)
           FROM {table}
          GROUP BY category_index, verdict"
    );
    query_review_group_summary(connection, &sql, classifier, subtree_mask_valid)
}

fn query_review_group_summary(
    connection: &Connection,
    sql: &str,
    classifier: &Classifier,
    subtree_mask_valid: bool,
) -> Result<ReviewGroupSummary, String> {
    let mut statement = connection.prepare(sql).map_err(|error| error.to_string())?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, Option<i64>>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, f64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })
        .map_err(|error| error.to_string())?;

    let mut total = 0_u64;
    let mut estimated_bytes = 0_u64;
    let mut has_review_items = false;
    let mut has_permanent_ineligible = false;
    let mut merged: std::collections::HashMap<(String, bool, String), (u64, u64)> =
        std::collections::HashMap::new();

    for row in rows {
        let (category_index, verdict_num, count_raw, bytes_raw, min_perm, has_review_subtree) =
            row.map_err(|error| error.to_string())?;
        let count = nonnegative_i64(count_raw, "cleanup review category count")?;
        let bytes = nonnegative_sql_total_bytes(bytes_raw, "cleanup review category bytes")?;
        total = total
            .checked_add(count)
            .ok_or_else(|| "cleanup review total overflow".to_owned())?;
        estimated_bytes = estimated_bytes.saturating_add(bytes).min(i64::MAX as u64);
        if verdict_num == 0 || (subtree_mask_valid && has_review_subtree != 0) {
            has_review_items = true;
        }
        if min_perm == 0 {
            has_permanent_ineligible = true;
        }
        let category = category_index
            .and_then(|idx| usize::try_from(idx).ok())
            .and_then(|idx| classifier.category_by_index(idx));
        let (label, is_categorized) = match category {
            Some(item) => (item.label.clone(), true),
            None => ("Uncategorized".to_owned(), false),
        };
        let verdict = if verdict_num == 1 { "safe" } else { "review" }.to_owned();
        let entry = merged
            .entry((label, is_categorized, verdict))
            .or_insert((0, 0));
        entry.0 = entry
            .0
            .checked_add(count)
            .ok_or_else(|| "cleanup review category count overflow".to_owned())?;
        entry.1 = entry.1.saturating_add(bytes).min(i64::MAX as u64);
    }

    let mut categories: Vec<CleanupReviewCategorySummary> = merged
        .into_iter()
        .map(
            |((label, is_categorized, verdict), (count, bytes))| CleanupReviewCategorySummary {
                label,
                is_categorized,
                verdict,
                count,
                estimated_bytes: bytes,
            },
        )
        .collect();
    categories.sort_by(|left, right| {
        right
            .estimated_bytes
            .cmp(&left.estimated_bytes)
            .then_with(|| left.label.cmp(&right.label))
            .then_with(|| left.verdict.cmp(&right.verdict))
    });

    Ok(ReviewGroupSummary {
        total,
        estimated_bytes,
        has_review_items,
        permanent_allowed: total > 0 && !has_review_items && !has_permanent_ineligible,
        categories,
    })
}

fn requested_path_count(paths: &[String]) -> Result<u64, String> {
    u64::try_from(paths.len()).map_err(|_| "requested path count exceeds u64".to_owned())
}

fn with_selected_paths<T>(
    connection: &Connection,
    paths: &[String],
    action: impl FnOnce(&Connection) -> Result<T, String>,
) -> Result<T, String> {
    connection
        .execute_batch(
            "DROP TABLE IF EXISTS temp.selected_paths;
             CREATE TEMP TABLE selected_paths (
               path TEXT PRIMARY KEY
             ) WITHOUT ROWID;",
        )
        .map_err(|error| error.to_string())?;

    let population = (|| {
        let transaction = connection
            .unchecked_transaction()
            .map_err(|error| error.to_string())?;
        {
            let mut statement = transaction
                .prepare("INSERT OR IGNORE INTO temp.selected_paths(path) VALUES (?1)")
                .map_err(|error| error.to_string())?;
            for path in paths {
                statement
                    .execute(params![path])
                    .map_err(|error| error.to_string())?;
            }
        }
        transaction.commit().map_err(|error| error.to_string())
    })();

    let result = match population {
        Ok(()) => action(connection),
        Err(error) => Err(error),
    };
    let cleanup = connection
        .execute_batch("DROP TABLE IF EXISTS temp.selected_paths;")
        .map_err(|error| error.to_string());

    match (result, cleanup) {
        (Ok(value), Ok(())) => Ok(value),
        (Ok(_), Err(error)) => Err(format!("failed to clear selected paths: {error}")),
        (Err(error), Ok(())) => Err(error),
        (Err(error), Err(cleanup_error)) => Err(format!(
            "{error}; failed to clear selected paths: {cleanup_error}"
        )),
    }
}

fn raw_entry_from_row(row: &Row<'_>) -> rusqlite::Result<RawEntryRecord> {
    Ok(RawEntryRecord {
        path: row.get(0)?,
        parent_path: row.get(1)?,
        kind: row.get(2)?,
        visible: row.get(3)?,
        logical_bytes: row.get(4)?,
        cleanup_bytes: row.get(5)?,
        allocated_bytes: row.get(6)?,
        modified_time: row.get(7)?,
        is_symlink: row.get(8)?,
        duplicate_link: row.get(9)?,
        counts_toward_unique: row.get(10)?,
        directory_complete: row.get(11)?,
        estimated: row.get(12)?,
        notable_files: row.get(13)?,
        directories: row.get(14)?,
        folded_files: row.get(15)?,
        folded_bytes: row.get(16)?,
        unknown_gaps: row.get(17)?,
        verdict: row.get(18)?,
        large: row.get(19)?,
        stale: row.get(20)?,
        deletion_authorized: row.get(21)?,
        dir_id: row.get(22)?,
        parent_id: row.get(23)?,
        name: row.get(24)?,
        subtree_mask: row.get(25)?,
    })
}

fn raw_entry_with_children_from_row(row: &Row<'_>) -> rusqlite::Result<(RawEntryRecord, i64)> {
    Ok((raw_entry_from_row(row)?, row.get(26)?))
}

fn raw_tree_entry_from_row(
    row: &Row<'_>,
) -> rusqlite::Result<(RawEntryRecord, i64, i64, i64, Option<String>)> {
    Ok((
        raw_entry_from_row(row)?,
        row.get(26)?,
        row.get(27)?,
        row.get(28)?,
        row.get(29)?,
    ))
}

fn join_child_path(parent_path: &str, name: &str) -> String {
    let separator = if parent_path.contains('\\') && !parent_path.contains('/') {
        '\\'
    } else {
        '/'
    };
    let mut joined = String::with_capacity(parent_path.len() + 1 + name.len());
    joined.push_str(parent_path);
    if !parent_path.ends_with(separator) {
        joined.push(separator);
    }
    joined.push_str(name);
    joined
}

fn validate_entry_paths(
    path: &str,
    parent_path: Option<&str>,
    root_path: &str,
) -> Result<(), String> {
    validate_metadata_path(path, "entry path")?;
    if path == root_path {
        if parent_path.is_some() {
            return Err("scan store root entry has a parent path".to_owned());
        }
        return Ok(());
    }
    let parent_path = parent_path
        .ok_or_else(|| format!("scan store non-root entry has no parent path: {path}"))?;
    validate_parent_path(path, Some(parent_path))
}

fn decode_entry(raw: RawEntryRecord, root_path: &str) -> Result<EntryRecord, String> {
    decode_entry_with_parent(raw, root_path, None)
}

fn decode_entry_with_parent(
    raw: RawEntryRecord,
    root_path: &str,
    known_parent_path: Option<&str>,
) -> Result<EntryRecord, String> {
    let (path, parent_path) = match (raw.path, raw.parent_path) {
        (Some(path), parent_path) => (path, parent_path),
        (None, Some(parent)) => (join_child_path(&parent, &raw.name), Some(parent)),
        (None, None) => {
            let parent = known_parent_path.ok_or_else(|| {
                format!("scan store folded entry has no parent path: {}", raw.name)
            })?;
            (join_child_path(parent, &raw.name), Some(parent.to_owned()))
        }
    };
    validate_entry_paths(&path, parent_path.as_deref(), root_path)?;
    let visible = decode_bool(raw.visible, "visibility")?;
    let verdict_safe = decode_bool(raw.verdict, "verdict")?;
    let large = decode_bool(raw.large, "large flag")?;
    let stale = decode_bool(raw.stale, "stale flag")?;
    let is_symlink = decode_bool(raw.is_symlink, "symlink flag")?;
    let duplicate_link = decode_bool(raw.duplicate_link, "duplicate-link flag")?;
    let counts_toward_unique = decode_bool(raw.counts_toward_unique, "unique-count flag")?;
    let directory_complete = decode_bool(raw.directory_complete, "directory completeness")?;
    let estimated = decode_bool(raw.estimated, "estimate flag")?;
    let deletion_authorized = decode_bool(raw.deletion_authorized, "deletion authorization")?;
    let subtree_mask = u8::try_from(raw.subtree_mask)
        .map_err(|_| format!("scan store has invalid subtree mask {}", raw.subtree_mask))?;
    Ok(EntryRecord {
        dir_id: raw.dir_id,
        parent_id: raw.parent_id,
        name: raw.name,
        subtree_mask,
        path,
        parent_path,
        is_dir: decode_kind(raw.kind)?,
        visible,
        logical_bytes: nonnegative_i64(raw.logical_bytes, "logical bytes")?,
        cleanup_bytes: nonnegative_i64(raw.cleanup_bytes, "cleanup bytes")?,
        allocated_bytes: raw
            .allocated_bytes
            .map(|value| nonnegative_i64(value, "allocated bytes"))
            .transpose()?,
        allocated_known: raw.allocated_bytes.is_some(),
        modified_time: raw.modified_time,
        is_symlink,
        duplicate_link,
        counts_toward_unique,
        directory_complete,
        estimated,
        verdict_safe,
        large,
        stale,
        deletion_authorized,
        notable_files: nonnegative_i64(raw.notable_files, "notable files")?,
        directories: nonnegative_i64(raw.directories, "directories")?,
        folded_files: nonnegative_i64(raw.folded_files, "folded files")?,
        folded_bytes: nonnegative_i64(raw.folded_bytes, "folded bytes")?,
        unknown_gaps: nonnegative_i64(raw.unknown_gaps, "unknown gaps")?,
        has_visible_children: false,
        selection_selected: false,
        selection_mixed: false,
        selection_root: None,
    })
}

fn decode_entry_with_children(
    (raw, has_children): (RawEntryRecord, i64),
    root_path: &str,
) -> Result<EntryRecord, String> {
    let mut entry = decode_entry(raw, root_path)?;
    entry.has_visible_children = decode_bool(has_children, "visible child flag")?;
    Ok(entry)
}

fn decode_kind(value: i64) -> Result<bool, String> {
    match value {
        0 => Ok(true),
        1 => Ok(false),
        _ => Err(format!("scan store has invalid entry kind {value}")),
    }
}

fn decode_bool(value: i64, label: &str) -> Result<bool, String> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(format!("scan store has invalid {label} value {value}")),
    }
}

const MAX_EXACT_SQL_TOTAL_BYTES: u64 = 1_u64 << 53;

fn nonnegative_i64(value: i64, label: &str) -> Result<u64, String> {
    u64::try_from(value).map_err(|_| format!("scan store has negative {label}"))
}

/// Convert a SQLite `TOTAL(...)` floating-point byte sum back to `u64` without
/// hitting SQLite's `SUM(...)` signed 64-bit integer overflow on multi-exabyte
/// sparse trees. Exact for every integer up to 2^53 (8 PiB) and saturated at
/// `i64::MAX` beyond SQLite's signed integer ceiling.
fn nonnegative_sql_total_bytes(value: f64, label: &str) -> Result<u64, String> {
    if !value.is_finite() || value < 0.0 {
        return Err(format!("scan store has negative {label}"));
    }
    if value >= i64::MAX as f64 {
        return Ok(i64::MAX as u64);
    }
    Ok(value as u64)
}

fn sql_i64(value: u64, label: &str) -> Result<i64, String> {
    i64::try_from(value).map_err(|_| format!("{label} exceeds SQLite's signed integer range"))
}

fn meta_text(connection: &Connection, key: &str) -> Result<String, String> {
    String::from_utf8(read_meta(connection, key)?)
        .map_err(|error| format!("scan store metadata '{key}' is not valid UTF-8: {error}"))
}

fn optional_meta_text(connection: &Connection, key: &str) -> Result<Option<String>, String> {
    let Some(bytes) = connection
        .query_row(
            "SELECT value FROM scan_meta WHERE key = ?1",
            params![key],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()
        .map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|error| format!("scan store metadata '{key}' is not valid UTF-8: {error}"))
}

fn meta_u64(connection: &Connection, key: &str) -> Result<u64, String> {
    let value = meta_text(connection, key)?;
    value
        .parse::<u64>()
        .map_err(|error| format!("scan store metadata '{key}' is not a u64: {error}"))
}

fn optional_meta_u64(connection: &Connection, key: &str) -> Option<u64> {
    connection
        .query_row(
            "SELECT value FROM scan_meta WHERE key = ?1",
            params![key],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()
        .ok()
        .flatten()
        .and_then(|value| String::from_utf8(value).ok())
        .and_then(|value| value.parse::<u64>().ok())
}

fn meta_i64(connection: &Connection, key: &str) -> Result<i64, String> {
    let value = meta_text(connection, key)?;
    value
        .parse::<i64>()
        .map_err(|error| format!("scan store metadata '{key}' is not an i64: {error}"))
}

fn meta_bool(connection: &Connection, key: &str) -> Result<bool, String> {
    let value = read_meta(connection, key)?;
    match value.as_slice() {
        [0] => Ok(false),
        [1] => Ok(true),
        _ => Err(format!("scan store metadata '{key}' is not a boolean byte")),
    }
}

fn path_name(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    normalized
        .split('/')
        .rfind(|segment| !segment.is_empty())
        .unwrap_or(path)
        .to_owned()
}

/// Byte-ordering range bounds covering every descendant path of `parent_path`.
///
/// The lower bound ends in an ASCII separator, so incrementing its last byte
/// yields an exclusive upper bound that is safe for a UTF-8 byte-ordering scan
/// on `entries(path)`.
fn descendant_bounds(parent_path: &str) -> Result<(String, String), String> {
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
        .ok_or_else(|| "result tree child range bound is empty".to_owned())?;
    *last = last
        .checked_add(1)
        .ok_or_else(|| "result tree child range bound overflowed".to_owned())?;
    let upper = String::from_utf8(upper_bytes)
        .map_err(|error| format!("result tree child range bound is not UTF-8: {error}"))?;
    Ok((lower, upper))
}

/// SQL predicate for one filter against the `alias` row. The caller must
/// supply the entry columns the filter needs.
fn filter_predicate_sql(filter: ResultFilter, alias: &str) -> String {
    match filter {
        ResultFilter::All => "1 = 1".to_owned(),
        ResultFilter::Safe => format!("{alias}.visible = 1 AND {alias}.verdict = 1"),
        ResultFilter::Review => format!("{alias}.visible = 1 AND {alias}.verdict = 0"),
        ResultFilter::Large => format!("{alias}.visible = 1 AND {alias}.large = 1"),
        ResultFilter::Stale => format!("{alias}.visible = 1 AND {alias}.stale = 1"),
    }
}

/// OR-combined SQL predicate for the matching filters against `alias`, or
/// `None` when no filter participates.
fn selection_conditions_sql(filters: &[ResultFilter], alias: &str) -> Option<String> {
    if filters.is_empty() {
        return None;
    }
    if filters.contains(&ResultFilter::All) {
        return Some("1 = 1".to_owned());
    }
    let mut conditions: Vec<String> = Vec::new();
    for filter in filters {
        let condition = filter_predicate_sql(*filter, alias);
        if !conditions.contains(&condition) {
            conditions.push(condition);
        }
    }
    Some(conditions.join(" OR "))
}

/// `EXISTS` a strict matching descendant of the row expression `parent_expr`.
/// The descendant range mirrors [`descendant_bounds`] in SQL. `parent_expr`
/// must be a path expression over `entries`, for example `entries.path` or a
/// bound parameter.
fn descendant_match_exists_sql(filter: ResultFilter, parent_expr: &str) -> String {
    let is_windows =
        format!("instr({parent_expr}, char(92)) > 0 AND instr({parent_expr}, '/') = 0");
    let separator = format!("(CASE WHEN {is_windows} THEN char(92) ELSE '/' END)");
    let ends_with_sep = format!("substr({parent_expr}, -1) = {separator}");
    let lower = format!(
        "(CASE WHEN {ends_with_sep} THEN {parent_expr} ELSE {parent_expr} || {separator} END)"
    );
    let upper_char = format!("(CASE WHEN {is_windows} THEN char(93) ELSE char(48) END)");
    let upper = format!(
        "(CASE WHEN {ends_with_sep}
               THEN substr({parent_expr}, 1, length({parent_expr}) - 1) || {upper_char}
               ELSE {parent_expr} || {upper_char} END)"
    );
    let predicate = filter_predicate_sql(filter, "descendant");
    format!(
        "EXISTS (SELECT 1 FROM entries descendant
                  WHERE descendant.path >= {lower}
                    AND descendant.path < {upper}
                    AND descendant.path != {parent_expr}
                    AND {predicate})"
    )
}

/// True when `candidate` is a strict descendant of `ancestor` under either
/// path separator. Used to memoize per-call negative subtree answers.
fn path_is_strict_descendant(candidate: &str, ancestor: &str) -> bool {
    candidate.len() > ancestor.len()
        && candidate.starts_with(ancestor)
        && candidate[ancestor.len()..].starts_with(['/', '\\'])
}

fn grouped_number(value: u64) -> String {
    let digits = value.to_string();
    let first_group = digits.len() % 3;
    let first_group = if first_group == 0 { 3 } else { first_group };
    let mut output = digits[..first_group].to_owned();
    let mut index = first_group;
    while index < digits.len() {
        output.push(',');
        output.push_str(&digits[index..index + 3]);
        index += 3;
    }
    output
}

fn candidate_order(left: &Candidate, right: &Candidate) -> Ordering {
    right
        .logical_bytes
        .cmp(&left.logical_bytes)
        .then_with(|| left.path.cmp(&right.path))
}

fn layout_item_order(left: &LayoutItem, right: &LayoutItem) -> Ordering {
    right
        .size
        .cmp(&left.size)
        .then_with(|| left.path.cmp(&right.path))
}

fn squarify(mut items: Vec<LayoutItem>, width: f64, height: f64) -> Vec<LayoutRect> {
    if width <= 0.0 || height <= 0.0 {
        return Vec::new();
    }
    items.retain(|item| item.size > 0);
    if items.is_empty() {
        return Vec::new();
    }
    items.sort_by(layout_item_order);
    let total_size: f64 = items.iter().map(|item| item.size as f64).sum();
    if total_size <= 0.0 {
        return Vec::new();
    }
    let scale = width * height / total_size;
    let mut queue = items
        .into_iter()
        .map(|mut item| {
            item.area = item.size as f64 * scale;
            item
        })
        .collect::<Vec<_>>();
    let mut rects = Vec::new();
    let mut x = 0.0;
    let mut y = 0.0;
    let mut remaining_width = width;
    let mut remaining_height = height;

    while !queue.is_empty() {
        let vertical_strip = remaining_width >= remaining_height;
        let filled_extent = if vertical_strip {
            remaining_height
        } else {
            remaining_width
        };
        if filled_extent <= 0.0 {
            break;
        }

        let mut row = vec![queue[0].clone()];
        let mut row_areas = vec![queue[0].area];
        let mut row_total = queue[0].area;
        let mut consumed = 1;
        let mut best = worst_ratio(&row_areas, filled_extent);
        while consumed < queue.len() {
            let candidate = &queue[consumed];
            let mut candidate_areas = row_areas.clone();
            candidate_areas.push(candidate.area);
            let candidate_ratio = worst_ratio(&candidate_areas, filled_extent);
            if candidate_ratio <= best {
                row.push(candidate.clone());
                row_areas = candidate_areas;
                row_total += candidate.area;
                best = candidate_ratio;
                consumed += 1;
            } else {
                break;
            }
        }

        let thickness = row_total / filled_extent;
        let mut offset = 0.0;
        for item in row {
            let length = item.area / thickness;
            rects.push(LayoutRect {
                path: item.path,
                x: if vertical_strip { x } else { x + offset },
                y: if vertical_strip { y + offset } else { y },
                width: if vertical_strip { thickness } else { length },
                height: if vertical_strip { length } else { thickness },
            });
            offset += length;
        }
        if vertical_strip {
            x += thickness;
            remaining_width -= thickness;
        } else {
            y += thickness;
            remaining_height -= thickness;
        }
        queue.drain(..consumed);
    }
    rects
}

fn worst_ratio(row_areas: &[f64], side_length: f64) -> f64 {
    let total: f64 = row_areas.iter().sum();
    if total <= 0.0 || side_length <= 0.0 {
        return f64::INFINITY;
    }
    let thickness = total / side_length;
    row_areas.iter().fold(0.0, |worst, area| {
        let length = area / thickness;
        worst.max((thickness / length).max(length / thickness))
    })
}

trait OptionalRow<T> {
    fn optional(self) -> rusqlite::Result<Option<T>>;
}

impl<T> OptionalRow<T> for rusqlite::Result<T> {
    fn optional(self) -> rusqlite::Result<Option<T>> {
        match self {
            Ok(value) => Ok(Some(value)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::store::{ScanStore, StoreQuota, StoredEntry};
    use crate::scan::{canonicalize_existing_path, run_scan_to_store, ScanOptions};
    use std::collections::BTreeSet;
    use std::sync::atomic::AtomicBool;
    use tempfile::tempdir;

    #[cfg(windows)]
    const FIXTURE_ROOT: &str = "C:\\fixture";
    #[cfg(not(windows))]
    const FIXTURE_ROOT: &str = "/fixture";

    fn child_path(base: &std::path::Path, segments: &[&str]) -> String {
        let mut path = base.to_path_buf();
        for segment in segments {
            path.push(segment);
        }
        path.to_string_lossy().into_owned()
    }

    fn fixture_path(segments: &[&str]) -> String {
        child_path(std::path::Path::new(FIXTURE_ROOT), segments)
    }

    fn options(target: std::path::PathBuf) -> ScanOptions {
        ScanOptions {
            target,
            stale_secs: 90 * 86_400,
            large_bytes: 1,
            preserve_prefixes: Vec::new(),
            now_epoch_secs: 1_700_000_000,
            home_path: String::new(),
            max_entries: 0,
        }
    }

    fn options_with_large_bytes(target: std::path::PathBuf, large_bytes: u64) -> ScanOptions {
        let mut options = options(target);
        options.large_bytes = large_bytes;
        options
    }

    #[test]
    fn tree_window_is_bounded_parent_first_and_supports_reveal_and_selection() {
        let target = tempdir().expect("target directory");
        std::fs::create_dir(target.path().join("folder")).expect("folder");
        std::fs::write(target.path().join("root.bin"), [1_u8; 512]).expect("root file");
        std::fs::write(target.path().join("folder/a.bin"), [2_u8; 256]).expect("large child");
        std::fs::write(target.path().join("folder/b.bin"), [3_u8; 64]).expect("small child");
        let target_path = canonicalize_existing_path(target.path()).expect("canonical target");
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("tree.sqlite");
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

        let folder = child_path(&target_path, &["folder"]);
        let child_a = child_path(&target_path, &["folder", "a.bin"]);
        let child_b = child_path(&target_path, &["folder", "b.bin"]);
        let root_path = target_path.to_string_lossy().into_owned();
        let result_store = ScanResultStore::open(&store_path).expect("result store");
        let window = result_store
            .tree_window(&ResultTreeQuery {
                filter: ResultFilter::All,
                expanded_paths: vec![root_path.clone(), folder.clone()],
                page_index: 0,
                selection: ResultSelection {
                    matching_filters: Vec::new(),
                    included_paths: vec![child_a.clone()],
                    excluded_paths: Vec::new(),
                },
                reveal_path: Some(child_b.clone()),
            })
            .expect("tree window");

        assert_eq!(window.root.path, root_path);
        assert_eq!(window.rows.len(), 4);
        assert_eq!(window.total, 4);
        assert_eq!(
            window.rows[0].path,
            target_path.join("root.bin").to_string_lossy()
        );
        assert_eq!(window.rows[1].path, folder);
        assert_eq!(window.rows[2].path, child_a);
        assert_eq!(window.rows[3].path, child_b);
        assert_eq!(window.rows[1].depth, 1);
        assert_eq!(window.rows[2].depth, 2);
        assert_eq!(window.rows[1].selection_state, "mixed");
        assert_eq!(window.rows[2].selection_state, "selected");
        assert_eq!(window.rows[3].selection_state, "unselected");
        let reveal = window.reveal.expect("reveal");
        assert_eq!(reveal.relative_index, Some(1));
        assert_eq!(reveal.visible_index, Some(3));
        assert_eq!(
            reveal.ancestor_paths,
            vec![root_path.clone(), folder.clone()]
        );

        drop(result_store);
        let connection = rusqlite::Connection::open(&store_path).expect("store connection");
        connection
            .execute(
                "UPDATE entries SET modified_epoch = 0, stale = 1 WHERE path = ?1",
                rusqlite::params![&child_a],
            )
            .expect("mark child stale");
        drop(connection);
        let result_store = ScanResultStore::open(&store_path).expect("result store");
        let filtered_window = result_store
            .tree_window(&ResultTreeQuery {
                filter: ResultFilter::Stale,
                expanded_paths: vec![root_path.clone(), folder.clone()],
                page_index: 0,
                selection: ResultSelection {
                    matching_filters: Vec::new(),
                    included_paths: Vec::new(),
                    excluded_paths: Vec::new(),
                },
                reveal_path: None,
            })
            .expect("filtered tree window");
        let filtered_folder = filtered_window
            .rows
            .iter()
            .find(|row| row.path == folder)
            .expect("filtered context folder");
        let filtered_child = filtered_window
            .rows
            .iter()
            .find(|row| row.path == child_a)
            .expect("filtered matching child");
        assert!(filtered_folder.context_only);
        assert!(!filtered_folder.selectable);
        assert!(!filtered_child.context_only);

        drop(result_store);
        let connection = rusqlite::Connection::open(&store_path).expect("store connection");
        connection
            .execute(
                "UPDATE entries SET visible = 0, deletion_authorized = 0 WHERE path = ?1",
                rusqlite::params![&child_b],
            )
            .expect("hide ordinary child");
        connection
            .execute(
                "UPDATE entries SET folded_files = 1, folded_bytes = 64 WHERE path = ?1 OR path = ?2",
                rusqlite::params![&folder, &root_path],
            )
            .expect("update folded rollups");
        drop(connection);
        let result_store = ScanResultStore::open(&store_path).expect("result store");
        let hidden_window = result_store
            .tree_window(&ResultTreeQuery {
                filter: ResultFilter::All,
                expanded_paths: vec![folder.clone()],
                page_index: 0,
                selection: ResultSelection {
                    matching_filters: Vec::new(),
                    included_paths: vec![child_b.clone()],
                    excluded_paths: Vec::new(),
                },
                reveal_path: None,
            })
            .expect("tree window with ordinary child");
        let hidden_child = hidden_window
            .rows
            .iter()
            .find(|row| row.path == child_b)
            .expect("ordinary child remains browsable");
        assert!(!hidden_child.visible);
        assert!(!hidden_child.selectable);
        assert_eq!(hidden_child.selection_state, "unselected");
    }

    #[test]
    fn tree_window_browses_stored_folded_files_without_synthetic_omissions() {
        let target = tempdir().expect("target directory");
        let outer = target.path().join("outer");
        let inner = outer.join("inner");
        std::fs::create_dir_all(&inner).expect("nested directories");
        std::fs::write(inner.join("inner.bin"), [1_u8; 64]).expect("inner file");
        std::fs::write(outer.join("outer.bin"), [2_u8; 32]).expect("outer file");
        std::fs::write(target.path().join("root.bin"), [3_u8; 16]).expect("root file");
        let target_path = canonicalize_existing_path(target.path()).expect("canonical target");
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("folded-tree.sqlite");
        run_scan_to_store(
            &options_with_large_bytes(target_path.clone(), 1_000),
            &AtomicBool::new(false),
            &mut |_| {},
            &store_path,
            StoreQuota {
                budget_bytes: 64 * 1024 * 1024,
                protected_reserve_bytes: 0,
            },
        )
        .expect("stored scan");

        let root_path = target_path.to_string_lossy().into_owned();
        let outer_path = child_path(&target_path, &["outer"]);
        let inner_path = child_path(&target_path, &["outer", "inner"]);
        let root_file_path = child_path(&target_path, &["root.bin"]);
        let outer_file_path = child_path(&target_path, &["outer", "outer.bin"]);
        let inner_file_path = child_path(&target_path, &["outer", "inner", "inner.bin"]);

        let result_store = ScanResultStore::open(&store_path).expect("result store");
        let window = result_store
            .tree_window(&ResultTreeQuery {
                filter: ResultFilter::All,
                expanded_paths: vec![root_path, outer_path.clone(), inner_path.clone()],
                page_index: 0,
                selection: ResultSelection {
                    matching_filters: Vec::new(),
                    included_paths: Vec::new(),
                    excluded_paths: Vec::new(),
                },
                reveal_path: None,
            })
            .expect("folded tree window");

        let row = |path: &str| {
            window
                .rows
                .iter()
                .find(|candidate| candidate.path == path)
                .unwrap_or_else(|| panic!("missing tree row: {path}"))
        };
        assert_eq!(window.root.logical_bytes, 112);
        assert_eq!(window.root.folded_files, 3);
        assert!(window.root.children_complete);
        assert!(
            (row(&outer_path).percent_of_parent.expect("root ratio") - (96.0 / 112.0) * 100.0)
                .abs()
                < 1e-9
        );
        assert!(row(&outer_path).children_complete);
        assert_eq!(row(&outer_path).folded_files, 2);
        assert!(row(&inner_path).children_complete);
        assert_eq!(row(&inner_path).folded_files, 1);
        for path in [&root_file_path, &outer_file_path, &inner_file_path] {
            let file = row(path);
            assert!(!file.visible);
            assert!(!file.selectable);
            assert!(file.children_complete);
        }
    }

    #[cfg(unix)]
    #[test]
    fn tree_window_accounts_native_hardlinks_once_across_directories() {
        let target = tempdir().expect("target directory");
        let original = target.path().join("original.bin");
        let nested = target.path().join("nested");
        std::fs::create_dir(&nested).expect("nested directory");
        std::fs::write(&original, [1_u8; 128]).expect("original file");
        let alias = nested.join("alias.bin");
        std::fs::hard_link(&original, &alias).expect("hard link");
        let target_path = canonicalize_existing_path(target.path()).expect("canonical target");
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("hardlink-tree.sqlite");
        run_scan_to_store(
            &options_with_large_bytes(target_path.clone(), 1),
            &AtomicBool::new(false),
            &mut |_| {},
            &store_path,
            StoreQuota {
                budget_bytes: 64 * 1024 * 1024,
                protected_reserve_bytes: 0,
            },
        )
        .expect("stored scan");

        let root_path = target_path.to_string_lossy().into_owned();
        let nested_path = target_path.join("nested").to_string_lossy().into_owned();
        let result_store = ScanResultStore::open(&store_path).expect("result store");
        let window = result_store
            .tree_window(&ResultTreeQuery {
                filter: ResultFilter::All,
                expanded_paths: vec![root_path, nested_path.clone()],
                page_index: 0,
                selection: ResultSelection {
                    matching_filters: Vec::new(),
                    included_paths: Vec::new(),
                    excluded_paths: Vec::new(),
                },
                reveal_path: None,
            })
            .expect("hardlink tree window");

        let file_rows = window
            .rows
            .iter()
            .filter(|row| row.kind == "file")
            .collect::<Vec<_>>();
        assert_eq!(file_rows.len(), 2);
        assert_eq!(
            file_rows
                .iter()
                .filter(|row| row.counts_toward_unique)
                .count(),
            1
        );
        assert_eq!(
            file_rows.iter().map(|row| row.logical_bytes).sum::<u64>(),
            256
        );
        assert_eq!(window.root.logical_bytes, 128);
        assert!(window.root.children_complete);
        let nested_row = window
            .rows
            .iter()
            .find(|row| row.path == nested_path)
            .expect("nested directory row");
        assert!(nested_row.children_complete);
    }

    #[test]
    fn result_queries_keep_rows_bounded_and_match_camel_case_contract() {
        let target = tempdir().expect("target directory");
        std::fs::create_dir(target.path().join("folder")).expect("folder");
        std::fs::write(target.path().join("folder/inside.bin"), [1_u8; 64]).expect("inside");
        for index in 0..150 {
            std::fs::write(
                target.path().join(format!("file-{index:03}.bin")),
                [2_u8; 32],
            )
            .expect("file");
        }
        let target_path = canonicalize_existing_path(target.path()).expect("canonical target");
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("results.sqlite");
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

        let result_store = ScanResultStore::open(&store_path).expect("result store");
        let initial = result_store.initial("scan-id").expect("initial result");
        assert_eq!(initial.summary.total, 152);
        assert_eq!(initial.page.rows.len(), 100);
        assert_eq!(initial.page.total, 152);
        assert_eq!(initial.page.page_count, 2);
        assert!(initial.treemap.cells.len() <= 140);
        assert!(initial.treemap.hidden_items > 0);

        let tree = result_store
            .tree_window(&ResultTreeQuery {
                filter: ResultFilter::All,
                expanded_paths: vec![
                    target_path.to_string_lossy().into_owned(),
                    target_path.join("folder").to_string_lossy().into_owned(),
                ],
                page_index: 0,
                selection: ResultSelection {
                    matching_filters: Vec::new(),
                    included_paths: Vec::new(),
                    excluded_paths: Vec::new(),
                },
                reveal_path: None,
            })
            .expect("bounded tree query");
        assert_eq!(tree.rows.len(), RESULTS_PAGE_SIZE as usize);
        assert_eq!(tree.total, 152);
        assert_eq!(tree.root.path, target_path.to_string_lossy());

        let second_page = result_store
            .page(ResultFilter::All, 1)
            .expect("second page");
        assert_eq!(second_page.rows.len(), 52);
        assert!(result_store
            .receipt(&target_path.join("file-000.bin").to_string_lossy())
            .expect("receipt query")
            .is_some());

        let folder = child_path(&target_path, &["folder"]);
        let inside = child_path(&target_path, &["folder", "inside.bin"]);
        let review = result_store
            .review_chunk(&[folder.clone(), inside], 0)
            .expect("review query");
        assert_eq!(review.total, 1);
        assert_eq!(review.requested_paths, 2);
        assert_eq!(review.items.len(), 1);
        assert_eq!(review.items[0].item.path, folder);

        let json = serde_json::to_value(initial).expect("result JSON");
        assert!(json.get("scanId").is_some());
        assert!(json.get("scan_id").is_none());
        assert!(json["page"]["pageIndex"].is_number());
        assert!(json["page"]["page_index"].is_null());
        assert!(json["page"]["rows"][0]
            .get("estimatedCleanupBytes")
            .is_some());
        assert!(serde_json::to_value(review.items[0].clone())
            .expect("review JSON")
            .get("estimatedCleanupBytes")
            .is_some());
    }

    #[test]
    fn cleanup_review_preserves_and_enforces_row_deletion_authorization() {
        let target = tempdir().expect("target directory");
        let item = target.path().join("item.bin");
        std::fs::write(&item, [1_u8; 64]).expect("item");
        let target_path = canonicalize_existing_path(target.path()).expect("canonical target");
        let item_path = target_path.join("item.bin");
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("results.sqlite");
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

        let item_path = item_path.to_string_lossy().into_owned();
        let connection = rusqlite::Connection::open(&store_path).expect("store connection");
        connection
            .execute(
                "UPDATE entries SET deletion_authorized = 0 WHERE path = ?1",
                rusqlite::params![item_path],
            )
            .expect("unauthorize item");
        drop(connection);

        let result_store = ScanResultStore::open(&store_path).expect("result store");
        let receipt = result_store
            .receipt(&item_path)
            .expect("receipt query")
            .expect("item receipt");
        assert!(!receipt.deletion_authorized);

        let review = result_store
            .review_chunk(std::slice::from_ref(&item_path), 0)
            .expect("review query");
        assert_eq!(review.items.len(), 1);
        assert!(!review.items[0].item.deletion_authorized);

        let selection = ResultSelection {
            matching_filters: Vec::new(),
            included_paths: vec![item_path.clone()],
            excluded_paths: Vec::new(),
        };
        let selection_view = result_store
            .selection_view(&selection, std::slice::from_ref(&item_path))
            .expect("selection view");
        assert_eq!(selection_view.summary.selected_count, 0);
        assert_eq!(selection_view.statuses[0].state, "unselected");
        let selection_review = result_store
            .review_selection_chunk(&selection, 0)
            .expect("selection review");
        assert_eq!(selection_review.total, 0);
        assert!(selection_review.items.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn result_rows_and_cleanup_review_share_stored_estimates() {
        let target = tempdir().expect("target directory");
        let unique = target.path().join("unique.bin");
        std::fs::write(&unique, [1_u8; 2_000]).expect("unique file");
        let duplicate = target.path().join("duplicate.bin");
        std::fs::hard_link(&unique, &duplicate).expect("hard link");

        let ineligible_dir = target.path().join("ineligible");
        std::fs::create_dir(&ineligible_dir).expect("ineligible directory");
        std::fs::write(ineligible_dir.join("inside.bin"), [2_u8; 256])
            .expect("ineligible contents");

        let target_path = canonicalize_existing_path(target.path()).expect("canonical target");
        let unique = target_path
            .join("unique.bin")
            .to_string_lossy()
            .into_owned();
        let duplicate = target_path
            .join("duplicate.bin")
            .to_string_lossy()
            .into_owned();
        let ineligible_dir = target_path
            .join("ineligible")
            .to_string_lossy()
            .into_owned();
        let unknown = target_path
            .join("unknown.bin")
            .to_string_lossy()
            .into_owned();
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("estimate-parity.sqlite");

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

        let connection = rusqlite::Connection::open(&store_path).expect("store connection");
        connection
            .execute(
                "UPDATE entries
                    SET deletion_authorized = 0, directory_complete = 0
                  WHERE path = ?1",
                rusqlite::params![ineligible_dir],
            )
            .expect("mark directory ineligible");
        drop(connection);

        let result_store = ScanResultStore::open(&store_path).expect("result store");
        let page = result_store
            .page(ResultFilter::All, 0)
            .expect("result page");
        let requested = vec![
            unique.clone(),
            duplicate.clone(),
            ineligible_dir.clone(),
            unknown,
        ];
        let review = result_store
            .review_chunk(&requested, 0)
            .expect("cleanup review");

        assert_eq!(review.total, 3);
        assert_eq!(review.requested_paths, 4);
        assert_eq!(review.estimated_bytes, 2_000 + 256);
        assert!(result_store
            .receipt(&requested[3])
            .expect("unknown receipt query")
            .is_none());
        assert!(!page.rows.iter().any(|row| row.path == requested[3]));

        for item in &review.items {
            let row = page
                .rows
                .iter()
                .find(|row| row.path == item.item.path)
                .expect("review item result row");
            assert_eq!(row.estimated_cleanup_bytes, item.estimated_cleanup_bytes);
        }

        let hardlink_estimates = review
            .items
            .iter()
            .filter(|item| item.item.path == unique || item.item.path == duplicate)
            .map(|item| item.estimated_cleanup_bytes)
            .collect::<Vec<_>>();
        assert_eq!(hardlink_estimates.iter().sum::<u64>(), 2_000);
        assert!(hardlink_estimates.contains(&0));

        let ineligible_row = page
            .rows
            .iter()
            .find(|row| row.path == ineligible_dir)
            .expect("ineligible result row");
        assert_eq!(ineligible_row.estimated_cleanup_bytes, 256);
        let ineligible_review = review
            .items
            .iter()
            .find(|item| item.item.path == ineligible_dir)
            .expect("ineligible review item");
        assert_eq!(ineligible_review.estimated_cleanup_bytes, 256);
    }

    #[test]
    fn initial_snapshot_serializes_all_gap_statuses_for_result_wire() {
        let target = tempdir().expect("target directory");
        std::fs::write(target.path().join("file.bin"), [1_u8; 32]).expect("file");
        let target_path = canonicalize_existing_path(target.path()).expect("canonical target");
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("gap-status.sqlite");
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

        let connection = rusqlite::Connection::open(&store_path).expect("store connection");
        for (sequence, status, name) in [
            (10_i64, 0_i64, "permission-denied"),
            (11_i64, 1_i64, "read-error"),
            (12_i64, 2_i64, "excluded-mount"),
        ] {
            let gap_path = target_path.join(name).to_string_lossy().into_owned();
            connection
                .execute(
                    "INSERT INTO gaps(sequence, path, status) VALUES (?1, ?2, ?3)",
                    rusqlite::params![sequence, gap_path, status],
                )
                .expect("gap row");
        }
        connection
            .execute(
                "UPDATE scan_meta SET value = ?1 WHERE key = 'gap_count'",
                rusqlite::params![b"3".as_slice()],
            )
            .expect("gap count");
        drop(connection);

        let initial = ScanResultStore::open(&store_path)
            .expect("result store")
            .initial("scan-id")
            .expect("initial result");
        let json = serde_json::to_value(initial).expect("result JSON");
        let statuses = json["gaps"]
            .as_array()
            .expect("gap array")
            .iter()
            .map(|gap| gap["status"].as_str().expect("gap status"))
            .collect::<Vec<_>>();

        assert_eq!(statuses, vec!["permission_denied", "error", "skipped"]);
    }

    #[test]
    fn malformed_store_paths_and_negative_values_fail_closed() {
        let target = tempdir().expect("target directory");
        std::fs::write(target.path().join("item.bin"), [1_u8; 32]).expect("file");
        let target_path = canonicalize_existing_path(target.path()).expect("canonical target");
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("malformed.sqlite");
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
        let item_path = target_path.join("item.bin").to_string_lossy().into_owned();
        let connection = rusqlite::Connection::open(&store_path).expect("store connection");

        connection
            .execute(
                "UPDATE entries SET logical_bytes = -1 WHERE path = ?1",
                rusqlite::params![item_path],
            )
            .expect("negative value");
        let result_store = ScanResultStore::open(&store_path).expect("result store");
        let error = result_store
            .page(ResultFilter::All, 0)
            .expect_err("negative result value must fail closed");
        assert!(error.contains("negative logical bytes"));
        drop(result_store);

        let item_path = target_path.join("item.bin").to_string_lossy().into_owned();
        connection
            .execute(
                "UPDATE entries SET logical_bytes = 32, parent_path = 'relative' WHERE path = ?1",
                rusqlite::params![item_path],
            )
            .expect("malformed parent path");
        let result_store = ScanResultStore::open(&store_path).expect("result store");
        let error = result_store
            .page(ResultFilter::All, 0)
            .expect_err("malformed parent path must fail closed");
        assert!(error.contains("parent path"));
        drop(result_store);

        let item_path = target_path.join("item.bin").to_string_lossy().into_owned();
        connection
            .execute(
                "UPDATE entries SET parent_path = ?1 WHERE path = ?2",
                rusqlite::params![target_path.to_string_lossy(), item_path],
            )
            .expect("restore parent path");
        for (key, value) in [
            ("gap_count", u64::MAX.to_string()),
            ("gap_overflow", "1".to_owned()),
        ] {
            connection
                .execute(
                    "UPDATE scan_meta SET value = ?1 WHERE key = ?2",
                    rusqlite::params![value.as_bytes(), key],
                )
                .expect("overflow metadata");
        }
        let result_store = ScanResultStore::open(&store_path).expect("result store");
        let error = result_store
            .initial("scan-id")
            .expect_err("unknown gap total overflow must fail closed");
        assert!(error.contains("unknown gap total overflow"));
        drop(result_store);

        connection
            .execute(
                "UPDATE scan_meta SET value = '0' WHERE key IN ('gap_count', 'gap_overflow')",
                [],
            )
            .expect("restore gap metadata");
        for malformed in ["relative/target", "/tmp/../target", "/tmp/\0target"] {
            connection
                .execute(
                    "UPDATE scan_meta SET value = ?1 WHERE key = 'target'",
                    rusqlite::params![malformed.as_bytes()],
                )
                .expect("malformed target path");
            let error = ScanResultStore::open(&store_path)
                .err()
                .expect("malformed target path must fail closed");
            assert!(error.contains("metadata 'target'"));
        }
    }

    #[test]
    fn cleanup_review_accepts_large_selections_and_normalizes_ancestors() {
        let target = tempdir().expect("target directory");
        for index in 0..120 {
            let directory = target.path().join(format!("directory-{index:03}"));
            std::fs::create_dir(&directory).expect("directory");
            let file = directory.join("file.bin");
            std::fs::write(&file, [7_u8; 32]).expect("file");
        }
        let target_path = canonicalize_existing_path(target.path()).expect("canonical target");
        let directory_paths = (0..120)
            .map(|index| target_path.join(format!("directory-{index:03}")))
            .collect::<Vec<_>>();
        let file_paths = directory_paths
            .iter()
            .map(|path| path.join("file.bin"))
            .collect::<Vec<_>>();
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("review.sqlite");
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
        let result_store = ScanResultStore::open(&store_path).expect("result store");
        let directory_paths = directory_paths
            .into_iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let file_paths = file_paths
            .into_iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let mut paths = directory_paths.clone();
        paths.extend(file_paths.clone());
        paths.push(directory_paths[0].clone());
        paths.push(file_paths[0].clone());
        paths.extend(
            (0..1_000)
                .map(|index| target_path.join(format!("missing-{index:04}")))
                .map(|path| path.to_string_lossy().into_owned()),
        );

        let selection = ResultSelection {
            matching_filters: Vec::new(),
            included_paths: directory_paths.clone(),
            excluded_paths: Vec::new(),
        };
        let selection_view = result_store
            .selection_view(
                &selection,
                &[
                    target_path
                        .join("missing-first")
                        .to_string_lossy()
                        .into_owned(),
                    file_paths[0].clone(),
                    directory_paths[0].clone(),
                ],
            )
            .expect("selection view");
        assert_eq!(selection_view.summary.selected_count, 120);
        assert_eq!(selection_view.summary.estimated_cleanup_bytes, 120 * 32);
        assert_eq!(selection_view.summary.folder_count, 120);
        assert_eq!(selection_view.statuses[0].state, "unselected");
        assert_eq!(selection_view.statuses[1].state, "included");
        assert_eq!(
            selection_view.statuses[1].included_by_path.as_deref(),
            Some(directory_paths[0].as_str())
        );
        assert_eq!(selection_view.statuses[2].state, "selected");

        let selection_first = result_store
            .review_selection_chunk(&selection, 0)
            .expect("first selection review chunk");
        let selection_second = result_store
            .review_selection_chunk(
                &selection,
                i64::try_from(selection_first.next_offset.expect("selection second chunk"))
                    .expect("selection offset fits"),
            )
            .expect("second selection review chunk");
        assert_eq!(selection_first.total, 120);
        assert_eq!(selection_first.items.len(), 100);
        assert_eq!(selection_second.items.len(), 20);
        assert_eq!(selection_second.next_offset, None);

        let first = result_store
            .review_chunk(&paths, 0)
            .expect("large review query");
        assert_eq!(first.total, 120);
        assert_eq!(first.requested_paths, paths.len() as u64);
        assert_eq!(first.items.len(), 100);
        assert_eq!(first.next_offset, Some(100));

        let second = result_store
            .review_chunk(
                &paths,
                i64::try_from(first.next_offset.expect("second chunk")).expect("offset fits"),
            )
            .expect("second review query");
        assert_eq!(second.total, 120);
        assert_eq!(second.requested_paths, paths.len() as u64);
        assert_eq!(second.items.len(), 20);
        assert_eq!(second.next_offset, None);

        let actual = first
            .items
            .iter()
            .chain(second.items.iter())
            .map(|item| item.item.path.clone())
            .collect::<BTreeSet<_>>();
        let expected = directory_paths.into_iter().collect::<BTreeSet<_>>();
        assert_eq!(actual, expected);

        let error = result_store
            .review(&paths)
            .expect_err("review must reject more than 100 normalized items");
        assert!(error.contains("after normalization"));
    }

    fn stored_scan(
        target: &std::path::Path,
        store_name: &str,
    ) -> (
        std::path::PathBuf,
        tempfile::TempDir,
        std::path::PathBuf,
        ScanResultStore,
    ) {
        let target_path = canonicalize_existing_path(target).expect("canonical target");
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join(store_name);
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
        let store = ScanResultStore::open(&store_path).expect("result store");
        (target_path, store_dir, store_path, store)
    }

    #[test]
    fn tree_children_pages_wide_folders_with_bounded_immutable_rows() {
        let target = tempdir().expect("target directory");
        let wide = target.path().join("wide");
        std::fs::create_dir(&wide).expect("wide directory");
        for index in 0..150_u64 {
            std::fs::write(
                wide.join(format!("file-{index:03}.bin")),
                vec![0_u8; usize::try_from(index + 1).expect("size")],
            )
            .expect("wide file");
        }
        let (target_path, _store_dir, store_path, result_store) =
            stored_scan(target.path(), "children-store.sqlite");

        let wide_path = target_path.join("wide").to_string_lossy().into_owned();
        let page0 = result_store
            .tree_children(&ResultTreeChildrenQuery {
                parent_path: wide_path.clone(),
                filter: ResultFilter::All,
                page_index: 0,
                sort: ResultTreeChildSort::BytesDescNameAsc,
            })
            .expect("page zero");
        assert_eq!(page0.total, 150);
        assert_eq!(page0.page_count, 2);
        assert_eq!(page0.page_index, 0);
        assert_eq!(page0.from, 1);
        assert_eq!(page0.to, 100);
        assert_eq!(page0.rows.len(), 100);
        assert_eq!(page0.rows[0].logical_bytes, 150);
        assert_eq!(page0.rows[99].logical_bytes, 51);
        assert_eq!(page0.parent.path, wide_path);
        assert_eq!(page0.parent.depth, 1);
        assert_eq!(page0.parent.folded_files, 0);
        assert!(page0.parent.children_complete);

        let page1 = result_store
            .tree_children(&ResultTreeChildrenQuery {
                parent_path: wide_path.clone(),
                filter: ResultFilter::All,
                page_index: 1,
                sort: ResultTreeChildSort::BytesDescNameAsc,
            })
            .expect("page one");
        assert_eq!(page1.page_index, 1);
        assert_eq!(page1.from, 101);
        assert_eq!(page1.to, 150);
        assert_eq!(page1.rows.len(), 50);

        // An out-of-range page is clamped into [0, page_count - 1].
        let clamped = result_store
            .tree_children(&ResultTreeChildrenQuery {
                parent_path: wide_path.clone(),
                filter: ResultFilter::All,
                page_index: 99,
                sort: ResultTreeChildSort::BytesDescNameAsc,
            })
            .expect("clamped page");
        assert_eq!(clamped.page_index, 1);

        // Immutability: the query carries no selection input, so a repeat call
        // returns byte-identical rows.
        let again = result_store
            .tree_children(&ResultTreeChildrenQuery {
                parent_path: wide_path.clone(),
                filter: ResultFilter::All,
                page_index: 0,
                sort: ResultTreeChildSort::BytesDescNameAsc,
            })
            .expect("repeat page zero");
        assert_eq!(
            serde_json::to_value(&page0).expect("page zero JSON"),
            serde_json::to_value(&again).expect("repeat page JSON")
        );

        // Ordinary (visible = 0) files stay browsable and unselectable under
        // All, and their bytes still roll up into the parent's folded counts.
        drop(result_store);
        let hidden = child_path(&target_path, &["wide", "file-000.bin"]);
        let root_path = target_path.to_string_lossy().into_owned();
        let connection = rusqlite::Connection::open(&store_path).expect("store connection");
        connection
            .execute(
                "UPDATE entries SET visible = 0, deletion_authorized = 0 WHERE path = ?1",
                rusqlite::params![&hidden],
            )
            .expect("hide ordinary child");
        connection
            .execute(
                "UPDATE entries SET folded_files = 1, folded_bytes = 1 WHERE path = ?1 OR path = ?2",
                rusqlite::params![&wide_path, &root_path],
            )
            .expect("update folded rollups");
        drop(connection);
        let result_store = ScanResultStore::open(&store_path).expect("result store");
        let hidden_page = result_store
            .tree_children(&ResultTreeChildrenQuery {
                parent_path: wide_path.clone(),
                filter: ResultFilter::All,
                page_index: 1,
                sort: ResultTreeChildSort::BytesDescNameAsc,
            })
            .expect("hidden child page");
        assert_eq!(hidden_page.total, 150);
        let hidden_row = hidden_page
            .rows
            .iter()
            .find(|row| row.path == hidden)
            .expect("ordinary child remains browsable");
        assert!(!hidden_row.visible);
        assert!(!hidden_row.selectable);
        assert!(hidden_row.children_complete);
        assert_eq!(hidden_row.omitted_children_count, Some(0));

        let parent_after_hide = result_store
            .tree_children(&ResultTreeChildrenQuery {
                parent_path: wide_path,
                filter: ResultFilter::All,
                page_index: 0,
                sort: ResultTreeChildSort::BytesDescNameAsc,
            })
            .expect("parent after hide");
        assert_eq!(parent_after_hide.parent.folded_files, 1);
        assert_eq!(parent_after_hide.parent.folded_bytes, 1);
        assert!(parent_after_hide.parent.children_complete);
        assert_eq!(parent_after_hide.parent.omitted_children_count, Some(0));
    }

    #[test]
    fn tree_children_scopes_filter_to_subtree() {
        let target = tempdir().expect("target directory");
        let outer = target.path().join("outer");
        let inner = outer.join("inner");
        std::fs::create_dir_all(&inner).expect("nested directories");
        std::fs::write(inner.join("inner.bin"), [1_u8; 64]).expect("inner file");
        std::fs::write(outer.join("outer.bin"), [2_u8; 32]).expect("outer file");
        std::fs::write(target.path().join("root.bin"), [3_u8; 16]).expect("root file");
        let (target_path, _store_dir, store_path, result_store) =
            stored_scan(target.path(), "children-stale.sqlite");

        let root_path = target_path.to_string_lossy().into_owned();
        let outer_path = child_path(&target_path, &["outer"]);
        let inner_path = child_path(&target_path, &["outer", "inner"]);
        let inner_file = child_path(&target_path, &["outer", "inner", "inner.bin"]);
        let root_file = child_path(&target_path, &["root.bin"]);
        let outer_file = child_path(&target_path, &["outer", "outer.bin"]);

        drop(result_store);
        let connection = rusqlite::Connection::open(&store_path).expect("store connection");
        connection
            .execute(
                "UPDATE entries SET modified_epoch = 0, stale = 1 WHERE path = ?1",
                rusqlite::params![&inner_file],
            )
            .expect("mark inner stale");
        drop(connection);
        let result_store = ScanResultStore::open(&store_path).expect("result store");

        let children = |parent: &str| {
            result_store
                .tree_children(&ResultTreeChildrenQuery {
                    parent_path: parent.to_owned(),
                    filter: ResultFilter::Stale,
                    page_index: 0,
                    sort: ResultTreeChildSort::BytesDescNameAsc,
                })
                .expect("stale child page")
        };

        let root_page = children(&root_path);
        assert_eq!(root_page.total, 1);
        assert_eq!(root_page.rows.len(), 1);
        assert_eq!(root_page.rows[0].path, outer_path);
        assert!(root_page.rows[0].context_only);
        assert!(!root_page.rows[0].selectable);
        assert!(!root_page.rows.iter().any(|row| row.path == root_file));
        assert!(!root_page.rows.iter().any(|row| row.path == inner_file));

        let outer_page = children(&outer_path);
        assert_eq!(outer_page.total, 1);
        assert_eq!(outer_page.rows[0].path, inner_path);
        assert!(outer_page.rows[0].context_only);
        assert!(!outer_page.rows.iter().any(|row| row.path == outer_file));

        let inner_page = children(&inner_path);
        assert_eq!(inner_page.total, 1);
        assert_eq!(inner_page.rows[0].path, inner_file);
        assert!(!inner_page.rows[0].context_only);
        assert!(inner_page.rows[0].stale);
    }

    #[test]
    fn tree_selection_view_reports_mixed_and_included() {
        let target = tempdir().expect("target directory");
        std::fs::create_dir(target.path().join("folder")).expect("folder");
        std::fs::write(target.path().join("folder/a.bin"), [1_u8; 128]).expect("a");
        std::fs::write(target.path().join("folder/b.bin"), [2_u8; 64]).expect("b");
        let (target_path, _store_dir, _store_path, result_store) =
            stored_scan(target.path(), "selection-tree.sqlite");

        let folder = child_path(&target_path, &["folder"]);
        let a = child_path(&target_path, &["folder", "a.bin"]);
        let b = child_path(&target_path, &["folder", "b.bin"]);
        let requested = vec![folder.clone(), a.clone(), b.clone()];

        let partial = result_store
            .tree_selection_view(
                &ResultSelection {
                    matching_filters: Vec::new(),
                    included_paths: vec![a.clone()],
                    excluded_paths: Vec::new(),
                },
                &requested,
            )
            .expect("partial selection view");
        assert_eq!(partial.statuses[0].path, folder);
        assert_eq!(partial.statuses[0].state, "mixed");
        assert!(partial.statuses[0].included_by_path.is_none());
        assert!(partial.statuses[0].included_by_name.is_none());
        assert_eq!(partial.statuses[1].state, "selected");
        assert_eq!(partial.statuses[2].state, "unselected");
        assert_eq!(partial.summary.selected_count, 1);

        let whole = result_store
            .tree_selection_view(
                &ResultSelection {
                    matching_filters: Vec::new(),
                    included_paths: vec![folder.clone()],
                    excluded_paths: Vec::new(),
                },
                &[a.clone(), b.clone()],
            )
            .expect("folder selection view");
        assert_eq!(whole.statuses[0].state, "included");
        assert_eq!(
            whole.statuses[0].included_by_path.as_deref(),
            Some(folder.as_str())
        );
        assert_eq!(
            whole.statuses[0].included_by_name.as_deref(),
            Some("folder")
        );
        assert_eq!(whole.statuses[1].state, "included");
        assert_eq!(
            whole.statuses[1].included_by_path.as_deref(),
            Some(folder.as_str())
        );

        // Unknown paths are unselected while input order is preserved.
        let unknown = target_path.join("missing").to_string_lossy().into_owned();
        let with_unknown = result_store
            .tree_selection_view(
                &ResultSelection {
                    matching_filters: Vec::new(),
                    included_paths: Vec::new(),
                    excluded_paths: Vec::new(),
                },
                &[unknown.clone(), a.clone()],
            )
            .expect("unknown selection view");
        assert_eq!(with_unknown.statuses[0].path, unknown);
        assert_eq!(with_unknown.statuses[0].state, "unselected");
        assert_eq!(with_unknown.statuses[1].state, "unselected");
    }

    #[test]
    fn tree_reveal_reports_ancestors_and_relative_index() {
        let target = tempdir().expect("target directory");
        std::fs::create_dir(target.path().join("folder")).expect("folder");
        std::fs::write(target.path().join("root.bin"), [1_u8; 512]).expect("root file");
        std::fs::write(target.path().join("folder/a.bin"), [2_u8; 256]).expect("a");
        std::fs::write(target.path().join("folder/b.bin"), [3_u8; 64]).expect("b");
        let (target_path, _store_dir, store_path, result_store) =
            stored_scan(target.path(), "reveal-tree.sqlite");

        let root_path = target_path.to_string_lossy().into_owned();
        let folder_path = child_path(&target_path, &["folder"]);
        let a_path = child_path(&target_path, &["folder", "a.bin"]);
        let b_path = child_path(&target_path, &["folder", "b.bin"]);

        let all = result_store
            .tree_reveal(&b_path, ResultFilter::All)
            .expect("all reveal");
        assert_eq!(all.path, b_path);
        assert_eq!(
            all.ancestor_paths,
            vec![root_path.clone(), folder_path.clone()]
        );
        assert_eq!(all.relative_index, Some(1));
        assert_eq!(all.visible_index, None);

        drop(result_store);
        let connection = rusqlite::Connection::open(&store_path).expect("store connection");
        connection
            .execute(
                "UPDATE entries SET modified_epoch = 0, stale = 1 WHERE path = ?1",
                rusqlite::params![&b_path],
            )
            .expect("mark b stale");
        drop(connection);
        let result_store = ScanResultStore::open(&store_path).expect("result store");
        let stale = result_store
            .tree_reveal(&b_path, ResultFilter::Stale)
            .expect("stale reveal");
        assert_eq!(stale.relative_index, Some(0));
        assert_eq!(stale.visible_index, None);

        let hidden = result_store
            .tree_reveal(&a_path, ResultFilter::Stale)
            .expect("hidden reveal");
        assert_eq!(hidden.relative_index, None);
        assert_eq!(hidden.ancestor_paths, vec![root_path, folder_path]);
    }

    /// Builds two identical queryable stores: one with the optional
    /// path-ordered indexes and one without them. Index presence may change
    /// speed only, never a selection value.
    fn indexed_and_fallback_stores(
        directory: &std::path::Path,
        name: &str,
    ) -> (std::path::PathBuf, std::path::PathBuf) {
        let (indexed, _root, _folder) =
            query_fixture_store(directory, &format!("{name}-indexed.sqlite"), 4, 3);
        let fallback = directory.join(format!("{name}-fallback.sqlite"));
        std::fs::copy(&indexed, &fallback).expect("fallback copy");
        let connection = rusqlite::Connection::open(&fallback).expect("fallback connection");
        for index in [
            "entries_visible_verdict_path",
            "entries_visible_large_path",
            "entries_visible_stale_path",
        ] {
            connection
                .execute_batch(&format!("DROP INDEX IF EXISTS {index};"))
                .expect("drop optional index");
        }
        let remaining: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_schema
                  WHERE type = 'index' AND name LIKE 'entries_visible%_path'",
                [],
                |row| row.get(0),
            )
            .expect("remaining optional indexes");
        assert_eq!(remaining, 0);
        drop(connection);

        // The indexed variant must carry the index that activates the
        // optimized status path, or the comparison would test nothing.
        let connection = rusqlite::Connection::open(&indexed).expect("indexed connection");
        let verdict_path: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_schema
                  WHERE type = 'index' AND name = 'entries_visible_verdict_path'",
                [],
                |row| row.get(0),
            )
            .expect("indexed verdict path index");
        assert_eq!(verdict_path, 1);
        drop(connection);
        (indexed, fallback)
    }

    fn set_review_subtree(path: &std::path::Path, directory: &str) {
        let (lower, upper) = descendant_bounds(directory).expect("descendant bounds");
        let connection = rusqlite::Connection::open(path).expect("store connection");
        connection
            .execute(
                "UPDATE entries SET verdict = 0
                  WHERE path = ?1 OR (path >= ?2 AND path < ?3)",
                rusqlite::params![directory, lower, upper],
            )
            .expect("mark review subtree");
    }

    fn selection_states(
        store: &ScanResultStore,
        selection: &ResultSelection,
        paths: &[String],
    ) -> Vec<(String, String)> {
        let view = store
            .tree_selection_view(selection, paths)
            .expect("tree selection view");
        let status_only = store
            .tree_selection_statuses(selection, paths)
            .expect("tree selection statuses");
        let view_states = view
            .statuses
            .iter()
            .map(|status| (status.path.clone(), status.state.clone()))
            .collect::<Vec<_>>();
        let status_states = status_only
            .iter()
            .map(|status| (status.path.clone(), status.state.clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            view_states, status_states,
            "full view and status-only must agree"
        );
        view_states
    }

    #[test]
    fn index_presence_does_not_change_same_verdict_exclusion_state() {
        let temp = tempdir().expect("tempdir");
        let (indexed, fallback) = indexed_and_fallback_stores(temp.path(), "verdict-exclusion");
        let root = fixture_path(&[]);
        let dir1 = fixture_path(&["dir-0001"]);
        let review_dir = fixture_path(&["dir-0002"]);
        set_review_subtree(&indexed, &review_dir);
        set_review_subtree(&fallback, &review_dir);
        let indexed_store = ScanResultStore::open(&indexed).expect("indexed store");
        let fallback_store = ScanResultStore::open(&fallback).expect("fallback store");

        let safe_file = fixture_path(&["dir-0001", "file-0000.bin"]);
        let safe_sibling = fixture_path(&["dir-0001", "file-0001.bin"]);
        let review_file = fixture_path(&["dir-0002", "file-0000.bin"]);
        let review_sibling = fixture_path(&["dir-0002", "file-0001.bin"]);

        // Safe: the excluded descendant has the same verdict as the filter.
        let safe_exclusion = ResultSelection {
            matching_filters: vec![ResultFilter::Safe],
            included_paths: Vec::new(),
            excluded_paths: vec![safe_file.clone()],
        };
        let safe_paths = vec![
            root.clone(),
            dir1.clone(),
            safe_file.clone(),
            safe_sibling.clone(),
        ];
        let safe_expected = vec![
            (root.clone(), "mixed".to_owned()),
            (dir1.clone(), "mixed".to_owned()),
            (safe_file.clone(), "unselected".to_owned()),
            (safe_sibling.clone(), "included".to_owned()),
        ];
        assert_eq!(
            selection_states(&indexed_store, &safe_exclusion, &safe_paths),
            safe_expected
        );
        assert_eq!(
            selection_states(&fallback_store, &safe_exclusion, &safe_paths),
            safe_expected
        );

        // Review: the excluded descendant again has the matching verdict.
        let review_exclusion = ResultSelection {
            matching_filters: vec![ResultFilter::Review],
            included_paths: Vec::new(),
            excluded_paths: vec![review_file.clone()],
        };
        let review_paths = vec![
            root.clone(),
            review_dir.clone(),
            review_file.clone(),
            review_sibling.clone(),
        ];
        let review_expected = vec![
            (root.clone(), "mixed".to_owned()),
            (review_dir.clone(), "mixed".to_owned()),
            (review_file.clone(), "unselected".to_owned()),
            (review_sibling.clone(), "included".to_owned()),
        ];
        assert_eq!(
            selection_states(&indexed_store, &review_exclusion, &review_paths),
            review_expected
        );
        assert_eq!(
            selection_states(&fallback_store, &review_exclusion, &review_paths),
            review_expected
        );

        // Opposite verdict: an excluded Review descendant under a Safe parent
        // is unselected for the filter predicate, not for its exclusion.
        let opposite_exclusion = ResultSelection {
            matching_filters: vec![ResultFilter::Safe],
            included_paths: Vec::new(),
            excluded_paths: vec![review_file.clone()],
        };
        let opposite_paths = vec![review_dir.clone(), review_file.clone()];
        let opposite_states =
            selection_states(&indexed_store, &opposite_exclusion, &opposite_paths);
        assert_eq!(
            opposite_states,
            vec![
                (review_dir.clone(), "unselected".to_owned()),
                (review_file.clone(), "unselected".to_owned()),
            ]
        );
        assert_eq!(
            selection_states(&fallback_store, &opposite_exclusion, &opposite_paths),
            opposite_states
        );

        // Explicit include of the parent overrides the child exclusion.
        let include_over_exclude = ResultSelection {
            matching_filters: Vec::new(),
            included_paths: vec![dir1.clone()],
            excluded_paths: vec![safe_file.clone()],
        };
        let override_paths = vec![dir1.clone(), safe_file.clone(), safe_sibling.clone()];
        let override_expected = vec![
            (dir1.clone(), "selected".to_owned()),
            (safe_file.clone(), "included".to_owned()),
            (safe_sibling.clone(), "included".to_owned()),
        ];
        assert_eq!(
            selection_states(&indexed_store, &include_over_exclude, &override_paths),
            override_expected
        );
        assert_eq!(
            selection_states(&fallback_store, &include_over_exclude, &override_paths),
            override_expected
        );

        // Control: without an exclusion the same parent stays selected.
        let no_exclusion = ResultSelection {
            matching_filters: vec![ResultFilter::Safe],
            included_paths: Vec::new(),
            excluded_paths: Vec::new(),
        };
        let control_paths = vec![dir1.clone(), safe_file.clone(), safe_sibling.clone()];
        let control_expected = vec![
            (dir1, "included".to_owned()),
            (safe_file, "included".to_owned()),
            (safe_sibling, "included".to_owned()),
        ];
        assert_eq!(
            selection_states(&indexed_store, &no_exclusion, &control_paths),
            control_expected
        );
        assert_eq!(
            selection_states(&fallback_store, &no_exclusion, &control_paths),
            control_expected
        );
    }

    fn excluded_status_steps(folders: u64) -> u64 {
        let temp = tempdir().expect("tempdir");
        let (store_path, root, folder) = query_fixture_store(
            temp.path(),
            &format!("exclusion-scale-{folders}.sqlite"),
            folders,
            25,
        );
        let mut store = ScanResultStore::open(&store_path).expect("store");
        let selection = ResultSelection {
            matching_filters: vec![ResultFilter::Safe],
            included_paths: Vec::new(),
            excluded_paths: vec![child_path(
                std::path::Path::new(&folder),
                &["file-0000.bin"],
            )],
        };
        measure_vm_steps(&mut store, |store| {
            let statuses = store
                .tree_selection_statuses(&selection, &[root, folder, fixture_path(&["dir-0001"])])
                .expect("statuses");
            assert_eq!(statuses[1].state, "mixed");
            assert_eq!(statuses[2].state, "included");
        })
    }

    #[test]
    fn indexed_exclusion_status_work_does_not_track_store_size() {
        let small = excluded_status_steps(50);
        let large = excluded_status_steps(400);
        assert!(
            large < small * 3 + 3_000,
            "one excluded status window used {small} VM steps in a small store and {large} in an eight-times larger store"
        );
    }

    #[test]
    fn punctuation_siblings_stay_separate_under_scoped_queries() {
        let target = tempdir().expect("target directory");
        for (name, bytes) in [("a", 64_u8), ("a-keep", 32), ("a0", 16)] {
            let directory = target.path().join(name);
            std::fs::create_dir(&directory).expect("directory");
            std::fs::write(directory.join("file.bin"), [bytes; 8]).expect("file");
        }
        let (target_path, _store_dir, store_path, result_store) =
            stored_scan(target.path(), "punctuation-siblings.sqlite");
        let a = child_path(&target_path, &["a"]);
        let a_keep = child_path(&target_path, &["a-keep"]);
        let a0 = child_path(&target_path, &["a0"]);
        let a_file = child_path(&target_path, &["a", "file.bin"]);
        let a_keep_file = child_path(&target_path, &["a-keep", "file.bin"]);

        drop(result_store);
        let connection = rusqlite::Connection::open(&store_path).expect("store connection");
        connection
            .execute(
                "UPDATE entries SET modified_epoch = 0, stale = 1 WHERE path = ?1",
                rusqlite::params![&a_file],
            )
            .expect("mark a/file stale");
        drop(connection);
        let result_store = ScanResultStore::open(&store_path).expect("result store");

        // An include of "a" must not include the "a-keep" or "a0" siblings.
        let include = ResultSelection {
            matching_filters: Vec::new(),
            included_paths: vec![a.clone()],
            excluded_paths: Vec::new(),
        };
        let paths = vec![a.clone(), a_keep.clone(), a0.clone()];
        let view = result_store
            .tree_selection_view(&include, &paths)
            .expect("include summary");
        assert_eq!(view.summary.selected_count, 1);
        assert_eq!(view.statuses[0].state, "selected");
        assert_eq!(view.statuses[1].state, "unselected");
        assert_eq!(view.statuses[2].state, "unselected");
        statuses_match_view(&result_store, &include, &paths);

        // A stale probe under "a" must not reach the "a-keep" sibling.
        let root = target_path.to_string_lossy().into_owned();
        let stale_children = result_store
            .tree_children(&ResultTreeChildrenQuery {
                parent_path: root,
                filter: ResultFilter::Stale,
                page_index: 0,
                sort: ResultTreeChildSort::BytesDescNameAsc,
            })
            .expect("stale children");
        let stale_paths = stale_children
            .rows
            .iter()
            .map(|row| row.path.as_str())
            .collect::<Vec<_>>();
        assert!(stale_paths.contains(&a.as_str()));
        assert!(!stale_paths.contains(&a_keep.as_str()));
        assert!(!stale_paths.contains(&a0.as_str()));

        assert_eq!(
            result_store
                .tree_reveal(&a_keep_file, ResultFilter::Stale)
                .expect("sibling reveal")
                .relative_index,
            None
        );
        assert!(result_store
            .tree_reveal(&a_file, ResultFilter::Stale)
            .expect("matching reveal")
            .relative_index
            .is_some());
    }

    #[test]
    fn tree_children_matches_tree_window_projection() {
        let target = tempdir().expect("target directory");
        std::fs::create_dir(target.path().join("folder")).expect("folder");
        std::fs::write(target.path().join("root.bin"), [1_u8; 512]).expect("root file");
        std::fs::write(target.path().join("folder/a.bin"), [2_u8; 256]).expect("a");
        std::fs::write(target.path().join("folder/b.bin"), [3_u8; 64]).expect("b");
        let (target_path, _store_dir, _store_path, result_store) =
            stored_scan(target.path(), "children-parity.sqlite");

        let root_path = target_path.to_string_lossy().into_owned();
        let folder_path = target_path.join("folder").to_string_lossy().into_owned();
        let window = result_store
            .tree_window(&ResultTreeQuery {
                filter: ResultFilter::All,
                expanded_paths: vec![root_path.clone(), folder_path.clone()],
                page_index: 0,
                selection: ResultSelection {
                    matching_filters: Vec::new(),
                    included_paths: Vec::new(),
                    excluded_paths: Vec::new(),
                },
                reveal_path: None,
            })
            .expect("tree window");

        let root_page = result_store
            .tree_children(&ResultTreeChildrenQuery {
                parent_path: root_path.clone(),
                filter: ResultFilter::All,
                page_index: 0,
                sort: ResultTreeChildSort::BytesDescNameAsc,
            })
            .expect("root children");
        let folder_page = result_store
            .tree_children(&ResultTreeChildrenQuery {
                parent_path: folder_path.clone(),
                filter: ResultFilter::All,
                page_index: 0,
                sort: ResultTreeChildSort::BytesDescNameAsc,
            })
            .expect("folder children");

        let mut projected = vec![(window.root.path.clone(), window.root.logical_bytes)];
        projected.extend(
            root_page
                .rows
                .iter()
                .chain(folder_page.rows.iter())
                .map(|row| (row.path.clone(), row.logical_bytes)),
        );
        let mut window_projection = vec![(window.root.path.clone(), window.root.logical_bytes)];
        window_projection.extend(
            window
                .rows
                .iter()
                .map(|row| (row.path.clone(), row.logical_bytes)),
        );
        assert_eq!(projected, window_projection);

        assert_eq!(root_page.parent.logical_bytes, window.root.logical_bytes);
        assert_eq!(root_page.parent.depth, window.root.depth);
        assert_eq!(root_page.parent.has_children, window.root.has_children);
        assert_eq!(
            root_page.parent.children_complete,
            window.root.children_complete
        );
    }

    #[test]
    fn tree_window_reports_queryable_children_not_omissions() {
        let target = tempdir().expect("target directory");
        std::fs::write(target.path().join("only.bin"), [1_u8; 64]).expect("root file");
        let target_path = canonicalize_existing_path(target.path()).expect("canonical target");
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("queryable-children.sqlite");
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

        let root_path = target_path.to_string_lossy().into_owned();
        let only_path = target_path.join("only.bin").to_string_lossy().into_owned();
        {
            let connection = rusqlite::Connection::open(&store_path).expect("store connection");
            connection
                .execute(
                    "UPDATE entries SET visible = 0, deletion_authorized = 0 WHERE path = ?1",
                    rusqlite::params![&only_path],
                )
                .expect("hide the only child");
            connection
                .execute(
                    "UPDATE entries SET folded_files = 1, folded_bytes = 64 WHERE path = ?1",
                    rusqlite::params![&root_path],
                )
                .expect("record the folded child");
        }

        let result_store = ScanResultStore::open(&store_path).expect("result store");
        let stale = result_store
            .tree_window(&ResultTreeQuery {
                filter: ResultFilter::Stale,
                expanded_paths: vec![root_path.clone()],
                page_index: 0,
                selection: ResultSelection {
                    matching_filters: Vec::new(),
                    included_paths: Vec::new(),
                    excluded_paths: Vec::new(),
                },
                reveal_path: None,
            })
            .expect("stale tree window");
        assert_eq!(stale.total, 0);
        assert!(
            !stale.root.has_children,
            "a root with zero queryable children must not advertise an expander"
        );
        assert!(stale.root.children_complete);

        let all = result_store
            .tree_window(&ResultTreeQuery {
                filter: ResultFilter::All,
                expanded_paths: vec![root_path.clone()],
                page_index: 0,
                selection: ResultSelection {
                    matching_filters: Vec::new(),
                    included_paths: Vec::new(),
                    excluded_paths: Vec::new(),
                },
                reveal_path: None,
            })
            .expect("all tree window");
        assert!(
            all.root.has_children,
            "the hidden row is still queryable under the all filter"
        );
    }

    /// Counts SQLite VM steps for one action so a query that degrades into
    /// whole-store work trips the assertion instead of only slowing down.
    fn measure_vm_steps(store: &mut ScanResultStore, action: impl FnOnce(&ScanResultStore)) -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::Arc;

        let counter = Arc::new(AtomicU64::new(0));
        let handle = Arc::clone(&counter);
        store
            .connection
            .progress_handler(
                100,
                Some(move || {
                    handle.fetch_add(100, Ordering::Relaxed);
                    false
                }),
            )
            .expect("progress handler");
        action(store);
        store
            .connection
            .progress_handler(0, None::<fn() -> bool>)
            .expect("clear progress handler");
        counter.load(Ordering::Relaxed)
    }

    #[allow(clippy::too_many_arguments)]
    fn fixture_entry<'a>(
        dir_id: Option<i64>,
        parent_id: Option<i64>,
        path: &'a str,
        parent_path: Option<&'a str>,
        kind: i64,
        logical_bytes: u64,
        sequence: u64,
        subtree_mask: u8,
    ) -> StoredEntry<'a> {
        let name = path
            .rsplit(['/', '\\'])
            .find(|segment| !segment.is_empty())
            .unwrap_or(path);
        StoredEntry {
            dir_id,
            parent_id,
            name,
            path: Some(path),
            parent_path,
            sequence,
            kind,
            visible: true,
            deletion_authorized: true,
            logical_bytes,
            cleanup_bytes: logical_bytes,
            allocated_bytes: Some(logical_bytes),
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
            metadata_bytes: 0,
            modified_secs: 1_700_000_000,
            modified_nanos: 0,
            changed_secs: 1_700_000_000,
            changed_nanos: 0,
            object_device: None,
            object_inode: None,
            object_file_id: None,
            verdict: 1,
            large: false,
            stale: false,
            subtree_mask,
            permanent_safe: true,
            category_index: Some(0),
            non_utf8: false,
        }
    }

    /// Builds a queryable store directly, with `folders` folders of
    /// `files_per_folder` one-byte files. The layout makes a full scan cost
    /// proportional to every row, so a scoped query can be compared against it.
    fn query_fixture_store(
        directory: &std::path::Path,
        store_name: &str,
        folders: u64,
        files_per_folder: u64,
    ) -> (std::path::PathBuf, String, String) {
        let store_path = directory.join(store_name);
        let root = fixture_path(&[]);
        let sample_folder = fixture_path(&["dir-0000"]);
        let mut store = ScanStore::create(
            store_path.clone(),
            StoreQuota {
                budget_bytes: 256 * 1024 * 1024,
                protected_reserve_bytes: 0,
            },
        )
        .expect("store");
        store
            .set_scan_context(&root, "", "darwin", 1_700_000_000, 90 * 86_400, 1_000_000)
            .expect("scan context");
        let root_mask = if folders > 0 {
            super::super::model::SUBTREE_MASK_HAS_CHILD | super::super::model::SUBTREE_MASK_SAFE
        } else {
            0
        };
        let folder_mask = if files_per_folder > 0 {
            super::super::model::SUBTREE_MASK_HAS_CHILD | super::super::model::SUBTREE_MASK_SAFE
        } else {
            0
        };
        store
            .insert_entry(&fixture_entry(
                Some(1),
                None,
                &root,
                None,
                0,
                folders * files_per_folder,
                0,
                root_mask,
            ))
            .expect("root entry");
        for folder in 0..folders {
            let folder_dir_id = i64::try_from(folder + 2).expect("folder dir id");
            let folder_name = format!("dir-{folder:04}");
            let folder_path = fixture_path(&[&folder_name]);
            store
                .insert_entry(&fixture_entry(
                    Some(folder_dir_id),
                    Some(1),
                    &folder_path,
                    Some(&root),
                    0,
                    files_per_folder,
                    folder + 1,
                    folder_mask,
                ))
                .expect("folder entry");
            for file in 0..files_per_folder {
                let file_name = format!("file-{file:04}.bin");
                let file_path = child_path(std::path::Path::new(&folder_path), &[&file_name]);
                store
                    .insert_entry(&fixture_entry(
                        None,
                        Some(folder_dir_id),
                        &file_path,
                        Some(&folder_path),
                        1,
                        1,
                        folder * files_per_folder + file + 2,
                        0,
                    ))
                    .expect("file entry");
            }
        }
        store.finish().expect("finish store");
        (store_path, root, sample_folder)
    }

    fn stale_query_fixture_store(
        directory: &std::path::Path,
        store_name: &str,
        folders: u64,
        files_per_folder: u64,
    ) -> std::path::PathBuf {
        let store_path = directory.join(store_name);
        let root = FIXTURE_ROOT;
        let mut store = ScanStore::create(
            store_path.clone(),
            StoreQuota {
                budget_bytes: 256 * 1024 * 1024,
                protected_reserve_bytes: 0,
            },
        )
        .expect("store");
        store
            .set_scan_context(root, "", "darwin", 1_700_000_000, 90 * 86_400, 1_000_000)
            .expect("scan context");
        let root_mask = if folders > 0 {
            super::super::model::SUBTREE_MASK_HAS_CHILD
                | super::super::model::SUBTREE_MASK_SAFE
                | if files_per_folder > 0 {
                    super::super::model::SUBTREE_MASK_STALE
                } else {
                    0
                }
        } else {
            0
        };
        let folder_mask = if files_per_folder > 0 {
            super::super::model::SUBTREE_MASK_HAS_CHILD
                | super::super::model::SUBTREE_MASK_SAFE
                | super::super::model::SUBTREE_MASK_STALE
        } else {
            0
        };
        store
            .insert_entry(&fixture_entry(
                Some(1),
                None,
                root,
                None,
                0,
                folders * files_per_folder,
                0,
                root_mask,
            ))
            .expect("root entry");
        for folder in 0..folders {
            let folder_dir_id = i64::try_from(folder + 2).expect("folder dir id");
            let folder_name = format!("dir-{folder:04}");
            let folder_path = fixture_path(&[&folder_name]);
            store
                .insert_entry(&fixture_entry(
                    Some(folder_dir_id),
                    Some(1),
                    &folder_path,
                    Some(root),
                    0,
                    files_per_folder,
                    folder + 1,
                    folder_mask,
                ))
                .expect("folder entry");
            for file in 0..files_per_folder {
                let file_name = format!("file-{file:04}.bin");
                let file_path = child_path(std::path::Path::new(&folder_path), &[&file_name]);
                let mut entry = fixture_entry(
                    None,
                    Some(folder_dir_id),
                    &file_path,
                    Some(&folder_path),
                    1,
                    1,
                    folder * files_per_folder + file + folders + 1,
                    0,
                );
                entry.stale = true;
                store.insert_entry(&entry).expect("stale file entry");
            }
        }
        store.finish().expect("finish store");
        store_path
    }

    fn invalidate_stale_selection_receipt(connection: &Connection) {
        connection
            .execute(
                "DELETE FROM scan_meta WHERE key = ?1",
                params![STALE_SELECTION_RECEIPT_VERSION_KEY],
            )
            .expect("invalidate stale selection receipt");
    }

    #[test]
    fn empty_selection_view_executes_no_whole_store_work() {
        let temp = tempdir().expect("tempdir");
        let (store_path, root, folder) =
            query_fixture_store(temp.path(), "empty-selection.sqlite", 40, 25);
        let file = child_path(std::path::Path::new(&folder), &["file-0000.bin"]);
        let empty = ResultSelection {
            matching_filters: Vec::new(),
            included_paths: Vec::new(),
            excluded_paths: Vec::new(),
        };
        let mut store = ScanResultStore::open(&store_path).expect("store");
        let steps = measure_vm_steps(&mut store, |store| {
            let view = store
                .tree_selection_view(&empty, &[root.clone(), folder.clone(), file.clone()])
                .expect("tree selection view");
            assert_eq!(view.summary.selected_count, 0);
            assert_eq!(view.summary.estimated_cleanup_bytes, 0);
            assert!(view
                .statuses
                .iter()
                .all(|status| status.state == "unselected"));
        });
        assert!(
            steps < 1_000,
            "an empty selection executed {steps} VM steps"
        );
    }

    fn explicit_selection_steps(folders: u64) -> u64 {
        let temp = tempdir().expect("tempdir");
        let (store_path, root, folder) = query_fixture_store(
            temp.path(),
            &format!("explicit-scale-{folders}.sqlite"),
            folders,
            25,
        );
        let file = child_path(std::path::Path::new(&folder), &["file-0000.bin"]);
        let selection = ResultSelection {
            matching_filters: Vec::new(),
            included_paths: vec![folder.clone()],
            excluded_paths: Vec::new(),
        };
        let mut store = ScanResultStore::open(&store_path).expect("store");
        measure_vm_steps(&mut store, |store| {
            let view = store
                .tree_selection_view(&selection, &[root.clone(), folder.clone(), file.clone()])
                .expect("tree selection view");
            assert_eq!(view.summary.selected_count, 1);
            assert_eq!(view.statuses[1].state, "selected");
            assert_eq!(view.statuses[2].state, "included");
        })
    }

    #[test]
    fn explicit_folder_selection_work_does_not_track_store_size() {
        let small = explicit_selection_steps(50);
        let large = explicit_selection_steps(400);
        assert!(
            large < small * 3 + 3_000,
            "one included folder used {small} VM steps in a small store and {large} in an eight-times larger store"
        );
    }

    fn filtered_children_steps(folders: u64) -> u64 {
        let temp = tempdir().expect("tempdir");
        let (store_path, _root, folder) = query_fixture_store(
            temp.path(),
            &format!("children-scale-{folders}.sqlite"),
            folders,
            25,
        );
        let mut store = ScanResultStore::open(&store_path).expect("store");
        measure_vm_steps(&mut store, |store| {
            let page = store
                .tree_children(&ResultTreeChildrenQuery {
                    parent_path: folder.clone(),
                    filter: ResultFilter::Safe,
                    page_index: 0,
                    sort: ResultTreeChildSort::BytesDescNameAsc,
                })
                .expect("filtered children");
            assert_eq!(page.total, 25);
        })
    }

    #[test]
    fn filtered_children_work_does_not_track_store_size() {
        let small = filtered_children_steps(50);
        let large = filtered_children_steps(400);
        assert!(
            large < small * 3 + 3_000,
            "one folder's filtered children used {small} VM steps in a small store and {large} in an eight-times larger store"
        );
    }

    #[test]
    fn filter_selection_reports_selected_mixed_and_exclusion() {
        let target = tempdir().expect("target directory");
        std::fs::create_dir(target.path().join("folder")).expect("folder");
        std::fs::write(target.path().join("folder/a.bin"), [1_u8; 128]).expect("a");
        std::fs::write(target.path().join("folder/b.bin"), [2_u8; 64]).expect("b");
        let (target_path, _store_dir, store_path, result_store) =
            stored_scan(target.path(), "selection-filter.sqlite");
        let folder = child_path(&target_path, &["folder"]);
        let a = child_path(&target_path, &["folder", "a.bin"]);
        let b = child_path(&target_path, &["folder", "b.bin"]);

        drop(result_store);
        let connection = rusqlite::Connection::open(&store_path).expect("store connection");
        connection
            .execute(
                "UPDATE entries SET modified_epoch = 0, stale = 1 WHERE path = ?1",
                rusqlite::params![&a],
            )
            .expect("mark a stale");
        invalidate_stale_selection_receipt(&connection);
        drop(connection);

        let result_store = ScanResultStore::open(&store_path).expect("result store");
        let selection = ResultSelection {
            matching_filters: vec![ResultFilter::Stale],
            included_paths: Vec::new(),
            excluded_paths: Vec::new(),
        };
        let view = result_store
            .tree_selection_view(&selection, &[folder.clone(), a.clone(), b.clone()])
            .expect("filter selection view");
        assert_eq!(view.summary.selected_count, 1);
        assert_eq!(view.statuses[0].state, "mixed");
        assert_eq!(view.statuses[1].state, "selected");
        assert_eq!(view.statuses[2].state, "unselected");

        let legacy = result_store
            .selection_view(&selection, std::slice::from_ref(&a))
            .expect("legacy filter selection view");
        assert_eq!(legacy.summary.selected_count, 1);
        assert_eq!(legacy.statuses[0].state, "selected");

        let excluded = ResultSelection {
            matching_filters: vec![ResultFilter::Stale],
            included_paths: Vec::new(),
            excluded_paths: vec![a.clone()],
        };
        let view = result_store
            .tree_selection_view(&excluded, &[folder.clone(), a.clone()])
            .expect("excluded filter selection view");
        assert_eq!(view.summary.selected_count, 0);
        assert_eq!(view.statuses[1].state, "unselected");

        let include_over_exclude = ResultSelection {
            matching_filters: vec![ResultFilter::Stale],
            included_paths: vec![a.clone()],
            excluded_paths: vec![a.clone()],
        };
        let view = result_store
            .tree_selection_view(&include_over_exclude, std::slice::from_ref(&a))
            .expect("include over exclusion view");

        assert_eq!(view.statuses[0].state, "selected");
        assert_eq!(view.summary.selected_count, 1);
    }

    fn statuses_match_view(store: &ScanResultStore, selection: &ResultSelection, paths: &[String]) {
        let view = store
            .tree_selection_view(selection, paths)
            .expect("tree selection view");
        let statuses = store
            .tree_selection_statuses(selection, paths)
            .expect("tree selection statuses");
        assert_eq!(statuses.len(), view.statuses.len());
        for (status, expected) in statuses.iter().zip(view.statuses.iter()) {
            assert_eq!(status.path, expected.path);
            assert_eq!(status.state, expected.state, "state for {}", status.path);
            assert_eq!(status.included_by_path, expected.included_by_path);
            assert_eq!(status.included_by_name, expected.included_by_name);
        }
    }

    #[test]
    fn status_only_query_matches_tree_selection_view() {
        let target = tempdir().expect("target directory");
        std::fs::create_dir(target.path().join("folder")).expect("folder");
        std::fs::write(target.path().join("folder/a.bin"), [1_u8; 128]).expect("a");
        std::fs::write(target.path().join("folder/b.bin"), [2_u8; 64]).expect("b");
        let (target_path, _store_dir, store_path, result_store) =
            stored_scan(target.path(), "selection-parity.sqlite");
        let folder = child_path(&target_path, &["folder"]);
        let a = child_path(&target_path, &["folder", "a.bin"]);
        let b = child_path(&target_path, &["folder", "b.bin"]);
        let unknown = target_path.join("missing").to_string_lossy().into_owned();

        drop(result_store);
        let connection = rusqlite::Connection::open(&store_path).expect("store connection");
        connection
            .execute(
                "UPDATE entries SET modified_epoch = 0, stale = 1 WHERE path = ?1",
                rusqlite::params![&a],
            )
            .expect("mark a stale");
        drop(connection);
        let result_store = ScanResultStore::open(&store_path).expect("result store");
        let paths = vec![folder.clone(), a.clone(), b.clone(), unknown];

        for selection in [
            ResultSelection {
                matching_filters: Vec::new(),
                included_paths: Vec::new(),
                excluded_paths: Vec::new(),
            },
            ResultSelection {
                matching_filters: Vec::new(),
                included_paths: vec![a.clone()],
                excluded_paths: Vec::new(),
            },
            ResultSelection {
                matching_filters: Vec::new(),
                included_paths: vec![folder.clone()],
                excluded_paths: Vec::new(),
            },
            ResultSelection {
                matching_filters: vec![ResultFilter::Stale],
                included_paths: Vec::new(),
                excluded_paths: Vec::new(),
            },
            ResultSelection {
                matching_filters: vec![ResultFilter::Stale],
                included_paths: Vec::new(),
                excluded_paths: vec![a.clone()],
            },
            ResultSelection {
                matching_filters: vec![ResultFilter::Stale],
                included_paths: vec![a.clone()],
                excluded_paths: vec![a.clone()],
            },
            ResultSelection {
                matching_filters: vec![ResultFilter::Large],
                included_paths: Vec::new(),
                excluded_paths: Vec::new(),
            },
        ] {
            statuses_match_view(&result_store, &selection, &paths);
        }
    }

    fn sparse_status_steps(folders: u64) -> u64 {
        let temp = tempdir().expect("tempdir");
        let (store_path, root, folder) = query_fixture_store(
            temp.path(),
            &format!("status-scale-{folders}.sqlite"),
            folders,
            25,
        );
        let file0 = child_path(std::path::Path::new(&folder), &["file-0000.bin"]);
        let connection = rusqlite::Connection::open(&store_path).expect("store connection");
        connection
            .execute(
                "UPDATE entries SET stale = 1 WHERE path = ?1",
                rusqlite::params![&file0],
            )
            .expect("mark one file stale");
        drop(connection);
        let mut store = ScanResultStore::open(&store_path).expect("store");
        let selection = ResultSelection {
            matching_filters: vec![ResultFilter::Stale],
            included_paths: Vec::new(),
            excluded_paths: Vec::new(),
        };
        let paths = vec![root, folder, file0, fixture_path(&["dir-0001"])];
        measure_vm_steps(&mut store, |store| {
            let statuses = store
                .tree_selection_statuses(&selection, &paths)
                .expect("statuses");
            assert_eq!(statuses[2].state, "selected");
            assert_eq!(statuses[3].state, "unselected");
        })
    }

    #[test]
    fn status_only_work_does_not_track_store_size() {
        let small = sparse_status_steps(50);
        let large = sparse_status_steps(400);
        assert!(
            large < small * 3 + 3_000,
            "one status window used {small} VM steps in a small store and {large} in an eight-times larger store"
        );
    }

    #[test]
    fn filtered_children_and_reveal_scope_positive_and_negative_subtrees() {
        let temp = tempdir().expect("tempdir");
        let (store_path, root, folder) =
            query_fixture_store(temp.path(), "filter-scope.sqlite", 4, 3);
        let dir1 = fixture_path(&["dir-0001"]);
        let (folder_lower, folder_upper) = descendant_bounds(&folder).expect("folder bounds");
        let (dir1_lower, dir1_upper) = descendant_bounds(&dir1).expect("dir1 bounds");
        let connection = rusqlite::Connection::open(&store_path).expect("store connection");
        connection
            .execute(
                "UPDATE entries SET stale = 1, large = 1, modified_epoch = 0
                  WHERE path >= ?1 AND path < ?2",
                rusqlite::params![folder_lower, folder_upper],
            )
            .expect("mark dir-0000 stale and large");
        connection
            .execute(
                "UPDATE entries SET verdict = 0 WHERE path >= ?1 AND path < ?2",
                rusqlite::params![dir1_lower, dir1_upper],
            )
            .expect("mark dir-0001 review");
        drop(connection);
        let store = ScanResultStore::open(&store_path).expect("store");
        let file0 = child_path(std::path::Path::new(&folder), &["file-0000.bin"]);
        let file1 = child_path(std::path::Path::new(&dir1), &["file-0000.bin"]);

        let children = |parent: &str, filter: ResultFilter| {
            store
                .tree_children(&ResultTreeChildrenQuery {
                    parent_path: parent.to_owned(),
                    filter,
                    page_index: 0,
                    sort: ResultTreeChildSort::BytesDescNameAsc,
                })
                .expect("filtered children")
        };

        let stale_root = children(&root, ResultFilter::Stale);
        assert_eq!(stale_root.total, 1);
        assert_eq!(stale_root.rows[0].path, folder);
        assert!(stale_root.rows[0].context_only);
        assert!(stale_root.rows[0].has_children);

        let stale_negative = children(&dir1, ResultFilter::Stale);
        assert_eq!(stale_negative.total, 0);

        let review_root = children(&root, ResultFilter::Review);
        assert_eq!(review_root.total, 1);
        assert_eq!(review_root.rows[0].path, dir1);
        assert!(review_root.rows[0].context_only);

        let large_root = children(&root, ResultFilter::Large);
        assert_eq!(large_root.total, 1);
        assert_eq!(large_root.rows[0].path, folder);

        let stale_files = children(&folder, ResultFilter::Stale);
        assert_eq!(stale_files.total, 3);
        assert!(stale_files
            .rows
            .iter()
            .all(|row| !row.context_only && row.stale));

        assert!(store
            .tree_reveal(&file0, ResultFilter::Stale)
            .expect("positive reveal")
            .relative_index
            .is_some());
        assert_eq!(
            store
                .tree_reveal(&file1, ResultFilter::Stale)
                .expect("negative reveal")
                .relative_index,
            None
        );
        assert!(store
            .tree_reveal(&file0, ResultFilter::Large)
            .expect("large reveal")
            .relative_index
            .is_some());
        assert!(store
            .tree_reveal(&file1, ResultFilter::Review)
            .expect("review reveal")
            .relative_index
            .is_some());
    }

    fn expected_summary(
        store: &ScanResultStore,
        selection: &ResultSelection,
    ) -> ResultSelectionSummary {
        with_selection_expression(&store.connection, selection, &[], |connection| {
            let predicate = selection_predicate(selection);
            let hint = selection_index_hint(connection, selection)?;
            selection_summary(connection, predicate.as_deref(), hint)
        })
        .expect("global summary")
    }

    fn assert_summary_eq(actual: &ResultSelectionSummary, expected: &ResultSelectionSummary) {
        assert_eq!(actual.selected_count, expected.selected_count);
        assert_eq!(
            actual.estimated_cleanup_bytes,
            expected.estimated_cleanup_bytes
        );
        assert_eq!(actual.folder_count, expected.folder_count);
    }

    #[test]
    fn canonical_stale_receipt_matches_authoritative_summary_and_old_store_fallback() {
        let temp = tempdir().expect("tempdir");
        let store_path = temp.path().join("stale-receipt-parity.sqlite");
        let root = FIXTURE_ROOT;
        let mut store = ScanStore::create(
            store_path.clone(),
            StoreQuota {
                budget_bytes: 256 * 1024 * 1024,
                protected_reserve_bytes: 0,
            },
        )
        .expect("store");
        store
            .set_scan_context(root, "", "darwin", 1_700_000_000, 90 * 86_400, 1_000_000)
            .expect("scan context");
        store
            .insert_entry(&fixture_entry(Some(1), None, root, None, 0, 41, 0, 0))
            .expect("root");

        let insert_file = |store: &mut ScanStore,
                           path: &str,
                           sequence: u64,
                           cleanup_bytes: u64,
                           visible: bool,
                           deletion_authorized: bool,
                           stale: bool| {
            let mut entry = fixture_entry(
                None,
                Some(1),
                path,
                Some(root),
                1,
                cleanup_bytes,
                sequence,
                0,
            );
            entry.cleanup_bytes = cleanup_bytes;
            entry.visible = visible;
            entry.deletion_authorized = deletion_authorized;
            entry.stale = stale;
            store.insert_entry(&entry).expect("file entry");
        };
        let a_old = fixture_path(&["a-old"]);
        insert_file(&mut store, &a_old, 1, 11, true, true, true);
        insert_file(
            &mut store,
            &fixture_path(&["a-old-keep"]),
            2,
            0,
            true,
            true,
            true,
        );
        insert_file(
            &mut store,
            &fixture_path(&["a0-old"]),
            3,
            0,
            true,
            true,
            true,
        );
        insert_file(
            &mut store,
            &fixture_path(&["hidden-old"]),
            4,
            13,
            false,
            true,
            true,
        );
        insert_file(
            &mut store,
            &fixture_path(&["unauthorized-old"]),
            5,
            17,
            true,
            false,
            true,
        );
        insert_file(
            &mut store,
            &fixture_path(&["fresh"]),
            6,
            19,
            true,
            true,
            false,
        );
        store.finish().expect("finish store");

        let selection = ResultSelection {
            matching_filters: vec![ResultFilter::Stale],
            included_paths: Vec::new(),
            excluded_paths: Vec::new(),
        };
        let result_store = ScanResultStore::open(&store_path).expect("result store");
        let expected = expected_summary(&result_store, &selection);
        let actual = result_store
            .tree_selection_view(&selection, &[])
            .expect("receipt summary")
            .summary;
        assert_summary_eq(&actual, &expected);
        assert_eq!(actual.selected_count, 3);
        assert_eq!(actual.estimated_cleanup_bytes, 11);
        assert_eq!(actual.folder_count, 0);

        let customized = ResultSelection {
            excluded_paths: vec![a_old],
            ..selection.clone()
        };
        let customized_expected = expected_summary(&result_store, &customized);
        let customized_actual = result_store
            .tree_selection_view(&customized, &[])
            .expect("customized fallback summary")
            .summary;
        assert_summary_eq(&customized_actual, &customized_expected);
        drop(result_store);

        let connection = Connection::open(&store_path).expect("store connection");
        invalidate_stale_selection_receipt(&connection);
        drop(connection);
        let old_store = ScanResultStore::open(&store_path).expect("old result store");
        let old_actual = old_store
            .tree_selection_view(&selection, &[])
            .expect("old-store fallback summary")
            .summary;
        assert_summary_eq(&old_actual, &expected);
    }

    #[test]
    fn unusable_stale_receipt_metadata_falls_back_to_authoritative_summary() {
        let temp = tempdir().expect("tempdir");
        let store_path =
            stale_query_fixture_store(temp.path(), "unusable-stale-receipt.sqlite", 2, 3);
        let selection = ResultSelection {
            matching_filters: vec![ResultFilter::Stale],
            included_paths: Vec::new(),
            excluded_paths: Vec::new(),
        };
        let cases: [(&str, &str, Option<&[u8]>); 11] = [
            (
                "invalid UTF-8 version",
                STALE_SELECTION_RECEIPT_VERSION_KEY,
                Some(b"\xff"),
            ),
            (
                "nonnumeric version",
                STALE_SELECTION_RECEIPT_VERSION_KEY,
                Some(b"invalid"),
            ),
            (
                "unsupported version",
                STALE_SELECTION_RECEIPT_VERSION_KEY,
                Some(b"2"),
            ),
            ("missing count", STALE_SELECTION_RECEIPT_COUNT_KEY, None),
            (
                "nonnumeric count",
                STALE_SELECTION_RECEIPT_COUNT_KEY,
                Some(b"invalid"),
            ),
            ("missing bytes", STALE_SELECTION_RECEIPT_BYTES_KEY, None),
            (
                "nonnumeric bytes",
                STALE_SELECTION_RECEIPT_BYTES_KEY,
                Some(b"invalid"),
            ),
            (
                "oversized bytes",
                STALE_SELECTION_RECEIPT_BYTES_KEY,
                Some(b"18446744073709551615"),
            ),
            ("missing folders", STALE_SELECTION_RECEIPT_FOLDERS_KEY, None),
            (
                "nonnumeric folders",
                STALE_SELECTION_RECEIPT_FOLDERS_KEY,
                Some(b"invalid"),
            ),
            (
                "nonzero folders",
                STALE_SELECTION_RECEIPT_FOLDERS_KEY,
                Some(b"1"),
            ),
        ];

        for (label, corrupt_key, corrupt_value) in cases {
            let connection = Connection::open(&store_path).expect("store connection");
            for (key, value) in [
                (STALE_SELECTION_RECEIPT_VERSION_KEY, b"1".as_slice()),
                (STALE_SELECTION_RECEIPT_COUNT_KEY, b"6".as_slice()),
                (STALE_SELECTION_RECEIPT_BYTES_KEY, b"6".as_slice()),
                (STALE_SELECTION_RECEIPT_FOLDERS_KEY, b"0".as_slice()),
            ] {
                connection
                    .execute(
                        "INSERT OR REPLACE INTO scan_meta(key, value) VALUES (?1, ?2)",
                        params![key, value],
                    )
                    .expect("restore valid receipt");
            }
            match corrupt_value {
                Some(value) => {
                    connection
                        .execute(
                            "UPDATE scan_meta SET value = ?2 WHERE key = ?1",
                            params![corrupt_key, value],
                        )
                        .expect("corrupt receipt");
                }
                None => {
                    connection
                        .execute("DELETE FROM scan_meta WHERE key = ?1", params![corrupt_key])
                        .expect("remove receipt field");
                }
            }
            drop(connection);

            let store = ScanResultStore::open(&store_path).expect("result store");
            assert!(
                store
                    .canonical_stale_selection_receipt(&selection)
                    .expect("receipt probe")
                    .is_none(),
                "{label} remained trusted"
            );
            let expected = expected_summary(&store, &selection);
            let actual = store
                .tree_selection_view(&selection, &[])
                .unwrap_or_else(|error| panic!("{label} blocked fallback: {error}"))
                .summary;
            assert_summary_eq(&actual, &expected);
        }
    }

    fn canonical_stale_summary_steps(folders: u64) -> u64 {
        let temp = tempdir().expect("tempdir");
        let store_path = stale_query_fixture_store(
            temp.path(),
            &format!("stale-receipt-scale-{folders}.sqlite"),
            folders,
            25,
        );
        let mut store = ScanResultStore::open(&store_path).expect("store");
        let selection = ResultSelection {
            matching_filters: vec![ResultFilter::Stale],
            included_paths: Vec::new(),
            excluded_paths: Vec::new(),
        };
        measure_vm_steps(&mut store, |store| {
            let summary = store
                .tree_selection_view(&selection, &[])
                .expect("receipt summary")
                .summary;
            assert_eq!(summary.selected_count, folders * 25);
            assert_eq!(summary.estimated_cleanup_bytes, folders * 25);
            assert_eq!(summary.folder_count, 0);
        })
    }

    #[test]
    fn canonical_stale_receipt_work_does_not_track_match_count() {
        let small = canonical_stale_summary_steps(20);
        let large = canonical_stale_summary_steps(200);
        assert!(
            large < small * 2 + 1_000,
            "canonical Stale used {small} VM steps for 500 matches and {large} for 5,000 matches"
        );
    }

    #[test]
    fn stale_directory_receipt_falls_back_to_normalized_roots() {
        let temp = tempdir().expect("tempdir");
        let store_path = temp.path().join("stale-directory-fallback.sqlite");
        let root = FIXTURE_ROOT;
        let folder = fixture_path(&["stale-folder"]);
        let child = fixture_path(&["stale-folder", "old.bin"]);
        let mut store = ScanStore::create(
            store_path.clone(),
            StoreQuota {
                budget_bytes: 256 * 1024 * 1024,
                protected_reserve_bytes: 0,
            },
        )
        .expect("store");
        store
            .set_scan_context(root, "", "darwin", 1_700_000_000, 90 * 86_400, 1_000_000)
            .expect("scan context");
        store
            .insert_entry(&fixture_entry(Some(1), None, root, None, 0, 10, 0, 0))
            .expect("root");
        let mut stale_folder = fixture_entry(Some(2), Some(1), &folder, Some(root), 0, 10, 1, 0);
        stale_folder.stale = true;
        store.insert_entry(&stale_folder).expect("stale folder");
        let mut stale_child = fixture_entry(None, Some(2), &child, Some(&folder), 1, 3, 2, 0);
        stale_child.stale = true;
        store.insert_entry(&stale_child).expect("stale child");
        store.finish().expect("finish store");

        let selection = ResultSelection {
            matching_filters: vec![ResultFilter::Stale],
            included_paths: Vec::new(),
            excluded_paths: Vec::new(),
        };
        let result_store = ScanResultStore::open(&store_path).expect("result store");
        let expected = expected_summary(&result_store, &selection);
        let actual = result_store
            .tree_selection_view(&selection, &[])
            .expect("normalized fallback")
            .summary;
        assert_summary_eq(&actual, &expected);
        assert_eq!(actual.selected_count, 1);
        assert_eq!(actual.estimated_cleanup_bytes, 10);
        assert_eq!(actual.folder_count, 1);
    }

    #[test]
    fn cancelled_store_does_not_publish_stale_selection_receipt() {
        let temp = tempdir().expect("tempdir");
        let store_path = temp.path().join("cancelled-stale-receipt.sqlite");
        let root = FIXTURE_ROOT;
        let mut store = ScanStore::create(
            store_path.clone(),
            StoreQuota {
                budget_bytes: 256 * 1024 * 1024,
                protected_reserve_bytes: 0,
            },
        )
        .expect("store");
        store
            .set_scan_context(root, "", "darwin", 1_700_000_000, 90 * 86_400, 1_000_000)
            .expect("scan context");
        store
            .insert_entry(&fixture_entry(Some(1), None, root, None, 0, 1, 0, 0))
            .expect("root");
        let old_bin = fixture_path(&["old.bin"]);
        let mut stale = fixture_entry(None, Some(1), &old_bin, Some(root), 1, 1, 1, 0);
        stale.stale = true;
        store.insert_entry(&stale).expect("stale file");
        store
            .finalize(
                super::super::store::ScanCompletion::Cancelled,
                &mut super::super::store::ScanSummary::default(),
                std::time::Instant::now(),
            )
            .expect("cancel store");
        drop(store);

        let result_store = ScanResultStore::open(&store_path).expect("cancelled result store");
        assert_eq!(
            optional_meta_u64(
                &result_store.connection,
                STALE_SELECTION_RECEIPT_VERSION_KEY
            ),
            Some(0)
        );
        let summary = result_store
            .tree_selection_view(
                &ResultSelection {
                    matching_filters: vec![ResultFilter::Stale],
                    included_paths: Vec::new(),
                    excluded_paths: Vec::new(),
                },
                &[],
            )
            .expect("cancelled fallback")
            .summary;
        assert_eq!(summary.selected_count, 0);
        assert_eq!(summary.estimated_cleanup_bytes, 0);
        assert_eq!(summary.folder_count, 0);
    }

    #[test]
    fn scoped_summary_matches_global_expression() {
        let target = tempdir().expect("target directory");
        std::fs::create_dir(target.path().join("folder")).expect("folder");
        std::fs::write(target.path().join("folder/a.bin"), [1_u8; 128]).expect("a");
        std::fs::write(target.path().join("folder/b.bin"), [2_u8; 64]).expect("b");
        let (target_path, _store_dir, store_path, result_store) =
            stored_scan(target.path(), "summary-parity.sqlite");
        let folder = child_path(&target_path, &["folder"]);
        let a = child_path(&target_path, &["folder", "a.bin"]);
        let b = child_path(&target_path, &["folder", "b.bin"]);

        drop(result_store);
        let connection = rusqlite::Connection::open(&store_path).expect("store connection");
        connection
            .execute(
                "UPDATE entries SET modified_epoch = 0, stale = 1 WHERE path = ?1",
                rusqlite::params![&a],
            )
            .expect("mark a stale");
        connection
            .execute(
                "UPDATE entries SET verdict = 0 WHERE path = ?1",
                rusqlite::params![&b],
            )
            .expect("mark b review");
        invalidate_stale_selection_receipt(&connection);
        drop(connection);
        let result_store = ScanResultStore::open(&store_path).expect("result store");

        let selections = [
            ResultSelection {
                matching_filters: Vec::new(),
                included_paths: vec![a.clone()],
                excluded_paths: Vec::new(),
            },
            ResultSelection {
                matching_filters: Vec::new(),
                included_paths: vec![folder.clone()],
                excluded_paths: Vec::new(),
            },
            ResultSelection {
                matching_filters: vec![ResultFilter::Stale],
                included_paths: Vec::new(),
                excluded_paths: Vec::new(),
            },
            ResultSelection {
                matching_filters: vec![ResultFilter::Review],
                included_paths: Vec::new(),
                excluded_paths: Vec::new(),
            },
            ResultSelection {
                matching_filters: vec![ResultFilter::Large],
                included_paths: Vec::new(),
                excluded_paths: Vec::new(),
            },
            ResultSelection {
                matching_filters: vec![ResultFilter::All],
                included_paths: Vec::new(),
                excluded_paths: Vec::new(),
            },
            ResultSelection {
                matching_filters: vec![ResultFilter::Stale, ResultFilter::Review],
                included_paths: Vec::new(),
                excluded_paths: Vec::new(),
            },
            ResultSelection {
                matching_filters: vec![ResultFilter::Stale],
                included_paths: Vec::new(),
                excluded_paths: vec![a.clone()],
            },
            ResultSelection {
                matching_filters: vec![ResultFilter::Stale],
                included_paths: vec![a.clone()],
                excluded_paths: vec![a.clone()],
            },
            ResultSelection {
                matching_filters: vec![ResultFilter::Stale],
                included_paths: vec![folder.clone()],
                excluded_paths: vec![b.clone()],
            },
        ];
        for selection in &selections {
            let expected = expected_summary(&result_store, selection);
            let actual = result_store
                .tree_selection_view(selection, &[])
                .expect("scoped summary")
                .summary;
            assert_eq!(actual.selected_count, expected.selected_count);
            assert_eq!(
                actual.estimated_cleanup_bytes,
                expected.estimated_cleanup_bytes
            );
            assert_eq!(actual.folder_count, expected.folder_count);
        }
    }

    fn summary_steps(folders: u64) -> u64 {
        let temp = tempdir().expect("tempdir");
        let (store_path, _root, folder) = query_fixture_store(
            temp.path(),
            &format!("summary-scale-{folders}.sqlite"),
            folders,
            25,
        );
        let connection = rusqlite::Connection::open(&store_path).expect("store connection");
        connection
            .execute(
                "UPDATE entries SET stale = 1 WHERE path = ?1",
                rusqlite::params![child_path(
                    std::path::Path::new(&folder),
                    &["file-0000.bin"]
                )],
            )
            .expect("mark one file stale");
        invalidate_stale_selection_receipt(&connection);
        drop(connection);
        let mut store = ScanResultStore::open(&store_path).expect("store");
        let selection = ResultSelection {
            matching_filters: vec![ResultFilter::Stale],
            included_paths: Vec::new(),
            excluded_paths: Vec::new(),
        };
        measure_vm_steps(&mut store, |store| {
            let summary = store
                .tree_selection_view(&selection, &[])
                .expect("scoped summary")
                .summary;
            assert_eq!(summary.selected_count, 1);
        })
    }

    #[test]
    fn top_down_summary_respects_unauthorized_root() {
        let temp = tempdir().expect("tempdir");
        let (store_path, root, _folder) =
            query_fixture_store(temp.path(), "unauthorized-root.sqlite", 3, 2);
        let connection = rusqlite::Connection::open(&store_path).expect("store connection");
        connection
            .execute(
                "UPDATE entries SET deletion_authorized = 0 WHERE path = ?1",
                rusqlite::params![&root],
            )
            .expect("unauthorize root");
        drop(connection);
        let result_store = ScanResultStore::open(&store_path).expect("result store");
        for filter in [ResultFilter::All, ResultFilter::Review] {
            let selection = ResultSelection {
                matching_filters: vec![filter],
                included_paths: Vec::new(),
                excluded_paths: Vec::new(),
            };
            let expected = expected_summary(&result_store, &selection);
            let actual = result_store
                .tree_selection_view(&selection, &[])
                .expect("scoped summary")
                .summary;
            assert_eq!(actual.selected_count, expected.selected_count);
            assert_eq!(
                actual.estimated_cleanup_bytes,
                expected.estimated_cleanup_bytes
            );
            assert_eq!(actual.folder_count, expected.folder_count);
            if filter == ResultFilter::All {
                assert!(
                    actual.selected_count >= 3,
                    "an unauthorized root must not absorb its selectable children"
                );
            }
        }
    }

    #[test]
    fn scoped_summary_work_does_not_track_store_size() {
        let small = summary_steps(50);
        let large = summary_steps(400);
        assert!(
            large < small * 3 + 3_000,
            "one summary used {small} VM steps in a small store and {large} in an eight-times larger store"
        );
    }

    #[test]
    fn descendant_match_sql_handles_posix_and_windows_roots() {
        let connection = rusqlite::Connection::open_in_memory().expect("memory db");
        connection
            .execute_batch(
                "CREATE TABLE entries (path TEXT PRIMARY KEY, visible INTEGER, verdict INTEGER, large INTEGER, stale INTEGER);
                 INSERT INTO entries VALUES ('/', 0, 0, 0, 0);
                 INSERT INTO entries VALUES ('/Users', 1, 1, 0, 0);
                 INSERT INTO entries VALUES ('C:\\', 0, 0, 0, 0);
                 INSERT INTO entries VALUES ('C:\\Temp', 1, 1, 0, 0);",
            )
            .expect("seed entries");
        let sql = format!(
            "SELECT {}",
            descendant_match_exists_sql(ResultFilter::Safe, "?1")
        );
        let posix_match: i64 = connection
            .query_row(&sql, rusqlite::params!["/"], |row| row.get(0))
            .expect("posix root query");
        let win_match: i64 = connection
            .query_row(&sql, rusqlite::params!["C:\\"], |row| row.get(0))
            .expect("windows root query");
        assert_eq!(posix_match, 1);
        assert_eq!(win_match, 1);
    }

    #[test]
    fn runtime_classifier_config_persists_in_store_and_matches_indexed_verdicts() {
        let home = tempdir().expect("home dir");
        let chrome_cache = home.path().join("Library/Caches/Google/Chrome/Default");
        let custom_npm = home.path().join(".custom-npm-cache");
        std::fs::create_dir_all(&chrome_cache).expect("chrome dir");
        std::fs::create_dir_all(&custom_npm).expect("custom npm dir");
        let chrome_file = chrome_cache.join("data.bin");
        let custom_file = custom_npm.join("pkg.tgz");
        std::fs::write(&chrome_file, vec![b'c'; 2_048]).expect("chrome file");
        std::fs::write(&custom_file, vec![b'n'; 2_048]).expect("custom file");

        let canonical_home = crate::scan::authority::canonicalize_existing_path(home.path())
            .expect("canonical home");
        let canonical_chrome = crate::scan::authority::canonicalize_existing_path(&chrome_file)
            .expect("canonical chrome");
        let canonical_custom_dir = crate::scan::authority::canonicalize_existing_path(&custom_npm)
            .expect("canonical custom dir");
        let canonical_custom_file =
            crate::scan::authority::canonicalize_existing_path(&custom_file)
                .expect("canonical custom file");

        let mut opts = options(canonical_home.clone());
        opts.home_path = canonical_home.to_string_lossy().into_owned();
        opts.large_bytes = 1_024;
        opts.preserve_prefixes = vec![
            crate::scan::authority::canonicalize_existing_path(&chrome_cache)
                .expect("canonical chrome cache"),
            canonical_custom_dir.clone(),
        ];

        let runtime = RuntimeClassifierConfig {
            category_absolute_overrides: vec![(
                "npm-cache".to_owned(),
                canonical_custom_dir.to_string_lossy().into_owned(),
            )],
            extra_temp_cache_absolute: Vec::new(),
            running_owners: vec!["Google Chrome".to_owned()],
        };
        let store_dir = tempdir().expect("store dir");
        let store_path = store_dir.path().join("runtime-classifier.sqlite");
        let cancel = AtomicBool::new(false);
        crate::scan::run_scan_to_store_with_runtime(
            &opts,
            runtime,
            &cancel,
            &mut |_| {},
            &store_path,
            StoreQuota::for_path(store_dir.path()).expect("quota"),
        )
        .expect("scan with runtime config");

        let result_store = ScanResultStore::open(&store_path).expect("open store");
        let chrome_receipt = result_store
            .receipt(&canonical_chrome.to_string_lossy())
            .expect("chrome receipt query")
            .expect("chrome receipt");
        assert_eq!(chrome_receipt.receipt.verdict, "review");
        assert!(chrome_receipt
            .vetoes
            .iter()
            .any(|veto| veto.contains("owning application is running: Google Chrome")));

        let custom_receipt = result_store
            .receipt(&canonical_custom_file.to_string_lossy())
            .expect("custom npm receipt query")
            .expect("custom npm receipt");
        assert_eq!(custom_receipt.receipt.verdict, "safe");
        assert_eq!(custom_receipt.category_label.as_deref(), Some("npm cache"));

        let safe_page = result_store.page(ResultFilter::Safe, 0).expect("safe page");
        assert!(safe_page
            .rows
            .iter()
            .any(|row| row.path == canonical_custom_file.to_string_lossy()));
        assert!(!safe_page
            .rows
            .iter()
            .any(|row| row.path == canonical_chrome.to_string_lossy()));
    }

    #[test]
    fn protected_folders_and_ancestors_stay_unauthorized_and_heuristic_safe_disables_permanent() {
        let home = tempdir().expect("home dir");
        let docs_dir = home.path().join("Documents");
        let docs_file = docs_dir.join("tax.pdf");
        let keychains_dir = home.path().join("Library/Keychains");
        let keychain_file = keychains_dir.join("login.keychain-db");
        let heuristic_dir = home.path().join("Library/Caches/UnknownTool");
        let heuristic_file = heuristic_dir.join("old.tmp");
        let npm_dir = home.path().join(".npm/_cacache");
        let npm_file = npm_dir.join("index.json");

        std::fs::create_dir_all(&docs_dir).expect("docs dir");
        std::fs::create_dir_all(&keychains_dir).expect("keychains dir");
        std::fs::create_dir_all(&heuristic_dir).expect("heuristic dir");
        std::fs::create_dir_all(&npm_dir).expect("npm dir");
        std::fs::write(&docs_file, vec![b'd'; 4_096]).expect("docs file");
        std::fs::write(&keychain_file, vec![b'k'; 4_096]).expect("keychain file");
        std::fs::write(&heuristic_file, vec![b'h'; 65_536]).expect("heuristic file");
        std::fs::write(&npm_file, vec![b'n'; 4_096]).expect("npm file");

        let canonical_home = crate::scan::authority::canonicalize_existing_path(home.path())
            .expect("canonical home");
        let canonical_docs =
            crate::scan::authority::canonicalize_existing_path(&docs_dir).expect("canonical docs");
        let canonical_library =
            crate::scan::authority::canonicalize_existing_path(&home.path().join("Library"))
                .expect("canonical library");
        let canonical_heuristic =
            crate::scan::authority::canonicalize_existing_path(&heuristic_file)
                .expect("canonical heuristic");
        let canonical_npm =
            crate::scan::authority::canonicalize_existing_path(&npm_file).expect("canonical npm");
        let canonical_npm_dir = crate::scan::authority::canonicalize_existing_path(&npm_dir)
            .expect("canonical npm dir");

        let mut opts = options(canonical_home.clone());
        opts.home_path = canonical_home.to_string_lossy().into_owned();
        opts.large_bytes = 32_768;
        opts.stale_secs = 30 * 86_400;
        // Set `now` 60 days ahead of the real filesystem mtime so old.tmp crosses
        // the heuristic promotion threshold (location + age + extension + size).
        opts.now_epoch_secs = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_secs(),
        )
        .expect("epoch fits i64")
            + 60 * 86_400;
        opts.preserve_prefixes = vec![
            canonical_docs.clone(),
            crate::scan::authority::canonicalize_existing_path(&heuristic_dir)
                .expect("canonical heuristic dir"),
            canonical_npm_dir,
        ];

        let store_dir = tempdir().expect("store dir");
        let store_path = store_dir.path().join("protection-and-permanent.sqlite");
        let cancel = AtomicBool::new(false);
        crate::scan::run_scan_to_store(
            &opts,
            &cancel,
            &mut |_| {},
            &store_path,
            StoreQuota::for_path(store_dir.path()).expect("quota"),
        )
        .expect("scan store");

        let result_store = ScanResultStore::open(&store_path).expect("open store");
        let docs_receipt = result_store
            .receipt(&canonical_docs.to_string_lossy())
            .expect("docs query")
            .expect("docs receipt");
        assert!(!docs_receipt.deletion_authorized);

        let library_receipt = result_store
            .receipt(&canonical_library.to_string_lossy())
            .expect("library query")
            .expect("library receipt");
        assert!(!library_receipt.deletion_authorized);

        // Select All must exclude protected folders and protected-containing ancestors.
        let all_batch = result_store
            .review_selection_chunk(
                &ResultSelection {
                    matching_filters: vec![ResultFilter::All],
                    included_paths: Vec::new(),
                    excluded_paths: Vec::new(),
                },
                0,
            )
            .expect("all selection review");
        let all_paths: Vec<&str> = all_batch
            .items
            .iter()
            .map(|item| item.item.path.as_str())
            .collect();
        assert!(!all_paths.contains(&canonical_docs.to_string_lossy().as_ref()));
        assert!(!all_paths.contains(&canonical_library.to_string_lossy().as_ref()));

        // Heuristic-safe uncategorized file: Safe to clean, no review items, Trash-only.
        let heuristic_receipt = result_store
            .receipt(&canonical_heuristic.to_string_lossy())
            .expect("heuristic query")
            .expect("heuristic receipt");
        assert_eq!(heuristic_receipt.receipt.verdict, "safe");
        assert!(heuristic_receipt.category_label.is_none());
        assert!(heuristic_receipt.deletion_authorized);

        let heuristic_review = result_store
            .review_selection_chunk(
                &ResultSelection {
                    matching_filters: Vec::new(),
                    included_paths: vec![canonical_heuristic.to_string_lossy().into_owned()],
                    excluded_paths: Vec::new(),
                },
                0,
            )
            .expect("heuristic review");
        assert!(!heuristic_review.has_review_items);
        assert!(!heuristic_review.permanent_allowed);

        // Catalog-safe file: eligible for permanent deletion.
        let npm_review = result_store
            .review_selection_chunk(
                &ResultSelection {
                    matching_filters: Vec::new(),
                    included_paths: vec![canonical_npm.to_string_lossy().into_owned()],
                    excluded_paths: Vec::new(),
                },
                0,
            )
            .expect("npm review");
        assert!(!npm_review.has_review_items);
        assert!(npm_review.permanent_allowed);

        // Mixed selection with catalog-safe + heuristic-safe disables permanent mode.
        let mixed_review = result_store
            .review_selection_chunk(
                &ResultSelection {
                    matching_filters: Vec::new(),
                    included_paths: vec![
                        canonical_npm.to_string_lossy().into_owned(),
                        canonical_heuristic.to_string_lossy().into_owned(),
                    ],
                    excluded_paths: Vec::new(),
                },
                0,
            )
            .expect("mixed review");
        assert!(!mixed_review.has_review_items);
        assert!(!mixed_review.permanent_allowed);
    }

    #[test]
    fn review_selection_chunk_summarizes_categories_across_all_chunks() {
        let home = tempdir().expect("home dir");
        let npm_dir = home.path().join(".npm/_cacache");
        let pip_dir = home.path().join("Library/Caches/pip");
        std::fs::create_dir_all(&npm_dir).expect("npm dir");
        std::fs::create_dir_all(&pip_dir).expect("pip dir");

        let mut included_paths = Vec::new();
        for index in 0..105 {
            let file = npm_dir.join(format!("pkg-{index:03}.tgz"));
            std::fs::write(&file, vec![b'n'; 8_192]).expect("npm file");
            included_paths.push(
                crate::scan::authority::canonicalize_existing_path(&file)
                    .expect("canonical npm file")
                    .to_string_lossy()
                    .into_owned(),
            );
        }
        for index in 0..3 {
            let file = pip_dir.join(format!("wheel-{index}.whl"));
            std::fs::write(&file, vec![b'p'; 2_048]).expect("pip file");
            included_paths.push(
                crate::scan::authority::canonicalize_existing_path(&file)
                    .expect("canonical pip file")
                    .to_string_lossy()
                    .into_owned(),
            );
        }

        let canonical_home = crate::scan::authority::canonicalize_existing_path(home.path())
            .expect("canonical home");
        let mut opts = options(canonical_home.clone());
        opts.home_path = canonical_home.to_string_lossy().into_owned();
        opts.large_bytes = 100 * 1024 * 1024;
        opts.preserve_prefixes = vec![
            crate::scan::authority::canonicalize_existing_path(&npm_dir)
                .expect("canonical npm dir"),
            crate::scan::authority::canonicalize_existing_path(&pip_dir)
                .expect("canonical pip dir"),
        ];

        let store_dir = tempdir().expect("store dir");
        let store_path = store_dir.path().join("review-categories.sqlite");
        let cancel = AtomicBool::new(false);
        crate::scan::run_scan_to_store(
            &opts,
            &cancel,
            &mut |_| {},
            &store_path,
            StoreQuota::for_path(store_dir.path()).expect("quota"),
        )
        .expect("scan store");

        let result_store = ScanResultStore::open(&store_path).expect("open store");
        let chunk0 = result_store
            .review_selection_chunk(
                &ResultSelection {
                    matching_filters: Vec::new(),
                    included_paths,
                    excluded_paths: Vec::new(),
                },
                0,
            )
            .expect("chunk 0");

        assert_eq!(chunk0.total, 108);
        assert_eq!(chunk0.items.len(), 100);
        assert_eq!(chunk0.next_offset, Some(100));
        assert!(chunk0.permanent_allowed);
        assert_eq!(
            chunk0.categories,
            vec![
                CleanupReviewCategorySummary {
                    label: "npm cache".to_owned(),
                    is_categorized: true,
                    verdict: "safe".to_owned(),
                    count: 105,
                    estimated_bytes: 105 * 8_192,
                },
                CleanupReviewCategorySummary {
                    label: "pip cache".to_owned(),
                    is_categorized: true,
                    verdict: "safe".to_owned(),
                    count: 3,
                    estimated_bytes: 3 * 2_048,
                },
            ]
        );
    }

    #[test]
    fn sparse_rollups_exceeding_i64_max_query_without_sqlite_integer_overflow() {
        let dir = tempdir().expect("root dir");
        let sparse_dir = dir.path().join("sparse");
        std::fs::create_dir_all(&sparse_dir).expect("sparse dir");
        let file_a = sparse_dir.join("a.sparse");
        let file_b = sparse_dir.join("b.sparse");
        std::fs::write(&file_a, b"a").expect("file a");
        std::fs::write(&file_b, b"b").expect("file b");

        let canonical_root =
            crate::scan::authority::canonicalize_existing_path(dir.path()).expect("canonical root");
        let canonical_sparse = crate::scan::authority::canonicalize_existing_path(&sparse_dir)
            .expect("canonical sparse");
        let mut opts = options(canonical_root.clone());
        opts.large_bytes = 1;
        opts.preserve_prefixes = vec![canonical_sparse.clone()];

        let store_dir = tempdir().expect("store dir");
        let store_path = store_dir.path().join("overflow-query.sqlite");
        let cancel = AtomicBool::new(false);
        crate::scan::run_scan_to_store(
            &opts,
            &cancel,
            &mut |_| {},
            &store_path,
            StoreQuota::for_path(store_dir.path()).expect("quota"),
        )
        .expect("scan store");

        // Simulate two sparse files whose sum (1e19) overflows SQLite's signed
        // 64-bit SUM(...) while the rolled-up parent and root are saturated at
        // i64::MAX with `estimated = 1`.
        let half_plus = 5_000_000_000_000_000_000_i64;
        let conn = Connection::open(&store_path).expect("rw connection");
        conn.execute(
            "UPDATE entries
                SET logical_bytes = ?1, cleanup_bytes = ?1, visible = 1, large = 1
              WHERE kind = 1",
            params![half_plus],
        )
        .expect("update files");
        conn.execute(
            "UPDATE entries
                SET logical_bytes = ?1, cleanup_bytes = ?1, estimated = 1, large = 1
              WHERE kind = 0",
            params![i64::MAX],
        )
        .expect("update dirs");
        drop(conn);

        let root_str = canonical_root.to_string_lossy().into_owned();
        let sparse_str = canonical_sparse.to_string_lossy().into_owned();
        let store = ScanResultStore::open(&store_path).expect("open store");

        let initial = store.initial("scan-overflow").expect("initial succeeds");
        assert_eq!(initial.treemap.logical_bytes, i64::MAX as u64);

        let sparse_treemap = store
            .treemap(&sparse_str, TreemapDetail::High)
            .expect("sparse treemap succeeds");
        assert_eq!(sparse_treemap.logical_bytes, i64::MAX as u64);

        let children = store
            .tree_children(&ResultTreeChildrenQuery {
                parent_path: sparse_str.clone(),
                filter: ResultFilter::All,
                page_index: 0,
                sort: ResultTreeChildSort::BytesDescNameAsc,
            })
            .expect("tree_children succeeds without integer overflow");
        assert_eq!(children.total, 2);

        let selection = ResultSelection {
            matching_filters: vec![ResultFilter::Large],
            included_paths: Vec::new(),
            excluded_paths: Vec::new(),
        };
        let window = store
            .tree_window(&ResultTreeQuery {
                filter: ResultFilter::All,
                expanded_paths: vec![root_str.clone(), sparse_str.clone()],
                page_index: 0,
                selection: selection.clone(),
                reveal_path: None,
            })
            .expect("tree_window succeeds");
        assert!(!window.rows.is_empty());

        let selection_view = store
            .selection_view(&selection, std::slice::from_ref(&sparse_str))
            .expect("selection_view succeeds");
        assert_eq!(
            selection_view.summary.estimated_cleanup_bytes,
            i64::MAX as u64
        );

        let review = store
            .review_selection_chunk(&selection, 0)
            .expect("review_selection_chunk succeeds");
        assert_eq!(review.estimated_bytes, i64::MAX as u64);
    }
}
