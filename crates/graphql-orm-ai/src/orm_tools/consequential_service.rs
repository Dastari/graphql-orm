//! Consequential tool-call service construction and configuration.
use super::*;

impl OrmAiConsequentialToolCallService {
    pub(crate) fn application_tools(&self) -> &OrmAiApplicationToolCallService {
        &self.application_tools
    }

    /// Creates a supervised consequential tool service.
    pub fn new(
        run_service: OrmAiRunService,
        runtime: Arc<AiRuntime>,
        approval_service: OrmAiApprovalService,
        preview_builder: Arc<dyn AiCanonicalActionPreviewBuilder>,
        egress_audit: Arc<dyn AiEgressDecisionAudit>,
        clock: Arc<dyn Clock>,
        limits: AiApplicationToolCallLimits,
    ) -> Self {
        Self {
            application_tools: OrmAiApplicationToolCallService::new(
                run_service,
                runtime,
                egress_audit,
                clock,
                limits,
            ),
            approval_service,
            preview_builder,
            provider_session_service: None,
            rule_resolver: None,
        }
    }

    /// Lets this service execute approvals of generated mutations reached
    /// through the fixed capability broker.
    ///
    /// For a broker-routed tool call, finalization and approved execution
    /// resolve current hierarchical rules with `rule_resolver` for the exact
    /// claimed lease and scope. They refuse unless those rules are the ones
    /// that admitted the mutation (bound in the call's protected evidence)
    /// and still admit its own fingerprint as a one-shot supervised write,
    /// once before the approval is consumed and again immediately before
    /// the resolver is dispatched. Without a resolver every broker-routed
    /// approval is refused. Direct calls are unaffected. Use the same
    /// resolver as the classified coordinator.
    #[must_use]
    pub fn with_rule_resolver(
        mut self,
        rule_resolver: Arc<dyn crate::AiAgentRuleResolver>,
    ) -> Self {
        self.rule_resolver = Some(rule_resolver);
        self
    }

    /// Re-proves the rule admission of one broker-routed approval.
    pub(super) async fn brokered_approval_rules_admit(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
        resolved: &ResolvedApplicationCall,
    ) -> Result<(), AiError> {
        let rules = self.rule_resolver.as_ref().ok_or(AiError::Forbidden)?;
        let rule_fingerprint = resolved
            .rule_fingerprint
            .as_deref()
            .ok_or(AiError::Conflict)?;
        brokered_rules_admit(
            rules.as_ref(),
            lease,
            scope,
            rule_fingerprint,
            &resolved.tool_fingerprint,
            (ToolMaturity::SupervisedWrite, AiApprovalRule::OneShot),
        )
        .await
    }

    /// Enables exact retained-session parking across approval waits.
    #[must_use]
    pub fn with_provider_session_service(
        mut self,
        service: Arc<dyn crate::AiProviderSessionService>,
    ) -> Self {
        self.provider_session_service = Some(service);
        self
    }
}
