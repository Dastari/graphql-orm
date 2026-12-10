use crate::AiError;

/// Deployment hard bounds for one session-retention scan page.
///
/// These limits constrain generated ORM reads and writes. They do not grant a
/// user capability and do not broaden the current GraphQL-managed policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiSessionRetentionLimits {
    pub(super) maximum_sessions: usize,
    pub(super) maximum_live_delta_events_per_session: usize,
    pub(super) maximum_inbox_events_per_session: usize,
    pub(super) maximum_context_checkpoints_per_session: usize,
    pub(super) maximum_messages_per_session: usize,
    pub(super) maximum_message_blocks_per_session: usize,
    pub(super) maximum_proposals_per_session: usize,
    pub(super) maximum_proposal_items_per_session: usize,
    pub(super) maximum_tool_calls_per_session: usize,
    pub(super) maximum_approvals_per_session: usize,
    pub(super) maximum_attachments_per_session: usize,
    pub(super) maximum_attachment_artifacts_per_session: usize,
    pub(super) maximum_runs_per_session: usize,
    pub(super) maximum_run_checkpoints_per_session: usize,
}

impl AiSessionRetentionLimits {
    /// Creates validated per-pass bounds, using the message bound for context
    /// checkpoints as well.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless sessions are in
    /// `1..=256`, protected events, context checkpoints, and messages are each
    /// in `1..=5_000`, and the total message-block bound is in `1..=20_000`.
    pub fn new(
        maximum_sessions: usize,
        maximum_live_delta_events_per_session: usize,
        maximum_messages_per_session: usize,
        maximum_message_blocks_per_session: usize,
    ) -> Result<Self, AiError> {
        Self::new_with_context_checkpoints(
            maximum_sessions,
            maximum_live_delta_events_per_session,
            maximum_messages_per_session,
            maximum_messages_per_session,
            maximum_message_blocks_per_session,
        )
    }

    /// Creates validated per-pass bounds with an independent context limit.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless sessions are in
    /// `1..=256`, protected events, context checkpoints, and messages are each
    /// in `1..=5_000`, and the total message-block bound is in `1..=20_000`.
    pub fn new_with_context_checkpoints(
        maximum_sessions: usize,
        maximum_live_delta_events_per_session: usize,
        maximum_context_checkpoints_per_session: usize,
        maximum_messages_per_session: usize,
        maximum_message_blocks_per_session: usize,
    ) -> Result<Self, AiError> {
        if !(1..=256).contains(&maximum_sessions)
            || !(1..=5_000).contains(&maximum_live_delta_events_per_session)
            || !(1..=5_000).contains(&maximum_context_checkpoints_per_session)
            || !(1..=5_000).contains(&maximum_messages_per_session)
            || !(1..=20_000).contains(&maximum_message_blocks_per_session)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid session-retention limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_sessions,
            maximum_live_delta_events_per_session,
            maximum_inbox_events_per_session: maximum_live_delta_events_per_session,
            maximum_context_checkpoints_per_session,
            maximum_messages_per_session,
            maximum_message_blocks_per_session,
            maximum_proposals_per_session: maximum_messages_per_session,
            maximum_proposal_items_per_session: maximum_message_blocks_per_session,
            maximum_tool_calls_per_session: maximum_messages_per_session,
            maximum_approvals_per_session: maximum_messages_per_session,
            maximum_attachments_per_session: maximum_messages_per_session,
            maximum_attachment_artifacts_per_session: maximum_messages_per_session,
            maximum_runs_per_session: maximum_messages_per_session,
            maximum_run_checkpoints_per_session: maximum_context_checkpoints_per_session,
        })
    }

    /// Sets independent bounds for proving terminal runs and purging their
    /// deleting-session or age-expired orphaned append-only coordinator
    /// checkpoints.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless both limits are in
    /// `1..=5_000`.
    pub fn with_run_checkpoint_limits(
        mut self,
        maximum_runs_per_session: usize,
        maximum_run_checkpoints_per_session: usize,
    ) -> Result<Self, AiError> {
        if !(1..=5_000).contains(&maximum_runs_per_session)
            || !(1..=5_000).contains(&maximum_run_checkpoints_per_session)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid session-retention run-checkpoint limits".to_owned(),
            ));
        }
        self.maximum_runs_per_session = maximum_runs_per_session;
        self.maximum_run_checkpoints_per_session = maximum_run_checkpoints_per_session;
        Ok(self)
    }

    /// Sets an independent bound for protected principal-inbox events tied to
    /// one deleting session.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the limit is in
    /// `1..=5_000`.
    pub fn with_inbox_event_limit(
        mut self,
        maximum_inbox_events_per_session: usize,
    ) -> Result<Self, AiError> {
        if !(1..=5_000).contains(&maximum_inbox_events_per_session) {
            return Err(AiError::InvalidConfiguration(
                "invalid session-retention inbox-event limit".to_owned(),
            ));
        }
        self.maximum_inbox_events_per_session = maximum_inbox_events_per_session;
        Ok(self)
    }

    /// Sets an independent bound for proving and coordinating attachment
    /// cleanup for one deleting session.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the limit is in
    /// `1..=5_000`.
    pub fn with_attachment_limit(
        mut self,
        maximum_attachments_per_session: usize,
    ) -> Result<Self, AiError> {
        if !(1..=5_000).contains(&maximum_attachments_per_session) {
            return Err(AiError::InvalidConfiguration(
                "invalid session-retention attachment limit".to_owned(),
            ));
        }
        self.maximum_attachments_per_session = maximum_attachments_per_session;
        Ok(self)
    }

    /// Sets an independent whole-session bound for proving and coordinating
    /// dependency-ordered attachment-artifact cleanup.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the limit is in
    /// `1..=5_000`.
    pub fn with_attachment_artifact_limit(
        mut self,
        maximum_attachment_artifacts_per_session: usize,
    ) -> Result<Self, AiError> {
        if !(1..=5_000).contains(&maximum_attachment_artifacts_per_session) {
            return Err(AiError::InvalidConfiguration(
                "invalid session-retention attachment-artifact limit".to_owned(),
            ));
        }
        self.maximum_attachment_artifacts_per_session = maximum_attachment_artifacts_per_session;
        Ok(self)
    }

    /// Sets independent whole-session proposal and proposal-item proof bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless proposals are in
    /// `1..=5_000` and proposal items are in `1..=20_000`.
    pub fn with_proposal_limits(
        mut self,
        maximum_proposals_per_session: usize,
        maximum_proposal_items_per_session: usize,
    ) -> Result<Self, AiError> {
        if !(1..=5_000).contains(&maximum_proposals_per_session)
            || !(1..=20_000).contains(&maximum_proposal_items_per_session)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid session-retention proposal limits".to_owned(),
            ));
        }
        self.maximum_proposals_per_session = maximum_proposals_per_session;
        self.maximum_proposal_items_per_session = maximum_proposal_items_per_session;
        Ok(self)
    }

    /// Sets independent whole-session tool-call and approval proof bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless both limits are in
    /// `1..=5_000`.
    pub fn with_tool_payload_limits(
        mut self,
        maximum_tool_calls_per_session: usize,
        maximum_approvals_per_session: usize,
    ) -> Result<Self, AiError> {
        if !(1..=5_000).contains(&maximum_tool_calls_per_session)
            || !(1..=5_000).contains(&maximum_approvals_per_session)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid session-retention tool-payload limits".to_owned(),
            ));
        }
        self.maximum_tool_calls_per_session = maximum_tool_calls_per_session;
        self.maximum_approvals_per_session = maximum_approvals_per_session;
        Ok(self)
    }

    /// Maximum session metadata rows considered in one scan page.
    pub const fn maximum_sessions(self) -> usize {
        self.maximum_sessions
    }

    /// Maximum protected event rows deleted for one session.
    ///
    /// Outside the deleting-session cutoff this applies only to expired
    /// provisional live deltas. After that cutoff it bounds all protected
    /// session event rows.
    pub const fn maximum_live_delta_events_per_session(self) -> usize {
        self.maximum_live_delta_events_per_session
    }

    /// Maximum protected principal-inbox payloads tombstoned for one deleting
    /// session transaction.
    pub const fn maximum_inbox_events_per_session(self) -> usize {
        self.maximum_inbox_events_per_session
    }

    /// Maximum protected context-summary checkpoints deleted for one session.
    pub const fn maximum_context_checkpoints_per_session(self) -> usize {
        self.maximum_context_checkpoints_per_session
    }

    /// Maximum unpurged message rows inspected for one session.
    pub const fn maximum_messages_per_session(self) -> usize {
        self.maximum_messages_per_session
    }

    /// Maximum message blocks deleted for one session transaction.
    pub const fn maximum_message_blocks_per_session(self) -> usize {
        self.maximum_message_blocks_per_session
    }

    /// Maximum attachment rows proved for one deleting session.
    pub const fn maximum_attachments_per_session(self) -> usize {
        self.maximum_attachments_per_session
    }

    /// Maximum attachment-artifact rows proved for one deleting session.
    pub const fn maximum_attachment_artifacts_per_session(self) -> usize {
        self.maximum_attachment_artifacts_per_session
    }

    /// Maximum proposal rows proved for one deleting session.
    pub const fn maximum_proposals_per_session(self) -> usize {
        self.maximum_proposals_per_session
    }

    /// Maximum proposal-item rows proved for one deleting session.
    pub const fn maximum_proposal_items_per_session(self) -> usize {
        self.maximum_proposal_items_per_session
    }

    /// Maximum tool-call rows proved for one deleting session.
    pub const fn maximum_tool_calls_per_session(self) -> usize {
        self.maximum_tool_calls_per_session
    }

    /// Maximum approval rows proved for one deleting session.
    pub const fn maximum_approvals_per_session(self) -> usize {
        self.maximum_approvals_per_session
    }

    /// Maximum run rows used to prove one deleting session is terminal.
    pub const fn maximum_runs_per_session(self) -> usize {
        self.maximum_runs_per_session
    }

    /// Maximum append-only run checkpoints deleted for one session pass under
    /// either the deleting-session or age-expired orphan proof.
    pub const fn maximum_run_checkpoints_per_session(self) -> usize {
        self.maximum_run_checkpoints_per_session
    }
}

impl Default for AiSessionRetentionLimits {
    fn default() -> Self {
        Self {
            maximum_sessions: 50,
            maximum_live_delta_events_per_session: 500,
            maximum_inbox_events_per_session: 500,
            maximum_context_checkpoints_per_session: 100,
            maximum_messages_per_session: 100,
            maximum_message_blocks_per_session: 5_000,
            maximum_proposals_per_session: 100,
            maximum_proposal_items_per_session: 5_000,
            maximum_tool_calls_per_session: 100,
            maximum_approvals_per_session: 100,
            maximum_attachments_per_session: 100,
            maximum_attachment_artifacts_per_session: 100,
            maximum_runs_per_session: 100,
            maximum_run_checkpoints_per_session: 100,
        }
    }
}
