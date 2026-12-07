//! Shared test doubles and helpers for read-only coordinator unit tests.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agql_auth::{AccessTokenMetadata, AuthPrincipal, AuthUser, PrincipalReference, SessionContext};
use async_trait::async_trait;
use serde_json::json;
use time::Duration;
use uuid::Uuid;

use super::*;
use crate::AiReadOnlyAgentRunOutcome::Cancelled;
use crate::{
    AiAgentContinuation, AiAgentLoopLimits, AiAgentRuleResolution, AiApplicationToolCallContext,
    AiDataSourceRef, AiDestinationTrust, AiEgressCapability, AiEgressManifest, AiError,
    AiPersistedApplicationToolCall, AiPersistedProviderOutput, AiProviderCallPlan,
    AiProviderCallResult, AiProviderDynamicToolExecution, AiResolvedRuleSet, AiRuleRunUsage,
    AiRunCancellation, AiRunCompletion, AiRunLease, AiRunState, AiScope, AiSourceTrust,
    AiToolResultEgressRoute, DataClassification, ModelContinuation,
};

mod heartbeat_writer_tests {
    include!("../orm_coordinator_heartbeat_tests.rs");
}

pub(super) struct TestRunControl {
    pub(super) finishes: Mutex<Vec<AiRunState>>,
    pub(super) finish_codes: Mutex<Vec<String>>,
    pub(super) heartbeat_count: AtomicUsize,
    pub(super) fail_heartbeat: AtomicBool,
    pub(super) cancelled: AtomicBool,
    pub(super) scheduled_retries: Mutex<Vec<String>>,
    pub(super) retry_ceiling_reached: AtomicBool,
}

impl TestRunControl {
    pub(super) fn new() -> Self {
        Self {
            finishes: Mutex::new(Vec::new()),
            finish_codes: Mutex::new(Vec::new()),
            heartbeat_count: AtomicUsize::new(0),
            fail_heartbeat: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            scheduled_retries: Mutex::new(Vec::new()),
            retry_ceiling_reached: AtomicBool::new(false),
        }
    }

    pub(super) fn scheduled_retry_codes(&self) -> Vec<String> {
        self.scheduled_retries
            .lock()
            .expect("test retry lock should not be poisoned")
            .clone()
    }

    pub(super) fn final_codes(&self) -> Vec<String> {
        self.finish_codes
            .lock()
            .expect("test finish code lock should not be poisoned")
            .clone()
    }

    pub(super) fn final_states(&self) -> Vec<AiRunState> {
        self.finishes
            .lock()
            .expect("test finish lock should not be poisoned")
            .clone()
    }
}

#[async_trait]
impl AiAgentRunControl for TestRunControl {
    async fn start(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError> {
        Ok(lease.clone())
    }

    async fn heartbeat(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError> {
        self.heartbeat_count.fetch_add(1, Ordering::SeqCst);
        if self.fail_heartbeat.load(Ordering::SeqCst) {
            Err(AiError::Conflict)
        } else {
            Ok(lease.clone())
        }
    }

    async fn cancellation(&self, lease: &AiRunLease) -> Result<Option<AiRunCancellation>, AiError> {
        Ok(self.cancelled.load(Ordering::SeqCst).then(|| {
            AiRunCancellation::new(
                lease.session_id(),
                lease.run_id(),
                Uuid::from_u128(91),
                1_700_000_000,
            )
        }))
    }

    async fn wait_for_cancellation(
        &self,
        lease: &AiRunLease,
        maximum_wait: std::time::Duration,
    ) -> Result<Option<AiRunCancellation>, AiError> {
        tokio::time::sleep(maximum_wait.min(std::time::Duration::from_millis(5))).await;
        self.cancellation(lease).await
    }

    async fn finish(
        &self,
        _lease: &AiRunLease,
        completion: AiRunCompletion,
    ) -> Result<(), AiError> {
        self.finish_codes
            .lock()
            .expect("test finish code lock should not be poisoned")
            .push(completion.outcome_code().to_owned());
        self.finishes
            .lock()
            .expect("test finish lock should not be poisoned")
            .push(completion.final_state());
        Ok(())
    }

    async fn schedule_retry(
        &self,
        _lease: &AiRunLease,
        _delay: time::Duration,
        error_code: &str,
    ) -> Result<(), AiError> {
        if self.retry_ceiling_reached.load(Ordering::SeqCst) {
            // Exactly what the durable service returns once the run has
            // exhausted its bounded retry allowance.
            return Err(AiError::Conflict);
        }
        self.scheduled_retries
            .lock()
            .expect("test retry lock should not be poisoned")
            .push(error_code.to_owned());
        Ok(())
    }
}

pub(super) struct TestProviderExecutor {
    pub(super) responses: Mutex<VecDeque<Result<AiProviderCallResult, AiError>>>,
    pub(super) delay: Option<std::time::Duration>,
}

#[cfg(feature = "provider-codex-app-server")]
pub(super) struct CanonicalDynamicProviderExecutor {
    pub(super) definition: crate::ModelToolDefinition,
}

impl TestProviderExecutor {
    pub(super) fn remaining_responses(&self) -> usize {
        self.responses
            .lock()
            .expect("test response lock should not be poisoned")
            .len()
    }
}

#[async_trait]
impl AiAgentProviderTurnExecutor for TestProviderExecutor {
    async fn execute_turn(
        &self,
        _lease: &AiRunLease,
        _plan: AiProviderCallPlan,
    ) -> Result<AiProviderCallResult, AiError> {
        if let Some(delay) = self.delay {
            tokio::time::sleep(delay).await;
        }
        self.responses
            .lock()
            .expect("test response lock should not be poisoned")
            .pop_front()
            .expect("test provider response should exist")
    }

    async fn execute_dynamic_turn(
        &self,
        lease: Arc<tokio::sync::Mutex<AiRunLease>>,
        _plan: AiProviderCallPlan,
        execution: Arc<dyn AiProviderDynamicToolExecution>,
    ) -> Result<AiProviderCallResult, AiError> {
        if let Some(delay) = self.delay {
            tokio::time::sleep(delay).await;
        }
        let mut result = self
            .responses
            .lock()
            .expect("test response lock should not be poisoned")
            .pop_front()
            .expect("test provider response should exist")?;
        let mut completed = Vec::new();
        for tool_call_index in 0..result.tool_calls().len() {
            let current = lease.lock().await.clone();
            let persisted = execution
                .execute_dynamic_tool(&current, &result, tool_call_index)
                .await?;
            *lease.lock().await = persisted.lease().clone();
            completed.push(persisted);
        }
        result = result.test_with_interactive_tool_results(completed);
        Ok(result)
    }
}

pub(super) struct GatedTestProviderExecutor {
    pub(super) provider: TestProviderExecutor,
    pub(super) entered: tokio::sync::Notify,
    pub(super) release: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
}

#[async_trait]
impl AiAgentProviderTurnExecutor for GatedTestProviderExecutor {
    async fn execute_turn(
        &self,
        lease: &AiRunLease,
        plan: AiProviderCallPlan,
    ) -> Result<AiProviderCallResult, AiError> {
        let release = self
            .release
            .lock()
            .expect("test provider release lock should not be poisoned")
            .take()
            .expect("test provider should enter only once");
        self.entered.notify_one();
        release.await.expect("test provider release should be sent");
        self.provider.execute_turn(lease, plan).await
    }
}

#[cfg(feature = "provider-codex-app-server")]
#[async_trait]
impl AiAgentProviderTurnExecutor for CanonicalDynamicProviderExecutor {
    async fn execute_turn(
        &self,
        _lease: &AiRunLease,
        _plan: AiProviderCallPlan,
    ) -> Result<AiProviderCallResult, AiError> {
        Err(AiError::Conflict)
    }

    async fn execute_dynamic_turn(
        &self,
        lease: Arc<tokio::sync::Mutex<AiRunLease>>,
        _plan: AiProviderCallPlan,
        execution: Arc<dyn AiProviderDynamicToolExecution>,
    ) -> Result<AiProviderCallResult, AiError> {
        let mut guard = lease.lock().await;
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        let current = guard.clone();
        let mut result = AiProviderCallResult::test_result(
            &current,
            None,
            "canonical-dynamic-response",
            vec![(
                "canonical-dynamic-call",
                self.definition.tool_id.as_str(),
                json!({"Limit": 3}),
            )],
        );
        let persisted = execution.execute_dynamic_tool(&current, &result, 0).await?;
        *guard = persisted.lease().clone();
        result = result.test_with_interactive_tool_results(vec![persisted]);
        Ok(result)
    }
}

pub(super) struct RetainedTestProviderExecutor {
    pub(super) result: Mutex<Option<AiProviderCallResult>>,
    pub(super) claim: crate::AiProviderSessionClaim,
}

#[async_trait]
impl AiAgentProviderTurnExecutor for RetainedTestProviderExecutor {
    async fn execute_turn(
        &self,
        _lease: &AiRunLease,
        _plan: AiProviderCallPlan,
    ) -> Result<AiProviderCallResult, AiError> {
        Err(AiError::Conflict)
    }

    async fn execute_retained_turn(
        &self,
        lease: Arc<tokio::sync::Mutex<AiRunLease>>,
        _plan: AiProviderCallPlan,
        _session_plan: crate::AiProviderSessionTurnPlan,
        _session_service: Arc<dyn crate::AiProviderSessionService>,
        _execution: Option<Arc<dyn AiProviderDynamicToolExecution>>,
    ) -> Result<AiProviderCallResult, AiError> {
        // Model an inline responder retaining the row-version fence during I/O.
        let guard = lease.lock().await;
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        drop(guard);
        self.result
            .lock()
            .expect("retained result lock should not be poisoned")
            .take()
            .ok_or(AiError::Conflict)
            .map(|result| result.test_with_provider_session_claim(self.claim.clone()))
    }
}

pub(super) struct DeferringRetainedProviderExecutor;

#[async_trait]
impl AiAgentProviderTurnExecutor for DeferringRetainedProviderExecutor {
    async fn execute_turn(
        &self,
        _lease: &AiRunLease,
        _plan: AiProviderCallPlan,
    ) -> Result<AiProviderCallResult, AiError> {
        Err(AiError::Conflict)
    }

    async fn execute_retained_turn(
        &self,
        _lease: Arc<tokio::sync::Mutex<AiRunLease>>,
        _plan: AiProviderCallPlan,
        _session_plan: crate::AiProviderSessionTurnPlan,
        _session_service: Arc<dyn crate::AiProviderSessionService>,
        _execution: Option<Arc<dyn AiProviderDynamicToolExecution>>,
    ) -> Result<AiProviderCallResult, AiError> {
        Err(AiError::ProviderSessionDeferred)
    }
}

pub(super) struct TestProviderSessionService {
    pub(super) run: Arc<TestRunControl>,
    pub(super) commits: AtomicUsize,
    pub(super) cleanups: AtomicUsize,
    pub(super) fail_commit: bool,
}

#[async_trait]
impl crate::AiProviderSessionService for TestProviderSessionService {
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
        _claim: &crate::AiProviderSessionClaim,
    ) -> Result<crate::AiProviderSessionClaim, AiError> {
        Err(AiError::Conflict)
    }

    async fn commit_turn(
        &self,
        _lease: &AiRunLease,
        claim: &crate::AiProviderSessionClaim,
        commit: crate::AiProviderSessionCommit,
    ) -> Result<crate::AiProviderSessionBindingView, AiError> {
        if self.run.final_states() != [AiRunState::Completed] {
            return Err(AiError::Conflict);
        }
        self.commits.fetch_add(1, Ordering::SeqCst);
        if self.fail_commit {
            return Err(AiError::PersistenceFailed);
        }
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

pub(super) struct TestChatPlanner {
    pub(super) scope: AiScope,
    pub(super) continuation_count: AtomicUsize,
}

pub(super) struct TestDynamicPlanner {
    pub(super) scope: AiScope,
    pub(super) route: AiToolResultEgressRoute,
    pub(super) continuation_count: AtomicUsize,
}

#[cfg(feature = "provider-codex-app-server")]
pub(super) struct CanonicalDynamicPlanner {
    pub(super) scope: AiScope,
    pub(super) route: AiToolResultEgressRoute,
    pub(super) plan: AiProviderCallPlan,
}

pub(super) struct TestRetainedChatPlanner {
    pub(super) scope: AiScope,
    pub(super) provider_session: crate::AiProviderSessionTurnPlan,
}

#[async_trait]
impl AiReadOnlyAgentTurnPlanner for TestPlanner {
    async fn initial_plan(&self, lease: &AiRunLease) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        AiReadOnlyAgentTurnPlan::new(
            AiProviderCallPlan::test_plan(lease, self.scope.clone(), false),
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
    ) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        self.continuation_count.fetch_add(1, Ordering::SeqCst);
        AiReadOnlyAgentTurnPlan::new(
            AiProviderCallPlan::test_plan(lease, self.scope.clone(), true),
            self.route.clone(),
            test_rules(self.scope.clone()),
            false,
        )
    }
}

#[async_trait]
impl AiReadOnlyAgentTurnPlanner for TestChatPlanner {
    async fn initial_plan(&self, lease: &AiRunLease) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        AiReadOnlyAgentTurnPlan::new_chat(
            AiProviderCallPlan::test_chat_plan(lease, self.scope.clone()),
            test_rules(self.scope.clone()),
            false,
        )
    }

    async fn continuation_plan(
        &self,
        _lease: &AiRunLease,
        _provider_turns: u32,
        _continuation: AiAgentContinuation,
    ) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        self.continuation_count.fetch_add(1, Ordering::SeqCst);
        Err(AiError::Conflict)
    }
}

#[async_trait]
impl AiReadOnlyAgentTurnPlanner for TestDynamicPlanner {
    async fn initial_plan(&self, lease: &AiRunLease) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        AiReadOnlyAgentTurnPlan::new_experimental_dynamic_tools(
            AiProviderCallPlan::test_plan(lease, self.scope.clone(), false),
            self.route.clone(),
            test_rules(self.scope.clone()),
            false,
        )
    }

    async fn continuation_plan(
        &self,
        _lease: &AiRunLease,
        _provider_turns: u32,
        _continuation: AiAgentContinuation,
    ) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        self.continuation_count.fetch_add(1, Ordering::SeqCst);
        Err(AiError::Conflict)
    }
}

#[cfg(feature = "provider-codex-app-server")]
#[async_trait]
impl AiReadOnlyAgentTurnPlanner for CanonicalDynamicPlanner {
    async fn initial_plan(&self, _lease: &AiRunLease) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        AiReadOnlyAgentTurnPlan::new_experimental_dynamic_tools(
            self.plan.clone(),
            self.route.clone(),
            test_rules(self.scope.clone()),
            false,
        )
    }

    async fn continuation_plan(
        &self,
        _lease: &AiRunLease,
        _provider_turns: u32,
        _continuation: AiAgentContinuation,
    ) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        Err(AiError::Conflict)
    }
}

#[async_trait]
impl AiReadOnlyAgentTurnPlanner for TestRetainedChatPlanner {
    async fn initial_plan(&self, lease: &AiRunLease) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        AiReadOnlyAgentTurnPlan::new_chat(
            AiProviderCallPlan::test_chat_plan(lease, self.scope.clone()),
            test_rules(self.scope.clone()),
            false,
        )?
        .with_provider_session(self.provider_session.clone())
    }

    async fn continuation_plan(
        &self,
        _lease: &AiRunLease,
        _provider_turns: u32,
        _continuation: AiAgentContinuation,
    ) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        Err(AiError::Conflict)
    }
}

pub(super) struct InvalidContinuationPlanner {
    pub(super) scope: AiScope,
    pub(super) route: AiToolResultEgressRoute,
}

pub(super) struct AdoptionOnlyPlanner {
    pub(super) scope: AiScope,
    pub(super) route: AiToolResultEgressRoute,
    pub(super) continuation_count: AtomicUsize,
}

#[async_trait]
impl AiReadOnlyAgentTurnPlanner for AdoptionOnlyPlanner {
    async fn initial_plan(&self, _lease: &AiRunLease) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        Err(AiError::Conflict)
    }

    async fn continuation_plan(
        &self,
        lease: &AiRunLease,
        _provider_turns: u32,
        _continuation: AiAgentContinuation,
    ) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        self.continuation_count.fetch_add(1, Ordering::SeqCst);
        AiReadOnlyAgentTurnPlan::new(
            AiProviderCallPlan::test_plan(lease, self.scope.clone(), true),
            self.route.clone(),
            test_rules(self.scope.clone()),
            false,
        )
    }
}

pub(super) struct TestCheckpointAdopter {
    pub(super) adopted: Mutex<Option<AiAdoptedReadOnlyToolBatch>>,
    pub(super) consumed: AtomicBool,
}

#[async_trait]
impl AiAgentCheckpointAdopter for TestCheckpointAdopter {
    async fn adopt_tool_batch(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedReadOnlyToolBatch>, AiError> {
        let adopted = self
            .adopted
            .lock()
            .expect("test adoption lock should not be poisoned")
            .take();
        if adopted
            .as_ref()
            .map(AiAdoptedReadOnlyToolBatch::checkpoint_id)
            != lease.latest_checkpoint_id()
        {
            return Err(AiError::Conflict);
        }
        Ok(adopted)
    }

    async fn consume_before_provider(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<AiRunLease, AiError> {
        if lease.latest_checkpoint_id() != Some(checkpoint_id)
            || self.consumed.swap(true, Ordering::SeqCst)
        {
            return Err(AiError::Conflict);
        }
        Ok(lease.test_without_checkpoint())
    }
}

pub(super) struct CheckpointClearedProvider {
    pub(super) response: Mutex<Option<AiProviderCallResult>>,
}

#[async_trait]
impl AiAgentProviderTurnExecutor for CheckpointClearedProvider {
    async fn execute_turn(
        &self,
        lease: &AiRunLease,
        _plan: AiProviderCallPlan,
    ) -> Result<AiProviderCallResult, AiError> {
        if lease.latest_checkpoint_id().is_some() {
            return Err(AiError::Conflict);
        }
        self.response
            .lock()
            .expect("test response lock should not be poisoned")
            .take()
            .ok_or(AiError::Conflict)
    }
}

#[async_trait]
impl AiReadOnlyAgentTurnPlanner for InvalidContinuationPlanner {
    async fn initial_plan(&self, lease: &AiRunLease) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        AiReadOnlyAgentTurnPlan::new(
            AiProviderCallPlan::test_plan(lease, self.scope.clone(), false),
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
    ) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        AiReadOnlyAgentTurnPlan::new(
            AiProviderCallPlan::test_plan(lease, self.scope.clone(), false),
            self.route.clone(),
            test_rules(self.scope.clone()),
            false,
        )
    }
}

pub(super) struct TestToolExecutor {
    pub(super) expose_result: bool,
}

#[derive(Default)]
pub(super) struct ChatForbiddenBoundaries {
    pub(super) tool_calls: AtomicUsize,
    pub(super) provider_checkpoints: AtomicUsize,
    pub(super) tool_batch_checkpoints: AtomicUsize,
}

#[async_trait]
impl AiAgentReadOnlyToolExecutor for ChatForbiddenBoundaries {
    async fn execute_tool(
        &self,
        _lease: &AiRunLease,
        _provider_result: &AiProviderCallResult,
        _context: AiApplicationToolCallContext,
        _route: AiToolResultEgressRoute,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        self.tool_calls.fetch_add(1, Ordering::SeqCst);
        Err(AiError::Forbidden)
    }
}

#[async_trait]
impl AiAgentCheckpointWriter for ChatForbiddenBoundaries {
    async fn persist_provider_turn(
        &self,
        _lease: &AiRunLease,
        _result: &AiProviderCallResult,
        _scope: &AiScope,
        _correlation_id: &str,
        _route: &AiToolResultEgressRoute,
        _rules: &AiResolvedRuleSet,
        _rule_usage: AiRuleRunUsage,
        _provider_turns: u32,
        _total_tool_calls: u32,
    ) -> Result<AiRunLease, AiError> {
        self.provider_checkpoints.fetch_add(1, Ordering::SeqCst);
        Err(AiError::Forbidden)
    }

    async fn persist_tool_batch(
        &self,
        _lease: &AiRunLease,
        _result: &AiProviderCallResult,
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
        self.tool_batch_checkpoints.fetch_add(1, Ordering::SeqCst);
        Err(AiError::Forbidden)
    }
}

#[async_trait]
impl AiAgentReadOnlyToolExecutor for TestToolExecutor {
    async fn execute_tool(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        _context: AiApplicationToolCallContext,
        _route: AiToolResultEgressRoute,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        let call = provider_result
            .tool_calls()
            .first()
            .expect("test tool call should exist");
        let manifest = self
            .expose_result
            .then(|| test_manifest(lease, AiEgressCapability::ToolResult));
        Ok(AiPersistedApplicationToolCall::test_completed(
            lease.clone(),
            call.call_id(),
            call.tool_id().as_str(),
            self.expose_result.then(|| json!({"record": "safe"})),
            manifest,
        ))
    }
}

pub(super) struct TestOutputWriter;

#[async_trait]
impl AiAgentProviderOutputWriter for TestOutputWriter {
    async fn persist_output(
        &self,
        lease: &AiRunLease,
        _result: &AiProviderCallResult,
    ) -> Result<AiPersistedProviderOutput, AiError> {
        Ok(AiPersistedProviderOutput::test_output(lease.clone()))
    }
}

pub(super) struct CancellingOutputWriter {
    pub(super) run: Arc<TestRunControl>,
}

#[async_trait]
impl AiAgentProviderOutputWriter for CancellingOutputWriter {
    async fn persist_output(
        &self,
        lease: &AiRunLease,
        _result: &AiProviderCallResult,
    ) -> Result<AiPersistedProviderOutput, AiError> {
        self.run.cancelled.store(true, Ordering::SeqCst);
        Ok(AiPersistedProviderOutput::test_output(lease.clone()))
    }
}

pub(super) struct TestCheckpointWriter;

#[async_trait]
impl AiAgentCheckpointWriter for TestCheckpointWriter {
    async fn persist_provider_turn(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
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
        Ok(lease.test_with_checkpoint(Uuid::new_v4()))
    }

    async fn persist_tool_batch(
        &self,
        lease: &AiRunLease,
        _result: &AiProviderCallResult,
        completed_tools: &[AiPersistedApplicationToolCall],
        _continuation: &AiAgentContinuation,
        _scope: &AiScope,
        _correlation_id: &str,
        _route: &AiToolResultEgressRoute,
        _rules: &AiResolvedRuleSet,
        _rule_usage: AiRuleRunUsage,
        _provider_turns: u32,
        total_tool_calls: u32,
    ) -> Result<AiRunLease, AiError> {
        if completed_tools.is_empty()
            || usize::try_from(total_tool_calls).map_or(true, |total| total < completed_tools.len())
        {
            return Err(AiError::Conflict);
        }
        Ok(lease.test_with_checkpoint(Uuid::new_v4()))
    }
}

#[async_trait]
impl AiAgentCheckpointAdopter for TestCheckpointWriter {
    async fn adopt_tool_batch(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedReadOnlyToolBatch>, AiError> {
        Ok(None)
    }

    async fn consume_before_provider(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<AiRunLease, AiError> {
        if lease.latest_checkpoint_id() != Some(checkpoint_id) {
            return Err(AiError::Conflict);
        }
        Ok(lease.test_without_checkpoint())
    }
}

pub(super) struct RejectProviderCheckpoint;

#[async_trait]
impl AiAgentCheckpointWriter for RejectProviderCheckpoint {
    async fn persist_provider_turn(
        &self,
        _lease: &AiRunLease,
        _result: &AiProviderCallResult,
        _scope: &AiScope,
        _correlation_id: &str,
        _route: &AiToolResultEgressRoute,
        _rules: &AiResolvedRuleSet,
        _rule_usage: AiRuleRunUsage,
        _provider_turns: u32,
        _total_tool_calls: u32,
    ) -> Result<AiRunLease, AiError> {
        Err(AiError::PersistenceFailed)
    }

    async fn persist_tool_batch(
        &self,
        _lease: &AiRunLease,
        _result: &AiProviderCallResult,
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

pub(super) struct PendingRetainedProviderExecutor {
    pub(super) settlement: crate::AiRunInterruptSettlement,
    pub(super) interrupts: AtomicUsize,
    /// Cancellation must land *while* the provider turn is in flight; a run
    /// cancelled before the turn starts never reaches an interrupt.
    pub(super) run: Arc<TestRunControl>,
}

#[async_trait]
impl AiAgentProviderTurnExecutor for PendingRetainedProviderExecutor {
    async fn execute_turn(
        &self,
        _lease: &AiRunLease,
        _plan: AiProviderCallPlan,
    ) -> Result<AiProviderCallResult, AiError> {
        Err(AiError::Conflict)
    }

    async fn execute_retained_turn(
        &self,
        lease: Arc<tokio::sync::Mutex<AiRunLease>>,
        _plan: AiProviderCallPlan,
        _session_plan: crate::AiProviderSessionTurnPlan,
        _session_service: Arc<dyn crate::AiProviderSessionService>,
        _execution: Option<Arc<dyn AiProviderDynamicToolExecution>>,
    ) -> Result<AiProviderCallResult, AiError> {
        let guard = lease.lock().await;
        self.run.cancelled.store(true, Ordering::SeqCst);
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        drop(guard);
        std::future::pending().await
    }

    async fn interrupt_run(
        &self,
        _lease: &AiRunLease,
    ) -> Result<crate::AiRunInterruptSettlement, AiError> {
        self.interrupts.fetch_add(1, Ordering::SeqCst);
        Ok(self.settlement)
    }
}

#[derive(Default)]
pub(super) struct InterruptSessionService {
    pub(super) settlements: AtomicUsize,
    pub(super) run_cleanups: AtomicUsize,
    pub(super) settlement_fails: bool,
}

#[async_trait]
impl crate::AiProviderSessionService for InterruptSessionService {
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
        _claim: &crate::AiProviderSessionClaim,
    ) -> Result<crate::AiProviderSessionClaim, AiError> {
        Err(AiError::Conflict)
    }

    async fn commit_turn(
        &self,
        _lease: &AiRunLease,
        _claim: &crate::AiProviderSessionClaim,
        _commit: crate::AiProviderSessionCommit,
    ) -> Result<crate::AiProviderSessionBindingView, AiError> {
        Err(AiError::Conflict)
    }

    async fn settle_interrupted_turn(
        &self,
        lease: &AiRunLease,
        settlement: crate::AiRunInterruptSettlement,
    ) -> Result<crate::AiProviderSessionBindingView, AiError> {
        assert!(
            settlement.retains_thread(),
            "the durable boundary must never be asked to retain an unsettled thread"
        );
        self.settlements.fetch_add(1, Ordering::SeqCst);
        if self.settlement_fails {
            return Err(AiError::Conflict);
        }
        Ok(crate::AiProviderSessionBindingView {
            binding_id: Uuid::from_u128(7),
            session_id: lease.session_id(),
            scope: test_scope(),
            descriptor: retained_descriptor(),
            state: crate::AiProviderSessionState::Active,
            through_message_sequence: 1,
            transcript_fingerprint: "d".repeat(64),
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
        Err(AiError::Conflict)
    }

    async fn require_cleanup_for_run(
        &self,
        _lease: &AiRunLease,
        reason_code: &str,
    ) -> Result<(), AiError> {
        assert_eq!(reason_code, "provider_session_interrupted_unsettled");
        self.run_cleanups.fetch_add(1, Ordering::SeqCst);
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

pub(super) fn principal_reference() -> PrincipalReference {
    AuthPrincipal::User(AuthUser {
        user_id: "coordinator-user".to_owned(),
        session_id: Uuid::new_v4(),
        roles: Vec::new(),
        scopes: Vec::new(),
        session: SessionContext::default(),
        token_claims: AccessTokenMetadata {
            tenant_id: Some("coordinator-tenant".to_owned()),
            ..AccessTokenMetadata::default()
        },
    })
    .reference()
}

pub(super) fn test_scope() -> AiScope {
    AiScope::new("test", "coordinator-scope").with_tenant_id("coordinator-tenant")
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
        crate::AiRuleConstraints {
            enabled: true,
            maximum_classification: DataClassification::Restricted,
            maximum_tool_maturity: crate::ToolMaturity::ReadOnly,
            approval_requirement: crate::AiRuleApprovalRequirement::DescriptorPolicy,
            allowed_tool_fingerprints: None,
            allowed_provider_kinds: None,
            allowed_provider_capabilities: None,
            allow_provider_retention: true,
            allow_byok: true,
            budget: crate::AiRuleBudgetCeilings {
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
        "agent-test",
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

pub(super) fn test_manifest(
    lease: &AiRunLease,
    capability: AiEgressCapability,
) -> AiEgressManifest {
    AiEgressManifest {
        provider_profile_id: "test-provider-profile".to_owned(),
        provider_kind: "openai".to_owned(),
        model: "coordinator-test-model".to_owned(),
        destination: "test-provider-boundary".to_owned(),
        destination_trust: AiDestinationTrust::ExternalProcessor,
        capability,
        scope: test_scope(),
        session_id: Some(lease.session_id()),
        run_id: Some(lease.run_id()),
        sources: vec![AiDataSourceRef {
            kind: "test".to_owned(),
            reference: "test-result".to_owned(),
            classification: DataClassification::Public,
            trust: AiSourceTrust::ResolverResult,
        }],
        estimated_bytes: 64,
        estimated_tokens: 0,
        attachment_count: 0,
        purpose: "agent-test".to_owned(),
        retention: "none".to_owned(),
        residency: None,
        policy_version: "egress-v1".to_owned(),
        consent_reference: None,
    }
}

#[cfg(feature = "provider-codex-app-server")]
pub(super) fn canonical_dynamic_plan(
    lease: &AiRunLease,
) -> (AiProviderCallPlan, crate::ModelToolDefinition) {
    let (catalog, definition) = crate::providers::canonical_dynamic_tool_catalog();
    let tool_id = crate::AiToolId::parse(definition.tool_id.clone())
        .expect("canonical generated tool ID should validate");
    let descriptor = catalog
        .descriptor(&tool_id)
        .expect("canonical generated descriptor should be registered");
    let mut policy = crate::AiToolPolicySet::new(crate::ToolMaturity::ReadOnly);
    policy.bind(crate::AiToolPolicyBinding {
        tool_id,
        fingerprint: descriptor.fingerprint.clone(),
        enabled: true,
    });
    let scope = test_scope();
    let request = crate::ModelRequest {
        model: "model-1".to_owned(),
        instructions: Vec::new(),
        input: vec![crate::ModelInputBlock::Text {
            text: "Use inventory_count with Limit 3 and return the count.".to_owned(),
        }],
        continuation: None,
        continuation_mode: crate::ModelContinuationMode::ProviderRetained,
        tools: vec![definition.clone()],
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(128),
    };
    let budget = crate::AiBudgetReservationRequest {
        scope: scope.clone(),
        session_id: lease.session_id(),
        run_id: lease.run_id(),
        attempt_id: lease.attempt_id(),
        lease_generation: lease.lease_generation(),
        provider_kind: crate::ProviderKind::LocalHarness,
        model: request.model.clone(),
        reasoning_effort: request.reasoning_effort,
        pricing_policy_version: "canonical-codex-v1".to_owned(),
        estimate: crate::AiBudgetAmounts {
            output_tokens: 128,
            runs: 1,
            tool_units: 1,
            ..crate::AiBudgetAmounts::default()
        },
        idempotency_key: Uuid::new_v4().to_string(),
        expires_at: time::OffsetDateTime::now_utc() + Duration::minutes(5),
    };
    let manifest = AiEgressManifest {
        provider_profile_id: "canonical-codex-profile".to_owned(),
        provider_kind: crate::ProviderKind::LocalHarness.as_str().to_owned(),
        model: request.model.clone(),
        destination: "sandboxed-local-harness".to_owned(),
        destination_trust: AiDestinationTrust::Local,
        capability: AiEgressCapability::ModelInference,
        scope,
        session_id: Some(lease.session_id()),
        run_id: Some(lease.run_id()),
        sources: vec![AiDataSourceRef {
            kind: "user_message".to_owned(),
            reference: "canonical-generated-tool-test".to_owned(),
            classification: DataClassification::Internal,
            trust: AiSourceTrust::UserProvided,
        }],
        estimated_bytes: request.conservative_egress_bytes(),
        estimated_tokens: 64,
        attachment_count: 0,
        purpose: "answer-with-registered-tool".to_owned(),
        retention: "provider-session".to_owned(),
        residency: None,
        policy_version: "canonical-egress-v1".to_owned(),
        consent_reference: None,
    };
    let plan = AiProviderCallPlan::new_with_tools(
        crate::ProviderKind::LocalHarness,
        request,
        budget,
        vec![manifest],
        "canonical-generated-dynamic-turn",
        &catalog,
        &policy,
    )
    .expect("canonical generated dynamic plan should validate");
    (plan, definition)
}

pub(super) fn adopted_read_only_checkpoint(
    lease: &AiRunLease,
    checkpoint_id: Uuid,
) -> AiAdoptedReadOnlyToolBatch {
    let result = AiProviderCallResult::test_result(
        lease,
        None,
        "adopted-response",
        vec![("adopted-call", "test.read", json!({}))],
    );
    let persisted = AiPersistedApplicationToolCall::test_completed(
        lease.clone(),
        "adopted-call",
        "test.read",
        Some(json!({"record": "safe"})),
        Some(test_manifest(lease, AiEgressCapability::ToolResult)),
    );
    let continuation = AiAgentContinuation::from_persisted_results(
        ModelContinuation::ProviderResponse {
            response_id: "adopted-response".to_owned(),
        },
        crate::ModelReasoningEffort::Unspecified,
        &[persisted],
        Vec::new(),
    )
    .expect("test continuation should bind");
    let resolution =
        AiAgentRuleResolution::new(test_rules(test_scope()), time::OffsetDateTime::now_utc())
            .expect("test rules should resolve");
    let rule_usage = AiRuleRunUsage::default()
        .accept_provider_with_web_searches(result.usage(), 0, &resolution)
        .and_then(|usage| usage.accept_tool_calls(1, &resolution))
        .expect("adopted usage should fit test rules");
    AiAdoptedReadOnlyToolBatch::new(
        checkpoint_id,
        1,
        1,
        test_scope(),
        continuation,
        resolution.rules().fingerprint().to_owned(),
        rule_usage,
    )
}

pub(super) fn limits(heartbeat_millis: i64) -> AiReadOnlyAgentCoordinatorLimits {
    limits_with_provider_turns(heartbeat_millis, 4)
}

pub(super) fn limits_with_provider_turns(
    heartbeat_millis: i64,
    maximum_provider_turns: u32,
) -> AiReadOnlyAgentCoordinatorLimits {
    AiReadOnlyAgentCoordinatorLimits::new(
        AiAgentLoopLimits::new(maximum_provider_turns, 8)
            .expect("test loop limits should validate"),
        Duration::milliseconds(heartbeat_millis),
    )
    .expect("test coordinator limits should validate")
}

pub(super) fn coordinator(
    run: Arc<TestRunControl>,
    provider: Arc<TestProviderExecutor>,
    planner: Arc<TestPlanner>,
    expose_tool_result: bool,
    coordinator_limits: AiReadOnlyAgentCoordinatorLimits,
) -> AiReadOnlyAgentCoordinator {
    AiReadOnlyAgentCoordinator::new(
        run,
        provider,
        Arc::new(TestToolExecutor {
            expose_result: expose_tool_result,
        }),
        Arc::new(TestOutputWriter),
        Arc::new(TestCheckpointWriter),
        Arc::new(TestCheckpointWriter),
        Arc::new(TestRuleResolver),
        planner,
        coordinator_limits,
    )
}

pub(super) fn interrupted_retained_coordinator(
    settlement: crate::AiRunInterruptSettlement,
    settlement_fails: bool,
) -> (
    AiReadOnlyAgentCoordinator,
    Arc<InterruptSessionService>,
    Arc<PendingRetainedProviderExecutor>,
) {
    let run = Arc::new(TestRunControl::new());
    let descriptor = retained_descriptor();
    let planner = Arc::new(TestRetainedChatPlanner {
        scope: test_scope(),
        provider_session: crate::AiProviderSessionTurnPlan::new(descriptor, "c".repeat(64))
            .expect("retained turn plan should validate"),
    });
    let provider = Arc::new(PendingRetainedProviderExecutor {
        settlement,
        interrupts: AtomicUsize::new(0),
        run: run.clone(),
    });
    let session_service = Arc::new(InterruptSessionService {
        settlement_fails,
        ..InterruptSessionService::default()
    });
    let forbidden = Arc::new(ChatForbiddenBoundaries::default());
    let coordinator = AiReadOnlyAgentCoordinator::new(
        run.clone(),
        provider.clone(),
        forbidden.clone(),
        Arc::new(TestOutputWriter),
        forbidden.clone(),
        Arc::new(TestCheckpointWriter),
        Arc::new(TestRuleResolver),
        planner,
        limits(50),
    )
    .with_provider_session_service(session_service.clone());

    (coordinator, session_service, provider)
}

pub(super) async fn interrupted_retained_run(
    settlement: crate::AiRunInterruptSettlement,
    lease: &AiRunLease,
    settlement_fails: bool,
) -> (
    Arc<InterruptSessionService>,
    Arc<PendingRetainedProviderExecutor>,
) {
    let (coordinator, session_service, provider) =
        interrupted_retained_coordinator(settlement, settlement_fails);

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        coordinator.execute_claimed(lease),
    )
    .await
    .expect("cancellation must keep polling the inline lease owner")
    .expect("an interrupted run should close as cancelled");
    assert!(matches!(outcome, Cancelled { .. }));
    assert_eq!(provider.interrupts.load(Ordering::SeqCst), 1);
    (session_service, provider)
}
