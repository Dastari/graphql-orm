//! Public and crate-internal entry points orchestrating unexecuted failure persistence.

use crate::{AiApplicationToolFailureCode, AiError, AiProviderCallResult, AiRunLease};

use super::super::application::OrmAiApplicationToolCallService;
use super::super::types::{
    AiApplicationToolCallContext, AiPersistedApplicationToolCall, AiToolResultEgressRoute,
};

impl OrmAiApplicationToolCallService {
    /// Persists one deterministic read rejection through the same fenced row,
    /// protected event, egress, and continuation path used by successful tool
    /// calls. This is also used when current policy rejects before resolver
    /// dispatch; no synthetic in-memory failure is authoritative.
    ///
    /// # Errors
    ///
    /// Returns an error for stale fences/bindings, unavailable protection,
    /// denied egress auditing, or irreconcilable persistence state.
    pub async fn persist_safe_read_failure(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
        code: AiApplicationToolFailureCode,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        self.persist_unexecuted_failure(
            lease,
            provider_result,
            context,
            route,
            code,
            "read_only",
            false,
        )
        .await
    }

    // Called only by the read rejection path or the crate-owned native
    // classification boundary, before that boundary dispatches any executor.
    // This receipt does not attest absence of earlier domain/idempotency work.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::orm_tools) async fn persist_unexecuted_failure(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
        code: AiApplicationToolFailureCode,
        risk: &str,
        native_preflight: bool,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        let prepared = self
            .prepare_unexecuted_failure(
                lease,
                provider_result,
                context,
                &route,
                code,
                native_preflight,
            )
            .await?;
        let active_lease = self
            .begin_unexecuted_failure(lease, provider_result, &prepared, risk, native_preflight)
            .await?;
        let evaluated = self
            .evaluate_unexecuted_failure_egress(&active_lease, provider_result, &prepared, route)
            .await?;
        self.finish_unexecuted_failure(active_lease, prepared, evaluated)
            .await
    }
}
