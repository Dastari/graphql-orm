//! Durable ORM-backed run leasing, fencing, and recovery.

mod approval_handoff;
mod approvals;
mod checkpoints;
mod dependents;
mod events;
mod fencing;
mod lifecycle;
pub(crate) mod native_checkpoints;
mod prepared;
mod recovery;
mod tool_calls;
mod tool_media;
mod types;

#[cfg(test)]
mod checkpoint_parity;
#[cfg(all(test, feature = "sqlite"))]
#[path = "orm_run_heartbeat_tests.rs"]
mod heartbeat_contention_tests;
#[cfg(all(test, feature = "sqlite"))]
mod tests_completion;
#[cfg(test)]
mod tests_effect_evidence_upgrade;
#[cfg(all(test, feature = "sqlite"))]
mod tests_lifecycle;
#[cfg(all(test, feature = "sqlite"))]
mod tests_native_approvals;
#[cfg(all(test, feature = "sqlite"))]
mod tests_native_checkpoints;
#[cfg(all(test, feature = "sqlite"))]
mod tests_recovery;
#[cfg(all(test, feature = "sqlite"))]
mod tests_recovery_policy;
#[cfg(all(test, feature = "sqlite"))]
mod tests_support;

pub(crate) use checkpoints::reservation_parked_for_approval;
pub(crate) use dependents::{
    CONSEQUENTIAL_CALL_STARTED, MissingToolStepPolicy, OWNER_CANCELLED_EFFECT_UNCERTAIN_CODE,
    abandon_native_approval_candidates, carried_effect_free_generation, close_abandoned_run_work,
    close_open_tool_calls_of_run, close_run_dependents, close_run_dependents_with_calls,
    close_run_step_record, close_tool_call_record, closed_wait_state, expire_approval_record,
    expire_open_approvals_of_run, is_consequential_risk, run_consequential_tool_dispatch_possible,
    run_produced_assistant_output, run_provider_dispatch_possible,
    visible_provider_reservation_open,
};
pub(crate) use events::{
    PROVIDER_SESSION_REBOUND_EVENT, PROVIDER_SESSION_RESET_EVENT, append_attempt_outcome,
    append_terminal_run_event, append_terminal_run_event_with_filtering,
    append_terminal_run_event_with_step_policy, open_metadata_only_event,
    open_terminal_event_metadata, provider_session_event_metadata,
};
#[cfg(feature = "provider-openai-core")]
pub(crate) use events::{session_accepts_terminal_event, terminal_event_session};
pub(crate) use fencing::{
    DEFAULT_TRANSACTION_RETRIES, canonical_second, coordinator_checkpoint_hash, exact_state,
    final_output_checkpoint_hash, lease_from_record, load_and_validate_active_lease,
    require_current_lease_epoch, retry_transaction, timestamp_at_or_before, validate_worker_id,
};
pub(crate) use prepared::{
    PreparedApprovalConsumption, PreparedApprovalProviderWait, PreparedApprovalRequest,
    PreparedApprovalWaitCancellation, PreparedApprovalWaitOutcome,
    PreparedApprovalWaitReconciliation, PreparedContextCheckpoint, PreparedContextCheckpointSource,
    PreparedCoordinatorCheckpoint, PreparedCoordinatorCheckpointTool, PreparedLiveDeltaEvent,
    PreparedNativeCheckpointBinding, PreparedProposal, PreparedProviderActivityEvent,
    PreparedProviderBlock, PreparedProviderOutput, PreparedToolCallFinish, PreparedToolCallStart,
    PreparedToolLifecycleEvent, PreparedUiIntentEvent,
};
pub(crate) use recovery::{
    is_linked_row_not_visible, missing_linked_row, missing_row_failure,
    recovery_filtering_excluded, stamp_run_recovery_progress,
};
pub use types::{
    AiApprovedRunClaim, AiRunCompletion, AiRunLease, AiRunRecoveryReport, AiRunServiceLimits,
    OrmAiRunService,
};
