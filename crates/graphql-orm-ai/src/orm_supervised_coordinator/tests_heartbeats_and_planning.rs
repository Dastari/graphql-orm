//! Unit tests covering heartbeat polling/draining, planner error handling,
//! turn-plan validation, and coordinator limits validation.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agql_auth::FixedClock;
use async_trait::async_trait;
use time::Duration;
use uuid::Uuid;

use super::tests_support::{
    RetainedSupervisedSessionService, TestApprovalStager, TestCheckpointControl,
    TestCheckpointWriter, TestOutputWriter, TestPlanner, TestProviderExecutor, TestRuleResolver,
    TestRunControl, adopted_checkpoint, limits, principal_reference, retained_descriptor,
    test_route, test_rules, test_scope, unused_automatic, unused_resume,
};
use super::{
    AiSupervisedAgentCoordinator, AiSupervisedAgentCoordinatorLimits, AiSupervisedAgentRunOutcome,
    AiSupervisedAgentTurnPlan, AiSupervisedAgentTurnPlanner,
};
use crate::{
    AiAgentContinuation, AiAgentLoopLimits, AiAgentProviderTurnExecutor, AiAgentRunControl,
    AiError, AiProviderCallPlan, AiRunCompletion, AiRunLease, AiRunState,
};

#[derive(Default)]
struct NativeHeartbeatGate {
    writer: tokio::sync::Mutex<()>,
    started: tokio::sync::Notify,
    finished: AtomicBool,
}

struct NativeHeartbeatRun(Arc<NativeHeartbeatGate>);
#[async_trait]
impl AiAgentRunControl for NativeHeartbeatRun {
    async fn start(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError> {
        Ok(lease.clone())
    }
    async fn heartbeat(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError> {
        self.0.started.notify_one();
        let _writer = self.0.writer.lock().await;
        tokio::task::yield_now().await;
        self.0.finished.store(true, Ordering::SeqCst);
        Ok(lease.clone())
    }
    async fn finish(&self, _: &AiRunLease, _: AiRunCompletion) -> Result<(), AiError> {
        Ok(())
    }
}
struct NativeHeartbeatProvider(Arc<NativeHeartbeatGate>);
impl NativeHeartbeatProvider {
    async fn complete(&self, lease: &AiRunLease) -> Result<crate::AiProviderCallResult, AiError> {
        let writer = self.0.writer.lock().await;
        self.0.started.notified().await;
        drop(writer);
        Ok(crate::AiProviderCallResult::test_result(
            lease,
            None,
            "native-heartbeat",
            vec![],
        ))
    }
}
#[async_trait]
impl AiAgentProviderTurnExecutor for NativeHeartbeatProvider {
    async fn execute_turn(
        &self,
        lease: &AiRunLease,
        _: AiProviderCallPlan,
    ) -> Result<crate::AiProviderCallResult, AiError> {
        self.complete(lease).await
    }
    async fn execute_retained_turn(
        &self,
        lease: Arc<tokio::sync::Mutex<AiRunLease>>,
        _: AiProviderCallPlan,
        _: crate::AiProviderSessionTurnPlan,
        _: Arc<dyn crate::AiProviderSessionService>,
        _: Option<Arc<dyn crate::AiProviderDynamicToolExecution>>,
    ) -> Result<crate::AiProviderCallResult, AiError> {
        let held = lease.lock().await;
        // Simulate a callback that needs continued polling while the heartbeat waits for its fence.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let snapshot = held.clone();
        drop(held);
        self.complete(&snapshot).await
    }
}

async fn native_heartbeat_case(retained: bool) {
    let gate = Arc::new(NativeHeartbeatGate::default());
    let mut lease = AiRunLease::test_running(principal_reference());
    let mut limits = limits();
    limits.heartbeat_interval = Duration::milliseconds(1);
    let coordinator = AiSupervisedAgentCoordinator::new(
        Arc::new(NativeHeartbeatRun(gate.clone())),
        Arc::new(NativeHeartbeatProvider(gate.clone())),
        Arc::new(TestOutputWriter),
        Arc::new(TestCheckpointWriter {
            provider_checkpoints: AtomicUsize::new(0),
        }),
        Arc::new(TestCheckpointControl {
            adopted: Mutex::new(None),
            consumed: AtomicBool::new(false),
        }),
        Arc::new(TestApprovalStager {
            calls: AtomicUsize::new(0),
            saw_checkpoint: AtomicBool::new(false),
        }),
        unused_automatic(),
        unused_resume(),
        Arc::new(TestRuleResolver),
        Arc::new(TestPlanner {
            scope: test_scope(),
            route: test_route(),
            continuation_count: AtomicUsize::new(0),
        }),
        Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
        limits,
    );
    let plan = AiProviderCallPlan::test_supervised_plan(&lease, test_scope(), false);
    let work = async {
        if retained {
            let descriptor = retained_descriptor();
            let sessions = Arc::new(RetainedSupervisedSessionService {
                claim: Mutex::new(None),
                run: Arc::new(TestRunControl::new()),
                reclaimed: Arc::new(AtomicBool::new(false)),
                commits: AtomicUsize::new(0),
                cleanups: AtomicUsize::new(0),
            });
            coordinator
                .execute_retained_provider_with_heartbeats(
                    &mut lease,
                    plan,
                    crate::AiProviderSessionTurnPlan::new(descriptor, "c".repeat(64)).unwrap(),
                    sessions,
                    None,
                )
                .await
        } else {
            coordinator
                .execute_provider_with_heartbeats(&mut lease, plan)
                .await
        }
    };
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(10), work)
            .await
            .expect("provider-held write must make progress while renewal waits")
            .is_ok()
    );
    assert!(
        gate.finished.load(Ordering::SeqCst),
        "started renewal must settle before returning provider completion"
    );
}
#[tokio::test]
async fn native_supervised_heartbeat_polls_writer_and_drains_renewal() {
    native_heartbeat_case(false).await;
}
#[tokio::test]
async fn native_retained_heartbeat_polls_callback_fence_then_writer_and_drains_renewal() {
    native_heartbeat_case(true).await;
}

/// Planner whose initial and continuation plans both return one error.
struct FailingPlanner {
    error: fn() -> AiError,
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
struct ContinuationAsInitialPlanner;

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
struct WarningCapture(Arc<Mutex<Vec<String>>>);

impl WarningCapture {
    fn events(&self) -> Vec<String> {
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

fn coordinator_with_planner(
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

fn idle_provider() -> Arc<TestProviderExecutor> {
    Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::new()),
        require_checkpoint_cleared: false,
        calls: AtomicUsize::new(0),
        closed: Mutex::new(Vec::new()),
    })
}

fn empty_checkpoints() -> Arc<TestCheckpointControl> {
    Arc::new(TestCheckpointControl {
        adopted: Mutex::new(None),
        consumed: AtomicBool::new(false),
    })
}

#[tokio::test]
async fn initial_planner_errors_are_persisted_by_variant_logged_and_retryable() {
    type PlannerErrorCase = (fn() -> AiError, &'static str);
    let cases: [PlannerErrorCase; 7] = [
        (|| AiError::BudgetDenied, "budget_denied"),
        (|| AiError::EgressDenied, "egress_denied"),
        (|| AiError::Conflict, "conflict"),
        (|| AiError::Forbidden, "forbidden"),
        (
            || AiError::InvalidConfiguration("private host detail".to_owned()),
            "invalid_configuration",
        ),
        (
            || AiError::InvalidInput("private host detail".to_owned()),
            "invalid_input",
        ),
        (
            || AiError::PreTransportBudgetDenied,
            "pre_transport_budget_denied",
        ),
    ];
    for (error, classification) in cases {
        let lease = AiRunLease::test_running(principal_reference());
        let run = Arc::new(TestRunControl::new());
        let provider = idle_provider();
        let coordinator = coordinator_with_planner(
            run.clone(),
            provider.clone(),
            empty_checkpoints(),
            Arc::new(FailingPlanner { error }),
        );
        let capture = WarningCapture::default();
        let outcome = {
            let _guard = tracing::subscriber::set_default(capture.clone());
            coordinator
                .execute_claimed(&lease)
                .await
                .expect("a planner refusal is a durable terminal failure")
        };

        assert_eq!(
            outcome,
            AiSupervisedAgentRunOutcome::Failed {
                provider_turns: 0,
                total_tool_calls: 0,
            }
        );
        assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
        let code = format!("supervised_initial_plan_failed:{classification}");
        assert_eq!(run.final_states(), vec![AiRunState::Failed]);
        assert_eq!(run.final_codes(), vec![(code.clone(), Some(code.clone()))]);
        let warnings = capture.events();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains(&format!("run_id={}", lease.run_id().0)));
        assert!(warnings[0].contains("code=supervised_initial_plan_failed"));
        assert!(warnings[0].contains(&format!("error={classification}")));
        assert!(!warnings[0].contains("private host detail"));
        // Planning precedes every reservation, so committed rows show no
        // possible dispatch and the client is offered a retry.
        assert_eq!(
            crate::classify_run_retry(
                crate::AiRunRetryEvidence {
                    terminal: crate::AiRunTerminalEvent::Failed,
                    produced_assistant_output: false,
                    provider_dispatch_possible: false,
                    consequential_tool_dispatch_possible: false,
                },
                Some(&code),
            ),
            crate::AiRunRetryAdmission::Allowed
        );
    }
}

#[tokio::test]
async fn initial_continuation_plan_is_a_distinct_logged_failure() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = idle_provider();
    let coordinator = coordinator_with_planner(
        run.clone(),
        provider.clone(),
        empty_checkpoints(),
        Arc::new(ContinuationAsInitialPlanner),
    );
    let capture = WarningCapture::default();
    {
        let _guard = tracing::subscriber::set_default(capture.clone());
        coordinator
            .execute_claimed(&lease)
            .await
            .expect("a phase-invalid plan is a durable terminal failure");
    }

    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    let code = "supervised_initial_plan_phase_invalid".to_owned();
    assert_eq!(run.final_codes(), vec![(code.clone(), Some(code.clone()))]);
    let warnings = capture.events();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains(&format!("code={code}")));
    assert!(crate::is_initial_planning_failure_code(&code));
}

#[tokio::test]
async fn continuation_planner_error_is_persisted_by_variant_and_stays_refused() {
    let base = AiRunLease::test_running(principal_reference());
    let checkpoint_id = Uuid::new_v4();
    let claimed = base.test_with_checkpoint(checkpoint_id);
    let control = Arc::new(TestCheckpointControl {
        adopted: Mutex::new(Some(adopted_checkpoint(&base, checkpoint_id))),
        consumed: AtomicBool::new(false),
    });
    let run = Arc::new(TestRunControl::new());
    let provider = idle_provider();
    let coordinator = coordinator_with_planner(
        run.clone(),
        provider.clone(),
        control.clone(),
        Arc::new(FailingPlanner {
            error: || AiError::BudgetDenied,
        }),
    );

    coordinator
        .execute_claimed(&claimed)
        .await
        .expect("a continuation planner refusal is a durable terminal failure");

    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert!(!control.consumed.load(Ordering::SeqCst));
    let code = "supervised_continuation_plan_failed:budget_denied".to_owned();
    assert_eq!(run.final_codes(), vec![(code.clone(), Some(code.clone()))]);
    // An earlier turn already crossed the provider boundary, so this run
    // is not proven safe to author again.
    assert!(!crate::is_initial_planning_failure_code(&code));
    assert_eq!(
        crate::classify_run_retry(
            crate::AiRunRetryEvidence {
                terminal: crate::AiRunTerminalEvent::Failed,
                produced_assistant_output: false,
                provider_dispatch_possible: true,
                consequential_tool_dispatch_possible: false,
            },
            Some(&code),
        ),
        crate::AiRunRetryAdmission::RefusedUncertain
    );
}

#[test]
fn supervised_turn_rejects_a_read_only_provider_plan() {
    let lease = AiRunLease::test_running(principal_reference());
    let result = AiSupervisedAgentTurnPlan::new(
        AiProviderCallPlan::test_plan(&lease, test_scope(), false),
        test_route(),
        test_rules(test_scope()),
        false,
    );

    assert!(matches!(result, Err(AiError::InvalidInput(_))));
}

#[test]
fn limits_reject_unbounded_approval_waits() {
    let result = AiSupervisedAgentCoordinatorLimits::new(
        AiAgentLoopLimits::new(4, 8).expect("test loop limits should validate"),
        Duration::seconds(1),
        Duration::days(2),
        false,
    );

    assert!(matches!(result, Err(AiError::InvalidConfiguration(_))));
}
