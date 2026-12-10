//! Application bundle identity and one-time migration from the `v0.1.0`
//! (`dev.pangkasbyte.app`) storage layout to `com.expertition360.pangkasbyte`.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager};

/// Canonical Tauri bundle identifier matching `src-tauri/tauri.conf.json`.
pub const APP_IDENTIFIER: &str = "com.expertition360.pangkasbyte";

/// Previous `v0.1.0` bundle identifier migrated on upgrade.
pub const LEGACY_APP_IDENTIFIER: &str = "dev.pangkasbyte.app";

/// Return `true` when running inside a macOS App Sandbox container.
///
/// macOS sets `APP_SANDBOX_CONTAINER_ID` for every sandboxed process
/// (including Mac App Store builds). Unsigned open-source builds, direct
/// notarized DMGs, Linux, and Windows return `false`.
pub fn is_macos_sandboxed() -> bool {
    #[cfg(target_os = "macos")]
    {
        is_sandbox_env_active(std::env::var_os("APP_SANDBOX_CONTAINER_ID").as_deref())
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn is_sandbox_env_active(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|raw| !raw.is_empty())
}

/// Derive the sibling legacy directory when `current_dir` ends with the
/// canonical application identifier.
pub fn legacy_sibling_dir(current_dir: &Path) -> Option<PathBuf> {
    let name = current_dir.file_name()?.to_str()?;
    if !name.eq_ignore_ascii_case(APP_IDENTIFIER) {
        return None;
    }
    Some(current_dir.with_file_name(LEGACY_APP_IDENTIFIER))
}

/// Return `true` only when `path` is a real directory (never following symlinks).
/// Missing or permission-denied paths return `Ok(false)` so sandboxed or fresh
/// installations skip legacy migration cleanly.
pub(crate) fn is_real_dir(path: &Path) -> Result<bool, std::io::Error> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.file_type().is_dir()),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::PermissionDenied
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// Return `true` only when `path` is a real regular file (never following symlinks).
pub(crate) fn is_real_file(path: &Path) -> Result<bool, std::io::Error> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.file_type().is_file()),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::PermissionDenied
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// Return `true` when `dir` contains only `file_name` (and nothing else).
pub(crate) fn dir_contains_only_entry(dir: &Path, file_name: &str) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    let mut saw_target = false;
    for entry in entries {
        let Ok(entry) = entry else {
            return false;
        };
        if entry.file_name().to_str() == Some(file_name) {
            saw_target = true;
        } else {
            return false;
        }
    }
    saw_target
}

/// Migrate user settings and deletion restore history from the `v0.1.0`
/// (`dev.pangkasbyte.app`) app directories and reclaim dead legacy scan stores.
///
/// Each step is idempotent, symlink-safe, and non-fatal so an error in one
/// legacy artifact never blocks startup or the remaining steps.
pub fn migrate_legacy_app_state(app: &AppHandle) {
    if let Ok(config_dir) = app.path().app_config_dir() {
        if let Some(legacy_config_dir) = legacy_sibling_dir(&config_dir) {
            if let Err(error) =
                crate::settings_commands::migrate_legacy_settings(&config_dir, &legacy_config_dir)
            {
                eprintln!(
                    "component=app_identity boundary=legacy_migration step=settings error={error}"
                );
            }
        }
    }

    if let Ok(data_dir) = app.path().app_data_dir() {
        if let Some(legacy_data_dir) = legacy_sibling_dir(&data_dir) {
            if let Err(error) =
                crate::deletion::manifest::migrate_legacy_data_dir(&data_dir, &legacy_data_dir)
            {
                eprintln!(
                    "component=app_identity boundary=legacy_migration step=deletion_manifest error={error}"
                );
            }
        }
    }

    if let Ok(cache_dir) = app.path().app_cache_dir() {
        if let Some(legacy_cache_dir) = legacy_sibling_dir(&cache_dir) {
            if let Err(error) = crate::scan_commands::cleanup_legacy_cache_dir(&legacy_cache_dir) {
                eprintln!(
                    "component=app_identity boundary=legacy_migration step=scan_cache error={error}"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_identifier_matches_tauri_config_and_preserves_windows_nsis_publisher() {
        let raw = include_str!("../tauri.conf.json");
        let config: serde_json::Value =
            serde_json::from_str(raw).expect("parse src-tauri/tauri.conf.json");

        assert_eq!(
            config.get("identifier").and_then(|value| value.as_str()),
            Some(APP_IDENTIFIER),
            "APP_IDENTIFIER must stay synchronized with src-tauri/tauri.conf.json"
        );
        assert_eq!(
            config
                .pointer("/bundle/publisher")
                .and_then(|value| value.as_str()),
            Some("pangkasbyte"),
            "bundle.publisher must remain 'pangkasbyte' so Windows v0.1.0 NSIS upgrades resolve MANUPRODUCTKEY"
        );
        assert_eq!(
            config
                .pointer("/bundle/category")
                .and_then(|value| value.as_str()),
            Some("Utility"),
            "bundle.category must be set for App Store validation"
        );
    }

    #[test]
    fn app_store_static_metadata_files_are_public_safe_and_complete() {
        let info_plist = include_str!("../Info.plist");
        assert!(info_plist.contains("<key>ITSAppUsesNonExemptEncryption</key>"));
        assert!(info_plist.contains("<false/>"));

        let entitlements = include_str!("../Entitlements.appstore.template.plist");
        assert!(entitlements.contains("<key>com.apple.security.app-sandbox</key>"));
        assert!(
            entitlements.contains("<key>com.apple.security.files.user-selected.read-write</key>")
        );
        assert!(entitlements.contains("<key>com.apple.security.files.bookmarks.app-scope</key>"));
        assert!(entitlements.contains("${APPLE_TEAM_ID}.${APP_IDENTIFIER}"));
        assert!(entitlements.contains("<string>${APPLE_TEAM_ID}</string>"));
    }

    #[test]
    fn sandbox_env_detection_requires_non_empty_container_id() {
        assert!(!is_sandbox_env_active(None));
        assert!(!is_sandbox_env_active(Some(std::ffi::OsStr::new(""))));
        assert!(is_sandbox_env_active(Some(std::ffi::OsStr::new(
            APP_IDENTIFIER
        ))));
    }

    #[test]
    fn legacy_sibling_dir_only_maps_canonical_app_identifier() {
        let canonical = Path::new("/tmp/Library/Application Support").join(APP_IDENTIFIER);
        assert_eq!(
            legacy_sibling_dir(&canonical),
            Some(Path::new("/tmp/Library/Application Support").join(LEGACY_APP_IDENTIFIER))
        );
        assert_eq!(
            legacy_sibling_dir(Path::new("/tmp/Library/Application Support/other.app")),
            None
        );
    }
}
