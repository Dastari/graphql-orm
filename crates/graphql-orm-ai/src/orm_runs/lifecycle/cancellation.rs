//! Fenced run cancellation observation and wakeup waiting.

use agql_auth::PrincipalReference;

use super::super::types::{AiRunLease, OrmAiRunService};
use crate::persistence::*;
use crate::{AiError, AiRunCancellation, AiRunState};

impl OrmAiRunService {
    /// Observes whether an owner cancellation has already won the exact run
    /// attempt/generation fence.
    pub async fn cancellation(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiRunCancellation>, AiError> {
        let current = AiRunRecord::find_by_id(&self.database, &lease.run_id.0)
            .await
            .map_err(|_| AiError::PersistenceFailed)?
            .ok_or(AiError::NotFound)?;
        let stored_reference: PrincipalReference =
            serde_json::from_value(current.principal_reference.clone())
                .map_err(|_| AiError::PersistenceFailed)?;
        if current.session_id != lease.session_id.0
            || current.input_message_id != lease.input_message_id
            || stored_reference != lease.principal_reference
            || current.attempt_id != Some(lease.attempt_id)
            || current.lease_generation != lease.lease_generation
        {
            return Err(AiError::Conflict);
        }
        if current.state != AiRunState::Cancelled.as_str() {
            return Ok(None);
        }
        let request_id = current
            .cancellation_request_id
            .ok_or(AiError::PersistenceFailed)?;
        let requested_at = current
            .cancellation_requested_at
            .ok_or(AiError::PersistenceFailed)?;
        Ok(Some(AiRunCancellation::new(
            lease.session_id,
            lease.run_id,
            request_id,
            requested_at,
        )))
    }

    /// Waits for a process-local wakeup or the bounded durable polling
    /// deadline, then reads the authoritative cancellation state.
    pub async fn wait_for_cancellation(
        &self,
        lease: &AiRunLease,
        maximum_wait: std::time::Duration,
    ) -> Result<Option<AiRunCancellation>, AiError> {
        // Listen first, then read: a cancellation committed and announced
        // between the read and the wait still wakes this call.
        let subscription = self.cancellation_hub.as_ref().map(|hub| hub.subscribe());
        if let Some(cancellation) = self.cancellation(lease).await? {
            return Ok(Some(cancellation));
        }
        if maximum_wait.is_zero() {
            return Ok(None);
        }
        if let Some(subscription) = subscription {
            subscription.wait(lease.run_id, maximum_wait).await;
        } else {
            tokio::time::sleep(maximum_wait).await;
        }
        self.cancellation(lease).await
    }
}
