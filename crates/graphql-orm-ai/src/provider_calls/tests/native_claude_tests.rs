//! A retained Claude Code session parks for one native approval, then resumes,
//! or closes, without repeating a tool effect.

use super::native_approval_tests::KeepWaiting;
use super::native_coordinator_tests::{MixedPlanner, NativeCoordinator, native_coordinator};
use super::*;
use crate::providers::claude_retained_support::{Behaviour, Factory, Storage, storage};
use crate::{
    AiClaudeCodeProvider, AiSupervisedAgentRunOutcome, OrmAiApprovalWaitReconciliationService,
    RevokeAiApprovalInput,
};

/// Resolves the owner until its access is withdrawn.
struct Withdrawable {
    owner: AuthPrincipal,
    withdrawn: AtomicBool,
}

#[async_trait]
impl CurrentPrincipalResolver for Withdrawable {
    async fn resolve(
        &self,
        reference: &agql_auth::PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        if self.withdrawn.load(Ordering::SeqCst) {
            return Err(agql_auth::AuthError::Forbidden);
        }
        Resolver(self.owner.clone()).resolve(reference).await
    }
}

struct Parked {
    fixture: Arc<Fixture>,
    storage: Storage,
    factory: Arc<Factory>,
    resolver: Arc<Withdrawable>,
    native: NativeCoordinator,
    approval: AiApprovalRecord,
}

fn static_tools(fixture: &Fixture) -> Vec<ModelToolDefinition> {
    ["records.read", "records.automatic"]
        .into_iter()
        .map(|id| {
            let descriptor = fixture
                .runtime
                .tool_catalog()
                .descriptor(&AiToolId::parse(id).unwrap())
                .unwrap();
            ModelToolDefinition {
                tool_id: id.to_owned(),
                provider_name: id.replace('.', "_"),
                fingerprint: descriptor.fingerprint.clone(),
                description: descriptor.description.clone(),
                parameters: descriptor.argument_schema.clone(),
                strict: true,
                defer_loading: false,
            }
        })
        .collect()
}

async fn claude_fixture(provider: Option<Arc<dyn crate::AiProvider>>) -> Fixture {
    fixture_with_optional_provider_and_automatic_static_with_start(
        MockProvider::new(Vec::new()),
        Arc::new(AllowAccess),
        None,
        provider,
        true,
        false,
    )
    .await
}

fn planner(
    fixture: &Arc<Fixture>,
    registration: &crate::AiClaudeCodeRegistration,
) -> Arc<MixedPlanner> {
    Arc::new(MixedPlanner {
        fixture: fixture.clone(),
        broker: false,
        brokered_mutations: false,
        descriptor: AiProviderSessionDescriptor::new(
            ProviderKind::LocalHarness,
            registration.provider_profile_id(),
            registration.model(),
            registration.session_fingerprint(),
            registration.protocol_version(),
            "b".repeat(64),
        )
        .unwrap(),
    })
}

/// Runs the first turn: one effect, one call that needs review, one more
/// mutation while the review is pending, and one read.
async fn park() -> Parked {
    let tools = static_tools(&Box::pin(claude_fixture(None)).await);
    let storage = storage();
    let registration = Arc::new(storage.registration_for("mock-profile", tools));
    let call = |tool: &str, record: &str| (tool.to_owned(), json!({"recordId": record}));
    let factory = Factory::new(Behaviour {
        calls: vec![
            call("records_automatic", "ordinary"),
            call("records_automatic", "review"),
            call("records_automatic", "later"),
            call("records_read", "after-pending"),
        ],
        ..Behaviour::default()
    });
    let provider = Arc::new(
        AiClaudeCodeProvider::new(
            registration.clone(),
            factory.clone(),
            2,
            std::time::Duration::from_secs(5),
        )
        .unwrap(),
    );
    let fixture = Arc::new(Box::pin(claude_fixture(Some(provider))).await);
    super::parked_supervised_resume_tests::insert_input_message(&fixture).await;
    let planner = planner(&fixture, &registration);
    let resolver = Arc::new(Withdrawable {
        owner: fixture.principal.clone(),
        withdrawn: AtomicBool::new(false),
    });
    let native = native_coordinator(
        &fixture,
        resolver.clone(),
        Arc::new(DatabaseManagedContentProtector),
        planner,
    );
    let waiting = Box::pin(native.coordinator.execute_claimed(&fixture.lease))
        .await
        .unwrap();
    let AiSupervisedAgentRunOutcome::WaitingApproval { approval_id, .. } = waiting else {
        panic!("expected a durable approval wait: {waiting:?}")
    };
    let approval = AiApprovalRecord::find_by_id(&fixture.database, &approval_id.0)
        .await
        .unwrap()
        .unwrap();
    let parked = Parked {
        fixture,
        storage,
        factory,
        resolver,
        native,
        approval,
    };
    // Only the ordinary mutation ran. The reviewed call is pending, the later
    // one was held back, and the process of the parked turn is gone.
    assert_eq!(parked.effects(), 1);
    assert_eq!(parked.binding_state().await, "parked_wait");
    let replies = parked.tool_replies();
    assert_eq!(replies.len(), 4, "{replies:?}");
    assert!(replies[1].contains("ApprovalPending"), "{replies:?}");
    assert!(
        replies[2].contains("ConsequentialCallsPaused"),
        "{replies:?}"
    );
    assert_eq!(
        (parked.factory.launch_count(), parked.factory.killed()),
        (1, 1)
    );
    parked
}

impl Parked {
    fn effects(&self) -> usize {
        self.fixture.completed_executions.load(Ordering::SeqCst)
    }

    /// Text of every reply to a tool call, as Claude Code received it.
    fn tool_replies(&self) -> Vec<String> {
        self.factory
            .written
            .lock()
            .unwrap()
            .iter()
            .filter(|frame| {
                frame["response"]["request_id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("mcp-call-"))
            })
            .map(ToString::to_string)
            .collect()
    }

    fn prompts(&self) -> Vec<String> {
        self.factory
            .written
            .lock()
            .unwrap()
            .iter()
            .filter(|frame| frame["type"] == "user")
            .map(ToString::to_string)
            .collect()
    }

    async fn binding_state(&self) -> String {
        let bindings = crate::orm_provider_session::AiProviderSessionBindingRecord::query(
            self.fixture.database.pool(),
        )
        .fetch_all()
        .await
        .unwrap();
        assert_eq!(bindings.len(), 1);
        bindings[0].state.clone()
    }

    async fn run(&self) -> AiRunRecord {
        AiRunRecord::find_by_id(&self.fixture.database, &self.fixture.lease.run_id().0)
            .await
            .unwrap()
            .unwrap()
    }

    async fn approval(&self) -> AiApprovalRecord {
        AiApprovalRecord::find_by_id(&self.fixture.database, &self.approval.id)
            .await
            .unwrap()
            .unwrap()
    }

    async fn decide(&self, decision: AiApprovalDecision) {
        self.native
            .approvals
            .decide_approval(
                &self.fixture.principal,
                DecideAiApprovalInput {
                    id: self.approval.id,
                    decision,
                    expected_version: self.approval().await.row_version,
                },
            )
            .await
            .unwrap();
    }

    async fn claim(&self, worker: &str) -> Option<crate::AiApprovedRunClaim> {
        self.fixture
            .run_service
            .claim_next_approved(worker)
            .await
            .unwrap()
    }

    /// The wait is closed as `reason`. Nothing was claimed, launched or run.
    async fn assert_closed_without_resuming(&self, reason: &str) {
        assert!(self.claim("refused-worker").await.is_none());
        let report = OrmAiApprovalWaitReconciliationService::new(
            self.fixture.database.clone(),
            self.fixture.run_service.clone(),
            self.resolver.clone(),
            Arc::new(KeepWaiting),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(SystemClock),
        )
        .reconcile_waits("claude-reconciler")
        .await
        .unwrap();
        assert_eq!(
            report.cancelled_denied + report.cancelled_revoked + report.cancelled_expired,
            1,
            "{report:?}"
        );
        self.assert_cancelled(reason).await;
    }

    async fn assert_cancelled(&self, reason: &str) {
        let run = self.run().await;
        assert_eq!(run.state, "cancelled");
        assert_eq!(run.error_code.as_deref(), Some(reason));
        assert!(self.claim("late-worker").await.is_none());
        assert_eq!(self.approval().await.consumed_uses, 0);
        assert_eq!((self.effects(), self.factory.launch_count()), (1, 1));
    }
}

#[tokio::test]
async fn an_approved_call_runs_once_and_resumes_the_same_session() {
    let parked = Box::pin(park()).await;
    parked.decide(AiApprovalDecision::Approve).await;
    let claim = parked.claim("resuming-worker").await.unwrap();
    assert!(parked.claim("second-worker").await.is_none());
    let outcome = Box::pin(parked.native.coordinator.execute_approved_claim(&claim))
        .await
        .unwrap();
    assert!(
        matches!(
            outcome,
            AiSupervisedAgentRunOutcome::Completed {
                provider_turns: 2,
                total_tool_calls: 4,
                ..
            }
        ),
        "{outcome:?}"
    );
    // The approved call is the only new effect.
    assert_eq!(parked.effects(), 2);
    assert_eq!(parked.approval().await.consumed_uses, 1);

    // A second process resumed the first one's session. Its whole prompt is
    // the approved outcome, and no tool call was answered again.
    {
        let launches = parked.factory.launches.lock().unwrap();
        assert_eq!(launches.len(), 2);
        assert!(!launches[0].resumes() && launches[1].resumes());
        assert_eq!(launches[0].session_id(), launches[1].session_id());
    }
    assert_eq!(parked.factory.killed(), 2);
    assert_eq!(parked.tool_replies().len(), 4);
    let prompts = parked.prompts();
    assert_eq!(prompts.len(), 2);
    assert!(!prompts[0].contains("FrameworkApprovedToolOutcome"));
    assert!(prompts[1].contains("FrameworkApprovedToolOutcome"));
    assert!(!prompts[1].contains("hello"));

    // Neither the used claim nor the finished run can repeat it.
    assert!(
        Box::pin(parked.native.coordinator.execute_approved_claim(&claim))
            .await
            .is_err()
    );
    assert!(parked.claim("third-worker").await.is_none());
    assert_eq!((parked.effects(), parked.factory.launch_count()), (2, 2));
    parked.storage.assert_untouched_files();
}

#[tokio::test]
async fn a_denied_call_never_runs_and_never_resumes() {
    let parked = Box::pin(park()).await;
    parked.decide(AiApprovalDecision::Deny).await;
    parked
        .assert_closed_without_resuming("approval_denied")
        .await;
}

#[tokio::test]
async fn a_revoked_approval_never_runs_and_never_resumes() {
    let parked = Box::pin(park()).await;
    parked.decide(AiApprovalDecision::Approve).await;
    parked
        .native
        .approvals
        .revoke_approval(
            &parked.fixture.principal,
            RevokeAiApprovalInput {
                id: parked.approval.id,
                expected_version: parked.approval().await.row_version,
            },
        )
        .await
        .unwrap();
    parked
        .assert_closed_without_resuming("approval_revoked")
        .await;
}

#[tokio::test]
async fn an_expired_approval_never_runs_and_never_resumes() {
    let parked = Box::pin(park()).await;
    AiApprovalRecord::update_by_id(
        &parked.fixture.database,
        &parked.approval.id,
        crate::persistence::UpdateAiApprovalRecordInput {
            expires_at: Some(OffsetDateTime::now_utc().unix_timestamp() - 1),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    parked
        .assert_closed_without_resuming("approval_expired")
        .await;
}

#[tokio::test]
async fn a_cancelled_wait_never_runs_and_never_resumes() {
    let parked = Box::pin(park()).await;
    parked.decide(AiApprovalDecision::Approve).await;
    crate::OrmAiRunCancellationService::new(
        parked.fixture.database.clone(),
        Arc::new(AllowAccess),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
        parked.resolver.clone(),
        Arc::new(SystemClock),
        crate::AiRunCancellationLimits::default(),
        Arc::new(crate::AiRunCancellationHub::default()),
    )
    .request_cancellation(
        &parked.fixture.principal,
        crate::CancelAiRunInput {
            session_id: parked.fixture.lease.session_id().0,
            run_id: parked.fixture.lease.run_id().0,
            client_request_id: Uuid::new_v4(),
        },
    )
    .await
    .unwrap();
    parked.assert_cancelled("owner_cancelled").await;
}

/// The owner is resolved again on resume. An approval given earlier does not
/// carry a session whose owner has since lost access.
#[tokio::test]
async fn an_owner_without_access_cannot_resume_an_approved_call() {
    let parked = Box::pin(park()).await;
    parked.decide(AiApprovalDecision::Approve).await;
    let claim = parked.claim("resuming-worker").await.unwrap();
    parked.resolver.withdrawn.store(true, Ordering::SeqCst);
    let outcome = Box::pin(parked.native.coordinator.execute_approved_claim(&claim)).await;
    assert!(
        !matches!(outcome, Ok(AiSupervisedAgentRunOutcome::Completed { .. })),
        "{outcome:?}"
    );
    assert_eq!((parked.effects(), parked.factory.launch_count()), (1, 1));
    assert_eq!(parked.approval().await.consumed_uses, 0);
    assert_eq!(parked.prompts().len(), 1);
}

/// The approved call has run when the resume is refused, so the run cannot
/// simply start over and its session is not kept: the outcome of the call
/// belongs to exactly this resume.
#[tokio::test]
async fn an_approved_call_whose_resume_is_refused_is_not_repeated() {
    let parked = Box::pin(park()).await;
    parked.decide(AiApprovalDecision::Approve).await;
    let claim = parked.claim("resuming-worker").await.unwrap();
    let session = parked.factory.launches.lock().unwrap()[0]
        .session_id()
        .parse()
        .unwrap();
    let held = parked.storage.hold(session);
    let refused = Box::pin(parked.native.coordinator.execute_approved_claim(&claim)).await;
    assert!(
        !matches!(refused, Ok(AiSupervisedAgentRunOutcome::Completed { .. })),
        "{refused:?}"
    );
    assert_eq!((parked.effects(), parked.factory.launch_count()), (2, 1));
    assert_eq!(parked.approval().await.consumed_uses, 1);
    assert_eq!(parked.binding_state().await, "cleanup_required");
    let run = parked.run().await;

    // Nothing resumes it once the session is free again.
    drop(held);
    assert!(
        Box::pin(parked.native.coordinator.execute_approved_claim(&claim))
            .await
            .is_err()
    );
    assert!(parked.claim("late-worker").await.is_none());
    assert_eq!((parked.effects(), parked.factory.launch_count()), (2, 1));
    assert_eq!(parked.approval().await.consumed_uses, 1);
    assert_eq!(parked.prompts().len(), 1);
    assert_eq!(parked.run().await.state, run.state);
}

/// A supervised run ends when its first turn is refused. The owner's retry of
/// the same message then continues the conversation in the same session.
#[tokio::test]
async fn the_owners_retry_resumes_a_session_that_was_busy() {
    let tools = static_tools(&Box::pin(claude_fixture(None)).await);
    let storage = storage();
    let registration = Arc::new(storage.registration_for("mock-profile", tools));
    let factory = Factory::new(Behaviour::default());
    let provider = Arc::new(
        AiClaudeCodeProvider::new(
            registration.clone(),
            factory.clone(),
            2,
            std::time::Duration::from_secs(5),
        )
        .unwrap(),
    );
    let fixture = Arc::new(Box::pin(claude_fixture(Some(provider))).await);
    super::parked_supervised_resume_tests::insert_input_message(&fixture).await;
    let planner = planner(&fixture, &registration);
    let session = storage.seed();

    // An earlier attempt bound the session and left it at rest.
    let earlier = fixture.run_service.start(&fixture.lease).await.unwrap();
    let sessions = super::retained_refusal_tests::session_service(&fixture);
    sessions
        .bind_for_run(
            &earlier,
            AiProviderSessionBindRequest::new(
                planner.descriptor.clone(),
                AiProviderSessionCursor::new(
                    registration.cursor_kind().unwrap(),
                    session.to_string(),
                )
                .unwrap(),
                "d".repeat(64),
                None,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    super::retained_refusal_tests::put_to_rest(&fixture.database).await;
    fixture
        .run_service
        .schedule_retry(&earlier, Duration::ZERO, "earlier_attempt")
        .await
        .unwrap();
    let lease = fixture
        .run_service
        .claim_next("refused-worker")
        .await
        .unwrap()
        .unwrap();

    let resolver = Arc::new(Resolver(fixture.principal.clone()));
    let native = native_coordinator(
        &fixture,
        resolver.clone(),
        Arc::new(DatabaseManagedContentProtector),
        planner,
    );
    let held = storage.hold(session);
    let refused = Box::pin(native.coordinator.execute_claimed(&lease))
        .await
        .unwrap();
    assert!(
        matches!(refused, AiSupervisedAgentRunOutcome::Failed { .. }),
        "{refused:?}"
    );
    assert_eq!(factory.launch_count(), 0);
    let binding = super::retained_refusal_tests::only_binding(&fixture.database).await;
    assert_eq!(binding.state, "active");
    drop(held);

    let retry = crate::OrmAiRunDispositionService::new(
        fixture.database.clone(),
        Arc::new(AllowAccess),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
        resolver,
        Arc::new(SystemClock),
        crate::AiRunDispositionLimits::default(),
    )
    .retry_run(
        &fixture.principal,
        crate::RetryAiRunInput {
            session_id: lease.session_id().0,
            run_id: lease.run_id().0,
            client_request_id: Uuid::new_v4(),
        },
    )
    .await
    .unwrap();
    let retried = fixture
        .run_service
        .claim_next("retrying-worker")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(Some(retried.run_id().0), retry.retry_run_id);
    let outcome = Box::pin(native.coordinator.execute_claimed(&retried))
        .await
        .unwrap();
    let run = AiRunRecord::find_by_id(&fixture.database, &retried.run_id().0)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(outcome, AiSupervisedAgentRunOutcome::Completed { .. }),
        "{outcome:?}: {:?}",
        run.error_code
    );
    {
        let launches = factory.launches.lock().unwrap();
        assert_eq!(launches.len(), 1);
        assert!(launches[0].resumes());
        assert_eq!(launches[0].session_id(), session.to_string());
    }
    let after = super::retained_refusal_tests::only_binding(&fixture.database).await;
    assert_eq!((after.id, after.state.as_str()), (binding.id, "active"));
    assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 0);
}
