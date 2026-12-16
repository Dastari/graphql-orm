//! Root-relative filesystem access for local storage that never follows a
//! link below the root.
//!
//! Every operation starts from a handle on the configured root and reaches
//! its target one component at a time, relative to a directory handle it
//! already holds. No operation below the root uses a full path:
//!
//! - On Unix each directory is opened with `openat(O_DIRECTORY |
//!   O_NOFOLLOW)` relative to its parent's descriptor, and leaf operations
//!   are `*at` calls on the parent descriptor (`openat(O_NOFOLLOW)`,
//!   `renameat`, `linkat`, `unlinkat`, `mkdirat`, `fstatat` without
//!   following). On Linux a directory chain is resolved in one
//!   `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)` call where the kernel
//!   supports it. A directory replaced by a link after it was opened is
//!   never entered: the operation keeps using the descriptor it holds.
//! - Windows is available only through explicit trusted-root construction.
//!   It retains path-based operations and best-effort reparse checks; it does
//!   not promise a race-safe link boundary. The host must prevent concurrent
//!   mutation of the complete tree. Conditional creation uses a no-replace
//!   rename and never creates hard links.
//!
//! The configured root itself is opened by its path and may be a link: the
//! host chose it.
//!
//! A refused entry is reported as an [`io::Error`] carrying [`Refused`],
//! which callers map to `StorageError::InvalidStorageKey`; see
//! [`is_refusal`].

use std::{
    ffi::OsString,
    fmt,
    fs::File,
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Why an entry below the root was refused.
#[derive(Debug)]
pub(crate) struct Refused(&'static str);

impl fmt::Display for Refused {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for Refused {}

/// A refusal of a link, or of a file with more than one hard link.
pub(crate) fn refused(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, Refused(reason))
}

/// Whether `error` is a refusal from this module.
pub(crate) fn is_refusal(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|inner| inner.is::<Refused>())
}

/// A no-replace publication that may have left the key published although the
/// call failed: the temporary unlink and its retry failed and the rollback
/// could not remove the published entry either.
#[derive(Debug)]
struct OutcomeUnknown(String);

impl fmt::Display for OutcomeUnknown {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for OutcomeUnknown {}

/// An I/O error reporting a publication whose outcome is unknown.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn outcome_unknown(message: String) -> io::Error {
    io::Error::other(OutcomeUnknown(message))
}

/// Whether `error` reports a publication whose outcome is unknown, so a retry
/// must not replay it.
pub(crate) fn is_outcome_unknown(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.is::<OutcomeUnknown>())
}

const LINK: &str = "local storage refuses filesystem links below its root";
const HARD_LINK: &str = "local storage refuses files with more than one hard link";
const COMPONENT: &str = "local storage refuses invalid directory entry names";

#[cfg(any(windows, test))]
fn check_windows_component(name: &str) -> io::Result<()> {
    if crate::blob::is_portable_component(name) {
        Ok(())
    } else {
        Err(refused(COMPONENT))
    }
}

/// Refuses any entry name that is not a single relative filename component.
///
/// Rejects empty names, `.`, `..`, path separators (`/` and `\`), and NUL bytes
/// so directory-relative operations can never traverse outside the held handle.
/// On Windows, also refuses devices, trailing dots and spaces, and characters
/// forbidden by [`crate::validate_portable_blob_key`].
fn check_single_component(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(refused(COMPONENT));
    }
    #[cfg(windows)]
    check_windows_component(name)?;
    Ok(())
}

/// The kind of a directory entry, never following a link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    File,
    Dir,
    /// A symbolic link, or on Windows any name-surrogate reparse point
    /// (junction, mount point) or reparse-point directory.
    Link,
    /// A FIFO, socket, device or anything else.
    Other,
}

/// What a directory entry is, inspected without following it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Info {
    pub(crate) kind: Kind,
    pub(crate) len: u64,
    pub(crate) modified: Option<SystemTime>,
    /// Hard links to a file.
    pub(crate) links: u64,
    /// The file's identity on its volume: device and inode on Unix, volume
    /// serial and file index on Windows.
    pub(crate) identity: (u64, u64),
}

/// One entry of a directory.
pub(crate) struct Entry {
    pub(crate) name: OsString,
    pub(crate) kind: Kind,
}

/// Observed filesystem capacity and placement facts for an opened local root.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LocalCapacityStats {
    pub(crate) caller_available_bytes: u64,
    pub(crate) total_bytes: u64,
    pub(crate) physical_free_bytes: u64,
    pub(crate) placement_identity: String,
    pub(crate) account_identity: String,
}

/// A directory at or below the root, held open.
pub(crate) struct Dir {
    path: PathBuf,
    handle: sys::Handle,
}

impl fmt::Debug for Dir {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Dir")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Dir {
    /// Opens the configured root, following it if it is a link. Returns
    /// `None` when it does not exist.
    pub(crate) fn open_root(root: &Path) -> io::Result<Option<Self>> {
        #[cfg(test)]
        crate::local::async_poll_guard::assert_off_async_worker("Dir::open_root");
        match sys::open_root(root) {
            Ok(handle) => Ok(Some(Self {
                path: root.to_path_buf(),
                handle,
            })),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Opens the configured root without following a symbolic link or reparse
    /// point at the root itself. Returns `None` when it does not exist, and a
    /// refusal (`is_refusal`) when the root is a link.
    pub(crate) fn open_root_nofollow(root: &Path) -> io::Result<Option<Self>> {
        #[cfg(test)]
        crate::local::async_poll_guard::assert_off_async_worker("Dir::open_root_nofollow");
        match sys::open_root_nofollow(root) {
            Ok(handle) => Ok(Some(Self {
                path: root.to_path_buf(),
                handle,
            })),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// The directory's path, for diagnostics and tracing only.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// The path of the entry `name` in this directory, for diagnostics only.
    pub(crate) fn child_path(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    /// Opens the child directory `name`, or `None` when it does not exist or
    /// is not a directory. A link is refused.
    pub(crate) fn child_dir(&self, name: &str) -> io::Result<Option<Self>> {
        check_single_component(name)?;
        Ok(sys::child_dir(self, name)?.map(|handle| Self {
            path: self.path.join(name),
            handle,
        }))
    }

    /// Opens the directory `components` below this one, or `None` when one
    /// of them does not exist or is not a directory. A link anywhere on the
    /// way is refused.
    pub(crate) fn descend(&self, components: &[&str]) -> io::Result<Option<Self>> {
        if components.is_empty() {
            return Ok(Some(self.try_clone()?));
        }
        for name in components {
            check_single_component(name)?;
        }
        if let Some(found) = sys::descend_at_once(self, components)? {
            return Ok(found.map(|handle| Self {
                path: components
                    .iter()
                    .fold(self.path.clone(), |path, name| path.join(name)),
                handle,
            }));
        }
        let mut current = match self.child_dir(components[0])? {
            Some(dir) => dir,
            None => return Ok(None),
        };
        for name in &components[1..] {
            current = match current.child_dir(name)? {
                Some(dir) => dir,
                None => return Ok(None),
            };
        }
        Ok(Some(current))
    }

    /// Another handle on this directory.
    pub(crate) fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            path: self.path.clone(),
            handle: sys::try_clone(&self.handle)?,
        })
    }

    /// Returns this directory's stable volume/file identity.
    pub(crate) fn identity(&self) -> io::Result<(u64, u64)> {
        sys::directory_identity(&self.handle)
    }

    /// Queries caller-available capacity and volume/account placement facts on
    /// this held directory handle.
    pub(crate) fn capacity_stats(&self, canonical_path: &Path) -> io::Result<LocalCapacityStats> {
        sys::capacity_stats(self, canonical_path)
    }

    /// Compares identities obtained from two opened child directory handles.
    pub(crate) fn same_child_directory(&self, first: &str, second: &str) -> io::Result<bool> {
        let (Some(first), Some(second)) = (self.child_dir(first)?, self.child_dir(second)?) else {
            return Ok(false);
        };
        Ok(sys::directory_identity(&first.handle)? == sys::directory_identity(&second.handle)?)
    }

    /// Creates the child directory `name`. Returns `false` when an entry of
    /// that name already exists.
    pub(crate) fn create_dir(&self, name: &str) -> io::Result<bool> {
        check_single_component(name)?;
        sys::create_dir(self, name)
    }

    /// Opens the regular file `name` for reading, or `None` when it does not
    /// exist. A link, or a file with more than one hard link, is refused; a
    /// directory, FIFO, socket or device is an error.
    pub(crate) fn open_read(&self, name: &str) -> io::Result<Option<File>> {
        check_single_component(name)?;
        sys::open_read(self, name)
    }

    /// What the entry `name` is, or `None` when it does not exist.
    pub(crate) fn info(&self, name: &str) -> io::Result<Option<Info>> {
        check_single_component(name)?;
        sys::info(self, name)
    }

    /// Creates the new file `name` for writing; an existing entry, link or
    /// not, is an error.
    pub(crate) fn create_new(&self, name: &str) -> io::Result<File> {
        check_single_component(name)?;
        sys::create_new(self, name)
    }

    /// Opens or creates the file `name` for reading and writing, without
    /// truncating it. Links, hard-linked files, and non-regular files are
    /// refused.
    pub(crate) fn open_or_create(&self, name: &str) -> io::Result<File> {
        check_single_component(name)?;
        sys::open_or_create(self, name)
    }

    /// Renames `from` to `to` in this directory, replacing `to`.
    pub(crate) fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        check_single_component(from)?;
        check_single_component(to)?;
        sys::rename(self, from, to)
    }

    /// Renames `from` to `to` in this directory unless `to` exists, which
    /// fails with [`io::ErrorKind::AlreadyExists`].
    ///
    /// Linux and Apple platforms rename without replacing in one call
    /// (`RENAME_NOREPLACE`, `RENAME_EXCL`), so `to` never has a second hard
    /// link. Elsewhere, or on a file system that refuses that flag, `from` is
    /// linked at `to` and then unlinked. Unlink is retried once; persistent
    /// failure rolls back the matching published inode and returns an error.
    /// Success is never reported while both names remain. Windows uses an
    /// atomic no-replace rename.
    pub(crate) fn rename_noreplace(&self, from: &str, to: &str) -> io::Result<()> {
        check_single_component(from)?;
        check_single_component(to)?;
        sys::rename_noreplace(self, from, to)
    }

    /// Removes the file or link `name`.
    pub(crate) fn remove_file(&self, name: &str) -> io::Result<()> {
        check_single_component(name)?;
        sys::remove_file(self, name)
    }

    /// Removes the empty directory `name`.
    pub(crate) fn remove_dir(&self, name: &str) -> io::Result<()> {
        check_single_component(name)?;
        sys::remove_dir(self, name)
    }

    /// Removes an upload directory without following links. Windows cleanup
    /// leaves refused entries and their containing directories in place.
    pub(crate) fn remove_tree(&self, name: &str) -> io::Result<()> {
        self.remove_tree_entry(name).map(|_| ())
    }

    /// Returns whether the entry is gone after cleanup.
    fn remove_tree_entry(&self, name: &str) -> io::Result<bool> {
        let Some(child) = self.child_dir(name)? else {
            return match self.info(name)? {
                None => Ok(true),
                Some(_) => self.remove_file(name).map(|()| true),
            };
        };
        let mut empty = true;
        for entry in child.entries()? {
            let name = entry.name.to_str();
            if cfg!(windows) && name.is_none_or(|name| !crate::blob::is_portable_component(name)) {
                empty = false;
                continue;
            }
            let Some(entry_name) = name else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "entry name is not valid Unicode",
                ));
            };
            match entry.kind {
                Kind::Dir => empty &= child.remove_tree_entry(entry_name)?,
                _ => match child.remove_file(entry_name) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err),
                },
            }
        }
        drop(child);
        if !empty {
            return Ok(false);
        }
        match self.remove_dir(name) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(true),
            result => result.map(|()| true),
        }
    }

    /// Makes entry changes in this directory durable.
    pub(crate) fn sync(&self) -> io::Result<()> {
        sys::sync(&self.handle)
    }

    /// The entries of this directory, without `.` and `..`, in no order.
    pub(crate) fn entries(&self) -> io::Result<Vec<Entry>> {
        let mut entries = Vec::new();
        self.for_each_entry(|entry| {
            entries.push(entry);
            Ok(())
        })?;
        Ok(entries)
    }

    /// Calls `visit` with each entry of this directory, without `.` and
    /// `..`, in no order, holding one entry at a time.
    pub(crate) fn for_each_entry(
        &self,
        visit: impl FnMut(Entry) -> io::Result<()>,
    ) -> io::Result<()> {
        sys::for_each_entry(self, visit)
    }
}

/// Whether `info` is a file a read may open: a regular file with one hard
/// link.
fn check_readable(info: &Info) -> io::Result<()> {
    match info.kind {
        Kind::Link => Err(refused(LINK)),
        Kind::File if info.links > 1 => Err(refused(HARD_LINK)),
        Kind::File => Ok(()),
        Kind::Dir => Err(io::Error::from(io::ErrorKind::IsADirectory)),
        Kind::Other => Err(io::Error::from(io::ErrorKind::InvalidInput)),
    }
}

#[cfg(unix)]
#[path = "local_fs/unix.rs"]
mod sys;

#[cfg(windows)]
#[path = "local_fs/windows.rs"]
mod sys;

#[cfg(not(any(unix, windows)))]
compile_error!("local storage supports Unix and Windows targets only");
