//! Fake provider executors and provider-session services.

use super::*;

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
