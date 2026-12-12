//! Supervised coordinator struct definition, constructors, and session
//! invalidation helper.

use std::sync::Arc;

use agql_auth::Clock;

use super::boundaries::{
    AiAgentAutomaticMutationExecutor, AiAgentSupervisedApprovalStager,
    AiAgentSupervisedCheckpointControl, AiAgentSupervisedResumeExecutor,
};
use super::native;
use super::plan::AiSupervisedAgentTurnPlanner;
use super::types::AiSupervisedAgentCoordinatorLimits;
use crate::{
    AiAgentCheckpointWriter, AiAgentProviderOutputWriter, AiAgentProviderTurnExecutor,
    AiAgentRuleResolver, AiAgentRunControl, OrmAiApplicationToolCallService,
    OrmAiConsequentialToolCallService, OrmAiCoordinatorCheckpointService,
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
    pub(in crate::orm_supervised_coordinator) run_control: Arc<dyn AiAgentRunControl>,
    pub(in crate::orm_supervised_coordinator) provider_executor:
        Arc<dyn AiAgentProviderTurnExecutor>,
    pub(in crate::orm_supervised_coordinator) output_writer: Arc<dyn AiAgentProviderOutputWriter>,
    pub(in crate::orm_supervised_coordinator) checkpoint_writer: Arc<dyn AiAgentCheckpointWriter>,
    pub(in crate::orm_supervised_coordinator) checkpoint_control:
        Arc<dyn AiAgentSupervisedCheckpointControl>,
    pub(in crate::orm_supervised_coordinator) approval_stager:
        Arc<dyn AiAgentSupervisedApprovalStager>,
    pub(in crate::orm_supervised_coordinator) automatic_executor:
        Arc<dyn AiAgentAutomaticMutationExecutor>,
    pub(in crate::orm_supervised_coordinator) resume_executor:
        Arc<dyn AiAgentSupervisedResumeExecutor>,
    pub(in crate::orm_supervised_coordinator) rule_resolver: Arc<dyn AiAgentRuleResolver>,
    pub(in crate::orm_supervised_coordinator) planner: Arc<dyn AiSupervisedAgentTurnPlanner>,
    pub(in crate::orm_supervised_coordinator) clock: Arc<dyn Clock>,
    pub(in crate::orm_supervised_coordinator) limits: AiSupervisedAgentCoordinatorLimits,
    pub(in crate::orm_supervised_coordinator) provider_session_service:
        Option<Arc<dyn crate::AiProviderSessionService>>,
    pub(in crate::orm_supervised_coordinator) native_services: Option<Arc<native::NativeServices>>,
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
        self.native_services = Some(Arc::new(native::NativeServices {
            applications,
            consequential,
            checkpoints,
        }));
        self
    }

    pub(in crate::orm_supervised_coordinator) async fn invalidate_result_provider_session(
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
}
