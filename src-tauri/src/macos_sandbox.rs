//! macOS App Sandbox security-scoped bookmark persistence and active grant
//! management.
//!
//! Outside a macOS App Sandbox (all unsigned open-source builds, direct
//! notarized DMGs, Linux, and Windows), this module is an explicit no-op so
//! non-App-Store builds require zero Apple entitlements or bookmark handling.

#[cfg(any(target_os = "macos", test))]
use crate::app_identity::{is_macos_sandboxed, is_real_file};
#[cfg(any(target_os = "macos", test))]
use serde::{Deserialize, Serialize};
#[cfg(target_os = "macos")]
use std::collections::HashMap;
#[cfg(any(target_os = "macos", test))]
use std::fs;
#[cfg(any(target_os = "macos", test))]
use std::io::Write;
#[cfg(any(target_os = "macos", test))]
use std::path::Path;
#[cfg(target_os = "macos")]
use std::path::PathBuf;
#[cfg(any(target_os = "macos", test))]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(any(target_os = "macos", test))]
use std::sync::Mutex;
#[cfg(any(target_os = "macos", test))]
use std::time::{SystemTime, UNIX_EPOCH};
#[cfg(target_os = "macos")]
use tauri::Manager;
use tauri::{AppHandle, State};

#[cfg(any(target_os = "macos", test))]
const BOOKMARKS_FILE: &str = "sandbox-bookmarks.json";
#[cfg(any(target_os = "macos", test))]
const MAX_PERSISTED_BOOKMARKS: usize = 64;
#[cfg(any(target_os = "macos", test))]
static TEMP_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StoredBookmark {
    path: String,
    bookmark: String,
}

#[cfg(target_os = "macos")]
struct ActiveScopedGrant {
    url: objc2::rc::Retained<objc2_foundation::NSURL>,
    accessed: bool,
}

#[cfg(target_os = "macos")]
impl Drop for ActiveScopedGrant {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if self.accessed {
            // SAFETY: `self.accessed` is true only when `startAccessingSecurityScopedResource`
            // previously succeeded on `self.url`.
            unsafe {
                self.url.stopAccessingSecurityScopedResource();
            }
        }
    }
}

#[cfg(any(target_os = "macos", test))]
#[derive(Default)]
struct SandboxAccessState {
    entries: Vec<StoredBookmark>,
    session_roots: Vec<String>,
    #[cfg(target_os = "macos")]
    active_grants: HashMap<String, ActiveScopedGrant>,
}

/// Managed registry of active and persisted macOS App Sandbox folder grants.
#[derive(Default)]
pub struct SandboxAccessRegistry {
    #[cfg(any(target_os = "macos", test))]
    state: Mutex<SandboxAccessState>,
}

impl SandboxAccessRegistry {
    #[cfg(any(target_os = "macos", test))]
    fn lock_state(&self) -> std::sync::MutexGuard<'_, SandboxAccessState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Restore previously granted security-scoped bookmarks at startup when
    /// running inside a macOS App Sandbox.
    #[cfg(target_os = "macos")]
    pub fn restore_from_app_data(&self, app: &AppHandle) {
        if !is_macos_sandboxed() {
            return;
        }
        let Ok(data_dir) = app.path().app_data_dir() else {
            return;
        };
        let store_path = data_dir.join(BOOKMARKS_FILE);
        if let Err(error) = self.restore_from_path(&store_path) {
            eprintln!("component=macos_sandbox boundary=restore_bookmarks error={error}");
        }
    }

    /// No-op outside macOS.
    #[cfg(not(target_os = "macos"))]
    pub fn restore_from_app_data(&self, _app: &AppHandle) {}

    #[cfg(target_os = "macos")]
    fn restore_from_path(&self, store_path: &Path) -> Result<(), String> {
        let loaded = load_stored_bookmarks(store_path)?;
        if loaded.is_empty() {
            return Ok(());
        }

        let mut valid_entries = Vec::new();
        let mut active_grants = HashMap::new();
        let mut dirty = false;

        for entry in loaded {
            match macos::resolve_security_scoped_bookmark(&entry.bookmark) {
                Ok((resolved_path, grant, stale)) => {
                    let Some(normalized) = normalize_granted_path(&resolved_path) else {
                        dirty = true;
                        continue;
                    };
                    let bookmark = if stale {
                        dirty = true;
                        macos::create_security_scoped_bookmark(Path::new(&normalized))
                            .unwrap_or(entry.bookmark)
                    } else {
                        entry.bookmark
                    };
                    let key = comparable_root_key(&normalized);
                    upsert_bookmark_entry(&mut valid_entries, normalized, bookmark);
                    active_grants.insert(key, grant);
                }
                Err(_) => {
                    dirty = true;
                }
            }
        }

        if dirty {
            persist_stored_bookmarks(store_path, &valid_entries)?;
        }

        let mut guard = self.lock_state();
        guard.entries = valid_entries;
        guard.active_grants = active_grants;
        Ok(())
    }

    /// Return the normalized roots currently granted to this sandboxed process.
    #[cfg(any(target_os = "macos", test))]
    pub fn granted_roots(&self) -> Vec<String> {
        if !is_macos_sandboxed() {
            return Vec::new();
        }
        let guard = self.lock_state();
        collect_granted_roots(&guard.entries, &guard.session_roots)
    }

    /// Outside macOS, sandbox grants are never used.
    #[cfg(not(any(target_os = "macos", test)))]
    pub fn granted_roots(&self) -> Vec<String> {
        Vec::new()
    }

    #[cfg(target_os = "macos")]
    fn register_path(&self, store_path: &Path, raw_path: &str) -> Result<Vec<String>, String> {
        let normalized = normalize_granted_path(raw_path)
            .ok_or_else(|| "sandbox grant path must be an absolute path".to_owned())?;
        let candidate = PathBuf::from(&normalized);
        if !candidate.is_dir() {
            return Err("sandbox grant path must be an existing directory".to_owned());
        }

        let created = macos::create_security_scoped_bookmark(&candidate).and_then(|bookmark| {
            let (resolved, grant, _stale) = macos::resolve_security_scoped_bookmark(&bookmark)?;
            let resolved_norm = normalize_granted_path(&resolved).unwrap_or(normalized.clone());
            Ok((resolved_norm, bookmark, grant))
        });

        let mut guard = self.lock_state();
        match created {
            Ok((resolved_path, bookmark, grant)) => {
                let key = comparable_root_key(&resolved_path);
                upsert_bookmark_entry(&mut guard.entries, resolved_path, bookmark);
                guard.active_grants.insert(key, grant);
                let snapshot = guard.entries.clone();
                let roots = collect_granted_roots(&guard.entries, &guard.session_roots);
                drop(guard);
                persist_stored_bookmarks(store_path, &snapshot)?;
                Ok(roots)
            }
            Err(error) => {
                // Keep in-session tracking when a transient volume declines
                // persistent security-scoped bookmarks so the current scan can
                // still proceed cleanly.
                eprintln!(
                    "component=macos_sandbox boundary=register_bookmark fallback=session_only error={error}"
                );
                upsert_session_root(&mut guard.session_roots, normalized);
                Ok(collect_granted_roots(&guard.entries, &guard.session_roots))
            }
        }
    }
}

/// Record a user-selected directory grant inside a macOS App Sandbox build.
/// Returns the updated list of granted roots, or an empty list when not sandboxed.
#[tauri::command]
pub async fn register_sandbox_grant(
    app: AppHandle,
    sandbox: State<'_, SandboxAccessRegistry>,
    path: String,
) -> Result<Vec<String>, String> {
    #[cfg(target_os = "macos")]
    {
        if !is_macos_sandboxed() {
            return Ok(Vec::new());
        }
        let store_path = app
            .path()
            .app_data_dir()
            .map_err(|error| format!("cannot resolve app-data dir: {error}"))?
            .join(BOOKMARKS_FILE);
        sandbox.register_path(&store_path, &path)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, sandbox, path);
        Ok(Vec::new())
    }
}

#[cfg(any(target_os = "macos", test))]
fn normalize_granted_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    if !trimmed.starts_with('/') {
        return None;
    }
    let without_trailing = trimmed.trim_end_matches('/');
    if without_trailing.is_empty() {
        Some("/".to_owned())
    } else {
        Some(without_trailing.to_owned())
    }
}

#[cfg(any(target_os = "macos", test))]
fn comparable_root_key(path: &str) -> String {
    path.to_ascii_lowercase()
}

#[cfg(any(target_os = "macos", test))]
fn upsert_bookmark_entry(entries: &mut Vec<StoredBookmark>, path: String, bookmark: String) {
    let key = comparable_root_key(&path);
    entries.retain(|existing| comparable_root_key(&existing.path) != key);
    entries.push(StoredBookmark { path, bookmark });
    if entries.len() > MAX_PERSISTED_BOOKMARKS {
        let excess = entries.len() - MAX_PERSISTED_BOOKMARKS;
        entries.drain(..excess);
    }
}

#[cfg(any(target_os = "macos", test))]
fn upsert_session_root(session_roots: &mut Vec<String>, path: String) {
    let key = comparable_root_key(&path);
    session_roots.retain(|existing| comparable_root_key(existing) != key);
    session_roots.push(path);
    if session_roots.len() > MAX_PERSISTED_BOOKMARKS {
        let excess = session_roots.len() - MAX_PERSISTED_BOOKMARKS;
        session_roots.drain(..excess);
    }
}

#[cfg(any(target_os = "macos", test))]
fn collect_granted_roots(entries: &[StoredBookmark], session_roots: &[String]) -> Vec<String> {
    let mut roots = Vec::with_capacity(entries.len() + session_roots.len());
    let mut seen = std::collections::HashSet::new();
    for path in entries
        .iter()
        .map(|entry| entry.path.as_str())
        .chain(session_roots.iter().map(String::as_str))
    {
        if seen.insert(comparable_root_key(path)) {
            roots.push(path.to_owned());
        }
    }
    roots.sort();
    roots
}

#[cfg(any(target_os = "macos", test))]
fn load_stored_bookmarks(path: &Path) -> Result<Vec<StoredBookmark>, String> {
    if !is_real_file(path).map_err(|error| error.to_string())? {
        return Ok(Vec::new());
    }
    let content = fs::read_to_string(path).map_err(|error| error.to_string())?;
    let parsed: Vec<StoredBookmark> =
        serde_json::from_str(&content).map_err(|error| error.to_string())?;
    Ok(parsed)
}

#[cfg(any(target_os = "macos", test))]
fn persist_stored_bookmarks(path: &Path, entries: &[StoredBookmark]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "sandbox bookmark path has no parent directory".to_owned())?;
    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }

    let mut json = serde_json::to_vec_pretty(entries).map_err(|error| error.to_string())?;
    json.push(b'\n');

    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "sandbox bookmark path has an invalid file name".to_owned())?;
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
            .map_err(|error| format!("cannot create temporary bookmark file: {error}"))?;
        temp.write_all(&json)
            .map_err(|error| format!("cannot write temporary bookmark file: {error}"))?;
        temp.sync_all()
            .map_err(|error| format!("cannot sync temporary bookmark file: {error}"))?;
        drop(temp);
        fs::rename(&temp_path, path)
            .map_err(|error| format!("cannot replace bookmark file: {error}"))?;
        #[cfg(unix)]
        {
            fs::File::open(parent)
                .and_then(|directory| directory.sync_all())
                .map_err(|error| format!("cannot sync bookmark directory: {error}"))?;
        }
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

#[cfg(target_os = "macos")]
mod macos {
    use super::ActiveScopedGrant;
    use base64::Engine as _;
    use objc2::runtime::Bool;
    use objc2_foundation::{
        NSData, NSError, NSString, NSURLBookmarkCreationOptions, NSURLBookmarkResolutionOptions,
        NSURL,
    };
    use std::ffi::c_void;
    use std::path::Path;
    use std::ptr::NonNull;

    fn ns_error(error: &NSError) -> String {
        error.localizedDescription().to_string()
    }

    #[allow(unsafe_code)]
    pub(super) fn create_security_scoped_bookmark(path: &Path) -> Result<String, String> {
        let path_str = path
            .to_str()
            .ok_or_else(|| "filesystem path is not valid UTF-8".to_owned())?;
        let url = NSURL::fileURLWithPath(&NSString::from_str(path_str));
        let data = url
            .bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(
                NSURLBookmarkCreationOptions::WithSecurityScope,
                None,
                None,
            )
            .map_err(|error| ns_error(&error))?;
        let mut bytes = vec![0_u8; data.length()];
        if !bytes.is_empty() {
            // SAFETY: `bytes` has exact length `data.length()` and valid writable pointer.
            unsafe {
                data.getBytes_length(
                    NonNull::new_unchecked(bytes.as_mut_ptr().cast::<c_void>()),
                    bytes.len(),
                );
            }
        }
        Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
    }

    #[allow(unsafe_code)]
    pub(super) fn resolve_security_scoped_bookmark(
        value: &str,
    ) -> Result<(String, ActiveScopedGrant, bool), String> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(value)
            .map_err(|error| error.to_string())?;
        // SAFETY: `bytes` stays live for the duration of `dataWithBytes:length:` which copies bytes.
        let data = unsafe { NSData::dataWithBytes_length(bytes.as_ptr().cast(), bytes.len()) };
        let mut stale = Bool::NO;
        // SAFETY: `data` is a valid NSData and `stale` is a valid out-parameter.
        let url = unsafe {
            NSURL::URLByResolvingBookmarkData_options_relativeToURL_bookmarkDataIsStale_error(
                &data,
                NSURLBookmarkResolutionOptions::WithSecurityScope
                    | NSURLBookmarkResolutionOptions::WithoutUI
                    | NSURLBookmarkResolutionOptions::WithoutMounting,
                None,
                &mut stale,
            )
        }
        .map_err(|error| ns_error(&error))?;
        let resolved_path = url
            .path()
            .map(|path| path.to_string())
            .ok_or_else(|| "resolved security-scoped bookmark has no filesystem path".to_owned())?;
        // SAFETY: `url` is a valid resolved security-scoped NSURL; Drop pairs any true result with stop.
        let accessed = unsafe { url.startAccessingSecurityScopedResource() };
        Ok((
            resolved_path,
            ActiveScopedGrant { url, accessed },
            stale == Bool::YES,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_granted_path_validates_and_trims_trailing_slashes() {
        assert_eq!(normalize_granted_path(""), None);
        assert_eq!(normalize_granted_path("relative/path"), None);
        assert_eq!(normalize_granted_path("/bad\0path"), None);
        assert_eq!(normalize_granted_path("/"), Some("/".to_owned()));
        assert_eq!(
            normalize_granted_path("/Users/demo///"),
            Some("/Users/demo".to_owned())
        );
    }

    #[test]
    fn stored_bookmarks_roundtrip_deduplicate_and_cap_entries() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store_path = temp.path().join(BOOKMARKS_FILE);

        let mut entries = Vec::new();
        for index in 0..(MAX_PERSISTED_BOOKMARKS + 5) {
            upsert_bookmark_entry(
                &mut entries,
                format!("/Users/demo/folder-{index:03}"),
                format!("bm-{index:03}"),
            );
        }
        upsert_bookmark_entry(
            &mut entries,
            "/Users/demo/FOLDER-010".to_owned(),
            "bm-updated".to_owned(),
        );

        assert_eq!(entries.len(), MAX_PERSISTED_BOOKMARKS);
        assert!(entries
            .iter()
            .any(|entry| entry.path == "/Users/demo/FOLDER-010" && entry.bookmark == "bm-updated"));

        persist_stored_bookmarks(&store_path, &entries).expect("persist");
        let loaded = load_stored_bookmarks(&store_path).expect("load");
        assert_eq!(loaded, entries);

        let mut session_roots = Vec::new();
        upsert_session_root(&mut session_roots, "/Users/demo/folder-010".to_owned());
        upsert_session_root(&mut session_roots, "/Volumes/Archive".to_owned());
        let combined = collect_granted_roots(&loaded, &session_roots);
        assert_eq!(combined.len(), MAX_PERSISTED_BOOKMARKS + 1);
        assert!(combined.contains(&"/Volumes/Archive".to_owned()));
    }

    #[cfg(unix)]
    #[test]
    fn load_stored_bookmarks_ignores_symlinks() {
        let temp = tempfile::tempdir().expect("tempdir");
        let outside = temp.path().join("outside.json");
        fs::write(&outside, r#"[{"path":"/Users/demo","bookmark":"abc"}]"#).expect("outside");
        let symlink = temp.path().join(BOOKMARKS_FILE);
        std::os::unix::fs::symlink(&outside, &symlink).expect("symlink");

        let loaded = load_stored_bookmarks(&symlink).expect("ignore symlink");
        assert!(loaded.is_empty());
    }
}
