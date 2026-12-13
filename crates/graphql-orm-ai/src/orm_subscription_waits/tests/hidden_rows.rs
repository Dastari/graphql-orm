//! Linked rows that a worker cannot see, as opposed to rows that are gone.
use super::*;
use crate::hidden_rows_test_policy::HiddenRows;
use crate::persistence::{AiRunCheckpointRecord, AiRunStepRecord, AiToolCallRecord};
use graphql_orm::graphql::orm::{OrmBackend, SqlValue, WriteBackend};

fn limits(maximum_candidate_scan: usize) -> AiSubscriptionWaitLimits {
    AiSubscriptionWaitLimits::new(
        Duration::minutes(2),
        Duration::minutes(5),
        maximum_candidate_scan,
        4,
        512 * 1024,
        512 * 1024,
    )
    .expect("wait limits")
}

impl WaitFixture {
    /// The fixture's wait service over another handle to its database.
    pub(super) fn service_on(
        &self,
        database: Database<AiOrmBackend>,
        limits: AiSubscriptionWaitLimits,
    ) -> OrmAiSubscriptionWaitService {
        let run_service = OrmAiRunService::new(
            database,
            self.clock.clone(),
            crate::AiRunServiceLimits::new(Duration::minutes(5), Duration::minutes(5), 16, 3, 8)
                .expect("run limits"),
        );
        OrmAiSubscriptionWaitService::new(
            run_service,
            self.runtime.clone(),
            self.sources.clone(),
            Arc::new(TestRules(self.rules.clone())),
            Arc::new(TestEgressAudit),
            self.clock.clone(),
            limits,
        )
        .with_provider_session_service(self.provider_sessions.clone())
    }

    pub(super) async fn waiter(&self, id: Uuid) -> AiSubscriptionWaiterRecord {
        AiSubscriptionWaiterRecord::find_by_id(&self.database, &id)
            .await
            .expect("waiter lookup")
            .expect("waiter exists")
    }

    async fn run(&self, id: Uuid) -> AiRunRecord {
        AiRunRecord::find_by_id(&self.database, &id)
            .await
            .expect("run lookup")
            .expect("run exists")
    }

    /// Asserts that the run of `waiter` still waits and nothing it owns moved.
    async fn assert_run_untouched(
        &self,
        waiter: &AiSubscriptionWaiterRecord,
        run_version: i64,
        context: &str,
    ) {
        let run = self.run(waiter.run_id).await;
        assert_eq!(run.state, "waiting_subscription", "{context}");
        assert_eq!(run.row_version, run_version, "{context}");
        let call = AiToolCallRecord::find_by_id(&self.database, &waiter.tool_call_id)
            .await
            .expect("call lookup")
            .expect("call exists");
        assert_eq!(call.state, "waiting_subscription", "{context}");
        assert!(call.completed_at.is_none(), "{context}");
        let step = AiRunStepRecord::find_by_id(&self.database, &waiter.tool_call_id)
            .await
            .expect("step lookup")
            .expect("step exists");
        assert_eq!(step.state, "waiting_subscription", "{context}");
        assert!(
            load_waiter_audit_events(&self.database, "ai.subscription_wait.claim_quarantined")
                .await
                .iter()
                .all(|audit| audit.resource_reference != waiter.id.to_string()),
            "{context}"
        );
    }
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_hidden_linked_row_does_not_quarantine_a_waiter() {
    let fixture = wait_fixture().await;
    for (entity, scan) in [
        ("AiRunRecord", 1),
        ("AiSessionRecord", 1),
        ("AiToolCallRecord", 1),
        ("AiToolCallRecord", 8),
    ] {
        let hidden = fixture.register().await;
        let healthy = fixture.register().await;
        let (hidden, healthy) = {
            // Hide the row of the one that this window examines first. Backends
            // order the IDs of equally old waiters differently.
            let first = fixture.waiter(hidden.waiter_id().0).await;
            let second = fixture.waiter(healthy.waiter_id().0).await;
            let examined = fixture
                .service_on(fixture.database.clone(), limits(scan))
                .load_claim_candidates(fixture.clock.now())
                .await
                .expect("candidates load");
            if examined[0].id == first.id {
                (first, second)
            } else {
                assert_eq!(examined[0].id, second.id, "{entity}");
                (second, first)
            }
        };
        let run_version = fixture.run(hidden.run_id).await.row_version;
        let rows = HiddenRows::default();
        rows.hide(
            entity,
            match entity {
                "AiRunRecord" => hidden.run_id,
                "AiSessionRecord" => hidden.session_id,
                _ => hidden.tool_call_id,
            },
        );
        let service = fixture.service_on(rows.guard(&fixture.database), limits(scan));

        // The hidden row takes one place in the window once, then the healthy
        // waiter is claimed.
        if scan == 1 {
            let refused = service.claim_next("hidden-row-worker").await;
            assert!(
                matches!(refused, Err(AiError::PersistenceFailed)),
                "{entity}: {:?}",
                refused.map(|claim| claim.map(|claim| claim.waiter_id()))
            );
            fixture
                .assert_run_untouched(&hidden, run_version, entity)
                .await;
        }
        let claim = service
            .claim_next("hidden-row-worker")
            .await
            .expect("the healthy waiter should be reachable")
            .expect("the healthy waiter should be claimed");
        assert_eq!(claim.waiter_id().0, healthy.id, "{entity}");

        // However often it is examined, it stays open and is audited once.
        for _ in 0..3 {
            assert!(
                matches!(
                    service.claim_next("hidden-row-worker").await,
                    Err(AiError::PersistenceFailed)
                ),
                "{entity}"
            );
        }
        let after = fixture.waiter(hidden.id).await;
        assert_eq!(after.state, "waiting", "{entity}");
        assert!(after.claim_owner.is_none(), "{entity}");
        assert_eq!(after.claim_generation, hidden.claim_generation, "{entity}");
        fixture
            .assert_run_untouched(&hidden, run_version, entity)
            .await;
        assert_eq!(
            load_waiter_audit_events(
                &fixture.database,
                "ai.subscription_wait.claim_candidate_failed"
            )
            .await
            .iter()
            .filter(|audit| audit.resource_reference == hidden.id.to_string())
            .count(),
            1,
            "{entity}"
        );

        // Once the policy shows the row again, the waiter is claimed at once.
        rows.show_all();
        let claim = service
            .claim_next("hidden-row-worker")
            .await
            .expect("claim should succeed")
            .expect("the waiter should be claimed again");
        assert_eq!(claim.waiter_id().0, hidden.id, "{entity}");
    }
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_hidden_checkpoint_does_not_close_a_claimed_wait() {
    for parked in [false, true] {
        let fixture = wait_fixture().await;
        let registered = fixture.register().await;
        let waiter = fixture.waiter(registered.waiter_id().0).await;
        let run_version = fixture.run(waiter.run_id).await.row_version;
        let rows = HiddenRows::default();
        rows.hide(
            "AiRunCheckpointRecord",
            if parked {
                waiter.parked_checkpoint_id
            } else {
                waiter.source_checkpoint_id
            },
        );
        let service = fixture.service_on(rows.guard(&fixture.database), limits(8));
        let processed = service.process_next("hidden-checkpoint-worker").await;
        assert!(
            matches!(processed, Err(AiError::PersistenceFailed)),
            "parked={parked}: {processed:?}"
        );
        fixture
            .assert_run_untouched(&waiter, run_version, "hidden checkpoint")
            .await;
        // The claim lapses like that of any worker that stopped here.
        assert_eq!(fixture.waiter(waiter.id).await.state, "claimed");
        fixture.clock.advance_seconds(5 * 60);
        rows.show_all();
        assert!(
            service
                .claim_next("hidden-checkpoint-worker")
                .await
                .expect("claim should succeed")
                .is_some()
        );
    }
}

/// Deletes the tool call of `waiter` behind the ORM's back.
async fn delete_tool_call(fixture: &WaitFixture, waiter: &AiSubscriptionWaiterRecord) {
    for (table, column) in [
        ("graphql_orm_ai_run_steps", "id"),
        ("graphql_orm_ai_tool_calls", "id"),
    ] {
        AiOrmBackend::execute_with_binds(
            fixture.database.pool(),
            &format!(
                "DELETE FROM {table} WHERE {column} = {}",
                AiOrmBackend::placeholder(1)
            ),
            &[SqlValue::Uuid(waiter.tool_call_id)],
        )
        .await
        .expect("linked row should delete");
    }
}

/// A row that is gone for certain still quarantines its waiter. SQL Server
/// gives no such certainty, so there the waiter stays open.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_deleted_linked_row_quarantines_only_with_evidence() {
    let fixture = wait_fixture().await;
    let registered = fixture.register().await;
    let waiter = fixture.waiter(registered.waiter_id().0).await;
    delete_tool_call(&fixture, &waiter).await;
    let claimed = fixture.service.claim_next("deleted-row-worker").await;
    let after = fixture.waiter(waiter.id).await;
    let run = fixture.run(waiter.run_id).await;
    if cfg!(feature = "_mssql") {
        assert!(matches!(claimed, Err(AiError::PersistenceFailed)));
        assert_eq!(after.state, "waiting");
        assert_eq!(run.state, "waiting_subscription");
    } else {
        assert!(claimed.expect("claim should succeed").is_none());
        assert_eq!(after.state, "recovery_required");
        assert_eq!(run.state, "recovery_required");
        assert_eq!(
            run.error_code.as_deref(),
            Some("subscription_wait_graph_invalid")
        );
    }
    let checkpoint =
        AiRunCheckpointRecord::find_by_id(&fixture.database, &waiter.parked_checkpoint_id)
            .await
            .expect("checkpoint lookup");
    assert!(checkpoint.is_some());
}

/// A real PostgreSQL row-level security policy, for a worker role without
/// `BYPASSRLS` and without any ORM row policy.
#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "requires a disposable database"]
async fn database_parity_row_level_security_does_not_quarantine_a_waiter() {
    let fixture = wait_fixture().await;
    let hidden = fixture.register().await;
    let hidden = fixture.waiter(hidden.waiter_id().0).await;
    let healthy = fixture.register().await;
    let run_version = fixture.run(hidden.run_id).await.row_version;
    let pool = fixture.database.pool();
    for statement in [
        "CREATE ROLE ai_wait_role LOGIN PASSWORD 'ai_wait_password' NOSUPERUSER NOBYPASSRLS"
            .to_owned(),
        "GRANT USAGE ON SCHEMA public TO ai_wait_role".to_owned(),
        "GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO ai_wait_role"
            .to_owned(),
        "ALTER TABLE graphql_orm_ai_runs ENABLE ROW LEVEL SECURITY".to_owned(),
        format!(
            "CREATE POLICY hide_one_run ON graphql_orm_ai_runs USING (id <> '{}')",
            hidden.run_id
        ),
    ] {
        AiOrmBackend::execute_with_binds(pool, &statement, &[])
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }
    let role_url = fixture._server.connection_url().replacen(
        &format!("{}:{}@", fixture._server.user, fixture._server.password),
        "ai_wait_role:ai_wait_password@",
        1,
    );
    let role_database = Database::<AiOrmBackend>::connect_postgres(role_url)
        .await
        .expect("the worker role should connect");
    let service = fixture.service_on(role_database, limits(8));
    let claim = service
        .claim_next("row-security-worker")
        .await
        .expect("the healthy waiter should be reachable")
        .expect("the healthy waiter should be claimed");
    assert_eq!(claim.waiter_id(), healthy.waiter_id());
    for _ in 0..2 {
        assert!(matches!(
            service.claim_next("row-security-worker").await,
            Err(AiError::PersistenceFailed)
        ));
    }
    assert_eq!(fixture.waiter(hidden.id).await.state, "waiting");
    fixture
        .assert_run_untouched(&hidden, run_version, "row-level security")
        .await;

    AiOrmBackend::execute_with_binds(
        pool,
        "ALTER TABLE graphql_orm_ai_runs DISABLE ROW LEVEL SECURITY",
        &[],
    )
    .await
    .expect("row security should disable");
    let claim = service
        .claim_next("row-security-worker")
        .await
        .expect("claim should succeed")
        .expect("the waiter should be claimed once its run is readable");
    assert_eq!(claim.waiter_id().0, hidden.id);
}
