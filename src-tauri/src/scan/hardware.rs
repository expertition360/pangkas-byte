//! Adaptive hardware profile for scanning, SQLite storage, and query pooling.
//!
//! Low-end devices (spinning HDDs, 2–4 cores, 4 GiB RAM) need bounded
//! concurrency and compact page caches to avoid seek thrashing and memory
//! pressure. High-end NVMe systems (12+ cores, 16+ GiB RAM) scale concurrency
//! and sorter budgets up to saturate fast storage.

use std::path::Path;
use sysinfo::{MemoryRefreshKind, RefreshKind, System};

const GIB: u64 = 1024 * 1024 * 1024;
const LOW_RAM_LIMIT: u64 = 4 * GIB;
const HIGH_RAM_THRESHOLD: u64 = 16 * GIB;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageKind {
    SolidState,
    Rotational,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HardwareProfile {
    pub storage: StorageKind,
    pub logical_cores: usize,
    pub total_ram_bytes: u64,
    pub walker_threads: usize,
    pub writer_batch_entries: usize,
    pub writer_channel_batches: usize,
    pub sqlite_cache_kib: u64,
    pub sqlite_sorter_threads: u32,
    pub read_pool_size: usize,
    pub read_cache_kib: u64,
}

impl HardwareProfile {
    /// Detect hardware characteristics for `target` on the running OS.
    pub fn detect(target: &Path) -> Self {
        let cores = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1);
        let ram = detect_total_ram_bytes();
        let storage = detect_storage_kind(target);
        Self::from_specs(cores, ram, storage)
    }

    /// Detect a conservative general-purpose profile when no scan target path
    /// is available (for example, sizing a read-only connection pool).
    pub fn detect_host() -> Self {
        let cores = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1);
        let ram = detect_total_ram_bytes();
        Self::from_specs(cores, ram, StorageKind::Unknown)
    }

    /// Pure deterministic sizing rule shared by production detection and tests.
    pub fn from_specs(logical_cores: usize, total_ram_bytes: u64, storage: StorageKind) -> Self {
        let cores = logical_cores.max(1);
        let (
            ram_walker_cap,
            writer_batch_entries,
            writer_channel_batches,
            sqlite_cache_kib,
            mut sqlite_sorter_threads,
            mut read_pool_size,
            read_cache_kib,
        ) = if total_ram_bytes > 0 && total_ram_bytes <= LOW_RAM_LIMIT {
            (4, 512, 4, 16 * 1024, 1_u32, 1_usize, 4 * 1024)
        } else if total_ram_bytes >= HIGH_RAM_THRESHOLD {
            (
                16,
                2_048,
                12,
                128 * 1024,
                (cores / 2).clamp(2, 8) as u32,
                4,
                16 * 1024,
            )
        } else {
            (
                8,
                1_024,
                8,
                32 * 1024,
                (cores / 2).clamp(1, 4) as u32,
                2,
                8 * 1024,
            )
        };

        let walker_threads = match storage {
            StorageKind::Rotational => {
                // Parallel directory walks cause seek storms on spinning disks
                // and remote mounts. Cap workers and SQLite sorter threads.
                sqlite_sorter_threads = 1;
                read_pool_size = 1;
                cores.min(2)
            }
            StorageKind::SolidState => cores.min(ram_walker_cap).max(1),
            StorageKind::Unknown => cores.min(ram_walker_cap.min(6)).max(1),
        };

        Self {
            storage,
            logical_cores: cores,
            total_ram_bytes,
            walker_threads,
            writer_batch_entries,
            writer_channel_batches,
            sqlite_cache_kib,
            sqlite_sorter_threads,
            read_pool_size,
            read_cache_kib,
        }
    }
}

fn detect_total_ram_bytes() -> u64 {
    let refresh = RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram());
    System::new_with_specifics(refresh)
        .map(|system| system.total_memory())
        .unwrap_or(8 * GIB)
}

#[cfg(target_os = "linux")]
fn detect_storage_kind(path: &Path) -> StorageKind {
    use std::os::unix::fs::MetadataExt as _;

    let Ok(meta) = std::fs::metadata(path) else {
        return StorageKind::Unknown;
    };
    let dev = meta.dev();
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    let sys_dev = Path::new("/sys/dev/block").join(format!("{major}:{minor}"));
    for candidate in [
        sys_dev.join("queue/rotational"),
        sys_dev.join("../queue/rotational"),
    ] {
        if let Ok(raw) = std::fs::read_to_string(&candidate) {
            match raw.trim() {
                "0" => return StorageKind::SolidState,
                "1" => return StorageKind::Rotational,
                _ => {}
            }
        }
    }
    StorageKind::Unknown
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn detect_storage_kind(path: &Path) -> StorageKind {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;

    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return StorageKind::Unknown;
    };
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return StorageKind::Unknown;
    }
    // Non-local mounts (SMB, NFS, etc.) should use conservative concurrency.
    if (stat.f_flags & (libc::MNT_LOCAL as u32)) == 0 {
        return StorageKind::Rotational;
    }
    let fstype = unsafe { std::ffi::CStr::from_ptr(stat.f_fstypename.as_ptr()) }
        .to_string_lossy()
        .to_ascii_lowercase();
    if fstype == "apfs" {
        return StorageKind::SolidState;
    }
    StorageKind::Unknown
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn detect_storage_kind(path: &Path) -> StorageKind {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;

    const DRIVE_REMOTE: u32 = 4;
    const DRIVE_CDROM: u32 = 5;

    let mut root = path.to_path_buf();
    while let Some(parent) = root.parent() {
        if parent == root {
            break;
        }
        root = parent.to_path_buf();
    }
    let mut wide: Vec<u16> = root.as_os_str().encode_wide().collect();
    if !wide.ends_with(&[b'\\' as u16]) {
        wide.push(b'\\' as u16);
    }
    wide.push(0);
    let drive_type = unsafe { GetDriveTypeW(wide.as_ptr()) };
    if drive_type == DRIVE_REMOTE || drive_type == DRIVE_CDROM {
        return StorageKind::Rotational;
    }
    StorageKind::Unknown
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn detect_storage_kind(_path: &Path) -> StorageKind {
    StorageKind::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_end_hdd_clamps_concurrency_and_memory() {
        let profile = HardwareProfile::from_specs(4, 4 * GIB, StorageKind::Rotational);
        assert_eq!(profile.walker_threads, 2);
        assert_eq!(profile.sqlite_cache_kib, 16 * 1024);
        assert_eq!(profile.sqlite_sorter_threads, 1);
        assert_eq!(profile.read_pool_size, 1);
        assert_eq!(profile.writer_batch_entries, 512);
    }

    #[test]
    fn high_end_nvme_scales_concurrency_and_cache() {
        let profile = HardwareProfile::from_specs(12, 24 * GIB, StorageKind::SolidState);
        assert_eq!(profile.walker_threads, 12);
        assert_eq!(profile.sqlite_cache_kib, 128 * 1024);
        assert_eq!(profile.sqlite_sorter_threads, 6);
        assert_eq!(profile.read_pool_size, 4);
        assert_eq!(profile.writer_batch_entries, 2_048);
    }

    #[test]
    fn single_core_machine_stays_valid() {
        let profile = HardwareProfile::from_specs(0, 2 * GIB, StorageKind::Unknown);
        assert_eq!(profile.walker_threads, 1);
        assert_eq!(profile.sqlite_sorter_threads, 1);
        assert_eq!(profile.read_pool_size, 1);
    }
}
