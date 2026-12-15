//! A run whose worker stopped is continued by another worker, with the real
//! services and on every backend. A change is applied at most once.

use super::*;
use crate::{
    AiAgentCheckpointWriter, AiAgentSupervisedCheckpointControl, AiApprovalWaitPolicyContext,
    AiApprovalWaitPolicyDecision, AiApprovalWaitReconciliationPolicy, AiSupervisedAgentCoordinator,
    AiSupervisedAgentCoordinatorLimits, AiSupervisedAgentRunOutcome, AiSupervisedAgentTurnPlan,
    AiSupervisedAgentTurnPlanner, OrmAiApprovalWaitReconciliationService,
    OrmAiProviderOutputService,
};
use native_approval_tests::{NativeRecovery, native_approval_lifecycle};

/// The run retries that the fixture's run service allows.
const MAXIMUM_RUN_RETRIES: i64 = 2;

async fn run_record(fixture: &Fixture) -> AiRunRecord {
    AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
        .await
        .unwrap()
        .unwrap()
}

async fn approval_record(fixture: &Fixture, id: Uuid) -> AiApprovalRecord {
    AiApprovalRecord::find_by_id(&fixture.database, &id)
        .await
        .unwrap()
        .unwrap()
}

async fn call_record(fixture: &Fixture, id: Uuid) -> AiToolCallRecord {
    AiToolCallRecord::find_by_id(&fixture.database, &id)
        .await
        .unwrap()
        .unwrap()
}

/// Lets the lease of the fixture's run run out and recovers it.
async fn lapse(fixture: &Fixture) -> crate::AiRunRecoveryReport {
    AiRunRecord::update_by_id(
        &fixture.database,
        &fixture.lease.run_id().0,
        UpdateAiRunRecordInput {
            lease_expires_at: Some(Some(0)),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
    let report = fixture.run_service.recover_expired_leases().await.unwrap();
    assert_eq!(report.skipped, 0, "{report:?}");
    assert_eq!(report.quarantined, 0, "{report:?}");
    report
}

/// Replaces the run of the fixture with a started run in a new session.
async fn start_another_run(fixture: &mut Fixture) {
    claim_another_run(fixture).await;
    fixture.lease = fixture.run_service.start(&fixture.lease).await.unwrap();
}

/// Replaces the run of the fixture with a claimed run in a new session, which
/// a coordinator starts itself.
async fn claim_another_run(fixture: &mut Fixture) {
    let session_id = AiSessionId::new();
    let run_id = AiRunId::new();
    let message_id = Uuid::new_v4();
    let now = OffsetDateTime::now_utc().unix_timestamp();
    AiSessionRecord::insert(
        &fixture.database,
        CreateAiSessionRecordInput {
            execution_selection: None,
            id: session_id.0,
            owner_principal_kind: "user".to_owned(),
            owner_subject: fixture.principal.subject().to_owned(),
            tenant_id: fixture.scope.tenant_id.clone(),
            scope_kind: fixture.scope.kind.clone(),
            scope_id: fixture.scope.id.clone(),
            title: "Takeover test".to_owned(),
            title_revision: 0,
            title_source: "default".to_owned(),
            state: "active".to_owned(),
            stream_head: 0,
            message_head: 1,
            last_activity_at: now,
            archived_at: None,
            deleted_at: None,
        },
    )
    .await
    .unwrap();
    AiMessageRecord::insert(
        &fixture.database,
        CreateAiMessageRecordInput {
            id: message_id,
            session_id: session_id.0,
            sequence: 1,
            message_role: "user".to_owned(),
            author_principal_kind: Some("user".to_owned()),
            author_subject: Some(fixture.principal.subject().to_owned()),
            client_message_id: Some(Uuid::new_v4()),
            content_hash: Some("c".repeat(64)),
            run_id: Some(run_id.0),
            provider_kind: None,
            provider_model: None,
            protected_preview: None,
            block_count: 1,
            completion_state: "complete".to_owned(),
            finalized_at: Some(now),
            content_purged_at: None,
        },
    )
    .await
    .unwrap();
    AiRunRecord::insert(
        &fixture.database,
        CreateAiRunRecordInput {
            effect_free_generation: None,
            assistant_output_generation: None,
            recovery_epoch_id: None,
            execution_selection: None,
            id: run_id.0,
            session_id: session_id.0,
            input_message_id: message_id,
            principal_reference: serde_json::to_value(fixture.principal.reference()).unwrap(),
            state: AiRunState::Queued.as_str().to_owned(),
            attempt_id: None,
            lease_owner: None,
            lease_generation: 0,
            lease_expires_at: None,
            lease_heartbeat_at: None,
            retry_count: 0,
            next_attempt_at: Some(now),
            error_code: None,
            latest_checkpoint_id: None,
            cancellation_request_id: None,
            cancellation_requested_at: None,
            recovery_examined_at: 0,
        },
    )
    .await
    .unwrap();
    let lease = fixture
        .run_service
        .claim_next("first-worker")
        .await
        .unwrap()
        .expect("the new run should be eligible");
    assert_eq!(lease.run_id(), run_id);
    fixture.lease = lease;
}

/// The one result of two workers that ask for the same work at once.
fn only_one<T>(first: Result<Option<T>, AiError>, second: Result<Option<T>, AiError>) -> T {
    match (first.unwrap(), second.unwrap()) {
        (Some(claim), None) | (None, Some(claim)) => claim,
        (None, None) => panic!("no worker got the work"),
        (Some(_), Some(_)) => panic!("two workers got the same work"),
    }
}

fn executions(fixture: &Fixture) -> usize {
    fixture.completed_executions.load(Ordering::SeqCst)
}

// --- Automatic changes ---

/// Where the first attempt stops, around the checkpoint of its change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    BeforeSave,
    AfterSave,
    BeforeAdoption,
    AfterAdoption,
    BeforeConsumption,
    AfterConsumption,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    /// The process ends.
    Killed,
    /// The database does not answer.
    Outage,
}

/// The real checkpoint service, which fails once at one step.
struct StoppingCheckpoints {
    inner: Arc<OrmAiCoordinatorCheckpointService>,
    fault: Option<(Step, Fault)>,
    killed: tokio::sync::Notify,
}

impl StoppingCheckpoints {
    async fn reach(&self, step: Step) -> Result<(), AiError> {
        match self.fault {
            Some((at, Fault::Killed)) if at == step => {
                self.killed.notify_one();
                std::future::pending().await
            }
            Some((at, Fault::Outage)) if at == step => Err(AiError::PersistenceFailed),
            _ => Ok(()),
        }
    }
}

#[async_trait]
impl AiAgentCheckpointWriter for StoppingCheckpoints {
    async fn persist_provider_turn(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        scope: &AiScope,
        correlation_id: &str,
        route: &AiToolResultEgressRoute,
        rules: &AiResolvedRuleSet,
        rule_usage: AiRuleRunUsage,
        provider_turns: u32,
        total_tool_calls: u32,
    ) -> Result<AiRunLease, AiError> {
        self.inner
            .persist_provider_turn(
                lease,
                result,
                scope,
                correlation_id,
                route,
                rules,
                rule_usage,
                provider_turns,
                total_tool_calls,
            )
            .await
    }

    async fn persist_tool_batch(
        &self,
        _: &AiRunLease,
        _: &AiProviderCallResult,
        _: &[crate::AiPersistedApplicationToolCall],
        _: &crate::AiAgentContinuation,
        _: &AiScope,
        _: &str,
        _: &AiToolResultEgressRoute,
        _: &AiResolvedRuleSet,
        _: AiRuleRunUsage,
        _: u32,
        _: u32,
    ) -> Result<AiRunLease, AiError> {
        panic!("these runs read nothing")
    }

    async fn persist_automatic_mutation_batch(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        completed_tool: &crate::AiPersistedApplicationToolCall,
        continuation: &crate::AiAgentContinuation,
        scope: &AiScope,
        correlation_id: &str,
        route: &AiToolResultEgressRoute,
        rules: &AiResolvedRuleSet,
        rule_usage: AiRuleRunUsage,
        provider_turns: u32,
        total_tool_calls: u32,
    ) -> Result<AiRunLease, AiError> {
        self.reach(Step::BeforeSave).await?;
        let saved = self
            .inner
            .persist_automatic_mutation_batch(
                lease,
                result,
                completed_tool,
                continuation,
                scope,
                correlation_id,
                route,
                rules,
                rule_usage,
                provider_turns,
                total_tool_calls,
            )
            .await?;
        self.reach(Step::AfterSave).await?;
        Ok(saved)
    }
}

#[async_trait]
impl AiAgentSupervisedCheckpointControl for StoppingCheckpoints {
    async fn admit_subscription_results(
        &self,
        _: &AiRunLease,
    ) -> Result<Vec<crate::AiWithheldSubscriptionResult>, AiError> {
        Ok(Vec::new())
    }

    async fn subscription_adoption_egress_denied_closed(
        &self,
        _: &AiRunLease,
    ) -> Result<bool, AiError> {
        Ok(false)
    }

    async fn adopt_classified(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<crate::AiAdoptedClassifiedMutationBatch>, AiError> {
        self.inner.adopt_classified(lease).await
    }

    async fn adopt(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<crate::AiAdoptedSupervisedToolBatch>, AiError> {
        self.inner.adopt(lease).await
    }

    async fn consume(
        &self,
        lease: &AiRunLease,
        adopted: &crate::AiAdoptedSupervisedToolBatch,
    ) -> Result<AiRunLease, AiError> {
        self.inner.consume(lease, adopted).await
    }

    async fn adopt_automatic(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<crate::AiAdoptedAutomaticMutationBatch>, AiError> {
        self.reach(Step::BeforeAdoption).await?;
        let adopted = self.inner.adopt_automatic(lease).await?;
        self.reach(Step::AfterAdoption).await?;
        Ok(adopted)
    }

    async fn consume_automatic(
        &self,
        lease: &AiRunLease,
        adopted: &crate::AiAdoptedAutomaticMutationBatch,
    ) -> Result<AiRunLease, AiError> {
        self.reach(Step::BeforeConsumption).await?;
        let consumed = self.inner.consume_automatic(lease, adopted).await?;
        self.reach(Step::AfterConsumption).await?;
        Ok(consumed)
    }
}

/// Offers the automatic change on every turn.
struct AutomaticPlanner {
    base: AiProviderCallPlan,
    runtime: Arc<AiRuntime>,
    targets: AiGeneratedGraphqlTargetPolicySet,
    scope: AiScope,
}

impl AutomaticPlanner {
    fn build(
        &self,
        lease: &AiRunLease,
        turn: u32,
        continuation: Option<crate::AiAgentContinuation>,
    ) -> Result<AiSupervisedAgentTurnPlan, AiError> {
        let mut base = self.base.clone();
        let descriptor = self
            .runtime
            .tool_catalog()
            .descriptor(&AiToolId::parse("records.automatic")?)
            .unwrap();
        let mut policy = AiToolPolicySet::new(ToolMaturity::AutonomousWrite);
        policy.bind(AiToolPolicyBinding {
            tool_id: descriptor.id.clone(),
            fingerprint: descriptor.fingerprint.clone(),
            enabled: true,
        });
        base.request.tools = vec![ModelToolDefinition {
            tool_id: descriptor.id.as_str().to_owned(),
            provider_name: "records_automatic".to_owned(),
            fingerprint: descriptor.fingerprint.clone(),
            description: descriptor.description.clone(),
            parameters: descriptor.argument_schema.clone(),
            strict: true,
            defer_loading: false,
        }];
        base.budget.attempt_id = lease.attempt_id();
        base.budget.lease_generation = lease.lease_generation();
        base.budget.idempotency_key = format!("takeover:{}:{turn}", lease.attempt_id());
        base.transfers[0].estimated_bytes = 16_384;
        let call = if let Some(continuation) = continuation {
            base.request.input.clear();
            AiProviderCallPlan::new_continuation_with_classified_tools(
                base.provider_kind,
                base.request,
                base.budget,
                base.transfers,
                "takeover-test",
                continuation,
                self.runtime.tool_catalog(),
                &policy,
                &self.targets,
            )?
        } else {
            AiProviderCallPlan::new_with_classified_tools(
                base.provider_kind,
                base.request,
                base.budget,
                base.transfers,
                "takeover-test",
                self.runtime.tool_catalog(),
                &policy,
                &self.targets,
            )?
        };
        AiSupervisedAgentTurnPlan::new(
            call,
            automatic_mutation_route(),
            native_test_rules(self.scope.clone()),
            false,
        )
    }
}

#[async_trait]
impl AiSupervisedAgentTurnPlanner for AutomaticPlanner {
    async fn initial_plan(&self, lease: &AiRunLease) -> Result<AiSupervisedAgentTurnPlan, AiError> {
        self.build(lease, 0, None)
    }

    async fn continuation_plan(
        &self,
        lease: &AiRunLease,
        provider_turns: u32,
        continuation: crate::AiAgentContinuation,
    ) -> Result<AiSupervisedAgentTurnPlan, AiError> {
        self.build(lease, provider_turns, Some(continuation))
    }
}

fn checkpoints(
    fixture: &Fixture,
    run_service: OrmAiRunService,
    rules: Arc<dyn AiAgentRuleResolver>,
) -> Arc<OrmAiCoordinatorCheckpointService> {
    Arc::new(OrmAiCoordinatorCheckpointService::new(
        run_service,
        Arc::new(Resolver(fixture.principal.clone())),
        Arc::new(AllowAccess),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
        rules,
        Arc::new(SystemClock),
        AiCoordinatorCheckpointLimits::new(256 * 1024, Duration::minutes(5)).unwrap(),
    ))
}

/// A worker for the fixture's run whose checkpoint service may fail.
fn automatic_worker(
    fixture: &Fixture,
    fault: Option<(Step, Fault)>,
) -> (AiSupervisedAgentCoordinator, Arc<StoppingCheckpoints>) {
    let inner = checkpoints(
        fixture,
        fixture.run_service.clone(),
        Arc::new(NativeTestRuleResolver),
    );
    let stopping = Arc::new(StoppingCheckpoints {
        inner: inner.clone(),
        fault,
        killed: tokio::sync::Notify::new(),
    });
    let consequential = Arc::new(consequential_test_service(fixture).0);
    let coordinator = AiSupervisedAgentCoordinator::new(
        Arc::new(fixture.run_service.clone()),
        Arc::new(AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024).unwrap(),
        )),
        Arc::new(OrmAiProviderOutputService::new(
            fixture.run_service.clone(),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(SystemClock),
            Default::default(),
        )),
        stopping.clone(),
        stopping.clone(),
        consequential.clone(),
        Arc::new(automatic_mutation_service(fixture, fixture.audit.clone())),
        Arc::new(OrmAiSupervisedResumeService::new(
            fixture.run_service.clone(),
            inner,
            consequential,
        )),
        Arc::new(NativeTestRuleResolver),
        Arc::new(AutomaticPlanner {
            base: plan(fixture),
            runtime: fixture.runtime.clone(),
            targets: fixture.generated_target_policy.clone(),
            scope: fixture.scope.clone(),
        }),
        Arc::new(SystemClock),
        AiSupervisedAgentCoordinatorLimits::new(
            crate::AiAgentLoopLimits::new(4, 4).unwrap(),
            Duration::seconds(30),
            Duration::minutes(5),
            false,
        )
        .unwrap(),
    );
    (coordinator, stopping)
}

fn automatic_turn(index: usize) -> Vec<ProviderEvent> {
    let call_id = format!("takeover-call-{index}");
    let response = Some(format!("takeover-change-{index}"));
    vec![
        ProviderEvent::ResponseStarted {
            response_id: response.clone(),
        },
        ProviderEvent::ToolCallStarted {
            call_id: call_id.clone(),
            tool_id: "records.automatic".to_owned(),
        },
        ProviderEvent::ToolCallCompleted {
            call_id,
            arguments: json!({"recordId": "ordinary"}),
        },
        ProviderEvent::Usage {
            input_tokens: 20,
            output_tokens: 8,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: response,
        },
    ]
}

fn final_turn(index: usize) -> Vec<ProviderEvent> {
    let response = Some(format!("takeover-answer-{index}"));
    vec![
        ProviderEvent::ResponseStarted {
            response_id: response.clone(),
        },
        ProviderEvent::TextDelta {
            text: "The record was changed.".to_owned(),
        },
        ProviderEvent::Usage {
            input_tokens: 20,
            output_tokens: 8,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: response,
        },
    ]
}

/// How a run ends whose first attempt stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    /// Within the first attempt.
    Completed,
    /// Another attempt answers with the stored result.
    TakenOver,
    /// Nothing proves what to continue with, so a person decides.
    RecoveryRequired(&'static str),
}

/// #1591: the run continues after its automatic change with the result that was
/// stored, whatever stops the worker, and the change is never applied again.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_an_automatic_change_is_applied_once_wherever_its_worker_stops() {
    use End::{Completed, RecoveryRequired, TakenOver};
    use Fault::{Killed, Outage};
    const LAPSED: &str = "lease_expired_after_start";
    let cases = [
        (None, Completed),
        (
            Some((Step::BeforeSave, Outage)),
            RecoveryRequired("automatic_mutation_checkpoint_uncertain"),
        ),
        (Some((Step::BeforeSave, Killed)), RecoveryRequired(LAPSED)),
        (Some((Step::AfterSave, Outage)), TakenOver),
        (Some((Step::AfterSave, Killed)), TakenOver),
        (Some((Step::BeforeAdoption, Outage)), TakenOver),
        (Some((Step::AfterAdoption, Killed)), TakenOver),
        (Some((Step::BeforeConsumption, Outage)), TakenOver),
        // The result is out of the run's hands from here.
        (
            Some((Step::AfterConsumption, Outage)),
            RecoveryRequired(LAPSED),
        ),
        (
            Some((Step::AfterConsumption, Killed)),
            RecoveryRequired(LAPSED),
        ),
    ];
    let batches = cases.iter().enumerate().flat_map(|(index, (_, end))| {
        let mut turns = vec![automatic_turn(index)];
        if !matches!(end, RecoveryRequired(_)) {
            turns.push(final_turn(index));
        }
        turns
    });
    let mut fixture = fixture_with_optional_provider_and_automatic_static(
        MockProvider::new(Vec::new()).with_event_batches(batches.collect::<Vec<_>>()),
        Arc::new(AllowAccess),
        true,
        None,
        true,
    )
    .await;
    // The run that the fixture brings has no message.
    fixture
        .run_service
        .finish(
            &fixture.lease,
            AiRunCompletion::new(AiRunState::Completed, "unused", None, None).unwrap(),
        )
        .await
        .unwrap();
    for (index, (fault, end)) in cases.into_iter().enumerate() {
        let case = format!("{fault:?}");
        let before = (executions(&fixture), fixture.mock.request_count());
        claim_another_run(&mut fixture).await;
        let (worker, stopping) = automatic_worker(&fixture, fault);
        let first = tokio::select! {
            outcome = Box::pin(worker.execute_claimed(&fixture.lease)) => Some(outcome),
            () = stopping.killed.notified() => None,
        };
        assert_eq!(
            first.is_none(),
            matches!(fault, Some((_, Killed))),
            "{case}: {first:?}"
        );
        assert_eq!(executions(&fixture), before.0 + 1, "{case}: {first:?}");
        // What the first worker still holds.
        let stopped = run_record(&fixture).await;
        assert_eq!(stopped.effect_free_generation, Some(0), "{case}");
        match end {
            Completed => assert!(
                matches!(
                    first,
                    Some(Ok(AiSupervisedAgentRunOutcome::Completed {
                        provider_turns: 2,
                        total_tool_calls: 1,
                        ..
                    }))
                ),
                "{case}: {first:?}"
            ),
            TakenOver => {
                let old = crate::orm_runs::lease_from_record(&stopped).unwrap();
                let held = stopping
                    .inner
                    .adopt_automatic_mutation_batch(&old)
                    .await
                    .unwrap()
                    .unwrap();
                let report = lapse(&fixture).await;
                assert_eq!(report.checkpoint_requeued, 1, "{case}: {report:?}");
                let (first, second) = tokio::join!(
                    fixture.run_service.claim_next("second-worker"),
                    fixture.run_service.claim_next("third-worker"),
                );
                let claim = only_one(first, second);
                assert_eq!(claim.run_id(), old.run_id(), "{case}");
                assert_eq!(claim.lease_generation(), old.lease_generation() + 1);
                assert!(
                    stopping
                        .inner
                        .consume_automatic_mutation_before_provider(&old, &held)
                        .await
                        .is_err(),
                    "{case}: the first worker lost the result"
                );
                let claim = if fault == Some((Step::AfterSave, Killed)) {
                    // A worker that cannot read one of the rows leaves the
                    // result where it is, and stops too.
                    let started = fixture.run_service.start(&claim).await.unwrap();
                    let read = adopt_with_each_row_hidden(
                        &fixture,
                        started.run_id().0,
                        async |run_service| {
                            checkpoints(&fixture, run_service, Arc::new(NativeTestRuleResolver))
                                .adopt_classified(&started)
                                .await
                                .map(|adopted| assert!(adopted.is_some()))
                        },
                    )
                    .await;
                    assert!(read.contains("AiRunCheckpointRecord"), "{read:?}");
                    assert!(read.contains("AiToolCallRecord"), "{read:?}");
                    let report = lapse(&fixture).await;
                    assert_eq!(report.checkpoint_requeued, 1, "{case}: {report:?}");
                    fixture
                        .run_service
                        .claim_next("fourth-worker")
                        .await
                        .unwrap()
                        .unwrap()
                } else {
                    claim
                };
                let (worker, _) = automatic_worker(&fixture, None);
                let outcome = Box::pin(worker.execute_claimed(&claim)).await;
                assert!(
                    matches!(
                        outcome,
                        Ok(AiSupervisedAgentRunOutcome::Completed {
                            provider_turns: 2,
                            total_tool_calls: 1,
                            ..
                        })
                    ),
                    "{case}: {outcome:?}"
                );
            }
            RecoveryRequired(code) => {
                if code == LAPSED {
                    let report = lapse(&fixture).await;
                    assert_eq!(report.recovery_required, 1, "{case}: {report:?}");
                }
                let run = run_record(&fixture).await;
                assert_eq!(run.state, "recovery_required", "{case}");
                assert_eq!(run.error_code.as_deref(), Some(code), "{case}");
            }
        }
        if !matches!(end, RecoveryRequired(_)) {
            let run = run_record(&fixture).await;
            assert_eq!(run.state, "completed", "{case}");
            assert_eq!(run.effect_free_generation, Some(0), "{case}");
        }
        assert!(
            fixture
                .run_service
                .claim_next("late-worker")
                .await
                .unwrap()
                .is_none(),
            "{case}"
        );
        assert_eq!(executions(&fixture), before.0 + 1, "{case}: applied once");
        assert_eq!(
            fixture.mock.request_count(),
            before.1
                + if matches!(end, RecoveryRequired(_)) {
                    1
                } else {
                    2
                },
            "{case}, {index}: no turn is asked twice"
        );
    }
}

// --- Approved changes ---

/// Lets an unused approval claim lapse and gives the approval to another
/// worker. The former worker can do nothing with it, before and after.
pub(super) async fn take_over_lapsed_claim(
    fixture: &Fixture,
    claim: crate::AiApprovedRunClaim,
) -> crate::AiApprovedRunClaim {
    let claimed = run_record(fixture).await;
    let applied = executions(fixture);
    let consequential = Arc::new(consequential_test_service(fixture).0);
    let former = consequential.execute_approved(
        claim.lease(),
        claim.approval_id(),
        claim.tool_call_id(),
        automatic_mutation_route(),
    );
    assert_eq!(claimed.state, "waiting_tool");
    // Only a run that started no change so far says so after the claim too.
    let effect_free = claimed.effect_free_generation == Some(claimed.lease_generation);
    assert!(effect_free || claimed.effect_free_generation == Some(0));

    let report = lapse(fixture).await;
    assert_eq!(report.requeued, 1, "{report:?}");
    let waiting = run_record(fixture).await;
    assert_eq!(waiting.state, "waiting_approval");
    assert_eq!(waiting.retry_count, claimed.retry_count + 1);
    assert_eq!(waiting.lease_generation, claimed.lease_generation);
    assert_eq!(
        waiting.effect_free_generation,
        claimed.effect_free_generation
    );
    let approval = approval_record(fixture, claim.approval_id().0).await;
    assert_eq!(approval.state, "approved");
    assert_eq!(approval.consumed_uses, 0);
    assert!(
        fixture
            .run_service
            .claim_next("wrong-queue")
            .await
            .unwrap()
            .is_none(),
        "the run waits for its approval, not for an ordinary worker"
    );
    assert!(
        fixture.run_service.heartbeat(claim.lease()).await.is_err(),
        "the claim is gone"
    );
    let report = fixture.run_service.recover_expired_leases().await.unwrap();
    assert_eq!(report, crate::AiRunRecoveryReport::default());

    let (first, second) = tokio::join!(
        fixture.run_service.claim_next_approved("second-worker"),
        fixture.run_service.claim_next_approved("third-worker"),
    );
    let next = only_one(first, second);
    assert_eq!(next.approval_id(), claim.approval_id());
    assert_eq!(next.tool_call_id(), claim.tool_call_id());
    assert!(former.await.is_err(), "the former worker lost the approval");
    assert_eq!(executions(fixture), applied);
    let run = run_record(fixture).await;
    let call = call_record(fixture, claim.tool_call_id().0).await;
    assert_eq!(call.state, "waiting_approval");
    assert_eq!(call.lease_generation, run.lease_generation);
    assert_eq!(
        run.effect_free_generation,
        Some(if effect_free { run.lease_generation } else { 0 })
    );
    next
}

struct StagedApproval {
    resume: OrmAiSupervisedResumeService,
    approvals: OrmAiApprovalService,
    approval_id: Uuid,
    tool_call_id: Uuid,
}

/// Runs the first turn of the fixture's run up to its approved wait.
async fn stage_approved_wait(fixture: &Fixture) -> StagedApproval {
    let result = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024).unwrap(),
    )
    .execute(&fixture.lease, supervised_tool_plan(fixture))
    .await
    .unwrap();
    let checkpoints = checkpoints(
        fixture,
        fixture.run_service.clone(),
        Arc::new(TestRuleResolver::default()),
    );
    let mut guard =
        crate::AiAgentLoopGuard::new(&fixture.lease, crate::AiAgentLoopLimits::new(4, 4).unwrap());
    guard.observe_provider_turn(&result).unwrap();
    let (rules, usage) = test_rule_checkpoint(&fixture.scope, &[&result], 0);
    let checkpointed = checkpoints
        .persist_provider_turn(
            &fixture.lease,
            &result,
            &fixture.scope,
            "takeover-test",
            &automatic_mutation_route(),
            &rules,
            usage,
            guard.provider_turns(),
            guard.total_tool_calls(),
        )
        .await
        .unwrap();
    let (consequential, approvals) = consequential_test_service(fixture);
    let requested = consequential
        .request_approval(
            &checkpointed,
            &result,
            AiApplicationToolCallContext::new(
                0,
                0,
                fixture.scope.clone(),
                "takeover-test",
                result.budget_reservation_id().0.to_string(),
            )
            .unwrap(),
            OffsetDateTime::now_utc() + Duration::minutes(5),
            false,
        )
        .await
        .unwrap();
    let approval_id = requested.approval_id().0;
    let pending = approval_record(fixture, approval_id).await;
    approvals
        .decide_approval(
            &fixture.principal,
            DecideAiApprovalInput {
                id: approval_id,
                decision: AiApprovalDecision::Approve,
                expected_version: pending.row_version,
            },
        )
        .await
        .unwrap();
    StagedApproval {
        resume: OrmAiSupervisedResumeService::new(
            fixture.run_service.clone(),
            checkpoints,
            Arc::new(consequential),
        ),
        approvals,
        approval_id,
        tool_call_id: requested.tool_call_id().0,
    }
}

async fn claim_approved(fixture: &Fixture, worker: &str) -> crate::AiApprovedRunClaim {
    fixture
        .run_service
        .claim_next_approved(worker)
        .await
        .unwrap()
        .expect("the approved wait should be claimable")
}

fn approved_turn(index: usize) -> Vec<ProviderEvent> {
    let mut events = automatic_turn(index);
    for event in &mut events {
        if let ProviderEvent::ToolCallStarted { tool_id, .. } = event {
            *tool_id = "records.update".to_owned();
        }
    }
    events
}

struct KeepWaiting;

#[async_trait]
impl AiApprovalWaitReconciliationPolicy for KeepWaiting {
    async fn evaluate_wait(
        &self,
        _: &AuthPrincipal,
        _: &AiApprovalWaitPolicyContext,
    ) -> Result<AiApprovalWaitPolicyDecision, AiError> {
        AiApprovalWaitPolicyDecision::continue_waiting("takeover-v1")
    }
}

/// #1592: an approval that a worker claimed and did not use is given to another
/// worker, and is used once. It is checked again at each use, it can be revoked
/// once it is given back, and it is not offered forever.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_a_claimed_approval_that_is_not_used_goes_to_another_worker() {
    let mut fixture = fixture_with_event_batches((0..4).map(approved_turn)).await;

    // Used by another worker.
    let staged = stage_approved_wait(&fixture).await;
    let first = claim_approved(&fixture, "first-worker").await;
    // The policy changed meanwhile: the worker may not use the approval now.
    fixture.tool_policy_version.store(2, Ordering::SeqCst);
    assert!(staged.resume.execute_claimed(&first).await.is_err());
    let unused = approval_record(&fixture, staged.approval_id).await;
    assert_eq!(unused.state, "resume_claimed");
    assert_eq!(unused.consumed_uses, 0);
    let next = take_over_lapsed_claim(&fixture, first.clone()).await;
    assert!(
        staged.resume.execute_claimed(&next).await.is_err(),
        "the policy is checked for the new claim too"
    );
    fixture.tool_policy_version.store(1, Ordering::SeqCst);
    assert!(staged.resume.execute_claimed(&first).await.is_err());
    assert_eq!(executions(&fixture), 0);
    let outcome = staged.resume.execute_claimed(&next).await.unwrap();
    assert!(outcome.checkpointed().is_some());
    assert_eq!(executions(&fixture), 1);
    let used = approval_record(&fixture, staged.approval_id).await;
    assert_eq!(used.state, "consumed");
    assert_eq!(used.consumed_uses, 1);
    assert_eq!(
        run_record(&fixture).await.effect_free_generation,
        Some(0),
        "a change was started"
    );
    for claim in [&first, &next] {
        assert!(staged.resume.execute_claimed(claim).await.is_err());
    }
    // The approval is used now, so this attempt is continued from its result.
    let report = lapse(&fixture).await;
    assert_eq!(report.checkpoint_requeued, 1, "{report:?}");
    assert!(
        fixture
            .run_service
            .claim_next_approved("late-worker")
            .await
            .unwrap()
            .is_none()
    );
    let adopter = fixture
        .run_service
        .claim_next("adopting-worker")
        .await
        .unwrap()
        .unwrap();
    let adopter = fixture.run_service.start(&adopter).await.unwrap();
    fixture
        .run_service
        .finish(
            &adopter,
            AiRunCompletion::new(AiRunState::Completed, "done", None, None).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(executions(&fixture), 1);

    // Never used.
    start_another_run(&mut fixture).await;
    let staged = stage_approved_wait(&fixture).await;
    for retries in 1..=MAXIMUM_RUN_RETRIES {
        claim_approved(&fixture, "unlucky-worker").await;
        assert_eq!(lapse(&fixture).await.requeued, 1);
        assert_eq!(run_record(&fixture).await.retry_count, retries);
    }
    let last = claim_approved(&fixture, "unlucky-worker").await;
    let report = lapse(&fixture).await;
    assert_eq!((report.requeued, report.failed), (0, 1), "{report:?}");
    let run = run_record(&fixture).await;
    assert_eq!(run.state, "failed");
    assert_eq!(
        run.error_code.as_deref(),
        Some("approval_claim_retry_exhausted")
    );
    let closed = approval_record(&fixture, staged.approval_id).await;
    assert_eq!(closed.state, "expired");
    assert_eq!(closed.consumed_uses, 0);
    assert!(
        call_record(&fixture, staged.tool_call_id)
            .await
            .completed_at
            .is_some()
    );
    assert!(staged.resume.execute_claimed(&last).await.is_err());
    let told = AiSessionEventRecord::query(fixture.database.pool())
        .limit(100)
        .fetch_all()
        .await
        .unwrap()
        .into_iter()
        .filter(|event| event.run_id == Some(run.id) && event.event_type == "run_failed")
        .count();
    assert_eq!(told, 1, "the owner learns that the run ended");

    // Revoked, and expired, while a worker held it. A claimed approval cannot
    // be revoked; its owner can do so once the claim is given back.
    for end in ["revoked", "expired"] {
        start_another_run(&mut fixture).await;
        let staged = stage_approved_wait(&fixture).await;
        let claim = claim_approved(&fixture, "slow-worker").await;
        let held = approval_record(&fixture, staged.approval_id).await;
        let revoke = |approval: AiApprovalRecord| {
            staged.approvals.revoke_approval(
                &fixture.principal,
                crate::RevokeAiApprovalInput {
                    id: approval.id,
                    expected_version: approval.row_version,
                },
            )
        };
        if end == "revoked" {
            assert!(revoke(held).await.is_err(), "the approval is claimed");
        } else {
            AiApprovalRecord::update_by_id(
                &fixture.database,
                &held.id,
                UpdateAiApprovalRecordInput {
                    expires_at: Some(OffsetDateTime::now_utc().unix_timestamp() - 1),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert!(staged.resume.execute_claimed(&claim).await.is_err());
        }
        let report = lapse(&fixture).await;
        assert_eq!(report.requeued, 1, "{end}: {report:?}");
        assert_eq!(
            run_record(&fixture).await.retry_count,
            i64::from(end == "revoked"),
            "{end}: an expired approval costs no retry"
        );
        if end == "revoked" {
            let returned = approval_record(&fixture, staged.approval_id).await;
            assert_eq!(returned.state, "approved");
            revoke(returned).await.unwrap();
        }
        assert!(
            fixture
                .run_service
                .claim_next_approved("late-worker")
                .await
                .unwrap()
                .is_none(),
            "{end}"
        );
        OrmAiApprovalWaitReconciliationService::new(
            fixture.database.clone(),
            fixture.run_service.clone(),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(KeepWaiting),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(SystemClock),
        )
        .reconcile_waits("wait-reconciler")
        .await
        .unwrap();
        let run = run_record(&fixture).await;
        assert_eq!(run.state, "cancelled", "{end}");
        let approval = approval_record(&fixture, staged.approval_id).await;
        assert_eq!(approval.state, end);
        assert_eq!(approval.consumed_uses, 0, "{end}");
        assert!(staged.resume.execute_claimed(&claim).await.is_err());
    }
    assert_eq!(executions(&fixture), 1, "only the first change was applied");
}

/// The same for a turn whose provider session is parked. Its wait holds no
/// lease, so each claim is a new attempt of the run.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_a_parked_approval_that_is_not_used_goes_to_another_worker() {
    for earlier_automatic in [false, true] {
        native_approval_lifecycle(false, earlier_automatic, NativeRecovery::LapsedClaim).await;
    }
}
