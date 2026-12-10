//! Public capability-broker dispatch entrypoint and lifecycle orchestration.

use crate::{AiError, AiProviderCallResult, AiRunLease};

use super::super::super::application::OrmAiApplicationToolCallService;
use super::super::super::types::{
    AiApplicationToolCallContext, AiPersistedApplicationToolCall, AiToolResultEgressRoute,
    BrokerToolOutcome, ToolExecutionOutcome,
};
use super::egress::BrokerEgressRequest;
use super::finish::BrokerCallFinishInput;
use super::outcome::BoundedBrokerOutcome;

impl OrmAiApplicationToolCallService {
    /// Executes one frozen capability-broker call as an ordinary durable
    /// application tool call.
    ///
    /// `graphql.capabilities.discover` and `graphql.capabilities.describe`
    /// return bounded authority-neutral metadata and never reach a resolver;
    /// only `graphql.capabilities.execute` does, through the exact loaded
    /// binding and [`AiRuntime::execute_query_capability`](crate::AiRuntime::execute_query_capability). The call follows
    /// the same order as every other read: validate, rehydrate, current
    /// policy, fenced row, exact capability, resolver authorization,
    /// disclosure/protection, durable outcome, one model result.
    ///
    /// The offered definition must be exactly the crate-minted broker
    /// definition for the current compact index, so a host cannot widen,
    /// rename, or re-fingerprint the broker surface, and a model cannot call a
    /// broker tool that was not offered for the current index.
    ///
    /// # Errors
    ///
    /// Returns an error for a stale result/lease/context binding, a
    /// non-broker or unoffered tool, oversized arguments, unavailable
    /// protection, a stale fence, or persistence failure. The ordinary and
    /// dynamic coordinator loops classify pre-start unknown, stale, expired,
    /// unauthorized, and over-budget selections and persist one bounded safe
    /// failure through their shared failure boundary; this method never starts
    /// a second row for the same call.
    pub async fn execute_capability_broker_call(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
        delivery: &crate::AiCapabilityDeliveryTurn,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        self.dispatch_capability_broker(lease, provider_result, context, route, delivery)
            .await
    }

    async fn dispatch_capability_broker(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
        delivery: &crate::AiCapabilityDeliveryTurn,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        let admitted = self
            .admit_capability_broker_call(lease, provider_result, &context, &route, delivery)
            .await?;
        let started = self
            .start_capability_broker_call(lease, provider_result, &context, &admitted)
            .await?;
        let lease = &started.active_lease;
        let outcome = self
            .run_capability_broker(
                lease,
                &context,
                started.id,
                provider_result,
                delivery,
                admitted.operation,
            )
            .await;
        let BoundedBrokerOutcome {
            outcome:
                BrokerToolOutcome {
                    execution:
                        ToolExecutionOutcome {
                            state,
                            model_output,
                            classification,
                            source_trust,
                            authorization_code,
                            policy_version,
                            authorization_state_digest,
                            application_audit_ref,
                            failure_code,
                        },
                    disclosure_fingerprint,
                },
            outbound_bytes,
        } = self.bound_capability_broker_outcome(admitted.provider_call, outcome)?;
        let egress = self
            .authorize_capability_broker_egress(
                lease,
                BrokerEgressRequest {
                    id: started.id,
                    provider_result,
                    provider_call: admitted.provider_call,
                    context: &context,
                    route,
                    state,
                    model_output: &model_output,
                    classification,
                    source_trust,
                    authorization_code,
                    outbound_bytes,
                },
            )
            .await?;
        self.finish_capability_broker_call(
            lease,
            BrokerCallFinishInput {
                id: started.id,
                provider_call_key: started.provider_call_key,
                provider_call: admitted.provider_call,
                session: admitted.session,
                policy: &admitted.policy,
                context,
                model_output,
                classification,
                policy_version,
                authorization_state_digest,
                disclosure_fingerprint,
                application_audit_ref,
                failure_code,
                egress,
            },
        )
        .await
    }
}
