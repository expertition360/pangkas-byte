//! Serializable output types crossing the IPC boundary.
//!
//! These mirror the scan contract in SPEC.md §4. Directories always cross as
//! [`DirNode`] rollups; files cross only when notable (large, stale, or inside
//! a category-preserved prefix). Everything else folds into its parent's
//! counters.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use super::authority::AuthorizedItem;

/// Why an entry produced no usable measurement.
///
/// Per engine rule 12, an errored entry never contributes bytes; it shows up
/// as an explicit gap instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GapStatus {
    PermissionDenied,
    #[serde(rename = "error")]
    ReadError,
    #[serde(rename = "skipped")]
    ExcludedMount,
}

impl GapStatus {
    /// Short machine-readable tag used by the UI gap list.
    pub fn tag(self) -> &'static str {
        match self {
            GapStatus::PermissionDenied => "permission_denied",
            GapStatus::ReadError => "error",
            GapStatus::ExcludedMount => "skipped",
        }
    }
}

/// One unreadable or skipped entry. A denied directory renders as an explicit
/// unknown in the UI, never as zero bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gap {
    pub path: PathBuf,
    pub status: GapStatus,
}

/// A file (or symlink) that crossed the boundary as itself.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileNode {
    pub path: PathBuf,
    /// Logical size in bytes (st_size).
    pub logical_bytes: u64,
    /// Allocated size when the platform reports it (unix `st_blocks * 512`).
    /// `None` means "unknown on this platform", not zero.
    pub allocated_bytes: Option<u64>,
    /// Modification time, seconds since Unix epoch.
    pub modified_time: i64,
    pub is_symlink: bool,
    /// True when a previous link with the same object identity was already
    /// counted. Duplicate links still cross when notable so receipts stay
    /// complete, but their bytes must not be added again.
    pub duplicate_link: bool,
    /// True when this link is the first-seen representative of its object.
    pub counts_toward_unique: bool,
}

/// One of the two age bands used for folded-file counters. Bands are relative
/// to the staleness threshold at scan time: band 0 covers ages below half the
/// threshold, band 1 covers half up to (excluding) the threshold. Files at or
/// beyond the threshold are notable and never fold.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgeBand {
    pub files: u64,
    pub bytes: u64,
}

/// Bitmask constants tracking whether a directory has strict descendants
/// matching each UI filter (plus bit 4 for any direct child).
pub(crate) const SUBTREE_MASK_SAFE: u8 = 1 << 0;
pub(crate) const SUBTREE_MASK_REVIEW: u8 = 1 << 1;
pub(crate) const SUBTREE_MASK_LARGE: u8 = 1 << 2;
pub(crate) const SUBTREE_MASK_STALE: u8 = 1 << 3;
pub(crate) const SUBTREE_MASK_HAS_CHILD: u8 = 1 << 4;

/// A directory with recursive rollups plus direct-level folding detail.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirNode {
    pub path: PathBuf,
    /// Recursive unique-bytes total: folded files, notable files, and child
    /// directories, with hardlinks counted once.
    pub logical_bytes: u64,
    /// Recursive allocated-bytes total where the platform reports them.
    /// Summed over entries that reported a value; see [`Self::allocated_known`].
    pub allocated_bytes: u64,
    /// False when any descendant could not report an allocated size, meaning
    /// `allocated_bytes` is a partial sum rather than a complete one.
    pub allocated_known: bool,
    /// Recursive count of notable files directly attributable as files.
    pub notable_files: u64,
    /// Recursive count of directories, excluding this one.
    pub directories: u64,
    /// Recursive count of files that folded into rollups.
    pub folded_files: u64,
    /// Recursive bytes of folded files.
    pub folded_bytes: u64,
    /// Folded-file counters split by age band (see [`AgeBand`]).
    pub age_bands: [AgeBand; 2],
    /// Recursive count of unreadable or excluded entries beneath this
    /// directory. Their bytes are unknown, never zero.
    pub unknown_gaps: u64,
    /// True when filesystem-level semantics (overlay, snapshot) make these
    /// totals a logical-view estimate rather than exclusive usage.
    pub estimated: bool,
    /// Subdirectories and notable files directly inside this directory.
    pub children: Vec<TreeNode>,
    /// Backend-only bitmask of filter-matching strict descendants.
    #[serde(skip)]
    pub(crate) subtree_mask: u8,
    /// Backend-only bitmask of this directory's own visible filter flags.
    #[serde(skip)]
    pub(crate) self_mask: u8,
}

/// A node in the folded result tree.
///
/// Externally tagged on the wire (bincode): u32 variant index then payload.
/// Dir = 0, File = 1. Keep declaration order stable — it defines the ids.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TreeNode {
    Dir(DirNode),
    File(FileNode),
}

/// Top-level outcome of one scan run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanResult {
    pub root: DirNode,
    /// True when cancellation stopped the walk before completion.
    pub cancelled: bool,
    pub entries_seen: u64,
    /// Entries skipped by scan policy (excluded roots, firmlink twins).
    /// Their bytes are unknown, never zero.
    pub policy_skips: u64,
    pub duration_ms: u64,
    /// First recorded gaps, capped at [`super::MAX_KEPT_GAPS`].
    pub gaps: Vec<Gap>,
    /// How many additional gaps existed beyond the cap.
    pub gap_overflow: u64,
    /// Backend-only identity and byte facts captured during traversal.
    #[serde(skip)]
    pub(crate) authorization_items: Vec<AuthorizedItem>,
    /// Opaque backend capability. Present only on a complete successful scan.
    /// This field is last to preserve the positional bincode contract.
    pub scan_id: Option<String>,
}

impl DirNode {
    pub(crate) fn empty(path: PathBuf) -> Self {
        DirNode {
            path,
            logical_bytes: 0,
            allocated_bytes: 0,
            allocated_known: true,
            notable_files: 0,
            directories: 0,
            folded_files: 0,
            folded_bytes: 0,
            age_bands: [AgeBand::default(), AgeBand::default()],
            unknown_gaps: 0,
            estimated: false,
            children: Vec::new(),
            subtree_mask: 0,
            self_mask: 0,
        }
    }

    /// Merge a completed child directory into this node's recursive rollups.
    pub(crate) fn absorb_dir_rollup(&mut self, child: &DirNode) {
        self.logical_bytes = self.logical_bytes.saturating_add(child.logical_bytes);
        self.allocated_bytes = self.allocated_bytes.saturating_add(child.allocated_bytes);
        self.allocated_known &= child.allocated_known;
        self.notable_files = self.notable_files.saturating_add(child.notable_files);
        self.directories = self
            .directories
            .saturating_add(child.directories)
            .saturating_add(1);
        self.folded_files = self.folded_files.saturating_add(child.folded_files);
        self.folded_bytes = self.folded_bytes.saturating_add(child.folded_bytes);
        for (i, band) in child.age_bands.iter().enumerate() {
            self.age_bands[i].files = self.age_bands[i].files.saturating_add(band.files);
            self.age_bands[i].bytes = self.age_bands[i].bytes.saturating_add(band.bytes);
        }
        self.unknown_gaps = self.unknown_gaps.saturating_add(child.unknown_gaps);
        self.subtree_mask |= SUBTREE_MASK_HAS_CHILD | child.subtree_mask | child.self_mask;
    }

    /// Merge a completed child directory and retain its tree node.
    pub(crate) fn absorb_dir(&mut self, child: DirNode) {
        self.absorb_dir_rollup(&child);
        self.children.push(TreeNode::Dir(child));
    }

    /// Merge one crossed file into this node's recursive rollups.
    pub(crate) fn absorb_file_rollup(&mut self, file: &FileNode) {
        if file.counts_toward_unique {
            self.logical_bytes = self.logical_bytes.saturating_add(file.logical_bytes);
            match file.allocated_bytes {
                Some(a) => self.allocated_bytes = self.allocated_bytes.saturating_add(a),
                None => self.allocated_known = false,
            }
        }
        self.notable_files = self.notable_files.saturating_add(1);
    }

    /// Merge one crossed file and retain its tree node.
    pub(crate) fn absorb_file(&mut self, file: &FileNode) {
        self.absorb_file_rollup(file);
        self.children.push(TreeNode::File(file.clone()));
    }

    /// Fold one non-notable directory entry into direct-level counters.
    /// Hardlink entries all count as files, but only the first-seen link adds
    /// bytes to the unique-size rollups.
    pub(crate) fn fold_file(
        &mut self,
        logical: u64,
        allocated: Option<u64>,
        counts_toward_unique: bool,
        band: usize,
    ) {
        self.folded_files = self.folded_files.saturating_add(1);
        let band = &mut self.age_bands[band];
        band.files = band.files.saturating_add(1);

        if counts_toward_unique {
            self.folded_bytes = self.folded_bytes.saturating_add(logical);
            self.logical_bytes = self.logical_bytes.saturating_add(logical);
            band.bytes = band.bytes.saturating_add(logical);
            match allocated {
                Some(bytes) => self.allocated_bytes = self.allocated_bytes.saturating_add(bytes),
                None => self.allocated_known = false,
            }
        }
    }

    pub(crate) fn note_gap(&mut self) {
        self.unknown_gaps = self.unknown_gaps.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_folded_file_propagates_unknown_allocation() {
        let mut dir = DirNode::empty(PathBuf::from("root"));

        dir.fold_file(10, None, true, 0);

        assert_eq!(dir.logical_bytes, 10);
        assert_eq!(dir.folded_bytes, 10);
        assert!(!dir.allocated_known);
    }

    #[test]
    fn duplicate_folded_link_counts_as_entry_without_changing_byte_truth() {
        let mut dir = DirNode::empty(PathBuf::from("root"));

        dir.fold_file(10, None, false, 0);

        assert_eq!(dir.folded_files, 1);
        assert_eq!(dir.age_bands[0].files, 1);
        assert_eq!(dir.logical_bytes, 0);
        assert_eq!(dir.folded_bytes, 0);
        assert_eq!(dir.age_bands[0].bytes, 0);
        assert!(dir.allocated_known);
    }
}
