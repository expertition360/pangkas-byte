#![deny(unsafe_code)]

pub(crate) mod app_identity;
pub mod deletion;
mod deletion_commands;
pub(crate) mod macos_sandbox;
pub mod scan;
mod scan_commands;
mod settings_commands;

use deletion_commands::{
    clear_deletion_manifest, execute_deletion_batch, execute_selection_cleanup,
    get_deletion_manifest, restore_last_cleanup, retry_selection_cleanup,
};
use scan_commands::{
    cancel_scan, get_scan_cleanup_review, get_scan_cleanup_review_chunk,
    get_scan_cleanup_review_selection_chunk, get_scan_result_initial, get_scan_result_page,
    get_scan_result_receipt, get_scan_result_selection_view, get_scan_result_tree_children,
    get_scan_result_tree_reveal, get_scan_result_tree_selection,
    get_scan_result_tree_selection_statuses, get_scan_result_tree_window, get_scan_result_treemap,
    refresh_scan_subtrees, start_scan, ScanRegistry,
};
use settings_commands::{get_settings, get_system_info, save_settings};
use tauri::{webview::NewWindowResponse, Manager, WebviewWindowBuilder};

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn raise_nofile_soft_limit() {
    const TARGET_NOFILE: libc::rlim_t = 8192;
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is a valid writable `libc::rlimit` struct.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        return;
    }
    let desired = limit.rlim_max.min(TARGET_NOFILE);
    if desired > limit.rlim_cur {
        limit.rlim_cur = desired;
        // SAFETY: `limit` holds a valid soft/hard fd limit pair.
        let _ = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) };
    }
}

fn is_allowed_navigation_url(url: &tauri::Url) -> bool {
    let scheme = url.scheme();
    let host = url.host_str();
    if scheme == "tauri" && matches!(host, Some("localhost") | None) {
        return true;
    }
    if matches!(scheme, "http" | "https") && host == Some("tauri.localhost") {
        return true;
    }
    if cfg!(debug_assertions)
        && scheme == "http"
        && matches!(host, Some("localhost" | "127.0.0.1"))
        && url.port() == Some(3000)
    {
        return true;
    }
    false
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(target_os = "macos")]
    raise_nofile_soft_limit();

    let builder = tauri::Builder::default();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let builder = if app_identity::is_macos_sandboxed() {
        // macOS enforces single-instance launches for app bundles natively, and
        // `tauri-plugin-single-instance` binds a Unix socket under `/tmp` that
        // is blocked inside the macOS App Sandbox.
        builder
    } else {
        builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }))
    };

    builder
        .plugin(tauri_plugin_dialog::init())
        .manage(ScanRegistry::default())
        .manage(macos_sandbox::SandboxAccessRegistry::default())
        .setup(|app| {
            app_identity::migrate_legacy_app_state(app.handle());
            app.state::<macos_sandbox::SandboxAccessRegistry>()
                .restore_from_app_data(app.handle());
            let main_config = app
                .config()
                .app
                .windows
                .iter()
                .find(|window| window.label == "main")
                .cloned()
                .ok_or_else(|| "missing main window configuration".to_owned())?;
            WebviewWindowBuilder::from_config(app, &main_config)?
                .on_navigation(is_allowed_navigation_url)
                .on_new_window(|_url, _features| NewWindowResponse::Deny)
                .build()?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            start_scan,
            refresh_scan_subtrees,
            cancel_scan,
            get_scan_result_initial,
            get_scan_result_page,
            get_scan_result_selection_view,
            get_scan_result_receipt,
            get_scan_cleanup_review,
            get_scan_cleanup_review_chunk,
            get_scan_cleanup_review_selection_chunk,
            get_scan_result_treemap,
            get_scan_result_tree_window,
            get_scan_result_tree_children,
            get_scan_result_tree_selection,
            get_scan_result_tree_selection_statuses,
            get_scan_result_tree_reveal,
            execute_deletion_batch,
            execute_selection_cleanup,
            retry_selection_cleanup,
            restore_last_cleanup,
            get_deletion_manifest,
            clear_deletion_manifest,
            get_system_info,
            get_settings,
            save_settings,
            macos_sandbox::register_sandbox_grant,
        ])
        .run(tauri::generate_context!())
        .expect("error while running the Tauri application");
}

#[cfg(test)]
mod tests {
    use super::is_allowed_navigation_url;

    #[test]
    fn navigation_guard_allows_only_app_local_origins() {
        assert!(is_allowed_navigation_url(
            &tauri::Url::parse("tauri://localhost/index.html").expect("url")
        ));
        assert!(is_allowed_navigation_url(
            &tauri::Url::parse("http://tauri.localhost/").expect("url")
        ));
        assert!(is_allowed_navigation_url(
            &tauri::Url::parse("https://tauri.localhost/").expect("url")
        ));
        assert!(!is_allowed_navigation_url(
            &tauri::Url::parse("https://example.com/phish").expect("url")
        ));
        assert!(!is_allowed_navigation_url(
            &tauri::Url::parse("file:///etc/passwd").expect("url")
        ));
        assert!(!is_allowed_navigation_url(
            &tauri::Url::parse("javascript:alert(1)").expect("url")
        ));
    }
}
