use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::Arc,
};

use super::{Dir, Entry, Info, Kind, LINK, LocalCapacityStats, check_readable, refused};

const FILE_SHARE_READ: u32 = 0x1;
const FILE_SHARE_WRITE: u32 = 0x2;
const FILE_SHARE_DELETE: u32 = 0x4;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// Every directory from the root to this one, held with read and write
/// sharing but without delete sharing. This is a best-effort guard, not a
/// race-safe boundary: trusted-root mode promises none, and denying write
/// sharing would only risk sharing violations on ordinary renames.
pub(super) struct Handle(Arc<Vec<File>>);

impl Handle {
    fn last(&self) -> &File {
        self.0.last().expect("a held directory")
    }
}

fn open_directory(path: &Path, follow: bool) -> io::Result<File> {
    let mut flags = FILE_FLAG_BACKUP_SEMANTICS;
    if !follow {
        flags |= FILE_FLAG_OPEN_REPARSE_POINT;
    }
    OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(flags)
        .open(path)
}

fn attributes(file: &File) -> io::Result<u32> {
    Ok(file.metadata()?.file_attributes())
}

/// Refuses when the held directory became a reparse point, as an empty
/// directory can, after it was opened.
fn check_intact(dir: &Dir) -> io::Result<()> {
    if attributes(dir.handle.last())? & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(refused(LINK));
    }
    Ok(())
}

pub(super) fn open_root(root: &Path) -> io::Result<Handle> {
    Ok(Handle(Arc::new(vec![open_directory(root, true)?])))
}

pub(super) fn open_root_nofollow(root: &Path) -> io::Result<Handle> {
    let dir = open_directory(root, false)?;
    let metadata = dir.metadata()?;
    if metadata.file_type().is_symlink()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err(refused(LINK));
    }
    if metadata.file_attributes() & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Err(io::Error::from(io::ErrorKind::NotADirectory));
    }
    Ok(Handle(Arc::new(vec![dir])))
}

pub(super) fn directory_identity(handle: &Handle) -> io::Result<(u64, u64)> {
    let (volume, index, _) = identity(handle.last())?;
    Ok((volume, index))
}

#[expect(
    unsafe_code,
    reason = "Win32 provides caller-available disk capacity via GetDiskFreeSpaceExW"
)]
pub(super) fn capacity_stats(dir: &Dir, canonical_path: &Path) -> io::Result<LocalCapacityStats> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    check_intact(dir)?;
    let (volume_serial, file_index, _) = identity(dir.handle.last())?;
    let wide: Vec<u16> = canonical_path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut caller_available_bytes: u64 = 0;
    let mut total_bytes: u64 = 0;
    let mut physical_free_bytes: u64 = 0;
    // SAFETY: `wide` is a live, NUL-terminated UTF-16 string and each out-pointer
    // refers to a valid, properly aligned local `u64`.
    if unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut caller_available_bytes,
            &mut total_bytes,
            &mut physical_free_bytes,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    check_intact(dir)?;
    // Re-verify that `canonical_path` still resolves (without following reparse
    // points) to the same held directory handle after querying capacity by path.
    let reopened = open_root_nofollow(canonical_path)?;
    if directory_identity(&reopened)? != (volume_serial, file_index) {
        return Err(refused(LINK));
    }
    crate::capacity::validate_reported_capacity_bytes(
        caller_available_bytes,
        total_bytes,
        physical_free_bytes,
    )
    .map_err(|reason| io::Error::new(io::ErrorKind::InvalidData, reason))?;
    let user_sid = current_token_user_sid()?;
    Ok(LocalCapacityStats {
        caller_available_bytes,
        total_bytes,
        physical_free_bytes,
        placement_identity: format!(
            "windows-vol:serial={volume_serial:08x}:index={file_index:016x}"
        ),
        account_identity: format!("windows:sid:{user_sid}"),
    })
}

/// Resolves the effective Windows security token's user SID string (honoring
/// thread impersonation when active, otherwise falling back to the process
/// token).
#[expect(
    unsafe_code,
    reason = "Win32 exposes the effective thread/process token user SID via OpenThreadToken, OpenProcessToken, GetTokenInformation, and ConvertSidToStringSidW"
)]
fn current_token_user_sid() -> io::Result<String> {
    use std::ptr;

    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_NO_TOKEN, HANDLE, LocalFree},
        Security::{
            Authorization::ConvertSidToStringSidW, GetTokenInformation, TOKEN_QUERY, TOKEN_USER,
            TokenUser,
        },
        System::Threading::{
            GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken,
        },
    };

    struct OwnedToken(HANDLE);
    impl Drop for OwnedToken {
        fn drop(&mut self) {
            // SAFETY: `self.0` is an open Win32 token handle owned exclusively by this guard.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    struct LocalSidString(*mut u16);
    impl Drop for LocalSidString {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by `ConvertSidToStringSidW` via `LocalAlloc`.
                unsafe {
                    let _ = LocalFree(self.0.cast());
                }
            }
        }
    }

    let mut raw_token: HANDLE = ptr::null_mut();
    // SAFETY: `GetCurrentThread()` returns a pseudo-handle; `raw_token` is a valid out-pointer.
    let opened_thread =
        unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut raw_token) };
    if opened_thread == 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_NO_TOKEN.cast_signed()) {
            return Err(err);
        }
        // SAFETY: `GetCurrentProcess()` returns a pseudo-handle; `raw_token` is a valid out-pointer.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    let token = OwnedToken(raw_token);

    let mut needed: u32 = 0;
    // SAFETY: Querying required buffer size with a null buffer and zero length is documented by Win32.
    let probe = unsafe { GetTokenInformation(token.0, TokenUser, ptr::null_mut(), 0, &mut needed) };
    if probe != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected zero-length TokenUser response",
        ));
    }
    let probe_err = io::Error::last_os_error();
    if probe_err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER.cast_signed()) {
        return Err(probe_err);
    }
    let min_bytes = size_of::<TOKEN_USER>();
    let needed_usize = usize::try_from(needed).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidData, "TokenUser buffer size overflow")
    })?;
    if needed_usize < min_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "TokenUser buffer smaller than header",
        ));
    }

    // Allocate as `Vec<usize>` so the buffer is properly aligned for `TOKEN_USER`.
    let word_count = needed_usize.div_ceil(size_of::<usize>());
    let mut buffer = vec![0_usize; word_count];
    let buffer_bytes = u32::try_from(word_count * size_of::<usize>()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "TokenUser buffer length overflow",
        )
    })?;
    let mut returned: u32 = 0;
    // SAFETY: `buffer` is valid for `buffer_bytes` writable bytes and aligned to `usize`,
    // which satisfies `TOKEN_USER` alignment.
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            buffer_bytes,
            &mut returned,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if usize::try_from(returned).unwrap_or(0) < min_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "truncated TokenUser response",
        ));
    }

    // SAFETY: `buffer` holds an initialized `TOKEN_USER` written by `GetTokenInformation`
    // and is aligned to at least `align_of::<TOKEN_USER>()`.
    let sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    if sid.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Windows token user SID was null",
        ));
    }

    let mut sid_wide: *mut u16 = ptr::null_mut();
    // SAFETY: `sid` points into `buffer` for the duration of this call and `sid_wide` is a valid out-pointer.
    if unsafe { ConvertSidToStringSidW(sid, &mut sid_wide) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if sid_wide.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Windows returned null SID string",
        ));
    }
    let sid_guard = LocalSidString(sid_wide);

    // Bounded scan for the NUL terminator (standard Windows string SIDs are well under 256 UTF-16 code units).
    const MAX_SID_WIDE_LEN: usize = 1024;
    let mut len = 0;
    while len < MAX_SID_WIDE_LEN {
        // SAFETY: `ConvertSidToStringSidW` returns a NUL-terminated UTF-16 string; we stop at the first 0.
        if unsafe { *sid_guard.0.add(len) } == 0 {
            break;
        }
        len += 1;
    }
    if len == 0 || len == MAX_SID_WIDE_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Windows returned an invalid SID string",
        ));
    }
    // SAFETY: `sid_guard.0` points to `len` initialized `u16` elements before the NUL terminator.
    let slice = unsafe { std::slice::from_raw_parts(sid_guard.0, len) };
    String::from_utf16(slice).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Windows SID string was not valid UTF-16",
        )
    })
}

pub(super) fn try_clone(handle: &Handle) -> io::Result<Handle> {
    Ok(Handle(Arc::clone(&handle.0)))
}

pub(super) fn child_dir(dir: &Dir, name: &str) -> io::Result<Option<Handle>> {
    let child = match open_directory(&dir.path.join(name), false) {
        Ok(child) => child,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let metadata = child.metadata()?;
    if metadata.file_type().is_symlink()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err(refused(LINK));
    }
    if metadata.file_attributes() & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Ok(None);
    }
    check_intact(dir)?;
    let mut chain = Vec::with_capacity(dir.handle.0.len() + 1);
    for held in dir.handle.0.iter() {
        chain.push(held.try_clone()?);
    }
    chain.push(child);
    Ok(Some(Handle(Arc::new(chain))))
}

pub(super) fn descend_at_once(
    _dir: &Dir,
    _components: &[&str],
) -> io::Result<Option<Option<Handle>>> {
    Ok(None)
}

pub(super) fn create_dir(dir: &Dir, name: &str) -> io::Result<bool> {
    check_intact(dir)?;
    let created = match std::fs::create_dir(dir.path.join(name)) {
        Ok(()) => true,
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => false,
        Err(err) => return Err(err),
    };
    check_intact(dir)?;
    Ok(created)
}

fn identity(file: &File) -> io::Result<(u64, u64, u64)> {
    let information = winapi_util::file::information(file)?;
    Ok((
        information.volume_serial_number(),
        information.file_index(),
        information.number_of_links(),
    ))
}

fn info_of(file: &File) -> io::Result<Info> {
    let metadata = file.metadata()?;
    let attributes = metadata.file_attributes();
    let kind = if metadata.file_type().is_symlink()
        || (attributes & FILE_ATTRIBUTE_DIRECTORY != 0
            && attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0)
    {
        Kind::Link
    } else if metadata.is_dir() {
        Kind::Dir
    } else if metadata.is_file() {
        Kind::File
    } else {
        Kind::Other
    };
    let (volume, index, links) = identity(file)?;
    Ok(Info {
        kind,
        len: metadata.len(),
        // Modification time is optional on filesystems that cannot supply it.
        modified: metadata.modified().ok(),
        links,
        identity: (volume, index),
    })
}

pub(super) fn open_read(dir: &Dir, name: &str) -> io::Result<Option<File>> {
    let path = dir.path.join(name);
    let file = match OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let info = info_of(&file)?;
    check_readable(&info)?;
    check_intact(dir)?;
    if attributes(&file)? & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return Ok(Some(file));
    }
    // Another kind of reparse point, such as a deduplicated or cloud
    // file, is read through its file system filter, and must be the same
    // file.
    let reopened = match File::open(&path) {
        Ok(reopened) => reopened,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let (volume, index, _) = identity(&reopened)?;
    if (volume, index) != info.identity {
        return Err(refused(LINK));
    }
    Ok(Some(reopened))
}

pub(super) fn info(dir: &Dir, name: &str) -> io::Result<Option<Info>> {
    let file = match OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir.path.join(name))
    {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let info = info_of(&file)?;
    check_intact(dir)?;
    Ok(Some(info))
}

pub(super) fn create_new(dir: &Dir, name: &str) -> io::Result<File> {
    let path = dir.path.join(name);
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)?;
    if let Err(err) = check_intact(dir) {
        drop(file);
        // Best-effort cleanup of the writability probe.
        let _ = std::fs::remove_file(&path);
        return Err(err);
    }
    Ok(file)
}

pub(super) fn open_or_create(dir: &Dir, name: &str) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir.path.join(name))?;
    let info = info_of(&file)?;
    check_readable(&info)?;
    check_intact(dir)?;
    Ok(file)
}

pub(super) fn rename(dir: &Dir, from: &str, to: &str) -> io::Result<()> {
    std::fs::rename(dir.path.join(from), dir.path.join(to))
}

#[expect(unsafe_code, reason = "Win32 provides the atomic no-replace rename")]
pub(super) fn rename_noreplace(dir: &Dir, from: &str, to: &str) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

    let from: Vec<u16> = dir
        .path
        .join(from)
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let to: Vec<u16> = dir
        .path
        .join(to)
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: both arguments are live, NUL-terminated UTF-16 strings.
    // Zero flags excludes MOVEFILE_REPLACE_EXISTING and COPY_ALLOWED:
    // an existing target fails atomically, with no link/unlink fallback.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn remove_file(dir: &Dir, name: &str) -> io::Result<()> {
    std::fs::remove_file(dir.path.join(name))
}

pub(super) fn remove_dir(dir: &Dir, name: &str) -> io::Result<()> {
    std::fs::remove_dir(dir.path.join(name))
}

/// Windows exposes no directory sync through the standard library; the
/// file system persists directory entries itself.
pub(super) fn sync(_handle: &Handle) -> io::Result<()> {
    Ok(())
}

pub(super) fn for_each_entry(
    dir: &Dir,
    mut visit: impl FnMut(Entry) -> io::Result<()>,
) -> io::Result<()> {
    for entry in std::fs::read_dir(&dir.path)? {
        let entry = entry?;
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        };
        let attributes = metadata.file_attributes();
        let kind = if metadata.file_type().is_symlink()
            || attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
                && attributes & FILE_ATTRIBUTE_DIRECTORY != 0
        {
            Kind::Link
        } else if metadata.is_dir() {
            Kind::Dir
        } else if metadata.is_file() {
            Kind::File
        } else {
            Kind::Other
        };
        visit(Entry {
            name: entry.file_name(),
            kind,
        })?;
    }
    check_intact(dir)
}

#[cfg(test)]
mod tests {
    use crate::local_fs::{check_single_component, is_refusal};

    #[test]
    fn remove_tree_skips_windows_aliases_and_cleans_other_entries() {
        let temp = tempfile::tempdir().unwrap();
        // Canonicalization gives a verbatim path so the fixture can create
        // a name ending in a dot without Windows stripping it.
        let root = temp.path().canonicalize().unwrap();
        let upload = root.join("upload");
        let nested = upload.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        let alias = nested.join("part.");
        let portable = nested.join("part");
        let sibling = upload.join("sibling");
        for path in [&alias, &portable, &sibling] {
            std::fs::write(path, b"fixture").unwrap();
        }

        let dir = crate::local_fs::Dir::open_root_nofollow(&root)
            .unwrap()
            .unwrap();
        dir.remove_tree("upload").unwrap();
        assert!(alias.is_file());
        assert!(!portable.exists());
        assert!(!sibling.exists());

        std::fs::remove_file(alias).unwrap();
        dir.remove_tree("upload").unwrap();
        assert!(!upload.exists());
    }

    #[test]
    fn check_single_component_rejects_windows_reserved_names_and_aliases() {
        for bad in [
            "C:",
            "C:foo",
            "file.txt:stream",
            ":$DATA",
            "a<b",
            "a>b",
            "a\"b",
            "a|b",
            "a?b",
            "a*b",
            "a\x01b",
            "a\x1fb",
            "CoN.txt",
            "NUL",
            "COM1",
            "lpt².log",
            "file.",
            "file ",
            "a\\b",
            "a/b",
            "..",
            ".",
            "",
        ] {
            let err = check_single_component(bad).unwrap_err();
            assert!(
                is_refusal(&err),
                "expected refusal for {bad:?}, got {err:?}"
            );
        }
        check_single_component("normal-file_1.bin").expect("ordinary filename accepted");
    }
}
