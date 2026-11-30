//! Read-only query-latency receipt for one completed native scan store.
//!
//! Environment:
//! - `PANGKAS_PROFILE_STORE` (required): completed `.sqlite` store path.
//! - `PANGKAS_PROFILE_OP`: one operation name (default `all`).
//! - `PANGKAS_PROFILE_REPEAT`: timed samples per operation (default 3).
//! - `PANGKAS_PROFILE_PARENT`: folder path for children/reveal/selection.
//! - `PANGKAS_PROFILE_REVEAL`: reveal target path (defaults to a small child).
//!
//! Each timed sample opens a fresh `ScanResultStore`, matching the command
//! layer, and then runs one query. The store stays read-only.

use pangkas_byte_lib::scan::results::{
    ResultFilter, ResultSelection, ResultTreeChildSort, ResultTreeChildrenQuery, ResultTreeQuery,
    ScanResultStore,
};
use pangkas_byte_lib::scan::store::{open_read_only, read_meta};
use std::path::{Path, PathBuf};
use std::time::Instant;

fn meta_text(store_path: &Path, key: &str) -> Result<String, String> {
    let connection = open_read_only(store_path)?;
    let value = read_meta(&connection, key)?;
    String::from_utf8(value).map_err(|error| error.to_string())
}

fn print_meta(store_path: &Path) {
    println!("meta store_bytes {}", file_bytes(store_path));
    for key in [
        "status",
        "complete",
        "platform",
        "entries_seen",
        "result_total",
        "result_safe",
        "result_review",
        "result_large",
        "result_stale",
        "stale_selection_summary_version",
        "stale_selection_summary_selected_count",
        "stale_selection_summary_cleanup_bytes",
        "stale_selection_summary_folder_count",
        "gap_count",
        "duration_ms",
    ] {
        match meta_text(store_path, key) {
            Ok(value) => println!("meta {key} {value}"),
            Err(error) => println!("meta {key} ERR {error}"),
        }
    }
    match meta_text(store_path, "target") {
        Ok(value) => println!("meta target_len {}", value.len()),
        Err(error) => println!("meta target ERR {error}"),
    }
}

fn file_bytes(path: &Path) -> u64 {
    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

fn timed<T>(
    store_path: &Path,
    repeat: usize,
    mut action: impl FnMut(&ScanResultStore) -> Result<T, String>,
) -> (Vec<u128>, T) {
    let mut samples = Vec::with_capacity(repeat);
    let mut last = None;
    for _ in 0..repeat {
        let started = Instant::now();
        let store = ScanResultStore::open(store_path).expect("scan result store must open");
        let value = action(&store).expect("query must succeed");
        samples.push(started.elapsed().as_millis());
        last = Some(value);
    }
    (samples, last.expect("at least one sample"))
}

fn report(name: &str, samples: &[u128], receipt: impl std::fmt::Display) {
    let minimum = samples.iter().min().copied().unwrap_or_default();
    let maximum = samples.iter().max().copied().unwrap_or_default();
    let list = samples
        .iter()
        .map(u128::to_string)
        .collect::<Vec<_>>()
        .join(",");
    println!("op {name} ms_min {minimum} ms_max {maximum} ms_samples {list} {receipt}");
}

fn parent_path(store_path: &Path) -> String {
    if let Ok(value) = std::env::var("PANGKAS_PROFILE_PARENT") {
        return value;
    }
    meta_text(store_path, "target").expect("store target metadata")
}

fn display_paths(store_path: &Path, parent: &str) -> Vec<String> {
    let store = ScanResultStore::open(store_path).expect("scan result store must open");
    let page = store
        .tree_children(&ResultTreeChildrenQuery {
            parent_path: parent.to_owned(),
            filter: ResultFilter::All,
            page_index: 0,
            sort: ResultTreeChildSort::BytesDescNameAsc,
        })
        .expect("children query must succeed");
    let mut paths = vec![page.parent.path.clone()];
    paths.extend(page.rows.iter().take(20).map(|row| row.path.clone()));
    paths
}

fn children_op(store_path: &Path, parent: &str, filter: ResultFilter, repeat: usize, name: &str) {
    let mut total = 0;
    let (samples, _) = timed(store_path, repeat, |store| {
        let page = store.tree_children(&ResultTreeChildrenQuery {
            parent_path: parent.to_owned(),
            filter,
            page_index: 0,
            sort: ResultTreeChildSort::BytesDescNameAsc,
        })?;
        total = page.total;
        Ok(page.total)
    });
    report(name, &samples, format!("total {total}"));
}

fn reveal_op(store_path: &Path, target: &str, filter: ResultFilter, repeat: usize, name: &str) {
    let mut index = 0;
    let (samples, _) = timed(store_path, repeat, |store| {
        let reveal = store.tree_reveal(target, filter)?;
        index = reveal.relative_index.unwrap_or(u64::MAX);
        Ok(reveal.relative_index)
    });
    report(name, &samples, format!("relative_index {index}"));
}

fn selection_op(
    store_path: &Path,
    selection: &ResultSelection,
    paths: &[String],
    repeat: usize,
    name: &str,
) {
    let status_only = std::env::var("PANGKAS_PROFILE_STATUS_ONLY").is_ok_and(|value| value == "1");
    let mut receipt = String::new();
    let (samples, _) = timed(store_path, repeat, |store| {
        if status_only {
            let statuses = store.tree_selection_statuses(selection, paths)?;
            receipt = format!("statuses {}", statuses.len());
            return Ok(statuses.len() as u64);
        }
        let view = store.tree_selection_view(selection, paths)?;
        receipt = format!(
            "selected {} cleanup_bytes {} folders {} statuses {}",
            view.summary.selected_count,
            view.summary.estimated_cleanup_bytes,
            view.summary.folder_count,
            view.statuses.len()
        );
        Ok(view.summary.selected_count)
    });
    report(name, &samples, receipt);
}

fn legacy_selection_op(
    store_path: &Path,
    selection: &ResultSelection,
    paths: &[String],
    repeat: usize,
    name: &str,
) {
    let mut summary = String::new();
    let (samples, _) = timed(store_path, repeat, |store| {
        let view = store.selection_view(selection, paths)?;
        summary = format!(
            "selected {} cleanup_bytes {} folders {} statuses {}",
            view.summary.selected_count,
            view.summary.estimated_cleanup_bytes,
            view.summary.folder_count,
            view.statuses.len()
        );
        Ok(view.summary.selected_count)
    });
    report(name, &samples, summary);
}

fn window_op(
    store_path: &Path,
    parent: &str,
    filter: ResultFilter,
    selection: &ResultSelection,
    repeat: usize,
    name: &str,
) {
    let mut receipt = String::new();
    let (samples, _) = timed(store_path, repeat, |store| {
        let window = store.tree_window(&ResultTreeQuery {
            filter,
            expanded_paths: vec![parent.to_owned()],
            page_index: 0,
            selection: selection.clone(),
            reveal_path: None,
        })?;
        receipt = format!(
            "total {} rows {} page_count {}",
            window.total,
            window.rows.len(),
            window.page_count
        );
        Ok(window.total)
    });
    report(name, &samples, receipt);
}

fn main() {
    let store_path = PathBuf::from(
        std::env::var_os("PANGKAS_PROFILE_STORE").expect("PANGKAS_PROFILE_STORE is required"),
    );
    let operation = std::env::var("PANGKAS_PROFILE_OP").unwrap_or_else(|_| "all".to_owned());
    let repeat = std::env::var("PANGKAS_PROFILE_REPEAT")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(3);
    let parent = parent_path(&store_path);
    let all_paths = display_paths(&store_path, &parent);
    let path_limit = std::env::var("PANGKAS_PROFILE_PATHS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(usize::MAX);
    let paths = all_paths
        .iter()
        .take(path_limit)
        .cloned()
        .collect::<Vec<_>>();
    let reveal_target = std::env::var("PANGKAS_PROFILE_REVEAL").unwrap_or_else(|_| parent.clone());

    let open_samples = {
        let mut samples = Vec::with_capacity(repeat);
        for _ in 0..repeat {
            let started = Instant::now();
            let store = ScanResultStore::open(&store_path).expect("scan result store must open");
            samples.push(started.elapsed().as_millis());
            drop(store);
        }
        samples
    };
    report("open", &open_samples, format!("paths {}", paths.len()));

    let empty_selection = ResultSelection {
        matching_filters: Vec::new(),
        included_paths: Vec::new(),
        excluded_paths: Vec::new(),
    };
    let include_selection = ResultSelection {
        matching_filters: Vec::new(),
        included_paths: vec![parent.clone()],
        excluded_paths: Vec::new(),
    };
    let safe_selection = ResultSelection {
        matching_filters: vec![ResultFilter::Safe],
        included_paths: Vec::new(),
        excluded_paths: Vec::new(),
    };
    let matching_selection = |filter: ResultFilter| ResultSelection {
        matching_filters: vec![filter],
        included_paths: Vec::new(),
        excluded_paths: Vec::new(),
    };

    let runs_all = operation == "all";
    if runs_all || operation == "meta" {
        print_meta(&store_path);
    }
    if runs_all || operation == "children-all" {
        children_op(
            &store_path,
            &parent,
            ResultFilter::All,
            repeat,
            "children-all",
        );
    }
    if runs_all || operation == "children-safe" {
        children_op(
            &store_path,
            &parent,
            ResultFilter::Safe,
            repeat,
            "children-safe",
        );
    }
    if runs_all || operation == "children-review" {
        children_op(
            &store_path,
            &parent,
            ResultFilter::Review,
            repeat,
            "children-review",
        );
    }
    if runs_all || operation == "children-large" {
        children_op(
            &store_path,
            &parent,
            ResultFilter::Large,
            repeat,
            "children-large",
        );
    }
    if runs_all || operation == "children-stale" {
        children_op(
            &store_path,
            &parent,
            ResultFilter::Stale,
            repeat,
            "children-stale",
        );
    }
    if runs_all || operation == "reveal-all" {
        reveal_op(
            &store_path,
            &reveal_target,
            ResultFilter::All,
            repeat,
            "reveal-all",
        );
    }
    if runs_all || operation == "reveal-safe" {
        reveal_op(
            &store_path,
            &reveal_target,
            ResultFilter::Safe,
            repeat,
            "reveal-safe",
        );
    }
    if runs_all || operation == "reveal-review" {
        reveal_op(
            &store_path,
            &reveal_target,
            ResultFilter::Review,
            repeat,
            "reveal-review",
        );
    }
    if runs_all || operation == "reveal-large" {
        reveal_op(
            &store_path,
            &reveal_target,
            ResultFilter::Large,
            repeat,
            "reveal-large",
        );
    }
    if runs_all || operation == "reveal-stale" {
        reveal_op(
            &store_path,
            &reveal_target,
            ResultFilter::Stale,
            repeat,
            "reveal-stale",
        );
    }
    if runs_all || operation == "selection-empty" {
        selection_op(
            &store_path,
            &empty_selection,
            &paths,
            repeat,
            "selection-empty",
        );
    }
    if runs_all || operation == "selection-include-folder" {
        selection_op(
            &store_path,
            &include_selection,
            &paths,
            repeat,
            "selection-include-folder",
        );
    }
    if runs_all || operation == "selection-safe" {
        selection_op(
            &store_path,
            &safe_selection,
            &paths,
            repeat,
            "selection-safe",
        );
    }
    if runs_all || operation == "selection-review" {
        selection_op(
            &store_path,
            &matching_selection(ResultFilter::Review),
            &paths,
            repeat,
            "selection-review",
        );
    }
    if runs_all || operation == "selection-all" {
        selection_op(
            &store_path,
            &matching_selection(ResultFilter::All),
            &paths,
            repeat,
            "selection-all",
        );
    }
    if runs_all || operation == "selection-large" {
        selection_op(
            &store_path,
            &matching_selection(ResultFilter::Large),
            &paths,
            repeat,
            "selection-large",
        );
    }
    if runs_all || operation == "selection-stale" {
        selection_op(
            &store_path,
            &matching_selection(ResultFilter::Stale),
            &paths,
            repeat,
            "selection-stale",
        );
    }
    if runs_all || operation == "legacy-selection-empty" {
        legacy_selection_op(
            &store_path,
            &empty_selection,
            &paths,
            repeat,
            "legacy-selection-empty",
        );
    }
    if runs_all || operation == "legacy-selection-include-folder" {
        legacy_selection_op(
            &store_path,
            &include_selection,
            &paths,
            repeat,
            "legacy-selection-include-folder",
        );
    }
    if runs_all || operation == "window-all-empty" {
        window_op(
            &store_path,
            &parent,
            ResultFilter::All,
            &empty_selection,
            repeat,
            "window-all-empty",
        );
    }
    if runs_all || operation == "window-safe-empty" {
        window_op(
            &store_path,
            &parent,
            ResultFilter::Safe,
            &empty_selection,
            repeat,
            "window-safe-empty",
        );
    }
    if runs_all || operation == "window-stale-empty" {
        window_op(
            &store_path,
            &parent,
            ResultFilter::Stale,
            &empty_selection,
            repeat,
            "window-stale-empty",
        );
    }
}
