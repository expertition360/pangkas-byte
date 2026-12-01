//! Whole-volume scan validation: runs `/` to natural completion with no
//! time limit, no cancel, no valve interference beyond the production bound.
//! Prints DONE with exact totals when finished.
use pangkas_byte_lib::scan::{run_scan, ScanOptions};
use std::sync::atomic::AtomicBool;
use std::time::{Instant, SystemTime};

fn main() {
    let opts = ScanOptions {
        target: "/".into(),
        stale_secs: 90 * 86_400,
        large_bytes: 100 * 1024 * 1024,
        preserve_prefixes: vec![],
        home_path: std::env::var("HOME").unwrap_or_default(),
        max_entries: 25_000_000,
        now_epoch_secs: SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64,
    };
    let cancel = AtomicBool::new(false);
    let started_at = Instant::now();
    eprintln!("Scanning / — no time limit, no cancel. Waiting for natural completion…");

    let result = run_scan(&opts, &cancel, &mut |p| {
        let elapsed = started_at.elapsed().as_secs();
        if elapsed.is_multiple_of(30) {
            eprintln!(
                "[{}s] seen={} bytes={} dir={}",
                elapsed,
                p.entries_seen,
                p.bytes_seen,
                p.current_dir.display()
            );
        }
    });

    let total_secs = started_at.elapsed().as_secs();
    match result {
        Ok(r) => println!(
            "DONE\n  duration: {}s\n  entries: {}\n  policy_skips: {}\n  cancelled: {}\n  root_bytes: {}\n  root_dirs: {}",
            total_secs,
            r.entries_seen,
            r.policy_skips,
            r.cancelled,
            r.root.logical_bytes,
            r.root.directories,
        ),
        Err(e) => println!("ERR {e:?}"),
    }
}
