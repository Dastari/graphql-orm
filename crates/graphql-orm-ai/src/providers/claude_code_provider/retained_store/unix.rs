//! Unix implementation on open directory descriptors.

use std::collections::BTreeSet;
use std::ffi::CStr;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rustix::fs::{
    AtFlags, Dir, FileType, FlockOperation, Mode, OFlags, Stat, flock, fstat, fsync, linkat,
    mkdirat, openat, renameat, statat, unlinkat,
};
use rustix::io::Errno;
use uuid::Uuid;

use super::super::retained::{
    AiClaudeCodeRetainedSessions, LAUNCH_DIRECTORY, LAUNCH_SUBDIRECTORIES, canonical_session_id,
};
use crate::providers::admission::AdmissionRefusal;
use crate::{AiProviderUnusedSessionReason, ProviderError};

/// Marker file proving that a directory is the registered root.
const MARKER: &str = ".graphql-orm-ai-claude-sessions";
/// Time one deletion may take. A later call continues, so this bounds a
/// call and not the storage. Shorter than the default cleanup lease.
const DELETION_TIME: Duration = Duration::from_secs(120);
/// Names held in memory at once while removing entries.
const BATCH: usize = 1_024;
const MAXIMUM_TREE_DEPTH: usize = 16;
/// Largest process record read. Real ones are below 1 KiB.
const MAXIMUM_RECORD_BYTES: u64 = 64 * 1024;
/// Levels of the config root checked for leftover names after a deletion.
const LEFTOVER_SCAN_DEPTH: usize = 3;
/// Config-root directories in which `<session id>` names a session's own
/// directory. Anything elsewhere is reported as a leftover, not guessed at.
const SESSION_TREE_PARENTS: [&str; 3] = ["tasks", "file-history", "session-env"];

fn rejected() -> ProviderError {
    ProviderError::Rejected
}

/// I/O failure. Never carries a path or operating-system message.
fn io(_: Errno) -> ProviderError {
    ProviderError::Unavailable
}

/// An existing name that is not what it must be (for example a symbolic
/// link where a directory belongs) is a refusal, not a retryable failure.
fn open_error(error: Errno) -> ProviderError {
    if error == Errno::LOOP || error == Errno::NOTDIR || error == Errno::NOENT {
        rejected()
    } else {
        io(error)
    }
}

fn kind(stat: &Stat) -> FileType {
    FileType::from_raw_mode(stat.st_mode)
}

/// Owned by this process's user and writable by nobody else.
fn is_private(stat: &Stat) -> bool {
    stat.st_uid == rustix::process::geteuid().as_raw()
        && !Mode::from_raw_mode(stat.st_mode).intersects(Mode::WGRP | Mode::WOTH)
}

fn open_dir(parent: BorrowedFd<'_>, name: &str) -> Result<OwnedFd, Errno> {
    openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
}

fn open_optional_dir(parent: BorrowedFd<'_>, name: &str) -> Result<Option<OwnedFd>, ProviderError> {
    match open_dir(parent, name) {
        Ok(dir) => {
            if is_private(&fstat(&dir).map_err(io)?) {
                Ok(Some(dir))
            } else {
                Err(rejected())
            }
        }
        Err(Errno::NOENT) => Ok(None),
        Err(error) => Err(open_error(error)),
    }
}

fn stat_optional(parent: BorrowedFd<'_>, name: &str) -> Result<Option<Stat>, ProviderError> {
    match statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(stat)),
        Err(Errno::NOENT) => Ok(None),
        Err(error) => Err(io(error)),
    }
}

/// Opens an absolute path one component at a time, refusing links at every
/// level, and checks that the result is private.
fn open_unmarked_root(path: &str) -> Result<OwnedFd, ProviderError> {
    #[cfg(target_os = "linux")]
    let access = OFlags::PATH;
    #[cfg(not(target_os = "linux"))]
    let access = OFlags::RDONLY;
    let traverse = access | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut current = rustix::fs::open("/", traverse, Mode::empty()).map_err(open_error)?;
    let mut segments = path.split('/').skip(1).peekable();
    while let Some(segment) = segments.next() {
        current = if segments.peek().is_some() {
            openat(&current, segment, traverse, Mode::empty())
        } else {
            open_dir(current.as_fd(), segment)
        }
        .map_err(open_error)?;
    }
    if !is_private(&fstat(&current).map_err(io)?) {
        return Err(rejected());
    }
    Ok(current)
}

fn marker_content(retained: &AiClaudeCodeRetainedSessions, role: &str) -> Vec<u8> {
    format!(
        "graphql-orm-ai/claude-code-retained-root/v1\n{role}\n{}\n",
        retained.namespace()
    )
    .into_bytes()
}

/// `Ok(false)` when there is no marker, an error when it is not ours.
fn has_marker(root: &OwnedFd, expected: &[u8]) -> Result<bool, ProviderError> {
    let file = match openat(
        root,
        MARKER,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(file) => file,
        Err(Errno::NOENT) => return Ok(false),
        Err(error) => return Err(open_error(error)),
    };
    let stat = fstat(&file).map_err(io)?;
    if kind(&stat) != FileType::RegularFile || !is_private(&stat) || stat.st_nlink != 1 {
        return Err(rejected());
    }
    let mut found = Vec::new();
    let limit = expected.len() as u64 + 1;
    std::io::Read::read_to_end(
        &mut std::io::Read::take(std::fs::File::from(file), limit),
        &mut found,
    )
    .map_err(|_| ProviderError::Unavailable)?;
    if found == expected {
        Ok(true)
    } else {
        Err(rejected())
    }
}

fn write_marker(root: &OwnedFd, content: &[u8]) -> Result<(), ProviderError> {
    let file = openat(
        root,
        MARKER,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .map_err(io)?;
    let mut file = std::fs::File::from(file);
    std::io::Write::write_all(&mut file, content)
        .and_then(|()| file.sync_all())
        .map_err(|_| ProviderError::Unavailable)?;
    fsync(root).map_err(io)
}

struct Roots {
    config: OwnedFd,
    working: OwnedFd,
}

impl Roots {
    fn open(retained: &AiClaudeCodeRetainedSessions) -> Result<Self, ProviderError> {
        let roots = Self {
            config: open_unmarked_root(retained.config_root())?,
            working: open_unmarked_root(retained.working_root())?,
        };
        if has_marker(&roots.config, &marker_content(retained, "config"))?
            && has_marker(&roots.working, &marker_content(retained, "working"))?
        {
            Ok(roots)
        } else {
            Err(rejected())
        }
    }
}

pub(in super::super) fn provision(
    retained: &AiClaudeCodeRetainedSessions,
) -> Result<(), ProviderError> {
    let config = open_unmarked_root(retained.config_root())?;
    let working = open_unmarked_root(retained.working_root())?;
    let config_marker = marker_content(retained, "config");
    let working_marker = marker_content(retained, "working");
    match (
        has_marker(&config, &config_marker)?,
        has_marker(&working, &working_marker)?,
    ) {
        (true, true) => Ok(()),
        (false, false) if is_empty(&working)? => {
            write_marker(&config, &config_marker)?;
            write_marker(&working, &working_marker)
        }
        _ => Err(rejected()),
    }
}

/// Passes every name in `dir` to `visit`, one at a time, until it returns
/// `false`. The type is a hint and may be `Unknown`.
fn each_name(
    dir: impl AsFd,
    mut visit: impl FnMut(&CStr, FileType) -> Result<bool, ProviderError>,
) -> Result<(), ProviderError> {
    for entry in Dir::read_from(dir).map_err(io)? {
        let entry = entry.map_err(io)?;
        let name = entry.file_name();
        if !matches!(name.to_bytes(), b"." | b"..") && !visit(name, entry.file_type())? {
            break;
        }
    }
    Ok(())
}

fn is_empty(dir: &OwnedFd) -> Result<bool, ProviderError> {
    let mut empty = true;
    each_name(dir, |_, _| {
        empty = false;
        Ok(false)
    })?;
    Ok(empty)
}

fn mkdir_optional(parent: &OwnedFd, name: &str) -> Result<OwnedFd, ProviderError> {
    match mkdirat(parent, name, Mode::RWXU) {
        Ok(()) | Err(Errno::EXIST) => {}
        Err(error) => return Err(io(error)),
    }
    open_optional_dir(parent.as_fd(), name)?.ok_or_else(rejected)
}

/// Creates the session's own home, cache and temporary directory, or
/// checks the existing ones.
fn prepare_launch_directory(config: &OwnedFd, session: &str) -> Result<(), ProviderError> {
    let launches = mkdir_optional(config, LAUNCH_DIRECTORY)?;
    let own = mkdir_optional(&launches, session)?;
    for name in LAUNCH_SUBDIRECTORIES {
        mkdir_optional(&own, name)?;
    }
    Ok(())
}

fn remove_launch_directory(
    config: &OwnedFd,
    session: &str,
    deadline: Instant,
) -> Result<(), ProviderError> {
    match open_optional_dir(config.as_fd(), LAUNCH_DIRECTORY)? {
        Some(launches) => Removal::under(&launches, true, deadline)?.tree(&launches, session),
        None => Ok(()),
    }
}

/// A locked session directory. Unlocks explicitly: closing the descriptor
/// would not end the lock while a child being spawned by another thread
/// still has a copy of it.
struct Held(OwnedFd);

impl Drop for Held {
    fn drop(&mut self) {
        let _ = flock(&self.0, FlockOperation::Unlock);
    }
}

/// Exclusive hold on one session's working directory.
///
/// Held for as long as a process may use the session, and by a deletion
/// while it runs, so neither can overlap the other, within this process or
/// between processes sharing the storage.
pub(in super::super) struct SessionLock {
    config: OwnedFd,
    working: OwnedFd,
    _directory: Held,
    name: String,
    /// Removes the directories of a session that never came to exist.
    discard: AtomicBool,
}

impl SessionLock {
    /// Keeps newly created directories when the hold ends.
    pub(in super::super) fn keep(&self) {
        self.discard.store(false, Ordering::Release);
    }
}

impl Drop for SessionLock {
    fn drop(&mut self) {
        if self.discard.load(Ordering::Acquire)
            && remove_launch_directory(&self.config, &self.name, Instant::now() + DELETION_TIME)
                .is_ok()
        {
            // Succeeds only while the directory is still empty.
            let _ = unlinkat(&self.working, self.name.as_str(), AtFlags::REMOVEDIR);
        }
    }
}

/// Locks an open session directory and proves that its name still refers
/// to it, so a hold is never taken on a directory already removed. `None` when
/// somebody else holds it; nothing was changed then.
fn lock(working: &OwnedFd, directory: OwnedFd, name: &str) -> Result<Option<Held>, ProviderError> {
    match flock(&directory, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {}
        Err(Errno::WOULDBLOCK) => return Ok(None),
        Err(error) => return Err(io(error)),
    }
    let directory = Held(directory);
    let held = fstat(&directory.0).map_err(io)?;
    let named = stat_optional(working.as_fd(), name)?.ok_or_else(rejected)?;
    if held.st_dev != named.st_dev || held.st_ino != named.st_ino || !is_private(&held) {
        return Err(rejected());
    }
    Ok(Some(directory))
}

pub(in super::super) fn create(
    retained: &AiClaudeCodeRetainedSessions,
    session_id: Uuid,
) -> Result<SessionLock, ProviderError> {
    let roots = Roots::open(retained)?;
    let name = session_id.to_string();
    mkdirat(&roots.working, name.as_str(), Mode::RWXU).map_err(io)?;
    let opened = open_dir(roots.working.as_fd(), &name)
        .map_err(open_error)
        .and_then(|directory| lock(&roots.working, directory, &name))
        .and_then(|held| held.ok_or(ProviderError::RateLimited));
    let directory = match opened {
        Ok(directory) => directory,
        Err(error) => {
            let _ = unlinkat(&roots.working, name.as_str(), AtFlags::REMOVEDIR);
            return Err(error);
        }
    };
    let lock = SessionLock {
        config: roots.config,
        working: roots.working,
        _directory: directory,
        name,
        discard: AtomicBool::new(true),
    };
    prepare_launch_directory(&lock.config, &lock.name)?;
    Ok(lock)
}

/// Opens an existing session for a resume. Requires its own working
/// directory, still empty, and its transcript. A session that is held is
/// refused before the first write.
pub(in super::super) fn open(
    retained: &AiClaudeCodeRetainedSessions,
    session_id: Uuid,
) -> Result<SessionLock, AdmissionRefusal> {
    let roots = Roots::open(retained)?;
    let name = session_id.to_string();
    let directory = open_dir(roots.working.as_fd(), &name).map_err(open_error)?;
    let directory = lock(&roots.working, directory, &name)?.ok_or(
        AdmissionRefusal::SessionUnused(AiProviderUnusedSessionReason::SessionBusy),
    )?;
    if !is_empty(&directory.0)? {
        return Err(rejected().into());
    }
    let projects = open_optional_dir(roots.config.as_fd(), "projects")?.ok_or_else(rejected)?;
    let project = open_optional_dir(projects.as_fd(), &retained.project_directory(session_id))?
        .ok_or_else(rejected)?;
    let transcript =
        stat_optional(project.as_fd(), &format!("{name}.jsonl"))?.ok_or_else(rejected)?;
    if !is_own_file(&transcript) || transcript.st_size <= 0 {
        return Err(rejected().into());
    }
    prepare_launch_directory(&roots.config, &name)?;
    Ok(SessionLock {
        config: roots.config,
        working: roots.working,
        _directory: directory,
        name,
        discard: AtomicBool::new(false),
    })
}

/// A private regular file with no second name. Unlinking a file that has
/// another name would leave its content behind.
fn is_own_file(stat: &Stat) -> bool {
    kind(stat) == FileType::RegularFile && is_private(stat) && stat.st_nlink == 1
}

fn remove_file(parent: BorrowedFd<'_>, name: &str) -> Result<(), ProviderError> {
    match stat_optional(parent, name)? {
        None => Ok(()),
        Some(stat) if is_own_file(&stat) => {
            unlinkat(parent, name, AtFlags::empty()).map_err(io)?;
            fsync(parent).map_err(io)
        }
        Some(_) => Err(rejected()),
    }
}

/// Removal of one session-owned directory tree.
struct Removal {
    /// The only file system entries may be on.
    device: u64,
    /// Also unlink symbolic links, sockets and pipes. For the launch
    /// directory, whose content is whatever the process put in its home,
    /// cache and temporary directory. Unlinking never follows a link.
    scratch: bool,
    deadline: Instant,
}

#[allow(clippy::unnecessary_cast, reason = "`dev_t` differs between platforms")]
fn device(stat: &Stat) -> u64 {
    stat.st_dev as u64
}

impl Removal {
    fn under(parent: &OwnedFd, scratch: bool, deadline: Instant) -> Result<Self, ProviderError> {
        Ok(Self {
            device: device(&fstat(parent).map_err(io)?),
            scratch,
            deadline,
        })
    }

    /// Foreign owners, other file systems, hard links and (outside a
    /// scratch tree) links and special files stop the removal.
    fn tree(&self, parent: &OwnedFd, name: &str) -> Result<(), ProviderError> {
        let Some(directory) = open_optional_dir(parent.as_fd(), name)? else {
            return Ok(());
        };
        if device(&fstat(&directory).map_err(io)?) != self.device {
            return Err(rejected());
        }
        self.empty(&directory, MAXIMUM_TREE_DEPTH)?;
        unlinkat(parent, name, AtFlags::REMOVEDIR).map_err(io)?;
        fsync(parent).map_err(io)
    }

    /// Works in batches, so memory stays bounded and a call that runs out
    /// of time has still removed what it got to.
    fn empty(&self, directory: &OwnedFd, depth: usize) -> Result<(), ProviderError> {
        loop {
            let mut batch = Vec::new();
            each_name(directory, |name, _| {
                batch.push(name.to_owned());
                Ok(batch.len() < BATCH)
            })?;
            if batch.is_empty() {
                return Ok(());
            }
            let mut outcome = Ok(());
            for name in &batch {
                check_time(self.deadline)?;
                outcome = outcome.and(self.entry(directory, name, depth));
            }
            outcome?;
        }
    }

    fn entry(&self, directory: &OwnedFd, name: &CStr, depth: usize) -> Result<(), ProviderError> {
        let stat = statat(directory, name, AtFlags::SYMLINK_NOFOLLOW).map_err(io)?;
        if device(&stat) != self.device {
            return Err(rejected());
        }
        let special = !matches!(kind(&stat), FileType::RegularFile | FileType::Directory);
        if is_own_file(&stat) || (self.scratch && special) {
            unlinkat(directory, name, AtFlags::empty()).map_err(io)
        } else if kind(&stat) == FileType::Directory && depth > 0 {
            let name = name.to_str().map_err(|_| rejected())?;
            let child = open_optional_dir(directory.as_fd(), name)?.ok_or_else(rejected)?;
            self.empty(&child, depth - 1)?;
            unlinkat(directory, name, AtFlags::REMOVEDIR).map_err(io)
        } else {
            Err(rejected())
        }
    }
}

fn check_time(deadline: Instant) -> Result<(), ProviderError> {
    if Instant::now() < deadline {
        Ok(())
    } else {
        Err(ProviderError::Unavailable)
    }
}

fn contains(name: &[u8], needle: &str) -> bool {
    name.windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

/// Whether any name in the first [`LEFTOVER_SCAN_DEPTH`] levels still
/// carries the session ID. Reads names only, one at a time, so neither
/// memory nor the result depends on how many other sessions there are.
fn has_leftover(
    directory: &OwnedFd,
    session: &str,
    depth: usize,
    deadline: Instant,
) -> Result<bool, ProviderError> {
    let mut found = false;
    each_name(directory, |name, hint| {
        check_time(deadline)?;
        if contains(name.to_bytes(), session) {
            found = true;
        } else if depth > 1 && matches!(hint, FileType::Directory | FileType::Unknown) {
            match openat(
                directory,
                name,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                Ok(child) => found = has_leftover(&child, session, depth - 1, deadline)?,
                // Files, links and names that vanished hold no further names.
                Err(Errno::NOTDIR | Errno::LOOP | Errno::NOENT) => {}
                Err(error) => return Err(io(error)),
            }
        }
        Ok(!found)
    })?;
    Ok(found)
}

/// Process ID in the name of a process record, `<pid>.json`.
fn record_pid(name: &str) -> Option<i32> {
    let digits = name.strip_suffix(".json")?;
    let pid = digits.parse::<i32>().ok()?;
    (pid > 0 && pid.to_string() == digits).then_some(pid)
}

/// Name a record is moved to while it is removed. Carries the session ID,
/// so that one left by a crash still blocks the absence proof.
fn aside_suffix(session: &str) -> String {
    format!(".{session}.removing")
}

/// Reads a process record if it belongs to `session`.
///
/// A record that names the session without being its own is an error: it
/// can neither be removed nor be ignored.
fn own_record(
    sessions: &OwnedFd,
    name: &str,
    pid: i32,
    session: &str,
) -> Result<Option<serde_json::Value>, ProviderError> {
    let file = match openat(
        sessions,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(file) => file,
        Err(Errno::NOENT | Errno::LOOP) => return Ok(None),
        Err(error) => return Err(io(error)),
    };
    let stat = fstat(&file).map_err(io)?;
    if kind(&stat) != FileType::RegularFile {
        return Ok(None);
    }
    let size = u64::try_from(stat.st_size).unwrap_or(0);
    if size > MAXIMUM_RECORD_BYTES {
        return Err(rejected());
    }
    // Room for the whole file, so that it takes one read.
    let mut content = Vec::with_capacity(size as usize + 64);
    std::io::Read::read_to_end(
        &mut std::io::Read::take(std::fs::File::from(file), MAXIMUM_RECORD_BYTES + 1),
        &mut content,
    )
    .map_err(|_| ProviderError::Unavailable)?;
    if content.len() as u64 > MAXIMUM_RECORD_BYTES {
        return Err(rejected());
    }
    if !contains(&content, session) {
        return Ok(None);
    }
    let record: serde_json::Value = serde_json::from_slice(&content).map_err(|_| rejected())?;
    if record["sessionId"].as_str() == Some(session)
        && record["pid"].as_i64() == Some(i64::from(pid))
        && is_own_file(&stat)
    {
        Ok(Some(record))
    } else {
        Err(rejected())
    }
}

/// Whether the process a record describes has ended.
///
/// The caller holds the session's lock, so by the contract of
/// `launch_retained` its process tree is already dead. This looks for
/// evidence to the contrary. A process ID used again belongs to a process
/// with another start time. A record written in another PID namespace says
/// nothing about the IDs visible here, which leaves the lock as the proof.
#[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
fn has_ended(record: &serde_json::Value, pid: i32) -> bool {
    #[cfg(target_os = "linux")]
    if let Some((_, namespace)) = record["pidDomain"]
        .as_str()
        .and_then(|domain| domain.rsplit_once(":pid:"))
        && let Ok(own) = std::fs::read_link("/proc/self/ns/pid")
        && own.to_str().and_then(|own| own.strip_prefix("pid:")) != Some(namespace)
    {
        return true;
    }
    let Some(process) = rustix::process::Pid::from_raw(pid) else {
        return false;
    };
    if rustix::process::test_kill_process(process) == Err(Errno::SRCH) {
        return true;
    }
    #[cfg(target_os = "linux")]
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        // The command name may itself contain spaces and parentheses.
        && let Some((_, fields)) = stat.rsplit_once(") ")
    {
        let mut fields = fields.split(' ');
        let state = fields.next();
        let started = fields.nth(18);
        return matches!(state, Some("Z" | "X"))
            || (started.is_some()
                && record["procStart"]
                    .as_str()
                    .is_some_and(|recorded| Some(recorded) != started));
    }
    false
}

/// Removes this session's process records, `sessions/<pid>.json`. A killed
/// process never removes its own.
fn remove_records(config: &OwnedFd, session: &str, deadline: Instant) -> Result<(), ProviderError> {
    let Some(sessions) = open_optional_dir(config.as_fd(), "sessions")? else {
        return Ok(());
    };
    let aside_suffix = aside_suffix(session);
    loop {
        let mut own = Vec::new();
        each_name(&sessions, |name, hint| {
            check_time(deadline)?;
            let Ok(name) = name.to_str() else {
                return Ok(true);
            };
            let original = name.strip_suffix(&aside_suffix);
            if let Some(pid) = record_pid(original.unwrap_or(name))
                && matches!(hint, FileType::RegularFile | FileType::Unknown)
                && (original.is_some() || own_record(&sessions, name, pid, session)?.is_some())
            {
                own.push((pid, original.is_some()));
            }
            Ok(own.len() < BATCH)
        })?;
        for (pid, aside) in &own {
            check_time(deadline)?;
            remove_record(&sessions, *pid, *aside, session)?;
        }
        fsync(&sessions).map_err(io)?;
        if own.len() < BATCH {
            return Ok(());
        }
    }
}

/// Another session's process may reuse the process ID and write its own
/// record under the same name at any moment. The record is therefore moved
/// aside, read again and only then unlinked, or else put back.
fn remove_record(
    sessions: &OwnedFd,
    pid: i32,
    already_aside: bool,
    session: &str,
) -> Result<(), ProviderError> {
    let name = format!("{pid}.json");
    let aside = format!("{name}{}", aside_suffix(session));
    if !already_aside {
        match own_record(sessions, &name, pid, session)? {
            None => return Ok(()),
            Some(record) if !has_ended(&record, pid) => {
                return Err(ProviderError::RateLimited);
            }
            Some(_) => {}
        }
        match renameat(sessions, name.as_str(), sessions, aside.as_str()) {
            Ok(()) => {}
            Err(Errno::NOENT) => return Ok(()),
            Err(error) => return Err(io(error)),
        }
    }
    settle_aside(sessions, &name, &aside, pid, session)
}

fn settle_aside(
    sessions: &OwnedFd,
    name: &str,
    aside: &str,
    pid: i32,
    session: &str,
) -> Result<(), ProviderError> {
    if matches!(own_record(sessions, aside, pid, session), Ok(Some(_))) {
        return unlinkat(sessions, aside, AtFlags::empty()).map_err(io);
    }
    // Not ours after all. Never replaces a record written meanwhile.
    linkat(sessions, aside, sessions, name, AtFlags::empty()).map_err(io)?;
    unlinkat(sessions, aside, AtFlags::empty()).map_err(io)?;
    Err(rejected())
}

fn remove_project(
    retained: &AiClaudeCodeRetainedSessions,
    config: &OwnedFd,
    session_id: Uuid,
    deadline: Instant,
) -> Result<(), ProviderError> {
    let Some(projects) = open_optional_dir(config.as_fd(), "projects")? else {
        return Ok(());
    };
    let project_name = retained.project_directory(session_id);
    let Some(project) = open_optional_dir(projects.as_fd(), &project_name)? else {
        return Ok(());
    };
    let name = session_id.to_string();
    let transcript = remove_file(project.as_fd(), &format!("{name}.jsonl"));
    let attachments = Removal::under(&project, false, deadline)?.tree(&project, &name);
    transcript.and(attachments)?;
    // Fails, leaving the directory, if it holds anything else.
    unlinkat(&projects, project_name.as_str(), AtFlags::REMOVEDIR).map_err(|error| {
        if error == Errno::NOTEMPTY || error == Errno::EXIST {
            rejected()
        } else {
            io(error)
        }
    })?;
    fsync(&projects).map_err(io)
}

/// Removes every artefact of one session, or proves there is none.
///
/// Attempts all removals even when one fails, and reports the first
/// failure. The working directory goes last and only after everything else
/// is proven gone, so a session that was partly deleted stays listed by
/// [`list`] and a repeated call continues where this one stopped.
pub(in super::super) fn delete(
    retained: &AiClaudeCodeRetainedSessions,
    session_id: Uuid,
) -> Result<(), ProviderError> {
    delete_until(retained, session_id, Instant::now() + DELETION_TIME)
}

fn delete_until(
    retained: &AiClaudeCodeRetainedSessions,
    session_id: Uuid,
    deadline: Instant,
) -> Result<(), ProviderError> {
    let roots = Roots::open(retained)?;
    let name = session_id.to_string();
    let held = open_optional_dir(roots.working.as_fd(), &name)?
        .map(|directory| lock(&roots.working, directory, &name)?.ok_or(ProviderError::RateLimited))
        .transpose()?;

    let mut outcome = remove_project(retained, &roots.config, session_id, deadline);
    for parent in SESSION_TREE_PARENTS {
        let removed = match open_optional_dir(roots.config.as_fd(), parent) {
            Ok(Some(parent)) => Removal::under(&parent, false, deadline)
                .and_then(|removal| removal.tree(&parent, &name)),
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        outcome = outcome.and(removed);
    }
    let debug = match open_optional_dir(roots.config.as_fd(), "debug") {
        Ok(Some(debug)) => remove_file(debug.as_fd(), &format!("{name}.txt")),
        Ok(None) => Ok(()),
        Err(error) => Err(error),
    };
    outcome
        .and(debug)
        .and(remove_launch_directory(&roots.config, &name, deadline))
        .and(remove_records(&roots.config, &name, deadline))?;

    if has_leftover(&roots.config, &name, LEFTOVER_SCAN_DEPTH, deadline)? {
        return Err(rejected());
    }
    if held.is_some() {
        unlinkat(&roots.working, name.as_str(), AtFlags::REMOVEDIR).map_err(|error| {
            if error == Errno::NOTEMPTY || error == Errno::EXIST {
                rejected()
            } else {
                io(error)
            }
        })?;
        fsync(&roots.working).map_err(io)?;
    }
    Ok(())
}

/// Session IDs that still have a working directory.
pub(in super::super) fn list(
    retained: &AiClaudeCodeRetainedSessions,
) -> Result<BTreeSet<String>, ProviderError> {
    let roots = Roots::open(retained)?;
    let mut sessions = BTreeSet::new();
    each_name(&roots.working, |name, _| {
        if let Some(id) = name.to_str().ok().and_then(canonical_session_id) {
            sessions.insert(id.to_string());
        }
        Ok(true)
    })?;
    Ok(sessions)
}

#[cfg(test)]
mod tests;
