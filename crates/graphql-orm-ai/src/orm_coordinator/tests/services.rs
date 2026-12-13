//! Fake run-control, checkpoint, tool, and output services.

use super::*;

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

pub(super) struct TestCheckpointAdopter {
    pub(super) adopted: Mutex<Option<AiAdoptedReadOnlyToolBatch>>,
    pub(super) consumed: AtomicBool,
}

#[async_trait]
impl AiAgentCheckpointAdopter for TestCheckpointAdopter {
    async fn admit_subscription_results(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Vec<crate::AiWithheldSubscriptionResult>, AiError> {
        Ok(Vec::new())
    }

    async fn subscription_adoption_egress_denied_closed(
        &self,
        _lease: &AiRunLease,
    ) -> Result<bool, AiError> {
        Ok(false)
    }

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
    async fn admit_subscription_results(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Vec<crate::AiWithheldSubscriptionResult>, AiError> {
        Ok(Vec::new())
    }

    async fn subscription_adoption_egress_denied_closed(
        &self,
        _lease: &AiRunLease,
    ) -> Result<bool, AiError> {
        Ok(false)
    }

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
