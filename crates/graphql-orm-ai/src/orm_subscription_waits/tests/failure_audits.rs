//! Durable, bounded auditing of claim failures within one failure episode.
use super::*;
use crate::{
    AiAccessDecision, AiAccessPolicy, AiSessionId, AiSessionTriageService,
    OrmAiSessionTriageService, SettleAiSessionInput,
};
#[cfg(feature = "sqlite")]
use graphql_orm::graphql::orm::{OrmBackend, SqlValue, WriteBackend};

const CLAIM_FAILED: &str = "ai.subscription_wait.claim_candidate_failed";
const QUARANTINE_FAILED: &str = "ai.subscription_wait.claim_quarantine_failed";

struct AllowTriage;

#[async_trait]
impl AiAccessPolicy for AllowTriage {
    async fn can_access_scope(
        &self,
        _: &AuthPrincipal,
        _: &AiScope,
        _: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("sub-wait-failure-audit-test", "v1")
    }

    async fn can_access_session(
        &self,
        _: &AuthPrincipal,
        _: AiSessionId,
        _: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("sub-wait-failure-audit-test", "v1")
    }
}

/// Refuses adoption reads while `refuse` is set, which fails a claim before
/// the waiter graph is judged.
struct RefuseAdoptionReads {
    refuse: Arc<AtomicBool>,
}

impl graphql_orm::graphql::orm::EntityPolicy<AiOrmBackend> for RefuseAdoptionReads {
    fn can_access_entity<'a>(
        &'a self,
        _context: Option<&'a async_graphql::Context<'_>>,
        _database: &'a Database<AiOrmBackend>,
        entity_name: &'static str,
        _policy_key: Option<&'static str>,
        kind: graphql_orm::graphql::orm::EntityAccessKind,
        surface: graphql_orm::graphql::orm::EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        let refused = entity_name == "AiSubscriptionWaitAdoptionRecord"
            && kind == graphql_orm::graphql::orm::EntityAccessKind::Read
            && self.refuse.load(Ordering::SeqCst);
        let allowed =
            surface == graphql_orm::graphql::orm::EntityAccessSurface::Repository && !refused;
        Box::pin(async move { Ok(allowed) })
    }
}

/// One waiter whose claim fails as `CLAIM_FAILED` while `refuse` is set and as
/// `QUARANTINE_FAILED` otherwise.
struct AlternatingFailure {
    fixture: WaitFixture,
    waiter_id: Uuid,
    refuse: Arc<AtomicBool>,
}

impl AlternatingFailure {
    async fn new() -> Self {
        let fixture = wait_fixture().await;
        let wait = fixture.register().await;
        let waiter = AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &wait.waiter_id().0)
            .await
            .expect("waiter lookup")
            .expect("waiter exists");
        OrmAiSessionTriageService::new(
            fixture.database.clone(),
            Arc::new(AllowTriage),
            fixture.clock.clone(),
        )
        .settle_session(
            &fixture.principal,
            SettleAiSessionInput {
                session_id: waiter.session_id,
            },
        )
        .await
        .expect("triage should settle");
        break_waiter_run_graph(&fixture.database, waiter.run_id).await;
        set_owner_inbox_stream_head(&fixture.database, &fixture.principal, -1).await;
        Self {
            fixture,
            waiter_id: waiter.id,
            refuse: Arc::new(AtomicBool::new(true)),
        }
    }

    /// A worker process of its own: no memory of earlier passes.
    fn fresh_worker(&self) -> OrmAiSubscriptionWaitService {
        let mut database = self.fixture.database.clone();
        database.set_entity_policy(RefuseAdoptionReads {
            refuse: self.refuse.clone(),
        });
        let runs = OrmAiRunService::new(
            database,
            self.fixture.clock.clone(),
            crate::AiRunServiceLimits::new(Duration::minutes(5), Duration::minutes(5), 16, 3, 8)
                .expect("run limits"),
        );
        OrmAiSubscriptionWaitService::new(
            runs,
            self.fixture.runtime.clone(),
            self.fixture.sources.clone(),
            Arc::new(TestRules(self.fixture.rules.clone())),
            Arc::new(TestEgressAudit),
            self.fixture.clock.clone(),
            AiSubscriptionWaitLimits::default(),
        )
        .with_provider_session_service(self.fixture.provider_sessions.clone())
    }

    async fn fail(&self, worker: &OrmAiSubscriptionWaitService, action: &str) {
        self.refuse.store(action == CLAIM_FAILED, Ordering::SeqCst);
        assert!(worker.claim_next("failure-audit-worker").await.is_err());
    }

    async fn audit_counts(&self) -> (usize, usize) {
        (
            load_waiter_audit_events(&self.fixture.database, CLAIM_FAILED)
                .await
                .len(),
            load_waiter_audit_events(&self.fixture.database, QUARANTINE_FAILED)
                .await
                .len(),
        )
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_changed_failure_kind_is_audited_when_another_worker_sees_it_first() {
    let failure = AlternatingFailure::new().await;
    failure.fail(&failure.fresh_worker(), CLAIM_FAILED).await;
    assert_eq!(failure.audit_counts().await, (1, 0));
    failure
        .fail(&failure.fresh_worker(), QUARANTINE_FAILED)
        .await;
    assert_eq!(failure.audit_counts().await, (1, 1));
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_alternating_waiter_writes_one_audit_row_per_kind_across_worker_restarts() {
    let failure = AlternatingFailure::new().await;
    for round in 0..5 {
        let worker = failure.fresh_worker();
        for _ in 0..2 {
            failure.fail(&worker, CLAIM_FAILED).await;
            failure.fail(&worker, QUARANTINE_FAILED).await;
        }
        assert_eq!(failure.audit_counts().await, (1, 1), "round {round}");
    }
    let waiter =
        AiSubscriptionWaiterRecord::find_by_id(&failure.fixture.database, &failure.waiter_id)
            .await
            .expect("waiter lookup")
            .expect("waiter exists");
    assert_eq!(waiter.state, "waiting");
    assert_eq!(waiter.claim_owner, None);
    assert_eq!(waiter.claim_generation, 0, "a failed claim issues no fence");
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_successful_claim_starts_a_new_failure_episode() {
    let fixture = wait_fixture().await;
    let wait = fixture.register().await;
    let failure = AlternatingFailure {
        waiter_id: wait.waiter_id().0,
        refuse: Arc::new(AtomicBool::new(true)),
        fixture,
    };
    let worker = failure.fresh_worker();
    failure.fail(&worker, CLAIM_FAILED).await;
    failure.fail(&worker, CLAIM_FAILED).await;
    assert_eq!(failure.audit_counts().await, (1, 0));

    failure.refuse.store(false, Ordering::SeqCst);
    let claim = worker
        .claim_next("recovered-worker")
        .await
        .expect("the waiter recovered")
        .expect("the waiter is claimable");
    worker.release_claim(&claim).await.expect("release");

    failure.fail(&worker, CLAIM_FAILED).await;
    failure.fail(&worker, CLAIM_FAILED).await;
    assert_eq!(failure.audit_counts().await, (2, 0));
}

/// 0.405.0 stamps a failed claim without touching `claim_failure_kinds`, so a
/// kind left over from before a rollback would hide a later failure.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_failure_after_a_rollback_to_0_405_0_is_audited() {
    let fixture = wait_fixture().await;
    let waiter_id = fixture.register().await.waiter_id().0;
    let failure = AlternatingFailure {
        waiter_id,
        refuse: Arc::new(AtomicBool::new(true)),
        fixture,
    };
    let worker = failure.fresh_worker();
    failure.fail(&worker, CLAIM_FAILED).await;
    failure.refuse.store(false, Ordering::SeqCst);
    let claim = worker
        .claim_next("recovered-worker")
        .await
        .expect("the waiter recovered")
        .expect("the waiter is claimable");
    worker.release_claim(&claim).await.expect("release");

    let [stamp, id] = [1, 2].map(AiOrmBackend::placeholder);
    AiOrmBackend::execute_with_binds(
        failure.fixture.database.pool(),
        &format!(
            "UPDATE graphql_orm_ai_subscription_waiters SET claim_expires_at = {stamp}, \
             row_version = row_version + 1 WHERE id = {id}"
        ),
        &[SqlValue::Int(TEST_NOW), SqlValue::Uuid(waiter_id)],
    )
    .await
    .expect("the old version should record its failure");

    failure.fail(&failure.fresh_worker(), CLAIM_FAILED).await;
    assert_eq!(failure.audit_counts().await, (2, 0));
}
