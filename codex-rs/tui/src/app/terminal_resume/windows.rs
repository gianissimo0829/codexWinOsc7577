use super::WriteAccess;
use codex_protocol::permissions::FileSystemPolicyProjection;
use codex_utils_path_uri::is_windows_device_name;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::mem::MaybeUninit;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use windows_sys::Win32::Foundation::MAX_PATH;
use windows_sys::Win32::Globalization::CSTR_EQUAL;
use windows_sys::Win32::Globalization::CompareStringOrdinal;
use windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
use windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandle;

/// Use a regular, drive-qualified Win32 spelling on the wire. Windows may
/// canonicalize a disk path with a verbatim prefix. Strip that prefix only for
/// names with the same meaning in the regular Win32 namespace.
pub(super) fn local_path(path: &Path) -> Option<&Path> {
    let path = path.to_str()?;
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    let [drive, b':', b'\\', ..] = path.as_bytes() else {
        return None;
    };
    if !drive.is_ascii_alphabetic()
        || path[3..].split_terminator('\\').any(|name| {
            name.is_empty()
                || name.ends_with([' ', '.'])
                || name.contains(['/', ':', '?', '*', '|', '<', '>', '"'])
                || name.chars().any(char::is_control)
                || is_windows_device_name(name)
        })
    {
        return None;
    }
    let root = [u16::from(*drive), u16::from(b':'), u16::from(b'\\'), 0];
    const DRIVE_FIXED: u32 = 3;
    // SAFETY: Win32 reads the NUL-terminated drive root during the call.
    (unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_FIXED).then_some(Path::new(path))
}

pub(super) fn executable_path(path: &Path) -> Option<&Path> {
    let path = wire_path(path)?;
    path.extension()?
        .eq_ignore_ascii_case("exe")
        .then_some(path)
}

pub(super) fn wire_path(path: &Path) -> Option<&Path> {
    let path = local_path(path)?;
    // The restoring process may not be long-path-aware. A regular Win32 path
    // must leave room for its NUL terminator within MAX_PATH.
    (path.as_os_str().encode_wide().count() < MAX_PATH as usize).then_some(path)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ExecutableIdentity {
    volume: u32,
    index_high: u32,
    index_low: u32,
}

impl ExecutableIdentity {
    pub(super) fn capture(raw: &Path, wire: &Path) -> Option<Self> {
        // Keep both handles open while comparing physical file identities.
        let (_raw_file, identity) = open_executable(raw)?;
        let (_wire_file, wire_identity) = open_executable(wire)?;
        (identity == wire_identity).then_some(identity)
    }

    pub(super) fn matches_wire_path(self, path: &Path) -> bool {
        dunce::canonicalize(path)
            .ok()
            .filter(|canonical| executable_path(canonical) == Some(path))
            .and_then(|_| open_executable(path))
            .is_some_and(|(_, identity)| identity == self)
    }
}

fn open_executable(path: &Path) -> Option<(fs::File, ExecutableIdentity)> {
    let file = fs::File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return None;
    }
    let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    // SAFETY: `file` owns the handle and the API initializes `info` on success.
    let info = unsafe {
        if GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) == 0 {
            return None;
        }
        info.assume_init()
    };
    // Another hard link can put the same executable in a writable location
    // outside of its advertised directory.
    (info.nNumberOfLinks == 1 && (info.nFileIndexHigh != 0 || info.nFileIndexLow != 0)).then_some((
        file,
        ExecutableIdentity {
            volume: info.dwVolumeSerialNumber,
            index_high: info.nFileIndexHigh,
            index_low: info.nFileIndexLow,
        },
    ))
}

fn same_component(left: &OsStr, right: &OsStr) -> bool {
    let left: Vec<u16> = left.encode_wide().collect();
    let right: Vec<u16> = right.encode_wide().collect();
    let (Ok(left_len), Ok(right_len)) = (i32::try_from(left.len()), i32::try_from(right.len()))
    else {
        return false;
    };
    // SAFETY: the slices are valid for the specified lengths and outlive the call.
    unsafe {
        CompareStringOrdinal(left.as_ptr(), left_len, right.as_ptr(), right_len, 1) == CSTR_EQUAL
    }
}

fn contains_path(root: &Path, path: &Path) -> bool {
    let mut path = path.components();
    root.components().all(|root| {
        path.next()
            .is_some_and(|part| same_component(root.as_os_str(), part.as_os_str()))
    })
}

fn excludes_installation(root: &Path, exe: &Path) -> Option<()> {
    let root = local_path(root)?;
    if contains_path(root, exe) {
        return None;
    }
    match dunce::canonicalize(root) {
        Ok(real) => (!contains_path(local_path(&real)?, exe)).then_some(()),
        // Optional roots may be missing. An already existing executable cannot
        // be under one, and the lexical comparison above still guards its name.
        Err(err) if err.kind() == ErrorKind::NotFound => Some(()),
        Err(_) => None,
    }
}

pub(super) fn allows_installation(access: &WriteAccess, exe: &Path) -> Option<()> {
    let logical_cwd = access.server.cwd.to_abs_path().ok()?;
    let cwd = dunce::canonicalize(local_path(logical_cwd.as_path())?).ok()?;
    let cwd = local_path(&cwd)?;
    // Check both spellings so a project path through a junction cannot hide
    // either the logical Git root or a repository at the junction target.
    for cwd in [logical_cwd.as_path(), cwd] {
        excludes_installation(cwd, exe)?;
        if let Some(project) = codex_git_utils::get_git_repo_root(cwd) {
            excludes_installation(&project, exe)?;
        }
    }
    for root in &access.server.roots {
        excludes_installation(root.to_abs_path().ok()?.as_path(), exe)?;
    }
    for profile in std::iter::once(&access.server.profile).chain(&access.local) {
        let policy = profile.file_system_sandbox_policy();
        for cwd in [logical_cwd.as_path(), cwd] {
            let grants = policy
                .resolve_for_enforcement(cwd, FileSystemPolicyProjection::Native)
                .ok()?;
            if grants.has_full_disk_write_access
                || policy.can_write_local_path_with_cwd(exe, cwd)
                || policy.can_write_local_path_with_cwd(exe.parent()?, cwd)
            {
                return None;
            }
            // A grant over a parent is unsafe even when the file itself has a
            // carveout, since Windows replacement rights can come from a parent.
            for root in &grants.writable_roots {
                excludes_installation(root.root.as_path(), exe)?;
            }
        }
    }
    Some(())
}
