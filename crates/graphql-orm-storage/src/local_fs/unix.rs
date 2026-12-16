use std::{
    ffi::OsString,
    fs::File,
    io,
    os::{
        fd::{AsFd, OwnedFd},
        unix::ffi::OsStringExt,
    },
    path::Path,
    time::{Duration, SystemTime},
};

use rustix::{
    fs::{self as rfs, AtFlags, FileType, Mode, OFlags},
    io::Errno,
};

#[cfg(test)]
use std::collections::VecDeque;

use super::{
    Dir, Entry, Info, Kind, LINK, LocalCapacityStats, check_readable, outcome_unknown, refused,
};

pub(super) struct Handle(OwnedFd);

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

fn fd(dir: &Dir) -> std::os::fd::BorrowedFd<'_> {
    dir.handle.0.as_fd()
}

pub(super) fn open_root(root: &Path) -> io::Result<Handle> {
    rfs::open(
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map(Handle)
    .map_err(io::Error::from)
}

pub(super) fn open_root_nofollow(root: &Path) -> io::Result<Handle> {
    match rfs::open(root, DIRECTORY, Mode::empty()) {
        Ok(handle) => Ok(Handle(handle)),
        Err(Errno::LOOP) => Err(refused(LINK)),
        Err(Errno::NOTDIR)
            if std::fs::symlink_metadata(root)
                .is_ok_and(|metadata| metadata.file_type().is_symlink()) =>
        {
            Err(refused(LINK))
        }
        Err(errno) => Err(errno.into()),
    }
}

pub(super) fn directory_identity(handle: &Handle) -> io::Result<(u64, u64)> {
    let info = from_stat(&rfs::fstat(&handle.0)?);
    Ok(info.identity)
}

/// Queries non-privileged filesystem capacity on the held root descriptor via
/// `fstatvfs` (`f_bavail * f_frsize`, excluding root-reserved blocks and kept
/// distinct from `f_bfree`).
///
/// This does **not** query per-user or per-group `quotactl` disk quotas.
#[allow(
    clippy::cast_sign_loss,
    clippy::cast_possible_truncation,
    clippy::unnecessary_cast,
    clippy::useless_conversion
)]
pub(super) fn capacity_stats(dir: &Dir, _canonical_path: &Path) -> io::Result<LocalCapacityStats> {
    let stat = rfs::fstat(&dir.handle.0)?;
    let vfs = rfs::fstatvfs(&dir.handle.0)?;
    let (caller_available_bytes, total_bytes, physical_free_bytes) = compute_statvfs_bytes(
        vfs.f_bavail as u64,
        vfs.f_bfree as u64,
        vfs.f_blocks as u64,
        vfs.f_frsize as u64,
        vfs.f_bsize as u64,
    )?;
    let euid = rustix::process::geteuid().as_raw();
    let egid = rustix::process::getegid().as_raw();
    Ok(LocalCapacityStats {
        caller_available_bytes,
        total_bytes,
        physical_free_bytes,
        placement_identity: format!(
            "unix-fs:dev={}:fsid={}:ino={}",
            stat.st_dev as u64, vfs.f_fsid as u64, stat.st_ino as u64
        ),
        account_identity: format!("unix:euid={euid}:egid={egid}"),
    })
}

fn compute_statvfs_bytes(
    f_bavail: u64,
    f_bfree: u64,
    f_blocks: u64,
    f_frsize: u64,
    f_bsize: u64,
) -> io::Result<(u64, u64, u64)> {
    let unit = if f_frsize > 0 { f_frsize } else { f_bsize };
    if unit == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "filesystem reported zero block size",
        ));
    }
    let caller_available_bytes = f_bavail.checked_mul(unit).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "caller-available filesystem capacity overflow",
        )
    })?;
    let total_bytes = f_blocks.checked_mul(unit).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "total filesystem capacity overflow",
        )
    })?;
    let physical_free_bytes = f_bfree.checked_mul(unit).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "physical free filesystem capacity overflow",
        )
    })?;
    crate::capacity::validate_reported_capacity_bytes(
        caller_available_bytes,
        total_bytes,
        physical_free_bytes,
    )
    .map_err(|reason| io::Error::new(io::ErrorKind::InvalidData, reason))?;
    Ok((caller_available_bytes, total_bytes, physical_free_bytes))
}

pub(super) fn try_clone(handle: &Handle) -> io::Result<Handle> {
    handle.0.try_clone().map(Handle)
}

/// Whether `name` in `dir` is a symbolic link.
fn is_symlink(dir: &Dir, name: &str) -> bool {
    rfs::statat(fd(dir), name, AtFlags::SYMLINK_NOFOLLOW)
        .is_ok_and(|stat| FileType::from_raw_mode(stat.st_mode) == FileType::Symlink)
}

pub(super) fn child_dir(dir: &Dir, name: &str) -> io::Result<Option<Handle>> {
    match rfs::openat(fd(dir), name, DIRECTORY, Mode::empty()) {
        Ok(handle) => Ok(Some(Handle(handle))),
        Err(Errno::NOENT) => Ok(None),
        Err(Errno::LOOP) => Err(refused(LINK)),
        Err(Errno::NOTDIR) if is_symlink(dir, name) => Err(refused(LINK)),
        Err(Errno::NOTDIR) => Ok(None),
        Err(errno) => Err(errno.into()),
    }
}

/// Resolves `components` below `dir` in one `openat2` call that refuses
/// every link and any escape from `dir`. Returns `None` when the kernel
/// cannot do that, so the caller walks the components one at a time.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn descend_at_once(
    dir: &Dir,
    components: &[&str],
) -> io::Result<Option<Option<Handle>>> {
    use std::sync::atomic::{AtomicBool, Ordering};

    use rustix::fs::ResolveFlags;

    static UNAVAILABLE: AtomicBool = AtomicBool::new(false);
    if UNAVAILABLE.load(Ordering::Relaxed) {
        return Ok(None);
    }
    let joined = components.join("/");
    match rfs::openat2(
        fd(dir),
        joined.as_str(),
        DIRECTORY,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
    ) {
        Ok(handle) => Ok(Some(Some(Handle(handle)))),
        Err(Errno::NOENT) => Ok(Some(None)),
        // A link as the last component is reported as not a directory
        // under `O_NOFOLLOW`: walk, which tells a link from a file.
        Err(Errno::NOTDIR) => Ok(None),
        Err(Errno::LOOP | Errno::XDEV) => Err(refused(LINK)),
        // No `openat2`, or a sandbox that refuses it.
        Err(Errno::NOSYS | Errno::PERM) => {
            UNAVAILABLE.store(true, Ordering::Relaxed);
            Ok(None)
        }
        // A rename race the kernel detected, or flags it does not know:
        // walk instead.
        Err(Errno::AGAIN | Errno::INVAL | Errno::TOOBIG) => Ok(None),
        Err(errno) => Err(errno.into()),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(super) fn descend_at_once(
    _dir: &Dir,
    _components: &[&str],
) -> io::Result<Option<Option<Handle>>> {
    Ok(None)
}

pub(super) fn create_dir(dir: &Dir, name: &str) -> io::Result<bool> {
    match rfs::mkdirat(fd(dir), name, Mode::from_raw_mode(0o777)) {
        Ok(()) => Ok(true),
        Err(Errno::EXIST) => Ok(false),
        Err(errno) => Err(errno.into()),
    }
}

pub(super) fn open_read(dir: &Dir, name: &str) -> io::Result<Option<File>> {
    // `O_NONBLOCK` keeps a FIFO from blocking the open; it is refused
    // below. It does not affect reads of a regular file.
    let flags =
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    let handle = match rfs::openat(fd(dir), name, flags, Mode::empty()) {
        Ok(handle) => handle,
        Err(Errno::NOENT) => return Ok(None),
        Err(Errno::LOOP) => return Err(refused(LINK)),
        Err(Errno::NXIO) => return Err(io::Error::from(io::ErrorKind::InvalidInput)),
        Err(errno) => return Err(errno.into()),
    };
    check_readable(&from_stat(&rfs::fstat(&handle)?))?;
    Ok(Some(File::from(handle)))
}

pub(super) fn info(dir: &Dir, name: &str) -> io::Result<Option<Info>> {
    match rfs::statat(fd(dir), name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(from_stat(&stat))),
        Err(Errno::NOENT | Errno::NOTDIR) => Ok(None),
        Err(errno) => Err(errno.into()),
    }
}

pub(super) fn create_new(dir: &Dir, name: &str) -> io::Result<File> {
    rfs::openat(
        fd(dir),
        name,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o666),
    )
    .map(File::from)
    .map_err(io::Error::from)
}

pub(super) fn open_or_create(dir: &Dir, name: &str) -> io::Result<File> {
    // `O_NONBLOCK` keeps a pre-planted FIFO from blocking the open; non-regular
    // files and hard-linked files are refused below via `fstat`.
    let flags = OFlags::RDWR
        | OFlags::CREATE
        | OFlags::NOFOLLOW
        | OFlags::NONBLOCK
        | OFlags::NOCTTY
        | OFlags::CLOEXEC;
    let handle = match rfs::openat(fd(dir), name, flags, Mode::from_raw_mode(0o666)) {
        Ok(handle) => handle,
        Err(Errno::LOOP) => return Err(refused(LINK)),
        Err(Errno::NXIO) => return Err(io::Error::from(io::ErrorKind::InvalidInput)),
        Err(errno) => return Err(errno.into()),
    };
    check_readable(&from_stat(&rfs::fstat(&handle)?))?;
    Ok(File::from(handle))
}

pub(super) fn rename(dir: &Dir, from: &str, to: &str) -> io::Result<()> {
    rfs::renameat(fd(dir), from, fd(dir), to).map_err(io::Error::from)
}

pub(super) fn rename_noreplace(dir: &Dir, from: &str, to: &str) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    match rfs::renameat_with(fd(dir), from, fd(dir), to, rfs::RenameFlags::NOREPLACE) {
        Ok(()) => return Ok(()),
        Err(Errno::EXIST) => return Err(io::Error::from(io::ErrorKind::AlreadyExists)),
        // The file system cannot rename without replacing: link instead.
        Err(Errno::INVAL | Errno::NOSYS | Errno::NOTSUP) => {}
        Err(errno) => return Err(errno.into()),
    }
    link_noreplace(dir, from, to)
}

fn link_noreplace(dir: &Dir, from: &str, to: &str) -> io::Result<()> {
    // Retain the source inode while checking a rollback candidate. A
    // replacement at the destination must never be removed as ours.
    let source = rfs::openat(
        fd(dir),
        from,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let identity = from_stat(&rfs::fstat(&source)?).identity;
    match rfs::linkat(fd(dir), from, fd(dir), to, AtFlags::empty()) {
        Ok(()) => {}
        Err(Errno::EXIST) => return Err(io::Error::from(io::ErrorKind::AlreadyExists)),
        Err(errno) => return Err(errno.into()),
    }
    if let Err(first) = unlink_temp(dir, from) {
        match unlink_temp(dir, from) {
            Ok(()) => {}
            // The temporary file is already gone, so the publication is
            // complete.
            Err(second) if second.kind() == io::ErrorKind::NotFound => {}
            Err(second) => {
                return Err(match rollback_link(dir, to, identity) {
                    Ok(()) => second,
                    Err(Rollback::Changed) => io::Error::other(format!(
                        "temporary unlink failed ({first}; {second}); publication rollback failed: publication identity changed before rollback"
                    )),
                    // The published entry may remain: the outcome is
                    // unknown and must not be retried.
                    Err(Rollback::Failed(rollback)) => outcome_unknown(format!(
                        "temporary unlink failed ({first}; {second}); publication rollback failed: {rollback}"
                    )),
                });
            }
        }
    }
    Ok(())
}

enum Rollback {
    /// Another file now holds the name; it is not ours to remove.
    Changed,
    Failed(io::Error),
}

fn rollback_link(dir: &Dir, name: &str, identity: (u64, u64)) -> Result<(), Rollback> {
    #[cfg(test)]
    if let Some(hook) = BEFORE_ROLLBACK.with(std::cell::Cell::get) {
        hook(dir, name);
    }
    #[cfg(test)]
    if ROLLBACK_FAILS.with(std::cell::Cell::get) {
        return Err(Rollback::Failed(io::Error::from(
            io::ErrorKind::PermissionDenied,
        )));
    }
    match info(dir, name).map_err(Rollback::Failed)? {
        None => Ok(()),
        Some(found) if found.identity == identity => {
            remove_file(dir, name).map_err(Rollback::Failed)
        }
        Some(_) => Err(Rollback::Changed),
    }
}

#[cfg(test)]
type UnlinkFaults = std::cell::RefCell<VecDeque<io::ErrorKind>>;

#[cfg(test)]
type RollbackHook = fn(&Dir, &str);

#[cfg(test)]
std::thread_local! {
    /// Injected failures for the next temporary unlinks, one per call.
    static UNLINK_FAULTS: UnlinkFaults = const { UnlinkFaults::new(VecDeque::new()) };
    /// Runs after the temporary unlink fails twice, before the rollback.
    static BEFORE_ROLLBACK: std::cell::Cell<Option<RollbackHook>> =
        const { std::cell::Cell::new(None) };
    static ROLLBACK_FAILS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn unlink_temp(dir: &Dir, name: &str) -> io::Result<()> {
    #[cfg(test)]
    if let Some(kind) = UNLINK_FAULTS.with(|faults| faults.borrow_mut().pop_front()) {
        return Err(io::Error::from(kind));
    }
    rfs::unlinkat(fd(dir), name, AtFlags::empty()).map_err(io::Error::from)
}

pub(super) fn remove_file(dir: &Dir, name: &str) -> io::Result<()> {
    rfs::unlinkat(fd(dir), name, AtFlags::empty()).map_err(io::Error::from)
}

pub(super) fn remove_dir(dir: &Dir, name: &str) -> io::Result<()> {
    rfs::unlinkat(fd(dir), name, AtFlags::REMOVEDIR).map_err(io::Error::from)
}

pub(super) fn sync(handle: &Handle) -> io::Result<()> {
    rfs::fsync(&handle.0).map_err(io::Error::from)
}

pub(super) fn for_each_entry(
    dir: &Dir,
    mut visit: impl FnMut(Entry) -> io::Result<()>,
) -> io::Result<()> {
    let mut entries = rfs::Dir::read_from(fd(dir))?;
    while let Some(entry) = entries.read() {
        let entry = entry?;
        let name = entry.file_name().to_bytes();
        if name == b"." || name == b".." {
            continue;
        }
        let name = OsString::from_vec(name.to_vec());
        let kind = match entry.file_type() {
            FileType::Unknown => match name
                .to_str()
                .map(|name| rfs::statat(fd(dir), name, AtFlags::SYMLINK_NOFOLLOW))
            {
                Some(Ok(stat)) => kind(FileType::from_raw_mode(stat.st_mode)),
                Some(Err(Errno::NOENT)) => continue,
                Some(Err(errno)) => return Err(errno.into()),
                None => Kind::Other,
            },
            file_type => kind(file_type),
        };
        visit(Entry { name, kind })?;
    }
    Ok(())
}

fn kind(file_type: FileType) -> Kind {
    match file_type {
        FileType::RegularFile => Kind::File,
        FileType::Directory => Kind::Dir,
        FileType::Symlink => Kind::Link,
        _ => Kind::Other,
    }
}

// The field types of `stat` differ between targets.
#[allow(
    clippy::cast_sign_loss,
    clippy::cast_possible_truncation,
    clippy::unnecessary_cast,
    clippy::useless_conversion
)]
fn from_stat(stat: &rfs::Stat) -> Info {
    let seconds = stat.st_mtime as i64;
    let nanos = stat.st_mtime_nsec as u32;
    let modified = if seconds >= 0 {
        SystemTime::UNIX_EPOCH.checked_add(Duration::new(seconds as u64, nanos))
    } else {
        SystemTime::UNIX_EPOCH
            .checked_sub(Duration::from_secs(seconds.unsigned_abs()))
            .and_then(|time| time.checked_add(Duration::from_nanos(u64::from(nanos))))
    };
    Info {
        kind: kind(FileType::from_raw_mode(stat.st_mode)),
        len: stat.st_size as u64,
        modified,
        links: stat.st_nlink as u64,
        identity: (stat.st_dev as u64, stat.st_ino as u64),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_fs::is_outcome_unknown;

    #[test]
    fn directory_identity_uses_opened_handles_and_refuses_links() {
        let temp = tempfile::tempdir().unwrap();
        let dir = Dir::open_root(temp.path()).unwrap().unwrap();
        dir.create_dir("a").unwrap();
        dir.create_dir("b").unwrap();
        assert!(dir.same_child_directory("a", "a").unwrap());
        assert!(!dir.same_child_directory("a", "b").unwrap());
        std::os::unix::fs::symlink(temp.path().join("a"), temp.path().join("alias")).unwrap();
        assert!(dir.same_child_directory("a", "alias").is_err());
    }

    fn fail_unlinks(kinds: &[io::ErrorKind]) {
        UNLINK_FAULTS.with(|faults| faults.borrow_mut().extend(kinds.iter().copied()));
    }

    #[test]
    fn fallback_retries_temp_unlink() {
        let temp = tempfile::tempdir().unwrap();
        let dir = Dir::open_root(temp.path()).unwrap().unwrap();
        dir.create_new("temp").unwrap();
        fail_unlinks(&[io::ErrorKind::PermissionDenied]);
        link_noreplace(&dir, "temp", "published").unwrap();
        assert!(dir.info("temp").unwrap().is_none());
        assert_eq!(dir.info("published").unwrap().unwrap().links, 1);
    }

    #[test]
    fn fallback_treats_a_missing_temp_on_retry_as_published() {
        let temp = tempfile::tempdir().unwrap();
        let dir = Dir::open_root(temp.path()).unwrap().unwrap();
        dir.create_new("temp").unwrap();
        // The first unlink fails; the retry reports the temp already gone.
        fail_unlinks(&[io::ErrorKind::PermissionDenied, io::ErrorKind::NotFound]);
        link_noreplace(&dir, "temp", "published").unwrap();
        assert!(dir.info("published").unwrap().is_some());
    }

    #[test]
    fn fallback_rolls_back_when_temp_unlink_keeps_failing() {
        let temp = tempfile::tempdir().unwrap();
        let dir = Dir::open_root(temp.path()).unwrap().unwrap();
        dir.create_new("temp").unwrap();
        fail_unlinks(&[io::ErrorKind::PermissionDenied; 2]);
        let error = link_noreplace(&dir, "temp", "published").unwrap_err();
        // Rolled back: nothing was published, so the failure is plain.
        assert!(!is_outcome_unknown(&error));
        assert!(dir.info("published").unwrap().is_none());
        assert_eq!(dir.info("temp").unwrap().unwrap().links, 1);
    }

    #[test]
    fn fallback_reports_an_unknown_outcome_when_rollback_fails() {
        let temp = tempfile::tempdir().unwrap();
        let dir = Dir::open_root(temp.path()).unwrap().unwrap();
        dir.create_new("temp").unwrap();
        fail_unlinks(&[io::ErrorKind::PermissionDenied; 2]);
        ROLLBACK_FAILS.with(|fails| fails.set(true));
        let error = link_noreplace(&dir, "temp", "published").unwrap_err();
        ROLLBACK_FAILS.with(|fails| fails.set(false));
        assert!(is_outcome_unknown(&error));
        // The published entry remains, so a retry must not replay it.
        assert!(dir.info("published").unwrap().is_some());
    }

    #[test]
    fn fallback_does_not_mark_a_replaced_publication_unknown() {
        let temp = tempfile::tempdir().unwrap();
        let dir = Dir::open_root(temp.path()).unwrap().unwrap();
        dir.create_new("temp").unwrap();
        fail_unlinks(&[io::ErrorKind::PermissionDenied; 2]);
        BEFORE_ROLLBACK.with(|hook| {
            hook.set(Some(|dir, name| {
                remove_file(dir, name).unwrap();
                dir.create_new(name).unwrap();
            }));
        });
        let error = link_noreplace(&dir, "temp", "published").unwrap_err();
        BEFORE_ROLLBACK.with(|hook| hook.set(None));
        assert!(!is_outcome_unknown(&error));
        assert!(error.to_string().contains("identity changed"));
    }

    #[test]
    fn dir_methods_reject_multi_component_and_traversal_names() {
        let temp = tempfile::tempdir().unwrap();
        let dir = Dir::open_root(temp.path()).unwrap().unwrap();
        for bad in [
            "",
            ".",
            "..",
            "../escape",
            "a/b",
            "/etc/passwd",
            "a\\b",
            "bad\0name",
        ] {
            assert!(crate::local_fs::is_refusal(
                &dir.open_read(bad).unwrap_err()
            ));
            assert!(crate::local_fs::is_refusal(
                &dir.remove_file(bad).unwrap_err()
            ));
            assert!(crate::local_fs::is_refusal(
                &dir.child_dir(bad).unwrap_err()
            ));
            assert!(crate::local_fs::is_refusal(
                &dir.open_or_create(bad).unwrap_err()
            ));
            assert!(crate::local_fs::is_refusal(&dir.info(bad).unwrap_err()));
        }
    }

    #[test]
    fn open_root_nofollow_refuses_symlink_root_atomically() {
        let real = tempfile::tempdir().unwrap();
        let holder = tempfile::tempdir().unwrap();
        let link = holder.path().join("linked-root");
        std::os::unix::fs::symlink(real.path(), &link).unwrap();
        let err = Dir::open_root_nofollow(&link).unwrap_err();
        assert!(crate::local_fs::is_refusal(&err), "{err:?}");
        assert!(Dir::open_root_nofollow(real.path()).unwrap().is_some());
        assert!(
            Dir::open_root_nofollow(&holder.path().join("missing"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn windows_component_check_refuses_reserved_names_and_aliases() {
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
        ] {
            let err = crate::local_fs::check_windows_component(bad).unwrap_err();
            assert!(crate::local_fs::is_refusal(&err), "{bad:?}: {err:?}");
        }
        crate::local_fs::check_windows_component("normal-file_1.bin").unwrap();
    }

    #[test]
    fn statvfs_math_keeps_caller_available_distinct_from_physical_free_and_checks_overflow() {
        // f_bavail (100) < f_bfree (250) reflects root-reserved blocks or quota.
        let (available, total, physical_free) =
            compute_statvfs_bytes(100, 250, 1_000, 4_096, 8_192).expect("valid statvfs");
        assert_eq!(available, 100 * 4_096);
        assert_eq!(physical_free, 250 * 4_096);
        assert_eq!(total, 1_000 * 4_096);
        assert_ne!(available, physical_free);

        // Falls back to f_bsize only when f_frsize is zero.
        let (available, total, physical_free) =
            compute_statvfs_bytes(10, 20, 30, 0, 4_096).expect("fallback to f_bsize");
        assert_eq!((available, total, physical_free), (40_960, 122_880, 81_920));

        // Zero block sizes fail closed.
        let err = compute_statvfs_bytes(10, 20, 30, 0, 0).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        // Overflow fails closed.
        let err = compute_statvfs_bytes(u64::MAX, u64::MAX, u64::MAX, 4_096, 4_096).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        // available > total fails closed.
        let err = compute_statvfs_bytes(101, 50, 100, 4_096, 4_096).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        // physical_free > total fails closed.
        let err = compute_statvfs_bytes(50, 101, 100, 4_096, 4_096).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
