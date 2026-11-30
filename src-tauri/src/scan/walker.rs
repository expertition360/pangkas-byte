//! Iterative directory traversal.
//!
//! Implements engine rules 1–4 and 8–12 from SPEC.md §4:
//!
//! 1. `symlink_metadata` decides every entry's kind.
//! 2. Link-like directories are never recursed into.
//! 3. Hardlinks are deduplicated by object identity; first link counts.
//! 4. Logical and allocated sizes are carried separately.
//! 8. File contents are never opened, so cloud placeholders never hydrate.
//! 9. Alternate data streams are simply not read (explicit-inclusion later).
//! 10. mtime is the primary time; atime rides along as context.
//! 11. Per-entry errors never stop the walk.
//! 12. An errored entry produces a gap, never zero bytes.
//!
//! The walk is an explicit-stack depth-first traversal so pathological
//! nesting depth cannot overflow the call stack. v0.1 walks single-threaded;
//! throughput budgets get validated against this baseline before any
//! parallelization work.

use super::authority::{metadata_identity_from_metadata, MetadataIdentity};
#[cfg(target_os = "macos")]
use super::authority::{MetadataKind, ObjectIdentity};
use super::model::{FileNode, GapStatus};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Everything known about one non-directory entry after `symlink_metadata`.
#[derive(Debug, Clone)]
pub(crate) struct FileInfo {
    pub path: PathBuf,
    pub logical_bytes: u64,
    pub allocated_bytes: Option<u64>,
    pub modified_epoch: i64,
    /// Access time carried for contract completeness (context only, rule 10).
    #[allow(dead_code)]
    pub accessed_epoch: Option<i64>,
    pub is_symlink: bool,
    /// True when this metadata describes a real directory. Always false for
    /// symlinks: kind comes from `symlink_metadata`, never the target.
    pub is_dir: bool,
    #[allow(dead_code)]
    pub hardlink_count: Option<u64>,
    /// Platform object identity used for hardlink deduplication.
    /// Unix reports (device, inode). Stable Rust 1.98 does not expose the
    /// Windows by-handle identity, so Windows reports `None` until a dedicated
    /// adapter provides (volume serial, file index).
    pub object_identity: Option<(u64, u64)>,
    /// Replacement-detection fingerprint from the same scan observation.
    pub metadata_identity: MetadataIdentity,
}

/// Read metadata without following links, then map it to [`FileInfo`].
pub(crate) fn read_file_info(path: &Path) -> io::Result<FileInfo> {
    let meta = fs::symlink_metadata(path)?;
    Ok(file_info_from_meta(path, &meta))
}

pub(crate) fn file_info_from_meta(path: &Path, meta: &fs::Metadata) -> FileInfo {
    file_info_from_owned_meta(path.to_path_buf(), meta)
}

/// Map already-read directory-entry metadata without cloning its owned path.
pub(crate) fn file_info_from_owned_meta(path: PathBuf, meta: &fs::Metadata) -> FileInfo {
    let logical_bytes = meta.len();
    let allocated_bytes = allocated_size(meta);
    // Pre-epoch timestamps clamp to 0: ancient by definition, never negative.
    let modified_epoch = system_time_to_epoch(meta.modified()).unwrap_or(0);
    let accessed_epoch = meta
        .accessed()
        .ok()
        .and_then(|t| system_time_to_epoch(Ok(t)));
    let is_symlink = meta.file_type().is_symlink();
    let is_dir = meta.file_type().is_dir();
    let metadata_identity = metadata_identity_from_metadata(&path, meta)
        .expect("metadata was already read successfully");

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        FileInfo {
            path,
            logical_bytes,
            allocated_bytes,
            modified_epoch,
            accessed_epoch,
            is_symlink,
            is_dir,
            hardlink_count: Some(meta.nlink()),
            object_identity: Some((meta.dev(), meta.ino())),
            metadata_identity,
        }
    }

    #[cfg(windows)]
    {
        // Rust 1.98 exposes the by-handle identity methods on MetadataExt only
        // behind the unstable `windows_by_handle` feature. Keep the stable
        // build honest until identity comes from a dedicated Windows adapter.
        FileInfo {
            path,
            logical_bytes,
            allocated_bytes,
            modified_epoch,
            accessed_epoch,
            is_symlink,
            is_dir,
            hardlink_count: None,
            object_identity: None,
            metadata_identity,
        }
    }
}

/// One directory entry with either its exact no-follow metadata or a gap.
pub(crate) enum DirectoryObservation {
    Entry(FileInfo),
    Error { path: PathBuf, error: io::Error },
}

#[cfg(not(target_os = "macos"))]
mod directory_reader {
    use super::*;

    pub(crate) struct DirectoryReader {
        parent: PathBuf,
        entries: fs::ReadDir,
    }

    impl DirectoryReader {
        pub(crate) fn open(path: &Path) -> io::Result<Self> {
            Ok(Self {
                parent: path.to_path_buf(),
                entries: fs::read_dir(path)?,
            })
        }

        pub(crate) fn next(&mut self) -> Option<DirectoryObservation> {
            match self.entries.next()? {
                Ok(entry) => {
                    let path = entry.path();
                    // On Windows, `DirEntry::metadata()` comes from the parent
                    // directory's `WIN32_FIND_DATA` cache, whose timestamps can
                    // lag behind the entry's authoritative MFT metadata read by
                    // `fs::symlink_metadata()` during pre-deletion validation.
                    #[cfg(windows)]
                    let metadata = fs::symlink_metadata(&path);
                    #[cfg(not(windows))]
                    let metadata = entry.metadata();
                    match metadata {
                        Ok(metadata) => Some(DirectoryObservation::Entry(
                            file_info_from_owned_meta(path, &metadata),
                        )),
                        Err(error) => Some(DirectoryObservation::Error { path, error }),
                    }
                }
                Err(error) => Some(DirectoryObservation::Error {
                    path: self.parent.join("<unreadable>"),
                    error,
                }),
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod directory_reader {
    use super::*;
    use std::ffi::OsStr;
    use std::fs::File;
    use std::os::fd::AsRawFd as _;
    use std::os::unix::ffi::OsStrExt as _;

    const ATTR_CMN_ERROR: u32 = 0x2000_0000;
    const ATTR_CMN_FLAGS: u32 = 0x0004_0000;
    const ATTR_DIR_MOUNTSTATUS: u32 = 0x0000_0004;
    const SF_FIRMLINK: u32 = 0x0080_0000;
    const BULK_BUFFER_BYTES: usize = 64 * 1024;
    const REQUIRED_COMMON: u32 = libc::ATTR_CMN_NAME
        | libc::ATTR_CMN_DEVID
        | libc::ATTR_CMN_OBJTYPE
        | libc::ATTR_CMN_MODTIME
        | libc::ATTR_CMN_CHGTIME
        | libc::ATTR_CMN_ACCTIME
        | libc::ATTR_CMN_FILEID;
    const REQUESTED_COMMON: u32 = REQUIRED_COMMON | ATTR_CMN_FLAGS;
    const REQUIRED_DIRECTORY: u32 =
        libc::ATTR_DIR_LINKCOUNT | libc::ATTR_DIR_ALLOCSIZE | libc::ATTR_DIR_DATALENGTH;
    const REQUESTED_DIRECTORY: u32 = REQUIRED_DIRECTORY | ATTR_DIR_MOUNTSTATUS;
    const REQUIRED_FILE: u32 =
        libc::ATTR_FILE_LINKCOUNT | libc::ATTR_FILE_ALLOCSIZE | libc::ATTR_FILE_DATALENGTH;

    pub(crate) struct DirectoryReader {
        parent: PathBuf,
        mode: ReaderMode,
    }

    enum ReaderMode {
        Bulk(BulkReader),
        Standard(fs::ReadDir),
    }

    struct BulkReader {
        directory: File,
        attributes: libc::attrlist,
        buffer: Vec<u8>,
        record_offset: usize,
        records_remaining: usize,
        returned_any: bool,
        finished: bool,
    }

    impl DirectoryReader {
        pub(crate) fn open(path: &Path) -> io::Result<Self> {
            Ok(Self {
                parent: path.to_path_buf(),
                mode: ReaderMode::Bulk(BulkReader::open(path)?),
            })
        }

        pub(crate) fn next(&mut self) -> Option<DirectoryObservation> {
            loop {
                match &mut self.mode {
                    ReaderMode::Standard(entries) => {
                        return match entries.next()? {
                            Ok(entry) => {
                                let path = entry.path();
                                match entry.metadata() {
                                    Ok(metadata) => Some(DirectoryObservation::Entry(
                                        file_info_from_owned_meta(path, &metadata),
                                    )),
                                    Err(error) => Some(DirectoryObservation::Error { path, error }),
                                }
                            }
                            Err(error) => Some(DirectoryObservation::Error {
                                path: self.parent.join("<unreadable>"),
                                error,
                            }),
                        };
                    }
                    ReaderMode::Bulk(reader) => match reader.next(&self.parent) {
                        Ok(Some(observation)) => return Some(observation),
                        Ok(None) => return None,
                        Err(error) if !reader.returned_any => {
                            // Network and synthetic filesystems may not support
                            // bulk attributes. Restart with the exact standard
                            // no-follow path before exposing any entry.
                            match fs::read_dir(&self.parent) {
                                Ok(entries) => self.mode = ReaderMode::Standard(entries),
                                Err(fallback_error) => {
                                    reader.finished = true;
                                    return Some(DirectoryObservation::Error {
                                        path: self.parent.join("<unreadable>"),
                                        error: io::Error::new(
                                            fallback_error.kind(),
                                            format!(
                                                "bulk listing failed ({error}); standard listing failed ({fallback_error})"
                                            ),
                                        ),
                                    });
                                }
                            }
                        }
                        Err(error) => {
                            reader.finished = true;
                            return Some(DirectoryObservation::Error {
                                path: self.parent.join("<unreadable>"),
                                error,
                            });
                        }
                    },
                }
            }
        }
    }

    impl BulkReader {
        fn open(path: &Path) -> io::Result<Self> {
            let directory = File::open(path)?;
            Ok(Self {
                directory,
                attributes: libc::attrlist {
                    bitmapcount: libc::ATTR_BIT_MAP_COUNT,
                    reserved: 0,
                    commonattr: libc::ATTR_CMN_RETURNED_ATTRS | ATTR_CMN_ERROR | REQUESTED_COMMON,
                    volattr: 0,
                    dirattr: REQUESTED_DIRECTORY,
                    fileattr: REQUIRED_FILE,
                    forkattr: 0,
                },
                buffer: vec![0; BULK_BUFFER_BYTES],
                record_offset: 0,
                records_remaining: 0,
                returned_any: false,
                finished: false,
            })
        }

        fn next(&mut self, parent: &Path) -> io::Result<Option<DirectoryObservation>> {
            if self.records_remaining == 0 {
                if self.finished {
                    return Ok(None);
                }
                let count = unsafe {
                    // SAFETY: the directory fd and both writable buffers stay
                    // alive for the call. attrlist is fully initialized, and
                    // the kernel receives the exact Vec capacity as its bound.
                    // Pass options = 0 so omitted attributes are not padded
                    // into the record buffer and stay aligned with returned_attrs.
                    libc::getattrlistbulk(
                        self.directory.as_raw_fd(),
                        (&mut self.attributes as *mut libc::attrlist).cast(),
                        self.buffer.as_mut_ptr().cast(),
                        self.buffer.len(),
                        0,
                    )
                };
                if count < 0 {
                    return Err(io::Error::last_os_error());
                }
                if count == 0 {
                    self.finished = true;
                    return Ok(None);
                }
                self.record_offset = 0;
                self.records_remaining = usize::try_from(count)
                    .map_err(|_| io::Error::other("negative bulk entry count"))?;
            }

            let (record, next_offset) = record_at(&self.buffer, self.record_offset)?;
            self.record_offset = next_offset;
            self.records_remaining -= 1;
            self.returned_any = true;
            parse_record(parent, record).map(Some)
        }
    }

    fn record_at(buffer: &[u8], offset: usize) -> io::Result<(&[u8], usize)> {
        let length = read_unaligned::<u32>(buffer, offset)? as usize;
        if length < std::mem::size_of::<u32>() || !length.is_multiple_of(4) {
            return Err(io::Error::other("invalid bulk attribute record length"));
        }
        let next = offset
            .checked_add(length)
            .ok_or_else(|| io::Error::other("bulk attribute record overflow"))?;
        let record = buffer
            .get(offset..next)
            .ok_or_else(|| io::Error::other("bulk attribute record exceeds its buffer"))?;
        Ok((record, next))
    }

    fn parse_record(parent: &Path, record: &[u8]) -> io::Result<DirectoryObservation> {
        let mut cursor = RecordCursor::new(record, std::mem::size_of::<u32>());
        let returned = cursor.read::<libc::attribute_set_t>()?;
        let entry_error = if returned.commonattr & ATTR_CMN_ERROR != 0 {
            cursor.read::<u32>()?
        } else {
            0
        };
        let name_offset = cursor.offset;
        if returned.commonattr & libc::ATTR_CMN_NAME == 0 {
            return Err(io::Error::other("bulk record has no entry name"));
        }
        let name_reference = cursor.read::<libc::attrreference_t>()?;
        let device = (returned.commonattr & libc::ATTR_CMN_DEVID != 0)
            .then(|| cursor.read::<libc::dev_t>())
            .transpose()?;
        let object_type = (returned.commonattr & libc::ATTR_CMN_OBJTYPE != 0)
            .then(|| cursor.read::<u32>())
            .transpose()?;
        let modified = (returned.commonattr & libc::ATTR_CMN_MODTIME != 0)
            .then(|| cursor.read::<libc::timespec>())
            .transpose()?;
        let changed = (returned.commonattr & libc::ATTR_CMN_CHGTIME != 0)
            .then(|| cursor.read::<libc::timespec>())
            .transpose()?;
        let accessed = (returned.commonattr & libc::ATTR_CMN_ACCTIME != 0)
            .then(|| cursor.read::<libc::timespec>())
            .transpose()?;
        let flags = (returned.commonattr & ATTR_CMN_FLAGS != 0)
            .then(|| cursor.read::<u32>())
            .transpose()?;
        let inode = (returned.commonattr & libc::ATTR_CMN_FILEID != 0)
            .then(|| cursor.read::<u64>())
            .transpose()?;
        let directory_links = (returned.dirattr & libc::ATTR_DIR_LINKCOUNT != 0)
            .then(|| cursor.read::<u32>())
            .transpose()?;
        let directory_mount_status = (returned.dirattr & ATTR_DIR_MOUNTSTATUS != 0)
            .then(|| cursor.read::<u32>())
            .transpose()?;
        let directory_allocated = (returned.dirattr & libc::ATTR_DIR_ALLOCSIZE != 0)
            .then(|| cursor.read::<libc::off_t>())
            .transpose()?;
        let directory_length = (returned.dirattr & libc::ATTR_DIR_DATALENGTH != 0)
            .then(|| cursor.read::<libc::off_t>())
            .transpose()?;
        let file_links = (returned.fileattr & libc::ATTR_FILE_LINKCOUNT != 0)
            .then(|| cursor.read::<u32>())
            .transpose()?;
        let file_allocated = (returned.fileattr & libc::ATTR_FILE_ALLOCSIZE != 0)
            .then(|| cursor.read::<libc::off_t>())
            .transpose()?;
        let file_length = (returned.fileattr & libc::ATTR_FILE_DATALENGTH != 0)
            .then(|| cursor.read::<libc::off_t>())
            .transpose()?;
        let name = referenced_name(record, name_offset, name_reference)?;
        let path = parent.join(OsStr::from_bytes(name));

        if entry_error != 0 {
            return Ok(DirectoryObservation::Error {
                path,
                error: io::Error::from_raw_os_error(entry_error as i32),
            });
        }
        // Firmlinks and mount points report the parent volume's stub (dev, ino)
        // in bulk attributes; fall back to lstat so mount-crossing and identity
        // checks see the real target device and inode.
        if flags.is_some_and(|value| value & SF_FIRMLINK != 0)
            || directory_mount_status.is_some_and(|value| value != 0)
        {
            return fallback_observation(path);
        }
        if returned.commonattr & REQUIRED_COMMON != REQUIRED_COMMON {
            return fallback_observation(path);
        }
        let device = device.expect("required device attribute was returned");
        let object_type = object_type.expect("required object type attribute was returned");
        let modified = modified.expect("required modification time attribute was returned");
        let changed = changed.expect("required change time attribute was returned");
        let accessed = accessed.expect("required access time attribute was returned");
        let inode = inode.expect("required file id attribute was returned");

        let (kind, logical_bytes, allocated_bytes, hardlink_count, is_dir, is_symlink) =
            match object_type {
                1 | 3 | 4 | 6 | 7 | 8 | 9 | 10 => {
                    if returned.fileattr & REQUIRED_FILE != REQUIRED_FILE {
                        return fallback_observation(path);
                    }
                    (
                        if object_type == 1 {
                            MetadataKind::File
                        } else {
                            MetadataKind::Other
                        },
                        nonnegative_size(file_length.expect("required file length was returned"))?,
                        Some(nonnegative_size(
                            file_allocated.expect("required file allocation was returned"),
                        )?),
                        u64::from(file_links.expect("required file link count was returned")),
                        false,
                        false,
                    )
                }
                2 => {
                    if returned.dirattr & REQUIRED_DIRECTORY != REQUIRED_DIRECTORY {
                        return fallback_observation(path);
                    }
                    (
                        MetadataKind::Dir,
                        nonnegative_size(
                            directory_length.expect("required directory length was returned"),
                        )?,
                        Some(nonnegative_size(
                            directory_allocated
                                .expect("required directory allocation was returned"),
                        )?),
                        u64::from(
                            directory_links.expect("required directory link count was returned"),
                        ),
                        true,
                        false,
                    )
                }
                5 => {
                    if returned.fileattr & REQUIRED_FILE != REQUIRED_FILE {
                        return fallback_observation(path);
                    }
                    (
                        MetadataKind::Symlink,
                        nonnegative_size(file_length.expect("required file length was returned"))?,
                        Some(nonnegative_size(
                            file_allocated.expect("required file allocation was returned"),
                        )?),
                        u64::from(file_links.expect("required file link count was returned")),
                        false,
                        true,
                    )
                }
                _ => return fallback_observation(path),
            };
        let device = u64::from(device as u32);
        let modified_pair = (modified.tv_sec, modified.tv_nsec);
        let changed_pair = (changed.tv_sec, changed.tv_nsec);
        let info = FileInfo {
            path,
            logical_bytes,
            allocated_bytes,
            modified_epoch: modified.tv_sec.max(0),
            accessed_epoch: (accessed.tv_sec >= 0).then_some(accessed.tv_sec),
            is_symlink,
            is_dir,
            hardlink_count: Some(hardlink_count),
            object_identity: Some((device, inode)),
            metadata_identity: MetadataIdentity {
                kind,
                metadata_bytes: logical_bytes,
                modified: modified_pair,
                changed_or_created: changed_pair,
                object: Some(ObjectIdentity::Unix { device, inode }),
            },
        };
        Ok(DirectoryObservation::Entry(info))
    }

    fn fallback_observation(path: PathBuf) -> io::Result<DirectoryObservation> {
        match read_file_info(&path) {
            Ok(info) => Ok(DirectoryObservation::Entry(info)),
            Err(error) => Ok(DirectoryObservation::Error { path, error }),
        }
    }

    fn nonnegative_size(value: libc::off_t) -> io::Result<u64> {
        u64::try_from(value).map_err(|_| io::Error::other("negative bulk file size"))
    }

    fn referenced_name(
        record: &[u8],
        reference_offset: usize,
        reference: libc::attrreference_t,
    ) -> io::Result<&[u8]> {
        let start = reference_offset
            .checked_add_signed(reference.attr_dataoffset as isize)
            .ok_or_else(|| io::Error::other("bulk name offset overflow"))?;
        let length = usize::try_from(reference.attr_length)
            .map_err(|_| io::Error::other("bulk name length overflow"))?;
        let bytes = record
            .get(start..start.saturating_add(length))
            .ok_or_else(|| io::Error::other("bulk name exceeds its record"))?;
        let name = bytes
            .strip_suffix(&[0])
            .ok_or_else(|| io::Error::other("bulk name is not NUL terminated"))?;
        if name.is_empty() || name.contains(&0) {
            return Err(io::Error::other("bulk name is invalid"));
        }
        Ok(name)
    }

    struct RecordCursor<'a> {
        record: &'a [u8],
        offset: usize,
    }

    impl<'a> RecordCursor<'a> {
        fn new(record: &'a [u8], offset: usize) -> Self {
            Self { record, offset }
        }

        fn read<T>(&mut self) -> io::Result<T> {
            let value = read_unaligned::<T>(self.record, self.offset)?;
            self.offset = self
                .offset
                .checked_add(std::mem::size_of::<T>())
                .ok_or_else(|| io::Error::other("bulk attribute offset overflow"))?;
            Ok(value)
        }
    }

    fn read_unaligned<T>(bytes: &[u8], offset: usize) -> io::Result<T> {
        let end = offset
            .checked_add(std::mem::size_of::<T>())
            .ok_or_else(|| io::Error::other("bulk attribute offset overflow"))?;
        let source = bytes.get(offset..end).ok_or_else(|| {
            io::Error::other(format!(
                "bulk attribute is truncated at {offset}..{end} of {} bytes",
                bytes.len()
            ))
        })?;
        Ok(unsafe {
            // SAFETY: the slice bounds above prove that size_of::<T>() bytes
            // are readable. Attribute records are only four-byte aligned, so
            // read_unaligned is required for timespec and 64-bit values.
            std::ptr::read_unaligned(source.as_ptr().cast::<T>())
        })
    }
}

pub(crate) use directory_reader::DirectoryReader;

#[cfg(all(test, target_os = "macos"))]
mod macos_bulk_tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn bulk_directory_metadata_matches_no_follow_stat_receipts() {
        let root = tempfile::tempdir().expect("temp directory");
        let file = root.path().join("file.bin");
        fs::write(&file, [7_u8; 17]).expect("file");
        fs::create_dir(root.path().join("folder")).expect("folder");
        fs::hard_link(&file, root.path().join("hardlink.bin")).expect("hardlink");
        std::os::unix::fs::symlink("folder", root.path().join("folder-link")).expect("symlink");

        let mut reader = DirectoryReader::open(root.path()).expect("bulk reader");
        let mut observed = BTreeMap::new();
        while let Some(entry) = reader.next() {
            match entry {
                DirectoryObservation::Entry(info) => {
                    observed.insert(info.path.clone(), info);
                }
                DirectoryObservation::Error { path, error } => {
                    panic!("bulk metadata for {}: {error}", path.display());
                }
            }
        }

        for path in [
            file,
            root.path().join("folder"),
            root.path().join("hardlink.bin"),
            root.path().join("folder-link"),
        ] {
            let bulk = observed
                .get(&path)
                .unwrap_or_else(|| panic!("bulk entry for {}", path.display()));
            let stat = read_file_info(&path).expect("no-follow stat");
            assert_eq!(bulk.logical_bytes, stat.logical_bytes, "{path:?}");
            assert_eq!(bulk.allocated_bytes, stat.allocated_bytes, "{path:?}");
            assert_eq!(bulk.modified_epoch, stat.modified_epoch, "{path:?}");
            assert_eq!(bulk.accessed_epoch, stat.accessed_epoch, "{path:?}");
            assert_eq!(bulk.is_symlink, stat.is_symlink, "{path:?}");
            assert_eq!(bulk.is_dir, stat.is_dir, "{path:?}");
            if !bulk.is_dir {
                assert_eq!(bulk.hardlink_count, stat.hardlink_count, "{path:?}");
            }
            assert_eq!(bulk.object_identity, stat.object_identity, "{path:?}");
            assert_eq!(bulk.metadata_identity, stat.metadata_identity, "{path:?}");
        }
    }

    #[test]
    fn bulk_directory_reader_handles_root_firmlinks_and_mount_points_like_lstat() {
        let mut reader = DirectoryReader::open(Path::new("/")).expect("root bulk reader");
        let mut checked = 0_usize;
        while let Some(entry) = reader.next() {
            let DirectoryObservation::Entry(bulk) = entry else {
                continue;
            };
            let Ok(stat) = read_file_info(&bulk.path) else {
                continue;
            };
            assert_eq!(
                bulk.object_identity,
                stat.object_identity,
                "firmlink/mount identity mismatch for {}",
                bulk.path.display()
            );
            assert_eq!(
                bulk.is_dir,
                stat.is_dir,
                "dir kind mismatch for {}",
                bulk.path.display()
            );
            checked += 1;
        }
        assert!(checked > 0, "expected readable root entries on macOS");
    }
}

fn allocated_size(meta: &fs::Metadata) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        // st_blocks counts 512-byte blocks even when st_blksize differs.
        Some(meta.blocks().saturating_mul(512))
    }
    #[cfg(windows)]
    {
        // Compressed/sparse allocation needs GetCompressedFileSizeW; report
        // unknown rather than pretending logical equals allocated.
        let _ = meta;
        None
    }
}

fn system_time_to_epoch(time: io::Result<SystemTime>) -> Option<i64> {
    time.ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
}

/// Tracks which object identities have already contributed bytes.
///
/// First-seen identity counts toward unique totals; later links of the same
/// object cross with `duplicate_link = true` so receipts stay complete while
/// totals stay correct.
#[derive(Debug, Default)]
pub(crate) struct HardlinkLedger {
    seen: std::collections::HashSet<(u64, u64)>,
}

impl HardlinkLedger {
    /// Returns true when this identity was unseen and is now registered.
    pub fn register(&mut self, info: &FileInfo) -> bool {
        if info.hardlink_count.is_some_and(|count| count <= 1) {
            return true;
        }
        match info.object_identity {
            Some(key) => self.seen.insert(key),
            // No identity means we cannot dedupe; counting is the honest
            // default because skipping bytes silently would understate usage.
            None => true,
        }
    }
}

/// Map one read error onto its gap classification.
pub(crate) fn gap_status_for(err: &io::Error) -> GapStatus {
    match err.kind() {
        io::ErrorKind::PermissionDenied => GapStatus::PermissionDenied,
        _ => GapStatus::ReadError,
    }
}

/// Build a [`FileNode`] from walker info plus dedup verdicts.
pub(crate) fn build_file_node(
    info: &FileInfo,
    duplicate_link: bool,
    counts_toward_unique: bool,
) -> FileNode {
    FileNode {
        path: info.path.clone(),
        logical_bytes: info.logical_bytes,
        allocated_bytes: info.allocated_bytes,
        modified_time: info.modified_epoch,
        is_symlink: info.is_symlink,
        duplicate_link,
        counts_toward_unique,
    }
}
