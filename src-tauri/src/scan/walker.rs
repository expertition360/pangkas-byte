//! Iterative directory traversal.
//!
//! Implements the core traversal invariants:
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
#[cfg(any(target_os = "macos", windows))]
use super::authority::{MetadataKind, ObjectIdentity};
use super::model::{FileNode, GapStatus};
use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Maximum entries buffered from one directory before yielding so 99.9% of
/// directories close their OS directory handle before recursion while huge
/// flat folders remain strictly bounded in RAM.
const MAX_BUFFERED_DIRECTORY_ENTRIES: usize = 1024;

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

#[cfg(all(not(target_os = "macos"), not(windows)))]
mod directory_reader {
    use super::*;

    pub(crate) struct DirectoryReader {
        parent: PathBuf,
        entries: Option<fs::ReadDir>,
        buffered: VecDeque<DirectoryObservation>,
    }

    impl DirectoryReader {
        pub(crate) fn open(path: &Path) -> io::Result<Self> {
            let mut reader = Self {
                parent: path.to_path_buf(),
                entries: Some(fs::read_dir(path)?),
                buffered: VecDeque::new(),
            };
            reader.refill();
            Ok(reader)
        }

        pub(crate) fn next(&mut self) -> Option<DirectoryObservation> {
            if self.buffered.is_empty() {
                self.refill();
            }
            self.buffered.pop_front()
        }

        fn refill(&mut self) {
            let Some(entries) = self.entries.as_mut() else {
                return;
            };
            while self.buffered.len() < MAX_BUFFERED_DIRECTORY_ENTRIES {
                match entries.next() {
                    Some(Ok(entry)) => {
                        let path = entry.path();
                        match entry.metadata() {
                            Ok(metadata) => self.buffered.push_back(DirectoryObservation::Entry(
                                file_info_from_owned_meta(path, &metadata),
                            )),
                            Err(error) => self
                                .buffered
                                .push_back(DirectoryObservation::Error { path, error }),
                        }
                    }
                    Some(Err(error)) => self.buffered.push_back(DirectoryObservation::Error {
                        path: self.parent.join("<unreadable>"),
                        error,
                    }),
                    None => {
                        // Drop the directory handle immediately so deep DFS
                        // stacks never accumulate open file descriptors.
                        self.entries = None;
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(any(windows, test))]
mod windows_bulk_format {
    use std::io;

    pub(crate) const WINDOWS_TICKS_PER_SEC: i64 = 10_000_000;
    pub(crate) const WINDOWS_TO_UNIX_EPOCH_SECS: i64 = 11_644_473_600;
    pub(crate) const FILE_ATTRIBUTE_DIRECTORY_FLAG: u32 = 0x10;
    pub(crate) const FILE_ATTRIBUTE_REPARSE_POINT_FLAG: u32 = 0x400;

    /// Exact 88-byte fixed prefix of Win32 `FILE_ID_EXTD_DIR_INFO` before its
    /// variable-length `FileName: [u16; 1]` trailing array.
    ///
    /// Reading this header instead of the full `FILE_ID_EXTD_DIR_INFO` struct
    /// (96 bytes due to trailing alignment padding) avoids an out-of-bounds
    /// read when the final entry in a 64 KiB bulk buffer has a 1-3 character
    /// name packed flush against the buffer end.
    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    pub(crate) struct WindowsBulkDirHeader {
        pub next_entry_offset: u32,
        pub file_index: u32,
        pub creation_time: i64,
        pub last_access_time: i64,
        pub last_write_time: i64,
        pub change_time: i64,
        pub end_of_file: i64,
        pub allocation_size: i64,
        pub file_attributes: u32,
        pub file_name_length: u32,
        pub ea_size: u32,
        pub reparse_point_tag: u32,
        pub file_id: [u8; 16],
    }

    const _: () = assert!(std::mem::size_of::<WindowsBulkDirHeader>() == 88);

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct ParsedWindowsBulkEntry {
        pub wide_name: Vec<u16>,
        pub creation_time: i64,
        pub last_access_time: i64,
        pub last_write_time: i64,
        pub end_of_file: i64,
        pub allocation_size: i64,
        pub file_attributes: u32,
        pub file_id: [u8; 16],
    }

    impl ParsedWindowsBulkEntry {
        pub(crate) fn is_reparse_point(&self) -> bool {
            (self.file_attributes & FILE_ATTRIBUTE_REPARSE_POINT_FLAG) != 0
        }

        pub(crate) fn is_directory(&self) -> bool {
            (self.file_attributes & FILE_ATTRIBUTE_DIRECTORY_FLAG) != 0
        }
    }

    #[allow(unsafe_code)]
    pub(crate) fn parse_windows_bulk_records(
        bytes: &[u8],
        mut on_entry: impl FnMut(ParsedWindowsBulkEntry) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut offset = 0_usize;
        let header_size = std::mem::size_of::<WindowsBulkDirHeader>();
        loop {
            let header_end = offset
                .checked_add(header_size)
                .ok_or_else(|| io::Error::other("Windows bulk header offset overflow"))?;
            if header_end > bytes.len() {
                return Err(io::Error::other("truncated Windows bulk directory entry"));
            }
            let header = unsafe {
                // SAFETY: `offset..header_end` is strictly within `bytes` and
                // `WindowsBulkDirHeader` is a plain-old-data `#[repr(C)]`
                // layout of primitive integers and a byte array.
                std::ptr::read_unaligned(bytes.as_ptr().add(offset).cast::<WindowsBulkDirHeader>())
            };
            let name_bytes = header.file_name_length as usize;
            let name_start = header_end;
            let name_end = name_start
                .checked_add(name_bytes)
                .ok_or_else(|| io::Error::other("Windows bulk filename overflow"))?;
            if name_end > bytes.len() || !name_bytes.is_multiple_of(2) {
                return Err(io::Error::other("invalid Windows bulk filename length"));
            }
            let u16_count = name_bytes / 2;
            let mut wide_name = Vec::with_capacity(u16_count);
            let (chunks, _) = bytes[name_start..name_end].as_chunks::<2>();
            for &chunk in chunks {
                wide_name.push(u16::from_le_bytes(chunk));
            }
            let is_dot = wide_name.as_slice() == [b'.' as u16]
                || wide_name.as_slice() == [b'.' as u16, b'.' as u16];
            if !is_dot && !wide_name.is_empty() {
                on_entry(ParsedWindowsBulkEntry {
                    wide_name,
                    creation_time: header.creation_time,
                    last_access_time: header.last_access_time,
                    last_write_time: header.last_write_time,
                    end_of_file: header.end_of_file,
                    allocation_size: header.allocation_size,
                    file_attributes: header.file_attributes,
                    file_id: header.file_id,
                })?;
            }
            if header.next_entry_offset == 0 {
                break;
            }
            let next_offset = offset
                .checked_add(header.next_entry_offset as usize)
                .ok_or_else(|| io::Error::other("Windows bulk next offset overflow"))?;
            if next_offset < name_end || next_offset >= bytes.len() {
                return Err(io::Error::other("invalid Windows bulk next entry offset"));
            }
            offset = next_offset;
        }
        Ok(())
    }

    pub(crate) fn filetime_to_unix_epoch(filetime: i64) -> i64 {
        ((filetime / WINDOWS_TICKS_PER_SEC) - WINDOWS_TO_UNIX_EPOCH_SECS).max(0)
    }
}

#[cfg(windows)]
mod directory_reader {
    use super::windows_bulk_format::{
        filetime_to_unix_epoch, parse_windows_bulk_records, WindowsBulkDirHeader,
        FILE_ATTRIBUTE_DIRECTORY_FLAG, FILE_ATTRIBUTE_REPARSE_POINT_FLAG,
    };
    use super::*;
    use crate::scan::authority::encode_windows_wide_path;
    use std::cell::RefCell;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt as _;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FileIdExtdDirectoryInfo, FileIdInfo, GetFileInformationByHandleEx,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_ID_EXTD_DIR_INFO, FILE_ID_INFO, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };

    const _: () = {
        assert!(
            std::mem::size_of::<WindowsBulkDirHeader>()
                == std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, FileName)
        );
        assert!(
            std::mem::offset_of!(WindowsBulkDirHeader, next_entry_offset)
                == std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, NextEntryOffset)
        );
        assert!(
            std::mem::offset_of!(WindowsBulkDirHeader, creation_time)
                == std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, CreationTime)
        );
        assert!(
            std::mem::offset_of!(WindowsBulkDirHeader, last_access_time)
                == std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, LastAccessTime)
        );
        assert!(
            std::mem::offset_of!(WindowsBulkDirHeader, last_write_time)
                == std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, LastWriteTime)
        );
        assert!(
            std::mem::offset_of!(WindowsBulkDirHeader, end_of_file)
                == std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, EndOfFile)
        );
        assert!(
            std::mem::offset_of!(WindowsBulkDirHeader, allocation_size)
                == std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, AllocationSize)
        );
        assert!(
            std::mem::offset_of!(WindowsBulkDirHeader, file_attributes)
                == std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, FileAttributes)
        );
        assert!(
            std::mem::offset_of!(WindowsBulkDirHeader, file_name_length)
                == std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, FileNameLength)
        );
        assert!(
            std::mem::offset_of!(WindowsBulkDirHeader, file_id)
                == std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, FileId)
        );
        assert!(FILE_ATTRIBUTE_DIRECTORY_FLAG == FILE_ATTRIBUTE_DIRECTORY);
        assert!(FILE_ATTRIBUTE_REPARSE_POINT_FLAG == FILE_ATTRIBUTE_REPARSE_POINT);
    };

    const BULK_BUFFER_WORDS: usize = (64 * 1024) / std::mem::size_of::<u64>();
    const ERROR_NO_MORE_FILES: i32 = 18;

    thread_local! {
        static WINDOWS_BULK_SCRATCH: RefCell<Vec<u64>> =
            RefCell::new(vec![0_u64; BULK_BUFFER_WORDS]);
    }

    pub(crate) struct DirectoryReader {
        parent: PathBuf,
        mode: ReaderMode,
    }

    enum ReaderMode {
        Bulk(BulkReader),
        Standard {
            entries: Option<Box<fs::ReadDir>>,
            buffered: VecDeque<DirectoryObservation>,
        },
    }

    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        #[allow(unsafe_code)]
        fn drop(&mut self) {
            if self.0 != INVALID_HANDLE_VALUE && !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    struct BulkReader {
        handle: Option<OwnedHandle>,
        volume_serial: u64,
        buffered: VecDeque<DirectoryObservation>,
        returned_any: bool,
        finished: bool,
    }

    impl DirectoryReader {
        pub(crate) fn open(path: &Path) -> io::Result<Self> {
            match BulkReader::open(path) {
                Ok(mut bulk) => {
                    let parent = path.to_path_buf();
                    match bulk.refill(&parent) {
                        Ok(()) => Ok(Self {
                            parent,
                            mode: ReaderMode::Bulk(bulk),
                        }),
                        Err(_) if !bulk.returned_any => Self::open_standard(parent),
                        Err(error) => {
                            bulk.handle = None;
                            bulk.finished = true;
                            bulk.buffered.push_back(DirectoryObservation::Error {
                                path: parent.join("<unreadable>"),
                                error,
                            });
                            Ok(Self {
                                parent,
                                mode: ReaderMode::Bulk(bulk),
                            })
                        }
                    }
                }
                Err(_) => Self::open_standard(path.to_path_buf()),
            }
        }

        fn open_standard(parent: PathBuf) -> io::Result<Self> {
            let mode = entries_from_path(&parent)?;
            let mut reader = Self { parent, mode };
            reader.refill_standard();
            Ok(reader)
        }

        pub(crate) fn next(&mut self) -> Option<DirectoryObservation> {
            match &mut self.mode {
                ReaderMode::Standard { .. } => {
                    self.refill_standard_if_empty();
                    match &mut self.mode {
                        ReaderMode::Standard { buffered, .. } => buffered.pop_front(),
                        ReaderMode::Bulk(_) => unreachable!(),
                    }
                }
                ReaderMode::Bulk(reader) => {
                    if let Some(obs) = reader.buffered.pop_front() {
                        return Some(obs);
                    }
                    if reader.finished {
                        return None;
                    }
                    match reader.refill(&self.parent) {
                        Ok(()) => reader.buffered.pop_front(),
                        Err(error) => {
                            reader.handle = None;
                            reader.finished = true;
                            Some(DirectoryObservation::Error {
                                path: self.parent.join("<unreadable>"),
                                error,
                            })
                        }
                    }
                }
            }
        }

        fn refill_standard_if_empty(&mut self) {
            if matches!(&self.mode, ReaderMode::Standard { buffered, .. } if buffered.is_empty()) {
                self.refill_standard();
            }
        }

        fn refill_standard(&mut self) {
            let ReaderMode::Standard { entries, buffered } = &mut self.mode else {
                return;
            };
            let Some(read_dir) = entries.as_deref_mut() else {
                return;
            };
            while buffered.len() < MAX_BUFFERED_DIRECTORY_ENTRIES {
                match read_dir.next() {
                    Some(Ok(entry)) => {
                        let path = entry.path();
                        match fs::symlink_metadata(&path) {
                            Ok(metadata) => buffered.push_back(DirectoryObservation::Entry(
                                file_info_from_owned_meta(path, &metadata),
                            )),
                            Err(error) => {
                                buffered.push_back(DirectoryObservation::Error { path, error });
                            }
                        }
                    }
                    Some(Err(error)) => buffered.push_back(DirectoryObservation::Error {
                        path: self.parent.join("<unreadable>"),
                        error,
                    }),
                    None => {
                        *entries = None;
                        break;
                    }
                }
            }
        }
    }

    fn entries_from_path(path: &Path) -> io::Result<ReaderMode> {
        Ok(ReaderMode::Standard {
            entries: Some(Box::new(fs::read_dir(path)?)),
            buffered: VecDeque::new(),
        })
    }

    impl BulkReader {
        #[allow(unsafe_code)]
        fn open(path: &Path) -> io::Result<Self> {
            let wide = encode_windows_wide_path(path);
            let raw = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS,
                    std::ptr::null_mut(),
                )
            };
            if raw == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let handle = OwnedHandle(raw);
            let mut id_info = FILE_ID_INFO::default();
            let ok = unsafe {
                GetFileInformationByHandleEx(
                    handle.0,
                    FileIdInfo,
                    (&mut id_info as *mut FILE_ID_INFO).cast(),
                    std::mem::size_of::<FILE_ID_INFO>() as u32,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                handle: Some(handle),
                volume_serial: id_info.VolumeSerialNumber,
                buffered: VecDeque::new(),
                returned_any: false,
                finished: false,
            })
        }

        #[allow(unsafe_code)]
        fn refill(&mut self, parent: &Path) -> io::Result<()> {
            while !self.finished && self.buffered.len() < MAX_BUFFERED_DIRECTORY_ENTRIES {
                let Some(handle) = self.handle.as_ref() else {
                    self.finished = true;
                    break;
                };
                let status = WINDOWS_BULK_SCRATCH.with(|cell| {
                    let mut scratch = cell.borrow_mut();
                    let byte_len = scratch.len() * std::mem::size_of::<u64>();
                    let ok = unsafe {
                        GetFileInformationByHandleEx(
                            handle.0,
                            FileIdExtdDirectoryInfo,
                            scratch.as_mut_ptr().cast(),
                            byte_len as u32,
                        )
                    };
                    if ok == 0 {
                        let error = io::Error::last_os_error();
                        if error.raw_os_error() == Some(ERROR_NO_MORE_FILES) {
                            return Ok(false);
                        }
                        return Err(error);
                    }
                    let bytes: &[u8] = unsafe {
                        std::slice::from_raw_parts(scratch.as_ptr().cast::<u8>(), byte_len)
                    };
                    parse_windows_bulk_buffer(
                        parent,
                        self.volume_serial,
                        bytes,
                        &mut self.buffered,
                    )?;
                    Ok(true)
                })?;
                if !status {
                    self.handle = None;
                    self.finished = true;
                    break;
                }
                self.returned_any = true;
            }
            Ok(())
        }
    }

    fn parse_windows_bulk_buffer(
        parent: &Path,
        volume_serial: u64,
        bytes: &[u8],
        out: &mut VecDeque<DirectoryObservation>,
    ) -> io::Result<()> {
        parse_windows_bulk_records(bytes, |entry| {
            let path = parent.join(OsString::from_wide(&entry.wide_name));
            if entry.is_reparse_point() || entry.is_directory() {
                // Fall back to symlink_metadata for reparse points and
                // directories. On NTFS, parent directory index entries
                // ($FILE_NAME) do not update LastWriteTime when children are
                // written inside a subdirectory, whereas authority.rs reads
                // $STANDARD_INFORMATION via symlink_metadata. Reading
                // directories directly preserves exact deletion authority
                // parity while keeping regular files on the bulk path.
                match read_file_info(&path) {
                    Ok(info) => out.push_back(DirectoryObservation::Entry(info)),
                    Err(error) => out.push_back(DirectoryObservation::Error { path, error }),
                }
                return Ok(());
            }
            let logical_bytes = u64::try_from(entry.end_of_file).unwrap_or(0);
            let allocated_bytes = Some(u64::try_from(entry.allocation_size).unwrap_or(0));
            let modified_epoch = filetime_to_unix_epoch(entry.last_write_time);
            let accessed_epoch = Some(filetime_to_unix_epoch(entry.last_access_time));
            out.push_back(DirectoryObservation::Entry(FileInfo {
                path,
                logical_bytes,
                allocated_bytes,
                modified_epoch,
                accessed_epoch,
                is_symlink: false,
                is_dir: false,
                hardlink_count: None,
                object_identity: None,
                metadata_identity: MetadataIdentity {
                    kind: MetadataKind::File,
                    metadata_bytes: logical_bytes,
                    modified: (entry.last_write_time, 0),
                    changed_or_created: (entry.creation_time, i64::from(entry.file_attributes)),
                    object: Some(ObjectIdentity::Windows {
                        volume_serial,
                        file_id: entry.file_id,
                    }),
                },
            }));
            Ok(())
        })
    }
}

#[cfg(target_os = "macos")]
mod directory_reader {
    use super::*;
    use std::cell::RefCell;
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

    // One reusable 64 KiB scratch buffer per worker thread avoids allocating
    // and zeroing 64 KiB on every opened directory.
    thread_local! {
        static MACOS_BULK_SCRATCH: RefCell<Vec<u8>> =
            RefCell::new(vec![0_u8; BULK_BUFFER_BYTES]);
    }

    pub(crate) struct DirectoryReader {
        parent: PathBuf,
        mode: ReaderMode,
    }

    enum ReaderMode {
        Bulk(BulkReader),
        Standard {
            entries: Option<Box<fs::ReadDir>>,
            buffered: VecDeque<DirectoryObservation>,
        },
    }

    struct BulkReader {
        directory: Option<File>,
        attributes: libc::attrlist,
        buffered: VecDeque<DirectoryObservation>,
        returned_any: bool,
        finished: bool,
    }

    impl DirectoryReader {
        pub(crate) fn open(path: &Path) -> io::Result<Self> {
            let parent = path.to_path_buf();
            let mut bulk = BulkReader::open(path)?;
            match bulk.refill(&parent) {
                Ok(()) => Ok(Self {
                    parent,
                    mode: ReaderMode::Bulk(bulk),
                }),
                Err(error) if !bulk.returned_any => {
                    // Network and synthetic filesystems may not support
                    // bulk attributes. Restart with the exact standard
                    // no-follow path before exposing any entry.
                    match fs::read_dir(&parent) {
                        Ok(entries) => {
                            let mut reader = Self {
                                parent,
                                mode: ReaderMode::Standard {
                                    entries: Some(Box::new(entries)),
                                    buffered: VecDeque::new(),
                                },
                            };
                            reader.refill_standard();
                            Ok(reader)
                        }
                        Err(fallback_error) => {
                            bulk.directory = None;
                            bulk.finished = true;
                            bulk.buffered.push_back(DirectoryObservation::Error {
                                path: parent.join("<unreadable>"),
                                error: io::Error::new(
                                    fallback_error.kind(),
                                    format!(
                                        "bulk listing failed ({error}); standard listing failed ({fallback_error})"
                                    ),
                                ),
                            });
                            Ok(Self {
                                parent,
                                mode: ReaderMode::Bulk(bulk),
                            })
                        }
                    }
                }
                Err(error) => {
                    bulk.directory = None;
                    bulk.finished = true;
                    bulk.buffered.push_back(DirectoryObservation::Error {
                        path: parent.join("<unreadable>"),
                        error,
                    });
                    Ok(Self {
                        parent,
                        mode: ReaderMode::Bulk(bulk),
                    })
                }
            }
        }

        pub(crate) fn next(&mut self) -> Option<DirectoryObservation> {
            match &mut self.mode {
                ReaderMode::Standard { .. } => {
                    if matches!(&self.mode, ReaderMode::Standard { buffered, .. } if buffered.is_empty())
                    {
                        self.refill_standard();
                    }
                    match &mut self.mode {
                        ReaderMode::Standard { buffered, .. } => buffered.pop_front(),
                        ReaderMode::Bulk(_) => unreachable!(),
                    }
                }
                ReaderMode::Bulk(reader) => {
                    if let Some(obs) = reader.buffered.pop_front() {
                        return Some(obs);
                    }
                    if reader.finished {
                        return None;
                    }
                    match reader.refill(&self.parent) {
                        Ok(()) => reader.buffered.pop_front(),
                        Err(error) => {
                            reader.directory = None;
                            reader.finished = true;
                            Some(DirectoryObservation::Error {
                                path: self.parent.join("<unreadable>"),
                                error,
                            })
                        }
                    }
                }
            }
        }

        fn refill_standard(&mut self) {
            let ReaderMode::Standard { entries, buffered } = &mut self.mode else {
                return;
            };
            let Some(read_dir) = entries.as_deref_mut() else {
                return;
            };
            while buffered.len() < MAX_BUFFERED_DIRECTORY_ENTRIES {
                match read_dir.next() {
                    Some(Ok(entry)) => {
                        let path = entry.path();
                        match entry.metadata() {
                            Ok(metadata) => buffered.push_back(DirectoryObservation::Entry(
                                file_info_from_owned_meta(path, &metadata),
                            )),
                            Err(error) => {
                                buffered.push_back(DirectoryObservation::Error { path, error });
                            }
                        }
                    }
                    Some(Err(error)) => buffered.push_back(DirectoryObservation::Error {
                        path: self.parent.join("<unreadable>"),
                        error,
                    }),
                    None => {
                        *entries = None;
                        break;
                    }
                }
            }
        }
    }

    impl BulkReader {
        #[allow(unsafe_code)]
        fn open(path: &Path) -> io::Result<Self> {
            let directory = File::open(path)?;
            Ok(Self {
                directory: Some(directory),
                attributes: libc::attrlist {
                    bitmapcount: libc::ATTR_BIT_MAP_COUNT,
                    reserved: 0,
                    commonattr: libc::ATTR_CMN_RETURNED_ATTRS | ATTR_CMN_ERROR | REQUESTED_COMMON,
                    volattr: 0,
                    dirattr: REQUESTED_DIRECTORY,
                    fileattr: REQUIRED_FILE,
                    forkattr: 0,
                },
                buffered: VecDeque::new(),
                returned_any: false,
                finished: false,
            })
        }

        #[allow(unsafe_code)]
        fn refill(&mut self, parent: &Path) -> io::Result<()> {
            while !self.finished && self.buffered.len() < MAX_BUFFERED_DIRECTORY_ENTRIES {
                let Some(directory) = self.directory.as_ref() else {
                    self.finished = true;
                    break;
                };
                let fd = directory.as_raw_fd();
                let attributes = &mut self.attributes;
                let buffered = &mut self.buffered;
                let count = MACOS_BULK_SCRATCH.with(|cell| {
                    let mut buffer = cell.borrow_mut();
                    let count = unsafe {
                        // SAFETY: the directory fd and both writable buffers stay
                        // alive for the call. attrlist is fully initialized, and
                        // the kernel receives the exact Vec length as its bound.
                        // Pass options = 0 so omitted attributes are not padded
                        // into the record buffer and stay aligned with returned_attrs.
                        libc::getattrlistbulk(
                            fd,
                            (attributes as *mut libc::attrlist).cast(),
                            buffer.as_mut_ptr().cast(),
                            buffer.len(),
                            0,
                        )
                    };
                    if count < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if count == 0 {
                        return Ok(0_usize);
                    }
                    let count = usize::try_from(count)
                        .map_err(|_| io::Error::other("negative bulk entry count"))?;
                    let mut offset = 0_usize;
                    for _ in 0..count {
                        let (record, next_offset) = record_at(&buffer, offset)?;
                        offset = next_offset;
                        buffered.push_back(parse_record(parent, record)?);
                    }
                    Ok(count)
                })?;
                if count == 0 {
                    // Close the directory fd immediately once EOF is reached so
                    // deep DFS stacks never hold open directory descriptors.
                    self.directory = None;
                    self.finished = true;
                    break;
                }
                self.returned_any = true;
            }
            Ok(())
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

    #[allow(unsafe_code)]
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

#[cfg(test)]
mod windows_bulk_format_tests {
    use super::windows_bulk_format::{
        filetime_to_unix_epoch, parse_windows_bulk_records, ParsedWindowsBulkEntry,
        WindowsBulkDirHeader, FILE_ATTRIBUTE_DIRECTORY_FLAG, FILE_ATTRIBUTE_REPARSE_POINT_FLAG,
        WINDOWS_TICKS_PER_SEC, WINDOWS_TO_UNIX_EPOCH_SECS,
    };

    fn append_entry(
        buf: &mut Vec<u8>,
        name: &str,
        file_attributes: u32,
        end_of_file: i64,
        allocation_size: i64,
        file_id: [u8; 16],
        is_last: bool,
    ) {
        let wide: Vec<u16> = name.encode_utf16().collect();
        let name_bytes = wide.len() * 2;
        let record_len = std::mem::size_of::<WindowsBulkDirHeader>() + name_bytes;
        let aligned_len = if is_last {
            // Win32 does not require trailing 8-byte alignment padding on the
            // final record in the buffer.
            record_len
        } else {
            (record_len + 7) & !7
        };
        let header = WindowsBulkDirHeader {
            next_entry_offset: if is_last { 0 } else { aligned_len as u32 },
            file_index: 0,
            creation_time: (WINDOWS_TO_UNIX_EPOCH_SECS + 1_700_000_000) * WINDOWS_TICKS_PER_SEC,
            last_access_time: (WINDOWS_TO_UNIX_EPOCH_SECS + 1_700_000_100) * WINDOWS_TICKS_PER_SEC,
            last_write_time: (WINDOWS_TO_UNIX_EPOCH_SECS + 1_700_000_200) * WINDOWS_TICKS_PER_SEC,
            change_time: (WINDOWS_TO_UNIX_EPOCH_SECS + 1_700_000_200) * WINDOWS_TICKS_PER_SEC,
            end_of_file,
            allocation_size,
            file_attributes,
            file_name_length: name_bytes as u32,
            ea_size: 0,
            reparse_point_tag: 0,
            file_id,
        };
        #[allow(unsafe_code)]
        let header_bytes: [u8; 88] = unsafe { std::mem::transmute(header) };
        buf.extend_from_slice(&header_bytes);
        for unit in wide {
            buf.extend_from_slice(&unit.to_le_bytes());
        }
        buf.resize(buf.len() + (aligned_len - record_len), 0);
    }

    #[test]
    fn parses_short_final_entry_packed_flush_against_buffer_end_without_overread() {
        // 1-, 2-, and 3-char UTF-16 names produce 90-, 92-, and 94-byte final
        // records — strictly smaller than sizeof(FILE_ID_EXTD_DIR_INFO) == 96.
        for name in ["a", "ab", "abc"] {
            let mut buf = Vec::new();
            append_entry(&mut buf, name, 0x20, 42, 4096, [9_u8; 16], true);
            assert!(buf.len() < 96, "buffer must stay below 96 bytes for {name}");

            let mut parsed: Vec<ParsedWindowsBulkEntry> = Vec::new();
            parse_windows_bulk_records(&buf, |entry| {
                parsed.push(entry);
                Ok(())
            })
            .expect("flush short final entry should parse without overread");

            assert_eq!(parsed.len(), 1);
            assert_eq!(parsed[0].wide_name, name.encode_utf16().collect::<Vec<_>>());
            assert_eq!(parsed[0].end_of_file, 42);
            assert_eq!(parsed[0].allocation_size, 4096);
            assert_eq!(parsed[0].file_id, [9_u8; 16]);
            assert!(!parsed[0].is_directory());
            assert!(!parsed[0].is_reparse_point());
        }
    }

    #[test]
    fn parses_chained_entries_skips_dots_and_flags_dirs_and_reparse_points() {
        let mut buf = Vec::new();
        append_entry(
            &mut buf,
            ".",
            FILE_ATTRIBUTE_DIRECTORY_FLAG,
            0,
            0,
            [1; 16],
            false,
        );
        append_entry(
            &mut buf,
            "..",
            FILE_ATTRIBUTE_DIRECTORY_FLAG,
            0,
            0,
            [2; 16],
            false,
        );
        append_entry(
            &mut buf,
            "cache",
            FILE_ATTRIBUTE_DIRECTORY_FLAG,
            0,
            0,
            [3; 16],
            false,
        );
        append_entry(
            &mut buf,
            "junction",
            FILE_ATTRIBUTE_DIRECTORY_FLAG | FILE_ATTRIBUTE_REPARSE_POINT_FLAG,
            0,
            0,
            [4; 16],
            false,
        );
        append_entry(&mut buf, "x", 0x20, 128, 4096, [5; 16], true);

        let mut parsed = Vec::new();
        parse_windows_bulk_records(&buf, |entry| {
            parsed.push(entry);
            Ok(())
        })
        .expect("chained entries should parse");

        assert_eq!(parsed.len(), 3);
        assert_eq!(
            parsed[0].wide_name,
            "cache".encode_utf16().collect::<Vec<_>>()
        );
        assert!(parsed[0].is_directory());
        assert!(!parsed[0].is_reparse_point());

        assert_eq!(
            parsed[1].wide_name,
            "junction".encode_utf16().collect::<Vec<_>>()
        );
        assert!(parsed[1].is_directory());
        assert!(parsed[1].is_reparse_point());

        assert_eq!(parsed[2].wide_name, "x".encode_utf16().collect::<Vec<_>>());
        assert_eq!(parsed[2].end_of_file, 128);
        assert_eq!(
            filetime_to_unix_epoch(parsed[2].last_write_time),
            1_700_000_200
        );
        assert_eq!(filetime_to_unix_epoch(0), 0);
    }

    #[test]
    fn rejects_truncated_headers_odd_filename_lengths_and_bad_next_offsets() {
        assert!(parse_windows_bulk_records(&[0_u8; 87], |_| Ok(())).is_err());

        // Odd FileNameLength (3 bytes) must be rejected.
        let mut bad_name = vec![0_u8; 92];
        bad_name[60..64].copy_from_slice(&3_u32.to_le_bytes());
        assert!(parse_windows_bulk_records(&bad_name, |_| Ok(())).is_err());

        // Overlapping / backward-like NextEntryOffset smaller than record end.
        let mut bad_next = Vec::new();
        append_entry(&mut bad_next, "alpha", 0x20, 1, 1, [0; 16], false);
        append_entry(&mut bad_next, "beta", 0x20, 1, 1, [0; 16], true);
        bad_next[0..4].copy_from_slice(&16_u32.to_le_bytes());
        assert!(parse_windows_bulk_records(&bad_next, |_| Ok(())).is_err());

        // NextEntryOffset pointing past buffer end.
        let mut oob_next = Vec::new();
        append_entry(&mut oob_next, "alpha", 0x20, 1, 1, [0; 16], true);
        oob_next[0..4].copy_from_slice(&4096_u32.to_le_bytes());
        assert!(parse_windows_bulk_records(&oob_next, |_| Ok(())).is_err());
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
