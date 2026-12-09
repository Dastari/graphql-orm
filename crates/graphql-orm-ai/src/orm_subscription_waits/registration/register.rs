use super::types::PreparedWaitBundle;
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::orm_subscription_waits::types::{
    AiRegisteredSubscriptionWait, AiSubscriptionWaitRegistrationContext,
};
use crate::{AiError, AiProviderCallResult, AiRunLease, AiSubscriptionWaiterId, AiToolCallId};

impl OrmAiSubscriptionWaitService {
    /// Compiles, freshly authorizes and durably suspends one exact provider
    /// subscription-capability call.
    ///
    /// Exactly one subscription call must be present in the completed provider
    /// turn. The compiled document/variables/selection/condition are protected;
    /// only fixed hashes and logical IDs remain in safe columns. A semantic
    /// ReplayThenLive descriptor without a matching source registration fails
    /// closed.
    ///
    /// # Errors
    ///
    /// Returns an error for stale capability/source/schema/lease/rule/session
    /// bindings, denied current principal/access/tool/source authorization,
    /// unavailable protection, unsafe cursor capture or persistence conflict.
    pub async fn register_wait(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiSubscriptionWaitRegistrationContext,
    ) -> Result<AiRegisteredSubscriptionWait, AiError> {
        let preauthorized = self
            .preauthorize_wait_registration(lease, provider_result, &context)
            .await?;
        let PreparedWaitBundle {
            prepared,
            now,
            expires_at,
        } = self
            .prepare_wait_registration(lease, provider_result, context, preauthorized)
            .await?;
        let waiter_id = AiSubscriptionWaiterId(prepared.waiter_id);
        let tool_call_id = AiToolCallId(prepared.tool_call_id);
        let waiter_fingerprint = prepared.waiter_fingerprint.clone();
        let parked_provider_session = if provider_result.provider_session_claim().is_some() {
            let service = self
                .provider_session_service
                .as_ref()
                .ok_or(AiError::RuntimeNotReady)?
                .clone();
            let identity = crate::AiProviderSessionWaitIdentity::subscription(waiter_id.0)?;
            let request = provider_result.provider_session_wait_park_request(
                lease,
                identity,
                prepared.source_checkpoint_id,
                prepared.source_checkpoint_fingerprint.clone(),
            )?;
            let parked = match service.park_for_wait(lease, request.clone()).await {
                Ok(parked) => parked,
                Err(error) => {
                    let _ = service
                        .require_wait_handoff_cleanup(
                            &request,
                            "provider_session_subscription_park_failed",
                        )
                        .await;
                    return Err(error);
                }
            };
            Some((service, parked))
        } else {
            None
        };
        if let Err(error) = self.persist_registration(lease, prepared, now).await {
            if let Some((service, parked)) = &parked_provider_session {
                let _ = service
                    .require_parked_wait_cleanup(
                        parked,
                        "provider_session_subscription_registration_failed",
                    )
                    .await;
            }
            return Err(error);
        }
        if let Some((service, parked)) = parked_provider_session {
            // The durable waiter graph is authoritative after registration.
            // Confirmation is idempotent, and provider-session maintenance
            // converges an indeterminate response from the same graph. Never
            // return an ordinary registration error after the run lease was
            // released, because that could replay the provider tool request.
            let _ = service.confirm_parked_wait(&parked).await;
        }
        Ok(AiRegisteredSubscriptionWait {
            waiter_id,
            tool_call_id,
            run_id: lease.run_id(),
            expires_at,
            waiter_fingerprint,
        })
    }
}
