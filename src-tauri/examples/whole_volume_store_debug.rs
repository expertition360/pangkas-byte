//! Release-only whole-volume receipt for the bounded native scan path.
//!
//! Environment overrides:
//! - `PANGKAS_SCAN_TARGET` selects the directory (default `/`).
//! - `PANGKAS_SCAN_STORE` selects the temporary SQLite path.
//! - `PANGKAS_KEEP_STORE=1` retains the database after the run.

use pangkas_byte_lib::scan::store::StoreQuota;
use pangkas_byte_lib::scan::{run_scan_to_store, ScanOptions};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::{Instant, SystemTime};

fn main() {
    let target = std::env::var_os("PANGKAS_SCAN_TARGET")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    let store_path = std::env::var_os("PANGKAS_SCAN_STORE")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("pangkas-whole-volume-receipt.sqlite"));
    let store_dir = store_path.parent().expect("store path has a parent");
    let quota = StoreQuota::for_path(store_dir).expect("store quota");
    let opts = ScanOptions {
        target: target.clone(),
        stale_secs: 90 * 86_400,
        large_bytes: 100 * 1024 * 1024,
        preserve_prefixes: vec![],
        home_path: std::env::var("HOME").unwrap_or_default(),
        max_entries: 25_000_000,
        now_epoch_secs: SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_secs() as i64,
    };
    let cancel = AtomicBool::new(false);
    let started = Instant::now();
    let mut last_reported = 0;
    eprintln!(
        "Scanning {} into {}",
        target.display(),
        store_path.display()
    );

    let result = run_scan_to_store(
        &opts,
        &cancel,
        &mut |progress| {
            let elapsed = started.elapsed().as_secs();
            if elapsed >= last_reported + 10 {
                last_reported = elapsed;
                eprintln!(
                    "[{elapsed}s] seen={} bytes={} dir={}",
                    progress.entries_seen,
                    progress.bytes_seen,
                    progress.current_dir.display()
                );
            }
        },
        &store_path,
        quota,
    );

    let elapsed = started.elapsed();
    match result {
        Ok(result) => {
            let store_bytes = std::fs::metadata(&store_path)
                .map(|metadata| metadata.len())
                .unwrap_or(0);
            println!(
                "DONE\n  duration_ms: {}\n  engine_duration_ms: {}\n  entries: {}\n  entries_per_second: {:.0}\n  policy_skips: {}\n  cancelled: {}\n  root_bytes: {}\n  root_dirs: {}\n  store_bytes: {}",
                elapsed.as_millis(),
                result.duration_ms,
                result.entries_seen,
                result.entries_seen as f64 / elapsed.as_secs_f64(),
                result.policy_skips,
                result.cancelled,
                result.root.logical_bytes,
                result.root.directories,
                store_bytes,
            );
        }
        Err(error) => println!("ERR after {} ms: {error:?}", elapsed.as_millis()),
    }

    let keep_store = std::env::var_os("PANGKAS_KEEP_STORE").is_some_and(|value| value == "1");
    if !keep_store {
        let _ = std::fs::remove_file(&store_path);
    }
}
