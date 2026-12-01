//! Native deletion and restore ports.

use crate::scan::authority::AuthorizedItem;
#[cfg(not(target_os = "macos"))]
use crate::scan::authority::MetadataIdentity;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;

/// Durable information prepared before a Trash mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TrashPreparation {
    #[cfg(target_os = "macos")]
    MacOs {
        item_bookmark: String,
        original_parent_bookmark: String,
        original_name: String,
    },
    #[cfg(not(target_os = "macos"))]
    OsLimited {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        identity: Option<MetadataIdentity>,
    },
}

/// Exact native receipt used to restore only the item this app moved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TrashReceipt {
    #[cfg(target_os = "macos")]
    MacOs {
        resulting_url: String,
        item_bookmark: String,
        original_parent_bookmark: String,
        original_name: String,
    },
    #[cfg(not(target_os = "macos"))]
    OsLimited {
        id: String,
        name: String,
        original_parent: String,
        time_deleted: i64,
    },
    LegacyPathOnly,
}

/// Restart observation for a Trash mutation whose terminal receipt was not
/// persisted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrashRecovery {
    /// The original object never left its source path.
    Unchanged,
    /// The exact object is in an applicable Trash directory.
    InTrash(TrashReceipt),
}

/// Observation used to reconcile a restore that may have completed before its
/// terminal journal snapshot was persisted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreRecovery {
    InTrash,
    AtDestination,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutationFailure {
    pub reason: String,
    /// True when the filesystem may already have changed.
    pub indeterminate: bool,
}

impl MutationFailure {
    pub fn unchanged(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            indeterminate: false,
        }
    }

    pub fn indeterminate(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            indeterminate: true,
        }
    }
}

pub trait FileDeleter {
    /// Capture durable pre-mutation data. This must not move or remove the item.
    fn prepare_trash(&mut self, item: &AuthorizedItem) -> Result<TrashPreparation, String>;

    /// Move the authorized item to Trash and return the exact native receipt.
    fn trash(
        &mut self,
        item: &AuthorizedItem,
        preparation: &TrashPreparation,
    ) -> Result<TrashReceipt, MutationFailure>;

    /// Remove the authorized item permanently.
    fn permanent(&mut self, item: &AuthorizedItem) -> Result<(), MutationFailure>;
}

pub trait TrashPort {
    /// Reconcile durable pre-mutation data after an interrupted Trash call.
    fn recover_interrupted_trash(
        &self,
        preparation: &TrashPreparation,
        original_path: &Path,
    ) -> Result<TrashRecovery, String>;

    /// Determine which side of an interrupted restore owns the exact item.
    fn reconcile_restore(
        &self,
        receipt: &TrashReceipt,
        original_path: &Path,
    ) -> Result<RestoreRecovery, String>;

    /// Restore exactly one native receipt to `original_path`.
    fn restore_exact(&self, receipt: &TrashReceipt, original_path: &Path) -> Result<(), String>;
}

pub trait OwnerProbe {
    fn running(&self, process_names: &[String]) -> Result<HashSet<String>, String>;
}
