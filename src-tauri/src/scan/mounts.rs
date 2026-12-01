//! Platform mount context.
//!
//! Engine rules 5–7 need mount awareness: exclude pseudo-filesystems always,
//! exclude remote mounts by default, and label overlay/snapshot filesystems
//! as estimates. Linux parses `/proc/mounts`, macOS queries mounted volumes via
//! `getfsstat(MNT_NOWAIT)`, and Windows inspects logical drives with
//! `GetLogicalDrives` + `GetDriveTypeW`. Unknown context always defaults to
//! local storage rather than silently skipping paths.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Filesystem classification for one mount point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsClass {
    /// Real local storage. Scanned normally.
    Local,
    /// Kernel/proc pseudo-filesystem. Never scanned (rule 6).
    Pseudo,
    /// Remote/network mount. Excluded from scans by default (rule 6).
    Remote,
    /// Overlay or copy-on-write snapshot semantics. Scanned but totals are
    /// labeled as logical-view estimates (rule 7).
    Estimate,
}

/// Longest-prefix map of mount point → filesystem class for the current
/// machine.
#[derive(Debug, Clone, Default)]
pub struct MountContext {
    mounts: BTreeMap<PathBuf, MountInfo>,
}

#[derive(Debug, Clone)]
struct MountInfo {
    class: FsClass,
}

impl MountContext {
    pub fn empty() -> Self {
        MountContext::default()
    }

    /// Build the context for the running OS.
    pub fn for_current_system() -> Self {
        #[cfg(target_os = "linux")]
        {
            match std::fs::read_to_string("/proc/mounts") {
                Ok(text) => Self::from_proc_mounts(&text),
                Err(_) => Self::empty(),
            }
        }
        #[cfg(target_os = "macos")]
        {
            Self::from_macos_mounts()
        }
        #[cfg(windows)]
        {
            Self::from_windows_drives()
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        {
            Self::empty()
        }
    }

    #[cfg(target_os = "macos")]
    #[allow(unsafe_code)]
    fn from_macos_mounts() -> Self {
        use std::ffi::CStr;
        use std::os::unix::ffi::OsStrExt as _;

        // MNT_NOWAIT never blocks on stale or unreachable network mounts.
        let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
        if count <= 0 {
            return Self::empty();
        }
        let capacity = usize::try_from(count).unwrap_or(0).saturating_add(8);
        let mut entries: Vec<libc::statfs> = vec![unsafe { std::mem::zeroed() }; capacity];
        let buf_bytes =
            i32::try_from(capacity * std::mem::size_of::<libc::statfs>()).unwrap_or(i32::MAX);
        let actual = unsafe { libc::getfsstat(entries.as_mut_ptr(), buf_bytes, libc::MNT_NOWAIT) };
        if actual <= 0 {
            return Self::empty();
        }
        let actual = usize::try_from(actual).unwrap_or(0).min(entries.len());
        let mut mounts = BTreeMap::new();
        for entry in &entries[..actual] {
            let mount_cstr = unsafe { CStr::from_ptr(entry.f_mntonname.as_ptr()) };
            let mount_bytes = mount_cstr.to_bytes();
            if mount_bytes.is_empty() || mount_bytes[0] != b'/' {
                continue;
            }
            let fstype_cstr = unsafe { CStr::from_ptr(entry.f_fstypename.as_ptr()) };
            let fstype = fstype_cstr.to_string_lossy();
            let is_local = (entry.f_flags & (libc::MNT_LOCAL as u32)) != 0;
            let class = classify_macos_mount(&fstype, is_local);
            let mount_path = PathBuf::from(std::ffi::OsStr::from_bytes(mount_bytes));
            mounts.insert(mount_path, MountInfo { class });
        }
        Self { mounts }
    }

    #[cfg(windows)]
    #[allow(unsafe_code)]
    fn from_windows_drives() -> Self {
        use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
        const DRIVE_REMOTE: u32 = 4;

        let mask = unsafe { GetLogicalDrives() };
        if mask == 0 {
            return Self::empty();
        }
        let mut mounts = BTreeMap::new();
        for idx in 0..26_u8 {
            if (mask & (1_u32 << idx)) == 0 {
                continue;
            }
            let letter = (b'A' + idx) as char;
            let root = format!("{letter}:\\");
            let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
            let drive_type = unsafe { GetDriveTypeW(wide.as_ptr()) };
            let class = if drive_type == DRIVE_REMOTE {
                FsClass::Remote
            } else {
                FsClass::Local
            };
            mounts.insert(PathBuf::from(root), MountInfo { class });
        }
        Self { mounts }
    }

    /// Parse `/proc/mounts` content. Exposed for tests on every platform:
    /// parsing is pure string work even where /proc itself is absent.
    pub fn from_proc_mounts(text: &str) -> Self {
        let mut mounts = BTreeMap::new();
        for line in text.lines() {
            let mut fields = line.split_whitespace();
            let (_device, mount_point, _fs_type) = (fields.next(), fields.next(), fields.next());
            let (Some(mount_point), Some(_fs_type)) = (mount_point, _fs_type) else {
                continue;
            };
            let mount_point = decode_mount_point(mount_point);
            if !mount_point.starts_with('/') {
                continue;
            }
            let (mut class, _recognized) = classify_fstype(_fs_type);
            if _fs_type == "tmpfs" && is_runtime_pseudo_tmpfs_path(&mount_point) {
                class = FsClass::Pseudo;
            }
            // A deeper mount of the same prefix wins because BTreeMap ordering
            // makes later inserts of equal keys overwrite; distinct prefixes
            // are resolved at lookup time by longest match instead.
            mounts.insert(PathBuf::from(mount_point), MountInfo { class });
        }
        MountContext { mounts }
    }

    /// True when no mounts are tracked so every mount lookup is a no-op.
    pub fn is_empty(&self) -> bool {
        self.mounts.is_empty()
    }

    /// True when any excluded mount sits beneath `dir` (meaning children of
    /// `dir` still need per-entry exclusion checks).
    pub fn has_excluded_descendant(&self, dir: &Path) -> bool {
        if self.mounts.is_empty() {
            return false;
        }
        self.mounts.iter().any(|(mount_point, info)| {
            matches!(info.class, FsClass::Pseudo | FsClass::Remote)
                && mount_point.starts_with(dir)
                && mount_point.as_path() != dir
        })
    }

    /// True when any non-excluded local or estimate mount sits strictly beneath
    /// `dir`, indicating bind mounts or nested volumes may be encountered.
    pub fn has_nested_local_mount(&self, dir: &Path) -> bool {
        if self.mounts.is_empty() {
            return false;
        }
        self.mounts.iter().any(|(mount_point, info)| {
            matches!(info.class, FsClass::Local | FsClass::Estimate)
                && mount_point.starts_with(dir)
                && mount_point.as_path() != dir
        })
    }

    /// True when traversal should not descend into this path's own subtree
    /// because it belongs to an excluded filesystem (pseudo or remote) or a
    /// Windows UNC network share.
    pub fn is_excluded(&self, path: &Path) -> bool {
        if is_unc_network_path(path) {
            return true;
        }
        matches!(
            self.lookup(path),
            Some(info) if matches!(info.class, FsClass::Pseudo | FsClass::Remote)
        )
    }

    /// True when this path sits on a filesystem whose totals must be labeled
    /// as estimates (overlay or snapshot semantics).
    pub fn is_estimate(&self, path: &Path) -> bool {
        matches!(self.lookup(path), Some(info) if info.class == FsClass::Estimate)
    }

    fn lookup(&self, path: &Path) -> Option<&MountInfo> {
        // Longest matching mount-point prefix wins.
        self.mounts
            .iter()
            .rev()
            .find(|(mount_point, _)| path.starts_with(mount_point.as_path()))
            .map(|(_, info)| info)
    }
}

fn is_runtime_pseudo_tmpfs_path(mount_point: &str) -> bool {
    matches!(
        mount_point,
        "/run" | "/dev" | "/dev/shm" | "/sys" | "/sys/fs/cgroup"
    ) || mount_point.starts_with("/run/")
        || mount_point.starts_with("/dev/")
        || mount_point.starts_with("/sys/")
}

pub(crate) fn is_unc_network_path(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    let unified = raw.replace('\\', "/");
    (unified.starts_with("//") && !unified.starts_with("//?/"))
        || unified.starts_with("//?/UNC/")
        || unified.starts_with("//?/unc/")
}

/// Classify a filesystem type name. Returned alongside whether the type was
/// recognized at all; unrecognized types are treated as local storage with a
/// recorded name rather than guessed into exclusion.
fn classify_fstype(fs_type: &str) -> (FsClass, bool) {
    match fs_type {
        "nfs" | "nfs4" | "nfsd" | "cifs" | "smbfs" | "sshfs" | "ncpfs" | "afs" | "ceph"
        | "glusterfs" | "afpfs" | "webdav" | "ftp" | "davfs" | "davfs2" | "9p" | "lustre"
        | "coda" | "ocfs2" | "gfs2" | "gpfs" | "panfs" | "orangefs" | "pvfs2" | "vmhgfs"
        | "vboxsf" | "prl_fs" | "virtiofs" => (FsClass::Remote, true),
        "proc" | "sysfs" | "devtmpfs" | "devpts" | "devfs" | "volfs" | "fdesc" | "securityfs"
        | "debugfs" | "tracefs" | "configfs" | "fusectl" | "pstore" | "bpf" | "autofs"
        | "hugetlbfs" | "mqueue" | "binfmt_misc" | "efivarfs" | "cgroup" | "cgroup2"
        | "rpc_pipefs" | "selinuxfs" | "systemd-1" | "ramfs" | "nsfs" | "fuse.portal" => {
            (FsClass::Pseudo, true)
        }
        "overlay" | "btrfs" | "zfs" | "nullfs" => (FsClass::Estimate, true),
        // Block-backed and local encrypted FUSE filesystems stay local; network
        // and unknown user-space `fuse.*` mounts (sshfs, rclone, s3fs, gvfs,
        // davfs, cloud mounts) are treated as remote so a dead FUSE daemon
        // cannot wedge traversal or silently cross into network storage.
        "fuseblk" | "fuse.ntfs" | "fuse.ntfs-3g" | "fuse.exfat" | "fuse.ext2" | "fuse.ext3"
        | "fuse.ext4" | "fuse.apfs" | "fuse.ecryptfs" | "fuse.gocryptfs" | "fuse.cryfs" => {
            (FsClass::Local, true)
        }
        other if other.starts_with("fuse.") => (FsClass::Remote, true),
        _ => (FsClass::Local, false),
    }
}

#[cfg(any(target_os = "macos", test))]
fn classify_macos_mount(fs_type: &str, is_local: bool) -> FsClass {
    let (class, recognized) = classify_fstype(fs_type);
    if recognized {
        return class;
    }
    if !is_local {
        return FsClass::Remote;
    }
    FsClass::Local
}

/// `/proc/mounts` escapes spaces, tabs, newlines and backslashes in octal.
/// Decode the escaped bytes and re-validate as UTF-8; unknown escapes pass
/// through unchanged so we never silently drop bytes from a path.
fn decode_mount_point(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        // An escape sequence is a backslash plus exactly three digits, and
        // all three must fit inside the string.
        if bytes[i] == b'\\' && i + 3 < bytes.len() {
            let digits = &raw[i + 1..i + 4];
            if let Some(value) = u8::from_str_radix(digits, 8)
                .ok()
                .filter(|_| digits.bytes().all(|b| b.is_ascii_digit()))
            {
                out.push(value);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl MountContext {
    /// Test helper: direct probe used by unit tests below.
    #[cfg(test)]
    fn is_known_mount_point(&self, path: &Path) -> bool {
        self.mounts.contains_key(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_known_fstypes() {
        assert_eq!(classify_fstype("ext4").0, FsClass::Local);
        assert_eq!(classify_fstype("apfs").0, FsClass::Local);
        assert_eq!(classify_fstype("ntfs").0, FsClass::Local);
        assert_eq!(classify_fstype("proc").0, FsClass::Pseudo);
        assert_eq!(classify_fstype("sysfs").0, FsClass::Pseudo);
        assert_eq!(classify_fstype("nfs4").0, FsClass::Remote);
        assert_eq!(classify_fstype("cifs").0, FsClass::Remote);
        assert_eq!(classify_fstype("fuse.sshfs").0, FsClass::Remote);
        assert_eq!(classify_fstype("fuse.rclone").0, FsClass::Remote);
        assert_eq!(classify_fstype("davfs").0, FsClass::Remote);
        assert_eq!(classify_fstype("9p").0, FsClass::Remote);
        assert_eq!(classify_fstype("lustre").0, FsClass::Remote);
        assert_eq!(classify_fstype("fuseblk").0, FsClass::Local);
        assert_eq!(classify_fstype("ramfs").0, FsClass::Pseudo);
        assert_eq!(classify_fstype("overlay").0, FsClass::Estimate);
        assert_eq!(classify_fstype("btrfs").0, FsClass::Estimate);
        assert_eq!(classify_fstype("somefuturefs").0, FsClass::Local);
    }

    #[test]
    fn excludes_remote_fuse_runtime_tmpfs_and_unc_while_keeping_tmp_local() {
        let text = "\
/dev/nvme0n1p2 / ext4 rw,relatime 0 0
tmpfs /tmp tmpfs rw,nosuid,nodev 0 0
tmpfs /run tmpfs rw,nosuid,nodev 0 0
remote:bucket /mnt/cloud fuse.rclone rw 0 0
";
        let ctx = MountContext::from_proc_mounts(text);
        assert!(!ctx.is_excluded(Path::new("/tmp/build-cache")));
        assert!(ctx.is_excluded(Path::new("/run/user/1000")));
        assert!(ctx.is_excluded(Path::new("/mnt/cloud/archive.zip")));
        assert!(ctx.is_excluded(Path::new(r"\\fileserver\share\cache")));
        assert!(ctx.is_excluded(Path::new("//fileserver/share/cache")));
    }

    #[test]
    fn parses_proc_mounts_and_resolves_longest_prefix() {
        let text = "\
sysfs /sys sysfs rw,nosuid,nodev,noexec,relatime 0 0
/dev/nvme0n1p2 / ext4 rw,relatime 0 0
/home/ada/big /home/ada/projects nfs4 rw 0 0
overlay /var/lib/docker overlay rw 0 0
";
        let ctx = MountContext::from_proc_mounts(text);
        assert!(!ctx.is_excluded(Path::new("/home/ada")));
        assert!(ctx.is_excluded(Path::new("/sys/class")));
        // The nfs4 mount point itself and everything beneath it are excluded.
        assert!(ctx.is_excluded(Path::new("/home/ada/projects")));
        assert!(ctx.is_excluded(Path::new("/home/ada/projects/node_modules")));
        // The overlay estimate label applies to its own subtree only.
        assert!(ctx.is_estimate(Path::new("/var/lib/docker/containers/x")));
        assert!(!ctx.is_estimate(Path::new("/home/ada")));
    }

    #[test]
    fn decodes_octal_escapes_in_mount_points() {
        let ctx = MountContext::from_proc_mounts("/dev/sdb1 /mnt/my\\040disk ext4 rw 0 0\n");
        assert!(ctx.is_known_mount_point(Path::new("/mnt/my disk")));
        // Non-ASCII bytes survive as UTF-8 rather than being mangled.
        let utf8 = MountContext::from_proc_mounts("/dev/sdc1 /mnt/caf\\303\\251 ext4 rw 0 0\n");
        assert!(utf8.is_known_mount_point(Path::new("/mnt/café")));
    }

    #[test]
    fn empty_context_excludes_nothing() {
        let ctx = MountContext::empty();
        assert!(!ctx.is_excluded(Path::new("/")));
        assert!(!ctx.is_estimate(Path::new("/")));
    }

    #[test]
    fn macos_mount_classifier_handles_pseudo_and_nonlocal_flags() {
        assert_eq!(classify_macos_mount("apfs", true), FsClass::Local);
        assert_eq!(classify_macos_mount("devfs", true), FsClass::Pseudo);
        assert_eq!(classify_macos_mount("autofs", false), FsClass::Pseudo);
        assert_eq!(classify_macos_mount("smbfs", false), FsClass::Remote);
        assert_eq!(classify_macos_mount("customnet", false), FsClass::Remote);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_system_mounts_detect_local_root_and_pseudo_dev() {
        let ctx = MountContext::for_current_system();
        assert!(!ctx.is_excluded(Path::new("/")));
        assert!(ctx.is_excluded(Path::new("/dev")));
    }
}
