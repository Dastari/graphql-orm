//! A retained session whose resume a local harness refused before it launched
//! or sent anything, through the real executor and the ORM session service.
//!
//! Every adapter runs over its own provider code with a scripted process. Its
//! capacity is taken by a second run that really occupies the process slot.
#![cfg_attr(
    not(any(
        feature = "provider-codex-app-server",
        feature = "provider-grok-acp",
        all(unix, feature = "provider-claude-code")
    )),
    allow(dead_code)
)]

use super::*;
use crate::orm_provider_session::{
    AiProviderSessionBindingRecord, UpdateAiProviderSessionBindingRecordInput,
};

const PROFILE: &str = "mock-profile";
const TRANSCRIPT: char = 'd';

/// How the scripted process of an adapter fails once it has a slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    /// The process does not start.
    Launch,
    /// The host's factory fails with the error that keeps a session, which
    /// only the adapter itself may state.
    ForgedLaunch,
    /// The process starts and is refused before the prompt.
    AfterLaunch,
    /// The prompt was sent and no usable answer follows.
    Uncertain,
}

/// Runs application tools of a turn and counts them.
struct Execution {
    service: OrmAiApplicationToolCallService,
    scope: AiScope,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl AiProviderDynamicToolExecution for Execution {
    async fn execute_dynamic_tool(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        index: usize,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.service
            .execute_read_only(
                lease,
                result,
                AiApplicationToolCallContext::new(
                    0,
                    index,
                    self.scope.clone(),
                    "retained-refusal-test",
                    "provider-turn-1",
                )?,
                AiToolResultEgressRoute::new(
                    "mock-profile",
                    "local-mock",
                    AiDestinationTrust::Local,
                    "continue_authorized_tool_result",
                    "none",
                    "egress-v1",
                )?,
            )
            .await
    }
}

/// One adapter's registration, scripted process and stored session.
struct Harness {
    provider: Arc<dyn crate::AiProvider>,
    descriptor: AiProviderSessionDescriptor,
    cursor: AiProviderSessionCursor,
    model: String,
    effort: ModelReasoningEffort,
    /// The registration takes application tools through a responder.
    tools: bool,
    /// Processes that this adapter's factory was asked to start.
    launches: Arc<dyn Fn() -> usize + Send + Sync>,
    /// Makes every later process fail, or work again.
    fail: Arc<dyn Fn(Option<Failure>) + Send + Sync>,
}

struct Rig {
    fixture: Fixture,
    lease: Arc<Mutex<AiRunLease>>,
    sessions: Arc<OrmAiProviderSessionService>,
    harness: Harness,
    tool_calls: Arc<AtomicUsize>,
}

fn descriptor(
    profile: &str,
    model: &str,
    session: impl Into<String>,
    protocol: &str,
) -> AiProviderSessionDescriptor {
    AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        profile,
        model,
        session,
        protocol,
        "b".repeat(64),
    )
    .unwrap()
}

#[cfg(any(
    feature = "provider-grok-acp",
    all(unix, feature = "provider-claude-code")
))]
/// The definition of the read tool that every fixture registers.
async fn read_tools() -> Vec<ModelToolDefinition> {
    tool_plan(&fixture(vec![]).await).request.tools
}

pub(super) fn session_service(fixture: &Fixture) -> Arc<OrmAiProviderSessionService> {
    Arc::new(
        OrmAiProviderSessionService::new(
            fixture.database.clone(),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(SystemClock),
            AiProviderSessionLimits::default(),
            Duration::minutes(5),
        )
        .unwrap(),
    )
}

pub(super) async fn only_binding(
    database: &Database<SqliteBackend>,
) -> AiProviderSessionBindingRecord {
    let mut rows = AiProviderSessionBindingRecord::query(database.pool())
        .limit(2)
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    rows.remove(0)
}

/// Drops the claim of the only session, as a completed earlier turn did.
pub(super) async fn put_to_rest(database: &Database<SqliteBackend>) {
    AiProviderSessionBindingRecord::update_by_id(
        database,
        &only_binding(database).await.id,
        UpdateAiProviderSessionBindingRecordInput {
            state: Some(AiProviderSessionState::Active.as_str().to_owned()),
            claimed_run_id: Some(None),
            claimed_attempt_id: Some(None),
            claimed_run_lease_generation: Some(None),
            claim_owner: Some(None),
            claim_expires_at: Some(None),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
}

fn executor(fixture: &Fixture) -> AiProviderCallExecutor {
    AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024).unwrap(),
    )
}

impl Rig {
    /// A session at rest: bound, not claimed, and one user message ahead of
    /// what the provider has seen.
    async fn at_rest(harness: Harness) -> Self {
        let fixture = fixture_with_optional_provider(
            MockProvider::new(vec![]),
            Arc::new(AllowAccess),
            true,
            Some(harness.provider.clone()),
        )
        .await;
        super::parked_supervised_resume_tests::insert_input_message(&fixture).await;
        let sessions = session_service(&fixture);
        sessions
            .bind_for_run(
                &fixture.lease,
                AiProviderSessionBindRequest::new(
                    harness.descriptor.clone(),
                    harness.cursor.clone(),
                    TRANSCRIPT.to_string().repeat(64),
                    None,
                )
                .unwrap(),
            )
            .await
            .unwrap();
        let rig = Self {
            lease: Arc::new(Mutex::new(fixture.lease.clone())),
            fixture,
            sessions,
            harness,
            tool_calls: Arc::default(),
        };
        put_to_rest(&rig.fixture.database).await;
        rig
    }

    async fn binding(&self) -> AiProviderSessionBindingRecord {
        only_binding(&self.fixture.database).await
    }

    fn plan(&self, turn: u32) -> AiProviderCallPlan {
        let mut base = if self.harness.tools {
            tool_plan(&self.fixture)
        } else {
            plan(&self.fixture)
        };
        base.request.model = self.harness.model.clone();
        base.request.instructions.clear();
        base.request.reasoning_effort = self.harness.effort;
        base.budget.provider_kind = ProviderKind::LocalHarness;
        base.budget.model = base.request.model.clone();
        base.budget.reasoning_effort = base.request.reasoning_effort;
        base.budget.idempotency_key =
            format!("provider:{}:{turn}", self.fixture.lease.attempt_id());
        base.transfers[0].provider_kind = ProviderKind::LocalHarness.as_str().into();
        base.transfers[0].model = base.request.model.clone();
        base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
        if self.harness.tools {
            AiProviderCallPlan::new_with_tools(
                ProviderKind::LocalHarness,
                base.request,
                base.budget,
                base.transfers,
                base.correlation_id,
                self.fixture.runtime.tool_catalog(),
                &static_read_policy(&self.fixture),
            )
        } else {
            AiProviderCallPlan::new(
                ProviderKind::LocalHarness,
                base.request,
                base.budget,
                base.transfers,
                base.correlation_id,
            )
        }
        .unwrap()
    }

    /// The `turn`-th provider turn of the run on the stored session.
    async fn turn(&self, turn: u32) -> Result<AiProviderCallResult, AiError> {
        self.turn_through(turn, self.sessions.clone()).await
    }

    async fn turn_through(
        &self,
        turn: u32,
        sessions: Arc<dyn AiProviderSessionService>,
    ) -> Result<AiProviderCallResult, AiError> {
        let execution = self.harness.tools.then(|| {
            Arc::new(Execution {
                service: automatic_mutation_service(&self.fixture, self.fixture.audit.clone()),
                scope: self.fixture.scope.clone(),
                calls: self.tool_calls.clone(),
            }) as Arc<dyn AiProviderDynamicToolExecution>
        });
        executor(&self.fixture)
            .execute_with_provider_session(
                self.lease.clone(),
                self.plan(turn),
                AiProviderSessionTurnPlan::new(
                    self.harness.descriptor.clone(),
                    TRANSCRIPT.to_string().repeat(64),
                )
                .unwrap(),
                sessions,
                execution,
            )
            .await
    }

    /// Another owner's run takes the adapter's only process slot.
    async fn occupy(&self) -> crate::AiProviderRunBinding {
        let other = crate::AiProviderRunBinding::new(
            AiSessionId::new(),
            AiRunId::new(),
            Uuid::new_v4(),
            1,
            [7; 32],
        )
        .unwrap();
        self.harness
            .provider
            .create_empty_session(&other, &self.harness.descriptor, &self.plan(0).request)
            .await
            .expect("the other run should get the slot");
        other
    }

    async fn vacate(&self, other: crate::AiProviderRunBinding) {
        self.harness
            .provider
            .close_run(&other, crate::AiProviderRunCloseReason::Completed)
            .await
            .unwrap();
    }

    async fn reservations(&self) -> Vec<String> {
        let mut rows = AiBudgetReservationRecord::query(self.fixture.database.pool())
            .limit(16)
            .fetch_all()
            .await
            .unwrap();
        rows.sort_by(|left, right| left.idempotency_key.cmp(&right.idempotency_key));
        rows.into_iter().map(|row| row.state).collect()
    }
}

/// The same session with the same content, whoever claimed it meanwhile.
fn assert_same_session(
    before: &AiProviderSessionBindingRecord,
    after: &AiProviderSessionBindingRecord,
) {
    assert_eq!(after.id, before.id);
    assert_eq!(after.owner_subject, before.owner_subject);
    assert_eq!(after.cursor_fingerprint, before.cursor_fingerprint);
    assert_eq!(after.cleanup_generation, before.cleanup_generation);
    assert_eq!(
        after.through_message_sequence,
        before.through_message_sequence
    );
    assert_eq!(after.transcript_fingerprint, before.transcript_fingerprint);
    assert_eq!(after.idle_expires_at, before.idle_expires_at);
    assert_eq!(after.absolute_expires_at, before.absolute_expires_at);
}

/// The fault of #1707: a full process pool refuses a resume, however often,
/// and the same session must still be usable once there is room again.
async fn resumes_after_a_full_pool(harness: Harness) {
    let rig = Box::pin(Rig::at_rest(harness)).await;
    let before = rig.binding().await;
    let other = rig.occupy().await;
    let launches = (rig.harness.launches)();

    for refusal in 1..=3 {
        let refused = Box::pin(rig.turn(refusal)).await;
        assert!(
            matches!(refused, Err(AiError::ProviderSessionDeferred)),
            "{refused:?}"
        );
        assert_eq!((rig.harness.launches)(), launches, "nothing was started");
        let kept = rig.binding().await;
        assert_eq!(kept.state, "active", "{:?}", kept.cleanup_reason_code);
        assert!(kept.claimed_run_id.is_none() && kept.claim_owner.is_none());
        assert_eq!(
            kept.claim_generation,
            before.claim_generation + i64::from(refusal)
        );
        assert_same_session(&before, &kept);
        assert_eq!(
            rig.reservations().await,
            vec!["released"; refusal as usize],
            "a refused turn costs nothing"
        );
    }

    rig.vacate(other).await;
    Box::pin(rig.turn(4))
        .await
        .expect("the same session resumes");
    assert_eq!((rig.harness.launches)(), launches + 1);
    assert_eq!(rig.binding().await.state, "claimed");
    assert_eq!(
        rig.reservations().await,
        ["released", "released", "released", "committed"]
    );
    assert_eq!(rig.tool_calls.load(Ordering::SeqCst), 0);
}

/// What the read-only coordinator does with a deferred turn: the run is
/// scheduled again, and its next attempt resumes the session.
async fn the_next_attempt_of_the_run_resumes(harness: Harness) {
    let mut rig = Box::pin(Rig::at_rest(harness)).await;
    let before = rig.binding().await;
    let other = rig.occupy().await;
    let launches = (rig.harness.launches)();
    let refused = Box::pin(rig.turn(1)).await;
    assert!(
        matches!(refused, Err(AiError::ProviderSessionDeferred)),
        "{refused:?}"
    );
    rig.vacate(other).await;

    let runs = rig.fixture.run_service.clone();
    runs.schedule_retry(
        &rig.fixture.lease,
        Duration::ZERO,
        "provider_session_cleanup_pending",
    )
    .await
    .unwrap();
    let claimed = runs.claim_next("next-worker").await.unwrap().unwrap();
    let next = runs.start(&claimed).await.unwrap();
    assert_eq!(next.run_id(), rig.fixture.lease.run_id());
    assert_ne!(next.attempt_id(), rig.fixture.lease.attempt_id());
    rig.fixture.lease = next.clone();
    rig.lease = Arc::new(Mutex::new(next));
    Box::pin(rig.turn(2))
        .await
        .expect("the same session resumes");
    assert_eq!((rig.harness.launches)(), launches + 1);
    assert_same_session(&before, &rig.binding().await);
}

/// Everything that got as far as a launch still ends the session, also when
/// the error it reports is the one that would keep it.
async fn a_failure_after_admission_ends_the_session(harness: Harness, failure: Failure) {
    let rig = Box::pin(Rig::at_rest(harness)).await;
    let before = rig.binding().await;
    let launches = (rig.harness.launches)();
    (rig.harness.fail)(Some(failure));
    let failed = Box::pin(rig.turn(1)).await;
    assert!(failed.is_err(), "{failure:?}: {failed:?}");
    assert_eq!((rig.harness.launches)(), launches + 1, "{failure:?}");
    let ended = rig.binding().await;
    assert_eq!(ended.state, "cleanup_required", "{failure:?}");
    assert_eq!(ended.id, before.id);

    // A later turn does not reach the session, although it would work now.
    (rig.harness.fail)(None);
    let later = Box::pin(rig.turn(2)).await;
    assert!(
        matches!(later, Err(AiError::ProviderSessionDeferred)),
        "{failure:?}: {later:?}"
    );
    assert_eq!((rig.harness.launches)(), launches + 1, "{failure:?}");
    assert_eq!(rig.tool_calls.load(Ordering::SeqCst), 0);
}

const FAILURES: [Failure; 4] = [
    Failure::Launch,
    Failure::ForgedLaunch,
    Failure::AfterLaunch,
    Failure::Uncertain,
];

fn unused() -> ProviderError {
    ProviderError::RetainedSessionUnused(AiProviderUnusedSessionReason::AtCapacity)
}

/// What a provider outside this crate answers to a turn.
#[derive(Clone, Copy, Debug)]
enum Answer {
    /// States that the session was not used.
    Unused,
    /// Rejects before the dispatch with an ordinary error code.
    CodeOnly,
    /// States it, but not that the dispatch was rejected.
    Uncertain,
    /// Lets the model run a tool and then states it.
    AfterToolCall,
}

struct Outside(Answer);

#[async_trait]
impl crate::AiProvider for Outside {
    fn adapter_id(&self) -> crate::ProviderAdapterId {
        crate::ProviderAdapterId::for_profile(ProviderKind::LocalHarness, PROFILE).unwrap()
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            streaming: true,
            custom_tools: true,
            provider_retained_continuation: true,
            capability_delivery_modes: [AiCapabilityDeliveryMode::EagerExact].into_iter().collect(),
            ..Default::default()
        }
    }

    async fn stream(
        &self,
        _: crate::ModelDispatchRequest,
        _: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        panic!("a turn with tools uses the responder")
    }

    async fn dispatch_with_dynamic_tools(
        &self,
        request: crate::ModelDispatchRequest,
        _: ProviderRequestContext,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> crate::AiProviderDispatchOutcome {
        use crate::AiProviderDispatchOutcome::{
            FailedAfterPossibleDispatch, RejectedBeforeDispatch,
        };
        match self.0 {
            Answer::Unused => RejectedBeforeDispatch(unused()),
            Answer::CodeOnly => RejectedBeforeDispatch(ProviderError::RateLimited),
            Answer::Uncertain => FailedAfterPossibleDispatch(unused()),
            Answer::AfterToolCall => {
                let call = ProviderDynamicToolCall::from_definition(
                    "outside-response",
                    "outside-call",
                    &request.request().tools[0],
                    json!({"recordId": "54"}),
                )
                .unwrap();
                responder.respond(call).await.unwrap();
                RejectedBeforeDispatch(unused())
            }
        }
    }
}

fn outside(answer: Answer) -> Harness {
    Harness {
        provider: Arc::new(Outside(answer)),
        descriptor: descriptor(PROFILE, "mock-model", "a".repeat(64), "outside/v1"),
        cursor: AiProviderSessionCursor::new("outside.thread", "thread-1").unwrap(),
        model: "mock-model".to_owned(),
        effort: ModelReasoningEffort::Unspecified,
        tools: true,
        launches: Arc::new(|| 0),
        fail: Arc::new(|_| {}),
    }
}

/// Only the typed statement on a rejected dispatch keeps the session. The
/// error code, the statement alone, or a turn that did something do not.
#[tokio::test]
async fn only_the_typed_statement_of_an_idle_turn_keeps_the_session() {
    for (answer, state, reservation, tool_calls) in [
        (Answer::Unused, "active", "released", 0),
        (Answer::CodeOnly, "cleanup_required", "released", 0),
        (Answer::Uncertain, "cleanup_required", "uncertain", 0),
        (Answer::AfterToolCall, "cleanup_required", "released", 1),
    ] {
        let rig = Box::pin(Rig::at_rest(outside(answer))).await;
        assert!(Box::pin(rig.turn(1)).await.is_err(), "{answer:?}");
        assert_eq!(rig.binding().await.state, state, "{answer:?}");
        assert_eq!(rig.reservations().await, [reservation], "{answer:?}");
        assert_eq!(rig.tool_calls.load(Ordering::SeqCst), tool_calls);
    }
}

/// Only a turn that took the session from rest can give it back. A claim that
/// the run held already may have been used by an earlier turn.
#[tokio::test]
async fn a_claim_that_the_run_held_already_is_cleaned_up() {
    let rig = Box::pin(Rig::at_rest(outside(Answer::Unused))).await;
    let earlier = rig
        .sessions
        .claim_for_run(
            &rig.fixture.lease,
            &rig.harness.descriptor,
            &TRANSCRIPT.to_string().repeat(64),
        )
        .await
        .unwrap();
    let refused = Box::pin(rig.turn(1)).await;
    assert!(refused.is_err());
    let after = rig.binding().await;
    assert_eq!(after.state, "cleanup_required");
    assert_eq!(after.claim_generation, earlier.binding_claim_generation);
    assert_eq!(
        after.cleanup_reason_code.as_deref(),
        Some("provider_session_pre_transport_failure")
    );
    assert_eq!(rig.reservations().await, ["released"]);
}

/// What happens between the refusal and its record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Meanwhile {
    /// The service is an older one that cannot give a claim back.
    Unsupported,
    /// The owner deletes the application session.
    SessionDeleted,
    /// The stored session reaches its expiry.
    SessionExpired,
    /// Something else asks for the session's cleanup.
    CleanupRequested,
    /// Another worker takes the run over.
    LeaseLost,
    /// The host stops.
    HostStopped,
    /// The record conflicts with others until its retries are used up.
    NotRecorded,
    /// The record is committed and its answer is lost.
    AnswerLost,
}

struct Racing {
    inner: Arc<OrmAiProviderSessionService>,
    database: Database<SqliteBackend>,
    meanwhile: Meanwhile,
    reached: tokio::sync::Notify,
}

#[async_trait]
impl AiProviderSessionService for Racing {
    async fn inspect_for_run(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiProviderSessionBindingView>, AiError> {
        self.inner.inspect_for_run(lease).await
    }

    async fn disposition_for_run(
        &self,
        lease: &AiRunLease,
        planned: &AiProviderSessionTurnPlan,
    ) -> Result<AiProviderSessionRunDisposition, AiError> {
        self.inner.disposition_for_run(lease, planned).await
    }

    async fn bind_for_run(
        &self,
        lease: &AiRunLease,
        request: AiProviderSessionBindRequest,
    ) -> Result<AiProviderSessionClaim, AiError> {
        self.inner.bind_for_run(lease, request).await
    }

    async fn claim_for_run(
        &self,
        lease: &AiRunLease,
        expected: &AiProviderSessionDescriptor,
        fingerprint: &str,
    ) -> Result<AiProviderSessionClaim, AiError> {
        self.inner.claim_for_run(lease, expected, fingerprint).await
    }

    async fn open_for_run(
        &self,
        lease: &AiRunLease,
        claim: &AiProviderSessionClaim,
    ) -> Result<AiOpenedProviderSession, AiError> {
        self.inner.open_for_run(lease, claim).await
    }

    async fn heartbeat(
        &self,
        lease: &AiRunLease,
        claim: &AiProviderSessionClaim,
    ) -> Result<AiProviderSessionClaim, AiError> {
        self.inner.heartbeat(lease, claim).await
    }

    async fn commit_turn(
        &self,
        lease: &AiRunLease,
        claim: &AiProviderSessionClaim,
        commit: AiProviderSessionCommit,
    ) -> Result<AiProviderSessionBindingView, AiError> {
        self.inner.commit_turn(lease, claim, commit).await
    }

    async fn release_unused_claim(
        &self,
        lease: &AiRunLease,
        claim: &AiProviderSessionClaim,
        reason: AiProviderUnusedSessionReason,
    ) -> Result<AiProviderSessionBindingView, AiError> {
        // A concurrent turn cannot take the session while it is claimed.
        assert!(
            self.inner
                .claim_for_run(lease, &claim.descriptor, &claim.transcript_fingerprint)
                .await
                .is_err()
        );
        let now = OffsetDateTime::now_utc().unix_timestamp();
        match self.meanwhile {
            Meanwhile::Unsupported => return Err(AiError::RuntimeNotReady),
            Meanwhile::NotRecorded => return Err(AiError::PersistenceFailed),
            Meanwhile::SessionDeleted => {
                AiSessionRecord::update_by_id(
                    &self.database,
                    &lease.session_id().0,
                    UpdateAiSessionRecordInput {
                        deleted_at: Some(Some(now)),
                        ..Default::default()
                    },
                )
                .await
                .unwrap()
                .unwrap();
            }
            Meanwhile::SessionExpired => {
                // Below the row version that the claim is fenced by, as the
                // passing of time is.
                crate::seeded_rows::execute(
                    &self.database,
                    &format!(
                        "UPDATE graphql_orm_ai_provider_session_bindings SET idle_expires_at = {}",
                        now - 1
                    ),
                )
                .await;
            }
            Meanwhile::CleanupRequested => {
                self.inner
                    .require_cleanup(claim, "provider_session_cancelled")
                    .await
                    .unwrap();
            }
            Meanwhile::LeaseLost => {
                AiRunRecord::update_by_id(
                    &self.database,
                    &lease.run_id().0,
                    UpdateAiRunRecordInput {
                        lease_generation: Some(lease.lease_generation() + 1),
                        ..Default::default()
                    },
                )
                .await
                .unwrap()
                .unwrap();
            }
            Meanwhile::HostStopped => {
                self.reached.notify_one();
                std::future::pending::<()>().await;
            }
            Meanwhile::AnswerLost => {
                self.inner
                    .release_unused_claim(lease, claim, reason)
                    .await
                    .unwrap();
                return Err(AiError::PersistenceFailed);
            }
        }
        self.inner.release_unused_claim(lease, claim, reason).await
    }

    async fn require_cleanup(
        &self,
        claim: &AiProviderSessionClaim,
        reason_code: &str,
    ) -> Result<(), AiError> {
        self.inner.require_cleanup(claim, reason_code).await
    }

    async fn claim_cleanup(
        &self,
        worker_id: &str,
    ) -> Result<Option<AiProviderSessionCleanupClaim>, AiError> {
        self.inner.claim_cleanup(worker_id).await
    }

    async fn open_for_cleanup(
        &self,
        claim: &AiProviderSessionCleanupClaim,
        policy: &AiContentProtectionPolicy,
    ) -> Result<AiProviderSessionDeletionRequest, AiError> {
        self.inner.open_for_cleanup(claim, policy).await
    }

    async fn complete_cleanup(
        &self,
        claim: &AiProviderSessionCleanupClaim,
        proof: AiProviderSessionAbsenceProof,
    ) -> Result<(), AiError> {
        self.inner.complete_cleanup(claim, proof).await
    }

    async fn schedule_cleanup_retry(
        &self,
        claim: &AiProviderSessionCleanupClaim,
        delay: Duration,
        reason_code: &str,
    ) -> Result<(), AiError> {
        self.inner
            .schedule_cleanup_retry(claim, delay, reason_code)
            .await
    }
}

/// Nothing that changes between the refusal and its record leaves a session
/// active that should not be.
#[tokio::test]
async fn a_change_before_the_refusal_is_recorded_ends_the_session() {
    for (meanwhile, state) in [
        (Meanwhile::Unsupported, "cleanup_required"),
        (Meanwhile::SessionDeleted, "cleanup_required"),
        (Meanwhile::SessionExpired, "cleanup_required"),
        (Meanwhile::CleanupRequested, "cleanup_required"),
        (Meanwhile::LeaseLost, "cleanup_required"),
        (Meanwhile::NotRecorded, "cleanup_required"),
        // Its claim expires and is then cleaned up.
        (Meanwhile::HostStopped, "claimed"),
        // The session was given back, and nobody holds it.
        (Meanwhile::AnswerLost, "active"),
    ] {
        let rig = Box::pin(Rig::at_rest(outside(Answer::Unused))).await;
        let before = rig.binding().await;
        let racing = Arc::new(Racing {
            inner: rig.sessions.clone(),
            database: rig.fixture.database.clone(),
            meanwhile,
            reached: tokio::sync::Notify::new(),
        });
        let stopped = {
            let turn = Box::pin(rig.turn_through(1, racing.clone()));
            tokio::select! {
                outcome = turn => {
                    assert!(outcome.is_err(), "{meanwhile:?}: {outcome:?}");
                    false
                }
                () = racing.reached.notified() => true,
            }
        };
        assert_eq!(stopped, meanwhile == Meanwhile::HostStopped);
        let after = rig.binding().await;
        assert_eq!(after.state, state, "{meanwhile:?}");
        assert_eq!(after.claim_generation, before.claim_generation + 1);
        assert_eq!(rig.reservations().await, ["released"], "{meanwhile:?}");
        if meanwhile == Meanwhile::AnswerLost {
            assert_same_session(&before, &after);
        }
    }
}

#[cfg(all(unix, feature = "provider-claude-code"))]
mod claude {
    use super::*;
    use crate::AiClaudeCodeProvider;
    use crate::providers::claude_retained_support::{Behaviour, Factory, Storage, storage};

    struct Claude {
        storage: Storage,
        session: Uuid,
        harness: Harness,
    }

    async fn claude() -> Claude {
        let storage = storage();
        let registration = Arc::new(storage.registration_for(PROFILE, read_tools().await));
        let factory = Factory::new(Behaviour::default());
        let provider = AiClaudeCodeProvider::new(
            registration.clone(),
            factory.clone(),
            1,
            std::time::Duration::from_secs(5),
        )
        .unwrap();
        let (launches, failing) = (factory.clone(), factory);
        let session = storage.seed();
        let harness = Harness {
            provider: Arc::new(provider),
            descriptor: descriptor(
                PROFILE,
                registration.model(),
                registration.session_fingerprint(),
                registration.protocol_version(),
            ),
            cursor: AiProviderSessionCursor::new(
                registration.cursor_kind().unwrap(),
                session.to_string(),
            )
            .unwrap(),
            model: registration.model().to_owned(),
            effort: ModelReasoningEffort::Low,
            tools: true,
            launches: Arc::new(move || launches.launch_count()),
            fail: Arc::new(move |failure| {
                failing.behave(Behaviour {
                    fail_launch: failure == Some(Failure::Launch),
                    claim_unused: failure == Some(Failure::ForgedLaunch),
                    unpinned: failure == Some(Failure::AfterLaunch),
                    reported_session: (failure == Some(Failure::Uncertain))
                        .then(|| Uuid::new_v4().to_string()),
                    ..Behaviour::default()
                });
            }),
        };
        Claude {
            storage,
            session,
            harness,
        }
    }

    #[tokio::test]
    async fn claude_resumes_after_a_full_pool() {
        let claude = claude().await;
        resumes_after_a_full_pool(claude.harness).await;
    }

    #[tokio::test]
    async fn claude_resumes_on_the_next_attempt_of_the_run() {
        let claude = claude().await;
        the_next_attempt_of_the_run_resumes(claude.harness).await;
    }

    #[tokio::test]
    async fn claude_ends_the_session_after_any_launch() {
        for failure in FAILURES {
            let claude = claude().await;
            a_failure_after_admission_ends_the_session(claude.harness, failure).await;
        }
    }

    /// Another turn, or a deletion that ends without removing anything, holds
    /// the stored session for a moment.
    #[tokio::test]
    async fn claude_resumes_after_the_session_was_held() {
        let Claude {
            storage,
            session,
            harness,
        } = claude().await;
        let transcript = std::fs::read(storage.transcript(session)).unwrap();
        let rig = Box::pin(Rig::at_rest(harness)).await;
        let held = storage.hold(session);
        for turn in 1..=2 {
            let refused = Box::pin(rig.turn(turn)).await;
            assert!(
                matches!(refused, Err(AiError::ProviderSessionDeferred)),
                "{refused:?}"
            );
            assert_eq!(rig.binding().await.state, "active");
        }
        assert_eq!((rig.harness.launches)(), 0);
        assert_eq!(
            std::fs::read(storage.transcript(session)).unwrap(),
            transcript
        );
        drop(held);
        Box::pin(rig.turn(3))
            .await
            .expect("the same session resumes");
        assert_eq!((rig.harness.launches)(), 1);
        assert_eq!(
            rig.reservations().await,
            ["released", "released", "committed"]
        );
    }
}

#[cfg(feature = "provider-grok-acp")]
mod grok {
    use super::*;
    use crate::providers::{
        AiGrokAcpLaunchedProcess, AiGrokAcpProcessFactory, AiGrokAcpProvider,
        AiGrokAcpRegistration, AiGrokAcpRunProcess, ReferenceWireFactory,
    };

    /// Counts launches of the scripted wire processes.
    #[derive(Default)]
    struct Factory {
        wires: ReferenceWireFactory,
        launches: AtomicUsize,
        failure: std::sync::Mutex<Option<Failure>>,
    }

    /// A process that starts, and fails either to load the session or to
    /// answer the prompt, each time with the error that would keep it.
    struct Broken {
        loads: bool,
    }

    #[async_trait]
    impl AiGrokAcpRunProcess for Broken {
        async fn create_empty_session(&self) -> Result<AiProviderSessionCursor, ProviderError> {
            Err(ProviderError::Unavailable)
        }
        async fn resume_session(&self, _: &AiProviderSessionCursor) -> Result<(), ProviderError> {
            if self.loads { Ok(()) } else { Err(unused()) }
        }
        async fn prompt(
            &self,
            _: Vec<String>,
            _: Arc<dyn ProviderDynamicToolResponder>,
        ) -> Result<ProviderEventStream, ProviderError> {
            Err(unused())
        }
        async fn cancel(&self) -> Result<(), ProviderError> {
            Ok(())
        }
        async fn delete_session(&self, _: &AiProviderSessionCursor) -> Result<(), ProviderError> {
            Err(ProviderError::Unavailable)
        }
    }

    #[async_trait]
    impl AiGrokAcpProcessFactory for Factory {
        fn admits(&self, _: &AiGrokAcpRegistration) -> bool {
            true
        }
        async fn launch(
            &self,
            registration: Arc<AiGrokAcpRegistration>,
        ) -> Result<AiGrokAcpLaunchedProcess, ProviderError> {
            self.launches.fetch_add(1, Ordering::SeqCst);
            let failure = *self.failure.lock().unwrap();
            match failure {
                None => self.wires.launch(registration).await,
                Some(Failure::Launch) => Err(ProviderError::Unavailable),
                Some(Failure::ForgedLaunch) => Err(unused()),
                Some(failure) => Ok(AiGrokAcpLaunchedProcess::new(
                    Arc::new(Broken {
                        loads: failure == Failure::Uncertain,
                    }),
                    || {},
                )),
            }
        }
    }

    async fn grok() -> Harness {
        let registration = Arc::new(
            AiGrokAcpRegistration::new(
                PROFILE.into(),
                "grok-4.7".into(),
                "a".repeat(64),
                "1.0.40".into(),
                "test-wire-only".into(),
                crate::ModelReasoningEffortProfile::new(
                    "grok-4.7",
                    [ModelReasoningEffort::Low],
                    ModelReasoningEffort::Low,
                )
                .unwrap(),
                ModelReasoningEffort::Low,
                "Use authorized tools".into(),
                read_tools().await,
                16_384,
                2_048,
                8,
            )
            .unwrap()
            .with_usage_model("grok-4.7-build".into())
            .unwrap()
            .with_retained_namespace("d".repeat(64))
            .unwrap(),
        );
        let factory = Arc::new(Factory::default());
        let provider = AiGrokAcpProvider::new(
            registration.clone(),
            factory.clone(),
            1,
            std::time::Duration::from_secs(5),
        )
        .unwrap();
        let failing = factory.clone();
        Harness {
            provider: Arc::new(provider),
            descriptor: descriptor(
                PROFILE,
                registration.model(),
                registration.session_fingerprint(),
                registration.protocol_version(),
            ),
            cursor: AiProviderSessionCursor::new(registration.cursor_kind(), "session-1").unwrap(),
            model: registration.model().to_owned(),
            effort: ModelReasoningEffort::Low,
            tools: true,
            launches: Arc::new(move || factory.launches.load(Ordering::SeqCst)),
            fail: Arc::new(move |failure| *failing.failure.lock().unwrap() = failure),
        }
    }

    #[tokio::test]
    async fn grok_resumes_after_a_full_pool() {
        resumes_after_a_full_pool(grok().await).await;
    }

    #[tokio::test]
    async fn grok_resumes_on_the_next_attempt_of_the_run() {
        the_next_attempt_of_the_run_resumes(grok().await).await;
    }

    #[tokio::test]
    async fn grok_ends_the_session_after_any_launch() {
        for failure in FAILURES {
            a_failure_after_admission_ends_the_session(grok().await, failure).await;
        }
    }
}

#[cfg(feature = "provider-codex-app-server")]
mod codex {
    use super::*;
    use crate::providers::{
        AI_CODEX_APP_SERVER_PROTOCOL_V2, AiCodexAppServerBootstrapInstructions,
        AiCodexAppServerLaunchProfile, AiCodexAppServerLaunchedProcess, AiCodexAppServerProvider,
        AiCodexAppServerRegistration, AiCodexAppServerRunLimits, AiCodexAppServerRunPool,
        AiCodexAppServerRunProcess, AiCodexAppServerRunProcessFactory,
        AiCodexAppServerTurnDispatch,
    };

    const CURSOR_KIND: &str = "codex.app_server.thread.v2";

    #[derive(Default)]
    struct Factory {
        launches: AtomicUsize,
        failure: std::sync::Mutex<Option<Failure>>,
    }

    #[async_trait]
    impl AiCodexAppServerRunProcessFactory for Factory {
        fn supports_launch_profile(&self, _: AiCodexAppServerLaunchProfile) -> bool {
            true
        }
        async fn launch(
            &self,
            _: Arc<AiCodexAppServerRegistration>,
        ) -> Result<AiCodexAppServerLaunchedProcess, ProviderError> {
            self.launches.fetch_add(1, Ordering::SeqCst);
            let failure = *self.failure.lock().unwrap();
            match failure {
                Some(Failure::Launch) => return Err(ProviderError::Unavailable),
                Some(Failure::ForgedLaunch) => return Err(unused()),
                _ => {}
            }
            Ok(AiCodexAppServerLaunchedProcess::new(
                Arc::new(Process(failure)),
                Arc::new(|| {}),
            ))
        }
    }

    struct Process(Option<Failure>);

    #[async_trait]
    impl AiCodexAppServerRunProcess for Process {
        async fn create_empty_thread(
            &self,
            _: &str,
            _: ModelReasoningEffort,
            _: &AiCodexAppServerBootstrapInstructions,
            _: Vec<ModelToolDefinition>,
        ) -> Result<AiProviderSessionCursor, ProviderError> {
            Ok(AiProviderSessionCursor::new(CURSOR_KIND, "other-thread").unwrap())
        }
        async fn start_fresh_turn(
            &self,
            _: AiCodexAppServerTurnDispatch,
        ) -> Result<ProviderEventStream, ProviderError> {
            panic!("a retained session never falls back to a fresh thread")
        }
        async fn start_retained_turn(
            &self,
            session: crate::AiOpenedProviderSession,
            _: AiCodexAppServerTurnDispatch,
        ) -> Result<ProviderEventStream, ProviderError> {
            assert_eq!(session.cursor().expose_to_provider_adapter(), "thread-1");
            if self.0 == Some(Failure::AfterLaunch) {
                return Err(unused());
            }
            if self.0 == Some(Failure::Uncertain) {
                return Ok(Box::pin(futures::stream::iter([Err(unused())])));
            }
            Ok(Box::pin(futures::stream::iter([
                Ok(ProviderEvent::ResponseStarted { response_id: None }),
                Ok(ProviderEvent::TextDelta {
                    text: "answered".to_owned(),
                }),
                Ok(ProviderEvent::Usage {
                    input_tokens: 9,
                    output_tokens: 2,
                    cached_input_tokens: 0,
                }),
                Ok(ProviderEvent::ResponseCompleted { response_id: None }),
            ])))
        }
        async fn interrupt(&self) -> Result<(), ProviderError> {
            Ok(())
        }
        async fn shutdown(&self, _: crate::AiProviderRunCloseReason) -> Result<(), ProviderError> {
            Ok(())
        }
    }

    fn codex() -> Harness {
        let registration = Arc::new(
            AiCodexAppServerRegistration::new(
                PROFILE,
                "mock-model",
                "a".repeat(64),
                "0.148.0",
                "test-wire-only",
                AI_CODEX_APP_SERVER_PROTOCOL_V2,
            )
            .unwrap(),
        );
        let limit = std::time::Duration::from_secs(5);
        let factory = Arc::new(Factory::default());
        let provider = AiCodexAppServerProvider::new(
            registration.clone(),
            AiCodexAppServerRunPool::new(
                factory.clone(),
                AiCodexAppServerRunLimits::new(1, 8, limit, limit, limit, limit).unwrap(),
            ),
        );
        let failing = factory.clone();
        Harness {
            provider: Arc::new(provider),
            descriptor: descriptor(
                PROFILE,
                registration.logical_model(),
                registration
                    .provider_session_fingerprint(ModelReasoningEffort::Unspecified)
                    .unwrap(),
                registration.protocol_version(),
            ),
            cursor: AiProviderSessionCursor::new(CURSOR_KIND, "thread-1").unwrap(),
            model: registration.logical_model().to_owned(),
            effort: ModelReasoningEffort::Unspecified,
            tools: false,
            launches: Arc::new(move || factory.launches.load(Ordering::SeqCst)),
            fail: Arc::new(move |failure| *failing.failure.lock().unwrap() = failure),
        }
    }

    #[tokio::test]
    async fn codex_resumes_after_a_full_pool() {
        resumes_after_a_full_pool(codex()).await;
    }

    #[tokio::test]
    async fn codex_resumes_on_the_next_attempt_of_the_run() {
        the_next_attempt_of_the_run_resumes(codex()).await;
    }

    #[tokio::test]
    async fn codex_ends_the_session_after_any_launch() {
        for failure in FAILURES {
            a_failure_after_admission_ends_the_session(codex(), failure).await;
        }
    }
}
