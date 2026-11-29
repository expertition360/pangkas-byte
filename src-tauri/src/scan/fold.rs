//! Notability decisions and fold arithmetic.
//!
//! A file crosses the boundary as a Notable Item when any of these hold:
//! size ≥ large line, age ≥ staleness threshold, or path inside a
//! category-preserved prefix. Everything else folds into its parent's
//! rollups, split across two age bands relative to the staleness threshold
//! (below half, half-to-full). Files at or beyond the full threshold are
//! never folded, so the bands only ever describe genuinely recent files.

use std::path::{Path, PathBuf};

/// Why a file crossed instead of folding. Mirrors the spec's three-part
/// notability rule; used by tests and future receipts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotableBecause {
    Large,
    Stale,
    PreservedPrefix,
}

/// Decide whether a file is notable. Pure function of the scan options and
/// the file's measured facts.
pub(crate) fn classify_notability(
    logical_bytes: u64,
    modified_epoch: i64,
    now_epoch_secs: i64,
    path: &Path,
    large_bytes: u64,
    stale_secs: u64,
    preserve_prefixes: &[PathBuf],
) -> Option<NotableBecause> {
    if logical_bytes >= large_bytes {
        return Some(NotableBecause::Large);
    }
    let age = age_secs(modified_epoch, now_epoch_secs);
    if age >= stale_secs {
        return Some(NotableBecause::Stale);
    }
    if preserve_prefixes
        .iter()
        .any(|prefix| path_starts_with(path, prefix.as_path()))
    {
        return Some(NotableBecause::PreservedPrefix);
    }
    None
}

/// Age in seconds, clamped at zero so clock skew never produces negative
/// ages (a future mtime means "just touched", not "invalid").
pub(crate) fn age_secs(modified_epoch: i64, now_epoch_secs: i64) -> u64 {
    now_epoch_secs.saturating_sub(modified_epoch).max(0) as u64
}

/// Which age band a folded file lands in: 0 = younger than half the
/// staleness threshold, 1 = between half and the full threshold.
pub(crate) fn fold_band(age_secs: u64, stale_secs: u64) -> usize {
    if age_secs >= stale_secs / 2 {
        1
    } else {
        0
    }
}

/// Case-correct prefix test. Windows and macOS compare case-insensitively;
/// Linux keeps case sensitivity.
pub(crate) fn path_starts_with(path: &Path, prefix: &Path) -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    {
        let lower = |p: &Path| {
            p.components()
                .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
                .collect::<Vec<_>>()
        };
        let p = lower(path);
        let pre = lower(prefix);
        p.len() >= pre.len() && p[..pre.len()] == pre[..]
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        path.starts_with(prefix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts_now() -> i64 {
        1_700_000_000
    }

    #[test]
    fn large_wins_over_everything() {
        let why = classify_notability(
            1000,
            opts_now(),
            opts_now(),
            Path::new("/x"),
            500,
            90 * 86_400,
            &[],
        );
        assert_eq!(why, Some(NotableBecause::Large));
    }

    #[test]
    fn stale_when_past_threshold() {
        let day: i64 = 86_400;
        let why = classify_notability(
            10,
            opts_now() - 91 * day,
            opts_now(),
            Path::new("/x"),
            500,
            90 * 86_400,
            &[],
        );
        assert_eq!(why, Some(NotableBecause::Stale));
    }

    #[test]
    fn fresh_small_unpreserved_folds() {
        let why = classify_notability(
            10,
            opts_now() - 100,
            opts_now(),
            Path::new("/x/a.txt"),
            500,
            90 * 86_400,
            &[],
        );
        assert_eq!(why, None);
    }

    #[test]
    fn preserved_prefix_promotes_small_fresh_file() {
        let prefixes = [PathBuf::from("/home/ada/.npm")];
        let why = classify_notability(
            10,
            opts_now(),
            opts_now(),
            Path::new("/home/ada/.npm/_cacache/x"),
            500,
            90 * 86_400,
            &prefixes,
        );
        assert_eq!(why, Some(NotableBecause::PreservedPrefix));
    }

    #[test]
    fn sibling_paths_do_not_match_prefix() {
        let prefixes = [PathBuf::from("/home/ada/.npm")];
        // "/home/ada/.npmx" shares a string prefix but not a component prefix.
        let why = classify_notability(
            10,
            opts_now(),
            opts_now(),
            Path::new("/home/ada/.npmx/y"),
            500,
            90 * 86_400,
            &prefixes,
        );
        assert_eq!(why, None);
        assert!(!path_starts_with(
            Path::new("/home/ada/.npmx/y"),
            Path::new("/home/ada/.npm")
        ));
    }

    #[test]
    fn age_clamps_future_mtime_to_zero() {
        assert_eq!(age_secs(opts_now() + 500, opts_now()), 0);
    }

    #[test]
    fn bands_split_at_half_threshold() {
        let stale = 100u64;
        assert_eq!(fold_band(10, stale), 0);
        assert_eq!(fold_band(49, stale), 0);
        assert_eq!(fold_band(50, stale), 1);
        assert_eq!(fold_band(99, stale), 1);
        // At or beyond the threshold files are notable, never folded.
        assert_eq!(fold_band(100, stale), 1);
    }
}
