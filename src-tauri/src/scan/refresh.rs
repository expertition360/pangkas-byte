//! Incremental subtree refresh for completed SQLite scan stores.
//!
//! After cleanup or restore mutates a bounded set of paths inside a previously
//! completed scan, this module updates only the affected items and ancestor
//! directory rollups inside one SQLite transaction instead of re-walking the
//! entire target volume. Any ambiguous or cross-cutting condition (hardlinked
//! items, stale store clock, changed runtime classifier overrides or running
//! owners, missing parent coverage, policy/mount boundary inside a restored
//! subtree, or >256 changed paths) declines cleanly with
//! [`SubtreeRefreshOutcome::NeedsFullRescan`] and leaves the existing store
//! untouched so the caller falls back to a full scan.

use super::authority::{canonicalize_existing_path, read_metadata_identity, MetadataKind};
use super::classifier::{Classifier, DirClassContext, RuntimeClassifierConfig};
use super::fold::{self, PreserveState};
use super::model::{
    DirNode, SUBTREE_MASK_HAS_CHILD, SUBTREE_MASK_LARGE, SUBTREE_MASK_REVIEW, SUBTREE_MASK_SAFE,
    SUBTREE_MASK_STALE,
};
use super::mounts::MountContext;
use super::store::{
    execute_insert_entry, read_meta, sql_i64, INSERT_ENTRY_SQL, PADDED_U64_WIDTH,
    PRESERVE_PREFIXES_META_KEY, RUNTIME_CLASSIFIER_META_KEY, STALE_SELECTION_RECEIPT_BYTES_KEY,
    STALE_SELECTION_RECEIPT_COUNT_KEY, STALE_SELECTION_RECEIPT_FOLDERS_KEY,
    STALE_SELECTION_RECEIPT_VERSION, STALE_SELECTION_RECEIPT_VERSION_KEY, SUBTREE_MASK_VALID_KEY,
};
use super::walker::{self, DirectoryObservation, DirectoryReader};
use super::{
    active_policy_exclusions_with_extra, compile_target_platform, identity_columns,
    normalize_scan_options, store_self_exclusions, with_prepared_directory_entry,
    with_prepared_file_entry, ScanOptions,
};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Upper bound on individual changed paths handled by incremental refresh.
/// Larger bulk mutations fall back to a full scan.
pub const MAX_INCREMENTAL_REFRESH_PATHS: usize = 256;

/// Maximum age difference (in seconds) between the existing store's clock and
/// the current wall clock before forcing a full rescan so staleness flags
/// refresh accurately across untouched files.
const MAX_CLOCK_DRIFT_SECS: i64 = 3_600;

/// Result of attempting an in-place incremental refresh over one scan store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubtreeRefreshOutcome {
    /// The existing SQLite store was atomically updated in place.
    Refreshed,
    /// Incremental refresh declined safely; the old store was rolled back and
    /// left intact so the caller can fall back to a full scan.
    NeedsFullRescan(String),
}

#[derive(Debug, Clone, Copy)]
struct RefreshCounters {
    entries_seen: i64,
    total: i64,
    safe: i64,
    review: i64,
    large: i64,
    stale: i64,
    stale_selectable: i64,
    stale_selectable_cleanup_bytes: i64,
    stale_selectable_folders: i64,
}

#[derive(Debug, Clone, Copy)]
struct EntryCountRow {
    kind: i64,
    visible: bool,
    deletion_authorized: bool,
    cleanup_bytes: i64,
    verdict_safe: bool,
    large: bool,
    stale: bool,
}

impl RefreshCounters {
    fn apply_row(
        &mut self,
        row: EntryCountRow,
        sign: i64,
        adjust_entries_seen: bool,
    ) -> Result<(), String> {
        if adjust_entries_seen {
            self.entries_seen = checked_adjust(self.entries_seen, sign, "entries_seen")?;
        }
        if !row.visible {
            return Ok(());
        }
        self.total = checked_adjust(self.total, sign, "result_total")?;
        if row.verdict_safe {
            self.safe = checked_adjust(self.safe, sign, "result_safe")?;
        } else {
            self.review = checked_adjust(self.review, sign, "result_review")?;
        }
        if row.large {
            self.large = checked_adjust(self.large, sign, "result_large")?;
        }
        if row.stale {
            self.stale = checked_adjust(self.stale, sign, "result_stale")?;
            if row.deletion_authorized {
                self.stale_selectable =
                    checked_adjust(self.stale_selectable, sign, "stale_selectable")?;
                let bytes_delta = row
                    .cleanup_bytes
                    .checked_mul(sign)
                    .ok_or_else(|| "stale cleanup bytes delta overflow".to_owned())?;
                self.stale_selectable_cleanup_bytes = checked_adjust(
                    self.stale_selectable_cleanup_bytes,
                    bytes_delta,
                    "stale_selectable_cleanup_bytes",
                )?;
                if row.kind == 0 {
                    self.stale_selectable_folders = checked_adjust(
                        self.stale_selectable_folders,
                        sign,
                        "stale_selectable_folders",
                    )?;
                }
            }
        }
        Ok(())
    }
}

fn checked_adjust(current: i64, delta: i64, label: &str) -> Result<i64, String> {
    let next = current
        .checked_add(delta)
        .ok_or_else(|| format!("incremental refresh counter overflow for {label}"))?;
    if next < 0 {
        return Err(format!(
            "incremental refresh counter underflow for {label}: {current} + {delta}"
        ));
    }
    Ok(next)
}

#[derive(Debug)]
struct StoreContext {
    target: PathBuf,
    platform: String,
    now_epoch_secs: i64,
    stale_secs: u64,
    large_bytes: u64,
    counters: RefreshCounters,
}

enum InternalOutcome {
    Refreshed,
    NeedsFullRescan(String),
}

/// Attempt to update an existing completed scan store in place for the exact
/// paths mutated by cleanup or restore.
pub fn refresh_store_subtrees(
    store_path: &Path,
    changed_paths: &[PathBuf],
    options: &ScanOptions,
    runtime_classifier: &RuntimeClassifierConfig,
) -> Result<SubtreeRefreshOutcome, String> {
    if changed_paths.is_empty() {
        return Ok(SubtreeRefreshOutcome::NeedsFullRescan(
            "no changed paths recorded for incremental refresh".to_owned(),
        ));
    }
    if changed_paths.len() > MAX_INCREMENTAL_REFRESH_PATHS {
        return Ok(SubtreeRefreshOutcome::NeedsFullRescan(format!(
            "changed path count {} exceeds incremental limit {MAX_INCREMENTAL_REFRESH_PATHS}",
            changed_paths.len()
        )));
    }
    let normalized_opts = normalize_scan_options(options).map_err(|error| error.to_string())?;
    let mut connection = Connection::open_with_flags(
        store_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| format!("cannot open scan store for incremental refresh: {error}"))?;
    connection
        .execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = FILE;
             PRAGMA cache_size = -16384;
             PRAGMA mmap_size = 0;",
        )
        .map_err(|error| format!("cannot configure scan store for incremental refresh: {error}"))?;

    let outcome = run_refresh_transaction(
        &mut connection,
        store_path,
        changed_paths,
        &normalized_opts,
        runtime_classifier,
    )?;

    // Checkpoint and clear WAL mode so subsequent read-only pool connections
    // do not see lingering `-wal`/`-shm` sidecars.
    let _ = connection.execute_batch(
        "PRAGMA wal_checkpoint(TRUNCATE);
         PRAGMA journal_mode = DELETE;",
    );

    Ok(match outcome {
        InternalOutcome::Refreshed => SubtreeRefreshOutcome::Refreshed,
        InternalOutcome::NeedsFullRescan(reason) => SubtreeRefreshOutcome::NeedsFullRescan(reason),
    })
}

fn run_refresh_transaction(
    connection: &mut Connection,
    store_path: &Path,
    changed_paths: &[PathBuf],
    options: &ScanOptions,
    runtime_classifier: &RuntimeClassifierConfig,
) -> Result<InternalOutcome, String> {
    connection
        .execute_batch("BEGIN IMMEDIATE;")
        .map_err(|error| format!("cannot begin incremental refresh transaction: {error}"))?;
    let result = refresh_inside_transaction(
        connection,
        store_path,
        changed_paths,
        options,
        runtime_classifier,
    );
    match result {
        Ok(InternalOutcome::Refreshed) => {
            connection.execute_batch("COMMIT;").map_err(|error| {
                format!("cannot commit incremental refresh transaction: {error}")
            })?;
            Ok(InternalOutcome::Refreshed)
        }
        Ok(InternalOutcome::NeedsFullRescan(reason)) => {
            let _ = connection.execute_batch("ROLLBACK;");
            Ok(InternalOutcome::NeedsFullRescan(reason))
        }
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK;");
            Err(error)
        }
    }
}

fn refresh_inside_transaction(
    connection: &Connection,
    store_path: &Path,
    changed_paths: &[PathBuf],
    options: &ScanOptions,
    runtime_classifier: &RuntimeClassifierConfig,
) -> Result<InternalOutcome, String> {
    let Some(mut ctx) = load_and_validate_store_context(connection, options, runtime_classifier)?
    else {
        return Ok(InternalOutcome::NeedsFullRescan(
            "existing scan store is not eligible for incremental refresh".to_owned(),
        ));
    };

    let Some(deduped_paths) = normalize_changed_paths(&ctx.target, changed_paths) else {
        return Ok(InternalOutcome::NeedsFullRescan(
            "changed paths include the scan root or fall outside the scanned target".to_owned(),
        ));
    };

    let has_hardlinks: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM hardlink_identities LIMIT 1)",
            [],
            |row| row.get(0),
        )
        .map_err(|error| error.to_string())?;

    // Resolve every parent directory up front and snapshot `own_gaps` for all
    // ancestors before any subtree deletion alters child `unknown_gaps`.
    let mut parent_info: Vec<(PathBuf, i64, PathBuf)> = Vec::with_capacity(deduped_paths.len());
    let mut dirty_parents: HashMap<i64, PathBuf> = HashMap::new();
    for path in deduped_paths {
        let Some(parent_path) = path.parent() else {
            return Ok(InternalOutcome::NeedsFullRescan(
                "changed path has no parent directory".to_owned(),
            ));
        };
        let parent_text = super::stored_path_cow(parent_path);
        let row: Option<(Option<i64>, i64, i64)> = connection
            .prepare_cached(
                "SELECT dir_id, directory_complete, estimated
                   FROM entries
                  WHERE path = ?1 AND kind = 0
                  LIMIT 1",
            )
            .map_err(|error| error.to_string())?
            .query_row(params![parent_text.as_ref()], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .optional()
            .map_err(|error| error.to_string())?;
        let Some((Some(parent_dir_id), directory_complete, estimated)) = row else {
            return Ok(InternalOutcome::NeedsFullRescan(
                "parent directory is missing from the scan store".to_owned(),
            ));
        };
        if directory_complete == 0 || estimated != 0 {
            return Ok(InternalOutcome::NeedsFullRescan(
                "parent directory has incomplete or estimated scan coverage".to_owned(),
            ));
        }
        let parent_owned = parent_path.to_path_buf();
        dirty_parents.insert(parent_dir_id, parent_owned.clone());
        parent_info.push((path, parent_dir_id, parent_owned));
    }

    let ancestors = collect_ancestors_bottom_up(connection, &dirty_parents)?;
    let mut ancestor_own_gaps: HashMap<i64, u64> = HashMap::with_capacity(ancestors.len());
    for &(ancestor_dir_id, _) in &ancestors {
        let (total_gaps, child_dir_gaps): (i64, i64) = connection
            .prepare_cached(
                "SELECT e.unknown_gaps,
                        COALESCE((SELECT SUM(c.unknown_gaps) FROM entries c WHERE c.parent_id = e.dir_id AND c.kind = 0), 0)
                   FROM entries e
                  WHERE e.dir_id = ?1
                  LIMIT 1",
            )
            .map_err(|error| error.to_string())?
            .query_row(params![ancestor_dir_id], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|error| error.to_string())?;
        let own = u64::try_from(total_gaps.saturating_sub(child_dir_gaps)).unwrap_or(0);
        ancestor_own_gaps.insert(ancestor_dir_id, own);
    }

    let mut next_dir_id: i64 = connection
        .query_row(
            "SELECT COALESCE(MAX(dir_id), 0) + 1 FROM entries",
            [],
            |r| r.get(0),
        )
        .map_err(|error| error.to_string())?;
    let mut next_sequence: u64 = u64::try_from(
        connection
            .query_row(
                "SELECT COALESCE(MAX(sequence), 0) + 1 FROM entries",
                [],
                |r| r.get::<_, i64>(0),
            )
            .map_err(|error| error.to_string())?,
    )
    .map_err(|_| "scan store sequence counter is negative".to_owned())?;

    let classifier = Classifier::with_runtime_config(
        &options.home_path,
        &ctx.platform,
        ctx.now_epoch_secs.max(0) as u64,
        ctx.stale_secs,
        ctx.large_bytes,
        runtime_classifier,
    );
    let mount_ctx = MountContext::for_current_system();
    let self_exclusions = store_self_exclusions(store_path);
    let active_exclusions =
        active_policy_exclusions_with_extra(&ctx.target, &options.home_path, &self_exclusions);

    for (changed_path, parent_dir_id, parent_path) in &parent_info {
        let Some(child_name_os) = changed_path.file_name() else {
            return Ok(InternalOutcome::NeedsFullRescan(
                "changed path has no file name".to_owned(),
            ));
        };
        let child_name = super::stored_component_cow(child_name_os);

        // Step A: remove any existing row (and descendants) for `changed_path`.
        if let Some(reason) = remove_existing_item_subtree(
            connection,
            *parent_dir_id,
            child_name.as_ref(),
            changed_path,
            &ctx.platform,
            has_hardlinks,
            &mut ctx.counters,
        )? {
            return Ok(InternalOutcome::NeedsFullRescan(reason));
        }

        // Step B: inspect disk state of `changed_path`.
        match fs::symlink_metadata(changed_path) {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                // Confirmed deleted from disk.
            }
            Err(error) => {
                return Ok(InternalOutcome::NeedsFullRescan(format!(
                    "cannot inspect refreshed path {changed_path:?}: {error}"
                )));
            }
            Ok(meta) => {
                // Restored or recreated on disk — walk ONLY this item/subtree.
                let mut counters = ctx.counters;
                let refresh_res = insert_refreshed_item(
                    connection,
                    *parent_dir_id,
                    parent_path,
                    changed_path,
                    &meta,
                    options,
                    &ctx,
                    &classifier,
                    &mount_ctx,
                    &active_exclusions,
                    &mut next_dir_id,
                    &mut next_sequence,
                    &mut counters,
                )?;
                ctx.counters = counters;
                if let Some(reason) = refresh_res {
                    return Ok(InternalOutcome::NeedsFullRescan(reason));
                }
            }
        }
    }

    // Step C: refresh MetadataIdentity on every dirty parent directory so
    // deletion authority remains valid for parent directories too.
    for (parent_dir_id, parent_path) in &dirty_parents {
        let Ok(identity) = read_metadata_identity(parent_path) else {
            return Ok(InternalOutcome::NeedsFullRescan(format!(
                "cannot revalidate dirty parent directory {parent_path:?}"
            )));
        };
        if identity.kind != MetadataKind::Dir || identity.object.is_none() {
            return Ok(InternalOutcome::NeedsFullRescan(format!(
                "dirty parent directory changed kind or lost identity: {parent_path:?}"
            )));
        }
        let cols = identity_columns(&identity);
        connection
            .prepare_cached(
                "UPDATE entries
                    SET metadata_kind = ?1,
                        metadata_bytes = ?2,
                        modified_secs = ?3,
                        modified_nanos = ?4,
                        changed_secs = ?5,
                        changed_nanos = ?6,
                        object_device = ?7,
                        object_inode = ?8,
                        object_file_id = ?9
                  WHERE dir_id = ?10",
            )
            .map_err(|error| error.to_string())?
            .execute(params![
                cols.metadata_kind,
                sql_i64(cols.metadata_bytes, "metadata bytes")?,
                cols.modified_secs,
                cols.modified_nanos,
                cols.changed_secs,
                cols.changed_nanos,
                cols.object_device.map(u64::to_be_bytes),
                cols.object_inode.map(u64::to_be_bytes),
                cols.object_file_id.as_deref(),
                parent_dir_id,
            ])
            .map_err(|error| error.to_string())?;
    }

    // Step D: recompute rollups, subtree_mask, and classification bottom-up
    // from the deepest dirty parent up to the scan root.
    let mut root_rollup: Option<RecomputedDirRollup> = None;
    for (ancestor_dir_id, is_root) in ancestors {
        let own_gaps = ancestor_own_gaps
            .get(&ancestor_dir_id)
            .copied()
            .unwrap_or(0);
        let rollup = recompute_ancestor_directory(
            connection,
            ancestor_dir_id,
            is_root,
            own_gaps,
            ctx.now_epoch_secs,
            ctx.stale_secs,
            &classifier,
            &mut ctx.counters,
        )?;
        if is_root {
            root_rollup = Some(rollup);
        }
    }

    let Some(root) = root_rollup else {
        return Err("incremental refresh did not reach scan root directory".to_owned());
    };

    // Step E: publish updated summary metadata and re-validate subtree_mask.
    let gap_count: i64 = connection
        .query_row("SELECT COUNT(*) FROM gaps", [], |row| row.get(0))
        .map_err(|error| error.to_string())?;
    put_meta_u64(
        connection,
        "entries_seen",
        u64::try_from(ctx.counters.entries_seen).map_err(|_| "negative entries_seen")?,
    )?;
    put_meta_u64(
        connection,
        "gap_count",
        u64::try_from(gap_count).map_err(|_| "negative gap_count")?,
    )?;
    put_meta_u64(connection, "root_logical_bytes", root.logical_bytes)?;
    put_meta_u64(
        connection,
        "root_allocated_bytes",
        root.allocated_bytes.unwrap_or(0),
    )?;
    put_meta_bool(
        connection,
        "root_allocated_known",
        root.allocated_bytes.is_some(),
    )?;
    put_meta_u64(connection, "root_notable_files", root.notable_files)?;
    put_meta_u64(connection, "root_directories", root.directories)?;
    put_meta_u64(connection, "root_folded_files", root.folded_files)?;
    put_meta_u64(connection, "root_folded_bytes", root.folded_bytes)?;
    put_meta_u64(connection, "root_age0_files", root.age0_files)?;
    put_meta_u64(connection, "root_age0_bytes", root.age0_bytes)?;
    put_meta_u64(connection, "root_age1_files", root.age1_files)?;
    put_meta_u64(connection, "root_age1_bytes", root.age1_bytes)?;
    put_meta_u64(connection, "root_unknown_gaps", root.unknown_gaps)?;
    put_meta_u64(
        connection,
        "result_total",
        u64::try_from(ctx.counters.total).map_err(|_| "negative result_total")?,
    )?;
    put_meta_u64(
        connection,
        "result_safe",
        u64::try_from(ctx.counters.safe).map_err(|_| "negative result_safe")?,
    )?;
    put_meta_u64(
        connection,
        "result_review",
        u64::try_from(ctx.counters.review).map_err(|_| "negative result_review")?,
    )?;
    put_meta_u64(
        connection,
        "result_large",
        u64::try_from(ctx.counters.large).map_err(|_| "negative result_large")?,
    )?;
    put_meta_u64(
        connection,
        "result_stale",
        u64::try_from(ctx.counters.stale).map_err(|_| "negative result_stale")?,
    )?;
    put_meta_u64_padded(
        connection,
        STALE_SELECTION_RECEIPT_COUNT_KEY,
        u64::try_from(ctx.counters.stale_selectable).map_err(|_| "negative stale_selectable")?,
    )?;
    put_meta_u64_padded(
        connection,
        STALE_SELECTION_RECEIPT_BYTES_KEY,
        u64::try_from(ctx.counters.stale_selectable_cleanup_bytes)
            .map_err(|_| "negative stale_selectable_cleanup_bytes")?,
    )?;
    put_meta_u64_padded(
        connection,
        STALE_SELECTION_RECEIPT_FOLDERS_KEY,
        u64::try_from(ctx.counters.stale_selectable_folders)
            .map_err(|_| "negative stale_selectable_folders")?,
    )?;
    put_meta_u64(
        connection,
        STALE_SELECTION_RECEIPT_VERSION_KEY,
        STALE_SELECTION_RECEIPT_VERSION,
    )?;
    // Re-mark subtree_mask_valid AFTER all UPDATE statements so the safety
    // trigger's invalidation during ancestor updates is cleared atomically.
    put_meta_bool(connection, SUBTREE_MASK_VALID_KEY, true)?;

    Ok(InternalOutcome::Refreshed)
}

fn load_and_validate_store_context(
    connection: &Connection,
    options: &ScanOptions,
    runtime_classifier: &RuntimeClassifierConfig,
) -> Result<Option<StoreContext>, String> {
    let status = meta_text(connection, "status")?;
    let complete = meta_bool(connection, "complete")?;
    let cancelled = meta_bool(connection, "cancelled")?;
    let subtree_mask_valid = meta_bool(connection, SUBTREE_MASK_VALID_KEY).unwrap_or(false);
    if status != "complete" || !complete || cancelled || !subtree_mask_valid {
        return Ok(None);
    }
    let gap_overflow = meta_u64(connection, "gap_overflow")?;
    if gap_overflow > 0 {
        return Ok(None);
    }

    let target = PathBuf::from(meta_text(connection, "target")?);
    let home_path = meta_text(connection, "home_path")?;
    let platform = meta_text(connection, "platform")?;
    let now_epoch_secs = meta_i64(connection, "now_epoch_secs")?;
    let stale_secs = meta_u64(connection, "stale_secs")?;
    let large_bytes = meta_u64(connection, "large_bytes")?;

    if platform != compile_target_platform()
        || target != options.target
        || home_path != options.home_path
        || stale_secs != options.stale_secs
        || large_bytes != options.large_bytes
    {
        return Ok(None);
    }
    if options
        .now_epoch_secs
        .saturating_sub(now_epoch_secs)
        .unsigned_abs()
        >= MAX_CLOCK_DRIFT_SECS as u64
    {
        return Ok(None);
    }

    let stored_runtime = match optional_meta_text(connection, RUNTIME_CLASSIFIER_META_KEY)? {
        Some(encoded) => serde_json::from_str::<RuntimeClassifierConfig>(&encoded).ok(),
        None => Some(RuntimeClassifierConfig::default()),
    };
    if stored_runtime.as_ref() != Some(runtime_classifier) {
        return Ok(None);
    }

    let mut requested_prefixes: Vec<String> = options
        .preserve_prefixes
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    requested_prefixes.sort();
    requested_prefixes.dedup();
    let stored_prefixes = match optional_meta_text(connection, PRESERVE_PREFIXES_META_KEY)? {
        Some(encoded) => serde_json::from_str::<Vec<String>>(&encoded).ok(),
        None => return Ok(None),
    };
    if stored_prefixes.as_ref() != Some(&requested_prefixes) {
        return Ok(None);
    }

    let stale_version = meta_u64(connection, STALE_SELECTION_RECEIPT_VERSION_KEY).unwrap_or(0);
    if stale_version != STALE_SELECTION_RECEIPT_VERSION {
        return Ok(None);
    }

    let counters = RefreshCounters {
        entries_seen: meta_i64(connection, "entries_seen")?,
        total: meta_i64(connection, "result_total")?,
        safe: meta_i64(connection, "result_safe")?,
        review: meta_i64(connection, "result_review")?,
        large: meta_i64(connection, "result_large")?,
        stale: meta_i64(connection, "result_stale")?,
        stale_selectable: meta_i64(connection, STALE_SELECTION_RECEIPT_COUNT_KEY)?,
        stale_selectable_cleanup_bytes: meta_i64(connection, STALE_SELECTION_RECEIPT_BYTES_KEY)?,
        stale_selectable_folders: meta_i64(connection, STALE_SELECTION_RECEIPT_FOLDERS_KEY)?,
    };

    Ok(Some(StoreContext {
        target,
        platform,
        now_epoch_secs,
        stale_secs,
        large_bytes,
        counters,
    }))
}

fn normalize_changed_paths(target: &Path, raw: &[PathBuf]) -> Option<Vec<PathBuf>> {
    let mut normalized = Vec::with_capacity(raw.len());
    for path in raw {
        // Never canonicalize the leaf path itself: if a restored entry is a
        // symlink, following it would point at the symlink target instead of
        // the symlink path inside `target`. Canonicalize only the parent
        // directory and rejoin the leaf name.
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return None;
        };
        let candidate = canonicalize_existing_path(parent)
            .map(|canonical_parent| canonical_parent.join(name))
            .unwrap_or_else(|_| path.clone());
        if candidate == target || !candidate.starts_with(target) {
            return None;
        }
        normalized.push(candidate);
    }
    // Sort shortest-first so ancestor paths absorb redundant descendant paths.
    normalized.sort_by(|a, b| {
        a.components()
            .count()
            .cmp(&b.components().count())
            .then_with(|| a.cmp(b))
    });
    let mut deduped: Vec<PathBuf> = Vec::with_capacity(normalized.len());
    for candidate in normalized {
        if deduped
            .iter()
            .any(|existing| candidate.starts_with(existing))
        {
            continue;
        }
        deduped.push(candidate);
    }
    Some(deduped)
}

fn collect_ancestors_bottom_up(
    connection: &Connection,
    dirty_parents: &HashMap<i64, PathBuf>,
) -> Result<Vec<(i64, bool)>, String> {
    let mut parent_of: HashMap<i64, Option<i64>> = HashMap::new();
    let mut queue: Vec<i64> = dirty_parents.keys().copied().collect();
    while let Some(dir_id) = queue.pop() {
        if parent_of.contains_key(&dir_id) {
            continue;
        }
        let parent_id: Option<i64> = connection
            .prepare_cached("SELECT parent_id FROM entries WHERE dir_id = ?1 LIMIT 1")
            .map_err(|error| error.to_string())?
            .query_row(params![dir_id], |row| row.get(0))
            .optional()
            .map_err(|error| error.to_string())?
            .flatten();
        parent_of.insert(dir_id, parent_id);
        if let Some(pid) = parent_id {
            if !parent_of.contains_key(&pid) {
                queue.push(pid);
            }
        }
    }

    // Compute depth from root for each collected ancestor and sort deepest-first.
    let mut depth_of: HashMap<i64, usize> = HashMap::with_capacity(parent_of.len());
    for &dir_id in parent_of.keys() {
        let mut depth = 0_usize;
        let mut cursor = dir_id;
        while let Some(Some(pid)) = parent_of.get(&cursor) {
            depth += 1;
            cursor = *pid;
            if depth > 65_536 {
                return Err("cycle detected in scan store ancestor chain".to_owned());
            }
        }
        depth_of.insert(dir_id, depth);
    }
    let mut ordered: Vec<(i64, usize, bool)> = depth_of
        .into_iter()
        .map(|(dir_id, depth)| (dir_id, depth, parent_of.get(&dir_id) == Some(&None)))
        .collect();
    ordered.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(ordered
        .into_iter()
        .map(|(dir_id, _, is_root)| (dir_id, is_root))
        .collect())
}

fn remove_existing_item_subtree(
    connection: &Connection,
    parent_dir_id: i64,
    child_name: &str,
    changed_path: &Path,
    platform: &str,
    has_hardlinks: bool,
    counters: &mut RefreshCounters,
) -> Result<Option<String>, String> {
    let existing: Option<(i64, Option<i64>, i64)> = connection
        .prepare_cached(
            "SELECT id, dir_id, kind
               FROM entries
              WHERE parent_id = ?1 AND name = ?2
              LIMIT 1",
        )
        .map_err(|error| error.to_string())?
        .query_row(params![parent_dir_id, child_name], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()
        .map_err(|error| error.to_string())?;
    let Some((row_id, maybe_dir_id, kind)) = existing else {
        return Ok(None);
    };

    struct RemovedRow {
        id: i64,
        counts: EntryCountRow,
        duplicate_link: bool,
        object_device: Option<Vec<u8>>,
        object_inode: Option<Vec<u8>>,
    }

    let rows: Vec<RemovedRow> = if kind == 0 {
        let Some(dir_id) = maybe_dir_id else {
            return Ok(Some(
                "directory entry in store is missing its dir_id".to_owned(),
            ));
        };
        let mut stmt = connection
            .prepare_cached(
                "WITH RECURSIVE sub(id, dir_id, depth) AS (
                     SELECT id, dir_id, 0 FROM entries WHERE dir_id = ?1
                     UNION ALL
                     SELECT e.id, e.dir_id, s.depth + 1
                       FROM entries e
                       JOIN sub s ON e.parent_id = s.dir_id
                      WHERE s.dir_id IS NOT NULL
                        AND s.depth < 1024
                 )
                 SELECT e.id, e.kind, e.visible, e.deletion_authorized, e.cleanup_bytes,
                        e.verdict, e.large, e.stale, e.duplicate_link,
                        e.object_device, e.object_inode
                   FROM entries e
                   JOIN sub s ON e.id = s.id",
            )
            .map_err(|error| error.to_string())?;
        let mapped = stmt
            .query_map(params![dir_id], |row| {
                Ok(RemovedRow {
                    id: row.get(0)?,
                    counts: EntryCountRow {
                        kind: row.get(1)?,
                        visible: row.get::<_, i64>(2)? != 0,
                        deletion_authorized: row.get::<_, i64>(3)? != 0,
                        cleanup_bytes: row.get(4)?,
                        verdict_safe: row.get::<_, i64>(5)? == 1,
                        large: row.get::<_, i64>(6)? != 0,
                        stale: row.get::<_, i64>(7)? != 0,
                    },
                    duplicate_link: row.get::<_, i64>(8)? != 0,
                    object_device: row.get(9)?,
                    object_inode: row.get(10)?,
                })
            })
            .map_err(|error| error.to_string())?;
        mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?
    } else {
        let row = connection
            .prepare_cached(
                "SELECT id, kind, visible, deletion_authorized, cleanup_bytes,
                        verdict, large, stale, duplicate_link,
                        object_device, object_inode
                   FROM entries
                  WHERE id = ?1",
            )
            .map_err(|error| error.to_string())?
            .query_row(params![row_id], |row| {
                Ok(RemovedRow {
                    id: row.get(0)?,
                    counts: EntryCountRow {
                        kind: row.get(1)?,
                        visible: row.get::<_, i64>(2)? != 0,
                        deletion_authorized: row.get::<_, i64>(3)? != 0,
                        cleanup_bytes: row.get(4)?,
                        verdict_safe: row.get::<_, i64>(5)? == 1,
                        large: row.get::<_, i64>(6)? != 0,
                        stale: row.get::<_, i64>(7)? != 0,
                    },
                    duplicate_link: row.get::<_, i64>(8)? != 0,
                    object_device: row.get(9)?,
                    object_inode: row.get(10)?,
                })
            })
            .map_err(|error| error.to_string())?;
        vec![row]
    };

    for row in &rows {
        if row.duplicate_link {
            return Ok(Some(
                "removed subtree contains hardlinked files requiring a full rescan".to_owned(),
            ));
        }
        if has_hardlinks && row.counts.kind == 1 {
            if let (Some(dev), Some(ino)) = (&row.object_device, &row.object_inode) {
                if dev.len() == 8 && ino.len() == 8 {
                    let mut identity = Vec::with_capacity(16);
                    identity.extend_from_slice(dev);
                    identity.extend_from_slice(ino);
                    let recorded: bool = connection
                        .prepare_cached(
                            "SELECT EXISTS(
                                 SELECT 1 FROM hardlink_identities
                                  WHERE platform = ?1 AND object_identity = ?2
                                  LIMIT 1
                             )",
                        )
                        .map_err(|error| error.to_string())?
                        .query_row(params![platform, identity], |r| r.get(0))
                        .map_err(|error| error.to_string())?;
                    if recorded {
                        return Ok(Some(
                            "removed file shares a hardlink identity requiring a full rescan"
                                .to_owned(),
                        ));
                    }
                }
            }
        }
    }

    let mut delete_stmt = connection
        .prepare_cached("DELETE FROM entries WHERE id = ?1")
        .map_err(|error| error.to_string())?;
    for row in &rows {
        counters.apply_row(row.counts, -1, true)?;
        delete_stmt
            .execute(params![row.id])
            .map_err(|error| error.to_string())?;
    }

    // Remove any gaps located at or inside `changed_path`.
    let gap_rows: Vec<(i64, String)> = {
        let mut stmt = connection
            .prepare_cached("SELECT sequence, path FROM gaps")
            .map_err(|error| error.to_string())?;
        let iter = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|error| error.to_string())?;
        iter.collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?
    };
    let mut delete_gap = connection
        .prepare_cached("DELETE FROM gaps WHERE sequence = ?1")
        .map_err(|error| error.to_string())?;
    for (seq, gap_path) in gap_rows {
        if Path::new(&gap_path).starts_with(changed_path) {
            delete_gap
                .execute(params![seq])
                .map_err(|error| error.to_string())?;
        }
    }

    Ok(None)
}

#[allow(clippy::too_many_arguments)]
fn insert_refreshed_item(
    connection: &Connection,
    parent_dir_id: i64,
    parent_path: &Path,
    path: &Path,
    meta: &fs::Metadata,
    options: &ScanOptions,
    ctx: &StoreContext,
    classifier: &Classifier,
    mount_ctx: &MountContext,
    active_exclusions: &[PathBuf],
    next_dir_id: &mut i64,
    next_sequence: &mut u64,
    counters: &mut RefreshCounters,
) -> Result<Option<String>, String> {
    if active_exclusions
        .iter()
        .any(|excluded| fold::path_starts_with(path, excluded))
        || mount_ctx.is_excluded(path)
        || mount_ctx.is_estimate(path)
    {
        return Ok(Some(
            "restored path crosses a policy or mount boundary".to_owned(),
        ));
    }

    let parent_preserve =
        fold::directory_preserve_state(parent_path, None, &options.preserve_prefixes);
    let parent_class_ctx = classifier.dir_context(&super::stored_path_cow(parent_path));

    if meta.file_type().is_dir() && !meta.file_type().is_symlink() {
        return match walk_and_insert_dir(
            connection,
            parent_dir_id,
            parent_path,
            path,
            parent_preserve,
            &parent_class_ctx,
            options,
            ctx,
            classifier,
            mount_ctx,
            active_exclusions,
            next_dir_id,
            next_sequence,
            counters,
        )? {
            Ok(_) => Ok(None),
            Err(reason) => Ok(Some(reason)),
        };
    }

    let info = walker::file_info_from_meta(path, meta);
    if info.hardlink_count.is_some_and(|count| count > 1) {
        return Ok(Some(
            "restored file has multiple hardlinks requiring a full rescan".to_owned(),
        ));
    }
    let notable = fold::classify_notability_with_state(
        info.logical_bytes,
        info.modified_epoch,
        ctx.now_epoch_secs,
        &info.path,
        ctx.large_bytes,
        ctx.stale_secs,
        parent_preserve,
        &options.preserve_prefixes,
    );
    let sequence = *next_sequence;
    *next_sequence = next_sequence
        .checked_add(1)
        .ok_or_else(|| "scan sequence overflow".to_owned())?;
    let mut insert_stmt = connection
        .prepare_cached(INSERT_ENTRY_SQL)
        .map_err(|error| error.to_string())?;
    with_prepared_file_entry(
        classifier,
        parent_dir_id,
        parent_path,
        Some(&parent_class_ctx),
        sequence,
        &info,
        false,
        true,
        notable.is_some(),
        false,
        |entry| {
            execute_insert_entry(&mut insert_stmt, entry)?;
            counters.apply_row(
                EntryCountRow {
                    kind: entry.kind,
                    visible: entry.visible,
                    deletion_authorized: entry.deletion_authorized,
                    cleanup_bytes: sql_i64(entry.cleanup_bytes, "cleanup bytes")?,
                    verdict_safe: entry.verdict == 1,
                    large: entry.large,
                    stale: entry.stale,
                },
                1,
                true,
            )
        },
    )?;
    Ok(None)
}

struct RefreshDirFrame {
    parent_dir_id: i64,
    parent_path: PathBuf,
    dir_id: i64,
    dir_path: PathBuf,
    preserve_state: PreserveState,
    dir_class_ctx: DirClassContext,
    identity: super::authority::MetadataIdentity,
    discovery_sequence: u64,
    node: DirNode,
    reader: DirectoryReader,
}

#[allow(clippy::too_many_arguments)]
fn open_refresh_dir_frame(
    parent_dir_id: i64,
    parent_path: &Path,
    dir_path: &Path,
    parent_preserve: PreserveState,
    parent_class_ctx: &DirClassContext,
    options: &ScanOptions,
    classifier: &Classifier,
    next_dir_id: &mut i64,
    next_sequence: &mut u64,
) -> Result<Result<RefreshDirFrame, String>, String> {
    let dir_name = dir_path
        .file_name()
        .map(super::stored_component_cow)
        .unwrap_or_default();
    let dir_class_ctx = classifier.child_dir_context(
        parent_class_ctx,
        &super::stored_path_cow(dir_path),
        &dir_name,
    );
    let preserve_state =
        fold::directory_preserve_state(dir_path, Some(parent_preserve), &options.preserve_prefixes);
    let Ok(identity) = read_metadata_identity(dir_path) else {
        return Ok(Err(format!(
            "cannot inspect restored directory {dir_path:?}"
        )));
    };
    if identity.kind != MetadataKind::Dir || identity.object.is_none() {
        return Ok(Err(format!(
            "restored directory lost identity: {dir_path:?}"
        )));
    }
    let dir_id = *next_dir_id;
    *next_dir_id = next_dir_id
        .checked_add(1)
        .ok_or_else(|| "scan dir_id overflow".to_owned())?;
    let discovery_sequence = *next_sequence;
    *next_sequence = next_sequence
        .checked_add(1)
        .ok_or_else(|| "scan sequence overflow".to_owned())?;

    let reader = match DirectoryReader::open(dir_path) {
        Ok(reader) => reader,
        Err(error) => {
            return Ok(Err(format!(
                "cannot read restored directory {dir_path:?}: {error}"
            )));
        }
    };
    Ok(Ok(RefreshDirFrame {
        parent_dir_id,
        parent_path: parent_path.to_path_buf(),
        dir_id,
        dir_path: dir_path.to_path_buf(),
        preserve_state,
        dir_class_ctx,
        identity,
        discovery_sequence,
        node: DirNode::empty(dir_path.to_path_buf()),
        reader,
    }))
}

#[allow(clippy::too_many_arguments)]
fn walk_and_insert_dir(
    connection: &Connection,
    parent_dir_id: i64,
    parent_path: &Path,
    dir_path: &Path,
    parent_preserve: PreserveState,
    parent_class_ctx: &DirClassContext,
    options: &ScanOptions,
    ctx: &StoreContext,
    classifier: &Classifier,
    mount_ctx: &MountContext,
    active_exclusions: &[PathBuf],
    next_dir_id: &mut i64,
    next_sequence: &mut u64,
    counters: &mut RefreshCounters,
) -> Result<Result<DirNode, String>, String> {
    let root_frame = match open_refresh_dir_frame(
        parent_dir_id,
        parent_path,
        dir_path,
        parent_preserve,
        parent_class_ctx,
        options,
        classifier,
        next_dir_id,
        next_sequence,
    )? {
        Ok(frame) => frame,
        Err(reason) => return Ok(Err(reason)),
    };
    let mut stack = vec![root_frame];

    while !stack.is_empty() {
        let next_observation = {
            let frame = stack.last_mut().expect("refresh stack is non-empty");
            frame.reader.next()
        };
        let Some(observation) = next_observation else {
            let mut finished = stack.pop().expect("refresh stack is non-empty");
            let mut insert_stmt = connection
                .prepare_cached(INSERT_ENTRY_SQL)
                .map_err(|error| error.to_string())?;
            let self_mask = with_prepared_directory_entry(
                classifier,
                finished.dir_id,
                Some(finished.parent_dir_id),
                &finished.dir_path,
                Some(&finished.parent_path),
                Some(&finished.dir_class_ctx),
                finished.discovery_sequence,
                &finished.node,
                &finished.identity,
                true,
                false,
                |entry| {
                    execute_insert_entry(&mut insert_stmt, entry)?;
                    counters.apply_row(
                        EntryCountRow {
                            kind: entry.kind,
                            visible: entry.visible,
                            deletion_authorized: entry.deletion_authorized,
                            cleanup_bytes: sql_i64(entry.cleanup_bytes, "cleanup bytes")?,
                            verdict_safe: entry.verdict == 1,
                            large: entry.large,
                            stale: entry.stale,
                        },
                        1,
                        true,
                    )
                },
            )?;
            finished.node.self_mask = self_mask;
            if let Some(parent) = stack.last_mut() {
                parent.node.absorb_dir_rollup(&finished.node);
                continue;
            }
            return Ok(Ok(finished.node));
        };
        match observation {
            DirectoryObservation::Error { .. } => {
                let current_path = &stack.last().expect("refresh stack is non-empty").dir_path;
                return Ok(Err(format!(
                    "read error while walking restored directory {current_path:?}"
                )));
            }
            DirectoryObservation::Entry(info) if info.is_dir && !info.is_symlink => {
                let child_path = info.path;
                if active_exclusions
                    .iter()
                    .any(|excluded| fold::path_starts_with(&child_path, excluded))
                    || mount_ctx.is_excluded(&child_path)
                    || mount_ctx.is_estimate(&child_path)
                {
                    return Ok(Err(
                        "restored subtree crosses a policy or mount boundary".to_owned()
                    ));
                }
                let (frame_dir_id, frame_dir_path, frame_preserve, frame_class_ctx) = {
                    let frame = stack.last().expect("refresh stack is non-empty");
                    (
                        frame.dir_id,
                        frame.dir_path.clone(),
                        frame.preserve_state,
                        frame.dir_class_ctx,
                    )
                };
                match open_refresh_dir_frame(
                    frame_dir_id,
                    &frame_dir_path,
                    &child_path,
                    frame_preserve,
                    &frame_class_ctx,
                    options,
                    classifier,
                    next_dir_id,
                    next_sequence,
                )? {
                    Ok(child_frame) => stack.push(child_frame),
                    Err(reason) => return Ok(Err(reason)),
                }
            }
            DirectoryObservation::Entry(info) => {
                if info.hardlink_count.is_some_and(|count| count > 1) {
                    return Ok(Err(
                        "restored subtree contains hardlinked files requiring a full rescan"
                            .to_owned(),
                    ));
                }
                let frame = stack.last_mut().expect("refresh stack is non-empty");
                let notable = fold::classify_notability_with_state(
                    info.logical_bytes,
                    info.modified_epoch,
                    ctx.now_epoch_secs,
                    &info.path,
                    ctx.large_bytes,
                    ctx.stale_secs,
                    frame.preserve_state,
                    &options.preserve_prefixes,
                );
                let seq = *next_sequence;
                *next_sequence = next_sequence
                    .checked_add(1)
                    .ok_or_else(|| "scan sequence overflow".to_owned())?;
                let mut insert_stmt = connection
                    .prepare_cached(INSERT_ENTRY_SQL)
                    .map_err(|error| error.to_string())?;
                let file_mask = with_prepared_file_entry(
                    classifier,
                    frame.dir_id,
                    &frame.dir_path,
                    Some(&frame.dir_class_ctx),
                    seq,
                    &info,
                    false,
                    true,
                    notable.is_some(),
                    false,
                    |entry| {
                        execute_insert_entry(&mut insert_stmt, entry)?;
                        counters.apply_row(
                            EntryCountRow {
                                kind: entry.kind,
                                visible: entry.visible,
                                deletion_authorized: entry.deletion_authorized,
                                cleanup_bytes: sql_i64(entry.cleanup_bytes, "cleanup bytes")?,
                                verdict_safe: entry.verdict == 1,
                                large: entry.large,
                                stale: entry.stale,
                            },
                            1,
                            true,
                        )
                    },
                )?;
                frame.node.subtree_mask |= SUBTREE_MASK_HAS_CHILD | file_mask;
                if notable.is_some() {
                    frame.node.logical_bytes =
                        frame.node.logical_bytes.saturating_add(info.logical_bytes);
                    match info.allocated_bytes {
                        Some(allocated) => {
                            frame.node.allocated_bytes =
                                frame.node.allocated_bytes.saturating_add(allocated);
                        }
                        None => frame.node.allocated_known = false,
                    }
                    frame.node.notable_files = frame.node.notable_files.saturating_add(1);
                } else {
                    let age = fold::age_secs(info.modified_epoch, ctx.now_epoch_secs);
                    let band = fold::fold_band(age, ctx.stale_secs);
                    frame
                        .node
                        .fold_file(info.logical_bytes, info.allocated_bytes, true, band);
                }
            }
        }
    }

    Err("iterative subtree refresh exited without finishing root frame".to_owned())
}

struct RecomputedDirRollup {
    logical_bytes: u64,
    allocated_bytes: Option<u64>,
    notable_files: u64,
    directories: u64,
    folded_files: u64,
    folded_bytes: u64,
    age0_files: u64,
    age0_bytes: u64,
    age1_files: u64,
    age1_bytes: u64,
    unknown_gaps: u64,
}

#[allow(clippy::too_many_arguments)]
fn recompute_ancestor_directory(
    connection: &Connection,
    dir_id: i64,
    is_root: bool,
    own_gaps: u64,
    now_epoch_secs: i64,
    stale_secs: u64,
    classifier: &Classifier,
    counters: &mut RefreshCounters,
) -> Result<RecomputedDirRollup, String> {
    let (path, old_row): (String, EntryCountRow) = connection
        .prepare_cached(
            "SELECT path, kind, visible, deletion_authorized, cleanup_bytes, verdict, large, stale
               FROM entries
              WHERE dir_id = ?1
              LIMIT 1",
        )
        .map_err(|error| error.to_string())?
        .query_row(params![dir_id], |row| {
            Ok((
                row.get(0)?,
                EntryCountRow {
                    kind: row.get(1)?,
                    visible: row.get::<_, i64>(2)? != 0,
                    deletion_authorized: row.get::<_, i64>(3)? != 0,
                    cleanup_bytes: row.get(4)?,
                    verdict_safe: row.get::<_, i64>(5)? == 1,
                    large: row.get::<_, i64>(6)? != 0,
                    stale: row.get::<_, i64>(7)? != 0,
                },
            ))
        })
        .map_err(|error| error.to_string())?;

    let mut logical_bytes = 0_u64;
    let mut allocated_bytes = 0_u64;
    let mut allocated_known = true;
    let mut notable_files = 0_u64;
    let mut directories = 0_u64;
    let mut folded_files = 0_u64;
    let mut folded_bytes = 0_u64;
    let mut age0_files = 0_u64;
    let mut age0_bytes = 0_u64;
    let mut age1_files = 0_u64;
    let mut age1_bytes = 0_u64;
    let mut unknown_gaps = own_gaps;
    let mut subtree_mask = 0_u8;

    {
        let mut stmt = connection
            .prepare_cached(
                "SELECT kind, visible, logical_bytes, allocated_bytes, modified_epoch,
                        counts_toward_unique, notable_files, directories, folded_files,
                        folded_bytes, age0_files, age0_bytes, age1_files, age1_bytes,
                        unknown_gaps, verdict, large, stale, subtree_mask
                   FROM entries
                  WHERE parent_id = ?1",
            )
            .map_err(|error| error.to_string())?;
        let mut rows = stmt
            .query(params![dir_id])
            .map_err(|error| error.to_string())?;
        while let Some(row) = rows.next().map_err(|error| error.to_string())? {
            let kind: i64 = row.get(0).map_err(|error| error.to_string())?;
            let visible = row.get::<_, i64>(1).map_err(|error| error.to_string())? != 0;
            let child_logical =
                u64::try_from(row.get::<_, i64>(2).map_err(|error| error.to_string())?)
                    .map_err(|_| "negative child logical_bytes".to_owned())?;
            let child_allocated: Option<u64> = row
                .get::<_, Option<i64>>(3)
                .map_err(|error| error.to_string())?
                .map(|v| u64::try_from(v).map_err(|_| "negative child allocated_bytes".to_owned()))
                .transpose()?;
            let child_mtime: Option<i64> = row.get(4).map_err(|error| error.to_string())?;
            let counts_unique = row.get::<_, i64>(5).map_err(|error| error.to_string())? != 0;
            let child_verdict_safe = row.get::<_, i64>(15).map_err(|error| error.to_string())? == 1;
            let child_large = row.get::<_, i64>(16).map_err(|error| error.to_string())? != 0;
            let child_stale = row.get::<_, i64>(17).map_err(|error| error.to_string())? != 0;
            let child_subtree_mask =
                u8::try_from(row.get::<_, i64>(18).map_err(|error| error.to_string())?)
                    .unwrap_or(0);

            subtree_mask |= SUBTREE_MASK_HAS_CHILD;
            if visible {
                subtree_mask |= if child_verdict_safe {
                    SUBTREE_MASK_SAFE
                } else {
                    SUBTREE_MASK_REVIEW
                };
                if child_large {
                    subtree_mask |= SUBTREE_MASK_LARGE;
                }
                if child_stale {
                    subtree_mask |= SUBTREE_MASK_STALE;
                }
            }

            if kind == 0 {
                logical_bytes = logical_bytes.saturating_add(child_logical);
                match child_allocated {
                    Some(bytes) => allocated_bytes = allocated_bytes.saturating_add(bytes),
                    None => allocated_known = false,
                }
                notable_files = notable_files.saturating_add(
                    u64::try_from(row.get::<_, i64>(6).map_err(|error| error.to_string())?)
                        .unwrap_or(0),
                );
                directories = directories
                    .saturating_add(
                        u64::try_from(row.get::<_, i64>(7).map_err(|error| error.to_string())?)
                            .unwrap_or(0),
                    )
                    .saturating_add(1);
                folded_files = folded_files.saturating_add(
                    u64::try_from(row.get::<_, i64>(8).map_err(|error| error.to_string())?)
                        .unwrap_or(0),
                );
                folded_bytes = folded_bytes.saturating_add(
                    u64::try_from(row.get::<_, i64>(9).map_err(|error| error.to_string())?)
                        .unwrap_or(0),
                );
                age0_files = age0_files.saturating_add(
                    u64::try_from(row.get::<_, i64>(10).map_err(|error| error.to_string())?)
                        .unwrap_or(0),
                );
                age0_bytes = age0_bytes.saturating_add(
                    u64::try_from(row.get::<_, i64>(11).map_err(|error| error.to_string())?)
                        .unwrap_or(0),
                );
                age1_files = age1_files.saturating_add(
                    u64::try_from(row.get::<_, i64>(12).map_err(|error| error.to_string())?)
                        .unwrap_or(0),
                );
                age1_bytes = age1_bytes.saturating_add(
                    u64::try_from(row.get::<_, i64>(13).map_err(|error| error.to_string())?)
                        .unwrap_or(0),
                );
                unknown_gaps = unknown_gaps.saturating_add(
                    u64::try_from(row.get::<_, i64>(14).map_err(|error| error.to_string())?)
                        .unwrap_or(0),
                );
                subtree_mask |= child_subtree_mask;
            } else {
                if counts_unique {
                    logical_bytes = logical_bytes.saturating_add(child_logical);
                    match child_allocated {
                        Some(bytes) => allocated_bytes = allocated_bytes.saturating_add(bytes),
                        None => allocated_known = false,
                    }
                }
                if visible {
                    notable_files = notable_files.saturating_add(1);
                } else {
                    folded_files = folded_files.saturating_add(1);
                    if counts_unique {
                        folded_bytes = folded_bytes.saturating_add(child_logical);
                    }
                    let age = fold::age_secs(child_mtime.unwrap_or(now_epoch_secs), now_epoch_secs);
                    if fold::fold_band(age, stale_secs) == 0 {
                        age0_files = age0_files.saturating_add(1);
                        if counts_unique {
                            age0_bytes = age0_bytes.saturating_add(child_logical);
                        }
                    } else {
                        age1_files = age1_files.saturating_add(1);
                        if counts_unique {
                            age1_bytes = age1_bytes.saturating_add(child_logical);
                        }
                    }
                }
            }
        }
    }

    let classification = classifier.classify_index(&path, logical_bytes, None, true);
    let new_cleanup_bytes = sql_i64(logical_bytes, "cleanup bytes")?;
    let new_deletion_authorized =
        old_row.deletion_authorized && !classification.protected_for_deletion;
    let new_row = EntryCountRow {
        kind: 0,
        visible: !is_root && old_row.visible,
        deletion_authorized: new_deletion_authorized,
        cleanup_bytes: new_cleanup_bytes,
        verdict_safe: classification.verdict_safe,
        large: classification.large,
        stale: classification.stale,
    };

    if !is_root {
        counters.apply_row(old_row, -1, false)?;
        counters.apply_row(new_row, 1, false)?;
    }

    let allocated_sql = allocated_known
        .then(|| sql_i64(allocated_bytes, "allocated bytes"))
        .transpose()?;
    connection
        .prepare_cached(
            "UPDATE entries
                SET logical_bytes = ?1,
                    cleanup_bytes = ?2,
                    allocated_bytes = ?3,
                    notable_files = ?4,
                    directories = ?5,
                    folded_files = ?6,
                    folded_bytes = ?7,
                    age0_files = ?8,
                    age0_bytes = ?9,
                    age1_files = ?10,
                    age1_bytes = ?11,
                    unknown_gaps = ?12,
                    verdict = ?13,
                    large = ?14,
                    stale = ?15,
                    subtree_mask = ?16,
                    deletion_authorized = ?17,
                    permanent_safe = ?18,
                    category_index = ?19
              WHERE dir_id = ?20",
        )
        .map_err(|error| error.to_string())?
        .execute(params![
            sql_i64(logical_bytes, "logical bytes")?,
            new_cleanup_bytes,
            allocated_sql,
            sql_i64(notable_files, "notable files")?,
            sql_i64(directories, "directories")?,
            sql_i64(folded_files, "folded files")?,
            sql_i64(folded_bytes, "folded bytes")?,
            sql_i64(age0_files, "age0 files")?,
            sql_i64(age0_bytes, "age0 bytes")?,
            sql_i64(age1_files, "age1 files")?,
            sql_i64(age1_bytes, "age1 bytes")?,
            sql_i64(unknown_gaps, "unknown gaps")?,
            i64::from(classification.verdict_safe),
            classification.large,
            classification.stale,
            i64::from(subtree_mask),
            new_deletion_authorized,
            i64::from(classification.permanent_safe),
            classification.category_index.map(i64::from),
            dir_id,
        ])
        .map_err(|error| error.to_string())?;

    Ok(RecomputedDirRollup {
        logical_bytes,
        allocated_bytes: allocated_known.then_some(allocated_bytes),
        notable_files,
        directories,
        folded_files,
        folded_bytes,
        age0_files,
        age0_bytes,
        age1_files,
        age1_bytes,
        unknown_gaps,
    })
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
    meta_text(connection, key)?
        .parse::<u64>()
        .map_err(|error| format!("scan store metadata '{key}' is not a u64: {error}"))
}

fn meta_i64(connection: &Connection, key: &str) -> Result<i64, String> {
    meta_text(connection, key)?
        .parse::<i64>()
        .map_err(|error| format!("scan store metadata '{key}' is not an i64: {error}"))
}

fn meta_bool(connection: &Connection, key: &str) -> Result<bool, String> {
    match read_meta(connection, key)?.as_slice() {
        [0] => Ok(false),
        [1] => Ok(true),
        _ => Err(format!("scan store metadata '{key}' is not a boolean byte")),
    }
}

fn put_meta_text(connection: &Connection, key: &str, value: &str) -> Result<(), String> {
    connection
        .execute(
            "INSERT OR REPLACE INTO scan_meta(key, value) VALUES (?1, ?2)",
            params![key, value.as_bytes()],
        )
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn put_meta_bool(connection: &Connection, key: &str, value: bool) -> Result<(), String> {
    connection
        .execute(
            "INSERT OR REPLACE INTO scan_meta(key, value) VALUES (?1, ?2)",
            params![key, [u8::from(value)].as_slice()],
        )
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn put_meta_u64(connection: &Connection, key: &str, value: u64) -> Result<(), String> {
    put_meta_text(connection, key, &value.to_string())
}

fn put_meta_u64_padded(connection: &Connection, key: &str, value: u64) -> Result<(), String> {
    put_meta_text(connection, key, &format!("{value:0PADDED_U64_WIDTH$}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::authority::ScanAuthorization;
    use crate::scan::results::{
        ResultFilter, ResultTreeChildSort, ResultTreeChildrenQuery, ScanResultStore,
    };
    use crate::scan::run_scan_to_store_with_runtime;
    use crate::scan::store::StoreQuota;
    use std::sync::atomic::AtomicBool;
    use tempfile::tempdir;

    const NOW: i64 = 1_700_000_000;
    const DAY: u64 = 86_400;

    fn test_opts(target: PathBuf, home: &Path) -> ScanOptions {
        ScanOptions {
            target,
            stale_secs: 90 * DAY,
            large_bytes: 1_000,
            preserve_prefixes: vec![home.join(".npm")],
            now_epoch_secs: NOW,
            home_path: home.to_string_lossy().into_owned(),
            max_entries: 0,
        }
    }

    fn assert_stores_match(refreshed_path: &Path, fresh_path: &Path) {
        let refreshed = ScanResultStore::open(refreshed_path).expect("open refreshed");
        let fresh = ScanResultStore::open(fresh_path).expect("open fresh");

        let refreshed_init = refreshed.initial("refreshed").expect("refreshed initial");
        let fresh_init = fresh.initial("fresh").expect("fresh initial");

        assert_eq!(refreshed_init.summary.total, fresh_init.summary.total);
        assert_eq!(refreshed_init.summary.safe, fresh_init.summary.safe);
        assert_eq!(refreshed_init.summary.review, fresh_init.summary.review);
        assert_eq!(refreshed_init.summary.large, fresh_init.summary.large);
        assert_eq!(refreshed_init.summary.stale, fresh_init.summary.stale);
        assert_eq!(
            refreshed_init.treemap.logical_bytes,
            fresh_init.treemap.logical_bytes
        );
        assert_eq!(
            refreshed_init.unknown_gap_total,
            fresh_init.unknown_gap_total
        );

        for filter in [
            ResultFilter::All,
            ResultFilter::Safe,
            ResultFilter::Review,
            ResultFilter::Large,
            ResultFilter::Stale,
        ] {
            let r_page = refreshed.page(filter, 0).expect("refreshed page");
            let f_page = fresh.page(filter, 0).expect("fresh page");
            assert_eq!(r_page.total, f_page.total, "total mismatch for {filter:?}");
            let mut r_paths: Vec<_> = r_page
                .rows
                .iter()
                .map(|r| (r.path.clone(), r.logical_bytes, r.verdict.clone()))
                .collect();
            let mut f_paths: Vec<_> = f_page
                .rows
                .iter()
                .map(|r| (r.path.clone(), r.logical_bytes, r.verdict.clone()))
                .collect();
            r_paths.sort();
            f_paths.sort();
            assert_eq!(r_paths, f_paths, "rows mismatch for {filter:?}");

            let r_children = refreshed
                .tree_children(&ResultTreeChildrenQuery {
                    parent_path: refreshed_init.treemap.root_path.clone(),
                    filter,
                    page_index: 0,
                    sort: ResultTreeChildSort::BytesDescNameAsc,
                })
                .expect("refreshed children");
            let f_children = fresh
                .tree_children(&ResultTreeChildrenQuery {
                    parent_path: fresh_init.treemap.root_path.clone(),
                    filter,
                    page_index: 0,
                    sort: ResultTreeChildSort::BytesDescNameAsc,
                })
                .expect("fresh children");
            assert_eq!(
                r_children.total, f_children.total,
                "tree children total mismatch for {filter:?}"
            );
            assert_eq!(
                r_children.parent.logical_bytes,
                f_children.parent.logical_bytes
            );
            assert_eq!(
                r_children.parent.notable_files,
                f_children.parent.notable_files
            );
            assert_eq!(r_children.parent.directories, f_children.parent.directories);
            assert_eq!(
                r_children.parent.folded_files,
                f_children.parent.folded_files
            );
            assert_eq!(
                r_children.parent.folded_bytes,
                f_children.parent.folded_bytes
            );
        }
    }

    #[test]
    fn incremental_refresh_after_delete_and_restore_matches_fresh_full_scan() {
        let workspace = tempdir().expect("workspace");
        let root = canonicalize_existing_path(workspace.path()).expect("canonical root");
        let npm_sub = root.join(".npm/_cacache");
        let keep_dir = root.join("projects/app");
        fs::create_dir_all(&npm_sub).expect("npm dir");
        fs::create_dir_all(&keep_dir).expect("keep dir");

        let npm_file_a = npm_sub.join("a.tgz");
        let npm_file_b = npm_sub.join("b.tgz");
        let keep_large = keep_dir.join("bundle.bin");
        let keep_folded = keep_dir.join("small.txt");
        fs::write(&npm_file_a, vec![b'a'; 2_000]).expect("a");
        fs::write(&npm_file_b, vec![b'b'; 500]).expect("b");
        fs::write(&keep_large, vec![b'k'; 3_000]).expect("large");
        fs::write(&keep_folded, vec![b's'; 100]).expect("small");

        let opts = test_opts(root.clone(), &root);
        let runtime = RuntimeClassifierConfig::default();
        let stores = tempdir().expect("stores");
        let live_store = stores.path().join("live.sqlite");
        let cancel = AtomicBool::new(false);
        run_scan_to_store_with_runtime(
            &opts,
            runtime.clone(),
            &cancel,
            &mut |_| {},
            &live_store,
            StoreQuota::for_path(stores.path()).expect("quota"),
        )
        .expect("initial scan");

        // 1. Delete the entire `.npm/_cacache` directory and refresh incrementally.
        fs::remove_dir_all(&npm_sub).expect("delete npm_sub");
        let outcome =
            refresh_store_subtrees(&live_store, std::slice::from_ref(&npm_sub), &opts, &runtime)
                .expect("refresh after delete");
        assert_eq!(outcome, SubtreeRefreshOutcome::Refreshed);

        let fresh_after_delete = stores.path().join("fresh-delete.sqlite");
        run_scan_to_store_with_runtime(
            &opts,
            runtime.clone(),
            &cancel,
            &mut |_| {},
            &fresh_after_delete,
            StoreQuota::for_path(stores.path()).expect("quota"),
        )
        .expect("fresh scan after delete");
        assert_stores_match(&live_store, &fresh_after_delete);

        // Parent `.npm` must remain valid for deletion authority after refresh.
        let authority = ScanAuthorization::from_store("refreshed".to_owned(), live_store.clone());
        let npm_item = authority.item(&root.join(".npm")).expect("npm authorized");
        authority
            .validate_item_tree(&npm_item)
            .expect("parent directory validates after incremental delete refresh");

        // 2. Restore `.npm/_cacache` back onto disk and refresh incrementally.
        fs::create_dir_all(&npm_sub).expect("recreate npm_sub");
        fs::write(&npm_file_a, vec![b'a'; 2_000]).expect("restore a");
        fs::write(&npm_file_b, vec![b'b'; 500]).expect("restore b");
        let restore_outcome =
            refresh_store_subtrees(&live_store, std::slice::from_ref(&npm_sub), &opts, &runtime)
                .expect("refresh after restore");
        assert_eq!(restore_outcome, SubtreeRefreshOutcome::Refreshed);

        let fresh_after_restore = stores.path().join("fresh-restore.sqlite");
        run_scan_to_store_with_runtime(
            &opts,
            runtime.clone(),
            &cancel,
            &mut |_| {},
            &fresh_after_restore,
            StoreQuota::for_path(stores.path()).expect("quota"),
        )
        .expect("fresh scan after restore");
        assert_stores_match(&live_store, &fresh_after_restore);

        let restored_item = authority.item(&npm_sub).expect("restored dir authorized");
        authority
            .validate_item_tree(&restored_item)
            .expect("restored directory validates against refreshed store");
    }

    #[test]
    fn incremental_refresh_declines_when_runtime_classifier_or_clock_drifts() {
        let workspace = tempdir().expect("workspace");
        let root = canonicalize_existing_path(workspace.path()).expect("canonical root");
        let file = root.join("old.bin");
        fs::write(&file, vec![b'x'; 2_000]).expect("write");

        let opts = test_opts(root.clone(), &root);
        let runtime = RuntimeClassifierConfig::default();
        let stores = tempdir().expect("stores");
        let live_store = stores.path().join("live.sqlite");
        let cancel = AtomicBool::new(false);
        run_scan_to_store_with_runtime(
            &opts,
            runtime.clone(),
            &cancel,
            &mut |_| {},
            &live_store,
            StoreQuota::for_path(stores.path()).expect("quota"),
        )
        .expect("initial scan");

        // Changed running owner list must trigger full rescan.
        let different_runtime = RuntimeClassifierConfig {
            running_owners: vec!["Google Chrome".to_owned()],
            ..RuntimeClassifierConfig::default()
        };
        let outcome = refresh_store_subtrees(
            &live_store,
            std::slice::from_ref(&file),
            &opts,
            &different_runtime,
        )
        .expect("refresh");
        assert!(matches!(outcome, SubtreeRefreshOutcome::NeedsFullRescan(_)));

        // > 1 hour clock drift must trigger full rescan.
        let mut drifted = opts.clone();
        drifted.now_epoch_secs = NOW + MAX_CLOCK_DRIFT_SECS + 10;
        let drift_outcome = refresh_store_subtrees(&live_store, &[file], &drifted, &runtime)
            .expect("drift refresh");
        assert!(matches!(
            drift_outcome,
            SubtreeRefreshOutcome::NeedsFullRescan(_)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn incremental_refresh_declines_when_removed_subtree_contains_hardlink() {
        let workspace = tempdir().expect("workspace");
        let root = canonicalize_existing_path(workspace.path()).expect("canonical root");
        let dir_a = root.join("a");
        let dir_b = root.join("b");
        fs::create_dir_all(&dir_a).expect("a");
        fs::create_dir_all(&dir_b).expect("b");
        let original = dir_a.join("shared.bin");
        let alias = dir_b.join("shared.bin");
        fs::write(&original, vec![b'h'; 2_000]).expect("original");
        fs::hard_link(&original, &alias).expect("hardlink");

        let opts = test_opts(root.clone(), &root);
        let runtime = RuntimeClassifierConfig::default();
        let stores = tempdir().expect("stores");
        let live_store = stores.path().join("hardlink.sqlite");
        let cancel = AtomicBool::new(false);
        run_scan_to_store_with_runtime(
            &opts,
            runtime.clone(),
            &cancel,
            &mut |_| {},
            &live_store,
            StoreQuota::for_path(stores.path()).expect("quota"),
        )
        .expect("initial scan");

        fs::remove_file(&original).expect("delete original");
        let outcome = refresh_store_subtrees(&live_store, &[original], &opts, &runtime)
            .expect("refresh hardlink");
        assert!(matches!(outcome, SubtreeRefreshOutcome::NeedsFullRescan(_)));
    }

    #[cfg(unix)]
    #[test]
    fn incremental_refresh_handles_deleted_and_restored_symlinks_without_following_leaf() {
        use std::os::unix::fs::symlink;

        let workspace = tempdir().expect("workspace");
        let root = canonicalize_existing_path(workspace.path()).expect("canonical root");
        let target_dir = root.join("real");
        let links_dir = root.join(".npm");
        fs::create_dir_all(&target_dir).expect("real dir");
        fs::create_dir_all(&links_dir).expect("links dir");
        let real_file = target_dir.join("target.bin");
        fs::write(&real_file, vec![b't'; 2_048]).expect("write real");
        let link_path = links_dir.join("alias.bin");
        symlink(&real_file, &link_path).expect("create symlink");

        let opts = test_opts(root.clone(), &root);
        let runtime = RuntimeClassifierConfig::default();
        let stores = tempdir().expect("stores");
        let live_store = stores.path().join("symlink.sqlite");
        let cancel = AtomicBool::new(false);
        run_scan_to_store_with_runtime(
            &opts,
            runtime.clone(),
            &cancel,
            &mut |_| {},
            &live_store,
            StoreQuota::for_path(stores.path()).expect("quota"),
        )
        .expect("initial scan");

        // Delete symlink, refresh incrementally.
        fs::remove_file(&link_path).expect("remove symlink");
        assert_eq!(
            refresh_store_subtrees(
                &live_store,
                std::slice::from_ref(&link_path),
                &opts,
                &runtime,
            )
            .expect("refresh delete symlink"),
            SubtreeRefreshOutcome::Refreshed
        );
        let authority = ScanAuthorization::from_store("refreshed".to_owned(), live_store.clone());
        assert!(authority.item(&link_path).is_none());
        assert!(authority.item(&real_file).is_some());

        // Restore symlink pointing inside `root`, refresh incrementally — must
        // update the symlink path itself and leave `real_file` untouched.
        symlink(&real_file, &link_path).expect("recreate symlink");
        assert_eq!(
            refresh_store_subtrees(
                &live_store,
                std::slice::from_ref(&link_path),
                &opts,
                &runtime,
            )
            .expect("refresh restore symlink"),
            SubtreeRefreshOutcome::Refreshed
        );

        let restored_link = authority
            .item(&link_path)
            .expect("restored symlink authorized");
        authority
            .validate_item_tree(&restored_link)
            .expect("restored symlink validates");

        let fresh_after_restore = stores.path().join("fresh-symlink.sqlite");
        run_scan_to_store_with_runtime(
            &opts,
            runtime,
            &cancel,
            &mut |_| {},
            &fresh_after_restore,
            StoreQuota::for_path(stores.path()).expect("quota"),
        )
        .expect("fresh scan");
        assert_stores_match(&live_store, &fresh_after_restore);
    }

    #[test]
    fn incremental_refresh_declines_when_preserve_prefixes_change() {
        let workspace = tempdir().expect("workspace");
        let root = canonicalize_existing_path(workspace.path()).expect("canonical root");
        let file = root.join("old.bin");
        fs::write(&file, vec![b'x'; 2_000]).expect("write");

        let opts = test_opts(root.clone(), &root);
        let runtime = RuntimeClassifierConfig::default();
        let stores = tempdir().expect("stores");
        let live_store = stores.path().join("prefixes.sqlite");
        let cancel = AtomicBool::new(false);
        run_scan_to_store_with_runtime(
            &opts,
            runtime.clone(),
            &cancel,
            &mut |_| {},
            &live_store,
            StoreQuota::for_path(stores.path()).expect("quota"),
        )
        .expect("initial scan");

        let mut changed_opts = opts.clone();
        changed_opts.preserve_prefixes.push(root.join("extra"));
        let outcome =
            refresh_store_subtrees(&live_store, &[file], &changed_opts, &runtime).expect("refresh");
        assert!(matches!(outcome, SubtreeRefreshOutcome::NeedsFullRescan(_)));
    }

    #[test]
    fn incremental_refresh_handles_deep_restored_directory_iteratively_with_full_scan_parity() {
        let workspace = tempdir().expect("workspace");
        let root = canonicalize_existing_path(workspace.path()).expect("canonical root");
        let top = root.join(".npm").join("deep-chain");
        let mut leaf = top.clone();
        for depth in 0..64 {
            leaf = leaf.join(format!("d{depth:02}"));
        }
        fs::create_dir_all(&leaf).expect("deep chain");
        let leaf_file = leaf.join("payload.bin");
        fs::write(&leaf_file, vec![b'd'; 4_096]).expect("leaf file");
        let mid_file = top.join("d00").join("small.txt");
        fs::write(&mid_file, vec![b's'; 64]).expect("mid file");

        let opts = test_opts(root.clone(), &root);
        let runtime = RuntimeClassifierConfig::default();
        let stores = tempdir().expect("stores");
        let live_store = stores.path().join("deep-live.sqlite");
        let cancel = AtomicBool::new(false);
        run_scan_to_store_with_runtime(
            &opts,
            runtime.clone(),
            &cancel,
            &mut |_| {},
            &live_store,
            StoreQuota::for_path(stores.path()).expect("quota"),
        )
        .expect("initial scan");

        // Delete the entire 64-level subtree and refresh.
        fs::remove_dir_all(&top).expect("remove deep chain");
        assert_eq!(
            refresh_store_subtrees(&live_store, std::slice::from_ref(&top), &opts, &runtime)
                .expect("refresh after delete"),
            SubtreeRefreshOutcome::Refreshed
        );

        // Recreate the 64-level subtree and refresh iteratively.
        fs::create_dir_all(&leaf).expect("recreate deep chain");
        fs::write(&leaf_file, vec![b'd'; 4_096]).expect("recreate leaf file");
        fs::write(&mid_file, vec![b's'; 64]).expect("recreate mid file");
        assert_eq!(
            refresh_store_subtrees(&live_store, std::slice::from_ref(&top), &opts, &runtime)
                .expect("refresh after restore"),
            SubtreeRefreshOutcome::Refreshed
        );

        let fresh_store = stores.path().join("deep-fresh.sqlite");
        run_scan_to_store_with_runtime(
            &opts,
            runtime,
            &cancel,
            &mut |_| {},
            &fresh_store,
            StoreQuota::for_path(stores.path()).expect("quota"),
        )
        .expect("fresh scan");
        assert_stores_match(&live_store, &fresh_store);
    }
}
