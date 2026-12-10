//! Pangkas Byte scan engine: directory walker + fold engine.
//!
//! Public API: [`ScanOptions`], [`run_scan`], and [`run_scan_to_store`]. The
//! walker produces no-follow filesystem measurements; the fold layer keeps
//! directories as rollups and crosses only Notable files. The memory sink
//! serves legacy callers while the SQLite sink retains bounded native results
//! for the Tauri command layer.

pub mod authority;
pub mod classifier;
pub mod fold;
pub mod hardware;
pub mod model;
pub mod mounts;
pub mod refresh;
pub mod results;
pub mod store;
pub mod walker;

use authority::{
    canonicalize_existing_path, AuthorizedItem, ItemKind, MetadataIdentity, MetadataKind,
    ObjectIdentity,
};
use classifier::Classifier;
use hardware::HardwareProfile;
use model::{DirNode, Gap, GapStatus, ScanResult};
use mounts::MountContext;
use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use store::{
    OwnedStoredEntry, ScanCompletion, ScanStore, ScanSummary, StoreQuota, StoreTuning, StoredEntry,
};

/// Cap on individually retained gap entries. Beyond this, gaps still count
/// toward totals but stop being listed, with the overflow recorded.
pub const MAX_KEPT_GAPS: usize = 10_000;
const PARALLEL_FRONTIER_DEPTH: usize = 3;
const MAX_DYNAMIC_SPLIT_DEPTH: usize = 12;
const MAX_DYNAMIC_SPLIT_NODES: usize = 4_096;
const MAX_IN_MEMORY_HARDLINKS: usize = 131_072;

/// Paths never scanned by policy. On macOS this covers autofs triggers
/// (`/home`, `/net` — their read_dir blocks on network timeouts), the
/// firmlinked Data-volume twin of `/` (scanning it would duplicate every
/// byte), and `/Volumes` aliases of other mounts. Linux relies on the
/// fstype-based mount context instead.
#[cfg(target_os = "macos")]
pub const POLICY_EXCLUDED_ROOTS: &[&str] = &[
    // Firmlink twin of / plus VM swap, Preboot, Update, Recovery volumes —
    // excluding the family removes both the duplicate walk and the hang.
    "/System/Volumes",
    // Alias mount points for every mounted volume (re-entry loops).
    "/Volumes",
    // Device tree and autofs triggers whose reads can block on timeouts.
    "/dev",
    "/home",
    "/net",
    "/private/net",
    "/automount",
];

#[cfg(not(target_os = "macos"))]
pub const POLICY_EXCLUDED_ROOTS: &[&str] = &[];

/// Home-relative policy roots: sync providers whose metadata reads can
/// block on the network. Items here are deletion-vetoed anyway.
#[cfg(target_os = "macos")]
pub const POLICY_EXCLUDED_HOME_RELATIVE: &[&str] =
    &["Library/CloudStorage", "Library/Mobile Documents"];

#[cfg(not(target_os = "macos"))]
pub const POLICY_EXCLUDED_HOME_RELATIVE: &[&str] = &[];

/// Precompute the policy-excluded roots that can actually appear beneath
/// `target`. Any root that already contains `target` is owned by the explicit
/// scan target; any root disjoint from `target` can never match a descendant.
fn active_policy_exclusions_with_roots(
    target: &Path,
    home_path: &str,
    excluded_roots: &[&str],
    excluded_home_relative: &[&str],
) -> Vec<PathBuf> {
    let mut active = Vec::new();
    for root in excluded_roots.iter().map(Path::new) {
        if !fold::path_starts_with(target, root) && fold::path_starts_with(root, target) {
            active.push(root.to_path_buf());
        }
    }
    let home = Path::new(home_path);
    if !home.as_os_str().is_empty() {
        for rel in excluded_home_relative {
            let excluded = home.join(rel);
            if !fold::path_starts_with(target, &excluded)
                && fold::path_starts_with(&excluded, target)
            {
                active.push(excluded);
            }
        }
    }
    active
}

pub(crate) fn active_policy_exclusions(target: &Path, home_path: &str) -> Vec<PathBuf> {
    active_policy_exclusions_with_extra(target, home_path, &[])
}

pub(crate) fn active_policy_exclusions_with_extra(
    target: &Path,
    home_path: &str,
    extra_exclusions: &[PathBuf],
) -> Vec<PathBuf> {
    let mut active = active_policy_exclusions_with_roots(
        target,
        home_path,
        POLICY_EXCLUDED_ROOTS,
        POLICY_EXCLUDED_HOME_RELATIVE,
    );
    for extra in extra_exclusions {
        if !fold::path_starts_with(target, extra)
            && fold::path_starts_with(extra, target)
            && !active.contains(extra)
        {
            active.push(extra.clone());
        }
    }
    active
}

/// Build policy exclusions for Pangkas Byte's own active scan store (and its
/// `com.expertition360.pangkasbyte/scans` directory) so scanning `$HOME` or `/`
/// never walks or inflates usage with the actively written SQLite database.
pub(crate) fn store_self_exclusions(store_path: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let canonical_store = if let Some(parent) = store_path.parent() {
        let canonical_parent =
            canonicalize_existing_path(parent).unwrap_or_else(|_| parent.to_path_buf());
        if let Some(file_name) = store_path.file_name() {
            canonical_parent.join(file_name)
        } else {
            store_path.to_path_buf()
        }
    } else {
        store_path.to_path_buf()
    };

    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut os = canonical_store.as_os_str().to_os_string();
        os.push(suffix);
        let candidate = PathBuf::from(os);
        if !paths.contains(&candidate) {
            paths.push(candidate);
        }
    }

    let is_app_scans_dir = |candidate: &Path| {
        candidate
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("scans"))
            && candidate
                .parent()
                .and_then(|grand| grand.file_name())
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case(crate::app_identity::APP_IDENTIFIER))
    };
    let scans_dir = canonical_store.parent().and_then(|parent| {
        if is_app_scans_dir(parent) {
            Some(parent)
        } else {
            parent.parent().filter(|grand| is_app_scans_dir(grand))
        }
    });
    if let Some(scans_dir) = scans_dir {
        let scans_buf = scans_dir.to_path_buf();
        if !paths.contains(&scans_buf) {
            paths.push(scans_buf);
        }
    }

    paths
}

fn dir_has_policy_descendants(dir: &Path, active_exclusions: &[PathBuf]) -> bool {
    active_exclusions.iter().any(|excluded| {
        fold::path_starts_with(excluded, dir) && !fold::path_starts_with(dir, excluded)
    })
}

#[cfg(test)]
fn is_policy_excluded_with_roots(
    path: &Path,
    target: &Path,
    home_path: &str,
    excluded_roots: &[&str],
    excluded_home_relative: &[&str],
) -> bool {
    if path == target {
        return false;
    }
    let active = active_policy_exclusions_with_roots(
        target,
        home_path,
        excluded_roots,
        excluded_home_relative,
    );
    active
        .iter()
        .any(|excluded| fold::path_starts_with(path, excluded))
}

#[cfg(test)]
mod policy_tests {
    use super::*;

    #[test]
    fn explicit_target_inside_excluded_root_owns_its_descendants() {
        let roots = ["/Volumes"];
        let selected = Path::new("/Volumes/External");

        assert!(!is_policy_excluded_with_roots(
            Path::new("/Volumes/External/child"),
            selected,
            "",
            &roots,
            &[],
        ));
        assert!(is_policy_excluded_with_roots(
            Path::new("/Volumes/External/child"),
            Path::new("/"),
            "",
            &roots,
            &[],
        ));
    }
}

/// Inputs for one scan run.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct ScanOptions {
    /// Absolute path to an existing directory.
    pub target: PathBuf,
    /// Staleness threshold in seconds. Files at or beyond it are notable.
    pub stale_secs: u64,
    /// Large-file line in bytes. Files at or beyond it are notable.
    pub large_bytes: u64,
    /// Category-derived notability prefixes computed by the TS rule engine.
    /// Any file under one of these crosses even when small and fresh.
    pub preserve_prefixes: Vec<PathBuf>,
    /// Wall-clock reference for staleness math. Injected for testability;
    /// production callers pass the current time.
    pub now_epoch_secs: i64,
    /// User home directory. Enables home-relative policy exclusions
    /// (cloud-sync folders whose metadata reads can block on the network).
    #[serde(default)]
    pub home_path: String,
    /// Optional injected limit: stop the walk after this many entries and
    /// return partial results marked cancelled. Production uses 0 (unlimited);
    /// tests can set a limit to exercise bounded-walk behavior.
    #[serde(default)]
    pub max_entries: u64,
}

#[derive(Debug)]
pub enum ScanError {
    /// Target does not exist or is not a directory.
    InvalidTarget { path: PathBuf },
    /// Target exists but cannot be listed (rule 12: report, never zero).
    TargetUnreadable { path: PathBuf, status: GapStatus },
    /// A disk-backed scan could not persist or finalize its source of truth.
    Store {
        path: PathBuf,
        operation: &'static str,
        message: String,
    },
}

impl fmt::Display for ScanError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTarget { path } => write!(formatter, "invalid scan target: {path:?}"),
            Self::TargetUnreadable { path, status } => {
                write!(
                    formatter,
                    "scan target cannot be read ({status:?}): {path:?}"
                )
            }
            Self::Store {
                path,
                operation,
                message,
            } => write!(
                formatter,
                "scan store {operation} failed at {path:?}: {message}"
            ),
        }
    }
}

impl std::error::Error for ScanError {}

/// Coalesced progress snapshot handed to the caller's callback.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Progress {
    pub entries_seen: u64,
    pub bytes_seen: u64,
    pub current_dir: PathBuf,
    pub phase: &'static str,
}

/// One in-progress directory on the explicit DFS stack. Holding the
/// `ReadDir` iterator here lets child frames interleave: pushing a child on
/// top pauses the parent exactly where it was, so deep nesting costs heap,
/// not call stack.
struct Frame {
    dir_id: i64,
    node: DirNode,
    iterator: walker::DirectoryReader,
    /// Metadata captured when this directory entry was discovered. The root
    /// also keeps its identity so the store can retain a complete root row.
    identity: Option<MetadataIdentity>,
    discovery_sequence: u64,
    authorization_complete: bool,
    has_policy_descendants: bool,
    has_excluded_mount_descendants: bool,
    preserve_state: fold::PreserveState,
    dir_class_ctx: Option<classifier::DirClassContext>,
}

type SeenLocalDirs = Arc<Mutex<HashSet<(u64, u64)>>>;

/// Mutable state shared across the whole walk.
struct Engine<'a, S: ScanSink> {
    opts: ScanOptions,
    active_policy_exclusions: Arc<[PathBuf]>,
    cancel: &'a AtomicBool,
    entry_budget: Option<Arc<std::sync::atomic::AtomicU64>>,
    next_dir_id: Arc<AtomicI64>,
    mount_ctx: MountContext,
    /// Tracks already-visited `(dev, ino)` directories when nested local mounts
    /// sit beneath the scan target so local bind mounts are never traversed twice.
    seen_local_dirs: Option<SeenLocalDirs>,
    progress_cb: &'a mut dyn FnMut(&Progress),
    entries_seen: u64,
    bytes_seen: u64,
    gaps: Vec<Gap>,
    gap_overflow: u64,
    policy_skips: u64,
    last_progress_emit: Option<Instant>,
    sequence: u64,
    sink: S,
}

trait ScanSink {
    /// Stored scans aggregate child rollups without retaining child nodes.
    fn retains_children(&self) -> bool;

    fn classifier(&self) -> Option<&Classifier> {
        None
    }

    fn configure(&mut self, _opts: &ScanOptions) -> Result<(), String> {
        Ok(())
    }

    fn register_hardlink(&mut self, info: &walker::FileInfo) -> Result<bool, String>;

    fn record_gap(&mut self, sequence: u64, path: &Path, status: GapStatus) -> Result<(), String>;

    // These explicit fields form the persistence boundary for one observed
    // file. Returns the file's visible filter bitmask (0 for folded files).
    #[allow(clippy::too_many_arguments)]
    fn record_file(
        &mut self,
        parent_id: i64,
        parent_path: &Path,
        parent_class_ctx: Option<&classifier::DirClassContext>,
        sequence: u64,
        info: &walker::FileInfo,
        duplicate_link: bool,
        counts_toward_unique: bool,
        visible: bool,
        estimated: bool,
    ) -> Result<u8, String>;

    // Keep final directory rollups explicit for the same sink contract.
    // Returns the directory's own visible filter bitmask (0 for scan root).
    #[allow(clippy::too_many_arguments)]
    fn record_directory(
        &mut self,
        dir_id: i64,
        parent_id: Option<i64>,
        path: &Path,
        parent_path: Option<&Path>,
        dir_class_ctx: Option<&classifier::DirClassContext>,
        sequence: u64,
        node: &DirNode,
        identity: &MetadataIdentity,
        directory_complete: bool,
        is_root: bool,
    ) -> Result<u8, String>;

    /// Persist an unfinished directory without changing the legacy memory
    /// sink's authorization list during cancellation unwind.
    #[allow(clippy::too_many_arguments)]
    fn record_partial_directory(
        &mut self,
        _dir_id: i64,
        _parent_id: Option<i64>,
        _path: &Path,
        _parent_path: Option<&Path>,
        _dir_class_ctx: Option<&classifier::DirClassContext>,
        _sequence: u64,
        _node: &DirNode,
        _identity: &MetadataIdentity,
    ) -> Result<u8, String> {
        Ok(0)
    }

    fn finish(
        &mut self,
        completion: ScanCompletion,
        summary: &mut ScanSummary,
        started: Instant,
    ) -> Result<(), String>;

    fn take_authorization_items(&mut self) -> Vec<AuthorizedItem>;

    fn store_path(&self) -> Option<&Path> {
        None
    }
}

#[derive(Default)]
struct MemorySink {
    authorization_items: Vec<AuthorizedItem>,
    ledger: walker::HardlinkLedger,
}

impl ScanSink for MemorySink {
    fn retains_children(&self) -> bool {
        true
    }

    fn register_hardlink(&mut self, info: &walker::FileInfo) -> Result<bool, String> {
        Ok(self.ledger.register(info))
    }

    fn record_gap(
        &mut self,
        _sequence: u64,
        _path: &Path,
        _status: GapStatus,
    ) -> Result<(), String> {
        Ok(())
    }

    fn record_file(
        &mut self,
        _parent_id: i64,
        _parent_path: &Path,
        _parent_class_ctx: Option<&classifier::DirClassContext>,
        _sequence: u64,
        info: &walker::FileInfo,
        _duplicate_link: bool,
        _counts_toward_unique: bool,
        _visible: bool,
        _estimated: bool,
    ) -> Result<u8, String> {
        if info.metadata_identity.object.is_some() {
            self.authorization_items.push(AuthorizedItem {
                path: info.path.clone(),
                kind: ItemKind::File,
                logical_bytes: info.logical_bytes,
                identity: info.metadata_identity.clone(),
                directory_complete: true,
                permanent_safe: true,
            });
        }
        Ok(0)
    }

    fn record_directory(
        &mut self,
        _dir_id: i64,
        _parent_id: Option<i64>,
        path: &Path,
        _parent_path: Option<&Path>,
        _dir_class_ctx: Option<&classifier::DirClassContext>,
        _sequence: u64,
        node: &DirNode,
        identity: &MetadataIdentity,
        directory_complete: bool,
        is_root: bool,
    ) -> Result<u8, String> {
        if !is_root && identity.object.is_some() {
            self.authorization_items.push(AuthorizedItem {
                path: path.to_path_buf(),
                kind: ItemKind::Dir,
                logical_bytes: node.logical_bytes,
                identity: identity.clone(),
                directory_complete,
                permanent_safe: true,
            });
        }
        Ok(0)
    }

    fn finish(
        &mut self,
        _completion: ScanCompletion,
        summary: &mut ScanSummary,
        started: Instant,
    ) -> Result<(), String> {
        summary.duration_ms = started.elapsed().as_millis() as u64;
        Ok(())
    }

    fn take_authorization_items(&mut self) -> Vec<AuthorizedItem> {
        std::mem::take(&mut self.authorization_items)
    }
}

struct StoreSink {
    store: ScanStore,
    runtime_classifier: classifier::RuntimeClassifierConfig,
    classifier: Option<Arc<Classifier>>,
    platform: Option<&'static str>,
}

impl StoreSink {
    fn new(store: ScanStore, runtime_classifier: classifier::RuntimeClassifierConfig) -> Self {
        Self {
            store,
            runtime_classifier,
            classifier: None,
            platform: None,
        }
    }

    fn finish_cancellable(
        &mut self,
        completion: ScanCompletion,
        summary: &mut ScanSummary,
        started: Instant,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        self.store
            .finalize_cancellable(completion, summary, started, cancel)
    }
}

impl ScanSink for StoreSink {
    fn retains_children(&self) -> bool {
        false
    }

    fn classifier(&self) -> Option<&Classifier> {
        self.classifier.as_deref()
    }

    fn configure(&mut self, opts: &ScanOptions) -> Result<(), String> {
        let platform = compile_target_platform();
        self.platform = Some(platform);
        self.store.set_scan_context(
            &stored_path_cow(&opts.target),
            &opts.home_path,
            platform,
            opts.now_epoch_secs,
            opts.stale_secs,
            opts.large_bytes,
        )?;
        self.store
            .set_runtime_classifier_config(&self.runtime_classifier)?;
        self.store.set_preserve_prefixes(&opts.preserve_prefixes)?;
        self.classifier = Some(Arc::new(Classifier::with_runtime_config(
            &opts.home_path,
            platform,
            opts.now_epoch_secs.max(0) as u64,
            opts.stale_secs,
            opts.large_bytes,
            &self.runtime_classifier,
        )));
        Ok(())
    }

    fn register_hardlink(&mut self, info: &walker::FileInfo) -> Result<bool, String> {
        self.store.register_hardlink(
            self.platform.ok_or_else(|| {
                "store sink is configured before hardlink registration".to_owned()
            })?,
            info.hardlink_count,
            info.object_identity,
        )
    }

    fn record_gap(&mut self, sequence: u64, path: &Path, status: GapStatus) -> Result<(), String> {
        self.store
            .insert_gap(sequence, &stored_path_cow(path), gap_status_code(status))
    }

    fn record_file(
        &mut self,
        parent_id: i64,
        parent_path: &Path,
        parent_class_ctx: Option<&classifier::DirClassContext>,
        sequence: u64,
        info: &walker::FileInfo,
        duplicate_link: bool,
        counts_toward_unique: bool,
        visible: bool,
        estimated: bool,
    ) -> Result<u8, String> {
        let classifier = self
            .classifier
            .as_ref()
            .expect("store sink is configured before entries are recorded");
        with_prepared_file_entry(
            classifier,
            parent_id,
            parent_path,
            parent_class_ctx,
            sequence,
            info,
            duplicate_link,
            counts_toward_unique,
            visible,
            estimated,
            |entry| self.store.insert_entry(entry),
        )
    }

    fn record_directory(
        &mut self,
        dir_id: i64,
        parent_id: Option<i64>,
        path: &Path,
        parent_path: Option<&Path>,
        dir_class_ctx: Option<&classifier::DirClassContext>,
        sequence: u64,
        node: &DirNode,
        identity: &MetadataIdentity,
        directory_complete: bool,
        is_root: bool,
    ) -> Result<u8, String> {
        let classifier = self
            .classifier
            .as_ref()
            .expect("store sink is configured before directories are recorded");
        with_prepared_directory_entry(
            classifier,
            dir_id,
            parent_id,
            path,
            parent_path,
            dir_class_ctx,
            sequence,
            node,
            identity,
            directory_complete,
            is_root,
            |entry| self.store.insert_entry(entry),
        )
    }

    fn record_partial_directory(
        &mut self,
        dir_id: i64,
        parent_id: Option<i64>,
        path: &Path,
        parent_path: Option<&Path>,
        dir_class_ctx: Option<&classifier::DirClassContext>,
        sequence: u64,
        node: &DirNode,
        identity: &MetadataIdentity,
    ) -> Result<u8, String> {
        self.record_directory(
            dir_id,
            parent_id,
            path,
            parent_path,
            dir_class_ctx,
            sequence,
            node,
            identity,
            false,
            false,
        )
    }

    fn finish(
        &mut self,
        completion: ScanCompletion,
        summary: &mut ScanSummary,
        started: Instant,
    ) -> Result<(), String> {
        self.store.finalize(completion, summary, started)
    }

    fn take_authorization_items(&mut self) -> Vec<AuthorizedItem> {
        // Stored authority is queried from SQLite later. Never materialize it
        // as a scan-sized Vec here.
        Vec::new()
    }

    fn store_path(&self) -> Option<&Path> {
        Some(self.store.path())
    }
}

fn encode_non_utf8_component(component: &std::ffi::OsStr) -> String {
    let mut out = component.to_string_lossy().into_owned();
    out.push_str(" [non-utf8:");
    #[cfg(unix)]
    {
        use std::fmt::Write as _;
        use std::os::unix::ffi::OsStrExt;
        for byte in component.as_bytes() {
            let _ = write!(&mut out, "{byte:02x}");
        }
    }
    #[cfg(windows)]
    {
        use std::fmt::Write as _;
        use std::os::windows::ffi::OsStrExt;
        for unit in component.encode_wide() {
            let _ = write!(&mut out, "{unit:04x}");
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        out.push_str("raw");
    }
    out.push(']');
    out
}

pub(crate) fn stored_component_cow(component: &std::ffi::OsStr) -> std::borrow::Cow<'_, str> {
    match component.to_str() {
        Some(text) => std::borrow::Cow::Borrowed(text),
        None => std::borrow::Cow::Owned(encode_non_utf8_component(component)),
    }
}

pub(crate) fn stored_path_cow(path: &Path) -> std::borrow::Cow<'_, str> {
    if let Some(text) = path.to_str() {
        return std::borrow::Cow::Borrowed(text);
    }
    let sep = std::path::MAIN_SEPARATOR;
    let mut out = String::new();
    for component in path.components() {
        match component {
            std::path::Component::Prefix(prefix) => {
                out.push_str(&prefix.as_os_str().to_string_lossy());
            }
            std::path::Component::RootDir => {
                out.push(sep);
            }
            std::path::Component::CurDir => {
                if !out.is_empty() && !out.ends_with(sep) {
                    out.push(sep);
                }
                out.push('.');
            }
            std::path::Component::ParentDir => {
                if !out.is_empty() && !out.ends_with(sep) {
                    out.push(sep);
                }
                out.push_str("..");
            }
            std::path::Component::Normal(segment) => {
                if !out.is_empty() && !out.ends_with(sep) {
                    out.push(sep);
                }
                match segment.to_str() {
                    Some(text) => out.push_str(text),
                    None => out.push_str(&encode_non_utf8_component(segment)),
                }
            }
        }
    }
    std::borrow::Cow::Owned(out)
}

fn entry_name_cow(path: &Path) -> std::borrow::Cow<'_, str> {
    path.file_name()
        .map(stored_component_cow)
        .unwrap_or_else(|| stored_path_cow(path))
}

fn classification_mask(
    classification: Option<classifier::ClassificationIndex>,
    visible: bool,
) -> u8 {
    if !visible {
        return 0;
    }
    let Some(c) = classification else {
        return 0;
    };
    let mut mask = if c.verdict_safe {
        model::SUBTREE_MASK_SAFE
    } else {
        model::SUBTREE_MASK_REVIEW
    };
    if c.large {
        mask |= model::SUBTREE_MASK_LARGE;
    }
    if c.stale {
        mask |= model::SUBTREE_MASK_STALE;
    }
    mask
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn with_prepared_file_entry(
    classifier: &Classifier,
    parent_id: i64,
    parent_path: &Path,
    parent_class_ctx: Option<&classifier::DirClassContext>,
    sequence: u64,
    info: &walker::FileInfo,
    duplicate_link: bool,
    counts_toward_unique: bool,
    visible: bool,
    estimated: bool,
    action: impl FnOnce(&StoredEntry<'_>) -> Result<(), String>,
) -> Result<u8, String> {
    let is_valid_utf8 = info.path.to_str().is_some();
    let name = entry_name_cow(&info.path);
    let path = visible.then(|| stored_path_cow(&info.path));
    let classification = visible.then(|| {
        let path_str = path.as_deref().unwrap_or("");
        match parent_class_ctx {
            Some(dir_ctx) => classifier.classify_index_in_dir(
                dir_ctx,
                path_str,
                name.as_ref(),
                info.logical_bytes,
                Some(info.modified_epoch),
            ),
            None => classifier.classify_index(
                path_str,
                info.logical_bytes,
                Some(info.modified_epoch),
                false,
            ),
        }
    });
    let protected_for_deletion = classification.map_or_else(
        || classifier.is_file_protected_for_deletion(parent_class_ctx, &info.path, name.as_ref()),
        |classification| classification.protected_for_deletion,
    );
    let identity = identity_columns(&info.metadata_identity);
    let object_file_id = identity.object_file_id.as_deref();
    let parent = visible.then(|| stored_path_cow(parent_path));
    let entry = StoredEntry {
        dir_id: None,
        parent_id: Some(parent_id),
        name: name.as_ref(),
        path: path.as_deref(),
        parent_path: parent.as_deref(),
        sequence,
        kind: 1,
        visible,
        deletion_authorized: is_valid_utf8
            && info.metadata_identity.object.is_some()
            && !protected_for_deletion,
        logical_bytes: info.logical_bytes,
        cleanup_bytes: if counts_toward_unique {
            info.logical_bytes
        } else {
            0
        },
        allocated_bytes: info.allocated_bytes,
        modified_epoch: Some(info.modified_epoch),
        is_symlink: info.is_symlink,
        duplicate_link,
        counts_toward_unique,
        directory_complete: true,
        estimated,
        notable_files: 0,
        directories: 0,
        folded_files: 0,
        folded_bytes: 0,
        age0_files: 0,
        age0_bytes: 0,
        age1_files: 0,
        age1_bytes: 0,
        unknown_gaps: 0,
        metadata_kind: identity.metadata_kind,
        metadata_bytes: identity.metadata_bytes,
        modified_secs: identity.modified_secs,
        modified_nanos: identity.modified_nanos,
        changed_secs: identity.changed_secs,
        changed_nanos: identity.changed_nanos,
        object_device: identity.object_device,
        object_inode: identity.object_inode,
        object_file_id,
        verdict: i64::from(
            classification.is_some_and(|classification| classification.verdict_safe),
        ),
        large: classification.is_some_and(|classification| classification.large),
        stale: classification.is_some_and(|classification| classification.stale),
        subtree_mask: 0,
        permanent_safe: is_valid_utf8
            && classification.is_some_and(|classification| classification.permanent_safe),
        category_index: classification.and_then(|classification| classification.category_index),
        non_utf8: !is_valid_utf8,
    };
    action(&entry)?;
    Ok(classification_mask(classification, visible))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn with_prepared_directory_entry(
    classifier: &Classifier,
    dir_id: i64,
    parent_id: Option<i64>,
    path: &Path,
    parent_path: Option<&Path>,
    dir_class_ctx: Option<&classifier::DirClassContext>,
    sequence: u64,
    node: &DirNode,
    identity: &MetadataIdentity,
    directory_complete: bool,
    is_root: bool,
    action: impl FnOnce(&StoredEntry<'_>) -> Result<(), String>,
) -> Result<u8, String> {
    let is_valid_utf8 = path.to_str().is_some();
    let name = entry_name_cow(path);
    let path_text = stored_path_cow(path);
    let classification = match dir_class_ctx {
        Some(dir_ctx) => {
            classifier.classify_directory_index(dir_ctx, name.as_ref(), node.logical_bytes)
        }
        None => classifier.classify_index(path_text.as_ref(), node.logical_bytes, None, true),
    };
    let identity_columns = identity_columns(identity);
    let object_file_id = identity_columns.object_file_id.as_deref();
    let parent_text = parent_path.map(stored_path_cow);
    let visible = !is_root;
    let entry = StoredEntry {
        dir_id: Some(dir_id),
        parent_id,
        name: name.as_ref(),
        path: Some(path_text.as_ref()),
        parent_path: parent_text.as_deref(),
        sequence,
        kind: 0,
        visible,
        deletion_authorized: is_valid_utf8
            && visible
            && directory_complete
            && !classification.protected_for_deletion,
        logical_bytes: node.logical_bytes,
        cleanup_bytes: node.logical_bytes,
        allocated_bytes: node.allocated_known.then_some(node.allocated_bytes),
        modified_epoch: None,
        is_symlink: false,
        duplicate_link: false,
        counts_toward_unique: true,
        directory_complete,
        estimated: node.estimated,
        notable_files: node.notable_files,
        directories: node.directories,
        folded_files: node.folded_files,
        folded_bytes: node.folded_bytes,
        age0_files: node.age_bands[0].files,
        age0_bytes: node.age_bands[0].bytes,
        age1_files: node.age_bands[1].files,
        age1_bytes: node.age_bands[1].bytes,
        unknown_gaps: node.unknown_gaps,
        metadata_kind: identity_columns.metadata_kind,
        metadata_bytes: identity_columns.metadata_bytes,
        modified_secs: identity_columns.modified_secs,
        modified_nanos: identity_columns.modified_nanos,
        changed_secs: identity_columns.changed_secs,
        changed_nanos: identity_columns.changed_nanos,
        object_device: identity_columns.object_device,
        object_inode: identity_columns.object_inode,
        object_file_id,
        verdict: i64::from(classification.verdict_safe),
        large: classification.large,
        stale: classification.stale,
        subtree_mask: node.subtree_mask,
        permanent_safe: is_valid_utf8 && classification.permanent_safe,
        category_index: classification.category_index,
        non_utf8: !is_valid_utf8,
    };
    action(&entry)?;
    Ok(classification_mask(Some(classification), visible))
}

#[allow(clippy::too_many_arguments)]
fn build_owned_file_entry(
    classifier: &Classifier,
    parent_id: i64,
    parent_path: &Path,
    parent_class_ctx: Option<&classifier::DirClassContext>,
    sequence: u64,
    info: &walker::FileInfo,
    duplicate_link: bool,
    counts_toward_unique: bool,
    visible: bool,
    estimated: bool,
) -> (OwnedStoredEntry, u8) {
    let is_valid_utf8 = info.path.to_str().is_some();
    let name = entry_name_cow(&info.path).into_owned();
    let path = visible.then(|| stored_path_cow(&info.path).into_owned());
    let classification = visible.then(|| {
        let path_str = path.as_deref().unwrap_or("");
        match parent_class_ctx {
            Some(dir_ctx) => classifier.classify_index_in_dir(
                dir_ctx,
                path_str,
                &name,
                info.logical_bytes,
                Some(info.modified_epoch),
            ),
            None => classifier.classify_index(
                path_str,
                info.logical_bytes,
                Some(info.modified_epoch),
                false,
            ),
        }
    });
    let protected_for_deletion = classification.map_or_else(
        || classifier.is_file_protected_for_deletion(parent_class_ctx, &info.path, &name),
        |classification| classification.protected_for_deletion,
    );
    let identity = identity_columns(&info.metadata_identity);
    let mask = classification_mask(classification, visible);
    let entry = OwnedStoredEntry {
        dir_id: None,
        parent_id: Some(parent_id),
        name,
        path,
        parent_path: visible.then(|| stored_path_cow(parent_path).into_owned()),
        sequence,
        kind: 1,
        visible,
        deletion_authorized: is_valid_utf8
            && info.metadata_identity.object.is_some()
            && !protected_for_deletion,
        logical_bytes: info.logical_bytes,
        cleanup_bytes: if counts_toward_unique {
            info.logical_bytes
        } else {
            0
        },
        allocated_bytes: info.allocated_bytes,
        modified_epoch: Some(info.modified_epoch),
        is_symlink: info.is_symlink,
        duplicate_link,
        counts_toward_unique,
        directory_complete: true,
        estimated,
        notable_files: 0,
        directories: 0,
        folded_files: 0,
        folded_bytes: 0,
        age0_files: 0,
        age0_bytes: 0,
        age1_files: 0,
        age1_bytes: 0,
        unknown_gaps: 0,
        metadata_kind: identity.metadata_kind,
        metadata_bytes: identity.metadata_bytes,
        modified_secs: identity.modified_secs,
        modified_nanos: identity.modified_nanos,
        changed_secs: identity.changed_secs,
        changed_nanos: identity.changed_nanos,
        object_device: identity.object_device,
        object_inode: identity.object_inode,
        object_file_id: identity.object_file_id,
        verdict: i64::from(
            classification.is_some_and(|classification| classification.verdict_safe),
        ),
        large: classification.is_some_and(|classification| classification.large),
        stale: classification.is_some_and(|classification| classification.stale),
        subtree_mask: 0,
        permanent_safe: is_valid_utf8
            && classification.is_some_and(|classification| classification.permanent_safe),
        category_index: classification.and_then(|classification| classification.category_index),
        non_utf8: !is_valid_utf8,
    };
    (entry, mask)
}

#[allow(clippy::too_many_arguments)]
fn build_owned_directory_entry(
    classifier: &Classifier,
    dir_id: i64,
    parent_id: Option<i64>,
    path: &Path,
    parent_path: Option<&Path>,
    dir_class_ctx: Option<&classifier::DirClassContext>,
    sequence: u64,
    node: &DirNode,
    identity: &MetadataIdentity,
    directory_complete: bool,
    is_root: bool,
) -> (OwnedStoredEntry, u8) {
    let is_valid_utf8 = path.to_str().is_some();
    let name = entry_name_cow(path).into_owned();
    let path_text = stored_path_cow(path).into_owned();
    let classification = match dir_class_ctx {
        Some(dir_ctx) => classifier.classify_directory_index(dir_ctx, &name, node.logical_bytes),
        None => classifier.classify_index(&path_text, node.logical_bytes, None, true),
    };
    let identity_columns = identity_columns(identity);
    let visible = !is_root;
    let mask = classification_mask(Some(classification), visible);
    let entry = OwnedStoredEntry {
        dir_id: Some(dir_id),
        parent_id,
        name,
        path: Some(path_text),
        parent_path: parent_path.map(|path| stored_path_cow(path).into_owned()),
        sequence,
        kind: 0,
        visible,
        deletion_authorized: is_valid_utf8
            && visible
            && directory_complete
            && !classification.protected_for_deletion,
        logical_bytes: node.logical_bytes,
        cleanup_bytes: node.logical_bytes,
        allocated_bytes: node.allocated_known.then_some(node.allocated_bytes),
        modified_epoch: None,
        is_symlink: false,
        duplicate_link: false,
        counts_toward_unique: true,
        directory_complete,
        estimated: node.estimated,
        notable_files: node.notable_files,
        directories: node.directories,
        folded_files: node.folded_files,
        folded_bytes: node.folded_bytes,
        age0_files: node.age_bands[0].files,
        age0_bytes: node.age_bands[0].bytes,
        age1_files: node.age_bands[1].files,
        age1_bytes: node.age_bands[1].bytes,
        unknown_gaps: node.unknown_gaps,
        metadata_kind: identity_columns.metadata_kind,
        metadata_bytes: identity_columns.metadata_bytes,
        modified_secs: identity_columns.modified_secs,
        modified_nanos: identity_columns.modified_nanos,
        changed_secs: identity_columns.changed_secs,
        changed_nanos: identity_columns.changed_nanos,
        object_device: identity_columns.object_device,
        object_inode: identity_columns.object_inode,
        object_file_id: identity_columns.object_file_id,
        verdict: i64::from(classification.verdict_safe),
        large: classification.large,
        stale: classification.stale,
        subtree_mask: node.subtree_mask,
        permanent_safe: is_valid_utf8 && classification.permanent_safe,
        category_index: classification.category_index,
        non_utf8: !is_valid_utf8,
    };
    (entry, mask)
}

enum WriterMessage {
    Batch(Vec<OwnedStoredEntry>),
    Gap {
        sequence: u64,
        path: String,
        status: i64,
    },
    RecordHardlink {
        platform: &'static str,
        device: u64,
        inode: u64,
    },
    RegisterHardlinkSync {
        platform: &'static str,
        device: u64,
        inode: u64,
        reply: mpsc::SyncSender<Result<bool, String>>,
    },
}

#[derive(Default)]
struct BoundedHardlinkState {
    seen: HashSet<(u64, u64)>,
    spilled: bool,
}

struct HardlinkCoordinator {
    platform: &'static str,
    state: Mutex<BoundedHardlinkState>,
}

impl HardlinkCoordinator {
    fn new(platform: &'static str) -> Self {
        Self {
            platform,
            state: Mutex::new(BoundedHardlinkState::default()),
        }
    }

    fn register(
        &self,
        info: &walker::FileInfo,
        sender: &mpsc::SyncSender<WriterMessage>,
        writer_error: &Mutex<Option<String>>,
    ) -> Result<bool, String> {
        if info.hardlink_count.is_some_and(|count| count <= 1) {
            return Ok(true);
        }
        let Some((device, inode)) = info.object_identity else {
            return Ok(true);
        };
        let use_sqlite = {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| "hardlink ledger is poisoned".to_owned())?;
            if guard.spilled {
                true
            } else if guard.seen.contains(&(device, inode)) {
                return Ok(false);
            } else if guard.seen.len() < MAX_IN_MEMORY_HARDLINKS {
                guard.seen.insert((device, inode));
                // Enqueue RecordHardlink while still holding `guard` so every
                // in-memory insert enters the FIFO channel strictly before any
                // subsequent thread can set `guard.spilled = true` and issue
                // `RegisterHardlinkSync`.
                if sender
                    .send(WriterMessage::RecordHardlink {
                        platform: self.platform,
                        device,
                        inode,
                    })
                    .is_err()
                {
                    return Err(read_writer_error(writer_error));
                }
                return Ok(true);
            } else {
                // In-memory cap reached: all prior keys were already sent via
                // RecordHardlink in FIFO order ahead of this message, so SQLite
                // now holds the complete authoritative set.
                guard.seen.clear();
                guard.seen.shrink_to_fit();
                guard.spilled = true;
                true
            }
        };
        debug_assert!(use_sqlite);
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if sender
            .send(WriterMessage::RegisterHardlinkSync {
                platform: self.platform,
                device,
                inode,
                reply: reply_tx,
            })
            .is_err()
        {
            return Err(read_writer_error(writer_error));
        }
        reply_rx
            .recv()
            .unwrap_or_else(|_| Err(read_writer_error(writer_error)))
    }
}

fn read_writer_error(error_slot: &Mutex<Option<String>>) -> String {
    error_slot
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
        .unwrap_or_else(|| "scan store writer stopped unexpectedly".to_owned())
}

struct StoreWriterHandle {
    sender: Option<mpsc::SyncSender<WriterMessage>>,
    thread: Option<std::thread::JoinHandle<(StoreSink, Option<String>)>>,
    writer_error: Arc<Mutex<Option<String>>>,
    classifier: Arc<Classifier>,
    hardlinks: Arc<HardlinkCoordinator>,
    path: PathBuf,
    kept_gaps: Arc<AtomicUsize>,
    batch_size: usize,
}

impl StoreWriterHandle {
    fn spawn(sink: StoreSink, profile: &HardwareProfile) -> Self {
        let classifier = sink
            .classifier
            .as_ref()
            .expect("store sink is configured before writer starts")
            .clone();
        let platform = sink
            .platform
            .expect("store sink platform is configured before writer starts");
        let path = sink.store.path().to_path_buf();
        let (tx, rx) = mpsc::sync_channel::<WriterMessage>(profile.writer_channel_batches.max(2));
        let writer_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let thread_error = Arc::clone(&writer_error);
        let thread = std::thread::spawn(move || {
            let mut sink = sink;
            let mut first_error: Option<String> = None;
            while let Ok(message) = rx.recv() {
                let outcome = match message {
                    WriterMessage::Batch(entries) => sink.store.insert_owned_batch(&entries),
                    WriterMessage::Gap {
                        sequence,
                        path,
                        status,
                    } => sink.store.insert_gap(sequence, &path, status),
                    WriterMessage::RecordHardlink {
                        platform,
                        device,
                        inode,
                    } => sink
                        .store
                        .register_hardlink(platform, Some(2), Some((device, inode)))
                        .map(|_| ()),
                    WriterMessage::RegisterHardlinkSync {
                        platform,
                        device,
                        inode,
                        reply,
                    } => {
                        let res =
                            sink.store
                                .register_hardlink(platform, Some(2), Some((device, inode)));
                        match res {
                            Ok(inserted) => {
                                let _ = reply.send(Ok(inserted));
                                Ok(())
                            }
                            Err(err) => {
                                let _ = reply.send(Err(err.clone()));
                                Err(err)
                            }
                        }
                    }
                };
                if let Err(err) = outcome {
                    if let Ok(mut slot) = thread_error.lock() {
                        slot.get_or_insert_with(|| err.clone());
                    }
                    first_error = Some(err);
                    // Drop rx on loop exit so blocked worker sends wake up.
                    break;
                }
            }
            (sink, first_error)
        });
        Self {
            sender: Some(tx),
            thread: Some(thread),
            writer_error,
            classifier,
            hardlinks: Arc::new(HardlinkCoordinator::new(platform)),
            path,
            kept_gaps: Arc::new(AtomicUsize::new(0)),
            batch_size: profile.writer_batch_entries.max(64),
        }
    }

    fn client(&self) -> BatchedStoreSink {
        BatchedStoreSink {
            sender: self
                .sender
                .as_ref()
                .expect("writer channel is open while creating clients")
                .clone(),
            writer_error: Arc::clone(&self.writer_error),
            classifier: Arc::clone(&self.classifier),
            hardlinks: Arc::clone(&self.hardlinks),
            path: self.path.clone(),
            kept_gaps: Arc::clone(&self.kept_gaps),
            batch_size: self.batch_size,
            pending: Vec::with_capacity(self.batch_size),
        }
    }

    fn join(mut self) -> Result<(StoreSink, Option<String>), String> {
        drop(self.sender.take());
        self.thread
            .take()
            .ok_or_else(|| "scan store writer was already joined".to_owned())?
            .join()
            .map_err(|_| "scan store writer thread panicked".to_owned())
    }
}

struct BatchedStoreSink {
    sender: mpsc::SyncSender<WriterMessage>,
    writer_error: Arc<Mutex<Option<String>>>,
    classifier: Arc<Classifier>,
    hardlinks: Arc<HardlinkCoordinator>,
    path: PathBuf,
    kept_gaps: Arc<AtomicUsize>,
    batch_size: usize,
    pending: Vec<OwnedStoredEntry>,
}

impl Clone for BatchedStoreSink {
    fn clone(&self) -> Self {
        Self {
            sender: self.sender.clone(),
            writer_error: Arc::clone(&self.writer_error),
            classifier: Arc::clone(&self.classifier),
            hardlinks: Arc::clone(&self.hardlinks),
            path: self.path.clone(),
            kept_gaps: Arc::clone(&self.kept_gaps),
            batch_size: self.batch_size,
            pending: Vec::with_capacity(self.batch_size),
        }
    }
}

impl BatchedStoreSink {
    fn flush(&mut self) -> Result<(), String> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let batch = std::mem::replace(&mut self.pending, Vec::with_capacity(self.batch_size));
        self.sender
            .send(WriterMessage::Batch(batch))
            .map_err(|_| read_writer_error(&self.writer_error))
    }

    fn push_entry(&mut self, entry: OwnedStoredEntry) -> Result<(), String> {
        self.pending.push(entry);
        if self.pending.len() >= self.batch_size {
            self.flush()?;
        }
        Ok(())
    }
}

impl Drop for BatchedStoreSink {
    fn drop(&mut self) {
        if !self.pending.is_empty() {
            let batch = std::mem::take(&mut self.pending);
            let _ = self.sender.send(WriterMessage::Batch(batch));
        }
    }
}

impl ScanSink for BatchedStoreSink {
    fn retains_children(&self) -> bool {
        false
    }

    fn classifier(&self) -> Option<&Classifier> {
        Some(&self.classifier)
    }

    fn register_hardlink(&mut self, info: &walker::FileInfo) -> Result<bool, String> {
        self.hardlinks
            .register(info, &self.sender, &self.writer_error)
    }

    fn record_gap(&mut self, sequence: u64, path: &Path, status: GapStatus) -> Result<(), String> {
        if self.kept_gaps.fetch_add(1, Ordering::Relaxed) >= MAX_KEPT_GAPS {
            return Ok(());
        }
        self.sender
            .send(WriterMessage::Gap {
                sequence,
                path: stored_path_cow(path).into_owned(),
                status: gap_status_code(status),
            })
            .map_err(|_| read_writer_error(&self.writer_error))
    }

    fn record_file(
        &mut self,
        parent_id: i64,
        parent_path: &Path,
        parent_class_ctx: Option<&classifier::DirClassContext>,
        sequence: u64,
        info: &walker::FileInfo,
        duplicate_link: bool,
        counts_toward_unique: bool,
        visible: bool,
        estimated: bool,
    ) -> Result<u8, String> {
        let (entry, mask) = build_owned_file_entry(
            &self.classifier,
            parent_id,
            parent_path,
            parent_class_ctx,
            sequence,
            info,
            duplicate_link,
            counts_toward_unique,
            visible,
            estimated,
        );
        self.push_entry(entry)?;
        Ok(mask)
    }

    fn record_directory(
        &mut self,
        dir_id: i64,
        parent_id: Option<i64>,
        path: &Path,
        parent_path: Option<&Path>,
        dir_class_ctx: Option<&classifier::DirClassContext>,
        sequence: u64,
        node: &DirNode,
        identity: &MetadataIdentity,
        directory_complete: bool,
        is_root: bool,
    ) -> Result<u8, String> {
        let (entry, mask) = build_owned_directory_entry(
            &self.classifier,
            dir_id,
            parent_id,
            path,
            parent_path,
            dir_class_ctx,
            sequence,
            node,
            identity,
            directory_complete,
            is_root,
        );
        self.push_entry(entry)?;
        Ok(mask)
    }

    fn record_partial_directory(
        &mut self,
        dir_id: i64,
        parent_id: Option<i64>,
        path: &Path,
        parent_path: Option<&Path>,
        dir_class_ctx: Option<&classifier::DirClassContext>,
        sequence: u64,
        node: &DirNode,
        identity: &MetadataIdentity,
    ) -> Result<u8, String> {
        let (entry, mask) = build_owned_directory_entry(
            &self.classifier,
            dir_id,
            parent_id,
            path,
            parent_path,
            dir_class_ctx,
            sequence,
            node,
            identity,
            false,
            false,
        );
        self.push_entry(entry)?;
        Ok(mask)
    }

    fn finish(
        &mut self,
        _completion: ScanCompletion,
        summary: &mut ScanSummary,
        started: Instant,
    ) -> Result<(), String> {
        self.flush()?;
        summary.duration_ms = started.elapsed().as_millis() as u64;
        Ok(())
    }

    fn take_authorization_items(&mut self) -> Vec<AuthorizedItem> {
        Vec::new()
    }

    fn store_path(&self) -> Option<&Path> {
        Some(&self.path)
    }
}

#[derive(Debug)]
pub(crate) struct IdentityColumns {
    pub(crate) metadata_kind: i64,
    pub(crate) metadata_bytes: u64,
    pub(crate) modified_secs: i64,
    pub(crate) modified_nanos: i64,
    pub(crate) changed_secs: i64,
    pub(crate) changed_nanos: i64,
    pub(crate) object_device: Option<u64>,
    pub(crate) object_inode: Option<u64>,
    pub(crate) object_file_id: Option<Vec<u8>>,
}

pub(crate) fn identity_columns(identity: &MetadataIdentity) -> IdentityColumns {
    let (object_device, object_inode, object_file_id) = object_identity_columns(identity);
    IdentityColumns {
        metadata_kind: metadata_kind_code(identity.kind),
        metadata_bytes: identity.metadata_bytes,
        modified_secs: identity.modified.0,
        modified_nanos: identity.modified.1,
        changed_secs: identity.changed_or_created.0,
        changed_nanos: identity.changed_or_created.1,
        object_device,
        object_inode,
        object_file_id,
    }
}

fn metadata_kind_code(kind: MetadataKind) -> i64 {
    match kind {
        MetadataKind::File => 0,
        MetadataKind::Dir => 1,
        MetadataKind::Symlink => 2,
        MetadataKind::Other => 3,
    }
}

#[cfg(unix)]
fn object_identity_columns(
    identity: &MetadataIdentity,
) -> (Option<u64>, Option<u64>, Option<Vec<u8>>) {
    match identity.object.as_ref() {
        Some(ObjectIdentity::Unix { device, inode }) => (Some(*device), Some(*inode), None),
        None => (None, None, None),
    }
}

#[cfg(windows)]
fn object_identity_columns(
    identity: &MetadataIdentity,
) -> (Option<u64>, Option<u64>, Option<Vec<u8>>) {
    match identity.object.as_ref() {
        Some(ObjectIdentity::Windows {
            volume_serial,
            file_id,
        }) => (Some(*volume_serial), None, Some(file_id.to_vec())),
        None => (None, None, None),
    }
}

#[cfg(not(any(unix, windows)))]
fn object_identity_columns(
    _identity: &MetadataIdentity,
) -> (Option<u64>, Option<u64>, Option<Vec<u8>>) {
    (None, None, None)
}

fn gap_status_code(status: GapStatus) -> i64 {
    match status {
        GapStatus::PermissionDenied => 0,
        GapStatus::ReadError => 1,
        GapStatus::ExcludedMount => 2,
    }
}

#[cfg(all(test, unix))]
fn verdict_code(verdict: &str) -> i64 {
    if verdict == "safe" {
        1
    } else {
        0
    }
}

pub(crate) fn compile_target_platform() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "darwin"
    }
    #[cfg(target_os = "windows")]
    {
        "win32"
    }
    #[cfg(target_os = "linux")]
    {
        "linux"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        std::env::consts::OS
    }
}

fn claim_entry_budget(budget: &AtomicU64) -> bool {
    let mut remaining = budget.load(Ordering::Relaxed);
    loop {
        let Some(next) = remaining.checked_sub(1) else {
            return false;
        };
        match budget.compare_exchange_weak(remaining, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return true,
            Err(observed) => remaining = observed,
        }
    }
}

impl<'a, S: ScanSink> Engine<'a, S> {
    fn next_sequence(&mut self) -> u64 {
        self.sequence += 1;
        self.sequence
    }

    fn record_gap(&mut self, path: PathBuf, status: GapStatus) -> Result<(), ScanError> {
        let sequence = self.next_sequence();
        self.record_gap_at(sequence, path, status)
    }

    fn record_gap_at(
        &mut self,
        sequence: u64,
        path: PathBuf,
        status: GapStatus,
    ) -> Result<(), ScanError> {
        if self.gaps.len() < MAX_KEPT_GAPS {
            self.gaps.push(Gap {
                path: path.clone(),
                status,
            });
            self.sink
                .record_gap(sequence, &path, status)
                .map_err(|message| self.store_error("record gap", message))?;
        } else {
            self.gap_overflow += 1;
        }
        Ok(())
    }

    fn record_policy_skip_at(&mut self, sequence: u64, path: PathBuf) -> Result<(), ScanError> {
        self.policy_skips += 1;
        self.record_gap_at(sequence, path, GapStatus::ExcludedMount)
    }

    fn store_error(&self, operation: &'static str, message: String) -> ScanError {
        ScanError::Store {
            path: self
                .sink
                .store_path()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| self.opts.target.clone()),
            operation,
            message,
        }
    }

    fn summary(&self, duration_ms: u64, root: Option<&DirNode>) -> ScanSummary {
        let mut summary = ScanSummary {
            entries_seen: self.entries_seen,
            policy_skips: self.policy_skips,
            duration_ms,
            gap_count: self.gaps.len() as u64,
            gap_overflow: self.gap_overflow,
            ..ScanSummary::default()
        };
        if let Some(root) = root {
            summary.root_logical_bytes = root.logical_bytes;
            summary.root_allocated_bytes = root.allocated_bytes;
            summary.root_allocated_known = root.allocated_known;
            summary.root_notable_files = root.notable_files;
            summary.root_directories = root.directories;
            summary.root_folded_files = root.folded_files;
            summary.root_folded_bytes = root.folded_bytes;
            summary.root_age0_files = root.age_bands[0].files;
            summary.root_age0_bytes = root.age_bands[0].bytes;
            summary.root_age1_files = root.age_bands[1].files;
            summary.root_age1_bytes = root.age_bands[1].bytes;
            summary.root_unknown_gaps = root.unknown_gaps;
            summary.root_estimated = root.estimated;
        }
        summary
    }

    fn tick(&mut self, current: &Path) {
        let count_due = self.entries_seen.is_multiple_of(5_000);
        let check_clock =
            count_due || self.last_progress_emit.is_none() || self.entries_seen.is_multiple_of(256);
        if !check_clock {
            return;
        }
        let now = Instant::now();
        let time_due = self
            .last_progress_emit
            .is_none_or(|last| now.duration_since(last) >= Duration::from_millis(250));
        if time_due || count_due {
            self.last_progress_emit = Some(now);
            let snapshot = Progress {
                entries_seen: self.entries_seen,
                bytes_seen: self.bytes_seen,
                current_dir: current.to_path_buf(),
                phase: "walking",
            };
            (self.progress_cb)(&snapshot);
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Observation pass: advance the top frame's iterator by one entry and
    /// decide what happens next. This method holds the only stack borrow, so
    /// every mutation for the resulting step happens cleanly afterwards in
    /// the traversal match.
    fn observe(&mut self, stack: &mut [Frame]) -> Result<Step, ScanError> {
        let Some(frame) = stack.last_mut() else {
            return Ok(Step::Done);
        };
        if self.cancelled() {
            return Ok(Step::Cancelled);
        }
        let Some(observation) = frame.iterator.next() else {
            return Ok(Step::Finalize);
        };
        if let Some(budget) = &self.entry_budget {
            if !claim_entry_budget(budget) {
                return Ok(Step::Cancelled);
            }
        }
        self.entries_seen += 1;
        let sequence = self.next_sequence();
        let check_policy = frame.has_policy_descendants;
        let check_mount = frame.has_excluded_mount_descendants;
        let (path, info_result) = match observation {
            walker::DirectoryObservation::Entry(info) => {
                if check_policy
                    && self
                        .active_policy_exclusions
                        .iter()
                        .any(|excluded| fold::path_starts_with(&info.path, excluded))
                {
                    let path = info.path;
                    self.record_policy_skip_at(sequence, path.clone())?;
                    frame.node.note_gap();
                    frame.authorization_complete = false;
                    self.tick(&path);
                    return Ok(Step::Continue);
                }
                if check_mount && self.mount_ctx.is_excluded(&info.path) {
                    let path = info.path;
                    self.record_gap_at(sequence, path.clone(), GapStatus::ExcludedMount)?;
                    frame.node.note_gap();
                    frame.authorization_complete = false;
                    self.tick(&path);
                    return Ok(Step::Continue);
                }
                if info.is_dir {
                    if let (Some(seen_dirs), Some(dir_id)) =
                        (&self.seen_local_dirs, info.object_identity)
                    {
                        let mut seen = seen_dirs.lock().unwrap_or_else(|p| p.into_inner());
                        if !seen.insert(dir_id) {
                            drop(seen);
                            let path = info.path;
                            self.record_gap_at(sequence, path.clone(), GapStatus::ExcludedMount)?;
                            frame.node.note_gap();
                            frame.authorization_complete = false;
                            self.tick(&path);
                            return Ok(Step::Continue);
                        }
                    }
                    return Ok(Step::Descend { info, sequence });
                }
                return Ok(Step::Measure { info, sequence });
            }
            walker::DirectoryObservation::Error { path, error } => (path, error),
        };
        if check_policy
            && self
                .active_policy_exclusions
                .iter()
                .any(|excluded| fold::path_starts_with(&path, excluded))
        {
            self.record_policy_skip_at(sequence, path.clone())?;
            frame.node.note_gap();
            frame.authorization_complete = false;
            self.tick(&path);
            return Ok(Step::Continue);
        }
        if check_mount && self.mount_ctx.is_excluded(&path) {
            self.record_gap_at(sequence, path.clone(), GapStatus::ExcludedMount)?;
            frame.node.note_gap();
            frame.authorization_complete = false;
            self.tick(&path);
            return Ok(Step::Continue);
        }
        self.record_gap_at(sequence, path.clone(), walker::gap_status_for(&info_result))?;
        frame.node.note_gap();
        frame.authorization_complete = false;
        self.tick(&path);
        Ok(Step::Continue)
    }
}

/// What the observation pass decided for the top-of-stack frame's next entry.
enum Step {
    /// Top frame exhausted: finalize it into its parent.
    Finalize,
    /// Iterator returned nothing left at all (root drained).
    Done,
    /// User requested cancellation.
    Cancelled,
    /// Real directory discovered: descend into it.
    Descend {
        info: walker::FileInfo,
        sequence: u64,
    },
    /// Non-directory measured; cross or fold it.
    Measure {
        info: walker::FileInfo,
        sequence: u64,
    },
    /// Entry handled during observation (gap or exclusion); nothing to do.
    Continue,
}

/// Run one scan. Cancellation is cooperative and checked between entries.
///
/// On cancellation the partial tree is still assembled consistently from
/// completed subtrees and returned with `cancelled = true`.
pub fn run_scan(
    opts: &ScanOptions,
    cancel: &AtomicBool,
    progress_cb: &mut dyn FnMut(&Progress),
) -> Result<ScanResult, ScanError> {
    let started = Instant::now();
    let normalized = normalize_scan_options(opts)?;
    run_prepared_scan(
        normalized,
        cancel,
        progress_cb,
        MemorySink::default(),
        started,
    )
}

/// Run the same DFS scan with a bounded, disk-backed result sink.
///
/// The returned summary intentionally has no child tree or in-memory
/// authorization list. Those facts remain queryable in `store_path`.
pub fn run_scan_to_store(
    opts: &ScanOptions,
    cancel: &AtomicBool,
    progress_cb: &mut dyn FnMut(&Progress),
    store_path: impl AsRef<Path>,
    quota: StoreQuota,
) -> Result<ScanResult, ScanError> {
    run_scan_to_store_with_runtime(
        opts,
        classifier::RuntimeClassifierConfig::default(),
        cancel,
        progress_cb,
        store_path,
        quota,
    )
}

/// Run the disk-backed scan with explicit backend-derived environment overrides
/// and live running-owner snapshot.
pub fn run_scan_to_store_with_runtime(
    opts: &ScanOptions,
    runtime_classifier: classifier::RuntimeClassifierConfig,
    cancel: &AtomicBool,
    progress_cb: &mut dyn FnMut(&Progress),
    store_path: impl AsRef<Path>,
    quota: StoreQuota,
) -> Result<ScanResult, ScanError> {
    let started = Instant::now();
    let normalized = normalize_scan_options(opts)?;
    let profile = HardwareProfile::detect(&normalized.target);
    let store_path = store_path.as_ref().to_path_buf();
    let tuning = StoreTuning {
        cache_kib: profile.sqlite_cache_kib,
        sorter_threads: profile.sqlite_sorter_threads,
    };
    let store =
        ScanStore::create_with_tuning(store_path.clone(), quota, tuning).map_err(|message| {
            ScanError::Store {
                path: store_path.clone(),
                operation: "create",
                message,
            }
        })?;
    let mut store_sink = StoreSink::new(store, runtime_classifier);
    if let Err(message) = store_sink.configure(&normalized) {
        let error = ScanError::Store {
            path: store_path,
            operation: "configure",
            message,
        };
        let mut summary = ScanSummary::default();
        return match store_sink.finish(ScanCompletion::Failed, &mut summary, started) {
            Ok(()) => Err(error),
            Err(message) => Err(ScanError::Store {
                path: store_sink.store.path().to_path_buf(),
                operation: "finalize failed scan",
                message: format!("{error}; {message}"),
            }),
        };
    }

    let self_exclusions = store_self_exclusions(&store_path);
    let writer = StoreWriterHandle::spawn(store_sink, &profile);
    let walk_result = run_parallel_store_walk(
        normalized,
        cancel,
        progress_cb,
        writer.client(),
        &profile,
        &self_exclusions,
    );
    let (mut store_sink, writer_error) = writer.join().map_err(|message| ScanError::Store {
        path: store_path.clone(),
        operation: "recover writer",
        message,
    })?;

    let walk_result = match (walk_result, writer_error) {
        (Ok(_), Some(message)) => Err(ScanError::Store {
            path: store_path.clone(),
            operation: "write store",
            message,
        }),
        (other, _) => other,
    };

    match walk_result {
        Ok((mut result, mut summary)) => {
            progress_cb(&Progress {
                entries_seen: result.entries_seen,
                bytes_seen: result.root.logical_bytes,
                current_dir: result.root.path.clone(),
                phase: "finalizing",
            });
            let completion = if result.cancelled {
                ScanCompletion::Cancelled
            } else {
                ScanCompletion::Complete
            };
            store_sink
                .finish_cancellable(completion, &mut summary, started, cancel)
                .map_err(|message| ScanError::Store {
                    path: store_path,
                    operation: "finalize",
                    message,
                })?;
            result.cancelled |= cancel.load(Ordering::Relaxed);
            result.duration_ms = summary.duration_ms;
            Ok(result)
        }
        Err(error) => {
            let mut summary = ScanSummary::default();
            match store_sink.finish(ScanCompletion::Failed, &mut summary, started) {
                Ok(()) => Err(error),
                Err(message) => Err(ScanError::Store {
                    path: store_path,
                    operation: "finalize failed scan",
                    message: format!("{error}; {message}"),
                }),
            }
        }
    }
}

#[derive(Clone)]
struct RootTask {
    id: usize,
    dir_id: i64,
    parent_dir_id: i64,
    parent_id: usize,
    parent_path: PathBuf,
    depth: usize,
    info: walker::FileInfo,
    discovery_sequence: u64,
    has_policy_descendants: bool,
    has_excluded_mount_descendants: bool,
    preserve_state: fold::PreserveState,
    dir_class_ctx: Option<classifier::DirClassContext>,
}

struct WorkerReport {
    task_id: usize,
    parent_id: usize,
    discovery_sequence: u64,
    entries_seen: u64,
    bytes_seen: u64,
    policy_skips: u64,
    gaps: Vec<Gap>,
    gap_overflow: u64,
    result: Result<(DirNode, bool, bool), ScanError>,
}

struct FrontierNode {
    dir_id: i64,
    node: DirNode,
    identity: MetadataIdentity,
    discovery_sequence: u64,
    enumeration_complete: bool,
    authorization_complete: bool,
    parent_id: Option<usize>,
    dir_class_ctx: Option<classifier::DirClassContext>,
}

enum WorkerEvent {
    Progress {
        task_id: usize,
        progress: Progress,
        acknowledged: mpsc::SyncSender<()>,
    },
    Finished(WorkerReport),
}

struct SplitParentRecord {
    node_id: usize,
    frontier_node: FrontierNode,
    entries_seen: u64,
    bytes_seen: u64,
    policy_skips: u64,
    gaps: Vec<Gap>,
    gap_overflow: u64,
    cancelled: bool,
}

struct DynamicWorkState {
    queue: VecDeque<RootTask>,
    next_task_id: usize,
    next_frontier_id: usize,
    active_workers: usize,
    split_nodes_created: usize,
    split_records: Vec<SplitParentRecord>,
    total_tasks_spawned: usize,
    stop: bool,
}

struct DynamicWorkPool {
    state: Mutex<DynamicWorkState>,
    available: Condvar,
    queued_count: AtomicUsize,
}

impl DynamicWorkPool {
    fn new(initial_tasks: Vec<RootTask>, initial_frontier_len: usize) -> Self {
        let count = initial_tasks.len();
        Self {
            state: Mutex::new(DynamicWorkState {
                queue: VecDeque::from(initial_tasks),
                next_task_id: count,
                next_frontier_id: initial_frontier_len,
                active_workers: 0,
                split_nodes_created: 0,
                split_records: Vec::new(),
                total_tasks_spawned: count,
                stop: false,
            }),
            available: Condvar::new(),
            queued_count: AtomicUsize::new(count),
        }
    }

    fn pop_task(&self, cancel: &AtomicBool) -> Option<RootTask> {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if guard.stop || cancel.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(task) = guard.queue.pop_front() {
                guard.active_workers += 1;
                self.queued_count
                    .store(guard.queue.len(), Ordering::Relaxed);
                return Some(task);
            }
            if guard.active_workers == 0 {
                return None;
            }
            guard = self
                .available
                .wait(guard)
                .unwrap_or_else(|p| p.into_inner());
        }
    }

    fn finish_worker_step(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.active_workers = guard.active_workers.saturating_sub(1);
        if guard.active_workers == 0 && guard.queue.is_empty() {
            self.available.notify_all();
        }
    }

    fn finish_worker_step_after_panic(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.active_workers = guard.active_workers.saturating_sub(1);
        guard.stop = true;
        self.available.notify_all();
    }

    fn signal_stop(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.stop = true;
        self.available.notify_all();
    }

    fn can_split(&self, worker_count: usize, depth: usize) -> bool {
        worker_count > 1
            && depth < MAX_DYNAMIC_SPLIT_DEPTH
            && self.queued_count.load(Ordering::Relaxed) < worker_count * 2
    }
}

struct SplitParentCommit {
    parent_dir_id: i64,
    parent_path: PathBuf,
    depth: usize,
    frontier_node: FrontierNode,
    children: Vec<(i64, walker::FileInfo, u64, InitialDirState)>,
    entries_seen: u64,
    bytes_seen: u64,
    policy_skips: u64,
    gaps: Vec<Gap>,
    gap_overflow: u64,
    cancelled: bool,
}

impl DynamicWorkPool {
    /// Promote a directory whose children should fan out across workers into a
    /// dynamic frontier node and enqueue its child directories as tasks.
    fn push_split(&self, commit: SplitParentCommit) {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let node_id = guard.next_frontier_id;
        guard.next_frontier_id += 1;
        guard.split_nodes_created += 1;
        guard.split_records.push(SplitParentRecord {
            node_id,
            frontier_node: commit.frontier_node,
            entries_seen: commit.entries_seen,
            bytes_seen: commit.bytes_seen,
            policy_skips: commit.policy_skips,
            gaps: commit.gaps,
            gap_overflow: commit.gap_overflow,
            cancelled: commit.cancelled,
        });
        for (child_dir_id, info, sequence, child_state) in commit.children {
            let task_id = guard.next_task_id;
            guard.next_task_id += 1;
            guard.total_tasks_spawned += 1;
            guard.queue.push_back(RootTask {
                id: task_id,
                dir_id: child_dir_id,
                parent_dir_id: commit.parent_dir_id,
                parent_id: node_id,
                parent_path: commit.parent_path.clone(),
                depth: commit.depth + 1,
                info,
                discovery_sequence: sequence,
                has_policy_descendants: child_state.has_policy_descendants,
                has_excluded_mount_descendants: child_state.has_excluded_mount_descendants,
                preserve_state: child_state.preserve_state,
                dir_class_ctx: child_state.dir_class_ctx,
            });
        }
        self.queued_count
            .store(guard.queue.len(), Ordering::Relaxed);
        self.available.notify_all();
    }
}

#[derive(Clone, Copy)]
struct InitialDirState {
    has_policy_descendants: bool,
    has_excluded_mount_descendants: bool,
    preserve_state: fold::PreserveState,
    dir_class_ctx: Option<classifier::DirClassContext>,
}

impl<'a, S: ScanSink> Engine<'a, S> {
    fn dir_state_for(&self, parent: Option<InitialDirState>, dir_path: &Path) -> InitialDirState {
        let parent_has_policy = parent.map_or(!self.active_policy_exclusions.is_empty(), |p| {
            p.has_policy_descendants
        });
        let parent_has_mount = parent.map_or(!self.mount_ctx.is_empty(), |p| {
            p.has_excluded_mount_descendants
        });
        let has_policy_descendants = parent_has_policy
            && dir_has_policy_descendants(dir_path, &self.active_policy_exclusions);
        let has_excluded_mount_descendants =
            parent_has_mount && self.mount_ctx.has_excluded_descendant(dir_path);
        let preserve_state = fold::directory_preserve_state(
            dir_path,
            parent.map(|p| p.preserve_state),
            &self.opts.preserve_prefixes,
        );
        let dir_class_ctx =
            self.sink
                .classifier()
                .map(|classifier| match parent.and_then(|p| p.dir_class_ctx) {
                    Some(parent_ctx) => {
                        let child_name = dir_path
                            .file_name()
                            .map(stored_component_cow)
                            .unwrap_or_default();
                        classifier.child_dir_context(
                            &parent_ctx,
                            &stored_path_cow(dir_path),
                            child_name.as_ref(),
                        )
                    }
                    None => classifier.dir_context(&stored_path_cow(dir_path)),
                });
        InitialDirState {
            has_policy_descendants,
            has_excluded_mount_descendants,
            preserve_state,
            dir_class_ctx,
        }
    }
}

fn run_parallel_store_walk(
    normalized_opts: ScanOptions,
    cancel: &AtomicBool,
    progress_cb: &mut dyn FnMut(&Progress),
    sink: BatchedStoreSink,
    profile: &HardwareProfile,
    extra_exclusions: &[PathBuf],
) -> Result<(ScanResult, ScanSummary), ScanError> {
    let entry_budget = (normalized_opts.max_entries > 0)
        .then(|| Arc::new(AtomicU64::new(normalized_opts.max_entries)));
    let next_dir_id = Arc::new(AtomicI64::new(2));
    let policy_target = normalized_opts.target.clone();
    let active_exclusions: Arc<[PathBuf]> = active_policy_exclusions_with_extra(
        &policy_target,
        &normalized_opts.home_path,
        extra_exclusions,
    )
    .into();
    let mount_ctx = MountContext::for_current_system();
    if mount_ctx.is_excluded(&policy_target) {
        return Err(ScanError::TargetUnreadable {
            path: policy_target,
            status: GapStatus::ExcludedMount,
        });
    }
    let root_info =
        walker::read_file_info(&policy_target).map_err(|_| ScanError::InvalidTarget {
            path: policy_target.clone(),
        })?;
    let seen_local_dirs = mount_ctx.has_nested_local_mount(&policy_target).then(|| {
        let mut set = HashSet::new();
        if let Some(root_id) = root_info.object_identity {
            set.insert(root_id);
        }
        Arc::new(Mutex::new(set))
    });
    let mut engine = Engine {
        active_policy_exclusions: Arc::clone(&active_exclusions),
        cancel,
        entry_budget: entry_budget.clone(),
        next_dir_id: Arc::clone(&next_dir_id),
        mount_ctx,
        seen_local_dirs: seen_local_dirs.clone(),
        progress_cb,
        entries_seen: 0,
        bytes_seen: 0,
        gaps: Vec::new(),
        gap_overflow: 0,
        policy_skips: 0,
        last_progress_emit: None,
        sequence: 0,
        sink,
        opts: normalized_opts.clone(),
    };

    struct PendingFrontierDir {
        node_id: usize,
        dir_id: i64,
        depth: usize,
        parent_id: Option<usize>,
        discovery_sequence: u64,
        info: walker::FileInfo,
        dir_state: InitialDirState,
    }

    let root_state = engine.dir_state_for(None, &root_info.path);
    let mut frontier: Vec<Option<FrontierNode>> = vec![None];
    let mut pending: VecDeque<PendingFrontierDir> = VecDeque::from([PendingFrontierDir {
        node_id: 0,
        dir_id: 1,
        depth: 0,
        parent_id: None,
        discovery_sequence: 0,
        info: root_info,
        dir_state: root_state,
    }]);
    let mut tasks = Vec::new();
    let mut cancelled = false;

    while let Some(PendingFrontierDir {
        node_id,
        dir_id,
        depth,
        parent_id,
        discovery_sequence,
        info,
        dir_state,
    }) = pending.pop_front()
    {
        let directory_path = info.path.clone();
        let iterator = match walker::DirectoryReader::open(&directory_path) {
            Ok(iterator) => iterator,
            Err(error) if parent_id.is_some() => {
                let status = walker::gap_status_for(&error);
                engine.record_gap_at(discovery_sequence, directory_path, status)?;
                let parent = frontier[parent_id.expect("checked parent")]
                    .as_mut()
                    .expect("frontier parent is complete before its child");
                parent.node.note_gap();
                parent.authorization_complete = false;
                continue;
            }
            Err(error) => {
                return Err(ScanError::TargetUnreadable {
                    path: directory_path,
                    status: walker::gap_status_for(&error),
                });
            }
        };
        let inherited_estimate = parent_id.is_some_and(|id| {
            frontier[id]
                .as_ref()
                .is_some_and(|parent| parent.node.estimated)
        });
        let mut frame = Frame {
            dir_id,
            node: DirNode {
                estimated: engine.mount_ctx.is_estimate(&info.path) || inherited_estimate,
                ..DirNode::empty(info.path)
            },
            iterator,
            identity: Some(info.metadata_identity),
            discovery_sequence,
            authorization_complete: true,
            has_policy_descendants: dir_state.has_policy_descendants,
            has_excluded_mount_descendants: dir_state.has_excluded_mount_descendants,
            preserve_state: dir_state.preserve_state,
            dir_class_ctx: dir_state.dir_class_ctx,
        };
        let mut enumeration_complete = true;

        loop {
            match engine.observe(std::slice::from_mut(&mut frame))? {
                Step::Finalize | Step::Done => break,
                Step::Cancelled => {
                    cancelled = true;
                    enumeration_complete = false;
                    break;
                }
                Step::Continue => {}
                Step::Descend { info, sequence } => {
                    let parent_state = InitialDirState {
                        has_policy_descendants: frame.has_policy_descendants,
                        has_excluded_mount_descendants: frame.has_excluded_mount_descendants,
                        preserve_state: frame.preserve_state,
                        dir_class_ctx: frame.dir_class_ctx,
                    };
                    let next_state = engine.dir_state_for(Some(parent_state), &info.path);
                    let child_depth = depth + 1;
                    let child_dir_id = next_dir_id.fetch_add(1, Ordering::Relaxed);
                    if child_depth < PARALLEL_FRONTIER_DEPTH {
                        let child_id = frontier.len();
                        frontier.push(None);
                        pending.push_back(PendingFrontierDir {
                            node_id: child_id,
                            dir_id: child_dir_id,
                            depth: child_depth,
                            parent_id: Some(node_id),
                            discovery_sequence: sequence,
                            info,
                            dir_state: next_state,
                        });
                    } else {
                        tasks.push(RootTask {
                            id: tasks.len(),
                            dir_id: child_dir_id,
                            parent_dir_id: frame.dir_id,
                            parent_id: node_id,
                            parent_path: frame.node.path.clone(),
                            depth: child_depth,
                            info,
                            discovery_sequence: sequence,
                            has_policy_descendants: next_state.has_policy_descendants,
                            has_excluded_mount_descendants: next_state
                                .has_excluded_mount_descendants,
                            preserve_state: next_state.preserve_state,
                            dir_class_ctx: next_state.dir_class_ctx,
                        });
                    }
                }
                Step::Measure { info, sequence } => {
                    measure_file(&mut engine, &mut frame, info, sequence)?;
                }
            }
        }

        frontier[node_id] = Some(FrontierNode {
            dir_id: frame.dir_id,
            node: frame.node,
            identity: frame.identity.expect("frontier directory has identity"),
            discovery_sequence: frame.discovery_sequence,
            enumeration_complete,
            authorization_complete: frame.authorization_complete,
            parent_id,
            dir_class_ctx: frame.dir_class_ctx,
        });
        if cancelled {
            break;
        }
    }

    if cancelled {
        for task in &tasks {
            if let Some(parent) = frontier[task.parent_id].as_mut() {
                parent.authorization_complete = false;
            }
        }
        for entry in &pending {
            if let Some(parent) = entry.parent_id.and_then(|id| frontier[id].as_mut()) {
                parent.authorization_complete = false;
            }
        }
    }

    if !cancelled && !tasks.is_empty() {
        let initial_task_count = tasks.len();
        let worker_count = profile.walker_threads.max(1).min(
            if initial_task_count == 1 && profile.walker_threads > 1 {
                profile.walker_threads
            } else {
                initial_task_count.max(profile.walker_threads.min(4))
            },
        );
        let pool = Arc::new(DynamicWorkPool::new(tasks, frontier.len()));
        let worker_opts = Arc::new(normalized_opts);
        let shared_mounts = Arc::new(engine.mount_ctx.clone());
        let (events_tx, events_rx) = mpsc::channel();
        let mut progress_by_task: std::collections::HashMap<usize, (u64, u64)> =
            std::collections::HashMap::new();
        let mut active_entries = 0_u64;
        let mut active_bytes = 0_u64;
        let mut completed_reports: Vec<WorkerReport> = Vec::new();
        let mut first_error = None;

        struct WorkerStepGuard<'a> {
            pool: &'a DynamicWorkPool,
            completed: bool,
        }

        impl Drop for WorkerStepGuard<'_> {
            fn drop(&mut self) {
                if !self.completed {
                    self.pool.finish_worker_step_after_panic();
                }
            }
        }

        std::thread::scope(|scope| {
            for _ in 0..worker_count {
                let pool = Arc::clone(&pool);
                let worker_opts = Arc::clone(&worker_opts);
                let shared_mounts = Arc::clone(&shared_mounts);
                let seen_local_dirs = seen_local_dirs.clone();
                let active_exclusions = Arc::clone(&active_exclusions);
                let entry_budget = entry_budget.clone();
                let next_dir_id = Arc::clone(&next_dir_id);
                let mut worker_sink = engine.sink.clone();
                let events_tx = events_tx.clone();
                scope.spawn(move || {
                    while let Some(task) = pool.pop_task(cancel) {
                        let mut step_guard = WorkerStepGuard {
                            pool: &pool,
                            completed: false,
                        };
                        let mut opts = (*worker_opts).clone();
                        opts.target = task.info.path.clone();
                        let progress_tx = events_tx.clone();
                        let mut report_progress = |progress: &Progress| {
                            let (acknowledged, wait_for_acknowledgement) = mpsc::sync_channel(0);
                            if progress_tx
                                .send(WorkerEvent::Progress {
                                    task_id: task.id,
                                    progress: progress.clone(),
                                    acknowledged,
                                })
                                .is_ok()
                            {
                                let _ = wait_for_acknowledgement.recv();
                            }
                        };
                        let mut worker = Engine {
                            active_policy_exclusions: Arc::clone(&active_exclusions),
                            cancel,
                            entry_budget: entry_budget.clone(),
                            next_dir_id: Arc::clone(&next_dir_id),
                            mount_ctx: (*shared_mounts).clone(),
                            seen_local_dirs: seen_local_dirs.clone(),
                            progress_cb: &mut report_progress,
                            entries_seen: 0,
                            bytes_seen: 0,
                            gaps: Vec::new(),
                            gap_overflow: 0,
                            policy_skips: 0,
                            last_progress_emit: None,
                            sequence: (u64::try_from(task.id).unwrap_or(u64::MAX - 1) + 1) << 32,
                            sink: worker_sink,
                            opts,
                        };
                    let initial_state = InitialDirState {
                        has_policy_descendants: task.has_policy_descendants,
                        has_excluded_mount_descendants: task.has_excluded_mount_descendants,
                        preserve_state: task.preserve_state,
                        dir_class_ctx: task.dir_class_ctx,
                    };

                    let try_split = pool.can_split(worker_count, task.depth) && {
                        let guard = pool.state.lock().unwrap_or_else(|p| p.into_inner());
                        guard.split_nodes_created < MAX_DYNAMIC_SPLIT_NODES
                    };

                    let report_opt = if try_split {
                        match walk_or_split_directory(
                            &mut worker,
                            &pool,
                            &task,
                            initial_state,
                        ) {
                            Ok(SplitOutcome::Split) => None,
                            Ok(SplitOutcome::Finished(outcome)) => Some(WorkerReport {
                                task_id: task.id,
                                parent_id: task.parent_id,
                                discovery_sequence: task.discovery_sequence,
                                entries_seen: worker.entries_seen,
                                bytes_seen: worker.bytes_seen,
                                policy_skips: worker.policy_skips,
                                gaps: std::mem::take(&mut worker.gaps),
                                gap_overflow: worker.gap_overflow,
                                result: Ok(outcome),
                            }),
                            Err(error) => {
                                if !matches!(error, ScanError::TargetUnreadable { .. }) {
                                    pool.signal_stop();
                                }
                                Some(WorkerReport {
                                    task_id: task.id,
                                    parent_id: task.parent_id,
                                    discovery_sequence: task.discovery_sequence,
                                    entries_seen: worker.entries_seen,
                                    bytes_seen: worker.bytes_seen,
                                    policy_skips: worker.policy_skips,
                                    gaps: std::mem::take(&mut worker.gaps),
                                    gap_overflow: worker.gap_overflow,
                                    result: Err(error),
                                })
                            }
                        }
                    } else {
                        let result = walk_engine_from_root(
                            &mut worker,
                            task.dir_id,
                            Some(task.parent_dir_id),
                            task.info,
                            task.discovery_sequence,
                            Some(&task.parent_path),
                            false,
                            Some(initial_state),
                        );
                        if matches!(
                            result,
                            Err(ref error) if !matches!(error, ScanError::TargetUnreadable { .. })
                        ) {
                            pool.signal_stop();
                        }
                        Some(WorkerReport {
                            task_id: task.id,
                            parent_id: task.parent_id,
                            discovery_sequence: task.discovery_sequence,
                            entries_seen: worker.entries_seen,
                            bytes_seen: worker.bytes_seen,
                            policy_skips: worker.policy_skips,
                            gaps: std::mem::take(&mut worker.gaps),
                            gap_overflow: worker.gap_overflow,
                            result,
                        })
                    };
                    worker_sink = worker.sink;
                    pool.finish_worker_step();
                    step_guard.completed = true;
                    if let Some(report) = report_opt {
                        if events_tx.send(WorkerEvent::Finished(report)).is_err() {
                            break;
                        }
                    }
                    }
                    let _ = worker_sink.flush();
                });
            }
            drop(events_tx);

            while let Ok(event) = events_rx.recv() {
                match event {
                    WorkerEvent::Progress {
                        task_id,
                        progress,
                        acknowledged,
                    } => {
                        let prev = progress_by_task
                            .insert(task_id, (progress.entries_seen, progress.bytes_seen))
                            .unwrap_or((0, 0));
                        active_entries = active_entries
                            .saturating_sub(prev.0)
                            .saturating_add(progress.entries_seen);
                        active_bytes = active_bytes
                            .saturating_sub(prev.1)
                            .saturating_add(progress.bytes_seen);
                        (engine.progress_cb)(&Progress {
                            entries_seen: engine.entries_seen + active_entries,
                            bytes_seen: engine.bytes_seen + active_bytes,
                            current_dir: progress.current_dir,
                            phase: "walking",
                        });
                        if cancel.load(Ordering::Relaxed) {
                            pool.signal_stop();
                        }
                        let _ = acknowledged.send(());
                    }
                    WorkerEvent::Finished(report) => {
                        let prev = progress_by_task
                            .insert(report.task_id, (report.entries_seen, report.bytes_seen))
                            .unwrap_or((0, 0));
                        active_entries = active_entries
                            .saturating_sub(prev.0)
                            .saturating_add(report.entries_seen);
                        active_bytes = active_bytes
                            .saturating_sub(prev.1)
                            .saturating_add(report.bytes_seen);
                        if let Err(ref error) = report.result {
                            if !matches!(error, ScanError::TargetUnreadable { .. }) {
                                pool.signal_stop();
                            }
                        }
                        completed_reports.push(report);
                    }
                }
            }
        });

        let mut pool_state = pool.state.lock().unwrap_or_else(|p| p.into_inner());
        let total_tasks_spawned = pool_state.total_tasks_spawned;
        let split_count = pool_state.split_records.len();
        if frontier.len() < pool_state.next_frontier_id {
            frontier.resize_with(pool_state.next_frontier_id, || None);
        }
        let split_records = std::mem::take(&mut pool_state.split_records);
        let remaining_queue: Vec<RootTask> = pool_state.queue.drain(..).collect();
        drop(pool_state);

        let mut worker_entries = 0_u64;
        let mut worker_bytes = 0_u64;
        for record in split_records {
            worker_entries += record.entries_seen;
            worker_bytes += record.bytes_seen;
            engine.policy_skips += record.policy_skips;
            engine.gap_overflow += record.gap_overflow;
            cancelled |= record.cancelled;
            for gap in record.gaps {
                if engine.gaps.len() < MAX_KEPT_GAPS {
                    engine.gaps.push(gap);
                } else {
                    engine.gap_overflow += 1;
                }
            }
            frontier[record.node_id] = Some(record.frontier_node);
        }

        let finished_count = completed_reports.len() + split_count;
        for report in completed_reports {
            worker_entries += report.entries_seen;
            worker_bytes += report.bytes_seen;
            engine.policy_skips += report.policy_skips;
            engine.gap_overflow += report.gap_overflow;
            for gap in report.gaps {
                if engine.gaps.len() < MAX_KEPT_GAPS {
                    engine.gaps.push(gap);
                } else {
                    engine.gap_overflow += 1;
                }
            }
            match report.result {
                Ok((child, child_cancelled, child_complete)) => {
                    cancelled |= child_cancelled;
                    let parent = frontier[report.parent_id]
                        .as_mut()
                        .expect("worker task has a frontier parent");
                    parent.authorization_complete &= child_complete;
                    parent.node.absorb_dir_rollup(&child);
                }
                Err(ScanError::TargetUnreadable { path, status }) => {
                    if let Err(error) =
                        engine.record_gap_at(report.discovery_sequence, path, status)
                    {
                        first_error.get_or_insert(error);
                    }
                    let parent = frontier[report.parent_id]
                        .as_mut()
                        .expect("unreadable task has a frontier parent");
                    parent.node.note_gap();
                    parent.authorization_complete = false;
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }

        if let Some(error) = first_error {
            return Err(error);
        }
        if finished_count != total_tasks_spawned {
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                for task in &remaining_queue {
                    if let Some(parent) = frontier[task.parent_id].as_mut() {
                        parent.authorization_complete = false;
                    }
                }
            } else {
                return Err(ScanError::Store {
                    path: engine.sink.path.clone(),
                    operation: "join scan workers",
                    message: format!(
                        "{finished_count} of {total_tasks_spawned} root tasks returned a result"
                    ),
                });
            }
        }
        engine.entries_seen += worker_entries;
        engine.bytes_seen += worker_bytes;
    }

    let mut root = None;
    for node_id in (0..frontier.len()).rev() {
        let Some(frontier_node) = frontier[node_id].take() else {
            continue;
        };
        let FrontierNode {
            dir_id,
            mut node,
            identity,
            discovery_sequence,
            enumeration_complete,
            authorization_complete,
            parent_id,
            dir_class_ctx,
        } = frontier_node;
        let directory_complete = enumeration_complete
            && authorization_complete
            && node.unknown_gaps == 0
            && identity.object.is_some();
        let (parent_dir_id, parent_path) = match parent_id {
            Some(id) => {
                let parent = frontier[id]
                    .as_ref()
                    .expect("frontier parent outlives child");
                (Some(parent.dir_id), Some(parent.node.path.clone()))
            }
            None => (None, None),
        };
        let self_mask = engine
            .sink
            .record_directory(
                dir_id,
                parent_dir_id,
                &node.path,
                parent_path.as_deref(),
                dir_class_ctx.as_ref(),
                discovery_sequence,
                &node,
                &identity,
                directory_complete,
                parent_id.is_none(),
            )
            .map_err(|message| engine.store_error("record frontier directory", message))?;
        node.self_mask = self_mask;
        if let Some(parent_id) = parent_id {
            let parent = frontier[parent_id]
                .as_mut()
                .expect("frontier parent outlives child");
            parent.authorization_complete &= directory_complete;
            parent.node.absorb_dir_rollup(&node);
        } else {
            root = Some(node);
        }
    }
    engine
        .sink
        .flush()
        .map_err(|message| engine.store_error("flush frontier directory", message))?;
    let root = root.expect("root frontier is always present");
    let summary = engine.summary(0, Some(&root));
    let result = ScanResult {
        root,
        cancelled,
        entries_seen: engine.entries_seen,
        policy_skips: engine.policy_skips,
        duration_ms: 0,
        gaps: std::mem::take(&mut engine.gaps),
        gap_overflow: engine.gap_overflow,
        authorization_items: Vec::new(),
        scan_id: None,
    };
    Ok((result, summary))
}

enum SplitOutcome {
    Split,
    Finished((DirNode, bool, bool)),
}

fn walk_or_split_directory(
    worker: &mut Engine<'_, BatchedStoreSink>,
    pool: &DynamicWorkPool,
    task: &RootTask,
    initial_state: InitialDirState,
) -> Result<SplitOutcome, ScanError> {
    let target = task.info.path.clone();
    let iterator =
        walker::DirectoryReader::open(&target).map_err(|err| ScanError::TargetUnreadable {
            path: target.clone(),
            status: walker::gap_status_for(&err),
        })?;
    let estimated_root = worker.mount_ctx.is_estimate(&target);
    let mut frame = Frame {
        dir_id: task.dir_id,
        node: DirNode {
            estimated: estimated_root,
            ..DirNode::empty(target.clone())
        },
        iterator,
        identity: Some(task.info.metadata_identity.clone()),
        discovery_sequence: task.discovery_sequence,
        authorization_complete: true,
        has_policy_descendants: initial_state.has_policy_descendants,
        has_excluded_mount_descendants: initial_state.has_excluded_mount_descendants,
        preserve_state: initial_state.preserve_state,
        dir_class_ctx: initial_state.dir_class_ctx,
    };
    let mut sub_dirs: Vec<(i64, walker::FileInfo, u64, InitialDirState)> = Vec::new();
    let mut cancelled = false;
    let mut enumeration_complete = true;

    loop {
        match worker.observe(std::slice::from_mut(&mut frame))? {
            Step::Finalize | Step::Done => break,
            Step::Cancelled => {
                cancelled = true;
                enumeration_complete = false;
                break;
            }
            Step::Continue => {}
            Step::Descend { info, sequence } => {
                let next_state = worker.dir_state_for(Some(initial_state), &info.path);
                let child_dir_id = worker.next_dir_id.fetch_add(1, Ordering::Relaxed);
                sub_dirs.push((child_dir_id, info, sequence, next_state));
            }
            Step::Measure { info, sequence } => {
                measure_file(worker, &mut frame, info, sequence)?;
            }
        }
    }

    if !cancelled && sub_dirs.len() >= 2 {
        pool.push_split(SplitParentCommit {
            parent_dir_id: frame.dir_id,
            parent_path: target,
            depth: task.depth,
            frontier_node: FrontierNode {
                dir_id: frame.dir_id,
                node: frame.node,
                identity: frame.identity.expect("split directory has identity"),
                discovery_sequence: frame.discovery_sequence,
                enumeration_complete,
                authorization_complete: frame.authorization_complete,
                parent_id: Some(task.parent_id),
                dir_class_ctx: frame.dir_class_ctx,
            },
            children: sub_dirs,
            entries_seen: worker.entries_seen,
            bytes_seen: worker.bytes_seen,
            policy_skips: worker.policy_skips,
            gaps: std::mem::take(&mut worker.gaps),
            gap_overflow: worker.gap_overflow,
            cancelled: false,
        });
        return Ok(SplitOutcome::Split);
    }

    if cancelled {
        if !sub_dirs.is_empty() {
            frame.authorization_complete = false;
        }
    } else if let Some((child_dir_id, child_info, child_seq, child_state)) = sub_dirs.pop() {
        match walk_engine_from_root(
            worker,
            child_dir_id,
            Some(frame.dir_id),
            child_info,
            child_seq,
            Some(&target),
            false,
            Some(child_state),
        ) {
            Ok((child_node, child_cancelled, child_complete)) => {
                cancelled |= child_cancelled;
                frame.authorization_complete &= child_complete;
                frame.node.absorb_dir_rollup(&child_node);
            }
            Err(ScanError::TargetUnreadable { path, status }) => {
                worker.record_gap_at(child_seq, path, status)?;
                frame.node.note_gap();
                frame.authorization_complete = false;
            }
            Err(error) => return Err(error),
        }
    }

    let root_complete = !cancelled
        && enumeration_complete
        && frame.authorization_complete
        && frame.node.unknown_gaps == 0
        && frame
            .identity
            .as_ref()
            .is_some_and(|identity| identity.object.is_some());
    let self_mask = worker
        .sink
        .record_directory(
            frame.dir_id,
            Some(task.parent_dir_id),
            &frame.node.path,
            Some(&task.parent_path),
            frame.dir_class_ctx.as_ref(),
            frame.discovery_sequence,
            &frame.node,
            frame.identity.as_ref().expect("directory has identity"),
            root_complete,
            false,
        )
        .map_err(|message| worker.store_error("record split leaf directory", message))?;
    frame.node.self_mask = self_mask;
    Ok(SplitOutcome::Finished((
        frame.node,
        cancelled,
        root_complete,
    )))
}

pub(crate) fn normalize_scan_options(opts: &ScanOptions) -> Result<ScanOptions, ScanError> {
    // Rule 12 applies at the root too: a target that cannot be listed is an
    // error report, never an empty success.
    let root_meta = fs::symlink_metadata(&opts.target).map_err(|_| ScanError::InvalidTarget {
        path: opts.target.clone(),
    })?;
    if !root_meta.is_dir() {
        return Err(ScanError::InvalidTarget {
            path: opts.target.clone(),
        });
    }

    // ReadDir preserves lexical aliases such as `.npm/../Documents` in every
    // descendant path it emits. Resolve the selected directory once so scan
    // authority and deletion policy describe the same filesystem namespace.
    // The symlink_metadata check above intentionally happens first so a final
    // symlink is still rejected as a scan root.
    let target =
        canonicalize_existing_path(&opts.target).map_err(|_| ScanError::InvalidTarget {
            path: opts.target.clone(),
        })?;
    let mut normalized_opts = opts.clone();
    normalized_opts.target = target;
    if !normalized_opts.home_path.is_empty() {
        if let Ok(home) = canonicalize_existing_path(Path::new(&normalized_opts.home_path)) {
            normalized_opts.home_path = home.to_string_lossy().into_owned();
        }
    }
    normalized_opts.preserve_prefixes = normalized_opts
        .preserve_prefixes
        .iter()
        .map(|path| canonicalize_existing_path(path).unwrap_or_else(|_| path.clone()))
        .collect();
    Ok(normalized_opts)
}

fn run_prepared_scan<S: ScanSink>(
    normalized_opts: ScanOptions,
    cancel: &AtomicBool,
    progress_cb: &mut dyn FnMut(&Progress),
    sink: S,
    started: Instant,
) -> Result<ScanResult, ScanError> {
    let entry_budget = (normalized_opts.max_entries > 0)
        .then(|| Arc::new(AtomicU64::new(normalized_opts.max_entries)));
    let active_exclusions: Arc<[PathBuf]> =
        active_policy_exclusions(&normalized_opts.target, &normalized_opts.home_path).into();
    let mount_ctx = MountContext::for_current_system();
    if mount_ctx.is_excluded(&normalized_opts.target) {
        return Err(ScanError::TargetUnreadable {
            path: normalized_opts.target,
            status: GapStatus::ExcludedMount,
        });
    }
    let seen_local_dirs = mount_ctx
        .has_nested_local_mount(&normalized_opts.target)
        .then(|| {
            let mut set = HashSet::new();
            if let Ok(root_info) = walker::read_file_info(&normalized_opts.target) {
                if let Some(root_id) = root_info.object_identity {
                    set.insert(root_id);
                }
            }
            Arc::new(Mutex::new(set))
        });
    let mut engine = Engine {
        active_policy_exclusions: active_exclusions,
        cancel,
        entry_budget,
        next_dir_id: Arc::new(AtomicI64::new(2)),
        mount_ctx,
        seen_local_dirs,
        progress_cb,
        entries_seen: 0,
        bytes_seen: 0,
        gaps: Vec::new(),
        gap_overflow: 0,
        policy_skips: 0,
        last_progress_emit: None,
        sequence: 0,
        sink,
        opts: normalized_opts,
    };

    if let Err(message) = engine.sink.configure(&engine.opts) {
        let error = engine.store_error("configure", message);
        return finish_failed(&mut engine, error, started);
    }

    let (root, cancelled, _) = match walk_engine(&mut engine) {
        Ok(result) => result,
        Err(error) => return finish_failed(&mut engine, error, started),
    };

    let mut summary = engine.summary(0, Some(&root));
    let completion = if cancelled {
        ScanCompletion::Cancelled
    } else {
        ScanCompletion::Complete
    };
    if let Err(message) = engine.sink.finish(completion, &mut summary, started) {
        let error = engine.store_error("finalize", message);
        return finish_failed(&mut engine, error, started);
    }

    Ok(ScanResult {
        root,
        cancelled,
        entries_seen: engine.entries_seen,
        policy_skips: engine.policy_skips,
        duration_ms: summary.duration_ms,
        gaps: std::mem::take(&mut engine.gaps),
        gap_overflow: engine.gap_overflow,
        authorization_items: engine.sink.take_authorization_items(),
        scan_id: None,
    })
}

fn finish_failed<S: ScanSink>(
    engine: &mut Engine<'_, S>,
    error: ScanError,
    started: Instant,
) -> Result<ScanResult, ScanError> {
    let mut summary = engine.summary(0, None);
    match engine
        .sink
        .finish(ScanCompletion::Failed, &mut summary, started)
    {
        Ok(()) => Err(error),
        Err(message) => {
            Err(engine.store_error("finalize failed scan", format!("{error}; {message}")))
        }
    }
}

fn walk_engine<S: ScanSink>(
    engine: &mut Engine<'_, S>,
) -> Result<(DirNode, bool, bool), ScanError> {
    let target = engine.opts.target.clone();
    let root_info = walker::read_file_info(&target).map_err(|_| ScanError::InvalidTarget {
        path: target.clone(),
    })?;
    walk_engine_from_root(engine, 1, None, root_info, 0, None, true, None)
}

#[allow(clippy::too_many_arguments)]
fn walk_engine_from_root<S: ScanSink>(
    engine: &mut Engine<'_, S>,
    root_dir_id: i64,
    parent_dir_id: Option<i64>,
    root_info: walker::FileInfo,
    discovery_sequence: u64,
    parent_path: Option<&Path>,
    is_scan_root: bool,
    initial_state: Option<InitialDirState>,
) -> Result<(DirNode, bool, bool), ScanError> {
    let target = root_info.path.clone();
    let root_iterator =
        walker::DirectoryReader::open(&target).map_err(|err| ScanError::TargetUnreadable {
            path: target.clone(),
            status: walker::gap_status_for(&err),
        })?;

    let root_state = initial_state.unwrap_or_else(|| engine.dir_state_for(None, &target));
    let estimated_root = engine.mount_ctx.is_estimate(&target);
    let mut stack = vec![Frame {
        dir_id: root_dir_id,
        node: DirNode {
            estimated: estimated_root,
            ..DirNode::empty(target)
        },
        iterator: root_iterator,
        identity: Some(root_info.metadata_identity),
        discovery_sequence,
        authorization_complete: true,
        has_policy_descendants: root_state.has_policy_descendants,
        has_excluded_mount_descendants: root_state.has_excluded_mount_descendants,
        preserve_state: root_state.preserve_state,
        dir_class_ctx: root_state.dir_class_ctx,
    }];

    let mut cancelled = false;

    loop {
        match engine.observe(&mut stack)? {
            Step::Done => break,
            Step::Cancelled => {
                cancelled = true;
                break;
            }
            Step::Continue => {}
            Step::Finalize => {
                let finished = stack.pop().expect("frame existed for finalize");
                if stack.is_empty() {
                    // Root finalized: nothing above it to absorb into.
                    stack.push(finished);
                    break;
                }

                let Frame {
                    dir_id,
                    mut node,
                    iterator: _,
                    identity,
                    discovery_sequence,
                    authorization_complete,
                    dir_class_ctx,
                    ..
                } = finished;
                let identity_available = identity
                    .as_ref()
                    .is_some_and(|identity| identity.object.is_some());
                let directory_complete =
                    authorization_complete && node.unknown_gaps == 0 && identity_available;
                let (parent_id, parent_path) = {
                    let parent = stack.last().expect("parent frame exists");
                    (parent.dir_id, parent.node.path.clone())
                };
                match engine.sink.record_directory(
                    dir_id,
                    Some(parent_id),
                    &node.path,
                    Some(&parent_path),
                    dir_class_ctx.as_ref(),
                    discovery_sequence,
                    &node,
                    identity.as_ref().expect("child directory has identity"),
                    directory_complete,
                    false,
                ) {
                    Ok(self_mask) => {
                        node.self_mask = self_mask;
                    }
                    Err(message) => return Err(engine.store_error("record directory", message)),
                }
                let parent = stack.last_mut().expect("parent frame exists");
                parent.authorization_complete &= directory_complete;
                if engine.sink.retains_children() {
                    parent.node.absorb_dir(node);
                } else {
                    parent.node.absorb_dir_rollup(&node);
                }
            }
            Step::Descend { info, sequence } => {
                let path = info.path.clone();
                let (inherited_estimate, parent_state) = match stack.last() {
                    Some(frame) => (
                        frame.node.estimated,
                        Some(InitialDirState {
                            has_policy_descendants: frame.has_policy_descendants,
                            has_excluded_mount_descendants: frame.has_excluded_mount_descendants,
                            preserve_state: frame.preserve_state,
                            dir_class_ctx: frame.dir_class_ctx,
                        }),
                    ),
                    None => (false, None),
                };
                match walker::DirectoryReader::open(&path) {
                    Ok(iterator) => {
                        let estimated = inherited_estimate || engine.mount_ctx.is_estimate(&path);
                        let next_state = engine.dir_state_for(parent_state, &path);
                        let child_dir_id = engine.next_dir_id.fetch_add(1, Ordering::Relaxed);
                        stack.push(Frame {
                            dir_id: child_dir_id,
                            node: DirNode {
                                estimated,
                                ..DirNode::empty(path)
                            },
                            iterator,
                            identity: Some(info.metadata_identity),
                            discovery_sequence: sequence,
                            authorization_complete: true,
                            has_policy_descendants: next_state.has_policy_descendants,
                            has_excluded_mount_descendants: next_state
                                .has_excluded_mount_descendants,
                            preserve_state: next_state.preserve_state,
                            dir_class_ctx: next_state.dir_class_ctx,
                        });
                    }
                    Err(err) => {
                        // A directory that lists its children for us but then
                        // refuses re-listing is rare; treat as any other gap.
                        let status = walker::gap_status_for(&err);
                        engine.record_gap(path, status)?;
                        if let Some(parent) = stack.last_mut() {
                            parent.node.note_gap();
                            parent.authorization_complete = false;
                        }
                    }
                }
            }
            Step::Measure { info, sequence } => {
                let parent = stack.last_mut().expect("file has a parent frame");
                measure_file(engine, parent, info, sequence)?;
            }
        }
    }

    if cancelled {
        // Unwind partial frames upward so the returned tree stays internally
        // consistent with whatever was actually measured.
        let retains_children = engine.sink.retains_children();
        while stack.len() > 1 {
            let mut finished = stack.pop().expect("stack length > 1");
            if !retains_children {
                let (parent_id, parent_path) = {
                    let parent = stack.last().expect("parent frame exists during unwind");
                    (parent.dir_id, parent.node.path.clone())
                };
                let self_mask = engine
                    .sink
                    .record_partial_directory(
                        finished.dir_id,
                        Some(parent_id),
                        &finished.node.path,
                        Some(&parent_path),
                        finished.dir_class_ctx.as_ref(),
                        finished.discovery_sequence,
                        &finished.node,
                        finished
                            .identity
                            .as_ref()
                            .expect("child directory has identity"),
                    )
                    .map_err(|message| engine.store_error("record partial directory", message))?;
                finished.node.self_mask = self_mask;
            }
            if let Some(parent) = stack.last_mut() {
                if retains_children {
                    parent.node.absorb_dir(finished.node);
                } else {
                    parent.node.absorb_dir_rollup(&finished.node);
                }
            }
        }
    }

    debug_assert_eq!(stack.len(), 1, "exactly the root frame remains");
    let root_frame = stack.pop().expect("root frame");
    let root_complete = !cancelled
        && root_frame.authorization_complete
        && root_frame.node.unknown_gaps == 0
        && root_frame
            .identity
            .as_ref()
            .is_some_and(|identity| identity.object.is_some());
    let mut root = root_frame.node;
    match engine.sink.record_directory(
        root_frame.dir_id,
        parent_dir_id,
        &root.path,
        parent_path,
        root_frame.dir_class_ctx.as_ref(),
        root_frame.discovery_sequence,
        &root,
        root_frame
            .identity
            .as_ref()
            .expect("root directory has identity"),
        root_complete,
        is_scan_root,
    ) {
        Ok(self_mask) => {
            root.self_mask = self_mask;
        }
        Err(message) => return Err(engine.store_error("record root", message)),
    }

    Ok((root, cancelled, root_complete))
}

fn measure_file<S: ScanSink>(
    engine: &mut Engine<'_, S>,
    parent: &mut Frame,
    info: walker::FileInfo,
    sequence: u64,
) -> Result<(), ScanError> {
    let counts_toward_unique = engine
        .sink
        .register_hardlink(&info)
        .map_err(|message| engine.store_error("register hardlink", message))?;
    let duplicate_link = !counts_toward_unique;
    if counts_toward_unique {
        engine.bytes_seen += info.logical_bytes;
    }

    let notable = fold::classify_notability_with_state(
        info.logical_bytes,
        info.modified_epoch,
        engine.opts.now_epoch_secs,
        &info.path,
        engine.opts.large_bytes,
        engine.opts.stale_secs,
        parent.preserve_state,
        &engine.opts.preserve_prefixes,
    );
    let file_mask = engine
        .sink
        .record_file(
            parent.dir_id,
            &parent.node.path,
            parent.dir_class_ctx.as_ref(),
            sequence,
            &info,
            duplicate_link,
            counts_toward_unique,
            notable.is_some(),
            parent.node.estimated,
        )
        .map_err(|message| engine.store_error("record file", message))?;
    parent.node.subtree_mask |= model::SUBTREE_MASK_HAS_CHILD | file_mask;

    if info.metadata_identity.object.is_none() {
        parent.authorization_complete = false;
    }

    match notable {
        Some(_) => {
            if engine.sink.retains_children() {
                let file_node =
                    walker::build_file_node(&info, duplicate_link, counts_toward_unique);
                parent.node.absorb_file(&file_node);
            } else {
                if counts_toward_unique {
                    parent.node.logical_bytes =
                        parent.node.logical_bytes.saturating_add(info.logical_bytes);
                    match info.allocated_bytes {
                        Some(allocated) => {
                            parent.node.allocated_bytes =
                                parent.node.allocated_bytes.saturating_add(allocated);
                        }
                        None => parent.node.allocated_known = false,
                    }
                }
                parent.node.notable_files = parent.node.notable_files.saturating_add(1);
            }
        }
        None => {
            let age = fold::age_secs(info.modified_epoch, engine.opts.now_epoch_secs);
            let band = fold::fold_band(age, engine.opts.stale_secs);
            parent.node.fold_file(
                info.logical_bytes,
                info.allocated_bytes,
                counts_toward_unique,
                band,
            );
        }
    }
    engine.tick(&info.path);
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::scan::model::{FileNode, TreeNode};
    use rusqlite::Connection;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    use std::time::{Duration, SystemTime};
    use tempfile::tempdir;

    /// Unique temp workspace with RAII cleanup.
    struct TempTree(PathBuf);

    impl TempTree {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!("pangkas-{tag}-{nanos}"));
            fs::create_dir_all(&path).expect("create temp root");
            TempTree(path)
        }

        fn dir(&self, rel: &str) -> PathBuf {
            let p = self.0.join(rel);
            fs::create_dir_all(&p).expect("mkdir");
            p
        }

        fn file_with_size(&self, rel: &str, size: usize) -> PathBuf {
            let p = self.0.join(rel);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).expect("mkdir");
            }
            fs::write(&p, vec![b'x'; size]).expect("write file");
            p
        }
        /// Set mtime to `days` days BEFORE the injected now. Negative values
        /// land in the future and clamp to age zero.
        fn set_age_days(&self, rel: &str, days: i64) {
            let p = self.0.join(rel);
            let mtime =
                SystemTime::UNIX_EPOCH + Duration::from_secs((NOW - days * DAY).max(0) as u64);
            let f = fs::OpenOptions::new()
                .append(true)
                .open(&p)
                .expect("open for times");
            f.set_times(
                std::fs::FileTimes::new()
                    .set_modified(mtime)
                    .set_accessed(mtime),
            )
            .expect("set times");
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const NOW: i64 = 1_700_000_000;
    const DAY: i64 = 86_400;
    const STALE_SECS: u64 = 90 * 86_400;
    const LARGE_BYTES: u64 = 1_000;

    fn default_opts(target: PathBuf) -> ScanOptions {
        ScanOptions {
            target,
            stale_secs: STALE_SECS,
            large_bytes: LARGE_BYTES,
            preserve_prefixes: Vec::new(),
            home_path: String::new(),
            now_epoch_secs: NOW,
            max_entries: 0,
        }
    }

    fn quiet_scan(opts: &ScanOptions) -> ScanResult {
        run_scan(opts, &AtomicBool::new(false), &mut |_| {}).expect("scan ok")
    }

    fn file_by_name<'a>(dir: &'a DirNode, name: &str) -> Option<&'a FileNode> {
        dir.children.iter().find_map(|c| match c {
            TreeNode::File(f) if f.path.file_name().is_some_and(|n| n == name) => Some(f),
            _ => None,
        })
    }

    fn dir_child<'a>(dir: &'a DirNode, name: &str) -> Option<&'a DirNode> {
        dir.children.iter().find_map(|c| match c {
            TreeNode::Dir(d) if d.path.file_name().is_some_and(|n| n == name) => Some(d),
            _ => None,
        })
    }

    fn assert_same_rollups(left: &DirNode, right: &DirNode) {
        assert_eq!(left.logical_bytes, right.logical_bytes);
        assert_eq!(left.allocated_bytes, right.allocated_bytes);
        assert_eq!(left.allocated_known, right.allocated_known);
        assert_eq!(left.notable_files, right.notable_files);
        assert_eq!(left.directories, right.directories);
        assert_eq!(left.folded_files, right.folded_files);
        assert_eq!(left.folded_bytes, right.folded_bytes);
        assert_eq!(left.age_bands, right.age_bands);
        assert_eq!(left.unknown_gaps, right.unknown_gaps);
        assert_eq!(left.estimated, right.estimated);
    }

    #[derive(Debug)]
    struct StoredRow {
        parent_path: Option<String>,
        kind: i64,
        visible: bool,
        deletion_authorized: bool,
        logical_bytes: i64,
        cleanup_bytes: i64,
        allocated_bytes: Option<i64>,
        is_symlink: bool,
        duplicate_link: bool,
        counts_toward_unique: bool,
        directory_complete: bool,
        notable_files: i64,
        directories: i64,
        folded_files: i64,
        folded_bytes: i64,
        age0_files: i64,
        age0_bytes: i64,
        age1_files: i64,
        age1_bytes: i64,
        unknown_gaps: i64,
        metadata_kind: i64,
        metadata_bytes: i64,
        modified_secs: i64,
        modified_nanos: i64,
        changed_secs: i64,
        changed_nanos: i64,
        object_device: Option<Vec<u8>>,
        object_inode: Option<Vec<u8>>,
        object_file_id: Option<Vec<u8>>,
        verdict: i64,
        large: bool,
        stale: bool,
    }

    fn stored_row(connection: &Connection, path: &Path) -> StoredRow {
        let query =
            "SELECT COALESCE(e.parent_path, p.path), e.kind, e.visible, e.deletion_authorized,
                        e.logical_bytes, e.cleanup_bytes, e.allocated_bytes,
                        e.is_symlink, e.duplicate_link, e.counts_toward_unique,
                        e.directory_complete, e.notable_files, e.directories,
                        e.folded_files, e.folded_bytes, e.age0_files, e.age0_bytes,
                        e.age1_files, e.age1_bytes, e.unknown_gaps, e.metadata_kind,
                        e.metadata_bytes, e.modified_secs, e.modified_nanos,
                        e.changed_secs, e.changed_nanos, e.object_device, e.object_inode,
                        e.object_file_id, e.verdict, e.large, e.stale
                   FROM entries e
                   LEFT JOIN entries p ON p.dir_id = e.parent_id";
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<StoredRow> {
            Ok(StoredRow {
                parent_path: row.get(0)?,
                kind: row.get(1)?,
                visible: row.get::<_, i64>(2)? != 0,
                deletion_authorized: row.get::<_, i64>(3)? != 0,
                logical_bytes: row.get(4)?,
                cleanup_bytes: row.get(5)?,
                allocated_bytes: row.get(6)?,
                is_symlink: row.get::<_, i64>(7)? != 0,
                duplicate_link: row.get::<_, i64>(8)? != 0,
                counts_toward_unique: row.get::<_, i64>(9)? != 0,
                directory_complete: row.get::<_, i64>(10)? != 0,
                notable_files: row.get(11)?,
                directories: row.get(12)?,
                folded_files: row.get(13)?,
                folded_bytes: row.get(14)?,
                age0_files: row.get(15)?,
                age0_bytes: row.get(16)?,
                age1_files: row.get(17)?,
                age1_bytes: row.get(18)?,
                unknown_gaps: row.get(19)?,
                metadata_kind: row.get(20)?,
                metadata_bytes: row.get(21)?,
                modified_secs: row.get(22)?,
                modified_nanos: row.get(23)?,
                changed_secs: row.get(24)?,
                changed_nanos: row.get(25)?,
                object_device: row.get(26)?,
                object_inode: row.get(27)?,
                object_file_id: row.get(28)?,
                verdict: row.get(29)?,
                large: row.get::<_, i64>(30)? != 0,
                stale: row.get::<_, i64>(31)? != 0,
            })
        };
        if let Ok(found) = connection.query_row(
            &format!("{query} WHERE e.path = ?1"),
            [path.to_string_lossy().as_ref()],
            map_row,
        ) {
            return found;
        }
        let parent = path.parent().expect("folded file has parent");
        let name = path.file_name().expect("folded file has name");
        connection
            .query_row(
                &format!("{query} WHERE p.path = ?1 AND e.name = ?2"),
                [
                    parent.to_string_lossy().as_ref(),
                    name.to_string_lossy().as_ref(),
                ],
                map_row,
            )
            .unwrap_or_else(|error| panic!("stored entry row for {}: {error}", path.display()))
    }

    fn store_meta(connection: &Connection, key: &str) -> Vec<u8> {
        connection
            .query_row("SELECT value FROM scan_meta WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .expect("stored metadata")
    }

    #[test]
    fn basic_tree_folds_recent_small_and_crosses_notable() {
        let tree = TempTree::new("basic");
        tree.dir("recent-dir");
        tree.file_with_size("recent-dir/small.txt", 10);
        tree.set_age_days("recent-dir/small.txt", 0);
        tree.file_with_size("big.bin", 2_000);
        tree.set_age_days("big.bin", 0);
        tree.file_with_size("old.log", 20);
        tree.set_age_days("old.log", 120);

        let result = quiet_scan(&default_opts(tree.0.clone()));
        assert!(!result.cancelled);
        let root = &result.root;

        assert!(file_by_name(root, "big.bin").is_some());
        assert!(file_by_name(root, "old.log").is_some());
        assert!(file_by_name(root, "small.txt").is_none());

        let recent = dir_child(root, "recent-dir").expect("child dir");
        assert_eq!(recent.folded_files, 1);
        assert_eq!(recent.folded_bytes, 10);
        assert_eq!(recent.age_bands[0].files, 1);

        assert_eq!(root.logical_bytes, 2_000 + 20 + 10);
        assert_eq!(root.notable_files, 2);
        assert_eq!(root.folded_files, 1);
    }

    #[test]
    fn hardlinks_count_once_but_cross_twice_when_both_notable() {
        let tree = TempTree::new("hardlink");
        let original = tree.file_with_size("original.bin", 3_000);
        let link = tree.0.join("alias.bin");
        fs::hard_link(&original, &link).expect("hard link");

        let result = quiet_scan(&default_opts(tree.0.clone()));
        let a = file_by_name(&result.root, "original.bin").expect("original");
        let b = file_by_name(&result.root, "alias.bin").expect("alias");

        // Exactly one representative counts toward unique totals.
        assert_ne!(a.counts_toward_unique, b.counts_toward_unique);
        // Both cross so receipts stay complete.
        assert!(a.counts_toward_unique || b.counts_toward_unique);

        // Totals count the shared object once.
        assert_eq!(result.root.logical_bytes, 3_000);
    }

    #[test]
    fn fresh_small_hardlinks_fold_twice_but_count_bytes_once() {
        let tree = TempTree::new("folded-hardlink");
        let original = tree.file_with_size("original.bin", 100);
        fs::hard_link(&original, tree.0.join("alias.bin")).expect("hard link");
        let expected_allocated = fs::symlink_metadata(&original).expect("metadata").blocks() * 512;

        let result = quiet_scan(&default_opts(tree.0.clone()));

        assert_eq!(result.entries_seen, 2);
        assert_eq!(result.root.folded_files, 2);
        assert_eq!(result.root.folded_bytes, 100);
        assert_eq!(result.root.logical_bytes, 100);
        assert_eq!(result.root.allocated_bytes, expected_allocated);
        assert!(result.root.allocated_known);
        assert_eq!(result.root.age_bands[0].files, 2);
        assert_eq!(result.root.age_bands[0].bytes, 100);
    }

    #[test]
    fn folded_file_propagates_allocated_bytes() {
        let tree = TempTree::new("folded-allocation");
        let file = tree.file_with_size("small.bin", 10);
        let expected_allocated = fs::symlink_metadata(&file).expect("metadata").blocks() * 512;

        let result = quiet_scan(&default_opts(tree.0.clone()));

        assert_eq!(result.root.folded_files, 1);
        assert_eq!(result.root.logical_bytes, 10);
        assert_eq!(result.root.allocated_bytes, expected_allocated);
        assert!(result.root.allocated_known);
    }

    #[test]
    fn recording_policy_gap_keeps_path_without_recounting_entry() {
        let cancel = AtomicBool::new(false);
        let mut progress = |_: &Progress| {};
        let mut engine = Engine {
            opts: default_opts(PathBuf::from("scan")),
            active_policy_exclusions: Arc::from([]),
            cancel: &cancel,
            entry_budget: None,
            next_dir_id: Arc::new(AtomicI64::new(2)),
            mount_ctx: MountContext::empty(),
            seen_local_dirs: None,
            progress_cb: &mut progress,
            entries_seen: 1,
            bytes_seen: 0,
            gaps: Vec::new(),
            gap_overflow: 0,
            policy_skips: 0,
            last_progress_emit: None,
            sequence: 0,
            sink: MemorySink::default(),
        };
        let skipped = PathBuf::from("scan/excluded");

        engine
            .record_policy_skip_at(2, skipped.clone())
            .expect("memory sink accepts gaps");

        assert_eq!(engine.entries_seen, 1);
        assert_eq!(engine.policy_skips, 1);
        assert_eq!(engine.gaps.len(), 1);
        assert_eq!(engine.gaps[0].path, skipped);
        assert_eq!(engine.gaps[0].status, GapStatus::ExcludedMount);
    }

    #[test]
    fn symlinks_never_recursed_and_reported_as_links() {
        let outside = std::env::temp_dir().join(format!(
            "pangkas-outside-{}",
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&outside).expect("outside dir");
        fs::write(outside.join("hidden-target.txt"), vec![b'z'; 999]).expect("outside file");

        let tree = TempTree::new("symlink");
        tree.dir("real-dir");
        tree.file_with_size("real-dir/keep.txt", 50);
        let link = tree.0.join("link-to-outside");
        std::os::unix::fs::symlink(&outside, &link).expect("symlink dir");

        // Small large-line so both keep.txt and the ~110-byte symlink cross.
        let mut opts = default_opts(tree.0.clone());
        opts.large_bytes = 40;
        let result = quiet_scan(&opts);
        let link_node =
            file_by_name(&result.root, "link-to-outside").expect("symlink crosses as file-like");
        assert!(link_node.is_symlink);
        assert!(link_node.counts_toward_unique);
        assert!(link_node.is_symlink);

        // Rule 2: nothing from the target of the symlink appears anywhere.
        let dumped = format!("{result:?}");
        assert!(!dumped.contains("hidden-target"));

        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn denied_dirs_become_gaps_and_siblings_continue() {
        let tree = TempTree::new("denied");
        tree.dir("locked");
        tree.file_with_size("locked/secret.txt", 100);
        tree.file_with_size("visible.txt", 2_000);

        let locked = tree.0.join("locked");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("chmod");

        // Running as root defeats chmod-based denial; skip rather than lie.
        if fs::read_dir(&locked).is_ok() {
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("restore perms");
            return;
        }

        let result = quiet_scan(&default_opts(tree.0.clone()));
        assert_eq!(result.root.unknown_gaps, 1);
        assert_eq!(result.gaps.len(), 1);
        assert_eq!(result.gaps[0].status, GapStatus::PermissionDenied);

        // Rule 11: sibling content continues.
        assert!(file_by_name(&result.root, "visible.txt").is_some());
        // Rule 12: denied subtree is unknown, not measured zero.
        assert_eq!(result.root.logical_bytes, 2_000);

        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("cleanup chmod");
    }

    #[test]
    fn unicode_names_and_deep_nesting_survive() {
        let tree = TempTree::new("unicode");
        let deep_rel = (0..40)
            .map(|i| format!("lvl-{i}"))
            .collect::<Vec<_>>()
            .join("/");
        tree.file_with_size(&format!("{deep_rel}/🦀-cache-file"), 30);

        let result = quiet_scan(&default_opts(tree.0.clone()));
        assert_eq!(result.root.folded_files, 1);
        assert_eq!(result.root.directories, 40);
        assert_eq!(result.root.logical_bytes, 30);
    }

    #[test]
    fn preserved_prefix_promotes_small_fresh_file() {
        let tree = TempTree::new("preserved");
        tree.dir(".npm-cache");
        tree.file_with_size(".npm-cache/tiny.json", 12);

        let mut opts = default_opts(tree.0.clone());
        opts.preserve_prefixes = vec![tree.0.join(".npm-cache")];
        let result = quiet_scan(&opts);

        // The promoted file lives inside the preserved directory.
        let cache_dir = dir_child(&result.root, ".npm-cache").expect("dir");
        assert!(file_by_name(cache_dir, "tiny.json").is_some());
        assert_eq!(result.root.folded_files, 0);
    }

    #[test]
    fn cancellation_returns_partial_consistent_tree() {
        let tree = TempTree::new("cancel");
        tree.dir("a");
        tree.dir("b");
        tree.file_with_size("a/x", 10);
        tree.file_with_size("b/y", 10);

        let cancel = AtomicBool::new(true); // cancelled before we even start
        let result =
            run_scan(&default_opts(tree.0.clone()), &cancel, &mut |_| {}).expect("partial scan ok");
        assert!(result.cancelled);
        assert!(result.root.logical_bytes <= 20);
    }

    #[test]
    fn nested_stored_cancellation_persists_unfinished_parent_rows() {
        let tree = TempTree::new("stored-nested-cancel");
        tree.file_with_size("first/second/third/item.bin", 2_000);
        let root_path = canonicalize_existing_path(&tree.0).expect("canonical root");
        let opts = default_opts(root_path.clone());

        let memory_cancel = AtomicBool::new(false);
        let memory = run_scan(&opts, &memory_cancel, &mut |progress| {
            if progress.entries_seen >= 3 {
                memory_cancel.store(true, Ordering::Relaxed);
            }
        })
        .expect("memory cancellation");
        assert!(memory.cancelled);
        assert!(memory
            .authorization_items
            .iter()
            .all(|item| item.kind == ItemKind::File));

        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("nested-cancel.sqlite3");
        let store_cancel = AtomicBool::new(false);
        let stored = run_scan_to_store(
            &opts,
            &store_cancel,
            &mut |progress| {
                if progress.entries_seen >= 3 {
                    store_cancel.store(true, Ordering::Relaxed);
                }
            },
            &store_path,
            test_store_quota(),
        )
        .expect("stored cancellation");

        assert!(stored.cancelled);
        assert_same_rollups(&memory.root, &stored.root);
        assert!(stored.root.children.is_empty());

        let connection = Connection::open(&store_path).expect("open store");
        assert_eq!(store_meta(&connection, "complete"), vec![0]);
        assert_eq!(store_meta(&connection, "status"), b"cancelled");
        let paths = [
            root_path.clone(),
            root_path.join("first"),
            root_path.join("first/second"),
            root_path.join("first/second/third"),
            root_path.join("first/second/third/item.bin"),
        ];
        for path in paths {
            let row = stored_row(&connection, &path);
            assert!(!row.deletion_authorized);
            if path != root_path.join("first/second/third/item.bin") {
                assert!(!row.directory_complete);
            }
        }
        assert_eq!(
            stored_row(&connection, &root_path.join("first")).parent_path,
            Some(root_path.to_string_lossy().into_owned())
        );
        assert_eq!(
            stored_row(&connection, &root_path.join("first/second")).parent_path,
            Some(root_path.join("first").to_string_lossy().into_owned())
        );
        assert_eq!(
            stored_row(&connection, &root_path.join("first/second/third")).parent_path,
            Some(
                root_path
                    .join("first/second")
                    .to_string_lossy()
                    .into_owned()
            )
        );
        let authorized: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM entries WHERE deletion_authorized = 1",
                [],
                |row| row.get(0),
            )
            .expect("authorization count");
        assert_eq!(authorized, 0);
    }

    #[test]
    fn invalid_targets_error_cleanly() {
        let missing = default_opts(PathBuf::from("/nonexistent/pangkas/path"));
        assert!(matches!(
            run_scan(&missing, &AtomicBool::new(false), &mut |_| {}),
            Err(ScanError::InvalidTarget { .. })
        ));

        let tree = TempTree::new("notdir");
        let file_target = tree.file_with_size("plain.txt", 5);
        assert!(matches!(
            run_scan(
                &default_opts(file_target),
                &AtomicBool::new(false),
                &mut |_| {}
            ),
            Err(ScanError::InvalidTarget { .. })
        ));
    }

    fn test_store_quota() -> StoreQuota {
        StoreQuota {
            budget_bytes: 64 * 1024 * 1024,
            protected_reserve_bytes: 0,
        }
    }

    fn identity_column(value: Option<u64>) -> Option<Vec<u8>> {
        value.map(u64::to_be_bytes).map(Vec::from)
    }

    #[test]
    fn stored_scan_matches_memory_rollups_and_persists_entry_facts() {
        let tree = TempTree::new("stored-parity");
        let root_path = canonicalize_existing_path(&tree.0).expect("canonical root");
        tree.file_with_size("fresh.tmp", 12);
        tree.file_with_size("old.log", 20);
        tree.set_age_days("old.log", 120);
        tree.file_with_size("large.bin", 2_000);
        let original = tree.file_with_size("hard-original.bin", 2_000);
        let alias = tree.0.join("hard-alias.bin");
        fs::hard_link(&original, &alias).expect("hard link");
        tree.dir("preserved");
        tree.file_with_size("preserved/tiny.cache", 8);
        tree.file_with_size(".npm/_cacache/index.json", 12);

        let outside = TempTree::new("stored-parity-outside");
        outside.file_with_size("not-scanned.txt", 999);
        let symlink = root_path.join("link-to-outside");
        std::os::unix::fs::symlink(&outside.0, &symlink).expect("symlink");

        let mut opts = default_opts(root_path.clone());
        opts.home_path = root_path.to_string_lossy().into_owned();
        opts.preserve_prefixes = vec![root_path.join("preserved"), root_path.join(".npm")];

        let memory = quiet_scan(&opts);
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("parity.sqlite3");
        let stored = run_scan_to_store(
            &opts,
            &AtomicBool::new(false),
            &mut |_| {},
            &store_path,
            test_store_quota(),
        )
        .expect("stored scan");

        assert!(!stored.cancelled);
        assert_same_rollups(&memory.root, &stored.root);
        assert_eq!(memory.entries_seen, stored.entries_seen);
        assert_eq!(memory.policy_skips, stored.policy_skips);
        assert_eq!(memory.gaps, stored.gaps);
        assert_eq!(memory.gap_overflow, stored.gap_overflow);
        assert!(stored.root.children.is_empty());
        assert!(stored.authorization_items.is_empty());

        let connection = Connection::open(&store_path).expect("open store");
        let entry_count: i64 = connection
            .query_row("SELECT COUNT(*) FROM entries", [], |row| row.get(0))
            .expect("entry count");
        assert_eq!(entry_count as u64, stored.entries_seen + 1); // plus root

        let root = stored_row(&connection, &root_path);
        assert_eq!(root.kind, 0);
        assert!(!root.visible);
        assert!(!root.deletion_authorized);
        assert!(root.directory_complete);
        assert_eq!(root.logical_bytes as u64, stored.root.logical_bytes);
        assert_eq!(
            root.allocated_bytes.map(|bytes| bytes as u64),
            stored
                .root
                .allocated_known
                .then_some(stored.root.allocated_bytes)
        );
        assert_eq!(root.notable_files as u64, stored.root.notable_files);
        assert_eq!(root.directories as u64, stored.root.directories);
        assert_eq!(root.folded_files as u64, stored.root.folded_files);
        assert_eq!(root.folded_bytes as u64, stored.root.folded_bytes);
        assert_eq!(root.age0_files as u64, stored.root.age_bands[0].files);
        assert_eq!(root.age0_bytes as u64, stored.root.age_bands[0].bytes);
        assert_eq!(root.age1_files as u64, stored.root.age_bands[1].files);
        assert_eq!(root.age1_bytes as u64, stored.root.age_bands[1].bytes);
        assert_eq!(root.unknown_gaps as u64, stored.root.unknown_gaps);

        let folded = stored_row(&connection, &root_path.join("fresh.tmp"));
        assert_eq!(folded.kind, 1);
        assert!(!folded.visible);
        assert!(folded.deletion_authorized);
        assert_eq!(folded.logical_bytes, 12);
        assert_eq!(folded.cleanup_bytes, 12);
        assert!(folded.counts_toward_unique);
        assert!(!folded.duplicate_link);

        let promoted_row = stored_row(&connection, &root_path.join("preserved/tiny.cache"));
        assert!(promoted_row.visible);
        assert!(promoted_row.deletion_authorized);
        assert_eq!(promoted_row.logical_bytes, 8);
        assert_eq!(
            promoted_row.parent_path,
            Some(root_path.join("preserved").to_string_lossy().into_owned())
        );

        let preserved_dir = stored_row(&connection, &root_path.join("preserved"));
        let preserved_classification = Classifier::new(
            &opts.home_path,
            compile_target_platform(),
            opts.now_epoch_secs as u64,
            opts.stale_secs,
            opts.large_bytes,
        )
        .classify_index(
            &root_path.join("preserved").to_string_lossy(),
            preserved_dir.logical_bytes as u64,
            None,
            true,
        );
        assert_eq!(
            preserved_dir.verdict,
            verdict_code(if preserved_classification.verdict_safe {
                "safe"
            } else {
                "review"
            })
        );
        assert_eq!(preserved_dir.large, preserved_classification.large);
        assert_eq!(preserved_dir.stale, preserved_classification.stale);

        let npm_row = stored_row(&connection, &root_path.join(".npm/_cacache/index.json"));
        let npm_classification = Classifier::new(
            &opts.home_path,
            compile_target_platform(),
            opts.now_epoch_secs as u64,
            opts.stale_secs,
            opts.large_bytes,
        )
        .classify(
            &root_path.join(".npm/_cacache/index.json").to_string_lossy(),
            12,
            Some(NOW),
            false,
        );
        assert_eq!(npm_row.verdict, verdict_code(&npm_classification.verdict));
        assert_eq!(npm_row.large, npm_classification.flags.large);
        assert_eq!(npm_row.stale, npm_classification.flags.stale);

        let old = file_by_name(&memory.root, "old.log").expect("old file");
        let old_info = walker::read_file_info(&old.path).expect("old file info");
        let old_row = stored_row(&connection, &old.path);
        assert!(old_row.visible);
        assert!(old_row.stale);
        assert_eq!(
            old_row.metadata_kind,
            metadata_kind_code(old_info.metadata_identity.kind)
        );
        assert_eq!(
            old_row.metadata_bytes as u64,
            old_info.metadata_identity.metadata_bytes
        );
        assert_eq!(old_row.modified_secs, old_info.metadata_identity.modified.0);
        assert_eq!(
            old_row.modified_nanos,
            old_info.metadata_identity.modified.1
        );
        assert_eq!(
            old_row.changed_secs,
            old_info.metadata_identity.changed_or_created.0
        );
        assert_eq!(
            old_row.changed_nanos,
            old_info.metadata_identity.changed_or_created.1
        );
        let (device, inode, file_id) = object_identity_columns(&old_info.metadata_identity);
        assert_eq!(old_row.object_device, identity_column(device));
        assert_eq!(old_row.object_inode, identity_column(inode));
        assert_eq!(old_row.object_file_id, file_id);

        let link_a = stored_row(&connection, &root_path.join("hard-original.bin"));
        let link_b = stored_row(&connection, &root_path.join("hard-alias.bin"));
        assert_ne!(link_a.duplicate_link, link_b.duplicate_link);
        assert_ne!(link_a.counts_toward_unique, link_b.counts_toward_unique);
        assert_eq!(link_a.object_device, link_b.object_device);
        assert_eq!(link_a.object_inode, link_b.object_inode);
        assert_eq!(link_a.cleanup_bytes + link_b.cleanup_bytes, 2_000);
        let hardlink_identity_count: i64 = connection
            .query_row("SELECT COUNT(*) FROM hardlink_identities", [], |row| {
                row.get(0)
            })
            .expect("hardlink identity count");
        assert_eq!(hardlink_identity_count, 1);
        let hardlink_platform: String = connection
            .query_row(
                "SELECT platform FROM hardlink_identities LIMIT 1",
                [],
                |row| row.get(0),
            )
            .expect("hardlink platform");
        assert_eq!(hardlink_platform, compile_target_platform());

        let symlink_row = stored_row(&connection, &symlink);
        assert!(symlink_row.is_symlink);
        assert_eq!(symlink_row.metadata_kind, 2);
        assert!(symlink_row.deletion_authorized);

        assert_eq!(store_meta(&connection, "complete"), vec![1]);
        assert_eq!(store_meta(&connection, "status"), b"complete");
        assert_eq!(
            store_meta(&connection, "entries_seen"),
            stored.entries_seen.to_string().into_bytes()
        );
    }

    #[test]
    fn stored_scan_keeps_completed_children_out_of_memory() {
        let tree = TempTree::new("stored-bounded");
        tree.dir("files");
        let root_path = canonicalize_existing_path(&tree.0).expect("canonical root");
        for index in 0..256 {
            tree.file_with_size(&format!("files/file-{index:04}.bin"), 2_000);
        }

        let mut opts = default_opts(root_path.clone());
        opts.large_bytes = 1;
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("bounded.sqlite3");
        let result = run_scan_to_store(
            &opts,
            &AtomicBool::new(false),
            &mut |_| {},
            &store_path,
            test_store_quota(),
        )
        .expect("stored scan");

        assert!(result.root.children.is_empty());
        assert!(result.authorization_items.is_empty());
        assert_eq!(result.root.notable_files, 256);
        assert_eq!(result.root.directories, 1);

        let connection = Connection::open(&store_path).expect("open store");
        let stored_files: i64 = connection
            .query_row("SELECT COUNT(*) FROM entries WHERE kind = 1", [], |row| {
                row.get(0)
            })
            .expect("file count");
        assert_eq!(stored_files, 256);
        assert_eq!(
            stored_row(&connection, &root_path.join("files")).logical_bytes,
            256 * 2_000
        );
    }

    #[test]
    fn parallel_store_workers_deduplicate_hardlinks_across_frontier_tasks() {
        let tree = TempTree::new("stored-parallel-hardlinks");
        let original = tree.file_with_size("a/one/two/original.bin", 2_000);
        let alias = tree.0.join("b/one/two/alias.bin");
        fs::create_dir_all(alias.parent().expect("alias parent")).expect("alias directory");
        fs::hard_link(&original, &alias).expect("cross-task hard link");
        let root_path = canonicalize_existing_path(&tree.0).expect("canonical root");
        let opts = default_opts(root_path.clone());
        let memory = quiet_scan(&opts);
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("parallel-hardlinks.sqlite3");
        let stored = run_scan_to_store(
            &opts,
            &AtomicBool::new(false),
            &mut |_| {},
            &store_path,
            test_store_quota(),
        )
        .expect("stored scan");

        assert_same_rollups(&memory.root, &stored.root);
        assert_eq!(stored.root.logical_bytes, 2_000);
        let connection = Connection::open(&store_path).expect("open store");
        let original_row = stored_row(&connection, &root_path.join("a/one/two/original.bin"));
        let alias_row = stored_row(&connection, &root_path.join("b/one/two/alias.bin"));
        assert_ne!(original_row.duplicate_link, alias_row.duplicate_link);
        assert_ne!(
            original_row.counts_toward_unique,
            alias_row.counts_toward_unique
        );
        assert_eq!(original_row.object_device, alias_row.object_device);
        assert_eq!(original_row.object_inode, alias_row.object_inode);
        assert_eq!(original_row.cleanup_bytes + alias_row.cleanup_bytes, 2_000);
        let hardlink_identity_count: i64 = connection
            .query_row("SELECT COUNT(*) FROM hardlink_identities", [], |row| {
                row.get(0)
            })
            .expect("hardlink identity count");
        assert_eq!(hardlink_identity_count, 1);
        let cleanup_bytes: i64 = connection
            .query_row(
                "SELECT COALESCE(SUM(cleanup_bytes), 0) FROM entries WHERE kind = 1",
                [],
                |row| row.get(0),
            )
            .expect("file cleanup bytes");
        assert_eq!(cleanup_bytes, 2_000);
    }

    #[test]
    fn parallel_store_workers_share_one_global_entry_budget() {
        let tree = TempTree::new("stored-parallel-budget");
        for branch in ["a", "b"] {
            for index in 0..8 {
                tree.file_with_size(&format!("{branch}/one/two/file-{index}.bin"), 2_000);
            }
        }
        let root_path = canonicalize_existing_path(&tree.0).expect("canonical root");
        let mut opts = default_opts(root_path);
        opts.max_entries = 8;
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("parallel-budget.sqlite3");
        let stored = run_scan_to_store(
            &opts,
            &AtomicBool::new(false),
            &mut |_| {},
            &store_path,
            test_store_quota(),
        )
        .expect("bounded stored scan");

        assert!(stored.cancelled);
        assert_eq!(stored.entries_seen, 8);
        let connection = Connection::open(&store_path).expect("open store");
        assert_eq!(store_meta(&connection, "status"), b"cancelled");
        assert_eq!(store_meta(&connection, "complete"), vec![0]);
    }

    #[test]
    fn empty_parallel_tasks_do_not_consume_the_global_entry_budget() {
        let tree = TempTree::new("stored-parallel-empty-budget");
        tree.dir("a/one/two");
        tree.dir("b/one/two");
        let root_path = canonicalize_existing_path(&tree.0).expect("canonical root");
        let mut opts = default_opts(root_path);
        opts.max_entries = 6;
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("parallel-empty-budget.sqlite3");
        let stored = run_scan_to_store(
            &opts,
            &AtomicBool::new(false),
            &mut |_| {},
            &store_path,
            test_store_quota(),
        )
        .expect("bounded stored scan");

        assert!(!stored.cancelled);
        assert_eq!(stored.entries_seen, 6);
        let connection = Connection::open(&store_path).expect("open store");
        assert_eq!(store_meta(&connection, "status"), b"complete");
        assert_eq!(store_meta(&connection, "complete"), vec![1]);
    }

    #[test]
    #[ignore = "creates 20,000 files to provide a low-memory scan receipt"]
    fn large_flat_stored_scan_returns_a_constant_size_result() {
        let entries = std::env::var("PANGKAS_SCAN_STRESS_ENTRIES")
            .map(|value| value.parse::<u64>().expect("positive stress entry count"))
            .unwrap_or(20_000);
        let tree = TempTree::new("stored-large-flat");
        let root_path = canonicalize_existing_path(&tree.0).expect("canonical root");
        for index in 0..entries {
            tree.file_with_size(&format!("file-{index:05}.bin"), 1);
        }

        let mut opts = default_opts(root_path.clone());
        opts.large_bytes = 1;
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("large-flat.sqlite3");
        let scan_started = Instant::now();
        let result = run_scan_to_store(
            &opts,
            &AtomicBool::new(false),
            &mut |_| {},
            &store_path,
            StoreQuota {
                budget_bytes: 128 * 1024 * 1024,
                protected_reserve_bytes: 0,
            },
        )
        .expect("stored scan");
        let total_scan_ms = scan_started.elapsed().as_millis();

        let store_bytes = fs::metadata(&store_path).expect("store metadata").len();
        eprintln!(
            "stored scan receipt: {} entries in {} ms engine time and {} ms wall time, {} store bytes",
            result.entries_seen, result.duration_ms, total_scan_ms, store_bytes
        );

        assert_eq!(result.entries_seen, entries);
        assert!(result.root.children.is_empty());
        assert!(result.authorization_items.is_empty());
        assert_eq!(result.root.notable_files, entries);

        let connection = Connection::open(&store_path).expect("open store");
        let stored_files: i64 = connection
            .query_row("SELECT COUNT(*) FROM entries WHERE kind = 1", [], |row| {
                row.get(0)
            })
            .expect("file count");
        assert_eq!(stored_files, i64::try_from(entries).expect("entry count"));
    }

    #[test]
    fn cancelled_stored_scan_is_partial_and_revokes_authority() {
        let tree = TempTree::new("stored-cancel");
        let root_path = canonicalize_existing_path(&tree.0).expect("canonical root");
        for index in 0..32 {
            tree.file_with_size(&format!("file-{index:02}.bin"), 2_000);
        }
        let opts = default_opts(root_path.clone());
        let cancel = AtomicBool::new(true);
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("cancelled.sqlite3");
        let result =
            run_scan_to_store(&opts, &cancel, &mut |_| {}, &store_path, test_store_quota())
                .expect("cancelled scan is a result");

        assert!(result.cancelled);
        assert!(result.root.children.is_empty());
        assert!(result.authorization_items.is_empty());

        let connection = Connection::open(&store_path).expect("open store");
        assert_eq!(store_meta(&connection, "complete"), vec![0]);
        assert_eq!(store_meta(&connection, "status"), b"cancelled");
        let authorized: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM entries WHERE deletion_authorized = 1",
                [],
                |row| row.get(0),
            )
            .expect("authorization count");
        assert_eq!(authorized, 0);
        assert!(!stored_row(&connection, &root_path).deletion_authorized);
    }

    #[test]
    fn quota_failure_leaves_a_failed_non_authorizing_store() {
        let tree = TempTree::new("stored-quota");
        tree.file_with_size("large.bin", 2_000);
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("quota.sqlite3");
        let result = run_scan_to_store(
            &default_opts(tree.0.clone()),
            &AtomicBool::new(false),
            &mut |_| {},
            &store_path,
            StoreQuota {
                budget_bytes: 1,
                protected_reserve_bytes: 0,
            },
        );

        assert!(matches!(result, Err(ScanError::Store { .. })));
        let connection = Connection::open(&store_path).expect("open failed store");
        assert_eq!(store_meta(&connection, "complete"), vec![0]);
        assert_eq!(store_meta(&connection, "status"), b"failed");
        let authorized: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM entries WHERE deletion_authorized = 1",
                [],
                |row| row.get(0),
            )
            .expect("authorization count");
        assert_eq!(authorized, 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn stored_scan_matches_memory_policy_gaps() {
        let tree = TempTree::new("stored-policy");
        let root_path = canonicalize_existing_path(&tree.0).expect("canonical root");
        tree.file_with_size("visible.txt", 2_000);
        tree.file_with_size("Library/CloudStorage/remote.dat", 2_000);
        let mut opts = default_opts(root_path.clone());
        opts.home_path = root_path.to_string_lossy().into_owned();
        let memory = quiet_scan(&opts);
        let store_dir = tempdir().expect("store directory");
        let store_path = store_dir.path().join("policy.sqlite3");
        let stored = run_scan_to_store(
            &opts,
            &AtomicBool::new(false),
            &mut |_| {},
            &store_path,
            test_store_quota(),
        )
        .expect("stored scan");

        assert_same_rollups(&memory.root, &stored.root);
        assert_eq!(memory.gaps, stored.gaps);
        assert_eq!(memory.policy_skips, 1);
        assert_eq!(stored.policy_skips, 1);

        let connection = Connection::open(&store_path).expect("open store");
        assert_eq!(store_meta(&connection, "complete"), vec![1]);
        assert_eq!(store_meta(&connection, "status"), b"complete");
        let gap_count: i64 = connection
            .query_row("SELECT COUNT(*) FROM gaps WHERE status = 2", [], |row| {
                row.get(0)
            })
            .expect("gap count");
        assert_eq!(gap_count, 1);
        let snapshot = results::ScanResultStore::open(&store_path)
            .expect("open result store")
            .initial("policy-scan")
            .expect("prepare result snapshot");
        assert_eq!(snapshot.policy_skips, 1);
        assert_eq!(snapshot.unknown_gap_total, 1);
        let visible = stored_row(&connection, &root_path.join("visible.txt"));
        assert!(visible.visible);
        assert!(visible.deletion_authorized);
        let library = stored_row(&connection, &root_path.join("Library"));
        assert!(library.visible);
        assert!(!library.directory_complete);
        assert!(!library.deletion_authorized);
        assert!(!stored_row(&connection, &root_path).deletion_authorized);
        let excluded_count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM entries WHERE path LIKE ?1",
                ["%/CloudStorage/%".to_string()],
                |row| row.get(0),
            )
            .expect("excluded entry count");
        assert_eq!(excluded_count, 0);
    }

    #[test]
    fn stored_scan_excludes_its_own_active_scans_directory() {
        let app_id = crate::app_identity::APP_IDENTIFIER;
        let tree = TempTree::new("self-exclude");
        tree.file_with_size("Library/Caches/pip/wheel.whl", 1_500);
        tree.file_with_size(&format!("Library/Caches/{app_id}/scans/old.sqlite"), 9_000);
        let root_path = canonicalize_existing_path(&tree.0).expect("canonical root");
        let store_path = root_path.join(format!("Library/Caches/{app_id}/scans/active.sqlite"));
        let mut opts = default_opts(root_path.clone());
        opts.home_path = root_path.to_string_lossy().into_owned();

        let stored = run_scan_to_store(
            &opts,
            &AtomicBool::new(false),
            &mut |_| {},
            &store_path,
            test_store_quota(),
        )
        .expect("stored scan");

        assert_eq!(stored.root.logical_bytes, 1_500);
        assert!(stored.policy_skips >= 1);

        let connection = Connection::open(&store_path).expect("open store");
        let self_rows: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM entries WHERE path LIKE ?1",
                [format!("%/{app_id}/scans%")],
                |row| row.get(0),
            )
            .expect("self store entry count");
        assert_eq!(self_rows, 0);
        assert!(
            stored_row(&connection, &root_path.join("Library/Caches/pip/wheel.whl"))
                .deletion_authorized
        );
        assert!(
            !stored_row(
                &connection,
                &root_path.join(format!("Library/Caches/{app_id}"))
            )
            .deletion_authorized
        );
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_sibling_paths_disambiguate_uniquely_and_block_deletion() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let tree = TempTree::new("non-utf8");
        let root_path = tree.0.clone();
        let store_path = root_path.join("non-utf8.sqlite");
        let opts = default_opts(root_path.clone());
        let platform = compile_target_platform();
        let classifier = Classifier::new(
            &opts.home_path,
            platform,
            opts.now_epoch_secs.max(0) as u64,
            opts.stale_secs,
            opts.large_bytes,
        );

        let mut store =
            ScanStore::create(store_path.clone(), test_store_quota()).expect("create store");
        store
            .set_scan_context(
                &stored_path_cow(&opts.target),
                &opts.home_path,
                platform,
                opts.now_epoch_secs,
                opts.stale_secs,
                opts.large_bytes,
            )
            .expect("scan context");

        let root_identity = authority::MetadataIdentity {
            kind: authority::MetadataKind::Dir,
            metadata_bytes: 0,
            modified: (1_700_000_000, 0),
            changed_or_created: (1_700_000_000, 0),
            object: Some(authority::ObjectIdentity::Unix {
                device: 1,
                inode: 1,
            }),
        };
        let dir_ff = root_path.join(OsStr::from_bytes(b"dir_\xff"));
        let dir_fe = root_path.join(OsStr::from_bytes(b"dir_\xfe"));
        let bad_ff = root_path.join(OsStr::from_bytes(b"bad_\xff"));
        let bad_fe = root_path.join(OsStr::from_bytes(b"bad_\xfe"));
        let child_ff = dir_ff.join("child.log");
        let child_fe = dir_fe.join("child.log");

        // Record root, two colliding non-UTF-8 files, and two colliding non-UTF-8
        // directories each containing a valid UTF-8 `child.log`.
        let make_file = |path: PathBuf, inode: u64| walker::FileInfo {
            path,
            logical_bytes: 2_048,
            allocated_bytes: Some(4_096),
            modified_epoch: 1_700_000_000,
            accessed_epoch: Some(1_700_000_000),
            is_symlink: false,
            is_dir: false,
            hardlink_count: Some(1),
            object_identity: None,
            metadata_identity: authority::MetadataIdentity {
                kind: authority::MetadataKind::File,
                metadata_bytes: 2_048,
                modified: (1_700_000_000, 0),
                changed_or_created: (1_700_000_000, 0),
                object: Some(authority::ObjectIdentity::Unix { device: 1, inode }),
            },
        };
        let dir_node = |path: &Path| {
            let mut node = DirNode::empty(path.to_path_buf());
            node.logical_bytes = 2_048;
            node.allocated_bytes = 4_096;
            node.notable_files = 1;
            node
        };

        with_prepared_directory_entry(
            &classifier,
            1,
            None,
            &root_path,
            None,
            None,
            1,
            &dir_node(&root_path),
            &root_identity,
            true,
            true,
            |entry| store.insert_entry(entry),
        )
        .expect("root");
        for (seq, (file_path, inode)) in [(bad_ff.clone(), 10), (bad_fe.clone(), 11)]
            .into_iter()
            .enumerate()
        {
            let info = make_file(file_path, inode);
            with_prepared_file_entry(
                &classifier,
                1,
                &root_path,
                None,
                (seq as u64) + 2,
                &info,
                false,
                true,
                true,
                false,
                |entry| store.insert_entry(entry),
            )
            .expect("non-utf8 sibling file");
        }
        for (dir_id, seq_base, dir_path, child_path, inode) in [
            (2_i64, 10_u64, &dir_ff, &child_ff, 20_u64),
            (3_i64, 20_u64, &dir_fe, &child_fe, 21_u64),
        ] {
            with_prepared_directory_entry(
                &classifier,
                dir_id,
                Some(1),
                dir_path,
                Some(&root_path),
                None,
                seq_base,
                &dir_node(dir_path),
                &root_identity,
                true,
                false,
                |entry| store.insert_entry(entry),
            )
            .expect("non-utf8 dir");
            let info = make_file(child_path.clone(), inode);
            with_prepared_file_entry(
                &classifier,
                dir_id,
                dir_path,
                None,
                seq_base + 1,
                &info,
                false,
                true,
                true,
                false,
                |entry| store.insert_entry(entry),
            )
            .expect("child inside non-utf8 dir");
        }

        let mut summary = ScanSummary::default();
        store
            .finalize(ScanCompletion::Complete, &mut summary, Instant::now())
            .expect("finalize must succeed without UNIQUE collisions on non-UTF-8 paths");
        drop(store);

        let connection = Connection::open(&store_path).expect("open store");
        let count: i64 = connection
            .query_row("SELECT COUNT(*) FROM entries", [], |row| row.get(0))
            .expect("entry count");
        assert_eq!(count, 7);

        let authorized_non_utf8: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM entries WHERE visible = 1 AND (deletion_authorized = 1 OR permanent_safe = 1)",
                [],
                |row| row.get(0),
            )
            .expect("authorized non-utf8 count");
        assert_eq!(
            authorized_non_utf8, 0,
            "non-UTF-8 entries and their descendants must never be authorized for deletion"
        );

        let child_parent: String = connection
            .query_row(
                "SELECT parent_path FROM entries WHERE path = ?1",
                [stored_path_cow(&child_ff).as_ref()],
                |row| row.get(0),
            )
            .expect("child parent_path");
        assert_eq!(child_parent, stored_path_cow(&dir_ff).as_ref());

        // Also exercise full filesystem walking when the host FS accepts raw
        // non-UTF-8 filenames (Linux ext4/tmpfs/xfs; APFS returns EILSEQ).
        let fs_dir = TempTree::new("non-utf8-fs");
        let fs_ff = fs_dir.0.join(OsStr::from_bytes(b"bad_\xff"));
        let fs_fe = fs_dir.0.join(OsStr::from_bytes(b"bad_\xfe"));
        if fs::write(&fs_ff, vec![b'a'; 1_024]).is_ok()
            && fs::write(&fs_fe, vec![b'b'; 2_048]).is_ok()
        {
            let fs_store_dir = TempTree::new("non-utf8-fs-store");
            let fs_store = fs_store_dir.0.join("fs-non-utf8.sqlite");
            let fs_opts = default_opts(fs_dir.0.clone());
            let stored = run_scan_to_store(
                &fs_opts,
                &AtomicBool::new(false),
                &mut |_| {},
                &fs_store,
                test_store_quota(),
            )
            .expect("real filesystem scan with non-UTF-8 siblings must succeed");
            assert_eq!(stored.root.logical_bytes, 3_072);
        }
    }

    // ---- property test: generated trees vs naive reference totals ----

    use proptest::prelude::*;

    proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(32))]

        #[test]
        fn random_trees_match_naive_reference_totals(
            files in prop::collection::vec(
                (1usize..1_500usize, -10i64..190),
                0..24,
            ),
        ) {
            let tree = TempTree::new("prop");
            let mut expected_total: u64 = 0;
            let mut expected_notable: u64 = 0;
            let mut expected_folded: u64 = 0;

            for (index, (size, age_days)) in files.iter().enumerate() {
                let rel = format!("d{}/f{index}.bin", index % 3);
                tree.file_with_size(&rel, *size);
                tree.set_age_days(&rel, *age_days);
                expected_total += *size as u64;
                let notable = (*size as u64) >= LARGE_BYTES
                    || (*age_days * DAY) >= STALE_SECS as i64;
                if notable {
                    expected_notable += 1;
                } else {
                    expected_folded += 1;
                }
            }

            let result = quiet_scan(&default_opts(tree.0.clone()));
            assert_eq!(
                result.root.logical_bytes,
                expected_total,
                "totals diverge from naive reference"
            );
            assert_eq!(result.root.notable_files, expected_notable);
            assert_eq!(result.root.folded_files, expected_folded);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn non_utf8_scan_root_remains_queryable_in_result_store() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt as _;
        let base = tempfile::tempdir().expect("tempdir");
        let bad_root = base.path().join(OsStr::from_bytes(b"root-\xff-dir"));
        fs::create_dir(&bad_root).expect("create non-utf8 root");
        fs::write(bad_root.join("ok.bin"), vec![1_u8; 64]).expect("write child");

        let store_path = base.path().join("non-utf8-root.sqlite");
        let opts = default_opts(bad_root);
        let cancel = AtomicBool::new(false);
        run_scan_to_store(
            &opts,
            &cancel,
            &mut |_| {},
            &store_path,
            StoreQuota {
                budget_bytes: 64 * 1024 * 1024,
                protected_reserve_bytes: 0,
            },
        )
        .expect("scan succeeds");

        let store = super::results::ScanResultStore::open(&store_path).expect("open store");
        let snapshot = store
            .initial("test-non-utf8")
            .expect("initial snapshot succeeds");
        assert!(snapshot.treemap.root_path.contains("[non-utf8:"));
    }
}

/// Regression for BOTH user reports ("stuck forever", "cancel didn't work")
/// verified against the REAL root volume: a hard entry limit forces
/// termination in seconds, and the result is marked cancelled.
#[cfg(all(test, unix))]
mod whole_volume_limit_tests {
    use super::*;

    #[test]
    #[ignore = "walks the real root volume; finishes in seconds"]
    fn whole_volume_limit_terminates() {
        let target = PathBuf::from("/");
        if !target.is_dir() {
            return;
        }
        let opts = ScanOptions {
            target,
            stale_secs: 90 * 86_400,
            large_bytes: 100 * 1024 * 1024,
            preserve_prefixes: Vec::new(),
            home_path: std::env::var("HOME").unwrap_or_default(),
            now_epoch_secs: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64,
            max_entries: 20_000,
        };
        let cancel = AtomicBool::new(false);

        let outcome = run_scan(&opts, &cancel, &mut |_| {}).expect("root is listable");

        assert!(
            outcome.cancelled,
            "entry limit must mark the result cancelled"
        );
        assert!(
            outcome.entries_seen >= 20_000,
            "limit reached before stop: {} entries",
            outcome.entries_seen
        );
    }
}
