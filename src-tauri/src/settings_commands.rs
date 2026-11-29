//! System information and user settings commands.
//!
//! SPEC §8: settings live as JSON in the OS app-config directory. Only the
//! two user knobs exist in v0.1 (staleness seconds, large-file bytes);
//! everything else is rule-pack data or code.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Manager};

pub const DEFAULT_STALE_SECS: u64 = 90 * 86_400;
pub const DEFAULT_LARGE_BYTES: u64 = 100 * 1024 * 1024;
const MIN_STALE_SECS: u64 = 3_600;
const MAX_STALE_SECS: u64 = 10 * 365 * 86_400;
const MIN_LARGE_BYTES: u64 = 1_024;
const MAX_LARGE_BYTES: u64 = 1_024 * 1_024 * 1_024 * 1_024;

static SETTINGS_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static TEMP_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize)]
pub struct SystemInfo {
    pub home_path: String,
    /// "macos" | "linux" | "windows"
    pub platform: String,
    pub now_epoch_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserSettings {
    pub stale_secs: u64,
    pub large_bytes: u64,
}

impl Default for UserSettings {
    fn default() -> Self {
        UserSettings {
            stale_secs: DEFAULT_STALE_SECS,
            large_bytes: DEFAULT_LARGE_BYTES,
        }
    }
}

fn home_path() -> String {
    #[cfg(unix)]
    {
        std::env::var("HOME").unwrap_or_default()
    }
    #[cfg(not(unix))]
    {
        std::env::var("USERPROFILE").unwrap_or_default()
    }
}

#[tauri::command]
pub fn get_system_info() -> SystemInfo {
    SystemInfo {
        home_path: home_path(),
        platform: std::env::consts::OS.to_string(),
        now_epoch_secs: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    }
}

fn settings_path(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_config_dir()
        .map(|dir| dir.join("settings.json"))
        .map_err(|err| format!("cannot resolve app-config dir: {err}"))
}

/// Load user settings, falling back to defaults when missing or invalid
/// (same conservative philosophy as the rule pack).
#[tauri::command]
pub async fn get_settings(app: AppHandle) -> Result<UserSettings, String> {
    let path = settings_path(&app)?;
    tauri::async_runtime::spawn_blocking(move || load_settings(&path))
        .await
        .map_err(|error| error.to_string())?
}

/// Persist user settings. Values outside the accepted ranges fall back to
/// conservative defaults so nonsense cannot reach the scan options.
#[tauri::command]
pub async fn save_settings(
    app: AppHandle,
    stale_secs: f64,
    large_bytes: f64,
) -> Result<UserSettings, String> {
    let validated = UserSettings {
        stale_secs: validate_f64(
            stale_secs,
            MIN_STALE_SECS,
            MAX_STALE_SECS,
            DEFAULT_STALE_SECS,
        ),
        large_bytes: validate_f64(
            large_bytes,
            MIN_LARGE_BYTES,
            MAX_LARGE_BYTES,
            DEFAULT_LARGE_BYTES,
        ),
    };
    let path = settings_path(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        persist_settings(&path, &validated)?;
        Ok(validated)
    })
    .await
    .map_err(|error| error.to_string())?
}

pub fn clamp_stale_secs(value: u64) -> u64 {
    validate_u64(value, MIN_STALE_SECS, MAX_STALE_SECS, DEFAULT_STALE_SECS)
}

pub fn clamp_large_bytes(value: u64) -> u64 {
    validate_u64(value, MIN_LARGE_BYTES, MAX_LARGE_BYTES, DEFAULT_LARGE_BYTES)
}

fn load_settings(path: &Path) -> Result<UserSettings, String> {
    let _guard = settings_lock()?;
    let Ok(content) = fs::read_to_string(path) else {
        return Ok(UserSettings::default());
    };
    let Ok(settings) = serde_json::from_str::<UserSettings>(&content) else {
        return Ok(UserSettings::default());
    };
    let defaults = UserSettings::default();
    Ok(UserSettings {
        stale_secs: validate_u64(
            settings.stale_secs,
            MIN_STALE_SECS,
            MAX_STALE_SECS,
            defaults.stale_secs,
        ),
        large_bytes: validate_u64(
            settings.large_bytes,
            MIN_LARGE_BYTES,
            MAX_LARGE_BYTES,
            defaults.large_bytes,
        ),
    })
}

fn persist_settings(path: &Path, settings: &UserSettings) -> Result<(), String> {
    let _guard = settings_lock()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let mut json = serde_json::to_vec_pretty(settings).map_err(|err| err.to_string())?;
    json.push(b'\n');

    let parent = path
        .parent()
        .ok_or_else(|| "settings path has no parent directory".to_string())?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "settings path has an invalid file name".to_string())?;
    let sequence = TEMP_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temp_path = parent.join(format!(
        ".{file_name}.tmp-{}-{nanos}-{sequence}",
        std::process::id()
    ));

    let result = (|| -> Result<(), String> {
        let mut options = fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut temp = options
            .open(&temp_path)
            .map_err(|err| format!("cannot create temporary settings file: {err}"))?;
        temp.write_all(&json)
            .map_err(|err| format!("cannot write temporary settings file: {err}"))?;
        temp.sync_all()
            .map_err(|err| format!("cannot sync temporary settings file: {err}"))?;
        drop(temp);
        fs::rename(&temp_path, path)
            .map_err(|err| format!("cannot replace settings file: {err}"))?;
        sync_settings_parent(path)
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

fn settings_lock() -> Result<MutexGuard<'static, ()>, String> {
    SETTINGS_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .map_err(|_| "settings lock is poisoned".to_string())
}

fn sync_settings_parent(_path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        let parent = _path
            .parent()
            .ok_or_else(|| "settings path has no parent directory".to_string())?;
        fs::File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|err| format!("cannot sync settings directory: {err}"))?;
    }
    Ok(())
}

fn validate_f64(value: f64, min: u64, max: u64, fallback: u64) -> u64 {
    if !value.is_finite() || value < min as f64 || value > max as f64 {
        return fallback;
    }
    value as u64
}

fn validate_u64(value: u64, min: u64, max: u64, fallback: u64) -> u64 {
    if (min..=max).contains(&value) {
        value
    } else {
        fallback
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_rejects_nonsense_and_out_of_range_values() {
        assert_eq!(validate_f64(f64::NAN, 10, 100, 42), 42);
        assert_eq!(validate_f64(-5.0, 10, 100, 42), 42);
        assert_eq!(validate_f64(5.0, 10, 100, 42), 42);
        assert_eq!(validate_f64(500.0, 10, 100, 42), 42);
        assert_eq!(validate_f64(55.0, 10, 100, 42), 55);
        assert_eq!(validate_u64(0, 10, 100, 42), 42);
        assert_eq!(validate_u64(100, 10, 100, 42), 100);
    }

    #[test]
    fn defaults_match_spec() {
        let s = UserSettings::default();
        assert_eq!(s.stale_secs, 7_776_000); // 90 days
        assert_eq!(s.large_bytes, 104_857_600); // 100 MB
    }

    #[test]
    fn loaded_settings_replace_invalid_ranges_with_conservative_defaults() {
        let temp = TempDir::new("invalid-ranges");
        let path = temp.0.join("settings.json");
        fs::write(&path, r#"{"stale_secs":0,"large_bytes":0}"#).expect("write fixture");

        let settings = load_settings(&path).expect("load settings");

        assert_eq!(settings.stale_secs, DEFAULT_STALE_SECS);
        assert_eq!(settings.large_bytes, DEFAULT_LARGE_BYTES);
    }

    #[test]
    fn corrupt_settings_fall_back_to_defaults() {
        let temp = TempDir::new("corrupt");
        let path = temp.0.join("settings.json");
        fs::write(&path, "not json").expect("write fixture");

        let settings = load_settings(&path).expect("load settings");

        assert_eq!(settings.stale_secs, DEFAULT_STALE_SECS);
        assert_eq!(settings.large_bytes, DEFAULT_LARGE_BYTES);
    }

    #[test]
    fn atomic_settings_roundtrip_replaces_existing_file() {
        let temp = TempDir::new("atomic-roundtrip");
        let path = temp.0.join("settings.json");
        fs::write(&path, "old contents").expect("write old file");
        let expected = UserSettings {
            stale_secs: DEFAULT_STALE_SECS * 2,
            large_bytes: DEFAULT_LARGE_BYTES * 2,
        };

        persist_settings(&path, &expected).expect("persist settings");
        let actual = load_settings(&path).expect("load settings");

        assert_eq!(actual.stale_secs, expected.stale_secs);
        assert_eq!(actual.large_bytes, expected.large_bytes);
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos();
            let path = std::env::temp_dir().join(format!("pangkas-settings-{tag}-{nanos}"));
            fs::create_dir_all(&path).expect("mkdir");
            TempDir(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
