//! Native approval receipts, recovery and resumption.

use super::*;

pub(super) struct NativeTestRuleResolver;

pub(super) fn native_test_rules(scope: AiScope) -> AiResolvedRuleSet {
    let rules = test_rules(scope.clone());
    let mut constraints = rules.constraints().clone();
    constraints.maximum_tool_maturity = ToolMaturity::AutonomousWrite;
    AiResolvedRuleSet::new(scope, constraints, rules.applied_layers().to_vec()).unwrap()
}

#[async_trait]
impl AiAgentRuleResolver for NativeTestRuleResolver {
    async fn resolve_rules(
        &self,
        _lease: &AiRunLease,
        scope: &AiScope,
    ) -> Result<AiAgentRuleResolution, AiError> {
        AiAgentRuleResolution::new(native_test_rules(scope.clone()), OffsetDateTime::now_utc())
    }
}

struct NativeOutcomeFailureProtector(Arc<AtomicBool>);

#[async_trait]
impl crate::AiContentProtector for NativeOutcomeFailureProtector {
    async fn protect(
        &self,
        policy: &AiContentProtectionPolicy,
        context: &crate::ContentProtectionContext,
        value: serde_json::Value,
    ) -> Result<crate::ProtectedContentEnvelope, crate::ContentProtectionError> {
        if self.0.load(Ordering::SeqCst)
            && context.entity == "graphql_orm_ai_run_checkpoints"
            && value.get("checkpointKind") == Some(&json!("native_approved_outcome_persisted"))
        {
            return Err(crate::ContentProtectionError::ValidationFailed);
        }
        crate::AiContentProtector::protect(&DatabaseManagedContentProtector, policy, context, value)
            .await
    }
    async fn open(
        &self,
        policy: &AiContentProtectionPolicy,
        context: &crate::ContentProtectionContext,
        envelope: &crate::ProtectedContentEnvelope,
    ) -> Result<serde_json::Value, crate::ContentProtectionError> {
        crate::AiContentProtector::open(&DatabaseManagedContentProtector, policy, context, envelope)
            .await
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn native_prepared_receipt_blocks_later_writes_but_allows_read_and_exact_accounting() {
    native_approval_lifecycle(false, false, NativeRecovery::Adopt).await;
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn native_outcome_graph_defect_quarantines_but_a_refused_read_skips() {
    native_approval_lifecycle(false, false, NativeRecovery::CorruptGraph).await;
    native_approval_lifecycle(false, false, NativeRecovery::RefusedRead).await;
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_partially_filtered_native_cohort_skips_but_a_missing_call_quarantines() {
    // Call index 0 is an earlier automatic call of the same turn.
    native_approval_lifecycle(false, true, NativeRecovery::HiddenFirstCall).await;
    native_approval_lifecycle(false, true, NativeRecovery::MissingFirstCall).await;
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn an_approved_claim_passes_over_a_partially_filtered_native_cohort() {
    native_approval_lifecycle(false, true, NativeRecovery::ClaimWithHiddenFirstCall).await;
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_parked_native_wait_is_kept_while_hidden_and_closed_once_its_session_is_deleted() {
    native_approval_lifecycle(false, true, NativeRecovery::ReconcileHiddenThenDeleted).await;
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn native_approved_effect_without_outcome_checkpoint_stays_recovery_required() {
    native_approval_lifecycle(true, true, NativeRecovery::Adopt).await;
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn native_approval_resume_preserves_earlier_automatic_effect_without_replay() {
    native_approval_lifecycle(false, true, NativeRecovery::Adopt).await;
}

/// What happens to the native outcome checkpoint after it is written.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum NativeRecovery {
    /// Adopt it on a replacement attempt.
    Adopt,
    /// Expire the lease after corrupting a persisted graph fact.
    CorruptGraph,
    /// Expire the lease and recover through a handle that refuses to read
    /// the native candidate.
    RefusedRead,
    /// Expire the lease and recover under a row policy that hides tool
    /// call index 0 of the native cohort.
    HiddenFirstCall,
    /// Expire the lease after deleting tool call index 0, with no row
    /// policy or backend row security.
    MissingFirstCall,
    /// Claim the approved wait under a row policy that hides tool call
    /// index 0, before a worker that sees every row claims it.
    ClaimWithHiddenFirstCall,
    /// Let the claim of the approved wait lapse unused, then resume it with
    /// another worker, as in `Adopt`.
    LapsedClaim,
    /// Reconcile the lease-free wait while linked rows are hidden, then
    /// delete its session and close it without a resolvable principal.
    ReconcileHiddenThenDeleted,
}

struct NoPrincipal;

#[async_trait]
impl CurrentPrincipalResolver for NoPrincipal {
    async fn resolve(
        &self,
        _: &agql_auth::PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        Err(agql_auth::AuthError::Forbidden)
    }
}

pub(super) struct KeepWaiting;

#[async_trait]
impl crate::AiApprovalWaitReconciliationPolicy for KeepWaiting {
    async fn evaluate_wait(
        &self,
        _: &AuthPrincipal,
        _: &crate::AiApprovalWaitPolicyContext,
    ) -> Result<crate::AiApprovalWaitPolicyDecision, AiError> {
        crate::AiApprovalWaitPolicyDecision::continue_waiting("wait-v1")
    }
}

/// Hides tool call index 0 from every read.
struct HideFirstToolCall;

impl graphql_orm::graphql::orm::RowPolicy<crate::AiOrmBackend> for HideFirstToolCall {
    fn can_read_row<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database<crate::AiOrmBackend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: graphql_orm::graphql::orm::EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        let visible = row
            .downcast_ref::<AiToolCallRecord>()
            .is_none_or(|call| call.tool_call_index != 0);
        Box::pin(async move { Ok(visible) })
    }

    fn can_write_row<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database<crate::AiOrmBackend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: graphql_orm::graphql::orm::EntityAccessSurface,
        _row: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

/// Refuses repository reads of native approval candidates.
#[derive(Clone)]
struct RefuseCandidateReads;

impl graphql_orm::graphql::orm::EntityPolicy<crate::AiOrmBackend> for RefuseCandidateReads {
    fn can_access_entity<'a>(
        &'a self,
        _context: Option<&'a async_graphql::Context<'_>>,
        _database: &'a Database<crate::AiOrmBackend>,
        entity_name: &'static str,
        _policy_key: Option<&'static str>,
        kind: graphql_orm::graphql::orm::EntityAccessKind,
        surface: graphql_orm::graphql::orm::EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        let allowed = surface == graphql_orm::graphql::orm::EntityAccessSurface::Repository
            && !(entity_name == "AiNativeApprovalCandidateRecord"
                && kind == graphql_orm::graphql::orm::EntityAccessKind::Read);
        Box::pin(async move { Ok(allowed) })
    }
}

pub(super) async fn native_approval_lifecycle(
    fail_outcome: bool,
    earlier_automatic: bool,
    recovery: NativeRecovery,
) {
    let pending_index = usize::from(earlier_automatic);
    let call_count = u32::try_from(3 + pending_index).unwrap();
    let outcome_failure = Arc::new(AtomicBool::new(false));
    let fixture = static_automatic_fixture().await;
    let base = plan(&fixture);
    let current = fixture
        .runtime
        .resolve_current_principal(fixture.lease.principal_reference())
        .await
        .unwrap();
    let budget = fixture
        .budget_service
        .reserve(&current, base.budget.clone())
        .await
        .unwrap();
    fixture
        .budget_service
        .reconcile(
            &current,
            AiBudgetReconciliation {
                reservation_id: budget.id(),
                attempt_id: fixture.lease.attempt_id(),
                lease_generation: fixture.lease.lease_generation(),
                actual: None,
                cached_input_tokens: None,
                outcome: AiBudgetReconciliationOutcome::MarkUncertain,
            },
        )
        .await
        .unwrap();
    let sessions = Arc::new(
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
    );
    let session = AiSessionRecord::find_by_id(&fixture.database, &fixture.lease.session_id().0)
        .await
        .unwrap()
        .unwrap();
    AiSessionRecord::compare_and_swap(
        &fixture.database,
        &session.id,
        session.row_version,
        AiSessionRecordWhereInput::default(),
        UpdateAiSessionRecordInput {
            message_head: Some(1),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    AiMessageRecord::insert(
        &fixture.database,
        CreateAiMessageRecordInput {
            id: fixture.lease.input_message_id(),
            session_id: session.id,
            sequence: 1,
            message_role: "user".to_owned(),
            author_principal_kind: Some("user".to_owned()),
            author_subject: Some(fixture.principal.subject().to_owned()),
            client_message_id: Some(Uuid::new_v4()),
            content_hash: Some("c".repeat(64)),
            run_id: Some(fixture.lease.run_id().0),
            provider_kind: None,
            provider_model: None,
            protected_preview: None,
            block_count: 1,
            completion_state: "complete".to_owned(),
            finalized_at: Some(OffsetDateTime::now_utc().unix_timestamp()),
            content_purged_at: None,
        },
    )
    .await
    .unwrap();
    let descriptor = AiProviderSessionDescriptor::new(
        base.provider_kind.clone(),
        "mock-profile",
        base.request.model.clone(),
        "a".repeat(64),
        "responses/v1",
        "b".repeat(64),
    )
    .unwrap();
    let claim = sessions
        .bind_for_run(
            &fixture.lease,
            AiProviderSessionBindRequest::new(
                descriptor,
                AiProviderSessionCursor::new("test.thread", "native-test-thread").unwrap(),
                "c".repeat(64),
                None,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let (consequential, approvals) = consequential_test_service(&fixture);
    let consequential = consequential.with_provider_session_service(sessions.clone());
    let applications = automatic_mutation_service(&fixture, fixture.audit.clone());
    let mut result = static_automatic_result(&fixture, "review");
    result.provider_kind = base.provider_kind.clone();
    result.provider_model = base.request.model.clone();
    result.request_snapshot = base.request.clone();
    result.model_inference_manifest = base.transfers[0].clone();
    result.budget_reservation_id = budget.id();
    result.provider_session_claim = Some(claim);
    let context = |index| {
        AiApplicationToolCallContext::new(
            0,
            index,
            fixture.scope.clone(),
            "native-test",
            budget.id().0.to_string(),
        )
        .unwrap()
    };
    let mut active = fixture.lease.clone();
    let mut completed = Vec::new();
    if earlier_automatic {
        let mut first = result.tool_calls[0].clone();
        first.call_id = "earlier-automatic".to_owned();
        first.arguments = json!({"recordId":"ordinary"});
        result.tool_calls.insert(0, first);
        let outcome = applications
            .execute_automatic_mutation(&active, &result, context(0), automatic_mutation_route())
            .await
            .unwrap();
        let persisted = outcome.persisted().unwrap().clone();
        active = persisted.lease().clone();
        completed.push(persisted);
    }
    let prepared = consequential
        .prepare_native_approval(&active, &result, context(pending_index))
        .await
        .unwrap();
    assert_eq!(
        fixture.completed_executions.load(Ordering::SeqCst),
        pending_index
    );
    let receipt = consequential
        .prepare_native_approval_receipt(prepared.lease(), &prepared, &automatic_mutation_route())
        .await
        .unwrap();
    assert_eq!(
        receipt.kind(),
        crate::AiNativeToolControlKind::ApprovalPending
    );
    let mut second = result.tool_calls[pending_index].clone();
    second.call_id = "later-write".to_owned();
    second.arguments = json!({"recordId":"ordinary"});
    result.tool_calls.push(second);
    let paused = consequential
        .pause_native_consequential_call(
            receipt.lease(),
            &result,
            context(pending_index + 1),
            &prepared,
            &automatic_mutation_route(),
        )
        .await
        .unwrap();
    assert_eq!(
        paused.kind(),
        crate::AiNativeToolControlKind::ConsequentialCallsPaused
    );
    assert_eq!(
        fixture.completed_executions.load(Ordering::SeqCst),
        pending_index
    );
    let descriptor = fixture
        .runtime
        .tool_catalog()
        .descriptor(&AiToolId::parse("records.read").unwrap())
        .unwrap();
    result.tool_calls.push(AiProviderToolCall {
        call_id: "later-read".to_owned(),
        tool_id: descriptor.id.clone(),
        provider_name: "records_read".to_owned(),
        tool_fingerprint: descriptor.fingerprint.clone(),
        arguments: json!({"recordId":"record-1"}),
    });
    let read = applications
        .execute_read_only(
            paused.lease(),
            &result,
            context(pending_index + 2),
            automatic_mutation_route(),
        )
        .await
        .unwrap();
    assert_eq!(read.state(), AiApplicationToolCallState::Completed);
    completed.push(read.clone());
    result.interactive_tool_results = completed;
    result.native_control_receipts = vec![receipt, paused];
    let evidence = result.native_outcome_checkpoint_values().unwrap();
    assert_eq!(
        evidence
            .iter()
            .map(|value| value["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        if earlier_automatic {
            vec![
                "Application",
                "FrameworkControl",
                "FrameworkControl",
                "Application",
            ]
        } else {
            vec!["FrameworkControl", "FrameworkControl", "Application"]
        }
    );
    assert_eq!(evidence[pending_index]["controlKind"], "ApprovalPending");
    assert_eq!(
        evidence[pending_index + 1]["controlKind"],
        "ConsequentialCallsPaused"
    );
    let mut guard =
        crate::AiAgentLoopGuard::new(&fixture.lease, crate::AiAgentLoopLimits::new(4, 8).unwrap());
    assert_eq!(
        guard.observe_provider_turn(&result).unwrap(),
        crate::AiAgentLoopTurn::Completed
    );
    assert_eq!(guard.total_tool_calls(), call_count);
    assert!(
        AiApprovalRecord::query(fixture.database.pool())
            .limit(1)
            .fetch_all()
            .await
            .unwrap()
            .is_empty(),
        "no approval is published while provider accounting is uncertain"
    );
    assert_eq!(reservation_state(&fixture.database).await, "uncertain");
    let stored = crate::persistence::AiNativeApprovalCandidateRecord::find_by_id(
        &fixture.database,
        &prepared.tool_call_id().0,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(stored.state, "prepared");
    assert!(stored.final_approval_id.is_none());
    let mut altered = result.clone();
    altered.native_control_receipts[1].provider_call_id = "swapped".to_owned();
    assert!(altered.native_outcome_checkpoint_values().is_err());
    fixture
        .budget_service
        .reconcile(
            &current,
            AiBudgetReconciliation {
                reservation_id: budget.id(),
                attempt_id: fixture.lease.attempt_id(),
                lease_generation: fixture.lease.lease_generation(),
                actual: Some(result.usage()),
                cached_input_tokens: Some(0),
                outcome: AiBudgetReconciliationOutcome::Commit,
            },
        )
        .await
        .unwrap();
    let checkpoints = Arc::new(OrmAiCoordinatorCheckpointService::new(
        fixture.run_service.clone(),
        Arc::new(Resolver(fixture.principal.clone())),
        Arc::new(AllowAccess),
        Arc::new(ProtectionPolicy),
        Arc::new(NativeOutcomeFailureProtector(outcome_failure.clone())),
        Arc::new(NativeTestRuleResolver),
        Arc::new(SystemClock),
        AiCoordinatorCheckpointLimits::new(256 * 1024, Duration::seconds(30)).unwrap(),
    ));
    let (_, usage) = test_rule_checkpoint(&fixture.scope, &[&result], call_count as usize);
    let rules = native_test_rules(fixture.scope.clone());
    let source_lease = checkpoints
        .persist_native_approval_provider_turn(
            read.lease(),
            &result,
            &prepared,
            &fixture.scope,
            "native-test",
            &automatic_mutation_route(),
            &rules,
            usage,
            1,
            call_count,
        )
        .await
        .unwrap();
    let wait = consequential
        .finalize_prepared_approval(
            &source_lease,
            &result,
            &prepared,
            OffsetDateTime::now_utc() + Duration::minutes(5),
            false,
        )
        .await
        .unwrap();
    let approval = AiApprovalRecord::find_by_id(&fixture.database, &wait.approval_id().0)
        .await
        .unwrap()
        .unwrap();
    approvals
        .decide_approval(
            &fixture.principal,
            DecideAiApprovalInput {
                id: approval.id,
                decision: AiApprovalDecision::Approve,
                expected_version: approval.row_version,
            },
        )
        .await
        .unwrap();
    if recovery == NativeRecovery::ClaimWithHiddenFirstCall {
        // The cohort check sees an incomplete set. Under a row policy that
        // proves nothing, so the approval is passed over and stays approved.
        let mut database = fixture.database.clone();
        database.set_row_policy(HideFirstToolCall);
        let runs = OrmAiRunService::new(
            database,
            Arc::new(agql_auth::SystemClock),
            crate::AiRunServiceLimits::new(Duration::seconds(60), Duration::hours(1), 16, 2, 8)
                .unwrap(),
        );
        assert!(matches!(
            runs.claim_next_approved("native-filtered-claim").await,
            Err(crate::AiError::PersistenceFailed)
        ));
        let kept = AiApprovalRecord::find_by_id(&fixture.database, &approval.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(kept.state, "approved");
        assert_eq!(kept.consumed_uses, 0);
        let claimed = fixture
            .run_service
            .claim_next_approved("native-unfiltered-claim")
            .await
            .unwrap()
            .expect("a worker that sees the whole cohort should claim it");
        assert_eq!(claimed.approval_id().0, approval.id);
        return;
    }
    if recovery == NativeRecovery::ReconcileHiddenThenDeleted {
        let reconciler = |database: Database<crate::AiOrmBackend>,
                          resolver: Arc<dyn CurrentPrincipalResolver>| {
            crate::OrmAiApprovalWaitReconciliationService::new(
                database,
                fixture.run_service.clone(),
                resolver,
                Arc::new(KeepWaiting),
                Arc::new(ProtectionPolicy),
                Arc::new(DatabaseManagedContentProtector),
                Arc::new(SystemClock),
            )
        };
        let run = fixture.lease.run_id().0;
        let wait = async || {
            let run = AiRunRecord::find_by_id(&fixture.database, &run)
                .await
                .unwrap()
                .unwrap();
            assert!(run.lease_owner.is_none(), "a native wait holds no lease");
            run
        };
        let rows = crate::hidden_rows_test_policy::HiddenRows::default();
        let source = AiRunCheckpointRecord::query(fixture.database.pool())
            .limit(100)
            .fetch_all()
            .await
            .unwrap()
            .into_iter()
            .find(|row| {
                row.run_id == run
                    && row.checkpoint_kind == crate::orm_runs::native_checkpoints::SOURCE_KIND
            })
            .expect("the native source checkpoint exists");
        let mut partial = fixture.database.clone();
        partial.set_row_policy(HideFirstToolCall);
        let filtered = [
            ("AiNativeApprovalCandidateRecord", approval.tool_call_id),
            ("AiRunCheckpointRecord", source.id),
            ("AiRunAttemptOutcomeRecord", source.attempt_id),
            ("cohort", Uuid::nil()),
        ];
        for (entity, id) in filtered {
            let database = if entity == "cohort" {
                partial.clone()
            } else {
                rows.show_all();
                rows.hide(entity, id);
                rows.guard(&fixture.database)
            };
            let report = reconciler(database, Arc::new(Resolver(fixture.principal.clone())))
                .reconcile_waits("native-filtered-reconciler")
                .await
                .unwrap();
            assert_eq!(report.skipped, 1, "{entity}: {report:?}");
            assert_eq!(report.recovery_required, 0, "{entity}: {report:?}");
            assert_eq!(wait().await.state, "waiting_approval", "{entity}");
        }
        let unresolvable = reconciler(fixture.database.clone(), Arc::new(NoPrincipal));
        let report = unresolvable.reconcile_waits("native-outage").await.unwrap();
        assert_eq!(report.skipped, 1, "{report:?}");
        assert_eq!(wait().await.state, "waiting_approval");

        AiSessionRecord::update_by_id(
            &fixture.database,
            &fixture.lease.session_id().0,
            crate::persistence::UpdateAiSessionRecordInput {
                state: Some("deleting".to_owned()),
                deleted_at: Some(Some(OffsetDateTime::now_utc().unix_timestamp())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let report = unresolvable
            .reconcile_waits("native-deleted")
            .await
            .unwrap();
        assert_eq!(report.cancelled_expired, 1, "{report:?}");
        assert_eq!(wait().await.state, "cancelled");
        let expired = AiApprovalRecord::find_by_id(&fixture.database, &approval.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(expired.state, "expired");
        assert_eq!(expired.consumed_uses, 0);
        assert!(
            fixture
                .run_service
                .claim_next_approved("native-after-deletion")
                .await
                .unwrap()
                .is_none()
        );
        return;
    }
    let claimed = fixture
        .run_service
        .claim_next_approved("native-resume")
        .await
        .unwrap()
        .unwrap();
    let claimed = if recovery == NativeRecovery::LapsedClaim {
        super::run_takeover_tests::take_over_lapsed_claim(&fixture, claimed).await
    } else {
        claimed
    };
    assert!(claimed.lease().lease_generation() > fixture.lease.lease_generation());
    assert!(
        fixture
            .run_service
            .validate_native_approved_budget(
                claimed.lease(),
                claimed.approval_id(),
                claimed.tool_call_id(),
                Uuid::new_v4()
            )
            .await
            .is_err()
    );
    assert!(
        fixture
            .run_service
            .validate_native_approved_budget(
                claimed.lease(),
                crate::AiApprovalId::new(),
                claimed.tool_call_id(),
                budget.id().0
            )
            .await
            .is_err()
    );
    fixture
        .run_service
        .validate_native_approved_budget(
            claimed.lease(),
            claimed.approval_id(),
            claimed.tool_call_id(),
            budget.id().0,
        )
        .await
        .unwrap();
    let resume = OrmAiSupervisedResumeService::new(
        fixture.run_service.clone(),
        checkpoints.clone(),
        Arc::new(consequential),
    );
    fixture.tool_policy_version.store(2, Ordering::SeqCst);
    assert!(
        resume.execute_claimed(&claimed).await.is_err(),
        "changed host policy must reject before consuming approval or executing"
    );
    assert_eq!(
        fixture.completed_executions.load(Ordering::SeqCst),
        pending_index
    );
    let unchanged = AiApprovalRecord::find_by_id(&fixture.database, &approval.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.state, "resume_claimed");
    assert_eq!(unchanged.consumed_uses, 0);
    fixture.tool_policy_version.store(1, Ordering::SeqCst);
    outcome_failure.store(fail_outcome, Ordering::SeqCst);
    let resumed = resume.execute_claimed(&claimed).await.unwrap();
    if fail_outcome {
        assert!(matches!(
            resumed,
            crate::AiSupervisedResumeOutcome::RecoveryRequired { .. }
        ));
        assert_eq!(
            fixture.completed_executions.load(Ordering::SeqCst),
            pending_index + 1
        );
        let row = AiRunRecord::find_by_id(&fixture.database, &claimed.lease().run_id().0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.state, "recovery_required");
        assert_eq!(
            row.latest_checkpoint_id,
            claimed.lease().latest_checkpoint_id()
        );
        let consumed = AiApprovalRecord::find_by_id(&fixture.database, &approval.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(consumed.state, "consumed");
        assert_eq!(consumed.consumed_uses, 1);
        assert!(resume.execute_claimed(&claimed).await.is_err());
        fixture.run_service.recover_expired_leases().await.unwrap();
        assert!(
            fixture
                .run_service
                .claim_next("native-no-replay")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            fixture
                .run_service
                .claim_next_approved("native-no-replay")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            fixture.completed_executions.load(Ordering::SeqCst),
            pending_index + 1
        );
        return;
    }
    let protected = resumed
        .checkpointed()
        .expect("native exact effect should checkpoint");
    assert_eq!(protected.provider_turns(), 1);
    assert_eq!(protected.total_tool_calls(), call_count);
    assert_eq!(protected.rule_usage().steps(), u64::from(call_count) + 1);
    assert_eq!(
        fixture.completed_executions.load(Ordering::SeqCst),
        pending_index + 1,
        "earlier effects are not replayed and later write stays paused"
    );
    if !matches!(
        recovery,
        NativeRecovery::Adopt | NativeRecovery::LapsedClaim
    ) {
        let run_id = protected.lease().run_id().0;
        let approval_id = approval.id;
        let corrupt = matches!(
            recovery,
            NativeRecovery::CorruptGraph | NativeRecovery::MissingFirstCall
        );
        let missing_first = recovery == NativeRecovery::MissingFirstCall;
        fixture
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    tx.update_by_id::<AiRunRecord>(
                        &run_id,
                        UpdateAiRunRecordInput {
                            lease_expires_at: Some(Some(0)),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                    if missing_first {
                        let first = tx
                            .query::<AiToolCallRecord>()
                            .filter(AiToolCallRecordWhereInput {
                                run_id: Some(UuidFilter {
                                    eq: Some(run_id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .limit(16)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?
                            .into_iter()
                            .find(|call| call.tool_call_index == 0)
                            .expect("call index 0 should exist");
                        tx.delete_by_id::<AiToolCallRecord>(&first.id)
                            .await
                            .map_err(OrmPublicError::from)?;
                    } else if corrupt {
                        // The approval no longer matches its candidate's
                        // binding: two persisted rows disagree.
                        tx.update_by_id::<AiApprovalRecord>(
                            &approval_id,
                            crate::persistence::UpdateAiApprovalRecordInput {
                                binding_hash: Some("0".repeat(64)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    }
                    Ok(())
                })
            })
            .await
            .expect("test fixture update should commit");
        let before = AiRunRecord::find_by_id(&fixture.database, &run_id)
            .await
            .unwrap()
            .unwrap();
        let mut database = fixture.database.clone();
        if recovery == NativeRecovery::RefusedRead {
            database.set_entity_policy(RefuseCandidateReads);
        }
        if recovery == NativeRecovery::HiddenFirstCall {
            database.set_row_policy(HideFirstToolCall);
        }
        let runs = OrmAiRunService::new(
            database,
            Arc::new(agql_auth::SystemClock),
            crate::AiRunServiceLimits::new(Duration::seconds(60), Duration::hours(1), 16, 2, 8)
                .unwrap(),
        );
        let report = runs
            .recover_expired_leases()
            .await
            .expect("native recovery should complete its pass");
        let after = AiRunRecord::find_by_id(&fixture.database, &run_id)
            .await
            .unwrap()
            .unwrap();
        if corrupt {
            assert_eq!(report.quarantined, 1, "{report:?}");
            assert_eq!(after.state, "recovery_required");
            assert_eq!(
                after.error_code.as_deref(),
                Some("lease_recovery_state_invalid")
            );
        } else {
            assert_eq!(report.skipped, 1, "{report:?}");
            assert_eq!(report.quarantined, 0);
            assert_eq!(after.state, before.state);
            assert_eq!(after.attempt_id, before.attempt_id);
            assert!(after.recovery_examined_at > 0);
        }
        return;
    }
    let adopted = checkpoints
        .adopt_classified_mutation_batch(protected.lease())
        .await
        .unwrap()
        .unwrap();
    let crate::AiAdoptedClassifiedMutationBatch::Supervised(adopted) = adopted else {
        panic!("native outcome uses supervised adoption proof")
    };
    assert!(matches!(
        adopted.continuation().input(),
        [ModelInputBlock::Json { .. }]
    ));
    let service = |run_service| {
        OrmAiCoordinatorCheckpointService::new(
            run_service,
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(NativeTestRuleResolver),
            Arc::new(SystemClock),
            AiCoordinatorCheckpointLimits::new(256 * 1024, Duration::seconds(30)).unwrap(),
        )
    };
    let read = adopt_with_each_row_hidden(
        &fixture,
        protected.lease().run_id().0,
        async |run_service| {
            crate::AiAgentSupervisedCheckpointControl::adopt_classified(
                &service(run_service),
                protected.lease(),
            )
            .await
            .map(|adopted| assert!(adopted.is_some()))
        },
    )
    .await;
    assert_eq!(
        read,
        BTreeSet::from([
            "AiApprovalRecord",
            "AiBudgetReservationRecord",
            "AiEgressEventRecord",
            "AiNativeApprovalCandidateRecord",
            "AiRunCheckpointRecord",
            "AiRunStepRecord",
            "AiSessionRecord",
            "AiToolCallRecord",
        ])
    );
    let next = checkpoints
        .consume_supervised_before_provider(protected.lease(), &adopted)
        .await
        .unwrap();
    assert!(next.latest_checkpoint_id().is_none());
    assert!(
        checkpoints
            .consume_supervised_before_provider(&next, &adopted)
            .await
            .is_err()
    );
}
