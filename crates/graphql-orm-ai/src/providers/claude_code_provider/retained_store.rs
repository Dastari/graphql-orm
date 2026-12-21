//! Descriptor-relative storage for retained Claude Code sessions.
//!
//! Every path below a root is reached from an open directory descriptor and no
//! step follows a symbolic link. The store works only with names it derives
//! from a session's UUID. It never opens a transcript, `.claude.json` or
//! `.credentials.json`; it only looks up, lists and unlinks names.
//!
//! All functions block and belong on a blocking thread.

#[cfg(unix)]
pub(super) use unix::{SessionLock, create, delete, list, open, provision};

#[cfg(not(unix))]
pub(super) use unsupported::{SessionLock, create, delete, list, open, provision};

#[cfg(not(unix))]
mod unsupported {
    use std::collections::BTreeSet;

    use uuid::Uuid;

    use super::super::retained::AiClaudeCodeRetainedSessions;
    use crate::ProviderError;

    pub(in super::super) struct SessionLock;

    impl SessionLock {
        pub(in super::super) fn keep(&self) {}
    }

    pub(in super::super) fn provision(
        _: &AiClaudeCodeRetainedSessions,
    ) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    pub(in super::super) fn create(
        _: &AiClaudeCodeRetainedSessions,
        _: Uuid,
    ) -> Result<SessionLock, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    pub(in super::super) fn open(
        _: &AiClaudeCodeRetainedSessions,
        _: Uuid,
    ) -> Result<SessionLock, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    pub(in super::super) fn delete(
        _: &AiClaudeCodeRetainedSessions,
        _: Uuid,
    ) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    pub(in super::super) fn list(
        _: &AiClaudeCodeRetainedSessions,
    ) -> Result<BTreeSet<String>, ProviderError> {
        Err(ProviderError::Unsupported)
    }
}

#[cfg(unix)]
mod unix {
    use std::collections::BTreeSet;
    use std::ffi::CString;
    use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
    use std::sync::atomic::{AtomicBool, Ordering};

    use rustix::fs::{
        AtFlags, Dir, FileType, FlockOperation, Mode, OFlags, Stat, flock, fstat, fsync, mkdirat,
        openat, statat, unlinkat,
    };
    use rustix::io::Errno;
    use uuid::Uuid;

    use super::super::retained::{AiClaudeCodeRetainedSessions, canonical_session_id};
    use crate::ProviderError;

    /// Marker file proving that a directory is the registered root.
    const MARKER: &str = ".graphql-orm-ai-claude-sessions";
    const MAXIMUM_LISTED_ENTRIES: usize = 100_000;
    const MAXIMUM_TREE_ENTRIES: usize = 10_000;
    const MAXIMUM_TREE_DEPTH: usize = 8;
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

    fn open_optional_dir(
        parent: BorrowedFd<'_>,
        name: &str,
    ) -> Result<Option<OwnedFd>, ProviderError> {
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
            (false, false) if names(&working, 1)?.is_empty() => {
                write_marker(&config, &config_marker)?;
                write_marker(&working, &working_marker)
            }
            _ => Err(rejected()),
        }
    }

    fn names(dir: &OwnedFd, maximum: usize) -> Result<Vec<CString>, ProviderError> {
        let mut found = Vec::new();
        for entry in Dir::read_from(dir).map_err(io)? {
            let entry = entry.map_err(io)?;
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            if found.len() >= maximum {
                return Err(rejected());
            }
            found.push(name.to_owned());
        }
        Ok(found)
    }

    /// Exclusive hold on one session's working directory.
    ///
    /// Held for as long as a process may use the session, and by a deletion
    /// while it runs, so neither can overlap the other, within this process or
    /// between processes sharing the storage.
    pub(in super::super) struct SessionLock {
        working: OwnedFd,
        _directory: OwnedFd,
        name: String,
        /// Removes a directory whose session never came to exist.
        discard: AtomicBool,
    }

    impl SessionLock {
        /// Keeps a newly created directory when the hold ends.
        pub(in super::super) fn keep(&self) {
            self.discard.store(false, Ordering::Release);
        }
    }

    impl Drop for SessionLock {
        fn drop(&mut self) {
            if self.discard.load(Ordering::Acquire) {
                // Succeeds only while the directory is still empty.
                let _ = unlinkat(&self.working, self.name.as_str(), AtFlags::REMOVEDIR);
            }
        }
    }

    /// Locks an open session directory and proves that its name still refers
    /// to it, so a hold is never taken on a directory already removed.
    fn lock(working: &OwnedFd, directory: &OwnedFd, name: &str) -> Result<(), ProviderError> {
        match flock(directory, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {}
            Err(Errno::WOULDBLOCK) => return Err(ProviderError::RateLimited),
            Err(error) => return Err(io(error)),
        }
        let held = fstat(directory).map_err(io)?;
        let named = stat_optional(working.as_fd(), name)?.ok_or_else(rejected)?;
        if held.st_dev != named.st_dev || held.st_ino != named.st_ino || !is_private(&held) {
            return Err(rejected());
        }
        Ok(())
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
            .and_then(|directory| {
                lock(&roots.working, &directory, &name)?;
                Ok(directory)
            });
        match opened {
            Ok(directory) => Ok(SessionLock {
                working: roots.working,
                _directory: directory,
                name,
                discard: AtomicBool::new(true),
            }),
            Err(error) => {
                let _ = unlinkat(&roots.working, name.as_str(), AtFlags::REMOVEDIR);
                Err(error)
            }
        }
    }

    /// Opens an existing session for a resume. Requires its own working
    /// directory, still empty, and its transcript.
    pub(in super::super) fn open(
        retained: &AiClaudeCodeRetainedSessions,
        session_id: Uuid,
    ) -> Result<SessionLock, ProviderError> {
        let roots = Roots::open(retained)?;
        let name = session_id.to_string();
        let directory = open_dir(roots.working.as_fd(), &name).map_err(open_error)?;
        lock(&roots.working, &directory, &name)?;
        if !names(&directory, 1)?.is_empty() {
            return Err(rejected());
        }
        let projects = open_optional_dir(roots.config.as_fd(), "projects")?.ok_or_else(rejected)?;
        let project = open_optional_dir(projects.as_fd(), &retained.project_directory(session_id))?
            .ok_or_else(rejected)?;
        let transcript =
            stat_optional(project.as_fd(), &format!("{name}.jsonl"))?.ok_or_else(rejected)?;
        if !is_own_file(&transcript) || transcript.st_size <= 0 {
            return Err(rejected());
        }
        Ok(SessionLock {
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

    /// Removes a session-owned directory tree. Links, special files, foreign
    /// owners, other file systems and oversized trees stop the removal.
    fn remove_tree(parent: BorrowedFd<'_>, name: &str) -> Result<(), ProviderError> {
        let Some(directory) = open_optional_dir(parent, name)? else {
            return Ok(());
        };
        let device = fstat(&directory).map_err(io)?.st_dev;
        if device != fstat(parent).map_err(io)?.st_dev {
            return Err(rejected());
        }
        let mut budget = MAXIMUM_TREE_ENTRIES;
        empty_directory(&directory, &mut budget, MAXIMUM_TREE_DEPTH)?;
        unlinkat(parent, name, AtFlags::REMOVEDIR).map_err(io)?;
        fsync(parent).map_err(io)
    }

    fn empty_directory(
        directory: &OwnedFd,
        budget: &mut usize,
        depth: usize,
    ) -> Result<(), ProviderError> {
        let device = fstat(directory).map_err(io)?.st_dev;
        let entries = names(directory, *budget)?;
        *budget -= entries.len();
        for name in entries {
            let stat = statat(directory, &name, AtFlags::SYMLINK_NOFOLLOW).map_err(io)?;
            if stat.st_dev != device {
                return Err(rejected());
            }
            if is_own_file(&stat) {
                unlinkat(directory, &name, AtFlags::empty()).map_err(io)?;
            } else if kind(&stat) == FileType::Directory && depth > 0 {
                let name = name.to_str().map_err(|_| rejected())?;
                let child = open_optional_dir(directory.as_fd(), name)?.ok_or_else(rejected)?;
                empty_directory(&child, budget, depth - 1)?;
                unlinkat(directory, name, AtFlags::REMOVEDIR).map_err(io)?;
            } else {
                return Err(rejected());
            }
        }
        Ok(())
    }

    fn contains(name: &CString, needle: &str) -> bool {
        name.to_bytes()
            .windows(needle.len())
            .any(|window| window == needle.as_bytes())
    }

    /// Whether any name in the first [`LEFTOVER_SCAN_DEPTH`] levels still
    /// carries the session ID. Reads names only.
    fn has_leftover(
        directory: &OwnedFd,
        session: &str,
        budget: &mut usize,
        depth: usize,
    ) -> Result<bool, ProviderError> {
        let entries = names(directory, *budget)?;
        *budget -= entries.len();
        if entries.iter().any(|name| contains(name, session)) {
            return Ok(true);
        }
        if depth <= 1 {
            return Ok(false);
        }
        for name in entries {
            let child = match openat(
                directory,
                &name,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                Ok(child) => child,
                // Files, links and names that vanished hold no further names.
                Err(Errno::NOTDIR | Errno::LOOP | Errno::NOENT) => continue,
                Err(error) => return Err(io(error)),
            };
            if has_leftover(&child, session, budget, depth - 1)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn remove_project(
        retained: &AiClaudeCodeRetainedSessions,
        config: &OwnedFd,
        session_id: Uuid,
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
        let attachments = remove_tree(project.as_fd(), &name);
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
        let roots = Roots::open(retained)?;
        let name = session_id.to_string();
        let directory = open_optional_dir(roots.working.as_fd(), &name)?;
        if let Some(directory) = &directory {
            lock(&roots.working, directory, &name)?;
        }

        let mut outcome = remove_project(retained, &roots.config, session_id);
        for parent in SESSION_TREE_PARENTS {
            let removed = match open_optional_dir(roots.config.as_fd(), parent) {
                Ok(Some(parent)) => remove_tree(parent.as_fd(), &name),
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
        outcome.and(debug)?;

        let mut budget = MAXIMUM_LISTED_ENTRIES;
        if has_leftover(&roots.config, &name, &mut budget, LEFTOVER_SCAN_DEPTH)? {
            return Err(rejected());
        }
        if directory.is_some() {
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
        Ok(names(&roots.working, MAXIMUM_LISTED_ENTRIES)?
            .iter()
            .filter_map(|name| name.to_str().ok())
            .filter_map(canonical_session_id)
            .map(|id| id.to_string())
            .collect())
    }
}
