//! An ordinary provider turn that parked its provider session for an approval
//! resumes on another worker (#1601).

use super::*;

fn parked_turn_events() -> Vec<ProviderEvent> {
    vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("parked-ordinary-response".to_owned()),
        },
        ProviderEvent::ToolCallStarted {
            call_id: "parked-ordinary-call".to_owned(),
            tool_id: "records.update".to_owned(),
        },
        ProviderEvent::ToolArgumentsDelta {
            call_id: "parked-ordinary-call".to_owned(),
            delta: "{\"recordId\":\"57\"}".to_owned(),
        },
        ProviderEvent::ToolCallCompleted {
            call_id: "parked-ordinary-call".to_owned(),
            arguments: json!({"recordId": "57"}),
        },
        ProviderEvent::Usage {
            input_tokens: 20,
            output_tokens: 8,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("parked-ordinary-response".to_owned()),
        },
    ]
}

pub(super) async fn insert_input_message(fixture: &Fixture) {
    let session = AiSessionRecord::find_by_id(&fixture.database, &fixture.lease.session_id().0)
        .await
        .expect("session lookup should succeed")
        .expect("session should exist");
    assert!(matches!(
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
        .expect("session watermark update should succeed"),
        ConditionalUpdateOutcome::Updated(_)
    ));
    AiMessageRecord::insert(
        &fixture.database,
        CreateAiMessageRecordInput {
            id: fixture.lease.input_message_id(),
            session_id: fixture.lease.session_id().0,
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
    .expect("input message should insert");
}

/// The first worker parks the provider session of an ordinary turn for the
/// approval and gives up its attempt. A second worker claims the approved
/// wait, reopens the turn through the parked checkpoint, uses the approval
/// once and continues on the same provider session. Nothing is offered or run
/// a second time.
#[tokio::test]
async fn an_ordinary_turn_parked_for_approval_resumes_on_another_worker() {
    resume_parked_turn(Ending::Resumes).await;
}

/// The lease of the resuming worker expires after the result of the approved
/// action was saved and before the next provider turn used it. Recovery hands
/// the saved result to a third worker instead of setting the run aside.
#[tokio::test]
async fn a_resumed_parked_turn_survives_lease_recovery() {
    resume_parked_turn(Ending::RecoversBeforeAdoption).await;
}

/// The approved call of a parked ordinary turn runs only with the committed,
/// settled reservation of the provider turn that parked. The parking outcome
/// proves that reservation only for that turn's response, and an unsettled
/// reservation is refused with `Conflict` before the approval is used.
#[tokio::test]
async fn a_parked_turn_refuses_a_reservation_it_cannot_prove() {
    resume_parked_turn(Ending::RefusesUncommittedReservation).await;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ending {
    Resumes,
    RecoversBeforeAdoption,
    RefusesUncommittedReservation,
}

async fn resume_parked_turn(ending: Ending) {
    let recover_before_adoption = ending == Ending::RecoversBeforeAdoption;
    let cursor = AiProviderSessionCursor::new("mock.thread", "parked-ordinary-thread")
        .expect("test cursor should validate");
    let fixture = fixture_with_provider(
        MockProvider::new(parked_turn_events()).with_provider_session_cursor(cursor),
    )
    .await;
    insert_input_message(&fixture).await;
    let provider_sessions = Arc::new(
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
        .expect("provider-session service should validate"),
    );
    let descriptor = AiProviderSessionDescriptor::new(
        ProviderKind::OpenAiCompatible,
        "mock-profile",
        "mock-model",
        "a".repeat(64),
        "mock-retained/v1",
        "b".repeat(64),
    )
    .expect("descriptor should validate");
    let session_plan = AiProviderSessionTurnPlan::new(descriptor, "d".repeat(64))
        .expect("session plan should validate");
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024).expect("provider limits should validate"),
    );
    let lease_state = Arc::new(Mutex::new(fixture.lease.clone()));
    let provider_result = executor
        .execute_with_provider_session(
            lease_state.clone(),
            // A bounded reasoning summary keeps this initial retained turn
            // out of the dynamic-tool path, so the supervised call is
            // returned with the turn and parked like any ordinary turn.
            supervised_tool_plan_with(&fixture, |request| {
                request.reasoning_summary = crate::ModelReasoningSummaryRequest::Auto {
                    maximum_bytes: 4_096,
                };
            }),
            session_plan,
            provider_sessions.clone(),
            None,
        )
        .await
        .expect("retained supervised provider turn should normalize");
    assert!(provider_result.provider_session_claim().is_some());
    let first_lease = lease_state.lock().await.clone();
    let route = AiToolResultEgressRoute::new(
        "mock-profile",
        "local-mock",
        AiDestinationTrust::Local,
        "continue_supervised_tool_result",
        "none",
        "egress-v1",
    )
    .expect("supervised result route should validate");
    let checkpoint_service = Arc::new(OrmAiCoordinatorCheckpointService::new(
        fixture.run_service.clone(),
        Arc::new(Resolver(fixture.principal.clone())),
        Arc::new(AllowAccess),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
        Arc::new(TestRuleResolver::default()),
        Arc::new(SystemClock),
        AiCoordinatorCheckpointLimits::new(256 * 1024, Duration::minutes(5))
            .expect("checkpoint limits should validate"),
    ));
    let mut guard = AiAgentLoopGuard::new(
        &first_lease,
        AiAgentLoopLimits::new(4, 4).expect("loop limits should validate"),
    );
    assert!(matches!(
        guard
            .observe_provider_turn(&provider_result)
            .expect("provider turn should bind"),
        AiAgentLoopTurn::ToolCalls { call_count: 1, .. }
    ));
    let (rules, usage) = test_rule_checkpoint(&fixture.scope, &[&provider_result], 0);
    let checkpointed = checkpoint_service
        .persist_provider_turn(
            &first_lease,
            &provider_result,
            &fixture.scope,
            "parked-ordinary-test",
            &route,
            &rules,
            usage,
            guard.provider_turns(),
            guard.total_tool_calls(),
        )
        .await
        .expect("provider turn should be protected before approval parking");
    let approval_service = OrmAiApprovalService::new(
        fixture.database.clone(),
        fixture.run_service.clone(),
        Arc::new(Resolver(fixture.principal.clone())),
        Arc::new(AllowApprovals),
        Arc::new(fixture.runtime.tool_catalog().clone()),
        agql_auth::RecentMfaPolicy {
            maximum_age: Duration::minutes(5),
            clock_skew: Duration::seconds(30),
            allowed_amr: Vec::new(),
            allowed_acr: Vec::new(),
            required_amr: Vec::new(),
            required_context: None,
            match_mode: agql_auth::AssuranceMatchMode::All,
        },
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
        Arc::new(SystemClock),
    );
    let consequential = Arc::new(
        OrmAiConsequentialToolCallService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            approval_service.clone(),
            Arc::new(PreviewBuilder),
            fixture.audit.clone(),
            Arc::new(SystemClock),
            AiApplicationToolCallLimits::new(
                8_192,
                16_384,
                4,
                4,
                Duration::seconds(30),
                Duration::seconds(10),
            )
            .expect("test tool limits should validate"),
        )
        .with_provider_session_service(provider_sessions.clone()),
    );
    let context = AiApplicationToolCallContext::new(
        0,
        0,
        fixture.scope.clone(),
        "parked-ordinary-test",
        provider_result.budget_reservation_id().0.to_string(),
    )
    .expect("supervised context should validate");
    let requested = consequential
        .request_approval(
            &checkpointed,
            &provider_result,
            context,
            OffsetDateTime::now_utc() + Duration::minutes(5),
            false,
        )
        .await
        .expect("supervised call should park for approval");

    // The first worker parked the provider session and gave up its attempt.
    let parked_run = AiRunRecord::find_by_id(&fixture.database, &first_lease.run_id().0)
        .await
        .expect("run lookup should succeed")
        .expect("run should exist");
    assert_eq!(parked_run.state, AiRunState::WaitingApproval.as_str());
    assert_eq!(
        parked_run.error_code.as_deref(),
        Some("approval_wait_parked")
    );
    assert!(parked_run.attempt_id.is_none() && parked_run.lease_owner.is_none());
    assert!(
        AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &requested.tool_call_id().0)
            .await
            .expect("candidate lookup should succeed")
            .is_none(),
        "the turn is an ordinary one"
    );

    let pending = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
        .await
        .expect("approval lookup should succeed")
        .expect("approval should exist");
    approval_service
        .decide_approval(
            &fixture.principal,
            DecideAiApprovalInput {
                id: requested.approval_id().0,
                decision: AiApprovalDecision::Approve,
                expected_version: pending.row_version,
            },
        )
        .await
        .expect("human approval should persist");
    let claimed = fixture
        .run_service
        .claim_next_approved("second-worker")
        .await
        .expect("approved-wait claim should stay safe")
        .expect("approved parked wait should be claimable");
    assert!(claimed.lease().lease_generation() > first_lease.lease_generation());
    assert_ne!(claimed.lease().attempt_id(), first_lease.attempt_id());
    assert!(
        fixture
            .run_service
            .claim_next_approved("third-worker")
            .await
            .expect("a second approved-wait claim should stay safe")
            .is_none(),
        "the approval is claimed once"
    );

    if ending == Ending::RefusesUncommittedReservation {
        let reservation = crate::persistence::AiBudgetReservationRecord::find_by_id(
            &fixture.database,
            &provider_result.budget_reservation_id().0,
        )
        .await
        .expect("reservation lookup should succeed")
        .expect("reservation should exist");
        for (response, parked) in [
            (provider_result.provider_response_id(), true),
            (Some("an-earlier-response"), false),
            (None, false),
        ] {
            let reservation = reservation.clone();
            let response = response.map(str::to_owned);
            let label = response.clone();
            let run_id = first_lease.run_id().0;
            let proven = fixture
                .database
                .transaction(TransactionMode::Default, move |tx| {
                    Box::pin(async move {
                        crate::orm_runs::reservation_parked_for_approval(
                            tx,
                            run_id,
                            &reservation,
                            response.as_deref(),
                        )
                        .await
                    })
                })
                .await
                .expect("the parking outcome should be readable");
            assert_eq!(proven, Some(parked), "response {label:?}");
        }
        crate::seeded_rows::execute(
            &fixture.database,
            &format!(
                "UPDATE graphql_orm_ai_budget_reservations SET state = 'reserved', \
                 actual_runs = NULL, reconciled_at = NULL WHERE id = '{}'",
                provider_result.budget_reservation_id().0
            ),
        )
        .await;
        let refused = consequential
            .execute_approved(
                claimed.lease(),
                requested.approval_id(),
                requested.tool_call_id(),
                route.clone(),
            )
            .await;
        assert!(
            matches!(refused, Err(AiError::Conflict)),
            "an unproven reservation is refused: {:?}",
            refused.map(|_| ())
        );
        let approval = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
            .await
            .expect("approval lookup should succeed")
            .expect("approval should exist");
        assert_eq!(approval.state, "resume_claimed");
        assert_eq!(approval.consumed_uses, 0);
        let call = AiToolCallRecord::find_by_id(&fixture.database, &requested.tool_call_id().0)
            .await
            .expect("call lookup should succeed")
            .expect("call should exist");
        assert_eq!(call.state, "waiting_approval");
        assert_eq!(fixture.mock.request_count(), 1);
        return;
    }

    let resume = OrmAiSupervisedResumeService::new(
        fixture.run_service.clone(),
        checkpoint_service.clone(),
        consequential,
    );
    let outcome = resume
        .execute_claimed(&claimed)
        .await
        .expect("the parked approved turn should resume");
    let protected = outcome
        .checkpointed()
        .expect("continuation should be durably protected");
    assert_eq!(outcome.tool_call_id(), requested.tool_call_id());
    assert_eq!(protected.provider_turns(), 1);
    assert_eq!(protected.total_tool_calls(), 1);
    assert_eq!(
        protected.lease().lease_generation(),
        claimed.lease().lease_generation()
    );
    assert_eq!(fixture.mock.request_count(), 1);
    let approval = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
        .await
        .expect("approval lookup should succeed")
        .expect("approval should exist");
    assert_eq!(approval.state, "consumed");
    assert_eq!(approval.consumed_uses, 1);
    let call = AiToolCallRecord::find_by_id(&fixture.database, &requested.tool_call_id().0)
        .await
        .expect("tool lookup should succeed")
        .expect("tool should exist");
    assert_eq!(call.state, "completed");
    assert_eq!(
        AiRunRecord::find_by_id(&fixture.database, &first_lease.run_id().0)
            .await
            .expect("run lookup should succeed")
            .expect("run should exist")
            .effect_free_generation,
        Some(0)
    );
    // The claim cannot run the approved action again.
    assert!(resume.execute_claimed(&claimed).await.is_err());
    assert_eq!(
        AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
            .await
            .expect("approval lookup should succeed")
            .expect("approval should exist")
            .consumed_uses,
        1
    );

    // The next provider turn adopts the batch and takes the parked provider
    // session back.
    let adopting = if recover_before_adoption {
        expire_lease(&fixture, protected.lease()).await;
        let recovery = fixture
            .run_service
            .recover_expired_leases()
            .await
            .expect("recovery should requeue the saved result");
        assert_eq!(recovery.recovery_required, 0);
        assert_eq!(recovery.checkpoint_requeued, 1);
        let replacement = fixture
            .run_service
            .claim_next("third-worker")
            .await
            .expect("replacement claim should succeed")
            .expect("the saved result should be eligible");
        assert_eq!(
            replacement.lease_generation(),
            protected.lease().lease_generation() + 1
        );
        fixture
            .run_service
            .start(&replacement)
            .await
            .expect("replacement claim should start")
    } else {
        protected.lease().clone()
    };
    let adopted = checkpoint_service
        .adopt_supervised_tool_batch(&adopting)
        .await
        .expect("supervised checkpoint should revalidate")
        .expect("supervised checkpoint should be adoptable");
    assert_eq!(adopted.approval_id(), requested.approval_id());
    assert_eq!(adopted.tool_call_id(), requested.tool_call_id());
    let consumed = checkpoint_service
        .consume_supervised_before_provider(&adopting, &adopted)
        .await
        .expect("supervised checkpoint should consume once");
    assert!(consumed.latest_checkpoint_id().is_none());
    let session_claim = provider_sessions
        .reclaim_after_wait(&consumed)
        .await
        .expect("the parked provider session should be taken back");
    assert_eq!(session_claim.attempt_id(), consumed.attempt_id());
    assert_eq!(fixture.mock.request_count(), 1);
}

async fn expire_lease(fixture: &Fixture, lease: &AiRunLease) {
    let run_id = lease.run_id();
    fixture
        .database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                let run = tx
                    .find_by_id::<AiRunRecord>(&run_id.0)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                let outcome = tx
                    .compare_and_swap::<AiRunRecord>(
                        &run.id,
                        run.row_version,
                        AiRunRecordWhereInput::default(),
                        UpdateAiRunRecordInput {
                            lease_expires_at: Some(Some(0)),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                }
                Ok(())
            })
        })
        .await
        .expect("the lease should expire");
}
