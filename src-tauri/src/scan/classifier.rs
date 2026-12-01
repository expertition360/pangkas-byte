//! Native result classification shared by disk-backed result queries.
//!
//! The rule data is deliberately embedded from the same JSON file used by the
//! TypeScript classifier. Keep the policy and the output shape in this module
//! so a native query cannot drift from the UI's result receipts.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const DAY_SECS: i128 = 86_400;
const DEFAULT_RULE_PACK_JSON: &str = include_str!("../../../src/domain/rule-pack-v1.json");
static DEFAULT_RULE_PACK: OnceLock<RulePack> = OnceLock::new();

pub(crate) fn embedded_rule_pack() -> &'static RulePack {
    DEFAULT_RULE_PACK.get_or_init(|| {
        serde_json::from_str(DEFAULT_RULE_PACK_JSON)
            .expect("embedded classifier rule pack must be valid JSON")
    })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RulePack {
    pub(crate) version: u8,
    pub(crate) promotion_threshold: f64,
    pub(crate) signal_weights: SignalWeights,
    pub(crate) categories: Vec<RuleCategory>,
    #[serde(default)]
    pub(crate) temp_cache_absolute: Vec<String>,
    #[serde(default)]
    pub(crate) temp_cache_home_relative: Vec<String>,
    pub(crate) protected_home_relative: Vec<String>,
    pub(crate) protected_system_absolute: Vec<String>,
    #[serde(default)]
    pub(crate) protected_windows_system_absolute: Vec<String>,
    pub(crate) cloud_sync_prefixes: Vec<String>,
    pub(crate) extension_families: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SignalWeights {
    pub(crate) category_match: f64,
    pub(crate) location_cache: f64,
    pub(crate) location_user_content: f64,
    pub(crate) age_saturating: f64,
    pub(crate) extension_family: f64,
    pub(crate) size_boost_in_cache: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RuleCategory {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) rating: String,
    pub(crate) cost_line: String,
    pub(crate) home_relative_paths: Vec<String>,
    #[serde(default)]
    pub(crate) system_absolute_paths: Vec<String>,
    pub(crate) owner_process_names: Vec<String>,
}

/// Runtime environment overrides and live owner-process snapshot captured at
/// scan start (or deletion policy load) so classification and cleanup agree
/// without polling OS state per file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeClassifierConfig {
    /// Additional `(category_id, absolute_path)` bindings from environment
    /// overrides (e.g. `NPM_CONFIG_CACHE`, `CARGO_HOME`, `GOCACHE`).
    #[serde(default)]
    pub category_absolute_overrides: Vec<(String, String)>,
    /// Additional absolute temp/cache roots (e.g. `XDG_CACHE_HOME`, `TMPDIR`).
    #[serde(default)]
    pub extra_temp_cache_absolute: Vec<String>,
    /// Owner process names observed running at scan start.
    #[serde(default)]
    pub running_owners: Vec<String>,
}

impl RuntimeClassifierConfig {
    pub fn is_empty(&self) -> bool {
        self.category_absolute_overrides.is_empty()
            && self.extra_temp_cache_absolute.is_empty()
            && self.running_owners.is_empty()
    }

    /// Resolve environment-variable cache/temp overrides using a caller-supplied
    /// lookup function (deterministic in unit tests).
    pub fn from_env_with_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        Self::from_env_with_lookup_for_platform(lookup, crate::scan::compile_target_platform())
    }

    pub(crate) fn from_env_with_lookup_for_platform(
        lookup: impl Fn(&str) -> Option<String>,
        platform: &str,
    ) -> Self {
        let pack = embedded_rule_pack();
        let home = if platform == "win32" {
            lookup("USERPROFILE").or_else(|| lookup("HOME"))
        } else {
            lookup("HOME").or_else(|| lookup("USERPROFILE"))
        };
        let home_ref = home.as_deref();
        let mut config = Self::default();
        let mut push_category = |category_id: &str, raw: String| {
            let trimmed = raw.trim();
            if is_safe_runtime_override_path(trimmed, home_ref, platform, pack) {
                let value = trimmed.to_owned();
                let entry = (category_id.to_owned(), value);
                if !config.category_absolute_overrides.contains(&entry) {
                    config.category_absolute_overrides.push(entry);
                }
            }
        };
        let mut push_temp_cache = |raw: String| {
            let trimmed = raw.trim();
            if is_safe_runtime_override_path(trimmed, home_ref, platform, pack) {
                let value = trimmed.to_owned();
                if !config.extra_temp_cache_absolute.contains(&value) {
                    config.extra_temp_cache_absolute.push(value);
                }
            }
        };

        if let Some(value) = lookup("NPM_CONFIG_CACHE") {
            push_category("npm-cache", value);
        }
        if let Some(value) = lookup("PIP_CACHE_DIR") {
            push_category("pip-cache", value);
        }
        if let Some(value) = lookup("UV_CACHE_DIR") {
            push_category("uv-cache", value);
        }
        if let Some(value) = lookup("BUN_INSTALL_CACHE_DIR") {
            push_category("bun-cache", value);
        }
        if let Some(value) = lookup("HOMEBREW_CACHE") {
            push_category("homebrew-cache", value);
        }
        if let Some(value) = lookup("GOCACHE") {
            push_category("go-build-cache", value);
        }
        if let Some(value) = lookup("GOMODCACHE") {
            push_category("go-mod-cache", value);
        } else if let Some(gopath) = lookup("GOPATH") {
            if let Some(first) = first_env_path_entry(&gopath) {
                if is_safe_runtime_override_path(first, home_ref, platform, pack) {
                    push_category("go-mod-cache", join_rule_subpath(first, "pkg/mod"));
                }
            }
        }
        if let Some(cargo_home) = lookup("CARGO_HOME") {
            let base = cargo_home.trim();
            if is_safe_runtime_override_path(base, home_ref, platform, pack) {
                push_category(
                    "cargo-registry-cache",
                    join_rule_subpath(base, "registry/cache"),
                );
                push_category(
                    "cargo-registry-cache",
                    join_rule_subpath(base, "registry/src"),
                );
                push_category("cargo-git-cache", join_rule_subpath(base, "git"));
            }
        }
        if let Some(gradle_home) = lookup("GRADLE_USER_HOME") {
            let base = gradle_home.trim();
            if is_safe_runtime_override_path(base, home_ref, platform, pack) {
                push_category("gradle-cache", join_rule_subpath(base, "caches"));
                push_category("gradle-cache", join_rule_subpath(base, "wrapper/dists"));
                push_category("gradle-cache", join_rule_subpath(base, "daemon"));
            }
        }
        if let Some(xdg_cache) = lookup("XDG_CACHE_HOME") {
            let base = xdg_cache.trim();
            if is_safe_runtime_override_path(base, home_ref, platform, pack) {
                let base = base.to_owned();
                push_temp_cache(base.clone());
                push_category("pip-cache", join_rule_subpath(&base, "pip"));
                push_category("uv-cache", join_rule_subpath(&base, "uv"));
                push_category("yarn-cache", join_rule_subpath(&base, "yarn"));
                push_category("go-build-cache", join_rule_subpath(&base, "go-build"));
                push_category("homebrew-cache", join_rule_subpath(&base, "Homebrew"));
                push_category(
                    "browser-chromium-cache",
                    join_rule_subpath(&base, "google-chrome"),
                );
                push_category(
                    "browser-firefox-cache",
                    join_rule_subpath(&base, "mozilla/firefox"),
                );
                push_category("thumbnail-caches", join_rule_subpath(&base, "thumbnails"));
            }
        }
        for key in ["TMPDIR", "TEMP", "TMP"] {
            if let Some(value) = lookup(key) {
                push_temp_cache(value);
            }
        }
        config
    }

    /// Resolve host environment-variable cache/temp overrides (including
    /// canonicalized symlink targets when those paths exist on disk).
    pub fn from_host_env() -> Self {
        let pack = embedded_rule_pack();
        let platform = crate::scan::compile_target_platform();
        let Some(os_home) = resolve_os_home_dir() else {
            return Self::default();
        };
        let home = os_home.to_string_lossy().into_owned();
        let canonical_home = crate::scan::authority::canonicalize_existing_path(&os_home)
            .ok()
            .map(|path| path.to_string_lossy().into_owned());
        let is_safe_for_host = |candidate: &str| {
            is_safe_runtime_override_path(candidate, Some(&home), platform, pack)
                && canonical_home.as_deref().is_none_or(|resolved_home| {
                    is_safe_runtime_override_path(candidate, Some(resolved_home), platform, pack)
                })
        };

        let mut config = Self::from_env_with_lookup_for_platform(
            |key| match key {
                "HOME" | "USERPROFILE" => Some(home.clone()),
                _ => std::env::var(key).ok(),
            },
            platform,
        );
        let mut safe_categories = Vec::with_capacity(config.category_absolute_overrides.len());
        for (id, raw) in config.category_absolute_overrides {
            if !is_safe_for_host(&raw) {
                continue;
            }
            match crate::scan::authority::canonicalize_existing_path(Path::new(&raw)) {
                Ok(canonical) => {
                    let canonical_str = canonical.to_string_lossy().into_owned();
                    if !is_safe_for_host(&canonical_str) {
                        continue;
                    }
                    let raw_entry = (id.clone(), raw);
                    if !safe_categories.contains(&raw_entry) {
                        safe_categories.push(raw_entry);
                    }
                    let canonical_entry = (id, canonical_str);
                    if !safe_categories.contains(&canonical_entry) {
                        safe_categories.push(canonical_entry);
                    }
                }
                Err(_) => {
                    let raw_entry = (id, raw);
                    if !safe_categories.contains(&raw_entry) {
                        safe_categories.push(raw_entry);
                    }
                }
            }
        }
        config.category_absolute_overrides = safe_categories;

        let mut safe_temps = Vec::with_capacity(config.extra_temp_cache_absolute.len());
        for raw in config.extra_temp_cache_absolute {
            if !is_safe_for_host(&raw) {
                continue;
            }
            match crate::scan::authority::canonicalize_existing_path(Path::new(&raw)) {
                Ok(canonical) => {
                    let canonical_str = canonical.to_string_lossy().into_owned();
                    if !is_safe_for_host(&canonical_str) {
                        continue;
                    }
                    if !safe_temps.contains(&raw) {
                        safe_temps.push(raw);
                    }
                    if !safe_temps.contains(&canonical_str) {
                        safe_temps.push(canonical_str);
                    }
                }
                Err(_) => {
                    if !safe_temps.contains(&raw) {
                        safe_temps.push(raw);
                    }
                }
            }
        }
        config.extra_temp_cache_absolute = safe_temps;
        config
    }

    /// Resolve host environment overrides and snapshot currently running owner
    /// processes once for a production scan.
    pub fn detect_host() -> Self {
        let mut config = Self::from_host_env();
        let owner_names = all_owner_process_names();
        if !owner_names.is_empty() {
            use crate::deletion::ports::OwnerProbe as _;
            let probe = crate::deletion::os::OsOwnerProbe;
            if let Ok(running) = probe.running(&owner_names) {
                let mut sorted: Vec<String> = running.into_iter().collect();
                sorted.sort();
                config.running_owners = sorted;
            }
        }
        config
    }

    /// Category override paths that should cross the scan's notability fold.
    pub fn preserve_prefixes(&self) -> Vec<PathBuf> {
        let mut seen = HashSet::new();
        let mut prefixes = Vec::new();
        for (_, raw) in &self.category_absolute_overrides {
            if seen.insert(raw.clone()) {
                prefixes.push(PathBuf::from(raw));
            }
        }
        prefixes
    }
}

const OS_TRASH_SEGMENTS_LOWER: &[&str] = &[".trashes", "$recycle.bin"];

/// Top-level user directories inside `$HOME` that must never be promoted by
/// runtime cache environment-variable overrides (even when users may manually
/// move individual files inside them to Trash).
const RUNTIME_OVERRIDE_DENIED_HOME_ROOTS_LOWER: &[&str] = &[
    "downloads",
    "public",
    "sites",
    "applications",
    "saved games",
    "contacts",
    "favorites",
    "links",
    "searches",
    "3d objects",
    ".trash",
];

pub(crate) fn is_os_trash_segment_raw(segment: &str) -> bool {
    OS_TRASH_SEGMENTS_LOWER
        .iter()
        .any(|target| eq_ignore_case(segment, target))
}

pub(crate) fn contains_os_trash_segment(segments_lower: &[String]) -> bool {
    segments_lower
        .iter()
        .any(|segment| OS_TRASH_SEGMENTS_LOWER.contains(&segment.as_str()))
}

pub(crate) fn is_valid_home_str(home: &str, platform: &str) -> bool {
    let trimmed = home.trim();
    if trimmed.is_empty() || !is_absolute_rule_path(trimmed) {
        return false;
    }
    let unified = trimmed.replace('\\', "/");
    let is_unc = (unified.starts_with("//") && !unified.starts_with("//?/"))
        || unified.starts_with("//?/UNC/")
        || unified.starts_with("//?/unc/");
    if is_unc {
        return false;
    }
    let (segments, has_traversal) = parse_path_segments(trimmed, platform == "win32");
    if has_traversal {
        return false;
    }
    !system_comparable_segments(&segments, platform).is_empty()
}

pub(crate) fn is_valid_home_path(path: &Path) -> bool {
    let text = path.to_string_lossy();
    is_valid_home_str(text.as_ref(), crate::scan::compile_target_platform())
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn os_account_home_dir() -> Option<PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt as _;

    // SAFETY: `geteuid` and `sysconf` have no memory-safety preconditions.
    let uid = unsafe { libc::geteuid() };
    let initial_size = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) };
    let mut buf_len = usize::try_from(initial_size)
        .ok()
        .filter(|&size| size > 0)
        .unwrap_or(16_384)
        .min(1_048_576);
    loop {
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let mut buf = vec![0_u8; buf_len];
        // SAFETY: `pwd`, `buf`, and `result` are valid writable allocations for
        // the duration of the `getpwuid_r` call and `buf.len()` matches `buf`.
        let rc = unsafe {
            libc::getpwuid_r(
                uid,
                &mut pwd,
                buf.as_mut_ptr().cast::<libc::c_char>(),
                buf.len(),
                &mut result,
            )
        };
        if rc == libc::ERANGE && buf_len < 1_048_576 {
            buf_len = (buf_len * 2).min(1_048_576);
            continue;
        }
        if rc != 0 || result.is_null() || pwd.pw_dir.is_null() {
            return None;
        }
        // SAFETY: On success `getpwuid_r` writes a NUL-terminated string inside
        // `buf`, which stays live until this function returns.
        let bytes = unsafe { CStr::from_ptr(pwd.pw_dir) }.to_bytes();
        if bytes.is_empty() {
            return None;
        }
        return Some(PathBuf::from(OsStr::from_bytes(bytes)));
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn os_account_home_dir() -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt as _;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_Profile, SHGetKnownFolderPath};

    let mut raw: *mut u16 = std::ptr::null_mut();
    // SAFETY: `FOLDERID_Profile` is a static GUID, `raw` is a valid out pointer,
    // and any non-null buffer returned by `SHGetKnownFolderPath` is freed below.
    let hr = unsafe { SHGetKnownFolderPath(&FOLDERID_Profile, 0, std::ptr::null_mut(), &mut raw) };
    if raw.is_null() {
        return None;
    }
    let path = if hr >= 0 {
        let mut len = 0_usize;
        // SAFETY: On success `SHGetKnownFolderPath` returns a NUL-terminated UTF-16 string.
        while unsafe { *raw.add(len) } != 0 {
            len += 1;
        }
        let slice = unsafe { std::slice::from_raw_parts(raw, len) };
        (!slice.is_empty()).then(|| PathBuf::from(OsString::from_wide(slice)))
    } else {
        None
    };
    // SAFETY: `raw` was allocated by `SHGetKnownFolderPath` and is freed once here.
    unsafe { CoTaskMemFree(raw.cast()) };
    path
}

#[cfg(not(any(unix, windows)))]
fn os_account_home_dir() -> Option<PathBuf> {
    None
}

/// Resolve the user's home directory from the operating system account first,
/// falling back to `HOME` / `USERPROFILE` only if the OS query is unavailable.
/// Never returns an empty path, relative path, UNC path, or filesystem root.
pub(crate) fn resolve_os_home_dir() -> Option<PathBuf> {
    let platform = crate::scan::compile_target_platform();
    let is_usable = |candidate: &Path| {
        let text = candidate.to_string_lossy();
        is_valid_home_str(text.as_ref(), platform) && candidate.is_dir()
    };
    if let Some(os_home) = os_account_home_dir() {
        if is_usable(&os_home) {
            return Some(os_home);
        }
    }
    let env_home = {
        #[cfg(windows)]
        {
            std::env::var_os("USERPROFILE")
        }
        #[cfg(not(windows))]
        {
            std::env::var_os("HOME")
        }
    }
    .map(PathBuf::from)?;
    is_usable(&env_home).then_some(env_home)
}

fn is_absolute_rule_path(raw: &str) -> bool {
    if raw.is_empty() {
        return false;
    }
    let bytes = raw.as_bytes();
    if bytes[0] == b'/' || raw.starts_with(r"\\") {
        return true;
    }
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

/// Guard against broad or poisoned environment-variable overrides (such as
/// `NPM_CONFIG_CACHE=/`, `C:\`, `$HOME`, `~/Downloads`, or protected-zone
/// ancestors) that would otherwise promote personal or system folders to
/// `Safe to clean`.
pub(crate) fn is_safe_runtime_override_path(
    raw: &str,
    home_path: Option<&str>,
    platform: &str,
    pack: &RulePack,
) -> bool {
    let Some(home) = home_path.filter(|value| is_valid_home_str(value, platform)) else {
        return false;
    };
    let trimmed = raw.trim();
    if !is_absolute_rule_path(trimmed) {
        return false;
    }
    let case_fold = platform == "win32" || platform == "darwin";
    let (segments, has_traversal) = parse_path_segments(trimmed, case_fold);
    if has_traversal || segments.is_empty() {
        return false;
    }
    let unified = trimmed.replace('\\', "/");
    let is_unc = (unified.starts_with("//") && !unified.starts_with("//?/"))
        || unified.starts_with("//?/UNC/")
        || unified.starts_with("//?/unc/");
    if is_unc {
        if segments.len() < 3 {
            return false;
        }
    } else if is_windows_drive_segment(&segments[0]) && segments.len() < 2 {
        return false;
    }

    let segments_lower = if case_fold {
        segments.clone()
    } else {
        lowercase_segments(&segments)
    };
    if contains_os_trash_segment(&segments_lower) {
        return false;
    }
    for prefix in &pack.cloud_sync_prefixes {
        let cloud_segments = segments_of(prefix, true);
        if !cloud_segments.is_empty() && contains_cloud_run(&segments_lower, &cloud_segments) {
            return false;
        }
    }

    let sys_segments = system_comparable_segments(&segments, platform);
    let sys_rules = if platform == "win32" && !pack.protected_windows_system_absolute.is_empty() {
        &pack.protected_windows_system_absolute
    } else {
        &pack.protected_system_absolute
    };
    for zone in sys_rules {
        let zone_segments = segments_of(zone, case_fold);
        if !zone_segments.is_empty()
            && (starts_with_segments(sys_segments, &zone_segments)
                || starts_with_segments(&zone_segments, sys_segments))
        {
            return false;
        }
    }

    let home_segments = segments_of(home, case_fold);
    if system_comparable_segments(&home_segments, platform).is_empty() {
        return false;
    }
    if starts_with_segments(&home_segments, &segments) {
        return false;
    }
    if starts_with_segments(&segments, &home_segments) {
        let home_rel = &segments[home_segments.len()..];
        let home_rel_lower = if case_fold {
            home_rel.to_vec()
        } else {
            lowercase_segments(home_rel)
        };
        if home_rel_lower.is_empty() {
            return false;
        }
        if RUNTIME_OVERRIDE_DENIED_HOME_ROOTS_LOWER.contains(&home_rel_lower[0].as_str()) {
            return false;
        }
        // Never allow an override to target a top-level user directory directly
        // inside `$HOME` (such as `~/Projects`, `~/Work`, or `~/Backups`) unless
        // it is explicitly a dot-directory or cache/temp directory name.
        if home_rel_lower.len() == 1
            && !home_rel_lower[0].starts_with('.')
            && !home_rel_lower[0].contains("cache")
            && !home_rel_lower[0].contains("tmp")
            && !home_rel_lower[0].contains("temp")
        {
            return false;
        }
        for zone in &pack.protected_home_relative {
            let zone_segments = segments_of(zone, case_fold);
            if !zone_segments.is_empty()
                && (starts_with_segments(home_rel, &zone_segments)
                    || starts_with_segments(&zone_segments, home_rel))
            {
                return false;
            }
        }
        for prefix in &pack.cloud_sync_prefixes {
            let cloud_segments = segments_of(prefix, true);
            if !cloud_segments.is_empty()
                && (starts_with_cloud_segments(&home_rel_lower, &cloud_segments)
                    || starts_with_cloud_segments(&cloud_segments, &home_rel_lower))
            {
                return false;
            }
        }
    }

    true
}

fn first_env_path_entry(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let sep = if trimmed.contains(';') || is_windows_drive_prefix(trimmed) {
        ';'
    } else {
        ':'
    };
    trimmed
        .split(sep)
        .map(str::trim)
        .find(|entry| is_absolute_rule_path(entry))
}

fn is_windows_drive_prefix(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn join_rule_subpath(base: &str, relative: &str) -> String {
    let sep = if base.contains('\\') && !base.contains('/') {
        '\\'
    } else {
        '/'
    };
    let trimmed = base.trim_end_matches(['/', '\\']);
    let rel = relative.replace('/', &sep.to_string());
    format!("{trimmed}{sep}{rel}")
}

fn all_owner_process_names() -> Vec<String> {
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for category in &embedded_rule_pack().categories {
        for owner in &category.owner_process_names {
            if seen.insert(owner.clone()) {
                names.push(owner.clone());
            }
        }
    }
    names
}

/// Flags that are independent of the action verdict.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Flags {
    pub large: bool,
    pub stale: bool,
}

/// One scored input and the measurement behind its points.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalContribution {
    pub id: String,
    pub label: String,
    pub points: f64,
    pub detail: String,
}

/// The category portion of a receipt.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Category {
    pub id: String,
    pub label: String,
    pub rating: String,
}

/// Complete classifier evidence for one item.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub verdict: String,
    pub score: f64,
    pub flags: Flags,
    pub signals: Vec<SignalContribution>,
    pub vetoes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<Category>,
    pub owner_process_names: Vec<String>,
}

/// Result returned by [`Classifier::classify`].
pub type Classification = Receipt;

/// Allocation-light classification fields persisted for result filtering.
/// Full evidence strings are built only when the UI requests a visible row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ClassificationIndex {
    pub verdict_safe: bool,
    pub permanent_safe: bool,
    pub category_index: Option<u8>,
    pub protected_for_deletion: bool,
    pub large: bool,
    pub stale: bool,
}

/// Inherited directory-level classification state propagated down the DFS stack.
///
/// Outside the handful of ancestor directories leading into `$HOME`, categories,
/// protected zones, or multi-segment cloud prefixes, child directories and files
/// inherit this compact `Copy` value with zero path parsing or heap allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DirClassContext {
    category_index: Option<usize>,
    in_system_zone: bool,
    in_home_protected_zone: bool,
    in_cloud_sync: bool,
    is_protected_ancestor: bool,
    in_temp_cache_zone: bool,
    has_parent_traversal: bool,
    needs_child_reeval: bool,
    at_multi_cloud_prefix: bool,
}

impl DirClassContext {
    fn fast_inherit(&self) -> bool {
        !self.needs_child_reeval && !self.at_multi_cloud_prefix
    }
}

/// The serializable shape returned for a normal result receipt.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TriageItem {
    pub path: String,
    pub name: String,
    pub kind: String,
    pub deletion_authorized: bool,
    pub logical_bytes: u64,
    pub modified_time: Option<i64>,
    pub receipt: Classification,
    pub category_label: Option<String>,
    pub cost_line: Option<String>,
    pub vetoes: Vec<String>,
    pub owner_process_names: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_token: Option<String>,
}

/// A review item with the cleanup estimate used by batch review.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CleanupReviewItem {
    #[serde(flatten)]
    pub item: TriageItem,
    #[serde(rename = "estimatedCleanupBytes")]
    pub estimated_cleanup_bytes: u64,
}

/// Immutable context and rule pack used for one result query.
#[derive(Debug, Clone)]
pub struct Classifier {
    platform: String,
    now_epoch_secs: u64,
    stale_secs: u64,
    large_bytes: u64,
    pack: RulePack,
    home_segments: Vec<String>,
    category_paths: Vec<Vec<Vec<String>>>,
    category_system_paths: Vec<Vec<Vec<String>>>,
    category_override_paths: Vec<Vec<Vec<String>>>,
    category_running_owners: Vec<Vec<String>>,
    temp_cache_system_paths: Vec<Vec<String>>,
    temp_cache_override_paths: Vec<Vec<String>>,
    temp_cache_home_paths: Vec<Vec<String>>,
    protected_home_paths: Vec<Vec<String>>,
    protected_system_paths: Vec<Vec<String>>,
    cloud_sync_paths: Vec<Vec<String>>,
    single_cloud_segments: Vec<String>,
    multi_cloud_heads: Vec<String>,
}

impl Classifier {
    /// Look up a rule-pack category by its stored index.
    pub(crate) fn category_by_index(&self, index: usize) -> Option<&RuleCategory> {
        self.pack.categories.get(index)
    }

    /// Create a classifier with the scan's home, platform, clock, and limits.
    ///
    /// `platform` follows the TypeScript contract: `darwin`, `linux`, or
    /// `win32`. Both `win32` and `darwin` enable case-folded path comparisons.
    pub fn new(
        home_path: impl AsRef<str>,
        platform: impl AsRef<str>,
        now_epoch_secs: u64,
        stale_secs: u64,
        large_bytes: u64,
    ) -> Self {
        Self::with_runtime_config(
            home_path,
            platform,
            now_epoch_secs,
            stale_secs,
            large_bytes,
            &RuntimeClassifierConfig::default(),
        )
    }

    /// Create a classifier with explicit runtime environment overrides and a
    /// snapshot of running owner processes.
    pub fn with_runtime_config(
        home_path: impl AsRef<str>,
        platform: impl AsRef<str>,
        now_epoch_secs: u64,
        stale_secs: u64,
        large_bytes: u64,
        runtime: &RuntimeClassifierConfig,
    ) -> Self {
        let pack = embedded_rule_pack().clone();
        let home_path = home_path.as_ref().to_owned();
        let platform = platform.as_ref().to_owned();
        let case_fold = platform == "win32" || platform == "darwin";
        let home_segments = if is_valid_home_str(&home_path, &platform) {
            segments_of(&home_path, case_fold)
        } else {
            Vec::new()
        };
        let category_paths = pack
            .categories
            .iter()
            .map(|category| {
                category
                    .home_relative_paths
                    .iter()
                    .map(|path| segments_of(path, true))
                    .filter(|segments| !segments.is_empty())
                    .collect()
            })
            .collect();
        let category_system_paths = pack
            .categories
            .iter()
            .map(|category| {
                category
                    .system_absolute_paths
                    .iter()
                    .map(|path| segments_of(path, true))
                    .filter(|segments| !segments.is_empty())
                    .collect()
            })
            .collect();
        let category_override_paths = pack
            .categories
            .iter()
            .map(|category| {
                runtime
                    .category_absolute_overrides
                    .iter()
                    .filter(|(id, path)| {
                        id == &category.id
                            && is_safe_runtime_override_path(
                                path,
                                Some(&home_path),
                                &platform,
                                &pack,
                            )
                    })
                    .map(|(_, path)| segments_of(path, true))
                    .filter(|segments| !segments.is_empty())
                    .collect()
            })
            .collect();
        let running_set: HashSet<String> = runtime
            .running_owners
            .iter()
            .map(|name| normalize_process_name(name))
            .collect();
        let category_running_owners = pack
            .categories
            .iter()
            .map(|category| {
                if running_set.is_empty() || category.owner_process_names.is_empty() {
                    return Vec::new();
                }
                let mut seen = HashSet::new();
                let mut matched = Vec::new();
                for owner in &category.owner_process_names {
                    let normalized = normalize_process_name(owner);
                    if running_set.contains(&normalized) && seen.insert(normalized) {
                        matched.push(owner.clone());
                    }
                }
                matched
            })
            .collect();
        let temp_cache_system_paths = pack
            .temp_cache_absolute
            .iter()
            .map(|path| segments_of(path, true))
            .filter(|segments| !segments.is_empty())
            .collect();
        let temp_cache_override_paths = runtime
            .extra_temp_cache_absolute
            .iter()
            .filter(|path| is_safe_runtime_override_path(path, Some(&home_path), &platform, &pack))
            .map(|path| segments_of(path, true))
            .filter(|segments| !segments.is_empty())
            .collect();
        let temp_cache_home_paths = pack
            .temp_cache_home_relative
            .iter()
            .map(|path| segments_of(path, true))
            .filter(|segments| !segments.is_empty())
            .collect();
        let protected_home_paths = pack
            .protected_home_relative
            .iter()
            .map(|path| segments_of(path, case_fold))
            .collect();
        let protected_system_source =
            if platform == "win32" && !pack.protected_windows_system_absolute.is_empty() {
                &pack.protected_windows_system_absolute
            } else {
                &pack.protected_system_absolute
            };
        let protected_system_paths = protected_system_source
            .iter()
            .map(|path| segments_of(path, case_fold))
            .collect();
        let cloud_sync_paths: Vec<Vec<String>> = pack
            .cloud_sync_prefixes
            .iter()
            .map(|path| segments_of(path, true))
            .collect();
        let mut single_cloud_segments = Vec::new();
        let mut multi_cloud_heads = Vec::new();
        for segments in &cloud_sync_paths {
            match segments.as_slice() {
                [single] => {
                    if !single_cloud_segments.contains(single) {
                        single_cloud_segments.push(single.clone());
                    }
                }
                [head, ..] => {
                    if !multi_cloud_heads.contains(head) {
                        multi_cloud_heads.push(head.clone());
                    }
                }
                [] => {}
            }
        }
        Self {
            platform,
            now_epoch_secs,
            stale_secs,
            large_bytes,
            pack,
            home_segments,
            category_paths,
            category_system_paths,
            category_override_paths,
            category_running_owners,
            temp_cache_system_paths,
            temp_cache_override_paths,
            temp_cache_home_paths,
            protected_home_paths,
            protected_system_paths,
            cloud_sync_paths,
            single_cloud_segments,
            multi_cloud_heads,
        }
    }

    /// Classify one absolute path using the embedded rule pack.
    pub fn classify(
        &self,
        path: &str,
        logical_bytes: u64,
        modified_time: Option<i64>,
        is_dir: bool,
    ) -> Classification {
        let evaluation = self.evaluate(path, logical_bytes, modified_time, is_dir);
        let mut signals = Vec::new();

        if let Some(category) = evaluation.category {
            if category.rating != "risky" {
                signals.push(SignalContribution {
                    id: "category".to_owned(),
                    label: format!("Category: {}", category.label),
                    points: self.pack.signal_weights.category_match,
                    detail: format!("matched {} ({})", category.id, category.rating),
                });
            } else {
                signals.push(SignalContribution {
                    id: "category".to_owned(),
                    label: format!("Category: {}", category.label),
                    points: 0.0,
                    detail: "risky category contributes zero positive points".to_owned(),
                });
            }
        }

        if evaluation.location_points != 0.0 {
            signals.push(SignalContribution {
                id: "location".to_owned(),
                label: match evaluation.location_class {
                    LocationClass::CacheTemp => "Inside a temp/cache location".to_owned(),
                    LocationClass::UserContent => "Inside user content".to_owned(),
                    LocationClass::Other => String::new(),
                },
                points: evaluation.location_points,
                detail: evaluation.location_class.as_str().to_owned(),
            });
        }

        if evaluation.age_points != 0.0 {
            signals.push(SignalContribution {
                id: "age".to_owned(),
                label: "Untouched for a long time".to_owned(),
                points: evaluation.age_points,
                detail: format!(
                    "{} days since modified",
                    evaluation.age_days.expect("age points require an age")
                ),
            });
        }

        if evaluation.extension_family {
            signals.push(SignalContribution {
                id: "extension".to_owned(),
                label: "Regenerable file type".to_owned(),
                points: self.pack.signal_weights.extension_family,
                detail: format!(".{}", evaluation.extension),
            });
        }

        if evaluation.size_points > 0.0 {
            signals.push(SignalContribution {
                id: "size".to_owned(),
                label: "Large within cache location".to_owned(),
                points: evaluation.size_points,
                detail: format!("{logical_bytes} bytes"),
            });
        }

        let mut vetoes = Vec::new();
        if evaluation.has_parent_traversal {
            vetoes.push("path contains parent-directory traversal".to_owned());
        }
        if evaluation.zones.in_system_zone {
            vetoes.push("protected system directory".to_owned());
        }
        if evaluation.zones.in_home_protected_zone {
            vetoes.push("inside your personal folders".to_owned());
        }
        if evaluation.zones.in_cloud_sync {
            vetoes.push("inside a synced folder, so deletion spreads everywhere".to_owned());
        }
        if !evaluation.running_owners.is_empty() {
            vetoes.push(format!(
                "owning application is running: {}",
                evaluation.running_owners.join(", ")
            ));
        }

        let flags = Flags {
            large: evaluation.large,
            stale: evaluation.stale,
        };

        let category_receipt = evaluation.category.map(|item| Category {
            id: item.id.clone(),
            label: item.label.clone(),
            rating: item.rating.clone(),
        });
        let owner_process_names = evaluation
            .category
            .map(|item| item.owner_process_names.clone())
            .unwrap_or_default();

        Receipt {
            verdict: if evaluation.verdict_safe {
                "safe"
            } else {
                "review"
            }
            .to_owned(),
            score: evaluation.score,
            flags,
            signals,
            vetoes,
            category: category_receipt,
            owner_process_names,
        }
    }

    /// Compute only the fields indexed by the scan store. This avoids building
    /// evidence strings for every filesystem entry during ingest.
    pub(crate) fn classify_index(
        &self,
        path: &str,
        logical_bytes: u64,
        modified_time: Option<i64>,
        is_dir: bool,
    ) -> ClassificationIndex {
        let evaluation = self.evaluate(path, logical_bytes, modified_time, is_dir);
        ClassificationIndex {
            verdict_safe: evaluation.verdict_safe,
            permanent_safe: evaluation.permanent_safe,
            category_index: evaluation
                .category_index
                .and_then(|idx| u8::try_from(idx).ok()),
            protected_for_deletion: evaluation.protected_for_deletion,
            large: evaluation.large,
            stale: evaluation.stale,
        }
    }

    /// Fast deletion-protection check for folded (non-visible) files.
    pub(crate) fn is_file_protected_for_deletion(
        &self,
        parent: Option<&DirClassContext>,
        path: &Path,
        file_name: &str,
    ) -> bool {
        if let Some(dir_ctx) = parent {
            if dir_ctx.fast_inherit()
                && !file_name.is_empty()
                && file_name != "."
                && file_name != ".."
                && !file_name.contains('\\')
                && !file_name.contains('/')
            {
                return dir_ctx.has_parent_traversal
                    || dir_ctx.in_system_zone
                    || dir_ctx.in_home_protected_zone
                    || dir_ctx.in_cloud_sync
                    || is_os_trash_segment_raw(file_name)
                    || self.matches_single_cloud_name(file_name);
            }
        }
        let path_str = path.to_string_lossy();
        self.classify_index(path_str.as_ref(), 0, None, false)
            .protected_for_deletion
    }

    /// Compute the inherited classification context for one directory path.
    pub(crate) fn dir_context(&self, dir_path: &str) -> DirClassContext {
        let case_fold = self.platform == "win32" || self.platform == "darwin";
        let (absolute_segments, has_parent_traversal) = parse_path_segments(dir_path, case_fold);
        let is_under_home = !self.home_segments.is_empty()
            && starts_with_segments(&absolute_segments, &self.home_segments);
        let is_home_ancestor = !self.home_segments.is_empty()
            && absolute_segments.len() < self.home_segments.len()
            && (absolute_segments.is_empty()
                || starts_with_segments(&self.home_segments, &absolute_segments));
        let home_relative = if is_under_home {
            &absolute_segments[self.home_segments.len()..]
        } else {
            &[]
        };
        let lowered_home;
        let home_relative_lowered = if case_fold {
            home_relative
        } else {
            lowered_home = lowercase_segments(home_relative);
            &lowered_home
        };
        let lowered_absolute;
        let absolute_segments_lowered = if case_fold {
            absolute_segments.as_slice()
        } else {
            lowered_absolute = lowercase_segments(&absolute_segments);
            &lowered_absolute
        };

        let system_segments_lowered =
            system_comparable_segments(absolute_segments_lowered, &self.platform);
        let category_index = match_category_index(
            home_relative_lowered,
            system_segments_lowered,
            absolute_segments_lowered,
            &self.category_paths,
            &self.category_system_paths,
            &self.category_override_paths,
        );
        let system_segments = system_comparable_segments(&absolute_segments, &self.platform);
        let zones = check_zones(
            system_segments,
            absolute_segments_lowered,
            home_relative,
            home_relative_lowered,
            is_under_home,
            &self.protected_system_paths,
            &self.protected_home_paths,
            &self.cloud_sync_paths,
        );
        let in_temp_cache_zone = !zones.in_home_protected_zone
            && self.is_in_temp_cache_zone(
                system_segments_lowered,
                absolute_segments_lowered,
                home_relative_lowered,
                is_under_home,
            );

        let needs_system = !zones.in_system_zone
            && self
                .protected_system_paths
                .iter()
                .any(|zone| is_strict_segment_prefix(system_segments, zone));
        let needs_home_zone = is_under_home
            && !zones.in_home_protected_zone
            && self
                .protected_home_paths
                .iter()
                .any(|zone| is_strict_segment_prefix(home_relative, zone));
        // `match_category_index` picks the earliest matching category in
        // declaration order, so a descendant can still override the current
        // category if a higher-priority category (lower index) sits beneath it
        // (for example, an env override nested inside a lower-priority folder).
        let higher_priority_limit = category_index.unwrap_or(self.pack.categories.len());
        let needs_category = (0..higher_priority_limit).any(|idx| {
            (is_under_home
                && self.category_paths[idx]
                    .iter()
                    .any(|prefix| is_strict_segment_prefix(home_relative_lowered, prefix)))
                || self.category_system_paths[idx]
                    .iter()
                    .any(|prefix| is_strict_segment_prefix(system_segments_lowered, prefix))
                || self.category_override_paths[idx]
                    .iter()
                    .any(|prefix| is_strict_segment_prefix(absolute_segments_lowered, prefix))
        });
        let needs_temp_cache = !in_temp_cache_zone
            && !zones.in_home_protected_zone
            && (self
                .temp_cache_system_paths
                .iter()
                .any(|zone| is_strict_segment_prefix(system_segments_lowered, zone))
                || self
                    .temp_cache_override_paths
                    .iter()
                    .any(|zone| is_strict_segment_prefix(absolute_segments_lowered, zone))
                || (is_under_home
                    && self
                        .temp_cache_home_paths
                        .iter()
                        .any(|zone| is_strict_segment_prefix(home_relative_lowered, zone))));
        let at_multi_cloud_prefix = !zones.in_cloud_sync
            && has_trailing_cloud_prefix(absolute_segments_lowered, &self.cloud_sync_paths);
        let has_cloud_home_ancestor = is_under_home
            && !zones.in_cloud_sync
            && self
                .cloud_sync_paths
                .iter()
                .any(|prefix| is_strict_segment_prefix(home_relative_lowered, prefix));
        let is_exact_home = is_under_home && home_relative.is_empty();
        let is_protected_ancestor = is_home_ancestor
            || is_exact_home
            || needs_system
            || needs_home_zone
            || has_cloud_home_ancestor;

        DirClassContext {
            category_index,
            in_system_zone: zones.in_system_zone,
            in_home_protected_zone: zones.in_home_protected_zone,
            in_cloud_sync: zones.in_cloud_sync,
            is_protected_ancestor,
            in_temp_cache_zone,
            has_parent_traversal,
            needs_child_reeval: is_home_ancestor
                || needs_system
                || needs_home_zone
                || needs_category
                || needs_temp_cache,
            at_multi_cloud_prefix,
        }
    }

    /// Resolve a child directory's classification context from its parent.
    /// Copies the parent context in O(1) when the child cannot cross any rule
    /// or cloud-sync boundary.
    pub(crate) fn child_dir_context(
        &self,
        parent: &DirClassContext,
        child_path: &str,
        child_name: &str,
    ) -> DirClassContext {
        if !parent.fast_inherit()
            || child_name.is_empty()
            || child_name == "."
            || child_name == ".."
            || child_name.contains('\\')
            || child_name.contains('/')
        {
            return self.dir_context(child_path);
        }
        if (!parent.in_system_zone && is_os_trash_segment_raw(child_name))
            || (!parent.in_cloud_sync
                && (self.matches_single_cloud_name(child_name)
                    || self.matches_multi_cloud_head_name(child_name)))
        {
            return self.dir_context(child_path);
        }
        *parent
    }

    /// Classify a directory using its already-resolved [`DirClassContext`].
    pub(crate) fn classify_directory_index(
        &self,
        dir_ctx: &DirClassContext,
        dir_name: &str,
        logical_bytes: u64,
    ) -> ClassificationIndex {
        self.score_from_resolved(
            dir_ctx.category_index,
            ZoneCheckResult {
                in_system_zone: dir_ctx.in_system_zone,
                in_home_protected_zone: dir_ctx.in_home_protected_zone,
                in_cloud_sync: dir_ctx.in_cloud_sync,
            },
            dir_ctx.is_protected_ancestor,
            dir_ctx.in_temp_cache_zone,
            dir_ctx.has_parent_traversal,
            dir_name,
            logical_bytes,
            None,
            true,
        )
    }

    /// Classify a file inside `parent` with zero path allocations on the common
    /// path. Falls back to full path classification only on rare rule-boundary
    /// directories or names containing path separators.
    pub(crate) fn classify_index_in_dir(
        &self,
        parent: &DirClassContext,
        full_path: &str,
        file_name: &str,
        logical_bytes: u64,
        modified_time: Option<i64>,
    ) -> ClassificationIndex {
        if !parent.fast_inherit()
            || file_name.is_empty()
            || file_name == "."
            || file_name == ".."
            || file_name.contains('\\')
            || file_name.contains('/')
        {
            return self.classify_index(full_path, logical_bytes, modified_time, false);
        }
        let in_system_zone = parent.in_system_zone || is_os_trash_segment_raw(file_name);
        let in_cloud_sync = parent.in_cloud_sync || self.matches_single_cloud_name(file_name);
        self.score_from_resolved(
            parent.category_index,
            ZoneCheckResult {
                in_system_zone,
                in_home_protected_zone: parent.in_home_protected_zone,
                in_cloud_sync,
            },
            false,
            parent.in_temp_cache_zone,
            parent.has_parent_traversal,
            file_name,
            logical_bytes,
            modified_time,
            false,
        )
    }

    fn is_in_temp_cache_zone(
        &self,
        system_segments_lowered: &[String],
        absolute_segments_lowered: &[String],
        home_relative_lowered: &[String],
        is_under_home: bool,
    ) -> bool {
        self.temp_cache_system_paths
            .iter()
            .any(|zone| starts_with_segments(system_segments_lowered, zone))
            || self
                .temp_cache_override_paths
                .iter()
                .any(|zone| starts_with_segments(absolute_segments_lowered, zone))
            || (is_under_home
                && self
                    .temp_cache_home_paths
                    .iter()
                    .any(|zone| starts_with_segments(home_relative_lowered, zone)))
    }

    fn matches_single_cloud_name(&self, name: &str) -> bool {
        self.single_cloud_segments
            .iter()
            .any(|target| matches_cloud_segment_raw(name, target))
    }

    fn matches_multi_cloud_head_name(&self, name: &str) -> bool {
        self.multi_cloud_heads
            .iter()
            .any(|target| matches_cloud_segment_raw(name, target))
    }

    #[allow(clippy::too_many_arguments)]
    fn score_from_resolved(
        &self,
        category_index: Option<usize>,
        zones: ZoneCheckResult,
        is_protected_ancestor: bool,
        in_temp_cache_zone: bool,
        has_parent_traversal: bool,
        file_name: &str,
        logical_bytes: u64,
        modified_time: Option<i64>,
        is_dir: bool,
    ) -> ClassificationIndex {
        let category = category_index.map(|index| &self.pack.categories[index]);
        let category_index_u8 = category_index.and_then(|index| u8::try_from(index).ok());
        let age_secs = modified_time.map(|modified| {
            (i128::from(self.now_epoch_secs) - i128::from(modified)).max(0) as u128
        });
        let large = logical_bytes >= self.large_bytes;
        let stale = age_secs.is_some_and(|secs| secs >= u128::from(self.stale_secs));
        let protected_for_deletion = has_parent_traversal
            || zones.in_system_zone
            || zones.in_home_protected_zone
            || zones.in_cloud_sync
            || (is_dir && is_protected_ancestor);
        let is_risky_or_caution = category.is_some_and(|item| item.rating != "safe");
        let owner_running =
            category_index.is_some_and(|index| !self.category_running_owners[index].is_empty());
        if protected_for_deletion || owner_running || is_risky_or_caution {
            return ClassificationIndex {
                verdict_safe: false,
                permanent_safe: false,
                category_index: category_index_u8,
                protected_for_deletion,
                large,
                stale,
            };
        }
        let age_days = age_secs.map(|secs| (secs / (DAY_SECS as u128)) as u64);
        let cache_temp_by_category = category.is_some_and(|item| item.rating != "risky");
        let location_class = if zones.in_home_protected_zone {
            LocationClass::UserContent
        } else if cache_temp_by_category || in_temp_cache_zone {
            LocationClass::CacheTemp
        } else {
            LocationClass::Other
        };
        let weights = &self.pack.signal_weights;
        let mut score = if cache_temp_by_category {
            weights.category_match
        } else {
            0.0
        };
        score += match location_class {
            LocationClass::CacheTemp => weights.location_cache,
            LocationClass::UserContent => -weights.location_user_content,
            LocationClass::Other => 0.0,
        };
        if !is_dir {
            if let Some(days) = age_days {
                score += js_round(weights.age_saturating * (days as f64 / 30.0).min(1.0));
            }
        }
        if location_class == LocationClass::CacheTemp {
            if let Some(ext) = extension_slice(file_name) {
                if self
                    .pack
                    .extension_families
                    .iter()
                    .any(|family| eq_ignore_case(ext, family))
                {
                    score += weights.extension_family;
                }
            }
            let denominator = self.large_bytes.max(1) as f64;
            score += js_round(
                weights.size_boost_in_cache * ((logical_bytes as f64) / denominator).min(1.0),
            );
        }
        let verdict_safe = score >= self.pack.promotion_threshold;
        let permanent_safe = verdict_safe && category.is_some_and(|item| item.rating == "safe");
        ClassificationIndex {
            verdict_safe,
            permanent_safe,
            category_index: category_index_u8,
            protected_for_deletion,
            large,
            stale,
        }
    }

    fn evaluate<'a>(
        &'a self,
        path: &str,
        logical_bytes: u64,
        modified_time: Option<i64>,
        is_dir: bool,
    ) -> ClassificationEvaluation<'a> {
        let case_fold = self.platform == "win32" || self.platform == "darwin";
        let (absolute_segments, has_parent_traversal) = parse_path_segments(path, case_fold);
        let file_name = absolute_segments.last().map(String::as_str).unwrap_or("");
        let extension = extension_of(file_name);
        let is_under_home = !self.home_segments.is_empty()
            && starts_with_segments(&absolute_segments, &self.home_segments);
        let home_relative = if is_under_home {
            &absolute_segments[self.home_segments.len()..]
        } else {
            &[]
        };
        let lowered_home;
        let home_relative_lowered = if case_fold {
            home_relative
        } else {
            lowered_home = lowercase_segments(home_relative);
            &lowered_home
        };
        let lowered_absolute;
        let absolute_segments_lowered = if case_fold {
            absolute_segments.as_slice()
        } else {
            lowered_absolute = lowercase_segments(&absolute_segments);
            &lowered_absolute
        };

        let system_segments_lowered =
            system_comparable_segments(absolute_segments_lowered, &self.platform);
        let category_index = match_category_index(
            home_relative_lowered,
            system_segments_lowered,
            absolute_segments_lowered,
            &self.category_paths,
            &self.category_system_paths,
            &self.category_override_paths,
        );
        let category = category_index.map(|index| &self.pack.categories[index]);
        let running_owners: &[String] = category_index
            .map(|index| self.category_running_owners[index].as_slice())
            .unwrap_or(&[]);
        let system_segments = system_comparable_segments(&absolute_segments, &self.platform);
        let zones = check_zones(
            system_segments,
            absolute_segments_lowered,
            home_relative,
            home_relative_lowered,
            is_under_home,
            &self.protected_system_paths,
            &self.protected_home_paths,
            &self.cloud_sync_paths,
        );
        let in_temp_cache_zone = !zones.in_home_protected_zone
            && self.is_in_temp_cache_zone(
                system_segments_lowered,
                absolute_segments_lowered,
                home_relative_lowered,
                is_under_home,
            );
        let age_secs = modified_time.map(|modified| {
            (i128::from(self.now_epoch_secs) - i128::from(modified)).max(0) as u128
        });
        let age_days = age_secs.map(|secs| (secs / (DAY_SECS as u128)) as u64);
        let cache_temp_by_category = category.is_some_and(|item| item.rating != "risky");
        let location_class = if zones.in_home_protected_zone {
            LocationClass::UserContent
        } else if cache_temp_by_category || in_temp_cache_zone {
            LocationClass::CacheTemp
        } else {
            LocationClass::Other
        };
        let weights = &self.pack.signal_weights;
        let mut score = if category.is_some_and(|item| item.rating != "risky") {
            weights.category_match
        } else {
            0.0
        };
        let location_points = match location_class {
            LocationClass::CacheTemp => weights.location_cache,
            LocationClass::UserContent => -weights.location_user_content,
            LocationClass::Other => 0.0,
        };
        score += location_points;
        let age_points = if is_dir {
            0.0
        } else {
            age_days
                .map(|days| js_round(weights.age_saturating * (days as f64 / 30.0).min(1.0)))
                .unwrap_or(0.0)
        };
        score += age_points;
        let in_cache_location = location_class == LocationClass::CacheTemp;
        let extension_family = in_cache_location
            && self
                .pack
                .extension_families
                .iter()
                .any(|family| family == &extension);
        if extension_family {
            score += weights.extension_family;
        }
        let size_points = if in_cache_location {
            let denominator = self.large_bytes.max(1) as f64;
            js_round(weights.size_boost_in_cache * ((logical_bytes as f64) / denominator).min(1.0))
        } else {
            0.0
        };
        score += size_points;
        let large = logical_bytes >= self.large_bytes;
        let stale = age_secs.is_some_and(|secs| secs >= u128::from(self.stale_secs));
        let is_protected_ancestor = is_dir && {
            let is_home_ancestor = !self.home_segments.is_empty()
                && absolute_segments.len() < self.home_segments.len()
                && (absolute_segments.is_empty()
                    || starts_with_segments(&self.home_segments, &absolute_segments));
            let is_exact_home = is_under_home && home_relative.is_empty();
            let needs_system = !zones.in_system_zone
                && self
                    .protected_system_paths
                    .iter()
                    .any(|zone| is_strict_segment_prefix(system_segments, zone));
            let needs_home_zone = is_under_home
                && !zones.in_home_protected_zone
                && self
                    .protected_home_paths
                    .iter()
                    .any(|zone| is_strict_segment_prefix(home_relative, zone));
            let has_cloud_home_ancestor = is_under_home
                && !zones.in_cloud_sync
                && self
                    .cloud_sync_paths
                    .iter()
                    .any(|prefix| is_strict_segment_prefix(home_relative_lowered, prefix));
            is_home_ancestor
                || is_exact_home
                || needs_system
                || needs_home_zone
                || has_cloud_home_ancestor
        };
        let protected_for_deletion = has_parent_traversal
            || zones.in_system_zone
            || zones.in_home_protected_zone
            || zones.in_cloud_sync
            || is_protected_ancestor;
        let is_risky_or_caution = category.is_some_and(|item| item.rating != "safe");
        let verdict_safe = !protected_for_deletion
            && running_owners.is_empty()
            && !is_risky_or_caution
            && score >= self.pack.promotion_threshold;
        let permanent_safe = verdict_safe && category.is_some_and(|item| item.rating == "safe");

        ClassificationEvaluation {
            category_index,
            category,
            running_owners,
            zones,
            has_parent_traversal,
            protected_for_deletion,
            age_days,
            location_class,
            location_points,
            age_points,
            extension,
            extension_family,
            size_points,
            score,
            large,
            stale,
            verdict_safe,
            permanent_safe,
        }
    }

    /// Build the complete serializable receipt item used by result queries.
    pub fn build_triage_item(
        &self,
        path: &str,
        logical_bytes: u64,
        modified_time: Option<i64>,
        is_dir: bool,
    ) -> TriageItem {
        let receipt = self.classify(path, logical_bytes, modified_time, is_dir);
        let category_label = receipt
            .category
            .as_ref()
            .map(|category| category.label.clone());
        let cost_line = self.cost_line_for(&receipt).map(str::to_owned);

        TriageItem {
            path: path.to_owned(),
            name: path_name(path),
            kind: if is_dir { "dir" } else { "file" }.to_owned(),
            deletion_authorized: true,
            logical_bytes,
            modified_time,
            vetoes: receipt.vetoes.clone(),
            owner_process_names: receipt.owner_process_names.clone(),
            receipt,
            category_label,
            cost_line,
            review_token: None,
        }
    }

    /// Build a review item with the cleanup estimate used by batch review.
    pub fn build_cleanup_review_item(
        &self,
        path: &str,
        logical_bytes: u64,
        modified_time: Option<i64>,
        is_dir: bool,
        estimated_cleanup_bytes: u64,
    ) -> CleanupReviewItem {
        CleanupReviewItem {
            item: self.build_triage_item(path, logical_bytes, modified_time, is_dir),
            estimated_cleanup_bytes,
        }
    }

    /// Return the deletion-cost line for a matched category, if one exists.
    pub fn cost_line_for<'a>(&'a self, receipt: &Classification) -> Option<&'a str> {
        let category_id = receipt.category.as_ref()?.id.as_str();
        self.pack
            .categories
            .iter()
            .find(|category| category.id == category_id)
            .map(|category| category.cost_line.as_str())
    }

    /// Build the short reason line used by result rows.
    pub fn reason_for(&self, receipt: &Classification) -> String {
        if !receipt.vetoes.is_empty() {
            return format!("held back: {}", receipt.vetoes.join("; "));
        }
        if let (Some(category), Some(cost_line)) =
            (receipt.category.as_ref(), self.cost_line_for(receipt))
        {
            return format!("{}: {}", category.label, cost_line);
        }
        if !receipt.signals.is_empty() {
            return receipt
                .signals
                .iter()
                .map(|signal| signal.label.as_str())
                .collect::<Vec<_>>()
                .join(" \u{00b7} ");
        }
        "No category matched. Inspect before cleaning.".to_owned()
    }
}

struct ClassificationEvaluation<'a> {
    category_index: Option<usize>,
    category: Option<&'a RuleCategory>,
    running_owners: &'a [String],
    zones: ZoneCheckResult,
    has_parent_traversal: bool,
    protected_for_deletion: bool,
    age_days: Option<u64>,
    location_class: LocationClass,
    location_points: f64,
    age_points: f64,
    extension: String,
    extension_family: bool,
    size_points: f64,
    score: f64,
    large: bool,
    stale: bool,
    verdict_safe: bool,
    permanent_safe: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocationClass {
    CacheTemp,
    UserContent,
    Other,
}

impl LocationClass {
    fn as_str(self) -> &'static str {
        match self {
            LocationClass::CacheTemp => "cacheTemp",
            LocationClass::UserContent => "userContent",
            LocationClass::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ZoneCheckResult {
    in_system_zone: bool,
    in_home_protected_zone: bool,
    in_cloud_sync: bool,
}

fn is_windows_drive_segment(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn parse_path_segments(path: &str, case_fold: bool) -> (Vec<String>, bool) {
    let unified = path.replace('\\', "/");
    let stripped = unified
        .strip_prefix("//?/UNC/")
        .or_else(|| unified.strip_prefix("//?/unc/"))
        .or_else(|| unified.strip_prefix("//?/"))
        .unwrap_or(&unified);
    let mut segments: Vec<String> = Vec::new();
    let mut has_parent_traversal = false;
    for part in stripped.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            has_parent_traversal = true;
            if segments.len() > 1
                || (segments.len() == 1 && !is_windows_drive_segment(&segments[0]))
            {
                segments.pop();
            }
            continue;
        }
        segments.push(if case_fold {
            part.to_lowercase()
        } else {
            part.to_owned()
        });
    }
    (segments, has_parent_traversal)
}

fn segments_of(path: &str, case_fold: bool) -> Vec<String> {
    parse_path_segments(path, case_fold).0
}

fn system_comparable_segments<'a>(segments: &'a [String], platform: &str) -> &'a [String] {
    if platform == "win32"
        && segments
            .first()
            .is_some_and(|segment| is_windows_drive_segment(segment))
    {
        &segments[1..]
    } else {
        segments
    }
}

fn lowercase_segments(segments: &[String]) -> Vec<String> {
    segments
        .iter()
        .map(|segment| segment.to_lowercase())
        .collect()
}

fn starts_with_segments(segments: &[String], prefix: &[String]) -> bool {
    !prefix.is_empty()
        && segments.len() >= prefix.len()
        && prefix
            .iter()
            .enumerate()
            .all(|(index, expected)| segments[index] == *expected)
}

fn matches_cloud_segment(segment_lower: &str, target: &str) -> bool {
    if segment_lower == target {
        return true;
    }
    if target == "onedrive" && segment_lower.starts_with("onedrive - ") {
        return true;
    }
    if target == "dropbox" && segment_lower.starts_with("dropbox (") {
        return true;
    }
    false
}

fn starts_with_cloud_segments(segments_lower: &[String], prefix: &[String]) -> bool {
    !prefix.is_empty()
        && segments_lower.len() >= prefix.len()
        && prefix
            .iter()
            .enumerate()
            .all(|(index, expected)| matches_cloud_segment(&segments_lower[index], expected))
}

pub(crate) fn path_segments_lower(path: &Path) -> Vec<String> {
    segments_of(&path.to_string_lossy(), true)
}

pub(crate) fn normalize_process_name(name: &str) -> String {
    let lower = name.to_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_owned()
}

pub(crate) fn contains_cloud_run(hay: &[String], needle: &[String]) -> bool {
    if hay.len() < needle.len() || needle.is_empty() {
        return false;
    }
    for start in 0..=(hay.len() - needle.len()) {
        if needle
            .iter()
            .enumerate()
            .all(|(offset, expected)| matches_cloud_segment(&hay[start + offset], expected))
        {
            return true;
        }
    }
    false
}

fn is_strict_segment_prefix(segments: &[String], full: &[String]) -> bool {
    segments.len() < full.len()
        && segments
            .iter()
            .enumerate()
            .all(|(index, actual)| *actual == full[index])
}

fn eq_ignore_case(raw: &str, expected_lower: &str) -> bool {
    if raw.is_ascii() && expected_lower.is_ascii() {
        raw.eq_ignore_ascii_case(expected_lower)
    } else {
        raw.to_lowercase() == expected_lower
    }
}

fn matches_cloud_segment_raw(raw: &str, target_lower: &str) -> bool {
    if eq_ignore_case(raw, target_lower) {
        return true;
    }
    if target_lower == "onedrive" {
        if let Some(prefix) = raw.get(.."onedrive - ".len()) {
            return prefix.eq_ignore_ascii_case("onedrive - ");
        }
        return false;
    }
    if target_lower == "dropbox" {
        if let Some(prefix) = raw.get(.."dropbox (".len()) {
            return prefix.eq_ignore_ascii_case("dropbox (");
        }
        return false;
    }
    false
}

fn has_trailing_cloud_prefix(segments_lower: &[String], cloud_sync_paths: &[Vec<String>]) -> bool {
    for needle in cloud_sync_paths {
        if needle.len() < 2 {
            continue;
        }
        let max_prefix = (needle.len() - 1).min(segments_lower.len());
        for prefix_len in 1..=max_prefix {
            let tail = &segments_lower[segments_lower.len() - prefix_len..];
            if tail
                .iter()
                .enumerate()
                .all(|(index, segment)| matches_cloud_segment(segment, &needle[index]))
            {
                return true;
            }
        }
    }
    false
}

fn match_category_index(
    home_relative_lowered: &[String],
    system_segments_lowered: &[String],
    absolute_segments_lowered: &[String],
    category_paths: &[Vec<Vec<String>>],
    category_system_paths: &[Vec<Vec<String>>],
    category_override_paths: &[Vec<Vec<String>>],
) -> Option<usize> {
    for index in 0..category_paths.len() {
        for prefix in &category_paths[index] {
            if starts_with_segments(home_relative_lowered, prefix) {
                return Some(index);
            }
        }
        for prefix in &category_system_paths[index] {
            if starts_with_segments(system_segments_lowered, prefix) {
                return Some(index);
            }
        }
        for prefix in &category_override_paths[index] {
            if starts_with_segments(absolute_segments_lowered, prefix) {
                return Some(index);
            }
        }
    }
    None
}

fn extension_slice(file_name: &str) -> Option<&str> {
    let dot = file_name.rfind('.')?;
    if dot == 0 || dot == file_name.len() - 1 {
        return None;
    }
    Some(&file_name[dot + 1..])
}

#[allow(clippy::too_many_arguments)]
fn check_zones(
    absolute_segments: &[String],
    absolute_segments_lowered: &[String],
    home_relative: &[String],
    home_relative_lowered: &[String],
    is_under_home: bool,
    protected_system_paths: &[Vec<String>],
    protected_home_paths: &[Vec<String>],
    cloud_sync_paths: &[Vec<String>],
) -> ZoneCheckResult {
    let in_system_zone = protected_system_paths
        .iter()
        .any(|zone| starts_with_segments(absolute_segments, zone))
        || contains_os_trash_segment(absolute_segments_lowered);

    let in_home_protected_zone = is_under_home
        && protected_home_paths
            .iter()
            .any(|zone| starts_with_segments(home_relative, zone));

    let mut in_cloud_sync = false;
    for prefix in cloud_sync_paths {
        if starts_with_cloud_segments(home_relative_lowered, prefix)
            || contains_cloud_run(absolute_segments_lowered, prefix)
        {
            in_cloud_sync = true;
            break;
        }
    }

    ZoneCheckResult {
        in_system_zone,
        in_home_protected_zone,
        in_cloud_sync,
    }
}

fn extension_of(file_name: &str) -> String {
    let Some(dot) = file_name.rfind('.') else {
        return String::new();
    };
    if dot == 0 || dot == file_name.len() - 1 {
        return String::new();
    }
    file_name[dot + 1..].to_lowercase()
}

fn path_name(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    normalized
        .split('/')
        .rfind(|segment| !segment.is_empty())
        .unwrap_or(path)
        .to_owned()
}

/// `Math.round` for the non-negative score components used by the rule pack.
fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_700_000_000;
    const DAY: i64 = 86_400;
    const LARGE: u64 = 100 * 1024 * 1024;

    fn classifier(platform: &str) -> Classifier {
        Classifier::new("/Users/ada", platform, NOW, 90 * DAY as u64, LARGE)
    }

    fn assert_index_matches_receipt(
        classifier: &Classifier,
        path: &str,
        logical_bytes: u64,
        modified_time: Option<i64>,
        is_dir: bool,
    ) {
        let receipt = classifier.classify(path, logical_bytes, modified_time, is_dir);
        let index = classifier.classify_index(path, logical_bytes, modified_time, is_dir);
        assert_eq!(index.verdict_safe, receipt.verdict == "safe");
        assert_eq!(index.large, receipt.flags.large);
        assert_eq!(index.stale, receipt.flags.stale);
    }

    #[test]
    fn compact_index_classification_matches_full_receipts() {
        let darwin = classifier("darwin");
        for (path, bytes, modified, is_dir) in [
            (
                "/Users/ada/.npm/_cacache/index.json",
                12,
                Some(NOW as i64 - 3_600),
                false,
            ),
            (
                "/Users/ada/Documents/cache.dat",
                500 * 1024 * 1024,
                Some(NOW as i64 - 400 * DAY),
                false,
            ),
            (
                "/Users/ada/Library/Developer/CoreSimulator/Devices/A1",
                900 * 1024 * 1024,
                Some(NOW as i64 - 200 * DAY),
                true,
            ),
            ("/System/Library/cache.bin", 42, None, true),
        ] {
            assert_index_matches_receipt(&darwin, path, bytes, modified, is_dir);
        }

        let windows = Classifier::new(r"C:\Users\Ada", "win32", NOW, 90 * DAY as u64, LARGE);
        assert_index_matches_receipt(
            &windows,
            r"c:\USERS\ADA\.NPM\_CACache\index.CACHE",
            12,
            Some(NOW as i64 - 3_600),
            false,
        );
    }

    #[test]
    fn promotes_a_small_fresh_npm_cache_item() {
        let classifier = classifier("darwin");
        let receipt = classifier.classify(
            "/Users/ada/.npm/_cacache/index.json",
            12,
            Some(NOW as i64 - 3_600),
            false,
        );

        assert_eq!(receipt.verdict, "safe");
        assert_eq!(
            receipt
                .category
                .as_ref()
                .map(|category| category.id.as_str()),
            Some("npm-cache")
        );
        assert_eq!(
            receipt.flags,
            Flags {
                large: false,
                stale: false
            }
        );
        assert!(classifier
            .cost_line_for(&receipt)
            .is_some_and(|line| line.contains("re-downloads")));
        assert!(classifier.reason_for(&receipt).contains("npm cache"));
    }

    #[test]
    fn protected_documents_item_stays_review_even_when_large_and_old() {
        let classifier = classifier("darwin");
        let receipt = classifier.classify(
            "/Users/ada/Documents/cache.dat",
            500 * 1024 * 1024,
            Some(NOW as i64 - 400 * DAY),
            false,
        );

        assert_eq!(receipt.verdict, "review");
        assert!(receipt.flags.large);
        assert!(receipt.flags.stale);
        assert!(receipt
            .vetoes
            .iter()
            .any(|veto| veto.contains("personal folders")));
        assert!(classifier.reason_for(&receipt).starts_with("held back:"));
    }

    #[test]
    fn caution_and_risky_categories_never_promote() {
        let classifier = classifier("darwin");

        let caution = classifier.classify(
            "/Users/ada/Library/Logs/DiagnosticReports/x.ips",
            900 * 1024 * 1024,
            Some(NOW as i64 - 150 * DAY),
            false,
        );
        assert_eq!(caution.verdict, "review");
        assert_eq!(
            caution
                .category
                .as_ref()
                .map(|category| category.rating.as_str()),
            Some("caution")
        );
        assert!(classifier
            .cost_line_for(&caution)
            .is_some_and(|line| line.contains("gone forever")));

        let risky = classifier.classify(
            "/Users/ada/Library/Developer/CoreSimulator/Devices/A1",
            900 * 1024 * 1024,
            Some(NOW as i64 - 200 * DAY),
            true,
        );
        assert_eq!(risky.verdict, "review");
        assert_eq!(
            risky
                .category
                .as_ref()
                .map(|category| category.rating.as_str()),
            Some("risky")
        );
        assert_eq!(
            risky
                .signals
                .iter()
                .find(|signal| signal.id == "category")
                .map(|signal| signal.points),
            Some(0.0)
        );
    }

    #[test]
    fn large_and_stale_flags_follow_their_independent_thresholds() {
        let classifier = classifier("darwin");

        let large = classifier.classify(
            "/Users/ada/file.bin",
            LARGE,
            Some(NOW as i64 - 3_600),
            false,
        );
        assert!(large.flags.large);
        assert!(!large.flags.stale);

        let stale =
            classifier.classify("/Users/ada/old.txt", 10, Some(NOW as i64 - 91 * DAY), false);
        assert!(!stale.flags.large);
        assert!(stale.flags.stale);

        let directory = classifier.classify("/Users/ada/old-directory", 10, None, true);
        assert!(
            !directory.flags.stale,
            "stored directories have no modified time and cannot enter the Stale receipt"
        );
    }

    #[test]
    fn windows_case_folding_applies_to_home_and_category_paths() {
        let classifier = Classifier::new(r"C:\Users\Ada", "win32", NOW, 90 * DAY as u64, LARGE);
        let receipt = classifier.classify(
            r"c:\USERS\ADA\.NPM\_CACache\index.CACHE",
            12,
            Some(NOW as i64 - 3_600),
            false,
        );

        assert_eq!(receipt.verdict, "safe");
        assert_eq!(
            receipt
                .category
                .as_ref()
                .map(|category| category.id.as_str()),
            Some("npm-cache")
        );
    }

    #[test]
    fn triage_serialization_matches_the_typescript_shape() {
        let classifier = classifier("darwin");
        let triage = classifier.build_triage_item(
            "/Users/ada/.npm/_cacache/index.json",
            12,
            Some(NOW as i64 - 3_600),
            false,
        );
        let value = serde_json::to_value(&triage).expect("serialize triage item");

        assert_eq!(value["name"], "index.json");
        assert_eq!(value["modifiedTime"], NOW as i64 - 3_600);
        assert_eq!(value["categoryLabel"], "npm cache");
        assert!(value["receipt"].get("ownerProcessNames").is_some());
        assert!(value["receipt"].get("estimatedCleanupBytes").is_none());
        assert!(value.get("estimatedCleanupBytes").is_none());

        let review = classifier.build_cleanup_review_item(
            "/Users/ada/Documents/report.zip",
            42,
            None,
            false,
            42,
        );
        let review_value = serde_json::to_value(&review).expect("serialize review item");
        assert_eq!(review_value["estimatedCleanupBytes"], 42);
        assert_eq!(review_value["categoryLabel"], serde_json::Value::Null);
        assert_eq!(review_value["costLine"], serde_json::Value::Null);
    }

    #[test]
    fn vetoes_traversal_verbatim_windows_system_macos_mixed_case_and_corporate_cloud() {
        let mac = classifier("darwin");
        let traversal = mac.classify(
            "/Users/ada/.npm/../Documents/tax.pdf",
            10,
            Some(NOW as i64),
            false,
        );
        assert_eq!(traversal.verdict, "review");
        assert!(traversal.vetoes.iter().any(|v| v.contains("traversal")));

        let mixed_case_mac = mac.classify(
            "/Users/ada/documents/cache.dat",
            500 * LARGE,
            Some(0),
            false,
        );
        assert_eq!(mixed_case_mac.verdict, "review");
        assert!(mixed_case_mac
            .vetoes
            .iter()
            .any(|v| v.contains("personal folders")));

        let onedrive = mac.classify("/Users/ada/OneDrive - Acme/doc.txt", 10, Some(0), false);
        assert_eq!(onedrive.verdict, "review");
        assert!(onedrive.vetoes.iter().any(|v| v.contains("synced folder")));

        let win = Classifier::new(r"C:\Users\Ada", "win32", NOW, 90 * DAY as u64, LARGE);
        let win_sys = win.classify(
            r"\\?\C:\Windows\System32\cmd.exe",
            10,
            Some(NOW as i64),
            false,
        );
        assert_eq!(win_sys.verdict, "review");
        assert!(win_sys
            .vetoes
            .iter()
            .any(|v| v.contains("protected system")));

        // Exact non-day-multiple stale threshold boundary (3,600s).
        let hourly = Classifier::new("/Users/ada", "darwin", NOW, 3_600, LARGE);
        assert!(
            hourly
                .classify("/Users/ada/a", 10, Some(NOW as i64 - 3_600), false)
                .flags
                .stale
        );
        assert!(
            !hourly
                .classify("/Users/ada/a", 10, Some(NOW as i64 - 3_599), false)
                .flags
                .stale
        );
    }

    #[test]
    fn inherited_dir_context_matches_full_classify_index_across_boundaries() {
        for (platform, home, paths) in [
            (
                "darwin",
                "/Users/ada",
                vec![
                    ("/Users/ada/.npm/_cacache/sub", "blob.tmp"),
                    ("/Users/ada/.npm", "Dropbox"),
                    ("/Users/ada/.npm/OneDrive - Corp/sub", "blob.tmp"),
                    ("/Users/ada/Library/CloudStorage", "file.tmp"),
                    ("/Users/ada/Library/Caches/pip/http", "wheel.cache"),
                    ("/Users/ada/Library/Caches/UnknownApp/sub", "stale.tmp"),
                    ("/tmp/unknown-tool/sub", "stale.log"),
                    ("/Users/ada/Documents/sub", "note.tmp"),
                    ("/Users/ada/Videos/sub", "clip.tmp"),
                    ("/Users/ada/.config/app", "settings.log"),
                    ("/Users/ada/Projects/app/node_modules", "index.js"),
                    ("/Users/ada/Projects/Library/CloudStorage", "synced.bin"),
                    ("/Users/ada/.npm", r"weird\..\name.tmp"),
                    ("/System/Library", "Core.framework"),
                ],
            ),
            (
                "linux",
                "/home/ada",
                vec![
                    ("/home/ada/.npm/sub", "blob.cache"),
                    ("/home/ada/.cache/pip/http", "pkg.tmp"),
                    ("/home/ada/.cache/unknown/sub", "dump.tmp"),
                    ("/var/lib/systemd/coredump", "core.app"),
                    ("/tmp/scratch", "old.bak"),
                    ("/home/ada/Documents", "file.txt"),
                    ("/home/ada/.local/share/Trash/files", "deleted.tmp"),
                    ("/home/ada/Dropbox (Work)/sub", "doc.log"),
                    ("/var/lib/apt", "list.tmp"),
                ],
            ),
            (
                "win32",
                r"C:\Users\Ada",
                vec![
                    (r"C:\Users\Ada\.npm\sub", "blob.tmp"),
                    (r"C:\Users\Ada\AppData\Local\npm-cache\sub", "tar.cache"),
                    (r"C:\Users\Ada\AppData\Local\pip\Cache\sub", "wheel.cache"),
                    (r"C:\Users\Ada\AppData\Local\Temp\unknown", "old.tmp"),
                    (r"C:\Users\Ada\AppData\Roaming\App", "state.log"),
                    (r"C:\Users\Ada\OneDrive - Acme\sub", "sheet.tmp"),
                    (r"C:\Windows\Temp", "a.tmp"),
                ],
            ),
        ] {
            let runtime = RuntimeClassifierConfig {
                category_absolute_overrides: vec![(
                    "npm-cache".to_owned(),
                    if platform == "win32" {
                        r"D:\custom-npm".to_owned()
                    } else {
                        "/opt/custom-npm".to_owned()
                    },
                )],
                extra_temp_cache_absolute: vec![if platform == "win32" {
                    r"D:\custom-temp".to_owned()
                } else {
                    "/opt/custom-temp".to_owned()
                }],
                running_owners: vec!["Google Chrome".to_owned()],
            };
            let cls = Classifier::with_runtime_config(
                home,
                platform,
                NOW,
                90 * DAY as u64,
                LARGE,
                &runtime,
            );
            let sep = if platform == "win32" { '\\' } else { '/' };
            for (dir_path, file_name) in paths {
                // Walk ancestor directories step by step via child_dir_context.
                let mut current = String::new();
                let mut ctx: Option<DirClassContext> = None;
                let parts: Vec<&str> = dir_path
                    .split(['/', '\\'])
                    .filter(|s| !s.is_empty())
                    .collect();
                for (idx, part) in parts.iter().enumerate() {
                    if idx == 0 {
                        if platform == "win32" {
                            current.push_str(part);
                        } else {
                            current.push('/');
                            current.push_str(part);
                        }
                        ctx = Some(cls.dir_context(&current));
                    } else {
                        current.push(sep);
                        current.push_str(part);
                        let parent = ctx.expect("parent ctx");
                        ctx = Some(cls.child_dir_context(&parent, &current, part));
                    }
                    let current_ctx = ctx.expect("ctx");
                    assert_eq!(
                        cls.classify_directory_index(&current_ctx, part, 500 * LARGE),
                        cls.classify_index(&current, 500 * LARGE, None, true),
                        "dir mismatch on {platform} at {current}"
                    );
                }
                let dir_ctx = ctx.expect("leaf dir ctx");
                let full_file = format!("{dir_path}{sep}{file_name}");
                for (bytes, mtime) in [
                    (0_u64, Some(NOW as i64)),
                    (12_u64, Some(NOW as i64 - 100 * DAY)),
                    (LARGE, Some(NOW as i64 - 5 * DAY)),
                ] {
                    assert_eq!(
                        cls.classify_index_in_dir(&dir_ctx, &full_file, file_name, bytes, mtime),
                        cls.classify_index(&full_file, bytes, mtime, false),
                        "file mismatch on {platform} at {full_file}"
                    );
                }
            }
        }
    }

    #[test]
    fn heuristic_temp_cache_scoring_and_runtime_overrides_work_end_to_end() {
        let mac = classifier("darwin");
        let stale_tmp = mac.classify(
            "/tmp/unknown-tool/dump.tmp",
            60 * 1024 * 1024,
            Some(NOW as i64 - 45 * DAY),
            false,
        );
        assert!(stale_tmp.category.is_none());
        assert_eq!(stale_tmp.verdict, "safe");
        assert!(stale_tmp.signals.iter().any(|s| s.id == "location"));
        assert!(stale_tmp.signals.iter().any(|s| s.id == "extension"));
        assert_index_matches_receipt(
            &mac,
            "/tmp/unknown-tool/dump.tmp",
            60 * 1024 * 1024,
            Some(NOW as i64 - 45 * DAY),
            false,
        );

        let fresh_tmp = mac.classify(
            "/tmp/unknown-tool/active.tmp",
            60 * 1024 * 1024,
            Some(NOW as i64 - 3_600),
            false,
        );
        assert_eq!(fresh_tmp.verdict, "review");

        let linux = Classifier::new("/home/ada", "linux", NOW, 90 * DAY as u64, LARGE);
        let coredump = linux.classify(
            "/var/lib/systemd/coredump/core.app.zst",
            50 * 1024 * 1024,
            Some(NOW as i64 - 100 * DAY),
            false,
        );
        assert_eq!(
            coredump.category.as_ref().map(|c| c.id.as_str()),
            Some("crash-reports")
        );
        assert_eq!(coredump.verdict, "review");

        // Runtime env overrides + running-owner veto.
        let mut runtime = RuntimeClassifierConfig::from_env_with_lookup(|key| match key {
            "HOME" => Some("/Users/ada".to_owned()),
            "USERPROFILE" => Some(r"C:\Users\Ada".to_owned()),
            "NPM_CONFIG_CACHE" => Some("/opt/shared-npm".to_owned()),
            "CARGO_HOME" => Some("/opt/cargo".to_owned()),
            "GOPATH" => Some("/opt/go:/other/go".to_owned()),
            "XDG_CACHE_HOME" => Some("/opt/xdg-cache".to_owned()),
            "TMPDIR" => Some("relative/ignored".to_owned()),
            _ => None,
        });
        runtime.running_owners = vec!["Google Chrome".to_owned(), "chrome.exe".to_owned()];

        assert!(runtime
            .category_absolute_overrides
            .contains(&("npm-cache".to_owned(), "/opt/shared-npm".to_owned())));
        assert!(runtime.category_absolute_overrides.contains(&(
            "cargo-registry-cache".to_owned(),
            "/opt/cargo/registry/cache".to_owned()
        )));
        assert!(runtime
            .category_absolute_overrides
            .contains(&("go-mod-cache".to_owned(), "/opt/go/pkg/mod".to_owned())));
        assert!(runtime
            .extra_temp_cache_absolute
            .contains(&"/opt/xdg-cache".to_owned()));
        assert!(!runtime
            .extra_temp_cache_absolute
            .iter()
            .any(|p| p.contains("relative")));

        let custom = Classifier::with_runtime_config(
            "/Users/ada",
            "darwin",
            NOW,
            90 * DAY as u64,
            LARGE,
            &runtime,
        );
        let overridden_npm = custom.classify(
            "/opt/shared-npm/_cacache/index.json",
            12,
            Some(NOW as i64 - 3_600),
            false,
        );
        assert_eq!(overridden_npm.verdict, "safe");
        assert_eq!(
            overridden_npm.category.as_ref().map(|c| c.id.as_str()),
            Some("npm-cache")
        );
        assert_index_matches_receipt(
            &custom,
            "/opt/shared-npm/_cacache/index.json",
            12,
            Some(NOW as i64 - 3_600),
            false,
        );

        let chrome_running = custom.classify(
            "/Users/ada/Library/Caches/Google/Chrome/Default/Cache/f_001",
            12,
            Some(NOW as i64 - 3_600),
            false,
        );
        assert_eq!(chrome_running.verdict, "review");
        assert!(chrome_running
            .vetoes
            .iter()
            .any(|v| v == "owning application is running: Google Chrome, chrome"));
        assert_index_matches_receipt(
            &custom,
            "/Users/ada/Library/Caches/Google/Chrome/Default/Cache/f_001",
            12,
            Some(NOW as i64 - 3_600),
            false,
        );
    }

    #[test]
    fn protects_quicklook_credentials_and_platform_scoped_system_paths() {
        let mac = classifier("darwin");
        for protected in [
            "/Users/ada/Library/QuickLook/QLMarkdown.qlgenerator/Contents/Info.plist",
            "/Users/ada/.ssh/id_ed25519",
            "/Users/ada/.gnupg/secring.gpg",
            "/Users/ada/.aws/credentials",
            "/Users/ada/Library/Keychains/login.keychain-db",
        ] {
            let receipt = mac.classify(
                protected,
                500 * 1024 * 1024,
                Some(NOW as i64 - 400 * DAY),
                false,
            );
            assert_eq!(receipt.verdict, "review", "expected review for {protected}");
            assert!(
                receipt
                    .vetoes
                    .iter()
                    .any(|v| v.contains("personal folders")),
                "expected personal veto for {protected}"
            );
        }

        let linux = Classifier::new("/home/ada", "linux", NOW, 90 * DAY as u64, LARGE);
        let linux_thumb = linux.classify(
            "/home/ada/.cache/thumbnails/normal/a.png",
            1024,
            Some(NOW as i64 - 3_600),
            false,
        );
        assert_eq!(linux_thumb.verdict, "safe");
        assert_eq!(
            linux_thumb.category.as_ref().map(|c| c.id.as_str()),
            Some("thumbnail-caches")
        );

        let win = Classifier::new(r"C:\Users\Ada", "win32", NOW, 90 * DAY as u64, LARGE);
        let win_explorer = win.classify(
            r"C:\Users\Ada\AppData\Local\Microsoft\Windows\Explorer\thumbcache_256.db",
            500 * 1024 * 1024,
            Some(NOW as i64 - 400 * DAY),
            false,
        );
        assert_eq!(win_explorer.verdict, "review");
        assert!(win_explorer.category.is_none());

        let win_program_data = win.classify(
            r"C:\ProgramData\Microsoft\Crypto\key",
            1024,
            Some(NOW as i64 - 400 * DAY),
            false,
        );
        assert!(win_program_data
            .vetoes
            .iter()
            .any(|v| v.contains("protected system")));

        for win_user_dir in [
            r"C:\dev\project\build.tmp",
            r"D:\bin\tool.exe",
            r"D:\Library\assets\mesh.glb",
        ] {
            let receipt = win.classify(win_user_dir, 1024, Some(NOW as i64 - 3_600), false);
            assert!(
                receipt.vetoes.is_empty(),
                "Windows user path {win_user_dir} must not be vetoed: {:?}",
                receipt.vetoes
            );
        }
    }

    #[test]
    fn runtime_env_overrides_reject_roots_home_and_protected_ancestors() {
        let poisoned_unix = RuntimeClassifierConfig::from_env_with_lookup_for_platform(
            |key| match key {
                "HOME" => Some("/Users/ada".to_owned()),
                "NPM_CONFIG_CACHE" => Some("/Users/ada".to_owned()),
                "PIP_CACHE_DIR" => Some("/".to_owned()),
                "UV_CACHE_DIR" => Some("/Users".to_owned()),
                "BUN_INSTALL_CACHE_DIR" => Some("/Users/ada/Library".to_owned()),
                "HOMEBREW_CACHE" => Some("/Users/ada/Documents/cache".to_owned()),
                "GOCACHE" => Some("/Users/ada/OneDrive/cache".to_owned()),
                "CARGO_HOME" => Some("/".to_owned()),
                "XDG_CACHE_HOME" => Some("/Users/ada".to_owned()),
                "TMPDIR" => Some("/var".to_owned()),
                _ => None,
            },
            "darwin",
        );
        assert!(poisoned_unix.category_absolute_overrides.is_empty());
        assert!(poisoned_unix.extra_temp_cache_absolute.is_empty());

        let poisoned_win = RuntimeClassifierConfig::from_env_with_lookup_for_platform(
            |key| match key {
                "USERPROFILE" => Some(r"C:\Users\Ada".to_owned()),
                "NPM_CONFIG_CACHE" => Some(r"C:\".to_owned()),
                "PIP_CACHE_DIR" => Some(r"C:\Users\Ada".to_owned()),
                "UV_CACHE_DIR" => Some(r"\\server\share".to_owned()),
                "GOCACHE" => Some(r"C:\Users\Ada\AppData\Local".to_owned()),
                "TMP" => Some(r"C:\Windows\Temp".to_owned()),
                _ => None,
            },
            "win32",
        );
        assert!(poisoned_win.category_absolute_overrides.is_empty());
        assert!(poisoned_win.extra_temp_cache_absolute.is_empty());

        // Even a hand-constructed RuntimeClassifierConfig cannot promote $HOME or C:\.
        let manual_unix = RuntimeClassifierConfig {
            category_absolute_overrides: vec![
                ("npm-cache".to_owned(), "/Users/ada".to_owned()),
                ("npm-cache".to_owned(), "/".to_owned()),
            ],
            extra_temp_cache_absolute: vec!["/Users/ada".to_owned()],
            running_owners: Vec::new(),
        };
        let mac = Classifier::with_runtime_config(
            "/Users/ada",
            "darwin",
            NOW,
            90 * DAY as u64,
            LARGE,
            &manual_unix,
        );
        let downloads = mac.classify(
            "/Users/ada/Downloads/archive.tmp",
            60 * 1024 * 1024,
            Some(NOW as i64 - 45 * DAY),
            false,
        );
        assert_eq!(downloads.verdict, "review");
        assert!(downloads.category.is_none());

        let manual_win = RuntimeClassifierConfig {
            category_absolute_overrides: vec![("npm-cache".to_owned(), r"C:\".to_owned())],
            extra_temp_cache_absolute: vec![r"C:\".to_owned()],
            running_owners: Vec::new(),
        };
        let win = Classifier::with_runtime_config(
            r"C:\Users\Ada",
            "win32",
            NOW,
            90 * DAY as u64,
            LARGE,
            &manual_win,
        );
        let project = win.classify(
            r"C:\Projects\app\file.dat",
            1024,
            Some(NOW as i64 - 3_600),
            false,
        );
        assert_eq!(project.verdict, "review");
        assert!(project.category.is_none());

        // Legitimate OS temp/cache overrides continue to work.
        let valid_mac = RuntimeClassifierConfig::from_env_with_lookup_for_platform(
            |key| match key {
                "HOME" => Some("/Users/ada".to_owned()),
                "TMPDIR" => Some("/var/folders/lp/xyz/T/".to_owned()),
                "NPM_CONFIG_CACHE" => Some("/Users/ada/Library/Caches/npm".to_owned()),
                _ => None,
            },
            "darwin",
        );
        assert_eq!(valid_mac.category_absolute_overrides.len(), 1);
        assert_eq!(valid_mac.extra_temp_cache_absolute.len(), 1);

        let valid_win = RuntimeClassifierConfig::from_env_with_lookup_for_platform(
            |key| match key {
                "USERPROFILE" => Some(r"C:\Users\Ada".to_owned()),
                "TEMP" => Some(r"C:\Users\Ada\AppData\Local\Temp".to_owned()),
                "NPM_CONFIG_CACHE" => Some(r"D:\caches\npm".to_owned()),
                _ => None,
            },
            "win32",
        );
        assert_eq!(valid_win.category_absolute_overrides.len(), 1);
        assert_eq!(valid_win.extra_temp_cache_absolute.len(), 1);
    }

    #[test]
    fn nested_higher_priority_override_inside_lower_priority_category_matches_full_receipt() {
        // `gradle-cache` is caution (review); `npm-cache` has earlier priority (index 0, safe).
        // Inheriting through `~/.gradle/caches` into an overridden npm cache must re-evaluate.
        let runtime = RuntimeClassifierConfig {
            category_absolute_overrides: vec![(
                "npm-cache".to_owned(),
                "/Users/ada/.gradle/caches/nested-npm".to_owned(),
            )],
            extra_temp_cache_absolute: Vec::new(),
            running_owners: Vec::new(),
        };
        let cls = Classifier::with_runtime_config(
            "/Users/ada",
            "darwin",
            NOW,
            90 * DAY as u64,
            LARGE,
            &runtime,
        );

        let mut ctx = cls.dir_context("/Users");
        for (path, name) in [
            ("/Users/ada", "ada"),
            ("/Users/ada/.gradle", ".gradle"),
            ("/Users/ada/.gradle/caches", "caches"),
            ("/Users/ada/.gradle/caches/nested-npm", "nested-npm"),
            ("/Users/ada/.gradle/caches/nested-npm/sub", "sub"),
        ] {
            ctx = cls.child_dir_context(&ctx, path, name);
            assert_eq!(
                cls.classify_directory_index(&ctx, name, 4096),
                cls.classify_index(path, 4096, None, true),
                "directory parity mismatch at {path}"
            );
        }

        let file = "/Users/ada/.gradle/caches/nested-npm/sub/pkg.tgz";
        let fast = cls.classify_index_in_dir(&ctx, file, "pkg.tgz", 4096, Some(NOW as i64));
        let full = cls.classify_index(file, 4096, Some(NOW as i64), false);
        let receipt = cls.classify(file, 4096, Some(NOW as i64), false);
        assert_eq!(fast, full);
        assert!(fast.verdict_safe);
        assert_eq!(receipt.verdict, "safe");
        assert_eq!(
            receipt.category.as_ref().map(|c| c.id.as_str()),
            Some("npm-cache")
        );
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(256))]
        #[test]
        fn proptest_dir_class_context_always_matches_full_classification(
            platform_idx in 0_usize..3,
            segments in proptest::collection::vec(
                proptest::sample::select(vec![
                    "Users",
                    "ada",
                    "Documents",
                    "Library",
                    "Caches",
                    "CloudStorage",
                    "OneDrive",
                    "OneDrive - Acme",
                    "Dropbox (Work)",
                    "Google",
                    "Chrome",
                    ".gradle",
                    "caches",
                    ".npm",
                    "nested-npm",
                    "tmp",
                    "var",
                    "crash",
                    "custom-temp",
                    "work",
                    "build.tmp",
                ]),
                1..=7
            ),
            file_name in proptest::sample::select(vec![
                "data.bin",
                "debug.log",
                "scratch.tmp",
                "archive.old",
                "OneDrive",
                "CloudStorage",
                "index.json",
            ]),
            bytes in proptest::sample::select(vec![0_u64, 512, LARGE / 2, LARGE, LARGE * 2]),
            age_days in proptest::sample::select(vec![0_i64, 15, 30, 95]),
            chrome_running in proptest::bool::ANY,
        ) {
            let (platform, home, sep, prefix) = match platform_idx {
                0 => ("darwin", "/Users/ada", '/', ""),
                1 => ("linux", "/Users/ada", '/', ""),
                _ => ("win32", "C:\\Users\\ada", '\\', "C:"),
            };
            let runtime = RuntimeClassifierConfig {
                category_absolute_overrides: vec![
                    (
                        "npm-cache".to_owned(),
                        format!("{home}{sep}.gradle{sep}caches{sep}nested-npm"),
                    ),
                    (
                        "gradle-cache".to_owned(),
                        format!("{home}{sep}work{sep}.gradle"),
                    ),
                ],
                extra_temp_cache_absolute: vec![format!("{home}{sep}custom-temp")],
                running_owners: if chrome_running {
                    vec!["Google Chrome".to_owned(), "chrome.exe".to_owned()]
                } else {
                    Vec::new()
                },
            };
            let cls = Classifier::with_runtime_config(
                home,
                platform,
                NOW,
                90 * DAY as u64,
                LARGE,
                &runtime,
            );

            let mut current = if prefix.is_empty() {
                format!("/{}", segments[0])
            } else {
                format!("{prefix}\\{}", segments[0])
            };
            let mut ctx = cls.dir_context(&current);
            proptest::prop_assert_eq!(
                cls.classify_directory_index(&ctx, segments[0], bytes),
                cls.classify_index(&current, bytes, None, true),
                "root dir parity failed on {} at {}",
                platform,
                current
            );
            for part in &segments[1..] {
                current.push(sep);
                current.push_str(part);
                ctx = cls.child_dir_context(&ctx, &current, part);
                proptest::prop_assert_eq!(
                    cls.classify_directory_index(&ctx, part, bytes),
                    cls.classify_index(&current, bytes, None, true),
                    "dir parity failed on {} at {}",
                    platform,
                    current
                );
            }
            let full_file = format!("{current}{sep}{file_name}");
            let mtime = Some(NOW as i64 - age_days * DAY);
            let fast_file = cls.classify_index_in_dir(&ctx, &full_file, file_name, bytes, mtime);
            let oracle_file = cls.classify_index(&full_file, bytes, mtime, false);
            proptest::prop_assert_eq!(
                fast_file,
                oracle_file,
                "file parity failed on {} at {}",
                platform,
                full_file
            );
        }
    }

    #[test]
    fn root_or_missing_home_and_downloads_overrides_are_rejected_and_os_trash_is_protected() {
        // S1: HOME=/ or USERPROFILE=C:\ or missing home must fail closed for runtime overrides.
        for bad_home in [None, Some(""), Some("/"), Some(r"C:\")] {
            let platform = if bad_home == Some(r"C:\") {
                "win32"
            } else {
                "darwin"
            };
            let candidate = if platform == "win32" {
                r"C:\Users\Ada\Documents"
            } else {
                "/Users/ada/Documents"
            };
            let runtime = RuntimeClassifierConfig::from_env_with_lookup_for_platform(
                |key| match key {
                    "HOME" | "USERPROFILE" => bad_home.map(str::to_owned),
                    "NPM_CONFIG_CACHE" => Some(candidate.to_owned()),
                    _ => None,
                },
                platform,
            );
            assert!(
                runtime.category_absolute_overrides.is_empty(),
                "home {bad_home:?} must reject runtime overrides"
            );
        }

        // S4: top-level user directories like ~/Downloads, ~/Public, ~/Sites, ~/Projects are denied.
        let blocked_home_overrides = RuntimeClassifierConfig::from_env_with_lookup_for_platform(
            |key| match key {
                "HOME" => Some("/Users/ada".to_owned()),
                "NPM_CONFIG_CACHE" => Some("/Users/ada/Downloads".to_owned()),
                "PIP_CACHE_DIR" => Some("/Users/ada/Downloads/pip-cache".to_owned()),
                "UV_CACHE_DIR" => Some("/Users/ada/Public".to_owned()),
                "GOCACHE" => Some("/Users/ada/Sites".to_owned()),
                "HOMEBREW_CACHE" => Some("/Users/ada/Projects".to_owned()),
                _ => None,
            },
            "darwin",
        );
        assert!(blocked_home_overrides
            .category_absolute_overrides
            .is_empty());

        // Hidden dot-cache overrides inside home continue to work.
        let allowed_dot_override = RuntimeClassifierConfig::from_env_with_lookup_for_platform(
            |key| match key {
                "HOME" => Some("/Users/ada".to_owned()),
                "NPM_CONFIG_CACHE" => Some("/Users/ada/.custom-npm-cache".to_owned()),
                _ => None,
            },
            "darwin",
        );
        assert_eq!(allowed_dot_override.category_absolute_overrides.len(), 1);

        // H7: OS Trash directories are protected across platforms and fast-inherit paths.
        let mac = Classifier::new("/Users/ada", "darwin", NOW, 90 * DAY as u64, LARGE);
        for path in [
            "/Users/ada/.Trash/report.pdf",
            "/.Trashes/501/deleted.zip",
            "/Volumes/External/.Trashes/501/archive.dmg",
        ] {
            let idx = mac.classify_index(path, LARGE, Some(NOW as i64 - 120 * DAY), false);
            assert!(idx.protected_for_deletion, "expected {path} protected");
            assert!(!idx.verdict_safe);
        }
        let win = Classifier::new(r"C:\Users\Ada", "win32", NOW, 90 * DAY as u64, LARGE);
        let recycle = win.classify_index(
            r"D:\$Recycle.Bin\S-1-5-21\$R123.bin",
            LARGE,
            Some(NOW as i64 - 120 * DAY),
            false,
        );
        assert!(recycle.protected_for_deletion);
        assert!(!recycle.verdict_safe);
    }
}
