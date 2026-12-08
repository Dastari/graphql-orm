//! Shared test doubles and fixture builders for supervised coordinator unit tests.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agql_auth::{
    AccessTokenMetadata, AuthPrincipal, AuthUser, FixedClock, PrincipalReference, SessionContext,
};
use async_trait::async_trait;
use serde_json::json;
use time::Duration;
use uuid::Uuid;

use super::boundaries::{
    AiAgentAutomaticMutationExecutor, AiAgentSupervisedApprovalStager,
    AiAgentSupervisedCheckpointControl, AiAgentSupervisedResumeExecutor,
};
use super::coordinator::AiSupervisedAgentCoordinator;
use super::plan::{AiSupervisedAgentTurnPlan, AiSupervisedAgentTurnPlanner};
use super::types::{AiSupervisedAgentCoordinatorLimits, AiSupervisedApprovalWait};
use crate::{
    AiAdoptedAutomaticMutationBatch, AiAdoptedSupervisedToolBatch, AiAgentCheckpointWriter,
    AiAgentContinuation, AiAgentLoopLimits, AiAgentProviderOutputWriter,
    AiAgentProviderTurnExecutor, AiAgentRuleResolution, AiAgentRuleResolver, AiAgentRunControl,
    AiApplicationToolCallContext, AiApprovalId, AiDataSourceRef, AiDestinationTrust,
    AiEgressCapability, AiEgressManifest, AiError, AiPersistedApplicationToolCall,
    AiPersistedProviderOutput, AiProviderCallPlan, AiResolvedRuleSet, AiRuleApprovalRequirement,
    AiRuleBudgetCeilings, AiRuleConstraints, AiRuleRunUsage, AiRunCompletion, AiRunLease,
    AiRunState, AiScope, AiSourceTrust, AiSupervisedResumeOutcome, AiToolCallId,
    AiToolResultEgressRoute, DataClassification, ModelContinuation, ToolMaturity,
};

pub(super) struct TestRunControl {
    finishes: Mutex<Vec<(AiRunState, String, Option<String>)>>,
}

impl TestRunControl {
    pub(super) fn new() -> Self {
        Self {
            finishes: Mutex::new(Vec::new()),
        }
    }

    pub(super) fn final_states(&self) -> Vec<AiRunState> {
        self.finishes
            .lock()
            .expect("test finish lock should not be poisoned")
            .iter()
            .map(|(state, _, _)| *state)
            .collect()
    }

    pub(super) fn final_codes(&self) -> Vec<(String, Option<String>)> {
        self.finishes
            .lock()
            .expect("test finish lock should not be poisoned")
            .iter()
            .map(|(_, outcome, error)| (outcome.clone(), error.clone()))
            .collect()
    }
}

#[async_trait]
impl AiAgentRunControl for TestRunControl {
    async fn start(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError> {
        Ok(lease.clone())
    }

    async fn heartbeat(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError> {
        Ok(lease.clone())
    }

    async fn finish(
        &self,
        _lease: &AiRunLease,
        completion: AiRunCompletion,
    ) -> Result<(), AiError> {
        self.finishes
            .lock()
            .expect("test finish lock should not be poisoned")
            .push((
                completion.final_state(),
                completion.outcome_code().to_owned(),
                completion.test_error_code().map(str::to_owned),
            ));
        Ok(())
    }
}

pub(super) struct TestProviderExecutor {
    pub(super) responses: Mutex<VecDeque<Result<crate::AiProviderCallResult, AiError>>>,
    pub(super) require_checkpoint_cleared: bool,
    pub(super) calls: AtomicUsize,
    pub(super) closed: Mutex<Vec<(crate::AiProviderRunBinding, crate::AiProviderRunCloseReason)>>,
}

impl TestProviderExecutor {
    pub(super) fn remaining_responses(&self) -> usize {
        self.responses
            .lock()
            .expect("test provider lock should not be poisoned")
            .len()
    }
}

#[async_trait]
impl AiAgentProviderTurnExecutor for TestProviderExecutor {
    async fn close_run(
        &self,
        lease: &AiRunLease,
        reason: crate::AiProviderRunCloseReason,
    ) -> Result<(), AiError> {
        self.closed
            .lock()
            .unwrap()
            .push((crate::AiProviderRunBinding::from_lease(lease)?, reason));
        Ok(())
    }

    async fn execute_turn(
        &self,
        lease: &AiRunLease,
        _plan: AiProviderCallPlan,
    ) -> Result<crate::AiProviderCallResult, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.require_checkpoint_cleared && lease.latest_checkpoint_id().is_some() {
            return Err(AiError::Conflict);
        }
        self.responses
            .lock()
            .expect("test provider lock should not be poisoned")
            .pop_front()
            .expect("test provider response should exist")
    }
}

pub(super) struct RetainedSupervisedProviderExecutor {
    pub(super) result: Mutex<Option<crate::AiProviderCallResult>>,
    pub(super) claim: crate::AiProviderSessionClaim,
    pub(super) reclaimed: Arc<AtomicBool>,
    pub(super) calls: AtomicUsize,
}

#[async_trait]
impl AiAgentProviderTurnExecutor for RetainedSupervisedProviderExecutor {
    async fn execute_turn(
        &self,
        _lease: &AiRunLease,
        _plan: AiProviderCallPlan,
    ) -> Result<crate::AiProviderCallResult, AiError> {
        Err(AiError::Conflict)
    }

    async fn execute_retained_turn(
        &self,
        lease: Arc<tokio::sync::Mutex<AiRunLease>>,
        _plan: AiProviderCallPlan,
        _session_plan: crate::AiProviderSessionTurnPlan,
        _session_service: Arc<dyn crate::AiProviderSessionService>,
        _execution: Option<Arc<dyn crate::AiProviderDynamicToolExecution>>,
    ) -> Result<crate::AiProviderCallResult, AiError> {
        if lease.lock().await.latest_checkpoint_id().is_some()
            || !self.reclaimed.load(Ordering::SeqCst)
        {
            return Err(AiError::Conflict);
        }
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.result
            .lock()
            .expect("retained result lock should not be poisoned")
            .take()
            .ok_or(AiError::Conflict)
            .map(|result| result.test_with_provider_session_claim(self.claim.clone()))
    }
}

pub(super) struct RetainedSupervisedSessionService {
    pub(super) claim: Mutex<Option<crate::AiProviderSessionClaim>>,
    pub(super) run: Arc<TestRunControl>,
    pub(super) reclaimed: Arc<AtomicBool>,
    pub(super) commits: AtomicUsize,
    pub(super) cleanups: AtomicUsize,
}

#[async_trait]
impl crate::AiProviderSessionService for RetainedSupervisedSessionService {
    async fn inspect_for_run(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Option<crate::AiProviderSessionBindingView>, AiError> {
        Ok(None)
    }

    async fn bind_for_run(
        &self,
        _lease: &AiRunLease,
        _request: crate::AiProviderSessionBindRequest,
    ) -> Result<crate::AiProviderSessionClaim, AiError> {
        Err(AiError::Conflict)
    }

    async fn claim_for_run(
        &self,
        _lease: &AiRunLease,
        _expected: &crate::AiProviderSessionDescriptor,
        _expected_transcript_fingerprint: &str,
    ) -> Result<crate::AiProviderSessionClaim, AiError> {
        Err(AiError::Conflict)
    }

    async fn open_for_run(
        &self,
        _lease: &AiRunLease,
        _claim: &crate::AiProviderSessionClaim,
    ) -> Result<crate::AiOpenedProviderSession, AiError> {
        Err(AiError::Conflict)
    }

    async fn heartbeat(
        &self,
        _lease: &AiRunLease,
        claim: &crate::AiProviderSessionClaim,
    ) -> Result<crate::AiProviderSessionClaim, AiError> {
        Ok(claim.clone())
    }

    async fn reclaim_after_wait(
        &self,
        lease: &AiRunLease,
    ) -> Result<crate::AiProviderSessionClaim, AiError> {
        let claim = self
            .claim
            .lock()
            .expect("retained claim lock should not be poisoned")
            .take()
            .ok_or(AiError::Conflict)?;
        if claim.run_id() != lease.run_id()
            || claim.attempt_id() != lease.attempt_id()
            || claim.run_lease_generation() != lease.lease_generation()
            || lease.latest_checkpoint_id().is_some()
        {
            return Err(AiError::Conflict);
        }
        self.reclaimed.store(true, Ordering::SeqCst);
        Ok(claim)
    }

    async fn commit_turn(
        &self,
        _lease: &AiRunLease,
        claim: &crate::AiProviderSessionClaim,
        commit: crate::AiProviderSessionCommit,
    ) -> Result<crate::AiProviderSessionBindingView, AiError> {
        if self.run.final_states() != [AiRunState::Completed]
            || !self.reclaimed.load(Ordering::SeqCst)
        {
            return Err(AiError::Conflict);
        }
        self.commits.fetch_add(1, Ordering::SeqCst);
        Ok(crate::AiProviderSessionBindingView {
            binding_id: claim.binding_id(),
            session_id: claim.session_id(),
            scope: test_scope(),
            descriptor: claim.descriptor().clone(),
            state: crate::AiProviderSessionState::Active,
            through_message_sequence: commit.through_message_sequence(),
            transcript_fingerprint: commit.transcript_fingerprint().to_owned(),
            provider_expires_at: None,
            idle_expires_at: time::OffsetDateTime::now_utc() + Duration::minutes(5),
            absolute_expires_at: time::OffsetDateTime::now_utc() + Duration::hours(1),
            row_version: 2,
            installed_offering_fingerprint: None,
        })
    }

    async fn require_cleanup(
        &self,
        _claim: &crate::AiProviderSessionClaim,
        _reason_code: &str,
    ) -> Result<(), AiError> {
        self.cleanups.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn claim_cleanup(
        &self,
        _worker_id: &str,
    ) -> Result<Option<crate::AiProviderSessionCleanupClaim>, AiError> {
        Ok(None)
    }

    async fn open_for_cleanup(
        &self,
        _claim: &crate::AiProviderSessionCleanupClaim,
        _policy: &crate::AiContentProtectionPolicy,
    ) -> Result<crate::AiProviderSessionDeletionRequest, AiError> {
        Err(AiError::Conflict)
    }

    async fn complete_cleanup(
        &self,
        _claim: &crate::AiProviderSessionCleanupClaim,
        _proof: crate::AiProviderSessionAbsenceProof,
    ) -> Result<(), AiError> {
        Err(AiError::Conflict)
    }

    async fn schedule_cleanup_retry(
        &self,
        _claim: &crate::AiProviderSessionCleanupClaim,
        _delay: Duration,
        _reason_code: &str,
    ) -> Result<(), AiError> {
        Err(AiError::Conflict)
    }
}

pub(super) struct TestPlanner {
    pub(super) scope: AiScope,
    pub(super) route: AiToolResultEgressRoute,
    pub(super) continuation_count: AtomicUsize,
}

pub(super) struct RetainedSupervisedPlanner {
    pub(super) scope: AiScope,
    pub(super) route: AiToolResultEgressRoute,
    pub(super) provider_session: crate::AiProviderSessionTurnPlan,
    pub(super) continuation_count: AtomicUsize,
}

#[async_trait]
impl AiSupervisedAgentTurnPlanner for RetainedSupervisedPlanner {
    async fn initial_plan(&self, lease: &AiRunLease) -> Result<AiSupervisedAgentTurnPlan, AiError> {
        Ok(AiSupervisedAgentTurnPlan::new(
            AiProviderCallPlan::test_supervised_plan(lease, self.scope.clone(), false),
            self.route.clone(),
            test_rules(self.scope.clone()),
            false,
        )?
        .test_with_provider_session(self.provider_session.clone()))
    }

    async fn continuation_plan(
        &self,
        lease: &AiRunLease,
        _provider_turns: u32,
        _continuation: AiAgentContinuation,
    ) -> Result<AiSupervisedAgentTurnPlan, AiError> {
        self.continuation_count.fetch_add(1, Ordering::SeqCst);
        Ok(AiSupervisedAgentTurnPlan::new(
            AiProviderCallPlan::test_supervised_plan(lease, self.scope.clone(), true),
            self.route.clone(),
            test_rules(self.scope.clone()),
            false,
        )?
        .test_with_provider_session(self.provider_session.clone()))
    }
}

#[async_trait]
impl AiSupervisedAgentTurnPlanner for TestPlanner {
    async fn initial_plan(&self, lease: &AiRunLease) -> Result<AiSupervisedAgentTurnPlan, AiError> {
        AiSupervisedAgentTurnPlan::new(
            AiProviderCallPlan::test_supervised_plan(lease, self.scope.clone(), false),
            self.route.clone(),
            test_rules(self.scope.clone()),
            false,
        )
    }

    async fn continuation_plan(
        &self,
        lease: &AiRunLease,
        _provider_turns: u32,
        _continuation: AiAgentContinuation,
    ) -> Result<AiSupervisedAgentTurnPlan, AiError> {
        self.continuation_count.fetch_add(1, Ordering::SeqCst);
        AiSupervisedAgentTurnPlan::new(
            AiProviderCallPlan::test_supervised_plan(lease, self.scope.clone(), true),
            self.route.clone(),
            test_rules(self.scope.clone()),
            false,
        )
    }
}

pub(super) struct TestOutputWriter;

#[async_trait]
impl AiAgentProviderOutputWriter for TestOutputWriter {
    async fn persist_output(
        &self,
        lease: &AiRunLease,
        _result: &crate::AiProviderCallResult,
    ) -> Result<AiPersistedProviderOutput, AiError> {
        Ok(AiPersistedProviderOutput::test_output(lease.clone()))
    }
}

pub(super) struct TestCheckpointWriter {
    pub(super) provider_checkpoints: AtomicUsize,
}

#[async_trait]
impl AiAgentCheckpointWriter for TestCheckpointWriter {
    async fn persist_provider_turn(
        &self,
        lease: &AiRunLease,
        result: &crate::AiProviderCallResult,
        _scope: &AiScope,
        _correlation_id: &str,
        _route: &AiToolResultEgressRoute,
        _rules: &AiResolvedRuleSet,
        _rule_usage: AiRuleRunUsage,
        provider_turns: u32,
        _total_tool_calls: u32,
    ) -> Result<AiRunLease, AiError> {
        if provider_turns == 0 || result.run_id() != lease.run_id() {
            return Err(AiError::Conflict);
        }
        self.provider_checkpoints.fetch_add(1, Ordering::SeqCst);
        Ok(lease.test_with_checkpoint(Uuid::new_v4()))
    }

    async fn persist_tool_batch(
        &self,
        _lease: &AiRunLease,
        _result: &crate::AiProviderCallResult,
        _completed_tools: &[AiPersistedApplicationToolCall],
        _continuation: &AiAgentContinuation,
        _scope: &AiScope,
        _correlation_id: &str,
        _route: &AiToolResultEgressRoute,
        _rules: &AiResolvedRuleSet,
        _rule_usage: AiRuleRunUsage,
        _provider_turns: u32,
        _total_tool_calls: u32,
    ) -> Result<AiRunLease, AiError> {
        Err(AiError::Conflict)
    }
}

pub(super) struct TestCheckpointControl {
    pub(super) adopted: Mutex<Option<AiAdoptedSupervisedToolBatch>>,
    pub(super) consumed: AtomicBool,
}

#[async_trait]
impl AiAgentSupervisedCheckpointControl for TestCheckpointControl {
    async fn adopt(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedSupervisedToolBatch>, AiError> {
        let adopted = self
            .adopted
            .lock()
            .expect("test adoption lock should not be poisoned")
            .take();
        if adopted
            .as_ref()
            .map(AiAdoptedSupervisedToolBatch::checkpoint_id)
            != lease.latest_checkpoint_id()
        {
            return Err(AiError::Conflict);
        }
        Ok(adopted)
    }

    async fn consume(
        &self,
        lease: &AiRunLease,
        adopted: &AiAdoptedSupervisedToolBatch,
    ) -> Result<AiRunLease, AiError> {
        if lease.latest_checkpoint_id() != Some(adopted.checkpoint_id())
            || self.consumed.swap(true, Ordering::SeqCst)
        {
            return Err(AiError::Conflict);
        }
        Ok(lease.test_without_checkpoint())
    }
}

pub(super) struct TestSubscriptionCheckpointControl {
    pub(super) adopted: Mutex<Option<crate::AiAdoptedReadOnlyToolBatch>>,
    pub(super) consumed: AtomicBool,
}

#[async_trait]
impl AiAgentSupervisedCheckpointControl for TestSubscriptionCheckpointControl {
    async fn adopt(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedSupervisedToolBatch>, AiError> {
        Ok(None)
    }

    async fn consume(
        &self,
        _lease: &AiRunLease,
        _adopted: &AiAdoptedSupervisedToolBatch,
    ) -> Result<AiRunLease, AiError> {
        Err(AiError::Conflict)
    }

    async fn adopt_subscription(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<crate::AiAdoptedReadOnlyToolBatch>, AiError> {
        let adopted = self
            .adopted
            .lock()
            .expect("test subscription adoption lock should not be poisoned")
            .take();
        if adopted
            .as_ref()
            .map(crate::AiAdoptedReadOnlyToolBatch::checkpoint_id)
            != lease.latest_checkpoint_id()
        {
            return Err(AiError::Conflict);
        }
        Ok(adopted)
    }

    async fn consume_subscription(
        &self,
        lease: &AiRunLease,
        adopted: &crate::AiAdoptedReadOnlyToolBatch,
    ) -> Result<AiRunLease, AiError> {
        if lease.latest_checkpoint_id() != Some(adopted.checkpoint_id())
            || self.consumed.swap(true, Ordering::SeqCst)
        {
            return Err(AiError::Conflict);
        }
        Ok(lease.test_without_checkpoint())
    }
}

pub(super) struct TestApprovalStager {
    pub(super) calls: AtomicUsize,
    pub(super) saw_checkpoint: AtomicBool,
}

pub(super) struct TestAutomaticExecutor;

#[async_trait]
impl AiAgentAutomaticMutationExecutor for TestAutomaticExecutor {
    async fn execute(
        &self,
        _lease: &AiRunLease,
        _result: &crate::AiProviderCallResult,
        _context: AiApplicationToolCallContext,
        _route: AiToolResultEgressRoute,
    ) -> Result<crate::AiConsequentialToolCallOutcome, AiError> {
        Err(AiError::Conflict)
    }
}

pub(super) fn unused_automatic() -> Arc<TestAutomaticExecutor> {
    Arc::new(TestAutomaticExecutor)
}

pub(super) struct TestSuccessfulAutomaticExecutor {
    pub(super) calls: AtomicUsize,
}

#[async_trait]
impl AiAgentAutomaticMutationExecutor for TestSuccessfulAutomaticExecutor {
    async fn execute(
        &self,
        lease: &AiRunLease,
        result: &crate::AiProviderCallResult,
        _context: AiApplicationToolCallContext,
        _route: AiToolResultEgressRoute,
    ) -> Result<crate::AiConsequentialToolCallOutcome, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let call = result.tool_calls().first().ok_or(AiError::Conflict)?;
        Ok(crate::AiConsequentialToolCallOutcome::Persisted(Box::new(
            AiPersistedApplicationToolCall::test_completed(
                lease.clone(),
                call.call_id(),
                call.tool_id().as_str(),
                Some(json!({"updated": true})),
                Some(test_manifest(lease)),
            ),
        )))
    }
}

pub(super) struct TestAutomaticCheckpointWriter {
    pub(super) provider_checkpoints: AtomicUsize,
    pub(super) automatic_checkpoints: AtomicUsize,
}

#[async_trait]
impl AiAgentCheckpointWriter for TestAutomaticCheckpointWriter {
    async fn persist_provider_turn(
        &self,
        lease: &AiRunLease,
        _result: &crate::AiProviderCallResult,
        _scope: &AiScope,
        _correlation_id: &str,
        _route: &AiToolResultEgressRoute,
        _rules: &AiResolvedRuleSet,
        _rule_usage: AiRuleRunUsage,
        _provider_turns: u32,
        _total_tool_calls: u32,
    ) -> Result<AiRunLease, AiError> {
        self.provider_checkpoints.fetch_add(1, Ordering::SeqCst);
        Ok(lease.test_with_checkpoint(Uuid::new_v4()))
    }

    async fn persist_tool_batch(
        &self,
        _lease: &AiRunLease,
        _result: &crate::AiProviderCallResult,
        _completed_tools: &[AiPersistedApplicationToolCall],
        _continuation: &AiAgentContinuation,
        _scope: &AiScope,
        _correlation_id: &str,
        _route: &AiToolResultEgressRoute,
        _rules: &AiResolvedRuleSet,
        _rule_usage: AiRuleRunUsage,
        _provider_turns: u32,
        _total_tool_calls: u32,
    ) -> Result<AiRunLease, AiError> {
        Err(AiError::Conflict)
    }

    async fn persist_automatic_mutation_batch(
        &self,
        lease: &AiRunLease,
        result: &crate::AiProviderCallResult,
        completed_tool: &AiPersistedApplicationToolCall,
        _continuation: &AiAgentContinuation,
        _scope: &AiScope,
        _correlation_id: &str,
        _route: &AiToolResultEgressRoute,
        _rules: &AiResolvedRuleSet,
        _rule_usage: AiRuleRunUsage,
        _provider_turns: u32,
        _total_tool_calls: u32,
    ) -> Result<AiRunLease, AiError> {
        if result.tool_calls().len() != 1
            || completed_tool.provider_call_id() != result.tool_calls()[0].call_id()
        {
            return Err(AiError::Conflict);
        }
        self.automatic_checkpoints.fetch_add(1, Ordering::SeqCst);
        Ok(lease.test_with_checkpoint(Uuid::new_v4()))
    }
}

pub(super) struct TestAutomaticCheckpointControl {
    pub(super) consumed: AtomicBool,
}

#[async_trait]
impl AiAgentSupervisedCheckpointControl for TestAutomaticCheckpointControl {
    async fn adopt(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedSupervisedToolBatch>, AiError> {
        Ok(None)
    }

    async fn consume(
        &self,
        _lease: &AiRunLease,
        _adopted: &AiAdoptedSupervisedToolBatch,
    ) -> Result<AiRunLease, AiError> {
        Err(AiError::Conflict)
    }

    async fn adopt_automatic(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedAutomaticMutationBatch>, AiError> {
        let checkpoint_id = lease.latest_checkpoint_id().ok_or(AiError::Conflict)?;
        let result = crate::AiProviderCallResult::test_result(
            lease,
            None,
            "automatic-response",
            vec![("automatic-call", "test.write", json!({"value": 7}))],
        );
        let usage = AiRuleRunUsage::default()
            .accept_provider_with_web_searches(
                result.usage(),
                0,
                &AiAgentRuleResolution::new(
                    test_rules(test_scope()),
                    time::OffsetDateTime::now_utc(),
                )?,
            )
            .and_then(|usage| {
                usage.accept_tool_calls(
                    1,
                    &AiAgentRuleResolution::new(
                        test_rules(test_scope()),
                        time::OffsetDateTime::now_utc(),
                    )?,
                )
            })?;
        let completed = AiPersistedApplicationToolCall::test_completed(
            lease.clone(),
            "automatic-call",
            "test.write",
            Some(json!({"updated": true})),
            Some(test_manifest(lease)),
        );
        let continuation = AiAgentContinuation::from_persisted_results(
            ModelContinuation::ProviderResponse {
                response_id: "automatic-response".to_owned(),
            },
            crate::ModelReasoningEffort::Unspecified,
            &[completed],
            Vec::new(),
        )?;
        Ok(Some(AiAdoptedAutomaticMutationBatch::new(
            crate::AiAdoptedReadOnlyToolBatch::new(
                checkpoint_id,
                1,
                1,
                test_scope(),
                continuation,
                test_rules(test_scope()).fingerprint().to_owned(),
                usage,
            ),
        )))
    }

    async fn consume_automatic(
        &self,
        lease: &AiRunLease,
        adopted: &AiAdoptedAutomaticMutationBatch,
    ) -> Result<AiRunLease, AiError> {
        if lease.latest_checkpoint_id() != Some(adopted.checkpoint_id())
            || self.consumed.swap(true, Ordering::SeqCst)
        {
            return Err(AiError::Conflict);
        }
        Ok(lease.test_without_checkpoint())
    }
}

pub(super) struct TestAutomaticPlanner {
    pub(super) scope: AiScope,
    pub(super) route: AiToolResultEgressRoute,
    pub(super) continuation_count: AtomicUsize,
}

#[async_trait]
impl AiSupervisedAgentTurnPlanner for TestAutomaticPlanner {
    async fn initial_plan(&self, lease: &AiRunLease) -> Result<AiSupervisedAgentTurnPlan, AiError> {
        AiSupervisedAgentTurnPlan::new(
            AiProviderCallPlan::test_automatic_mutation_plan(lease, self.scope.clone(), false),
            self.route.clone(),
            test_rules(self.scope.clone()),
            false,
        )
    }

    async fn continuation_plan(
        &self,
        lease: &AiRunLease,
        _provider_turns: u32,
        _continuation: AiAgentContinuation,
    ) -> Result<AiSupervisedAgentTurnPlan, AiError> {
        self.continuation_count.fetch_add(1, Ordering::SeqCst);
        AiSupervisedAgentTurnPlan::new(
            AiProviderCallPlan::test_automatic_mutation_plan(lease, self.scope.clone(), true),
            self.route.clone(),
            test_rules(self.scope.clone()),
            false,
        )
    }
}

#[async_trait]
impl AiAgentSupervisedApprovalStager for TestApprovalStager {
    async fn stage(
        &self,
        lease: &AiRunLease,
        result: &crate::AiProviderCallResult,
        _context: AiApplicationToolCallContext,
        _expires_at: time::OffsetDateTime,
        _recent_mfa_required: bool,
    ) -> Result<AiSupervisedApprovalWait, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if lease.latest_checkpoint_id().is_none() || result.tool_calls().len() != 1 {
            return Err(AiError::Conflict);
        }
        self.saw_checkpoint.store(true, Ordering::SeqCst);
        Ok(AiSupervisedApprovalWait {
            approval_id: AiApprovalId::new(),
            tool_call_id: AiToolCallId::new(),
            lease: lease.test_with_state(AiRunState::WaitingApproval),
        })
    }
}

pub(super) struct TestResumeExecutor {
    pub(super) outcome: Mutex<Option<AiSupervisedResumeOutcome>>,
}

#[async_trait]
impl AiAgentSupervisedResumeExecutor for TestResumeExecutor {
    async fn resume(
        &self,
        _claim: &crate::AiApprovedRunClaim,
    ) -> Result<AiSupervisedResumeOutcome, AiError> {
        self.outcome
            .lock()
            .expect("test resume lock should not be poisoned")
            .take()
            .ok_or(AiError::Conflict)
    }
}

pub(super) struct TestRuleResolver;

#[async_trait]
impl AiAgentRuleResolver for TestRuleResolver {
    async fn resolve_rules(
        &self,
        _lease: &AiRunLease,
        scope: &AiScope,
    ) -> Result<AiAgentRuleResolution, AiError> {
        AiAgentRuleResolution::new(test_rules(scope.clone()), time::OffsetDateTime::now_utc())
    }
}

pub(super) struct ChangingRuleResolver(pub(super) AtomicUsize);

#[async_trait]
impl AiAgentRuleResolver for ChangingRuleResolver {
    async fn resolve_rules(
        &self,
        _lease: &AiRunLease,
        scope: &AiScope,
    ) -> Result<AiAgentRuleResolution, AiError> {
        let call = self.0.fetch_add(1, Ordering::SeqCst);
        AiAgentRuleResolution::new(
            test_rules_with_fingerprint(scope.clone(), if call == 0 { '1' } else { '4' }),
            time::OffsetDateTime::now_utc(),
        )
    }
}

/// Planner whose initial and continuation plans both return one error.
pub(super) struct FailingPlanner {
    pub(super) error: fn() -> AiError,
}

#[async_trait]
impl AiSupervisedAgentTurnPlanner for FailingPlanner {
    async fn initial_plan(&self, _: &AiRunLease) -> Result<AiSupervisedAgentTurnPlan, AiError> {
        Err((self.error)())
    }

    async fn continuation_plan(
        &self,
        _: &AiRunLease,
        _: u32,
        _: AiAgentContinuation,
    ) -> Result<AiSupervisedAgentTurnPlan, AiError> {
        Err((self.error)())
    }
}

/// Planner that returns a continuation plan for an initial turn.
pub(super) struct ContinuationAsInitialPlanner;

#[async_trait]
impl AiSupervisedAgentTurnPlanner for ContinuationAsInitialPlanner {
    async fn initial_plan(&self, lease: &AiRunLease) -> Result<AiSupervisedAgentTurnPlan, AiError> {
        AiSupervisedAgentTurnPlan::new(
            AiProviderCallPlan::test_supervised_plan(lease, test_scope(), true),
            test_route(),
            test_rules(test_scope()),
            false,
        )
    }

    async fn continuation_plan(
        &self,
        _: &AiRunLease,
        _: u32,
        _: AiAgentContinuation,
    ) -> Result<AiSupervisedAgentTurnPlan, AiError> {
        Err(AiError::Conflict)
    }
}

/// Captures `warn!` events as rendered field lists for the current thread.
#[derive(Clone, Default)]
pub(super) struct WarningCapture(Arc<Mutex<Vec<String>>>);

impl WarningCapture {
    pub(super) fn events(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

struct FieldRenderer<'a>(&'a mut String);

impl tracing::field::Visit for FieldRenderer<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write as _;
        let _ = write!(self.0, "{}={:?} ", field.name(), value);
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        use std::fmt::Write as _;
        let _ = write!(self.0, "{}={} ", field.name(), value);
    }
}

impl tracing::Subscriber for WarningCapture {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() <= tracing::Level::WARN
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut rendered = String::new();
        event.record(&mut FieldRenderer(&mut rendered));
        self.0.lock().unwrap().push(rendered);
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

pub(super) fn principal_reference() -> PrincipalReference {
    AuthPrincipal::User(AuthUser {
        user_id: "supervised-coordinator-user".to_owned(),
        session_id: Uuid::new_v4(),
        roles: Vec::new(),
        scopes: Vec::new(),
        session: SessionContext::default(),
        token_claims: AccessTokenMetadata {
            tenant_id: Some("supervised-coordinator-tenant".to_owned()),
            ..AccessTokenMetadata::default()
        },
    })
    .reference()
}

pub(super) fn test_scope() -> AiScope {
    AiScope::new("test", "supervised-coordinator-scope")
        .with_tenant_id("supervised-coordinator-tenant")
}

pub(super) fn test_rules(scope: AiScope) -> AiResolvedRuleSet {
    test_rules_with_fingerprint(scope, '1')
}

pub(super) fn test_rules_with_fingerprint(scope: AiScope, fingerprint: char) -> AiResolvedRuleSet {
    let applied_layers = vec![crate::AiAppliedRuleLayer {
        scope: scope.clone(),
        row_version: i64::from(
            fingerprint
                .to_digit(16)
                .expect("test fingerprint marker should be hexadecimal"),
        ),
    }];
    AiResolvedRuleSet::new(
        scope,
        AiRuleConstraints {
            enabled: true,
            maximum_classification: DataClassification::Restricted,
            maximum_tool_maturity: ToolMaturity::AutonomousWrite,
            approval_requirement: AiRuleApprovalRequirement::DescriptorPolicy,
            allowed_tool_fingerprints: None,
            allowed_provider_kinds: None,
            allowed_provider_capabilities: None,
            allow_provider_retention: true,
            allow_byok: true,
            budget: AiRuleBudgetCeilings {
                maximum_steps: Some(16),
                maximum_duration_seconds: Some(3_600),
                maximum_output_tokens: Some(16_000),
                maximum_cost_microunits: Some(10_000_000),
                maximum_provider_calls: Some(8),
                maximum_tool_units: Some(100),
                maximum_web_search_calls: Some(4),
                maximum_image_units: Some(100),
            },
        },
        applied_layers,
    )
    .expect("test rules should validate")
}

pub(super) fn test_route() -> AiToolResultEgressRoute {
    AiToolResultEgressRoute::new(
        "test-provider-profile",
        "test-provider-boundary",
        AiDestinationTrust::ExternalProcessor,
        "supervised-agent-test",
        "none",
        "egress-v1",
    )
    .expect("test route should validate")
}

pub(super) fn retained_descriptor() -> crate::AiProviderSessionDescriptor {
    crate::AiProviderSessionDescriptor::new(
        crate::ProviderKind::OpenAi,
        "coordinator-test-profile",
        "coordinator-test-model",
        "a".repeat(64),
        "test-provider-retained/v1",
        "b".repeat(64),
    )
    .expect("retained test descriptor should validate")
}

pub(super) fn retained_claim(
    lease: &AiRunLease,
    descriptor: crate::AiProviderSessionDescriptor,
) -> crate::AiProviderSessionClaim {
    crate::AiProviderSessionClaim {
        binding_id: Uuid::new_v4(),
        session_id: lease.session_id(),
        run_id: lease.run_id(),
        attempt_id: lease.attempt_id(),
        run_lease_generation: lease.lease_generation(),
        binding_claim_generation: 1,
        binding_row_version: 1,
        claim_expires_at: time::OffsetDateTime::now_utc() + Duration::minutes(5),
        through_message_sequence: 0,
        transcript_fingerprint: "c".repeat(64),
        principal_reference: lease.principal_reference().clone(),
        descriptor,
    }
}

pub(super) fn test_manifest(lease: &AiRunLease) -> AiEgressManifest {
    AiEgressManifest {
        provider_profile_id: "test-provider-profile".to_owned(),
        provider_kind: "openai".to_owned(),
        model: "coordinator-test-model".to_owned(),
        destination: "test-provider-boundary".to_owned(),
        destination_trust: AiDestinationTrust::ExternalProcessor,
        capability: AiEgressCapability::ToolResult,
        scope: test_scope(),
        session_id: Some(lease.session_id()),
        run_id: Some(lease.run_id()),
        sources: vec![AiDataSourceRef {
            kind: "application_tool_result".to_owned(),
            reference: Uuid::new_v4().to_string(),
            classification: DataClassification::Public,
            trust: AiSourceTrust::ResolverResult,
        }],
        estimated_bytes: 64,
        estimated_tokens: 0,
        attachment_count: 0,
        purpose: "supervised-agent-test".to_owned(),
        retention: "none".to_owned(),
        residency: None,
        policy_version: "egress-v1".to_owned(),
        consent_reference: None,
    }
}

pub(super) fn adopted_checkpoint(
    lease: &AiRunLease,
    checkpoint_id: Uuid,
) -> AiAdoptedSupervisedToolBatch {
    let old_result = crate::AiProviderCallResult::test_result(
        lease,
        None,
        "test-previous-response",
        vec![("test-call", "test.write", json!({"value": "approved"}))],
    );
    let resolution =
        AiAgentRuleResolution::new(test_rules(test_scope()), time::OffsetDateTime::now_utc())
            .expect("test rules should resolve");
    let usage = AiRuleRunUsage::default()
        .accept_provider_with_web_searches(old_result.usage(), 0, &resolution)
        .and_then(|usage| usage.accept_tool_calls(1, &resolution))
        .expect("adopted usage should fit test rules");
    let completed = AiPersistedApplicationToolCall::test_completed(
        lease.clone(),
        "test-call",
        "test.write",
        Some(json!({"updated": true})),
        Some(test_manifest(lease)),
    );
    let continuation = AiAgentContinuation::from_persisted_results(
        ModelContinuation::ProviderResponse {
            response_id: "test-previous-response".to_owned(),
        },
        crate::ModelReasoningEffort::Unspecified,
        &[completed],
        Vec::new(),
    )
    .expect("test continuation should bind");
    AiAdoptedSupervisedToolBatch::test_adopted(
        checkpoint_id,
        1,
        1,
        test_scope(),
        continuation,
        resolution.rules().fingerprint().to_owned(),
        usage,
    )
}

pub(super) fn adopted_subscription_checkpoint(
    lease: &AiRunLease,
    checkpoint_id: Uuid,
) -> crate::AiAdoptedReadOnlyToolBatch {
    let old_result = crate::AiProviderCallResult::test_result(
        lease,
        None,
        "test-previous-response",
        vec![(
            "subscription-call",
            "test.subscription",
            json!({"maximumEvents": 1}),
        )],
    );
    let resolution =
        AiAgentRuleResolution::new(test_rules(test_scope()), time::OffsetDateTime::now_utc())
            .expect("test rules should resolve");
    let usage = AiRuleRunUsage::default()
        .accept_provider_with_web_searches(old_result.usage(), 0, &resolution)
        .and_then(|usage| usage.accept_tool_calls(1, &resolution))
        .expect("subscription usage should fit test rules");
    let completed = AiPersistedApplicationToolCall::test_completed(
        lease.clone(),
        "subscription-call",
        "test.subscription",
        Some(json!({"event": {"id": "wanted"}})),
        Some(test_manifest(lease)),
    );
    let continuation = AiAgentContinuation::from_persisted_results(
        ModelContinuation::ProviderResponse {
            response_id: "test-previous-response".to_owned(),
        },
        crate::ModelReasoningEffort::Unspecified,
        &[completed],
        Vec::new(),
    )
    .expect("subscription continuation should bind");
    crate::AiAdoptedReadOnlyToolBatch::new(
        checkpoint_id,
        1,
        1,
        test_scope(),
        continuation,
        resolution.rules().fingerprint().to_owned(),
        usage,
    )
}

pub(super) fn limits() -> AiSupervisedAgentCoordinatorLimits {
    limits_with_provider_turns(4)
}

pub(super) fn limits_with_provider_turns(
    maximum_provider_turns: u32,
) -> AiSupervisedAgentCoordinatorLimits {
    AiSupervisedAgentCoordinatorLimits::new(
        AiAgentLoopLimits::new(maximum_provider_turns, 8)
            .expect("test loop limits should validate"),
        Duration::milliseconds(50),
        Duration::minutes(10),
        true,
    )
    .expect("test supervised limits should validate")
}

pub(super) fn unused_resume() -> Arc<TestResumeExecutor> {
    Arc::new(TestResumeExecutor {
        outcome: Mutex::new(Some(AiSupervisedResumeOutcome::RecoveryRequired {
            tool_call_id: AiToolCallId::new(),
            provider_turns: 0,
            total_tool_calls: 0,
        })),
    })
}

pub(super) fn coordinator_with_planner(
    run: Arc<TestRunControl>,
    provider: Arc<TestProviderExecutor>,
    control: Arc<TestCheckpointControl>,
    planner: Arc<dyn AiSupervisedAgentTurnPlanner>,
) -> AiSupervisedAgentCoordinator {
    AiSupervisedAgentCoordinator::new(
        run,
        provider,
        Arc::new(TestOutputWriter),
        Arc::new(TestCheckpointWriter {
            provider_checkpoints: AtomicUsize::new(0),
        }),
        control,
        Arc::new(TestApprovalStager {
            calls: AtomicUsize::new(0),
            saw_checkpoint: AtomicBool::new(false),
        }),
        unused_automatic(),
        unused_resume(),
        Arc::new(TestRuleResolver),
        planner,
        Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
        limits(),
    )
}

pub(super) fn idle_provider() -> Arc<TestProviderExecutor> {
    Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::new()),
        require_checkpoint_cleared: false,
        calls: AtomicUsize::new(0),
        closed: Mutex::new(Vec::new()),
    })
}

pub(super) fn empty_checkpoints() -> Arc<TestCheckpointControl> {
    Arc::new(TestCheckpointControl {
        adopted: Mutex::new(None),
        consumed: AtomicBool::new(false),
    })
}
