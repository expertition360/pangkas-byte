pub mod deletion;
mod deletion_commands;
mod opener_commands;
pub mod scan;
mod scan_commands;
mod settings_commands;

use deletion_commands::{
    clear_deletion_manifest, execute_deletion_batch, execute_selection_cleanup,
    get_deletion_manifest, restore_last_cleanup, retry_selection_cleanup,
};
use opener_commands::open_external_url;
use scan_commands::{
    cancel_scan, get_scan_cleanup_review, get_scan_cleanup_review_chunk,
    get_scan_cleanup_review_selection_chunk, get_scan_result_initial, get_scan_result_page,
    get_scan_result_receipt, get_scan_result_selection_view, get_scan_result_tree_children,
    get_scan_result_tree_reveal, get_scan_result_tree_selection,
    get_scan_result_tree_selection_statuses, get_scan_result_tree_window, get_scan_result_treemap,
    refresh_scan_subtrees, start_scan, ScanRegistry,
};
use settings_commands::{get_settings, get_system_info, save_settings};

#[cfg(target_os = "macos")]
fn raise_nofile_soft_limit() {
    const TARGET_NOFILE: libc::rlim_t = 8192;
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        return;
    }
    let desired = limit.rlim_max.min(TARGET_NOFILE);
    if desired > limit.rlim_cur {
        limit.rlim_cur = desired;
        let _ = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) };
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(target_os = "macos")]
    raise_nofile_soft_limit();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(ScanRegistry::default())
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
            open_external_url,
        ])
        .run(tauri::generate_context!())
        .expect("error while running the Tauri application");
}
