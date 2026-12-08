//! Top-level supervised coordinator struct, construction, and provider-run lifecycle helpers.

use std::sync::Arc;

use agql_auth::Clock;

use super::boundaries::{
    AiAgentAutomaticMutationExecutor, AiAgentSupervisedApprovalStager,
    AiAgentSupervisedCheckpointControl, AiAgentSupervisedResumeExecutor,
};
use super::native::NativeServices;
use super::plan::{AiSupervisedAgentTurnPlan, AiSupervisedAgentTurnPlanner};
use super::types::{AiSupervisedAgentCoordinatorLimits, AiSupervisedAgentRunOutcome};
use crate::{
    AiAgentCheckpointWriter, AiAgentLoopGuard, AiAgentProviderOutputWriter,
    AiAgentProviderTurnExecutor, AiAgentRuleResolver, AiAgentRunControl, AiError, AiRuleRunUsage,
    AiRunLease, OrmAiApplicationToolCallService, OrmAiConsequentialToolCallService,
    OrmAiCoordinatorCheckpointService,
};

/// Top-level coordinator for sequential, human-approved mutations.
///
/// Each provider turn may finish normally or request exactly one supervised
/// mutation. The coordinator checkpoints the provider turn before staging a
/// server-previewed approval and returns without heartbeating the human wait.
/// A later approved claim executes through [`crate::OrmAiSupervisedResumeService`],
/// adopts the exact protected result, consumes it once before transport, and
/// continues. Read-only, mixed, parallel, stateless, autonomous, and
/// model-authored GraphQL tool paths remain closed.
pub struct AiSupervisedAgentCoordinator {
    pub(super) run_control: Arc<dyn AiAgentRunControl>,
    pub(super) provider_executor: Arc<dyn AiAgentProviderTurnExecutor>,
    pub(super) output_writer: Arc<dyn AiAgentProviderOutputWriter>,
    pub(super) checkpoint_writer: Arc<dyn AiAgentCheckpointWriter>,
    pub(super) checkpoint_control: Arc<dyn AiAgentSupervisedCheckpointControl>,
    pub(super) approval_stager: Arc<dyn AiAgentSupervisedApprovalStager>,
    pub(super) automatic_executor: Arc<dyn AiAgentAutomaticMutationExecutor>,
    pub(super) resume_executor: Arc<dyn AiAgentSupervisedResumeExecutor>,
    pub(super) rule_resolver: Arc<dyn AiAgentRuleResolver>,
    pub(super) planner: Arc<dyn AiSupervisedAgentTurnPlanner>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) limits: AiSupervisedAgentCoordinatorLimits,
    pub(super) provider_session_service: Option<Arc<dyn crate::AiProviderSessionService>>,
    pub(super) native_services: Option<Arc<NativeServices>>,
}

// A definitely unstarted replacement is a new polling pass, not a nested
// invocation retaining the first pass's entire frame and local proofs.
pub(super) struct UnstartedTurnRetry {
    pub(super) lease: AiRunLease,
    pub(super) guard: AiAgentLoopGuard,
    pub(super) plan: AiSupervisedAgentTurnPlan,
    pub(super) rule_usage: AiRuleRunUsage,
}

pub(super) enum SupervisedTurnStep {
    Finished(AiSupervisedAgentRunOutcome),
    Retry(Box<UnstartedTurnRetry>),
}

impl AiSupervisedAgentCoordinator {
    /// Creates the supervised coordinator from proof-preserving boundaries.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        run_control: Arc<dyn AiAgentRunControl>,
        provider_executor: Arc<dyn AiAgentProviderTurnExecutor>,
        output_writer: Arc<dyn AiAgentProviderOutputWriter>,
        checkpoint_writer: Arc<dyn AiAgentCheckpointWriter>,
        checkpoint_control: Arc<dyn AiAgentSupervisedCheckpointControl>,
        approval_stager: Arc<dyn AiAgentSupervisedApprovalStager>,
        automatic_executor: Arc<dyn AiAgentAutomaticMutationExecutor>,
        resume_executor: Arc<dyn AiAgentSupervisedResumeExecutor>,
        rule_resolver: Arc<dyn AiAgentRuleResolver>,
        planner: Arc<dyn AiSupervisedAgentTurnPlanner>,
        clock: Arc<dyn Clock>,
        limits: AiSupervisedAgentCoordinatorLimits,
    ) -> Self {
        Self {
            run_control,
            provider_executor,
            output_writer,
            checkpoint_writer,
            checkpoint_control,
            approval_stager,
            automatic_executor,
            resume_executor,
            rule_resolver,
            planner,
            clock,
            limits,
            provider_session_service: None,
            native_services: None,
        }
    }

    /// Enables retained-session execution, wait reclaim, and terminal commit.
    #[must_use]
    pub fn with_provider_session_service(
        mut self,
        service: Arc<dyn crate::AiProviderSessionService>,
    ) -> Self {
        self.provider_session_service = Some(service);
        self
    }

    /// Enables the explicit mixed native lifecycle with protected candidate and checkpoint services.
    #[must_use]
    pub fn with_classified_native_tools(
        mut self,
        applications: Arc<OrmAiApplicationToolCallService>,
        consequential: Arc<OrmAiConsequentialToolCallService>,
        checkpoints: Arc<OrmAiCoordinatorCheckpointService>,
    ) -> Self {
        self.native_services = Some(Arc::new(NativeServices {
            applications,
            consequential,
            checkpoints,
        }));
        self
    }

    pub(super) async fn invalidate_result_provider_session(
        &self,
        result: &crate::AiProviderCallResult,
        reason: &str,
    ) {
        if let (Some(service), Some(claim)) = (
            &self.provider_session_service,
            result.provider_session_claim(),
        ) {
            let _ = service.require_cleanup(claim, reason).await;
        }
    }

    pub(super) async fn close_provider_run(
        &self,
        lease: &AiRunLease,
        result: &Result<AiSupervisedAgentRunOutcome, AiError>,
    ) {
        use crate::AiProviderRunCloseReason;
        let reason = match result {
            Ok(AiSupervisedAgentRunOutcome::Completed { .. }) => {
                AiProviderRunCloseReason::Completed
            }
            Ok(AiSupervisedAgentRunOutcome::WaitingApproval { .. }) => {
                AiProviderRunCloseReason::Parked
            }
            Ok(AiSupervisedAgentRunOutcome::Failed { .. }) => AiProviderRunCloseReason::Failed,
            Ok(AiSupervisedAgentRunOutcome::Cancelled { .. }) => {
                AiProviderRunCloseReason::Cancelled
            }
            Ok(AiSupervisedAgentRunOutcome::RecoveryRequired { .. }) => {
                AiProviderRunCloseReason::RecoveryRequired
            }
            Err(_) => AiProviderRunCloseReason::LeaseLost,
        };
        // Inner execution has settled its durable outcome/checkpoint before
        // releasing this exact attempt's process. Closing does not delete its
        // retained cursor or grant permission to replay tools. A later claim
        // reopens the persisted continuation under its fresh authorization.
        // As in the read-only coordinator, cleanup cannot rewrite the durable
        // outcome, and each adapter retains its bounded kill-on-drop fallback.
        let _ = self.provider_executor.close_run(lease, reason).await;
    }
}
