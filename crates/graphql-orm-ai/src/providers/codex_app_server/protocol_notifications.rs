//! Inbound usage, read-state, remote-control, notice and warning events.

use serde_json::Value;

use super::constants::{
    DEPRECATION_NOTICE, MAXIMUM_RUNTIME_WARNING_BYTES_PER_WINDOW,
    MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES, MAXIMUM_RUNTIME_WARNINGS_PER_WINDOW,
    OPTED_OUT_NOTIFICATION_METHODS, REMOTE_CONTROL_STATUS_CHANGED, RUNTIME_WARNING,
};
use super::protocol_actor::AiCodexAppServerProtocolActor;
use super::protocol_envelopes::{
    CodexAppServerNotificationEnvelope, DeprecationNoticeParams, DisabledRemoteControlStatusParams,
    ReadStateChangedEnvelope, RuntimeWarningParams, UnreadPosition, validate_thread_token_usage,
};
use super::protocol_types::{
    AiCodexAppServerInbound, ClientMethod, ThreadLifecycleOperation, ThreadLifecyclePhase,
};
use super::validation::{valid_identifier, valid_reference};
use crate::ProviderError;
use crate::providers::harness_tolerance::{
    MAXIMUM_UNKNOWN_NOTIFICATIONS, tolerates_unknown_notification,
};

impl AiCodexAppServerProtocolActor {
    pub(super) fn ignore_read_state_notification(
        &mut self,
        frame: &[u8],
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        // Exact literal matching bounds and sanitizes the only logged method:
        // peer-provided names and params never reach tracing or stored state.
        if frame.len() > 8 * 1024
            || !self.initialization_complete
            || self.thread_lifecycle_phase != ThreadLifecyclePhase::Complete
            || self.deleting_thread_id.is_some()
            || self.thread_absence_scan.is_some()
            || self.pending.values().any(|method| {
                matches!(
                    method,
                    ClientMethod::TurnInterrupt
                        | ClientMethod::ThreadDelete
                        | ClientMethod::ThreadList
                )
            })
            || self.ignored_notification_count >= 32
        {
            return Err(ProviderError::Rejected);
        }
        // Decode the original bytes into a closed typed envelope too: going
        // through Value alone would erase duplicate keys inside params.
        let envelope: ReadStateChangedEnvelope =
            serde_json::from_slice(frame).map_err(|_| ProviderError::Rejected)?;
        let params = envelope.params;
        if !valid_reference(&params.thread_id)
            || self.active_thread_id.as_deref() != Some(params.thread_id.as_str())
            || !valid_reference(&params.read_state.revision)
            || matches!(&params.read_state.first_unread,
                Some(UnreadPosition::Turn { turn_id }) if !valid_reference(turn_id))
        {
            return Err(ProviderError::Rejected);
        }
        self.ignored_notification_count += 1;
        tracing::warn!(
            method = "thread/readState/changed",
            "ignored Codex notification"
        );
        Ok(AiCodexAppServerInbound::IgnoredNotification)
    }

    /// Drops one unknown notification that reports no effect and names no
    /// other thread. Every other unknown notification is rejected.
    ///
    /// The notifications that initialization opts out of are known. They keep
    /// their reviewed refusal, because some of them report approvals, settings
    /// or unconstrained content.
    pub(super) fn ignore_unknown_notification(
        &mut self,
        notification: &CodexAppServerNotificationEnvelope,
        frame_bytes: usize,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        let params = notification
            .params
            .as_object()
            .ok_or(ProviderError::Rejected)?;
        let names_another_thread = params.get("threadId").is_some_and(|thread_id| {
            thread_id
                .as_str()
                .is_none_or(|thread_id| self.active_thread_id.as_deref() != Some(thread_id))
        });
        if !self.initialization_complete
            || self.thread_lifecycle_phase == ThreadLifecyclePhase::Deleted
            || self.deleting_thread_id.is_some()
            || self.thread_absence_scan.is_some()
            || self.pending.values().any(|method| {
                matches!(
                    method,
                    ClientMethod::TurnInterrupt
                        | ClientMethod::ThreadDelete
                        | ClientMethod::ThreadList
                )
            })
            || names_another_thread
            || OPTED_OUT_NOTIFICATION_METHODS.contains(&notification.method.as_str())
            || self.unknown_notification_count >= MAXIMUM_UNKNOWN_NOTIFICATIONS
            || !tolerates_unknown_notification(
                &notification.method,
                params,
                &["threadId"],
                frame_bytes,
            )
        {
            return Err(ProviderError::Rejected);
        }
        self.unknown_notification_count += 1;
        tracing::debug!("dropped an unknown informational Codex notification");
        Ok(AiCodexAppServerInbound::IgnoredNotification)
    }

    pub(super) fn accept_retained_usage_snapshot(
        &mut self,
        params: &Value,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        let usage = validate_thread_token_usage(params)?;
        if !self.initialization_complete
            || self.retained_usage_snapshot_observed
            || self.thread_lifecycle_operation != Some(ThreadLifecycleOperation::Resume)
            || self.active_thread_id.as_deref() != Some(usage.thread_id.as_str())
            || self.pending_turn_thread_id.is_some()
            || self.active_turn_id.is_some()
            || !matches!(
                self.thread_lifecycle_phase,
                ThreadLifecyclePhase::AwaitingResponseAndStarted
                    | ThreadLifecyclePhase::AwaitingResponse
                    | ThreadLifecyclePhase::AwaitingStarted
                    | ThreadLifecyclePhase::Complete
            )
        {
            return Err(ProviderError::Rejected);
        }
        self.retained_usage_snapshot_observed = true;
        if self.thread_lifecycle_phase == ThreadLifecyclePhase::AwaitingStarted
            && self.thread_lifecycle_operation == Some(ThreadLifecycleOperation::Resume)
        {
            self.thread_lifecycle_phase = ThreadLifecyclePhase::Complete;
        }
        Ok(AiCodexAppServerInbound::RetainedResumeUsageSnapshot)
    }

    pub(super) fn accept_disabled_remote_control_status(
        &mut self,
        notification: CodexAppServerNotificationEnvelope,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        let params: DisabledRemoteControlStatusParams =
            serde_json::from_value(notification.params).map_err(|_| ProviderError::Rejected)?;
        if notification.method != REMOTE_CONTROL_STATUS_CHANGED
            || !valid_identifier(&params.server_name)
            || !valid_identifier(&params.installation_id)
            || !self.initialization_complete
            || self.remote_control_disabled_observed
            || matches!(
                self.thread_lifecycle_phase,
                ThreadLifecyclePhase::AwaitingStarted
                    | ThreadLifecyclePhase::Complete
                    | ThreadLifecyclePhase::Deleted
            )
            || self.pending_turn_thread_id.is_some()
            || self.active_turn_id.is_some()
        {
            return Err(ProviderError::Rejected);
        }
        self.remote_control_disabled_observed = true;
        Ok(AiCodexAppServerInbound::RemoteControlDisabled)
    }

    pub(super) fn accept_deprecation_notice(
        &mut self,
        notification: CodexAppServerNotificationEnvelope,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        // Codex 0.154 emits this unthreaded schema-defined notice before the
        // thread/resume response. Correlate it to that sole outstanding RPC;
        // it is never evidence that resume succeeded or any capability exists.
        let params: DeprecationNoticeParams =
            serde_json::from_value(notification.params).map_err(|_| ProviderError::Rejected)?;
        let details = params.details.as_deref().unwrap_or_default();
        let message_bytes = params
            .summary
            .len()
            .checked_add(details.len())
            .ok_or(ProviderError::Rejected)?;
        let next_bytes = self
            .runtime_warning_bytes
            .checked_add(message_bytes)
            .ok_or(ProviderError::Rejected)?;
        if notification.method != DEPRECATION_NOTICE
            || !self.initialization_complete
            || self.thread_lifecycle_operation != Some(ThreadLifecycleOperation::Resume)
            || !matches!(
                self.thread_lifecycle_phase,
                ThreadLifecyclePhase::AwaitingResponseAndStarted
                    | ThreadLifecyclePhase::AwaitingResponse
            )
            || self.pending.len() != 1
            || !self
                .pending
                .values()
                .any(|method| *method == ClientMethod::ThreadResume)
            || self.active_thread_id.is_none()
            || self.pending_turn_thread_id.is_some()
            || self.active_turn_id.is_some()
            || self.deleting_thread_id.is_some()
            || self.thread_absence_scan.is_some()
            || params.summary.trim().is_empty()
            || params.summary.chars().any(char::is_control)
            || details
                .chars()
                .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
            || message_bytes > MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES
            || self.runtime_warning_count >= MAXIMUM_RUNTIME_WARNINGS_PER_WINDOW
            || next_bytes > MAXIMUM_RUNTIME_WARNING_BYTES_PER_WINDOW
        {
            return Err(ProviderError::Rejected);
        }
        self.runtime_warning_count += 1;
        self.runtime_warning_bytes = next_bytes;
        Ok(AiCodexAppServerInbound::RuntimeWarning)
    }

    pub(super) fn accept_runtime_warning(
        &mut self,
        notification: CodexAppServerNotificationEnvelope,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        let params: RuntimeWarningParams =
            serde_json::from_value(notification.params).map_err(|_| ProviderError::Rejected)?;
        let active_thread_id = self.active_thread_id.as_deref();
        let message_bytes = params.message.len();
        let next_bytes = self
            .runtime_warning_bytes
            .checked_add(message_bytes)
            .ok_or(ProviderError::Rejected)?;
        let pending_resume_response = self
            .pending
            .values()
            .any(|method| *method == ClientMethod::ThreadResume);
        let resume_correlated = self.thread_lifecycle_operation
            == Some(ThreadLifecycleOperation::Resume)
            && active_thread_id.is_some()
            && self.pending_turn_thread_id.is_none()
            && self.active_turn_id.is_none()
            && match self.thread_lifecycle_phase {
                ThreadLifecyclePhase::AwaitingResponseAndStarted
                | ThreadLifecyclePhase::AwaitingResponse => {
                    pending_resume_response && self.pending.len() == 1
                }
                ThreadLifecyclePhase::AwaitingStarted => self.pending.is_empty(),
                ThreadLifecyclePhase::Complete => {
                    self.retained_usage_snapshot_observed && self.pending.is_empty()
                }
                ThreadLifecyclePhase::Ready | ThreadLifecyclePhase::Deleted => false,
            };
        // A schema-defined warning may precede the first thread/start response.
        // A thread target preceding the first binding is staged against the sole
        // outstanding start RPC. The response and started notification must
        // subsequently bind that exact ID; the warning grants no active thread.
        let start_correlated = self.thread_lifecycle_operation
            == Some(ThreadLifecycleOperation::Start)
            && self.pending_turn_thread_id.is_none()
            && self.active_turn_id.is_none()
            && match self.thread_lifecycle_phase {
                ThreadLifecyclePhase::AwaitingResponseAndStarted
                | ThreadLifecyclePhase::AwaitingResponse => {
                    self.pending.len() == 1
                        && self
                            .pending
                            .values()
                            .any(|method| *method == ClientMethod::ThreadStart)
                }
                ThreadLifecyclePhase::AwaitingStarted => self.pending.is_empty(),
                ThreadLifecyclePhase::Ready
                | ThreadLifecyclePhase::Complete
                | ThreadLifecyclePhase::Deleted => false,
            };
        let turn_correlated = active_thread_id.is_some()
            && self.thread_lifecycle_phase == ThreadLifecyclePhase::Complete
            && self.pending_turn_thread_id.as_deref() == active_thread_id
            && (self
                .pending
                .values()
                .any(|method| *method == ClientMethod::TurnStart)
                || self.turn_response_observed
                || self.turn_started_observed);
        if notification.method != RUNTIME_WARNING
            || !self.initialization_complete
            || self.deleting_thread_id.is_some()
            || self.thread_absence_scan.is_some()
            || (!start_correlated && !resume_correlated && !turn_correlated)
            || params.thread_id.as_deref().is_some_and(|thread_id| {
                !valid_reference(thread_id)
                    || match active_thread_id {
                        Some(expected) => thread_id != expected,
                        None => {
                            !start_correlated
                                || self
                                    .pending_start_warning_thread_id
                                    .as_deref()
                                    .is_some_and(|expected| thread_id != expected)
                        }
                    }
            })
            || params.message.trim().is_empty()
            || message_bytes > MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES
            || params.message.chars().any(char::is_control)
            || self.runtime_warning_count >= MAXIMUM_RUNTIME_WARNINGS_PER_WINDOW
            || next_bytes > MAXIMUM_RUNTIME_WARNING_BYTES_PER_WINDOW
        {
            return Err(ProviderError::Rejected);
        }
        if start_correlated && active_thread_id.is_none() && params.thread_id.is_some() {
            self.pending_start_warning_thread_id = params.thread_id;
        }
        self.runtime_warning_count += 1;
        self.runtime_warning_bytes = next_bytes;
        Ok(AiCodexAppServerInbound::RuntimeWarning)
    }
}
