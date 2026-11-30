//! Platform mount context.
//!
//! Engine rules 5–7 need mount awareness: exclude pseudo-filesystems always,
//! exclude remote mounts by default, and label overlay/snapshot filesystems
//! as estimates. Linux gets a real implementation by parsing `/proc/mounts`
//! with nothing but std. macOS and Windows get an empty context in v0.1 —
//! the cross-OS research marks their detection paths (Apple statfs via libc,
//! `GetDriveTypeW`) as requiring platform crates that the build currently
//! avoids. That limitation is honest: unknown context means "scan, do not
//! estimate", never "silently skip".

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
        #[cfg(not(target_os = "linux"))]
        {
            Self::empty()
        }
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
            let (class, _recognized) = classify_fstype(_fs_type);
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

    /// True when traversal should not descend into this path's own subtree
    /// because it belongs to an excluded filesystem (pseudo or remote).
    pub fn is_excluded(&self, path: &Path) -> bool {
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

/// Classify a filesystem type name. Returned alongside whether the type was
/// recognized at all; unrecognized types are treated as local storage with a
/// recorded name rather than guessed into exclusion.
fn classify_fstype(fs_type: &str) -> (FsClass, bool) {
    match fs_type {
        "nfs" | "nfs4" | "cifs" | "smbfs" | "sshfs" | "ncpfs" | "afs" | "ceph" | "glusterfs" => {
            (FsClass::Remote, true)
        }
        "proc" | "sysfs" | "devtmpfs" | "devpts" | "securityfs" | "debugfs" | "tracefs"
        | "configfs" | "fusectl" | "pstore" | "bpf" | "autofs" | "hugetlbfs" | "mqueue"
        | "binfmt_misc" | "efivarfs" | "cgroup" | "cgroup2" | "rpc_pipefs" | "selinuxfs"
        | "systemd-1" => (FsClass::Pseudo, true),
        "overlay" | "btrfs" | "zfs" => (FsClass::Estimate, true),
        _ => (FsClass::Local, false),
    }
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
        assert_eq!(classify_fstype("overlay").0, FsClass::Estimate);
        assert_eq!(classify_fstype("btrfs").0, FsClass::Estimate);
        assert_eq!(classify_fstype("somefuturefs").0, FsClass::Local);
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
}
