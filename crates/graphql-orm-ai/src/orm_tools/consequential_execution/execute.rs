use crate::{AiApprovalId, AiError, AiRunLease, AiToolCallId};

use super::super::consequential::OrmAiConsequentialToolCallService;
use super::super::types::{AiConsequentialToolCallOutcome, AiToolResultEgressRoute};
use super::dispatch::DispatchedApprovedStep;
use super::egress::AuthorizedApprovedEgressStep;

impl OrmAiConsequentialToolCallService {
    /// Rebuilds and consumes one exact approval, then executes the ordinary
    /// registered resolver under freshly recomputed authorization.
    ///
    /// An execution/timeout/post-side-effect ambiguity terminally closes the
    /// run as `RecoveryRequired`; the consumed approval and mutation are never
    /// automatically replayed. A successful resolver result is bounded,
    /// statically classified, protected, separately egress-authorized and
    /// atomically fenced exactly like a read-only tool result.
    ///
    /// # Errors
    ///
    /// Fails closed for stale lease/approval/tool/resource/policy bindings,
    /// current access denial before consumption, malformed protected state,
    /// unavailable protection, or persistence failure. Resolver ambiguity is
    /// returned as a durable [`AiConsequentialToolCallOutcome::RecoveryRequired`]
    /// when the current fence can commit that terminal fact.
    pub async fn execute_approved(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        tool_call_id: AiToolCallId,
        route: AiToolResultEgressRoute,
    ) -> Result<AiConsequentialToolCallOutcome, AiError> {
        let prepared = crate::orm_support::heap_future(|| {
            self.prepare_approved_execution(lease, approval_id, tool_call_id, route)
        })
        .await?;
        let dispatched = match crate::orm_support::heap_future(|| {
            self.consume_and_dispatch_approved(lease, approval_id, tool_call_id, prepared)
        })
        .await?
        {
            DispatchedApprovedStep::Executed(dispatched) => *dispatched,
            DispatchedApprovedStep::Recovery(outcome) => return Ok(outcome),
        };
        let authorized = match crate::orm_support::heap_future(|| {
            self.authorize_approved_result_egress(tool_call_id, dispatched)
        })
        .await?
        {
            AuthorizedApprovedEgressStep::Authorized(authorized) => *authorized,
            AuthorizedApprovedEgressStep::Recovery(outcome) => return Ok(outcome),
        };
        crate::orm_support::heap_future(|| {
            self.protect_and_finish_approved(approval_id, tool_call_id, authorized)
        })
        .await
    }
}
