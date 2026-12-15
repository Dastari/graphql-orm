//! A temporary failure before the provider is asked ends the attempt, not the
//! run. A refusal ends the run at once.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agql_auth::FixedClock;
use async_trait::async_trait;
use uuid::Uuid;

use super::tests_support::{
    TestApprovalStager, TestAutomaticCheckpointControl, TestAutomaticPlanner,
    TestCheckpointControl, TestCheckpointWriter, TestOutputWriter, TestPlanner,
    TestProviderExecutor, TestResumeExecutor, TestRuleResolver, TestRunControl,
    TestSubscriptionCheckpointControl, adopted_checkpoint, adopted_subscription_checkpoint, limits,
    principal_reference, test_route, test_scope, unused_automatic, unused_resume,
};
use super::{
    AiAgentSupervisedCheckpointControl, AiSupervisedAgentCoordinator, AiSupervisedAgentRunOutcome,
    AiSupervisedAgentTurnPlanner,
};
use crate::{
    AiAdoptedAutomaticMutationBatch, AiAdoptedSupervisedToolBatch, AiAgentRuleResolution,
    AiAgentRuleResolver, AiError, AiProtectedSupervisedToolBatch, AiProviderRunCloseReason,
    AiRunLease, AiRunState, AiScope, AiSupervisedResumeOutcome,
};

/// Which result the claimed run continues from.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Supervised,
    /// The approved call ran in this same attempt.
    Resumed,
    Subscription,
    Automatic,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Adoption,
    Rules,
    Consumption,
}

const TEMPORARY: [fn() -> AiError; 2] =
    [|| AiError::PersistenceFailed, || AiError::RuntimeNotReady];

const REFUSALS: [fn() -> AiError; 5] = [
    || AiError::Conflict,
    || AiError::Forbidden,
    || AiError::ReauthorizationFailed,
    || AiError::NotFound,
    || AiError::InvalidInput("stale".to_owned()),
];

/// Answers as `inner`, except for one fixed failure.
struct FailingControl {
    inner: Arc<dyn AiAgentSupervisedCheckpointControl>,
    failure: Option<(Step, fn() -> AiError)>,
}

impl FailingControl {
    fn check(&self, step: Step) -> Result<(), AiError> {
        match self.failure {
            Some((failing, error)) if failing == step => Err(error()),
            _ => Ok(()),
        }
    }
}

#[async_trait]
impl AiAgentSupervisedCheckpointControl for FailingControl {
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

    async fn adopt(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedSupervisedToolBatch>, AiError> {
        self.check(Step::Adoption)?;
        self.inner.adopt(lease).await
    }

    async fn consume(
        &self,
        lease: &AiRunLease,
        adopted: &AiAdoptedSupervisedToolBatch,
    ) -> Result<AiRunLease, AiError> {
        self.check(Step::Consumption)?;
        self.inner.consume(lease, adopted).await
    }

    async fn adopt_automatic(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedAutomaticMutationBatch>, AiError> {
        self.inner.adopt_automatic(lease).await
    }

    async fn consume_automatic(
        &self,
        lease: &AiRunLease,
        adopted: &AiAdoptedAutomaticMutationBatch,
    ) -> Result<AiRunLease, AiError> {
        self.check(Step::Consumption)?;
        self.inner.consume_automatic(lease, adopted).await
    }

    async fn adopt_subscription(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<crate::AiAdoptedReadOnlyToolBatch>, AiError> {
        self.inner.adopt_subscription(lease).await
    }

    async fn consume_subscription(
        &self,
        lease: &AiRunLease,
        adopted: &crate::AiAdoptedReadOnlyToolBatch,
    ) -> Result<AiRunLease, AiError> {
        self.check(Step::Consumption)?;
        self.inner.consume_subscription(lease, adopted).await
    }
}

struct FailingRules(fn() -> AiError);

#[async_trait]
impl AiAgentRuleResolver for FailingRules {
    async fn resolve_rules(
        &self,
        _lease: &AiRunLease,
        _scope: &AiScope,
    ) -> Result<AiAgentRuleResolution, AiError> {
        Err(self.0())
    }
}

struct Attempt {
    outcome: Result<AiSupervisedAgentRunOutcome, AiError>,
    run: Arc<TestRunControl>,
    closed: Vec<AiProviderRunCloseReason>,
}

/// Runs one claimed attempt of `kind` in which `step` fails with `error`.
async fn attempt(kind: Kind, step: Step, error: fn() -> AiError) -> Attempt {
    let base = AiRunLease::test_running(principal_reference());
    let checkpoint_id = Uuid::new_v4();
    let claimed = base.test_with_checkpoint(checkpoint_id);
    let adopted = adopted_checkpoint(&base, checkpoint_id);
    let resume = if kind == Kind::Resumed {
        Arc::new(TestResumeExecutor {
            outcome: Mutex::new(Some(AiSupervisedResumeOutcome::Checkpointed(Box::new(
                AiProtectedSupervisedToolBatch::test_protected(claimed.clone(), &adopted),
            )))),
        })
    } else {
        unused_resume()
    };
    let inner: Arc<dyn AiAgentSupervisedCheckpointControl> = match kind {
        Kind::Supervised | Kind::Resumed => Arc::new(TestCheckpointControl {
            adopted: Mutex::new(Some(adopted)),
            consumed: AtomicBool::new(false),
        }),
        Kind::Subscription => Arc::new(TestSubscriptionCheckpointControl {
            adopted: Mutex::new(Some(adopted_subscription_checkpoint(&base, checkpoint_id))),
            consumed: AtomicBool::new(false),
        }),
        Kind::Automatic => Arc::new(TestAutomaticCheckpointControl {
            consumed: AtomicBool::new(false),
        }),
    };
    let planner: Arc<dyn AiSupervisedAgentTurnPlanner> = if kind == Kind::Automatic {
        Arc::new(TestAutomaticPlanner {
            scope: test_scope(),
            route: test_route(),
            continuation_count: AtomicUsize::new(0),
        })
    } else {
        Arc::new(TestPlanner {
            scope: test_scope(),
            route: test_route(),
            continuation_count: AtomicUsize::new(0),
        })
    };
    let rules: Arc<dyn AiAgentRuleResolver> = if step == Step::Rules {
        Arc::new(FailingRules(error))
    } else {
        Arc::new(TestRuleResolver)
    };
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::new()),
        require_checkpoint_cleared: true,
        calls: AtomicUsize::new(0),
        closed: Mutex::new(Vec::new()),
    });
    let run = Arc::new(TestRunControl::new());
    let coordinator = AiSupervisedAgentCoordinator::new(
        run.clone(),
        provider.clone(),
        Arc::new(TestOutputWriter),
        Arc::new(TestCheckpointWriter {
            provider_checkpoints: AtomicUsize::new(0),
        }),
        Arc::new(FailingControl {
            inner,
            failure: (step != Step::Rules).then_some((step, error)),
        }),
        Arc::new(TestApprovalStager {
            calls: AtomicUsize::new(0),
            saw_checkpoint: AtomicBool::new(false),
        }),
        unused_automatic(),
        resume,
        rules,
        planner,
        Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
        limits(),
    );
    let outcome = if kind == Kind::Resumed {
        let claim =
            crate::AiApprovedRunClaim::test_claim(base.test_with_state(AiRunState::WaitingTool));
        coordinator.execute_approved_claim(&claim).await
    } else {
        coordinator.execute_claimed(&claimed).await
    };
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        0,
        "{kind:?}, {step:?}: nothing reached the provider"
    );
    let closed = provider
        .closed
        .lock()
        .unwrap()
        .iter()
        .map(|(_, reason)| *reason)
        .collect();
    Attempt {
        outcome,
        run,
        closed,
    }
}

#[tokio::test]
async fn a_temporary_failure_before_the_provider_leaves_the_run_to_another_attempt() {
    for kind in [Kind::Supervised, Kind::Resumed, Kind::Subscription] {
        for step in [Step::Adoption, Step::Rules, Step::Consumption] {
            for error in TEMPORARY {
                let attempt = attempt(kind, step, error).await;
                let case = format!("{kind:?}, {step:?}, {}", error());
                let ended = attempt
                    .outcome
                    .expect_err(&format!("the attempt ends without an outcome: {case}"));
                assert_eq!(ended.to_string(), error().to_string(), "{case}");
                assert!(attempt.run.final_states().is_empty(), "{case}");
                // The process of this attempt goes; what the run retained stays.
                assert_eq!(
                    attempt.closed,
                    vec![AiProviderRunCloseReason::LeaseLost],
                    "{case}"
                );
            }
        }
    }
}

/// The result of an automatic change is never taken over by another attempt,
/// so leaving the run open would only delay the same end.
#[tokio::test]
async fn an_automatic_change_is_closed_at_once() {
    for (step, state, code) in [
        (
            Step::Rules,
            AiRunState::Failed,
            "supervised_rule_plan_stale",
        ),
        (
            Step::Consumption,
            AiRunState::RecoveryRequired,
            "automatic_checkpoint_consumption_failed",
        ),
    ] {
        for error in TEMPORARY {
            let attempt = attempt(Kind::Automatic, step, error).await;
            assert!(attempt.outcome.is_ok(), "{step:?}");
            assert_eq!(attempt.run.final_states(), vec![state], "{step:?}");
            assert_eq!(attempt.run.final_codes()[0].0, code, "{step:?}");
        }
    }
}

#[tokio::test]
async fn a_refusal_before_the_provider_closes_the_run_at_once() {
    use AiRunState::{Failed, RecoveryRequired};
    for (kind, step, state, code) in [
        (
            Kind::Supervised,
            Step::Adoption,
            RecoveryRequired,
            "classified_mutation_checkpoint_adoption_failed",
        ),
        (
            Kind::Resumed,
            Step::Adoption,
            RecoveryRequired,
            "supervised_checkpoint_adoption_failed",
        ),
        (
            Kind::Supervised,
            Step::Rules,
            Failed,
            "supervised_rule_plan_stale",
        ),
        (
            Kind::Supervised,
            Step::Consumption,
            RecoveryRequired,
            "supervised_checkpoint_consumption_failed",
        ),
        (
            Kind::Subscription,
            Step::Consumption,
            RecoveryRequired,
            "subscription_checkpoint_consumption_failed",
        ),
    ] {
        for error in REFUSALS {
            let attempt = attempt(kind, step, error).await;
            let case = format!("{kind:?}, {step:?}, {}", error());
            assert!(attempt.outcome.is_ok(), "{case}");
            assert_eq!(attempt.run.final_states(), vec![state], "{case}");
            assert_eq!(attempt.run.final_codes()[0].0, code, "{case}");
        }
    }
}
