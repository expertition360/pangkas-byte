//! OS adapters for deletion, ownership checks, and exact receipt restore.

use super::ports::{
    FileDeleter, MutationFailure, OwnerProbe, RestoreRecovery, TrashPort, TrashPreparation,
    TrashReceipt, TrashRecovery,
};
use crate::scan::authority::{metadata_identity_from_metadata, AuthorizedItem};
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

#[derive(Default)]
pub struct OsFileDeleter {
    #[cfg(not(target_os = "macos"))]
    known_trash_ids: Option<HashSet<std::ffi::OsString>>,
}

impl FileDeleter for OsFileDeleter {
    fn prepare_trash(&mut self, item: &AuthorizedItem) -> Result<TrashPreparation, String> {
        current_metadata(item).map_err(|failure| failure.reason)?;
        #[cfg(target_os = "macos")]
        {
            prepare_native_trash(&item.path)
        }
        #[cfg(not(target_os = "macos"))]
        {
            prepare_native_trash(item)
        }
    }

    fn trash(
        &mut self,
        item: &AuthorizedItem,
        preparation: &TrashPreparation,
    ) -> Result<TrashReceipt, MutationFailure> {
        #[cfg(not(target_os = "macos"))]
        {
            trash_native_checked(item, preparation, &mut self.known_trash_ids)
        }
        #[cfg(target_os = "macos")]
        {
            current_metadata(item)?;
            trash_native(&item.path, preparation)
        }
    }

    fn permanent(&mut self, item: &AuthorizedItem) -> Result<(), MutationFailure> {
        permanent_delete_same_device(item)
    }
}

#[cfg(unix)]
fn permanent_delete_same_device(item: &AuthorizedItem) -> Result<(), MutationFailure> {
    unix_permanent::delete_item(item)
}

#[cfg(windows)]
fn permanent_delete_same_device(item: &AuthorizedItem) -> Result<(), MutationFailure> {
    windows_permanent::delete_item(item)
}

#[cfg(not(any(unix, windows)))]
fn permanent_delete_same_device(item: &AuthorizedItem) -> Result<(), MutationFailure> {
    let metadata = current_metadata(item)?;
    let result = if metadata.is_dir() && !metadata.file_type().is_symlink() {
        fs::remove_dir_all(&item.path)
    } else {
        fs::remove_file(&item.path)
    };
    result.map_err(|error| MutationFailure::indeterminate(error.to_string()))
}

#[cfg(unix)]
mod unix_permanent {
    use super::*;
    use crate::scan::authority::ObjectIdentity;
    use std::ffi::{CStr, CString, OsStr};
    use std::io;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::io::RawFd;

    struct OwnedFd(RawFd);

    impl Drop for OwnedFd {
        #[allow(unsafe_code)]
        fn drop(&mut self) {
            if self.0 >= 0 {
                // SAFETY: `OwnedFd` exclusively owns this open file descriptor.
                unsafe {
                    libc::close(self.0);
                }
            }
        }
    }

    struct OwnedDir(*mut libc::DIR);

    impl Drop for OwnedDir {
        #[allow(unsafe_code)]
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `OwnedDir` exclusively owns this `DIR*` stream.
                unsafe {
                    libc::closedir(self.0);
                }
            }
        }
    }

    #[allow(clippy::unnecessary_cast)]
    fn stat_dev_ino(stat: &libc::stat) -> (u64, u64) {
        (stat.st_dev as u64, stat.st_ino as u64)
    }

    #[allow(clippy::unnecessary_cast)]
    fn stat_is_dir(stat: &libc::stat) -> bool {
        (stat.st_mode as u32 & libc::S_IFMT as u32) == libc::S_IFDIR as u32
    }

    fn os_str_to_cstring(value: &OsStr) -> Result<CString, String> {
        CString::new(value.as_bytes()).map_err(|_| "path component contains NUL byte".to_owned())
    }

    #[allow(unsafe_code)]
    fn clear_errno() {
        #[cfg(target_os = "macos")]
        unsafe {
            *libc::__error() = 0;
        }
        #[cfg(target_os = "linux")]
        unsafe {
            *libc::__errno_location() = 0;
        }
    }

    #[allow(unsafe_code)]
    fn fstat_fd(fd: RawFd) -> io::Result<libc::stat> {
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `stat` is a valid writable `libc::stat` out-parameter.
        if unsafe { libc::fstat(fd, &mut stat) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(stat)
    }

    #[allow(unsafe_code)]
    fn fstatat_nofollow(dir_fd: RawFd, name: &CStr) -> io::Result<libc::stat> {
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `name` is a valid NUL-terminated string and `stat` is writable.
        if unsafe { libc::fstatat(dir_fd, name.as_ptr(), &mut stat, libc::AT_SYMLINK_NOFOLLOW) }
            != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(stat)
    }

    #[allow(unsafe_code)]
    fn open_dir_nofollow(parent_fd: RawFd, name: &CStr) -> io::Result<OwnedFd> {
        // SAFETY: `name` is NUL-terminated; `O_NOFOLLOW | O_DIRECTORY` ensures
        // symlinks are never traversed and only a real directory is opened.
        let fd = unsafe {
            libc::openat(
                parent_fd,
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedFd(fd))
    }

    #[allow(unsafe_code)]
    fn list_dir_entries(dir_fd: RawFd) -> io::Result<Vec<CString>> {
        // Duplicate `dir_fd` so `closedir` closes only the duplicate and leaves
        // `dir_fd` open for subsequent `fstatat`/`openat`/`unlinkat` calls.
        let dup_fd = unsafe { libc::dup(dir_fd) };
        if dup_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `dup_fd` is a fresh open directory fd owned exclusively here.
        let dir_ptr = unsafe { libc::fdopendir(dup_fd) };
        if dir_ptr.is_null() {
            let err = io::Error::last_os_error();
            unsafe {
                libc::close(dup_fd);
            }
            return Err(err);
        }
        let dir = OwnedDir(dir_ptr);
        // SAFETY: `dir.0` is a valid open `DIR*`; rewind so repeated passes start cleanly.
        unsafe {
            libc::rewinddir(dir.0);
        }
        let mut names = Vec::new();
        loop {
            clear_errno();
            // SAFETY: `dir.0` is privately owned by this thread and open until `dir` drops.
            let entry = unsafe { libc::readdir(dir.0) };
            if entry.is_null() {
                let err = io::Error::last_os_error();
                if err.raw_os_error().unwrap_or(0) != 0 {
                    return Err(err);
                }
                break;
            }
            // SAFETY: `d_name` is NUL-terminated inside the valid `dirent` returned by `readdir`.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            let bytes = name.to_bytes();
            if bytes == b"." || bytes == b".." {
                continue;
            }
            names.push(name.to_owned());
        }
        Ok(names)
    }

    #[allow(unsafe_code)]
    fn drain_directory_same_device(
        root_fd: OwnedFd,
        expected_dev: u64,
    ) -> Result<(), MutationFailure> {
        struct Frame {
            fd: OwnedFd,
            name_in_parent: Option<CString>,
            pending_subdirs: Vec<CString>,
            scanned: bool,
        }

        let mut stack = vec![Frame {
            fd: root_fd,
            name_in_parent: None,
            pending_subdirs: Vec::new(),
            scanned: false,
        }];

        while let Some(top) = stack.last_mut() {
            if !top.scanned {
                let entries = list_dir_entries(top.fd.0)
                    .map_err(|error| MutationFailure::indeterminate(error.to_string()))?;
                let mut non_dirs = Vec::new();
                let mut subdirs = Vec::new();
                for name in entries {
                    let child_stat = match fstatat_nofollow(top.fd.0, &name) {
                        Ok(stat) => stat,
                        Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                        Err(error) => {
                            return Err(MutationFailure::indeterminate(error.to_string()));
                        }
                    };
                    let (child_dev, _) = stat_dev_ino(&child_stat);
                    if child_dev != expected_dev {
                        return Err(MutationFailure::indeterminate(format!(
                            "refusing to delete across a filesystem mount boundary at {:?}",
                            name.to_string_lossy()
                        )));
                    }
                    if stat_is_dir(&child_stat) {
                        subdirs.push(name);
                    } else {
                        non_dirs.push(name);
                    }
                }
                for name in non_dirs {
                    // SAFETY: `top.fd.0` is an open directory fd and `name` is NUL-terminated.
                    let rc = unsafe { libc::unlinkat(top.fd.0, name.as_ptr(), 0) };
                    if rc != 0 {
                        let err = io::Error::last_os_error();
                        if err.kind() != io::ErrorKind::NotFound {
                            return Err(MutationFailure::indeterminate(err.to_string()));
                        }
                    }
                }
                top.pending_subdirs = subdirs;
                top.scanned = true;
            }

            if let Some(subdir_name) = top.pending_subdirs.pop() {
                let child_fd = match open_dir_nofollow(top.fd.0, &subdir_name) {
                    Ok(fd) => fd,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(MutationFailure::indeterminate(error.to_string())),
                };
                let child_stat = fstat_fd(child_fd.0)
                    .map_err(|error| MutationFailure::indeterminate(error.to_string()))?;
                let (child_dev, _) = stat_dev_ino(&child_stat);
                if child_dev != expected_dev {
                    return Err(MutationFailure::indeterminate(format!(
                        "refusing to delete across a filesystem mount boundary at {:?}",
                        subdir_name.to_string_lossy()
                    )));
                }
                stack.push(Frame {
                    fd: child_fd,
                    name_in_parent: Some(subdir_name),
                    pending_subdirs: Vec::new(),
                    scanned: false,
                });
                continue;
            }

            let finished = stack.pop().expect("non-empty delete stack");
            drop(finished.fd);
            if let Some(dir_name) = finished.name_in_parent {
                let parent_fd = stack
                    .last()
                    .expect("non-root frame always has a parent")
                    .fd
                    .0;
                // SAFETY: `parent_fd` is an open directory fd and `dir_name` is NUL-terminated.
                let rc =
                    unsafe { libc::unlinkat(parent_fd, dir_name.as_ptr(), libc::AT_REMOVEDIR) };
                if rc != 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() != io::ErrorKind::NotFound {
                        return Err(MutationFailure::indeterminate(err.to_string()));
                    }
                }
            }
        }
        Ok(())
    }

    #[allow(unsafe_code)]
    pub(super) fn delete_item(item: &AuthorizedItem) -> Result<(), MutationFailure> {
        let Some(ObjectIdentity::Unix {
            device: expected_dev,
            inode: expected_ino,
        }) = item.identity.object
        else {
            return Err(MutationFailure::unchanged(format!(
                "missing Unix object identity for {:?}",
                item.path
            )));
        };
        // Full timestamp/size/object identity check before opening handles.
        current_metadata(item)?;

        let (Some(parent_path), Some(file_name)) = (item.path.parent(), item.path.file_name())
        else {
            return Err(MutationFailure::unchanged(format!(
                "cannot permanently delete filesystem root {:?}",
                item.path
            )));
        };
        let parent_cstr =
            os_str_to_cstring(parent_path.as_os_str()).map_err(MutationFailure::unchanged)?;
        let name_cstr = os_str_to_cstring(file_name).map_err(MutationFailure::unchanged)?;

        // SAFETY: `parent_cstr` is a valid NUL-terminated directory path.
        let parent_raw = unsafe {
            libc::open(
                parent_cstr.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if parent_raw < 0 {
            return Err(MutationFailure::unchanged(format!(
                "cannot open parent directory of {:?}: {}",
                item.path,
                io::Error::last_os_error()
            )));
        }
        let parent_fd = OwnedFd(parent_raw);
        let entry_stat = fstatat_nofollow(parent_fd.0, &name_cstr).map_err(|error| {
            MutationFailure::unchanged(format!(
                "cannot revalidate {:?} relative to parent handle: {error}",
                item.path
            ))
        })?;
        if stat_dev_ino(&entry_stat) != (expected_dev, expected_ino) {
            return Err(MutationFailure::unchanged(format!(
                "item identity changed at the OS mutation seam: {:?}",
                item.path
            )));
        }

        if stat_is_dir(&entry_stat) {
            let root_fd = open_dir_nofollow(parent_fd.0, &name_cstr).map_err(|error| {
                MutationFailure::unchanged(format!(
                    "cannot open directory {:?} without following symlinks: {error}",
                    item.path
                ))
            })?;
            let opened_stat = fstat_fd(root_fd.0).map_err(|error| {
                MutationFailure::unchanged(format!(
                    "cannot inspect opened directory {:?}: {error}",
                    item.path
                ))
            })?;
            if stat_dev_ino(&opened_stat) != (expected_dev, expected_ino) {
                return Err(MutationFailure::unchanged(format!(
                    "directory was swapped before permanent deletion: {:?}",
                    item.path
                )));
            }
            drain_directory_same_device(root_fd, expected_dev)?;
            // SAFETY: `parent_fd.0` is an open directory fd and `name_cstr` is NUL-terminated.
            let rc = unsafe { libc::unlinkat(parent_fd.0, name_cstr.as_ptr(), libc::AT_REMOVEDIR) };
            if rc != 0 {
                return Err(MutationFailure::indeterminate(
                    io::Error::last_os_error().to_string(),
                ));
            }
            Ok(())
        } else {
            // SAFETY: `parent_fd.0` is an open directory fd and `name_cstr` is NUL-terminated.
            let rc = unsafe { libc::unlinkat(parent_fd.0, name_cstr.as_ptr(), 0) };
            if rc != 0 {
                return Err(MutationFailure::indeterminate(
                    io::Error::last_os_error().to_string(),
                ));
            }
            Ok(())
        }
    }
}

#[cfg(windows)]
mod windows_permanent {
    use super::*;
    use std::path::PathBuf;

    pub(super) fn delete_item(item: &AuthorizedItem) -> Result<(), MutationFailure> {
        let root_device = item.identity.device_id().ok_or_else(|| {
            MutationFailure::unchanged(format!(
                "missing Windows volume identity for {:?}",
                item.path
            ))
        })?;
        let metadata = current_metadata(item)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return remove_windows_non_dir(&item.path)
                .map_err(|error| MutationFailure::indeterminate(error.to_string()));
        }

        // Iteratively remove children without following reparse points/junctions
        // and refuse to cross volume mount points (`volume_serial != root_device`).
        let mut stack: Vec<(PathBuf, bool)> = vec![(item.path.clone(), false)];
        while let Some((dir, expanded)) = stack.pop() {
            if expanded {
                fs::remove_dir(&dir)
                    .map_err(|error| MutationFailure::indeterminate(error.to_string()))?;
                continue;
            }
            let dir_meta = fs::symlink_metadata(&dir)
                .map_err(|error| MutationFailure::indeterminate(error.to_string()))?;
            if dir_meta.file_type().is_symlink() {
                remove_windows_non_dir(&dir)
                    .map_err(|error| MutationFailure::indeterminate(error.to_string()))?;
                continue;
            }
            let dir_id = metadata_identity_from_metadata(&dir, &dir_meta)
                .map_err(|error| MutationFailure::indeterminate(error.to_string()))?;
            if dir_id.device_id() != Some(root_device) {
                return Err(MutationFailure::indeterminate(format!(
                    "refusing to delete across a filesystem mount boundary at {dir:?}"
                )));
            }

            stack.push((dir.clone(), true));
            let entries = fs::read_dir(&dir)
                .map_err(|error| MutationFailure::indeterminate(error.to_string()))?;
            for entry in entries {
                let entry =
                    entry.map_err(|error| MutationFailure::indeterminate(error.to_string()))?;
                let child = entry.path();
                let child_meta = match fs::symlink_metadata(&child) {
                    Ok(meta) => meta,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => {
                        return Err(MutationFailure::indeterminate(error.to_string()));
                    }
                };
                if child_meta.file_type().is_symlink() {
                    remove_windows_non_dir(&child)
                        .map_err(|error| MutationFailure::indeterminate(error.to_string()))?;
                    continue;
                }
                let child_id = metadata_identity_from_metadata(&child, &child_meta)
                    .map_err(|error| MutationFailure::indeterminate(error.to_string()))?;
                if child_id.device_id() != Some(root_device) {
                    return Err(MutationFailure::indeterminate(format!(
                        "refusing to delete across a filesystem mount boundary at {child:?}"
                    )));
                }
                if child_meta.is_dir() {
                    stack.push((child, false));
                } else {
                    remove_windows_non_dir(&child)
                        .map_err(|error| MutationFailure::indeterminate(error.to_string()))?;
                }
            }
        }
        Ok(())
    }

    fn remove_windows_non_dir(path: &Path) -> std::io::Result<()> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            // Directory junctions/symlinks on Windows are removed with `remove_dir`.
            Err(_) => fs::remove_dir(path),
        }
    }
}

fn current_metadata(item: &AuthorizedItem) -> Result<fs::Metadata, MutationFailure> {
    let metadata = fs::symlink_metadata(&item.path).map_err(|error| {
        MutationFailure::unchanged(format!(
            "cannot revalidate {:?} at the OS mutation seam: {error}",
            item.path
        ))
    })?;
    let current = metadata_identity_from_metadata(&item.path, &metadata).map_err(|error| {
        MutationFailure::unchanged(format!(
            "cannot read the identity of {:?} at the OS mutation seam: {error}",
            item.path
        ))
    })?;
    if current != item.identity {
        return Err(MutationFailure::unchanged(format!(
            "item identity changed at the OS mutation seam: {:?}",
            item.path
        )));
    }
    Ok(metadata)
}

fn normalize_process_name(name: &str) -> &str {
    name.strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".EXE"))
        .unwrap_or(name)
}

#[cfg(any(target_os = "macos", test))]
fn bundle_name_from_path(path: &Path) -> Option<String> {
    let file_name = path.file_name()?.to_str()?;
    let trimmed = file_name
        .strip_suffix(".app")
        .or_else(|| file_name.strip_suffix(".APP"))
        .unwrap_or(file_name);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(any(target_os = "macos", test))]
fn match_owner_process_names(targets: &[String], observed: &[String]) -> HashSet<String> {
    targets
        .iter()
        .filter(|target| {
            let target_norm = normalize_process_name(target);
            observed.iter().any(|candidate| {
                candidate.eq_ignore_ascii_case(target)
                    || normalize_process_name(candidate).eq_ignore_ascii_case(target_norm)
            })
        })
        .cloned()
        .collect()
}

/// Inspect running GUI applications through AppKit's public, App Sandbox-safe
/// `NSWorkspace.sharedWorkspace.runningApplications` API.
#[cfg(target_os = "macos")]
fn macos_running_application_names() -> Vec<String> {
    use objc2_app_kit::NSWorkspace;

    let current_pid = i32::try_from(std::process::id()).unwrap_or(-1);
    let workspace = NSWorkspace::sharedWorkspace();
    let apps = workspace.runningApplications();
    let mut names = Vec::new();
    for app in apps.iter() {
        if app.isTerminated() || app.processIdentifier() == current_pid {
            continue;
        }
        if let Some(localized) = app.localizedName() {
            let value = localized.to_string();
            if !value.is_empty() {
                names.push(value);
            }
        }
        if let Some(exe_path) = app.executableURL().and_then(|url| url.path()) {
            let exe_str = exe_path.to_string();
            if let Some(file_name) = Path::new(&exe_str)
                .file_name()
                .and_then(|name| name.to_str())
            {
                if !file_name.is_empty() {
                    names.push(file_name.to_owned());
                }
            }
        }
        if let Some(bundle_path) = app.bundleURL().and_then(|url| url.path()) {
            let bundle_str = bundle_path.to_string();
            if let Some(bundle_name) = bundle_name_from_path(Path::new(&bundle_str)) {
                names.push(bundle_name);
            }
        }
    }
    names
}

fn path_present(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

pub struct OsOwnerProbe;

impl OwnerProbe for OsOwnerProbe {
    fn running(&self, process_names: &[String]) -> Result<HashSet<String>, String> {
        if process_names.is_empty() {
            return Ok(HashSet::new());
        }
        #[cfg(target_os = "macos")]
        if cfg!(feature = "app-store") || crate::app_identity::is_macos_sandboxed() {
            let observed = macos_running_application_names();
            return Ok(match_owner_process_names(process_names, &observed));
        }
        #[cfg(not(target_os = "macos"))]
        if cfg!(feature = "app-store") {
            return Ok(HashSet::new());
        }
        let mut system = System::new()
            .map_err(|error| format!("unable to inspect running processes: {error}"))?;
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            false,
            ProcessRefreshKind::nothing().with_exe(UpdateKind::OnlyIfNotSet),
        );
        let current_pid = Pid::from_u32(std::process::id());
        Ok(process_names
            .iter()
            .filter(|target| {
                let target_norm = normalize_process_name(target);
                system.processes().values().any(|process| {
                    if process.pid() == current_pid {
                        return false;
                    }
                    let name = process.name().to_string_lossy();
                    if name.eq_ignore_ascii_case(target)
                        || normalize_process_name(&name).eq_ignore_ascii_case(target_norm)
                    {
                        return true;
                    }
                    process
                        .exe()
                        .and_then(|exe| exe.file_name())
                        .is_some_and(|exe_name| {
                            let exe_str = exe_name.to_string_lossy();
                            exe_str.eq_ignore_ascii_case(target)
                                || normalize_process_name(&exe_str)
                                    .eq_ignore_ascii_case(target_norm)
                        })
                })
            })
            .cloned()
            .collect())
    }
}

pub struct OsTrashPort;

impl TrashPort for OsTrashPort {
    fn recover_interrupted_trash(
        &self,
        preparation: &TrashPreparation,
        original_path: &Path,
    ) -> Result<TrashRecovery, String> {
        recover_native_trash(preparation, original_path)
    }

    fn reconcile_restore(
        &self,
        receipt: &TrashReceipt,
        original_path: &Path,
    ) -> Result<RestoreRecovery, String> {
        reconcile_native_restore(receipt, original_path)
    }

    fn restore_exact(&self, receipt: &TrashReceipt, original_path: &Path) -> Result<(), String> {
        restore_native(receipt, original_path)
    }
}

#[cfg(not(target_os = "macos"))]
fn same_os_limited_path(left: &Path, right: &Path) -> bool {
    #[cfg(windows)]
    {
        let normalize = |path: &Path| {
            let raw = path.to_string_lossy().replace('\\', "/");
            let stripped = raw
                .strip_prefix("//?/UNC/")
                .or_else(|| raw.strip_prefix("//?/unc/"))
                .or_else(|| raw.strip_prefix("//?/"))
                .unwrap_or(&raw);
            stripped.trim_end_matches('/').to_ascii_lowercase()
        };
        normalize(left) == normalize(right)
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

#[cfg(not(target_os = "macos"))]
fn recover_native_trash(
    preparation: &TrashPreparation,
    original_path: &Path,
) -> Result<TrashRecovery, String> {
    if path_present(original_path) {
        let TrashPreparation::OsLimited {
            identity: Some(expected_identity),
        } = preparation
        else {
            return Err(
                "original path exists after an interrupted Trash call, but pre-mutation identity is unavailable"
                    .to_owned(),
            );
        };
        let current =
            crate::scan::authority::read_metadata_identity(original_path).map_err(|error| {
                format!("cannot verify object identity at {original_path:?}: {error}")
            })?;
        if &current == expected_identity {
            return Ok(TrashRecovery::Unchanged);
        }
        return Err(format!(
            "a different object now exists at {original_path:?}; cannot assume interrupted Trash call was unchanged"
        ));
    }
    Err(
        "this operating system cannot recover an exact receipt after an interrupted Trash call"
            .to_owned(),
    )
}

#[cfg(not(target_os = "macos"))]
fn reconcile_native_restore(
    receipt: &TrashReceipt,
    original_path: &Path,
) -> Result<RestoreRecovery, String> {
    let expected = os_limited_item(receipt)?;
    let still_in_trash = trash::os_limited::list()
        .map_err(|error| error.to_string())?
        .into_iter()
        .any(|item| item == expected);
    if still_in_trash {
        return Ok(RestoreRecovery::InTrash);
    }
    Err(if path_present(original_path) {
        "native receipt is gone and the destination exists, but object identity cannot be proven"
            .to_owned()
    } else {
        "native receipt is gone and the original destination is absent".to_owned()
    })
}

#[cfg(not(target_os = "macos"))]
fn prepare_native_trash(item: &AuthorizedItem) -> Result<TrashPreparation, String> {
    #[cfg(windows)]
    windows_trash::verify_recycle_bin_eligible(&item.path, item.kind, item.logical_bytes)?;
    Ok(TrashPreparation::OsLimited {
        identity: Some(item.identity.clone()),
    })
}

#[cfg(not(target_os = "macos"))]
fn trash_native_checked(
    item: &AuthorizedItem,
    preparation: &TrashPreparation,
    known_trash_ids: &mut Option<HashSet<std::ffi::OsString>>,
) -> Result<TrashReceipt, MutationFailure> {
    if !matches!(preparation, TrashPreparation::OsLimited { .. }) {
        return Err(MutationFailure::unchanged(
            "Trash preparation does not match this operating system",
        ));
    }

    let before_ids = match known_trash_ids.take() {
        Some(ids) => ids,
        None => trash::os_limited::list()
            .map_err(|error| MutationFailure::unchanged(error.to_string()))?
            .into_iter()
            .map(|entry| entry.id)
            .collect(),
    };
    // Revalidate object identity immediately before mutating so Trash
    // enumeration does not widen the TOCTOU window.
    if let Err(err) = current_metadata(item) {
        *known_trash_ids = Some(before_ids);
        return Err(err);
    }
    let path = &item.path;
    #[cfg(windows)]
    {
        if let Err(reason) =
            windows_trash::verify_recycle_bin_eligible(path, item.kind, item.logical_bytes)
        {
            *known_trash_ids = Some(before_ids);
            return Err(MutationFailure::unchanged(reason));
        }
        if let Err(err) = windows_trash::recycle_without_nuke(path) {
            if !err.indeterminate {
                *known_trash_ids = Some(before_ids);
            }
            return Err(err);
        }
    }
    #[cfg(not(windows))]
    {
        trash::delete(path).map_err(|error| MutationFailure::indeterminate(error.to_string()))?;
    }
    let after = trash::os_limited::list()
        .map_err(|error| MutationFailure::indeterminate(error.to_string()))?;
    let mut after_ids = HashSet::with_capacity(after.len());
    let mut candidates = Vec::new();
    for entry in after {
        let is_new = !before_ids.contains(&entry.id);
        after_ids.insert(entry.id.clone());
        if is_new && same_os_limited_path(&entry.original_path(), path) {
            candidates.push(entry);
        }
    }
    if candidates.len() != 1 {
        return Err(MutationFailure::indeterminate(format!(
            "Trash mutation succeeded but {} exact native receipts were found",
            candidates.len()
        )));
    }
    *known_trash_ids = Some(after_ids);
    let moved = &candidates[0];
    Ok(TrashReceipt::OsLimited {
        id: encode_os_string(&moved.id),
        name: encode_os_string(&moved.name),
        original_parent: encode_os_string(moved.original_parent.as_os_str()),
        time_deleted: moved.time_deleted,
    })
}

#[cfg(windows)]
mod windows_trash {
    use super::*;
    use crate::scan::authority::ItemKind;
    use std::cell::{Cell, RefCell};
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::{Component, Prefix};
    use windows::core::{implement, ComObject, Ref, HRESULT, PCWSTR};
    use windows::Win32::Foundation::E_ABORT;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
        COINIT_DISABLE_OLE1DDE,
    };
    use windows::Win32::UI::Shell::{
        FileOperation, IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl,
        IShellItem, SHCreateItemFromParsingName, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE,
        FOF_ALLOWUNDO, FOF_NO_UI, TSF_DELETE_RECYCLE_IF_POSSIBLE,
    };

    const DRIVE_FIXED: u32 = 3;
    const MAX_SHELL_DIR_PATH: usize = 247;
    const MAX_SHELL_FILE_PATH: usize = 259;

    fn encode_wide_nul(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn shell_parsing_path(path: &Path) -> Result<String, String> {
        let canonical = crate::scan::authority::canonicalize_existing_path(path)
            .map_err(|error| format!("cannot canonicalize {path:?} for Recycle Bin: {error}"))?;
        let text = canonical
            .to_str()
            .ok_or_else(|| format!("path {path:?} is not valid UTF-8 for Recycle Bin"))?;
        let stripped = text.strip_prefix(r"\\?\").unwrap_or(text);
        Ok(stripped.to_owned())
    }

    fn drive_root_for(path: &Path) -> Option<String> {
        match path.components().next()? {
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                    Some(format!("{}:\\", (letter as char).to_ascii_uppercase()))
                }
                _ => None,
            },
            _ => None,
        }
    }

    #[allow(unsafe_code)]
    fn read_bitbucket_dword(volume_guid: &str, value_name: &str) -> Option<u32> {
        use windows_sys::Win32::Foundation::ERROR_SUCCESS;
        use windows_sys::Win32::System::Registry::{
            RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD,
        };

        let subkey = encode_wide_nul(&format!(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{volume_guid}"
        ));
        let value = encode_wide_nul(value_name);
        let mut data: u32 = 0;
        let mut size: u32 = std::mem::size_of::<u32>() as u32;
        // SAFETY: `subkey` and `value` are NUL-terminated UTF-16 strings; `data`
        // and `size` match `RRF_RT_REG_DWORD` (4 bytes).
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut data as *mut u32).cast(),
                &mut size,
            )
        };
        (status == ERROR_SUCCESS).then_some(data)
    }

    #[allow(unsafe_code)]
    fn volume_guid_for_drive(drive_root: &str) -> Option<String> {
        use windows_sys::Win32::Storage::FileSystem::GetVolumeNameForVolumeMountPointW;

        let wide_root = encode_wide_nul(drive_root);
        let mut buf = [0_u16; 128];
        // SAFETY: `wide_root` is NUL-terminated UTF-16 and `buf` has length `buf.len()`.
        let ok = unsafe {
            GetVolumeNameForVolumeMountPointW(
                wide_root.as_ptr(),
                buf.as_mut_ptr(),
                buf.len() as u32,
            )
        };
        if ok == 0 {
            return None;
        }
        let len = buf.iter().position(|&unit| unit == 0).unwrap_or(buf.len());
        let volume_name = String::from_utf16_lossy(&buf[..len]);
        let start = volume_name.find('{')?;
        let end = volume_name[start..].find('}')?;
        Some(volume_name[start..=start + end].to_owned())
    }

    /// Preflight Windows Recycle Bin eligibility before calling Shell APIs so
    /// Move to Trash never silently falls back to permanent deletion.
    #[allow(unsafe_code)]
    pub(super) fn verify_recycle_bin_eligible(
        path: &Path,
        kind: ItemKind,
        logical_bytes: u64,
    ) -> Result<(), String> {
        use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
        use windows_sys::Win32::UI::Shell::{SHQueryRecycleBinW, SHQUERYRBINFO};

        if crate::scan::mounts::is_unc_network_path(path) {
            return Err(
                "Windows Recycle Bin does not support UNC network paths; refusing Move to Trash to prevent permanent deletion"
                    .to_owned(),
            );
        }
        let parsing = shell_parsing_path(path)?;
        if crate::scan::mounts::is_unc_network_path(Path::new(&parsing)) {
            return Err(
                "Windows Recycle Bin does not support network shares; refusing Move to Trash to prevent permanent deletion"
                    .to_owned(),
            );
        }
        let max_len = if kind == ItemKind::Dir {
            MAX_SHELL_DIR_PATH
        } else {
            MAX_SHELL_FILE_PATH
        };
        if parsing.encode_utf16().count() > max_len {
            return Err(format!(
                "path exceeds the Windows Shell Recycle Bin length limit ({max_len} characters); refusing Move to Trash to prevent permanent deletion"
            ));
        }
        let Some(drive_root) = drive_root_for(Path::new(&parsing)) else {
            return Err(
                "cannot determine local drive letter for Recycle Bin preflight; refusing Move to Trash"
                    .to_owned(),
            );
        };
        let wide_root = encode_wide_nul(&drive_root);
        // SAFETY: `wide_root` is NUL-terminated UTF-16.
        let drive_type = unsafe { GetDriveTypeW(wide_root.as_ptr()) };
        if drive_type != DRIVE_FIXED {
            return Err(format!(
                "drive {drive_root} is not a fixed local volume supporting Recycle Bin safely; refusing Move to Trash to prevent permanent deletion"
            ));
        }

        let mut rb_info = SHQUERYRBINFO {
            cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
            i64Size: 0,
            i64NumItems: 0,
        };
        // SAFETY: `wide_root` is NUL-terminated UTF-16 and `rb_info.cbSize` is initialized.
        let hr = unsafe { SHQueryRecycleBinW(wide_root.as_ptr(), &mut rb_info) };
        if hr < 0 {
            return Err(format!(
                "Windows Recycle Bin is unavailable on {drive_root} (HRESULT {:#010x}); refusing Move to Trash to prevent permanent deletion",
                hr as u32
            ));
        }

        if let Some(guid) = volume_guid_for_drive(&drive_root) {
            if read_bitbucket_dword(&guid, "NukeOnDelete").unwrap_or(0) != 0 {
                return Err(format!(
                    "Windows Recycle Bin is disabled for {drive_root} (NukeOnDelete is enabled); refusing Move to Trash to prevent permanent deletion"
                ));
            }
            if let Some(max_mib) = read_bitbucket_dword(&guid, "MaxCapacity") {
                let max_bytes = u64::from(max_mib).saturating_mul(1024 * 1024);
                if max_bytes == 0 || logical_bytes >= max_bytes {
                    return Err(format!(
                        "item size ({logical_bytes} bytes) exceeds Windows Recycle Bin capacity on {drive_root} ({max_mib} MiB); refusing Move to Trash to prevent permanent deletion"
                    ));
                }
            }
        }
        Ok(())
    }

    #[allow(unsafe_code)]
    mod sink {
        use super::*;

        #[implement(IFileOperationProgressSink)]
        pub(super) struct RecycleOnlySink {
            pub(super) blocked_permanent: Cell<bool>,
            pub(super) failures: RefCell<Vec<HRESULT>>,
        }

        #[allow(non_snake_case)]
        impl IFileOperationProgressSink_Impl for RecycleOnlySink_Impl {
            fn StartOperations(&self) -> windows::core::Result<()> {
                Ok(())
            }
            fn FinishOperations(&self, _result: HRESULT) -> windows::core::Result<()> {
                Ok(())
            }
            fn PreRenameItem(
                &self,
                _flags: u32,
                _item: Ref<'_, IShellItem>,
                _new_name: &PCWSTR,
            ) -> windows::core::Result<()> {
                Ok(())
            }
            fn PostRenameItem(
                &self,
                _flags: u32,
                _item: Ref<'_, IShellItem>,
                _new_name: &PCWSTR,
                _result: HRESULT,
                _new_item: Ref<'_, IShellItem>,
            ) -> windows::core::Result<()> {
                Ok(())
            }
            fn PreMoveItem(
                &self,
                _flags: u32,
                _item: Ref<'_, IShellItem>,
                _destination: Ref<'_, IShellItem>,
                _new_name: &PCWSTR,
            ) -> windows::core::Result<()> {
                Ok(())
            }
            fn PostMoveItem(
                &self,
                _flags: u32,
                _item: Ref<'_, IShellItem>,
                _destination: Ref<'_, IShellItem>,
                _new_name: &PCWSTR,
                _result: HRESULT,
                _new_item: Ref<'_, IShellItem>,
            ) -> windows::core::Result<()> {
                Ok(())
            }
            fn PreCopyItem(
                &self,
                _flags: u32,
                _item: Ref<'_, IShellItem>,
                _destination: Ref<'_, IShellItem>,
                _new_name: &PCWSTR,
            ) -> windows::core::Result<()> {
                Ok(())
            }
            fn PostCopyItem(
                &self,
                _flags: u32,
                _item: Ref<'_, IShellItem>,
                _destination: Ref<'_, IShellItem>,
                _new_name: &PCWSTR,
                _result: HRESULT,
                _new_item: Ref<'_, IShellItem>,
            ) -> windows::core::Result<()> {
                Ok(())
            }
            fn PreDeleteItem(
                &self,
                flags: u32,
                _item: Ref<'_, IShellItem>,
            ) -> windows::core::Result<()> {
                // Abort BEFORE deletion if Windows Shell drops the recycle flag
                // and attempts to permanently erase the item.
                if (flags & (TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32)) == 0 {
                    self.blocked_permanent.set(true);
                    return Err(E_ABORT.into());
                }
                Ok(())
            }
            fn PostDeleteItem(
                &self,
                _flags: u32,
                _item: Ref<'_, IShellItem>,
                result: HRESULT,
                _new_item: Ref<'_, IShellItem>,
            ) -> windows::core::Result<()> {
                if result.is_err() {
                    self.failures.borrow_mut().push(result);
                }
                Ok(())
            }
            fn PreNewItem(
                &self,
                _flags: u32,
                _destination: Ref<'_, IShellItem>,
                _new_name: &PCWSTR,
            ) -> windows::core::Result<()> {
                Ok(())
            }
            fn PostNewItem(
                &self,
                _flags: u32,
                _destination: Ref<'_, IShellItem>,
                _new_name: &PCWSTR,
                _template_name: &PCWSTR,
                _attributes: u32,
                _result: HRESULT,
                _new_item: Ref<'_, IShellItem>,
            ) -> windows::core::Result<()> {
                Ok(())
            }
            fn UpdateProgress(&self, _total: u32, _so_far: u32) -> windows::core::Result<()> {
                Ok(())
            }
            fn ResetTimer(&self) -> windows::core::Result<()> {
                Ok(())
            }
            fn PauseTimer(&self) -> windows::core::Result<()> {
                Ok(())
            }
            fn ResumeTimer(&self) -> windows::core::Result<()> {
                Ok(())
            }
        }
    }

    use sink::RecycleOnlySink;

    #[allow(unsafe_code)]
    pub(super) fn recycle_without_nuke(path: &Path) -> Result<(), MutationFailure> {
        let parsing = shell_parsing_path(path).map_err(MutationFailure::unchanged)?;
        let wide: Vec<u16> = OsStr::new(&parsing)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        // SAFETY: Initializing STA COM on the worker thread; `RPC_E_CHANGED_MODE`
        // is harmless if COM is already initialized on this thread.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        }

        // SAFETY: All COM interfaces are acquired and released cleanly inside this scope.
        unsafe {
            let pfo: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)
                .map_err(|error| MutationFailure::unchanged(error.to_string()))?;
            pfo.SetOperationFlags(
                FOF_NO_UI | FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOFX_EARLYFAILURE,
            )
            .map_err(|error| MutationFailure::unchanged(error.to_string()))?;
            let shi: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None)
                .map_err(|error| MutationFailure::unchanged(error.to_string()))?;
            pfo.DeleteItem(&shi, None)
                .map_err(|error| MutationFailure::unchanged(error.to_string()))?;

            let sink = ComObject::new(RecycleOnlySink {
                blocked_permanent: Cell::new(false),
                failures: RefCell::new(Vec::new()),
            });
            let sink_interface: IFileOperationProgressSink = sink.to_interface();
            let cookie = pfo
                .Advise(&sink_interface)
                .map_err(|error| MutationFailure::unchanged(error.to_string()))?;
            let performed = pfo.PerformOperations();
            let aborted = pfo
                .GetAnyOperationsAborted()
                .map(|flag| flag.as_bool())
                .unwrap_or(false);
            let _ = pfo.Unadvise(cookie);

            if sink.blocked_permanent.get() {
                return Err(MutationFailure::unchanged(
                    "Windows Shell attempted permanent deletion instead of moving to Recycle Bin; aborted before deletion",
                ));
            }
            if let Some(code) = sink.failures.borrow().first() {
                return Err(MutationFailure::indeterminate(format!(
                    "Windows Recycle Bin operation failed (HRESULT {:#010x})",
                    code.0 as u32
                )));
            }
            if let Err(error) = performed {
                return Err(MutationFailure::indeterminate(error.to_string()));
            }
            if aborted {
                return Err(MutationFailure::indeterminate(
                    "Windows Recycle Bin operation was aborted",
                ));
            }
            Ok(())
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn restore_native(receipt: &TrashReceipt, original_path: &Path) -> Result<(), String> {
    let item = os_limited_item(receipt)?;
    if !same_os_limited_path(&item.original_path(), original_path) {
        return Err("native Trash receipt does not match the original destination".to_owned());
    }
    trash::os_limited::restore_all(vec![item]).map_err(|error| error.to_string())
}

#[cfg(not(target_os = "macos"))]
fn os_limited_item(receipt: &TrashReceipt) -> Result<trash::TrashItem, String> {
    let TrashReceipt::OsLimited {
        id,
        name,
        original_parent,
        time_deleted,
    } = receipt
    else {
        return Err("manifest does not contain a restorable native receipt".to_owned());
    };
    Ok(trash::TrashItem {
        id: decode_os_string(id)?,
        name: decode_os_string(name)?,
        original_parent: std::path::PathBuf::from(decode_os_string(original_parent)?),
        time_deleted: *time_deleted,
    })
}

#[cfg(all(unix, not(target_os = "macos")))]
fn encode_os_string(value: &std::ffi::OsStr) -> String {
    use base64::Engine as _;
    use std::os::unix::ffi::OsStrExt as _;
    base64::engine::general_purpose::STANDARD.encode(value.as_bytes())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn decode_os_string(value: &str) -> Result<std::ffi::OsString, String> {
    use base64::Engine as _;
    use std::os::unix::ffi::OsStringExt as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(value)
        .map_err(|error| error.to_string())?;
    Ok(std::ffi::OsString::from_vec(bytes))
}

#[cfg(windows)]
fn encode_os_string(value: &std::ffi::OsStr) -> String {
    use base64::Engine as _;
    use std::os::windows::ffi::OsStrExt as _;
    let bytes: Vec<_> = value.encode_wide().flat_map(u16::to_le_bytes).collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[cfg(windows)]
fn decode_os_string(value: &str) -> Result<std::ffi::OsString, String> {
    use base64::Engine as _;
    use std::os::windows::ffi::OsStringExt as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(value)
        .map_err(|error| error.to_string())?;
    let (pairs, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return Err("invalid UTF-16 Trash receipt".to_owned());
    }
    let wide: Vec<_> = pairs.iter().map(|&pair| u16::from_le_bytes(pair)).collect();
    Ok(std::ffi::OsString::from_wide(&wide))
}

#[cfg(target_os = "macos")]
fn prepare_native_trash(path: &Path) -> Result<TrashPreparation, String> {
    let item_url = macos::file_url(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| "cannot Trash a filesystem root".to_owned())?;
    let original_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "Trash path name is not valid UTF-8".to_owned())?;
    let parent_url = macos::file_url(parent)?;
    Ok(TrashPreparation::MacOs {
        item_bookmark: macos::create_bookmark(&item_url)?,
        original_parent_bookmark: macos::create_bookmark(&parent_url)?,
        original_name: original_name.to_owned(),
    })
}

#[cfg(target_os = "macos")]
fn trash_native(
    path: &Path,
    preparation: &TrashPreparation,
) -> Result<TrashReceipt, MutationFailure> {
    use objc2_foundation::NSFileManager;

    let TrashPreparation::MacOs {
        item_bookmark: _,
        original_parent_bookmark,
        original_name,
    } = preparation;
    let url = macos::file_url(path).map_err(MutationFailure::unchanged)?;
    let mut resulting = None;
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, Some(&mut resulting))
        .map_err(|error| MutationFailure::indeterminate(macos::ns_error(&error)))?;
    let resulting = resulting
        .ok_or_else(|| MutationFailure::indeterminate("macOS returned no resulting Trash URL"))?;
    let resulting_path = macos::url_path(&resulting).map_err(MutationFailure::indeterminate)?;
    Ok(TrashReceipt::MacOs {
        resulting_url: resulting_path,
        item_bookmark: macos::create_bookmark(&resulting)
            .map_err(MutationFailure::indeterminate)?,
        original_parent_bookmark: original_parent_bookmark.clone(),
        original_name: original_name.clone(),
    })
}

#[cfg(target_os = "macos")]
fn same_restore_destination(resolved_path: &Path, original_path: &Path) -> Result<bool, String> {
    if resolved_path.file_name() != original_path.file_name() {
        return Ok(false);
    }

    let resolved_parent = resolved_path
        .parent()
        .ok_or_else(|| "resolved restore destination has no parent".to_owned())?;
    let original_parent = original_path
        .parent()
        .ok_or_else(|| "original restore destination has no parent".to_owned())?;
    let resolved_parent = fs::canonicalize(resolved_parent)
        .map_err(|error| format!("could not resolve recorded restore parent: {error}"))?;
    let original_parent = fs::canonicalize(original_parent)
        .map_err(|error| format!("could not resolve original restore parent: {error}"))?;

    Ok(resolved_parent == original_parent)
}

#[cfg(target_os = "macos")]
fn restore_native(receipt: &TrashReceipt, original_path: &Path) -> Result<(), String> {
    use objc2_foundation::{NSFileManager, NSString};

    let TrashReceipt::MacOs {
        resulting_url: _,
        item_bookmark,
        original_parent_bookmark,
        original_name,
    } = receipt
    else {
        return Err("manifest does not contain a restorable macOS receipt".to_owned());
    };
    let item_url = macos::resolve_bookmark(item_bookmark)?;
    macos::require_in_trash(&item_url)?;

    let manager = NSFileManager::defaultManager();
    let parent_url = macos::resolve_bookmark(original_parent_bookmark)?;
    let destination = parent_url
        .URLByAppendingPathComponent(&NSString::from_str(original_name))
        .ok_or_else(|| "could not reconstruct the original destination URL".to_owned())?;
    let destination_path = std::path::PathBuf::from(macos::url_path(&destination)?);
    if !same_restore_destination(&destination_path, original_path)? {
        return Err("restore receipt does not match the original destination".to_owned());
    }
    manager
        .moveItemAtURL_toURL_error(&item_url, &destination)
        .map_err(|error| {
            let description = macos::ns_error(&error);
            if crate::app_identity::is_macos_sandboxed() {
                format!(
                    "{description} (macOS App Sandbox blocked moving this item out of Trash; open Trash in Finder and choose Put Back.)"
                )
            } else {
                description
            }
        })
}

#[cfg(target_os = "macos")]
fn recover_native_trash(
    preparation: &TrashPreparation,
    original_path: &Path,
) -> Result<TrashRecovery, String> {
    let TrashPreparation::MacOs {
        item_bookmark,
        original_parent_bookmark,
        original_name,
    } = preparation;
    let item_url = macos::resolve_bookmark(item_bookmark)?;
    let resulting_url = macos::url_path(&item_url)?;
    if path_present(original_path)
        && same_restore_destination(Path::new(&resulting_url), original_path)?
    {
        return Ok(TrashRecovery::Unchanged);
    }
    macos::require_in_trash(&item_url)?;
    Ok(TrashRecovery::InTrash(TrashReceipt::MacOs {
        resulting_url,
        item_bookmark: macos::create_bookmark(&item_url)?,
        original_parent_bookmark: original_parent_bookmark.clone(),
        original_name: original_name.clone(),
    }))
}

#[cfg(target_os = "macos")]
fn reconcile_native_restore(
    receipt: &TrashReceipt,
    original_path: &Path,
) -> Result<RestoreRecovery, String> {
    let TrashReceipt::MacOs { item_bookmark, .. } = receipt else {
        return Err("manifest does not contain a restorable macOS receipt".to_owned());
    };
    let item_url = macos::resolve_bookmark(item_bookmark)?;
    let item_path = macos::url_path(&item_url)?;
    if path_present(original_path)
        && same_restore_destination(Path::new(&item_path), original_path)?
    {
        return Ok(RestoreRecovery::AtDestination);
    }
    macos::require_in_trash(&item_url)?;
    Ok(RestoreRecovery::InTrash)
}

#[cfg(target_os = "macos")]
mod macos {
    use base64::Engine as _;
    use objc2::runtime::Bool;
    use objc2_foundation::{
        NSData, NSError, NSFileManager, NSSearchPathDirectory, NSSearchPathDomainMask, NSString,
        NSURLBookmarkCreationOptions, NSURLBookmarkResolutionOptions, NSURLRelationship, NSURL,
    };
    use std::ffi::c_void;
    use std::path::Path;
    use std::ptr::NonNull;

    pub(super) fn file_url(path: &Path) -> Result<objc2::rc::Retained<NSURL>, String> {
        let path = path
            .to_str()
            .ok_or_else(|| "filesystem path is not valid UTF-8".to_owned())?;
        Ok(NSURL::fileURLWithPath(&NSString::from_str(path)))
    }

    pub(super) fn url_path(url: &NSURL) -> Result<String, String> {
        url.path()
            .map(|path| path.to_string())
            .ok_or_else(|| "native URL is not a filesystem path".to_owned())
    }

    pub(super) struct ScopedUrl {
        url: objc2::rc::Retained<NSURL>,
        accessed: bool,
    }

    impl std::ops::Deref for ScopedUrl {
        type Target = NSURL;

        fn deref(&self) -> &Self::Target {
            &self.url
        }
    }

    impl Drop for ScopedUrl {
        #[allow(unsafe_code)]
        fn drop(&mut self) {
            if self.accessed {
                // SAFETY: `self.accessed` is true only when `startAccessingSecurityScopedResource`
                // previously succeeded on `self.url`.
                unsafe {
                    self.url.stopAccessingSecurityScopedResource();
                }
            }
        }
    }

    #[allow(unsafe_code)]
    pub(super) fn create_bookmark(url: &NSURL) -> Result<String, String> {
        let data = if crate::app_identity::is_macos_sandboxed() {
            url.bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(
                NSURLBookmarkCreationOptions::WithSecurityScope,
                None,
                None,
            )
            .or_else(|_| {
                url.bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(
                    NSURLBookmarkCreationOptions::WithoutImplicitSecurityScope,
                    None,
                    None,
                )
            })
        } else {
            url.bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(
                NSURLBookmarkCreationOptions::WithoutImplicitSecurityScope,
                None,
                None,
            )
        }
        .map_err(|error| ns_error(&error))?;
        let mut bytes = vec![0_u8; data.length()];
        if !bytes.is_empty() {
            unsafe {
                data.getBytes_length(
                    NonNull::new_unchecked(bytes.as_mut_ptr().cast::<c_void>()),
                    bytes.len(),
                );
            }
        }
        Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
    }

    #[allow(unsafe_code)]
    pub(super) fn resolve_bookmark(value: &str) -> Result<ScopedUrl, String> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(value)
            .map_err(|error| error.to_string())?;
        let data = unsafe { NSData::dataWithBytes_length(bytes.as_ptr().cast(), bytes.len()) };
        if crate::app_identity::is_macos_sandboxed() {
            let mut stale = Bool::NO;
            if let Ok(url) = unsafe {
                NSURL::URLByResolvingBookmarkData_options_relativeToURL_bookmarkDataIsStale_error(
                    &data,
                    NSURLBookmarkResolutionOptions::WithSecurityScope
                        | NSURLBookmarkResolutionOptions::WithoutUI
                        | NSURLBookmarkResolutionOptions::WithoutMounting,
                    None,
                    &mut stale,
                )
            } {
                let accessed = unsafe { url.startAccessingSecurityScopedResource() };
                return Ok(ScopedUrl { url, accessed });
            }
        }
        let mut stale = Bool::NO;
        let url = unsafe {
            NSURL::URLByResolvingBookmarkData_options_relativeToURL_bookmarkDataIsStale_error(
                &data,
                NSURLBookmarkResolutionOptions::WithoutUI
                    | NSURLBookmarkResolutionOptions::WithoutMounting
                    | NSURLBookmarkResolutionOptions::WithoutImplicitStartAccessing,
                None,
                &mut stale,
            )
        }
        .map_err(|error| ns_error(&error))?;
        let _stale = stale;
        Ok(ScopedUrl {
            url,
            accessed: false,
        })
    }

    pub(super) fn ns_error(error: &NSError) -> String {
        error.localizedDescription().to_string()
    }

    #[allow(unsafe_code)]
    pub(super) fn require_in_trash(url: &NSURL) -> Result<(), String> {
        let mut relationship = NSURLRelationship::Other;
        unsafe {
            NSFileManager::defaultManager()
                .getRelationship_ofDirectory_inDomain_toItemAtURL_error(
                    NonNull::from(&mut relationship),
                    NSSearchPathDirectory::TrashDirectory,
                    NSSearchPathDomainMask::AllDomainsMask,
                    url,
                )
                .map_err(|error| ns_error(&error))?;
        }
        if relationship != NSURLRelationship::Contains {
            return Err("recorded item is not in an applicable Trash directory".to_owned());
        }
        Ok(())
    }
}

#[cfg(all(test, target_os = "macos"))]
mod macos_integration_tests {
    use super::*;
    use crate::scan::authority::{read_metadata_identity, ItemKind};
    use tempfile::tempdir;

    #[test]
    fn restore_destination_accepts_equivalent_parent_aliases() {
        let temp = tempdir().expect("tempdir");
        let recorded_parent = temp.path().join("recorded-parent");
        fs::create_dir(&recorded_parent).expect("recorded parent");
        let requested_parent = temp.path().join("requested-parent");
        std::os::unix::fs::symlink(&recorded_parent, &requested_parent).expect("parent alias");

        let recorded_path = recorded_parent.join("fixture");
        let requested_path = requested_parent.join("fixture");
        assert!(same_restore_destination(&recorded_path, &requested_path).expect("same path"));
    }

    #[test]
    #[ignore = "moves an isolated temporary fixture through the user's macOS Trash"]
    fn exact_receipt_round_trip_without_trash_enumeration() {
        let temp = tempdir().expect("tempdir");
        let path = temp.path().join("pangkas-byte-exact-restore-fixture");
        fs::write(&path, b"fixture").expect("fixture");
        let item = AuthorizedItem {
            path: path.clone(),
            kind: ItemKind::File,
            logical_bytes: 7,
            identity: read_metadata_identity(&path).expect("identity"),
            directory_complete: true,
            permanent_safe: true,
        };
        let mut deleter = OsFileDeleter::default();
        let preparation = deleter.prepare_trash(&item).expect("prepare");
        let receipt = deleter.trash(&item, &preparation).expect("trash");
        assert!(!path.exists());

        OsTrashPort
            .restore_exact(&receipt, &path)
            .expect("exact restore");
        assert_eq!(fs::read(&path).expect("restored bytes"), b"fixture");
    }
}

#[cfg(all(test, unix))]
mod unix_permanent_tests {
    use super::*;
    use crate::scan::authority::{read_metadata_identity, ItemKind};
    use tempfile::tempdir;

    #[test]
    fn permanent_delete_removes_nested_dir_and_unlinks_symlink_without_following() {
        let temp = tempdir().expect("tempdir");
        let outside = temp.path().join("outside-keep");
        fs::create_dir(&outside).expect("outside");
        let precious = outside.join("precious.txt");
        fs::write(&precious, b"keep").expect("precious");

        let target = temp.path().join("cache-root");
        let nested = target.join("a/b/c");
        fs::create_dir_all(&nested).expect("nested");
        fs::write(nested.join("blob.bin"), b"data").expect("blob");
        std::os::unix::fs::symlink(&outside, target.join("link-to-outside")).expect("symlink");

        let item = AuthorizedItem {
            path: target.clone(),
            kind: ItemKind::Dir,
            logical_bytes: 4,
            identity: read_metadata_identity(&target).expect("identity"),
            directory_complete: true,
            permanent_safe: true,
        };
        let mut deleter = OsFileDeleter::default();
        deleter.permanent(&item).expect("permanent delete");

        assert!(!target.exists());
        assert!(precious.exists(), "symlink target must never be deleted");
    }

    #[test]
    fn permanent_delete_rejects_swapped_root_inode_before_unlinking_contents() {
        let temp = tempdir().expect("tempdir");
        let target = temp.path().join("cache-dir");
        fs::create_dir(&target).expect("target");
        let initial_identity = read_metadata_identity(&target).expect("identity");
        let swapped = temp.path().join("replacement-dir");
        fs::create_dir(&swapped).expect("swapped");
        fs::write(swapped.join("important.txt"), b"keep").expect("important");
        fs::remove_dir(&target).expect("rm original");
        fs::rename(&swapped, &target).expect("swap dir");

        let item = AuthorizedItem {
            path: target.clone(),
            kind: ItemKind::Dir,
            logical_bytes: 0,
            identity: initial_identity,
            directory_complete: true,
            permanent_safe: true,
        };
        let mut deleter = OsFileDeleter::default();
        let err = deleter
            .permanent(&item)
            .expect_err("swapped directory must fail before mutation");
        assert!(!err.indeterminate);
        assert!(target.join("important.txt").exists());
    }
}

#[cfg(test)]
mod owner_probe_tests {
    use super::*;

    #[test]
    fn match_owner_process_names_matches_localized_executable_and_bundle_names() {
        let targets = vec![
            "Google Chrome".to_owned(),
            "Xcode".to_owned(),
            "Firefox".to_owned(),
            "chrome.exe".to_owned(),
        ];
        let observed = vec![
            bundle_name_from_path(Path::new("/Applications/Google Chrome.app"))
                .expect("bundle stem"),
            "xcode".to_owned(),
            "Finder".to_owned(),
        ];

        let matched = match_owner_process_names(&targets, &observed);
        assert!(matched.contains("Google Chrome"));
        assert!(matched.contains("Xcode"));
        assert!(!matched.contains("Firefox"));
        assert!(!matched.contains("chrome.exe"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_running_applications_queries_safely_from_background_thread() {
        let names = std::thread::spawn(macos_running_application_names)
            .join()
            .expect("background thread join");
        assert!(
            names.iter().all(|name| !name.is_empty()),
            "observed application names must be non-empty"
        );
    }
}
