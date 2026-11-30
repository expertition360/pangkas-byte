//! Deterministic release benchmark for scan throughput, store size, and query/validation latency.
//!
//! Environment overrides:
//! - `PANGKAS_BENCH_TARGET`: directory to scan (required).
//! - `PANGKAS_BENCH_RUNS`: timed scan runs after 1 warmup (default 5).
//! - `PANGKAS_BENCH_QUERY_RUNS`: timed query runs after 1 warmup (default 5).

use pangkas_byte_lib::scan::authority::ScanAuthorization;
use pangkas_byte_lib::scan::results::{
    ResultFilter, ResultSelection, ResultTreeChildSort, ResultTreeChildrenQuery, ScanResultStore,
    ScanResultStorePool,
};
use pangkas_byte_lib::scan::store::StoreQuota;
use pangkas_byte_lib::scan::{run_scan_to_store, ScanOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const CATEGORY_RELATIVE_PREFIXES: &[&str] = &[
    ".npm",
    "Library/Caches/pip",
    ".cache/pip",
    "AppData/Local/pip/Cache",
    "Library/Caches/uv",
    ".cache/uv",
    "AppData/Local/uv/cache",
    "Library/Developer/Xcode/DerivedData",
    "Library/Caches/Google/Chrome",
    ".cache/google-chrome",
    "AppData/Local/Google/Chrome/User Data/Default/Cache",
    "AppData/Local/Google/Chrome/User Data/Default/Code Cache",
    "AppData/Local/Google/Chrome/User Data/Default/GPUCache",
    "Library/QuickLook",
    ".cache/thumbnails",
    "Library/Logs/DiagnosticReports",
    "AppData/Local/CrashDumps",
    "Library/Developer/CoreSimulator/Devices",
];

fn median_u128(values: &[u128]) -> u128 {
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    sorted[sorted.len() / 2]
}

fn median_f64(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    sorted[sorted.len() / 2]
}

fn format_us_samples(label: &str, samples: &[u128], detail: &str) {
    let min = samples.iter().copied().min().unwrap_or(0);
    let max = samples.iter().copied().max().unwrap_or(0);
    let med = median_u128(samples);
    println!("query {label:<28} median_us={med:>8} range_us={min}..{max} {detail}");
}

fn time_query<T>(runs: usize, mut action: impl FnMut() -> Result<T, String>) -> (Vec<u128>, T) {
    let _warmup = action().expect("warmup query failed");
    let mut samples = Vec::with_capacity(runs);
    let mut last = None;
    for _ in 0..runs {
        let started = Instant::now();
        let value = action().expect("timed query failed");
        samples.push(started.elapsed().as_micros());
        last = Some(value);
    }
    (samples, last.expect("at least one run"))
}

fn build_preserve_prefixes(home: &str) -> Vec<PathBuf> {
    let base = if home.is_empty() {
        PathBuf::from("/Users/bench")
    } else {
        PathBuf::from(home)
    };
    CATEGORY_RELATIVE_PREFIXES
        .iter()
        .map(|rel| base.join(rel))
        .collect()
}

fn find_validation_subdir(target: &Path) -> Option<PathBuf> {
    let candidate = target.join("pangkas-byte").join("src");
    if candidate.is_dir() {
        return Some(candidate);
    }
    std::fs::read_dir(target)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.is_dir())
}

fn main() {
    let target = std::env::var_os("PANGKAS_BENCH_TARGET")
        .map(PathBuf::from)
        .expect("set PANGKAS_BENCH_TARGET to a directory to benchmark");
    let runs: usize = std::env::var("PANGKAS_BENCH_RUNS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5)
        .max(1);
    let query_runs: usize = std::env::var("PANGKAS_BENCH_QUERY_RUNS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5)
        .max(1);

    let home_path = std::env::var("HOME").unwrap_or_default();
    let store_path = std::env::temp_dir().join("pangkas-perf-lever.sqlite");
    let store_dir = store_path.parent().expect("temp dir has parent");
    let quota = StoreQuota::for_path(store_dir).expect("store quota");
    let now_epoch_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock")
        .as_secs() as i64;
    let preserve_prefixes = build_preserve_prefixes(&home_path);

    let opts = ScanOptions {
        target: target.clone(),
        stale_secs: 90 * 86_400,
        large_bytes: 100 * 1024 * 1024,
        preserve_prefixes,
        home_path,
        max_entries: 0,
        now_epoch_secs,
    };

    let cancel = AtomicBool::new(false);
    // Warmup run (not reported)
    let warmup =
        run_scan_to_store(&opts, &cancel, &mut |_| {}, &store_path, quota).expect("warmup scan");
    assert!(!warmup.cancelled, "warmup scan cancelled unexpectedly");

    let mut scan_ms = Vec::with_capacity(runs);
    let mut walk_ms_samples = Vec::with_capacity(runs);
    let mut finalize_ms_samples = Vec::with_capacity(runs);
    let mut rates = Vec::with_capacity(runs);
    let mut store_sizes = Vec::with_capacity(runs);
    let mut expected_entries = warmup.entries_seen;
    let mut expected_bytes = warmup.root.logical_bytes;
    let mut expected_dirs = warmup.root.directories;
    let mut expected_gaps = warmup.gaps.len();

    for i in 0..runs {
        let started = Instant::now();
        let mut finalizing_at: Option<Instant> = None;
        let result = run_scan_to_store(
            &opts,
            &cancel,
            &mut |p| {
                if p.phase == "finalizing" && finalizing_at.is_none() {
                    finalizing_at = Some(Instant::now());
                }
            },
            &store_path,
            quota,
        )
        .expect("scan run");
        let elapsed = started.elapsed();
        let walk_dur = finalizing_at
            .map(|t| t.saturating_duration_since(started))
            .unwrap_or(elapsed);
        let fin_dur = elapsed.saturating_sub(walk_dur);
        assert!(!result.cancelled, "timed scan {i} cancelled");
        assert_eq!(result.entries_seen, expected_entries, "entry count drift");
        assert_eq!(
            result.root.logical_bytes, expected_bytes,
            "byte count drift"
        );
        expected_entries = result.entries_seen;
        expected_bytes = result.root.logical_bytes;
        expected_dirs = result.root.directories;
        expected_gaps = result.gaps.len();
        let ms = elapsed.as_millis();
        let rate = result.entries_seen as f64 / elapsed.as_secs_f64();
        let bytes = std::fs::metadata(&store_path).map(|m| m.len()).unwrap_or(0);
        scan_ms.push(ms);
        walk_ms_samples.push(walk_dur.as_millis());
        finalize_ms_samples.push(fin_dur.as_millis());
        rates.push(rate);
        store_sizes.push(bytes as u128);
    }

    let med_ms = median_u128(&scan_ms);
    let min_ms = scan_ms.iter().copied().min().unwrap_or(0);
    let max_ms = scan_ms.iter().copied().max().unwrap_or(0);
    let med_walk = median_u128(&walk_ms_samples);
    let med_fin = median_u128(&finalize_ms_samples);
    let med_rate = median_f64(&rates);
    let min_rate = rates.iter().copied().fold(f64::INFINITY, f64::min);
    let max_rate = rates.iter().copied().fold(0.0_f64, f64::max);
    let med_store = median_u128(&store_sizes);
    let bytes_per_entry = med_store as f64 / expected_entries.max(1) as f64;

    println!(
        "scan runs={runs} entries={expected_entries} dirs={expected_dirs} bytes={expected_bytes} gaps={expected_gaps} median_ms={med_ms} (walk={med_walk} fin={med_fin}) range_ms={min_ms}..{max_ms} median_eps={med_rate:.0} range_eps={min_rate:.0}..{max_rate:.0} store_bytes={med_store} bytes_per_entry={bytes_per_entry:.1}"
    );

    let root_path = dunce::canonicalize(&target)
        .expect("canonical target")
        .to_string_lossy()
        .into_owned();

    // Cold-open per query (matches current command layer)
    let (samples, initial) = time_query(query_runs, || {
        let store = ScanResultStore::open(&store_path)?;
        store.initial("bench-scan")
    });
    format_us_samples(
        "cold_open+initial",
        &samples,
        &format!(
            "total={} safe={} large={} stale={}",
            initial.summary.total,
            initial.summary.safe,
            initial.summary.large,
            initial.summary.stale
        ),
    );

    // Pooled checkout (matches new command layer)
    let pool = ScanResultStorePool::new(store_path.clone());
    let (samples, _) = time_query(query_runs, || {
        let store = pool.checkout()?;
        store.initial("bench-scan")
    });
    format_us_samples("pooled+initial", &samples, "");

    for (label, filter) in [
        ("tree_children_all", ResultFilter::All),
        ("tree_children_safe", ResultFilter::Safe),
        ("tree_children_large", ResultFilter::Large),
        ("tree_children_stale", ResultFilter::Stale),
    ] {
        let (samples, page) = time_query(query_runs, || {
            let store = pool.checkout()?;
            store.tree_children(&ResultTreeChildrenQuery {
                parent_path: root_path.clone(),
                filter,
                page_index: 0,
                sort: ResultTreeChildSort::BytesDescNameAsc,
            })
        });
        format_us_samples(
            &format!("pooled_{label}"),
            &samples,
            &format!("rows={} total={}", page.rows.len(), page.total),
        );
    }

    // Warm-store reused handle
    let reused_store = ScanResultStore::open(&store_path).expect("reused store");
    let (samples, _) = time_query(query_runs, || reused_store.initial("bench-scan"));
    format_us_samples("reused+initial", &samples, "");

    for (label, filter) in [
        ("tree_children_all", ResultFilter::All),
        ("tree_children_safe", ResultFilter::Safe),
        ("tree_children_large", ResultFilter::Large),
        ("tree_children_stale", ResultFilter::Stale),
    ] {
        let (samples, page) = time_query(query_runs, || {
            let store = ScanResultStore::open(&store_path)?;
            store.tree_children(&ResultTreeChildrenQuery {
                parent_path: root_path.clone(),
                filter,
                page_index: 0,
                sort: ResultTreeChildSort::BytesDescNameAsc,
            })
        });
        format_us_samples(
            &format!("cold_{label}"),
            &samples,
            &format!("rows={} total={}", page.rows.len(), page.total),
        );
    }

    let large_last_page = initial.summary.large.div_ceil(100).saturating_sub(1) as i64;
    let (samples, large_page) = time_query(query_runs, || {
        reused_store.page(ResultFilter::Large, large_last_page)
    });
    format_us_samples(
        "page_large_last",
        &samples,
        &format!("rows={} total={}", large_page.rows.len(), large_page.total),
    );

    let stale_selection = ResultSelection {
        matching_filters: vec![ResultFilter::Stale],
        included_paths: vec![],
        excluded_paths: vec![],
    };
    let (samples, sel_view) = time_query(query_runs, || {
        reused_store.tree_selection_view(&stale_selection, std::slice::from_ref(&root_path))
    });
    format_us_samples(
        "tree_selection_stale",
        &samples,
        &format!("selected={}", sel_view.summary.selected_count),
    );

    let (samples, review_batch) = time_query(query_runs, || {
        reused_store.review_selection_chunk(&stale_selection, 0)
    });
    format_us_samples(
        "review_chunk_stale_0",
        &samples,
        &format!(
            "items={} total={}",
            review_batch.items.len(),
            review_batch.total
        ),
    );

    if let Some(subdir) = find_validation_subdir(&target) {
        let canonical_sub = dunce::canonicalize(&subdir).expect("canonical subdir");
        let auth = ScanAuthorization::from_store("bench-scan".to_owned(), store_path.clone());
        if let Some(authorized) = auth.item(&canonical_sub) {
            let (samples, _) = time_query(query_runs, || auth.validate_item_tree(&authorized));
            format_us_samples(
                "validate_item_tree",
                &samples,
                &format!("dir={}", canonical_sub.display()),
            );
            let session = auth.open_session().expect("auth session");
            let (session_samples, _) =
                time_query(query_runs, || session.validate_item_tree(&authorized));
            format_us_samples(
                "validate_tree_session",
                &session_samples,
                &format!("dir={}", canonical_sub.display()),
            );
            drop(session);
        }
        // Release read connections before benchmarking in-place incremental refresh.
        drop(reused_store);
        pool.close();
        let runtime = pangkas_byte_lib::scan::classifier::RuntimeClassifierConfig::default();
        let (refresh_samples, _) = time_query(query_runs, || {
            pangkas_byte_lib::scan::refresh::refresh_store_subtrees(
                &store_path,
                std::slice::from_ref(&canonical_sub),
                &opts,
                &runtime,
            )
        });
        format_us_samples(
            "incremental_refresh_sub",
            &refresh_samples,
            &format!("dir={}", canonical_sub.display()),
        );
    }

    if std::env::var_os("PANGKAS_BENCH_KEEP_STORE").is_none() {
        let _ = std::fs::remove_file(&store_path);
    } else {
        println!("kept_store={}", store_path.display());
    }
}
