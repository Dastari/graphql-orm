//! A temporary failure before the provider is asked ends the attempt, not the
//! run. A refusal ends the run at once.

use super::*;

/// Answers adoption and consumption as the test adopter, except for one fixed
/// failure.
struct FailingCheckpointAdopter {
    inner: TestCheckpointAdopter,
    adoption: Option<fn() -> AiError>,
    consumption: Option<fn() -> AiError>,
}

#[async_trait]
impl AiAgentCheckpointAdopter for FailingCheckpointAdopter {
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
        match self.adoption {
            Some(error) => Err(error()),
            None => self.inner.adopt_tool_batch(lease).await,
        }
    }

    async fn consume_before_provider(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<AiRunLease, AiError> {
        match self.consumption {
            Some(error) => Err(error()),
            None => {
                self.inner
                    .consume_before_provider(lease, checkpoint_id)
                    .await
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Adoption,
    Consumption,
    /// Consumption of the batch that this same attempt has just persisted.
    ConsumptionInLoop,
}

const STEPS: [Step; 3] = [Step::Adoption, Step::Consumption, Step::ConsumptionInLoop];

const TEMPORARY: [fn() -> AiError; 2] =
    [|| AiError::PersistenceFailed, || AiError::RuntimeNotReady];

const REFUSALS: [fn() -> AiError; 5] = [
    || AiError::Conflict,
    || AiError::Forbidden,
    || AiError::ReauthorizationFailed,
    || AiError::NotFound,
    || AiError::EgressDenied,
];

/// Runs one claimed attempt in which `step` fails with `error`.
async fn attempt(
    step: Step,
    error: fn() -> AiError,
    cancelled: bool,
) -> (
    Result<crate::AiReadOnlyAgentRunOutcome, AiError>,
    Arc<TestRunControl>,
) {
    let base_lease = AiRunLease::test_running(principal_reference());
    let checkpoint_id = Uuid::new_v4();
    let claimed = if step == Step::ConsumptionInLoop {
        base_lease.clone()
    } else {
        base_lease.test_with_checkpoint(checkpoint_id)
    };
    let run = Arc::new(TestRunControl::new());
    let must_not_run =
        || AiProviderCallResult::test_result(&claimed, None, "must-not-run", Vec::new());
    let first = AiProviderCallResult::test_result(
        &claimed,
        None,
        "response-tool",
        vec![("call-1", "test.read", json!({}))],
    );
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(if step == Step::ConsumptionInLoop {
            VecDeque::from([Ok(first), Ok(must_not_run())])
        } else {
            VecDeque::from([Ok(must_not_run())])
        }),
        delay: None,
    });
    let adopter = Arc::new(FailingCheckpointAdopter {
        inner: TestCheckpointAdopter {
            adopted: Mutex::new(Some(adopted_read_only_checkpoint(
                &base_lease,
                checkpoint_id,
            ))),
            consumed: AtomicBool::new(false),
        },
        adoption: (step == Step::Adoption).then_some(error),
        consumption: (step != Step::Adoption).then_some(error),
    });
    let planner: Arc<dyn AiReadOnlyAgentTurnPlanner> = if step == Step::ConsumptionInLoop {
        Arc::new(TestPlanner {
            scope: test_scope(),
            route: test_route(),
            continuation_count: AtomicUsize::new(0),
        })
    } else {
        Arc::new(AdoptionOnlyPlanner {
            scope: test_scope(),
            route: test_route(),
            continuation_count: AtomicUsize::new(0),
        })
    };
    let coordinator = AiReadOnlyAgentCoordinator::new(
        if cancelled {
            Arc::new(CancelledOnceFailed {
                inner: run.clone(),
                checks: AtomicUsize::new(0),
            }) as Arc<dyn AiAgentRunControl>
        } else {
            run.clone()
        },
        provider.clone(),
        Arc::new(TestToolExecutor {
            expose_result: true,
        }),
        Arc::new(TestOutputWriter),
        Arc::new(TestCheckpointWriter),
        adopter,
        Arc::new(TestRuleResolver),
        planner,
        limits(50),
    );
    let outcome = coordinator.execute_claimed(&claimed).await;
    assert_eq!(
        provider.remaining_responses(),
        1,
        "{step:?}: nothing reached the provider after the failure"
    );
    (outcome, run)
}

/// A run whose cancellation arrives after the attempt has started.
struct CancelledOnceFailed {
    inner: Arc<TestRunControl>,
    checks: AtomicUsize,
}

#[async_trait]
impl AiAgentRunControl for CancelledOnceFailed {
    async fn start(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError> {
        self.inner.start(lease).await
    }

    async fn heartbeat(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError> {
        self.inner.heartbeat(lease).await
    }

    async fn cancellation(&self, lease: &AiRunLease) -> Result<Option<AiRunCancellation>, AiError> {
        if self.checks.fetch_add(1, Ordering::SeqCst) > 0 {
            self.inner.cancelled.store(true, Ordering::SeqCst);
        }
        self.inner.cancellation(lease).await
    }

    async fn finish(&self, lease: &AiRunLease, completion: AiRunCompletion) -> Result<(), AiError> {
        self.inner.finish(lease, completion).await
    }
}

#[tokio::test]
async fn a_temporary_failure_before_the_provider_leaves_the_run_to_another_attempt() {
    for step in STEPS {
        for error in TEMPORARY {
            let (outcome, run) = attempt(step, error, false).await;
            let ended = outcome.expect_err("the attempt ends without an outcome");
            assert_eq!(ended.to_string(), error().to_string(), "{step:?}");
            assert!(run.final_states().is_empty(), "{step:?}, {ended}");
        }
    }
}

#[tokio::test]
async fn a_cancelled_run_is_reported_as_cancelled_after_a_temporary_failure() {
    for step in [Step::Adoption, Step::Consumption] {
        let (outcome, run) = attempt(step, || AiError::PersistenceFailed, true).await;
        assert!(matches!(outcome, Ok(Cancelled { .. })), "{step:?}");
        assert!(run.final_states().is_empty(), "{step:?}");
    }
}

#[tokio::test]
async fn a_refusal_before_the_provider_closes_the_run_at_once() {
    for (step, expected) in [
        (Step::Adoption, "checkpoint_adoption_failed"),
        (Step::Consumption, "checkpoint_consumption_failed"),
        (
            Step::ConsumptionInLoop,
            "application_tool_checkpoint_consumption_failed",
        ),
    ] {
        for error in REFUSALS {
            let (outcome, run) = attempt(step, error, false).await;
            assert!(matches!(outcome, Ok(RecoveryRequired { .. })), "{step:?}");
            assert_eq!(run.final_states(), vec![AiRunState::RecoveryRequired]);
            assert_eq!(run.final_codes(), vec![expected.to_owned()], "{step:?}");
        }
    }
}
