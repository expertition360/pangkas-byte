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
        prepare_native_trash(&item.path)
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
        let metadata = current_metadata(item)?;
        let result = if metadata.is_dir() && !metadata.file_type().is_symlink() {
            fs::remove_dir_all(&item.path)
        } else {
            fs::remove_file(&item.path)
        };
        result.map_err(|error| MutationFailure::indeterminate(error.to_string()))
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

fn path_present(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

pub struct OsOwnerProbe;

impl OwnerProbe for OsOwnerProbe {
    fn running(&self, process_names: &[String]) -> Result<HashSet<String>, String> {
        if process_names.is_empty() {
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
    _preparation: &TrashPreparation,
    original_path: &Path,
) -> Result<TrashRecovery, String> {
    if path_present(original_path) {
        return Ok(TrashRecovery::Unchanged);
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
fn prepare_native_trash(_path: &Path) -> Result<TrashPreparation, String> {
    Ok(TrashPreparation::OsLimited)
}

#[cfg(not(target_os = "macos"))]
fn trash_native_checked(
    item: &AuthorizedItem,
    preparation: &TrashPreparation,
    known_trash_ids: &mut Option<HashSet<std::ffi::OsString>>,
) -> Result<TrashReceipt, MutationFailure> {
    if !matches!(preparation, TrashPreparation::OsLimited) {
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
    // Revalidate object identity immediately before calling trash::delete so
    // Trash enumeration does not widen the TOCTOU window.
    if let Err(err) = current_metadata(item) {
        *known_trash_ids = Some(before_ids);
        return Err(err);
    }
    let path = &item.path;
    trash::delete(path).map_err(|error| MutationFailure::indeterminate(error.to_string()))?;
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
        .map_err(|error| macos::ns_error(&error))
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

    pub(super) fn create_bookmark(url: &NSURL) -> Result<String, String> {
        let data = url
            .bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(
                NSURLBookmarkCreationOptions::WithoutImplicitSecurityScope,
                None,
                None,
            )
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

    pub(super) fn resolve_bookmark(value: &str) -> Result<objc2::rc::Retained<NSURL>, String> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(value)
            .map_err(|error| error.to_string())?;
        let data = unsafe { NSData::dataWithBytes_length(bytes.as_ptr().cast(), bytes.len()) };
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
        Ok(url)
    }

    pub(super) fn ns_error(error: &NSError) -> String {
        error.localizedDescription().to_string()
    }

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
