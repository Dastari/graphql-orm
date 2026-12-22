//! Exact deletion of retained Claude Code sessions.

use std::sync::Arc;

use agql_auth::Clock;
use async_trait::async_trait;
use uuid::Uuid;

use super::registration::AiClaudeCodeRegistration;
use super::retained::AiClaudeCodeRetainedSessions;
use super::retained_store;
use crate::{ProviderError, ProviderKind};

/// Runs one blocking store operation off the async executor.
pub(super) async fn blocking<T, E>(
    operation: impl FnOnce() -> Result<T, E> + Send + 'static,
) -> Result<T, E>
where
    T: Send + 'static,
    E: From<ProviderError> + Send + 'static,
{
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|_| ProviderError::Unavailable)?
}

pub(super) async fn delete_session(
    retained: &AiClaudeCodeRetainedSessions,
    session_id: Uuid,
) -> Result<(), ProviderError> {
    let retained = retained.clone();
    blocking(move || retained_store::delete(&retained, session_id)).await
}

/// Deletes the local files of one retained Claude Code session.
///
/// Works on the registered storage directly and never launches `claude`, so
/// sessions stay deletable after an executable upgrade or while the CLI is not
/// admitted.
///
/// For the exact session named by the cursor it removes, below the config
/// root, the session's own project directory (transcript included), its
/// `tasks`, `file-history` and `session-env` directories, its `debug` log, the
/// home, cache and temporary directory of its processes, and the process
/// records `sessions/<pid>.json` that name it, and finally the session's
/// working directory. It reports absence only when all of these are gone and
/// no name in the first three levels of the config root still carries the
/// session ID. The proof covers the two registered roots and nothing else.
/// Deleting a session that is already gone
/// succeeds. Anything unexpected, such as a symbolic link, a second hard link,
/// a foreign owner, an unknown file, unmarked storage or a session still in
/// use, is an error; the session then stays pending deletion and a later call
/// continues. A call stops with [`ProviderError::Unavailable`] after two
/// minutes; what it removed by then stays removed.
///
/// A process record is removed only if its content names this session and its
/// process has ended. Records of other sessions are never removed.
///
/// Claude Code's own bookkeeping is not session content and is left alone:
/// `.claude.json` and its copies in `backups/` may name the working directory.
pub struct AiClaudeCodeDeletionService {
    registration: Arc<AiClaudeCodeRegistration>,
    clock: Arc<dyn Clock>,
}

impl AiClaudeCodeDeletionService {
    /// Creates the deletion adapter for one retained registration.
    ///
    /// # Errors
    ///
    /// Rejects a run-scoped registration, which keeps no sessions.
    pub fn new(
        registration: Arc<AiClaudeCodeRegistration>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, ProviderError> {
        if registration.retained_sessions().is_none() {
            return Err(ProviderError::Unsupported);
        }
        Ok(Self {
            registration,
            clock,
        })
    }
}

#[async_trait]
impl crate::AiProviderSessionDeletionService for AiClaudeCodeDeletionService {
    async fn delete_or_confirm_absent(
        &self,
        request: &crate::AiProviderSessionDeletionRequest,
    ) -> Result<crate::AiProviderSessionAbsenceProof, ProviderError> {
        let descriptor = request.claim().descriptor();
        // The registration fingerprint may differ: sessions of an earlier
        // executable or tool set in the same storage must remain deletable.
        if descriptor.provider_kind() != &ProviderKind::LocalHarness
            || descriptor.provider_profile_id() != self.registration.provider_profile_id()
            || descriptor.protocol_version() != self.registration.protocol_version()
        {
            return Err(ProviderError::Rejected);
        }
        // Also refuses a cursor of another account or storage.
        let session_id = self.registration.session_id(request.cursor())?;
        let retained = self
            .registration
            .retained_sessions()
            .ok_or(ProviderError::Unsupported)?;
        delete_session(retained, session_id).await?;
        Ok(crate::AiProviderSessionAbsenceProof::for_request(
            request,
            self.clock.now(),
        ))
    }
}
