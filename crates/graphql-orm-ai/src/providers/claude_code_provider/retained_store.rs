//! Descriptor-relative storage for retained Claude Code sessions.
//!
//! Every path below a root is reached from an open directory descriptor and no
//! step follows a symbolic link. The store works only with names it derives
//! from a session's UUID. It never opens a transcript, `.claude.json` or
//! `.credentials.json`; it only looks up, lists and unlinks names. The one kind
//! of file it reads is Claude Code's process record, `sessions/<pid>.json`,
//! because only its content says which session it belongs to.
//!
//! All functions block and belong on a blocking thread.

#[cfg(unix)]
mod unix;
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
    use crate::providers::admission::AdmissionRefusal;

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
    ) -> Result<SessionLock, AdmissionRefusal> {
        Err(ProviderError::Unsupported.into())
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
