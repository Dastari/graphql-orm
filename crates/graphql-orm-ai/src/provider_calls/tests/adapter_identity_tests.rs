//! Several local harnesses in one runtime: exact routing, refused ambiguity,
//! and retained sessions that stay with their adapter.

use super::*;

const FIRST: &str = "harness-first";
const SECOND: &str = "harness-second";

fn harness_id(profile_id: &str) -> ProviderAdapterId {
    ProviderAdapterId::for_profile(ProviderKind::LocalHarness, profile_id)
        .expect("test adapter profile should validate")
}

/// A network-free local harness that answers every turn.
fn harness(profile_id: &str) -> MockProvider {
    MockProvider::new(vec![
        ProviderEvent::ResponseStarted { response_id: None },
        ProviderEvent::TextDelta {
            text: format!("answer of {profile_id}"),
        },
        ProviderEvent::Usage {
            input_tokens: 8,
            output_tokens: 3,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted { response_id: None },
    ])
    .with_adapter_id(harness_id(profile_id))
    .with_provider_session_cursor(
        AiProviderSessionCursor::new("mock.thread", format!("{profile_id}-thread"))
            .expect("test cursor should validate"),
    )
}

fn base_builder(fixture: &Fixture) -> AiRuntimeBuilder {
    AiRuntime::builder()
        .principal_resolver(Arc::new(Resolver(fixture.principal.clone())))
        .access_policy(Arc::new(AllowAccess))
        .tool_authorization_policy(Arc::new(AllowTools(Arc::new(AtomicUsize::new(1)))))
        .request_context_factory(Arc::new(ContextFactory))
        .graphql_executor(Arc::new(Executor {
            refusal: Arc::new(AtomicUsize::new(0)),
            fail: Arc::new(AtomicBool::new(false)),
            completed: Arc::new(AtomicUsize::new(0)),
        }))
        .graphql_targets(GraphqlExecutionTargetRegistry::new())
        .egress_policy(Arc::new(AllowEgress))
        .deployment_egress(AiDeploymentEgressBoundary {
            allowed_destination_trust: [AiDestinationTrust::ManagedProvider].into_iter().collect(),
            allowed_capabilities: [AiEgressCapability::ModelInference].into_iter().collect(),
            maximum_classification: DataClassification::Internal,
            maximum_bytes: 16_384,
            maximum_attachments: 0,
        })
        .maximum_tool_maturity(ToolMaturity::ReadOnly)
        .secret_store(Arc::new(EnvironmentSecretStore::new()))
        .content_protection_policy_resolver(Arc::new(ProtectionPolicy))
        .content_protector(Arc::new(DatabaseManagedContentProtector))
}

/// Starts one runtime, as a process start does, with these adapters.
async fn start_runtime(fixture: &Fixture, adapters: &[&MockProvider]) -> Arc<AiRuntime> {
    let runtime = adapters
        .iter()
        .try_fold(base_builder(fixture), |builder, adapter| {
            builder.provider(Arc::new((*adapter).clone()))
        })
        .expect("distinct harness profiles should register")
        .build()
        .expect("test runtime should build");
    runtime
        .start_gate()
        .open(&crate::orm_runtime_recovery::open_test_epoch(&fixture.database).await)
        .expect("test runtime should open");
    Arc::new(runtime)
}

/// The run's frozen selection, or none for a run that predates selections.
struct RunSelection(Option<AiSessionExecutionSelection>);

#[async_trait]
impl crate::AiRunExecutionSelectionReader for RunSelection {
    async fn selection_for_run(
        &self,
        _: &AiRunLease,
    ) -> Result<AiSessionExecutionSelection, AiError> {
        self.0.clone().ok_or(AiError::SessionExecutionUnbound)
    }
}

fn selection(profile_id: &str) -> AiSessionExecutionSelection {
    AiSessionExecutionSelection::new(
        ProviderKind::LocalHarness,
        profile_id,
        "mock-model",
        ModelReasoningEffort::Low,
    )
    .expect("selection should validate")
}

fn bare_executor(fixture: &Fixture, runtime: Arc<AiRuntime>) -> AiProviderCallExecutor {
    AiProviderCallExecutor::new(
        runtime,
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024).expect("provider limits should validate"),
    )
}

/// An executor for runs without a selection, which are not compared.
fn executor(fixture: &Fixture, runtime: Arc<AiRuntime>) -> AiProviderCallExecutor {
    bare_executor(fixture, runtime)
        .with_context_compaction_selection_reader(Arc::new(RunSelection(None)))
}

/// The ordinary test plan, addressed to one local-harness profile.
fn harness_plan(fixture: &Fixture, profile_id: &str, turn: u8) -> AiProviderCallPlan {
    let base = plan(fixture);
    let mut budget = base.budget.clone();
    budget.provider_kind = ProviderKind::LocalHarness;
    budget.idempotency_key = format!("provider:{}:{turn}", fixture.lease.attempt_id());
    let mut manifests = base.transfers.clone();
    for manifest in &mut manifests {
        manifest.provider_kind = ProviderKind::LocalHarness.as_str().to_owned();
        manifest.provider_profile_id = profile_id.to_owned();
    }
    AiProviderCallPlan::new(
        ProviderKind::LocalHarness,
        base.request.clone(),
        budget,
        manifests,
        "adapter-identity-test",
    )
    .expect("harness plan should validate")
}

fn assert_answer_of(result: &AiProviderCallResult, profile_id: &str) {
    let expected = format!("answer of {profile_id}");
    assert!(
        result
            .events()
            .iter()
            .any(|event| matches!(event, ProviderEvent::TextDelta { text } if *text == expected))
    );
}

fn session_plan(profile_id: &str) -> AiProviderSessionTurnPlan {
    AiProviderSessionTurnPlan::new(
        AiProviderSessionDescriptor::new(
            ProviderKind::LocalHarness,
            profile_id,
            "mock-model",
            "a".repeat(64),
            "mock-retained/v1",
            "b".repeat(64),
        )
        .expect("descriptor should validate"),
        "d".repeat(64),
    )
    .expect("session plan should validate")
}

fn session_service(fixture: &Fixture) -> Arc<OrmAiProviderSessionService> {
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
        .expect("provider-session service should validate"),
    )
}

async fn insert_input_message(fixture: &Fixture) {
    let session = AiSessionRecord::find_by_id(&fixture.database, &fixture.lease.session_id().0)
        .await
        .expect("session lookup should succeed")
        .expect("session should exist");
    let update = AiSessionRecord::compare_and_swap(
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
    .expect("session watermark update should succeed");
    assert!(matches!(update, ConditionalUpdateOutcome::Updated(_)));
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

async fn binding(fixture: &Fixture) -> crate::orm_provider_session::AiProviderSessionBindingRecord {
    let mut bindings = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<crate::orm_provider_session::AiProviderSessionBindingRecord>()
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("provider-session binding query should succeed");
    assert_eq!(bindings.len(), 1);
    bindings.remove(0)
}

/// A session that the first harness bound, at rest between two turns.
async fn session_of_first_harness() -> Fixture {
    let fixture = fixture(Vec::new()).await;
    insert_input_message(&fixture).await;
    let first = harness(FIRST);
    let second = harness(SECOND);
    let runtime = start_runtime(&fixture, &[&first, &second]).await;
    executor(&fixture, runtime)
        .execute_with_provider_session(
            Arc::new(Mutex::new(fixture.lease.clone())),
            harness_plan(&fixture, FIRST, 1),
            session_plan(FIRST),
            session_service(&fixture),
            None,
        )
        .await
        .expect("initial retained turn should succeed");
    assert_eq!(
        first.provider_session_activations(),
        vec![AiProviderSessionActivation::NewlyBoundEmpty]
    );
    assert_eq!(second.request_count(), 0);

    // Releases the claim as a committed turn does. The same test message then
    // stands for the next turn, so the committed position stays before it.
    let record = binding(&fixture).await;
    assert_eq!(record.provider_profile_id, FIRST);
    crate::orm_provider_session::AiProviderSessionBindingRecord::update_by_id(
        &fixture.database,
        &record.id,
        crate::orm_provider_session::UpdateAiProviderSessionBindingRecordInput {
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
    .expect("binding should rest");
    fixture
}

#[tokio::test]
async fn two_local_harnesses_share_one_runtime_and_each_gets_only_its_own_turns() {
    let fixture = fixture(Vec::new()).await;
    let first = harness(FIRST);
    let second = harness(SECOND);
    let runtime = start_runtime(&fixture, &[&first, &second]).await;
    assert_eq!(
        runtime.provider_adapters().cloned().collect::<Vec<_>>(),
        vec![harness_id(FIRST), harness_id(SECOND)]
    );
    let executor = executor(&fixture, runtime);
    for (profile_id, counts) in [(SECOND, [0, 1]), (FIRST, [1, 1])] {
        let turn = u8::try_from(first.request_count() + second.request_count() + 1)
            .expect("test turn should fit");
        let result = executor
            .execute(&fixture.lease, harness_plan(&fixture, profile_id, turn))
            .await
            .expect("harness turn should succeed");
        assert_answer_of(&result, profile_id);
        assert_eq!([first.request_count(), second.request_count()], counts);
    }
}

#[tokio::test]
async fn unknown_harness_profile_is_refused_without_reservation_or_fallback() {
    let fixture = fixture(Vec::new()).await;
    let first = harness(FIRST);
    let second = harness(SECOND);
    for adapters in [vec![&first], vec![&first, &second]] {
        let runtime = start_runtime(&fixture, &adapters).await;
        assert!(
            runtime
                .provider_adapter(&ProviderKind::LocalHarness, "harness-retired")
                .is_none()
        );
        let error = executor(&fixture, runtime)
            .execute(&fixture.lease, harness_plan(&fixture, "harness-retired", 1))
            .await
            .expect_err("an unknown profile must not reach another harness");
        assert!(matches!(error, AiError::PreTransportProviderFailed));
    }
    assert_eq!([first.request_count(), second.request_count()], [0, 0]);
    assert_eq!(reservation_count(&fixture.database).await, 0);
}

#[tokio::test]
async fn ambiguous_adapter_registrations_and_routes_are_refused() {
    let fixture = fixture(Vec::new()).await;
    let with = |adapters: Vec<MockProvider>| {
        adapters
            .into_iter()
            .try_fold(base_builder(&fixture), |builder, adapter| {
                builder.provider(Arc::new(adapter))
            })
    };
    let kind_wide = || MockProvider::new(Vec::new()).with_kind(ProviderKind::LocalHarness);
    // One identity has one adapter.
    assert!(matches!(
        with(vec![harness(FIRST), harness(FIRST)]),
        Err(AiError::AlreadyExists(_))
    ));
    // A kind-wide adapter would answer for the profile-bound one, in either order.
    assert!(matches!(
        with(vec![kind_wide(), harness(FIRST)]),
        Err(AiError::InvalidConfiguration(_))
    ));
    assert!(matches!(
        with(vec![harness(FIRST), kind_wide()]),
        Err(AiError::InvalidConfiguration(_))
    ));

    let selection = |profile_id: &str| {
        AiSessionExecutionSelection::new(
            ProviderKind::LocalHarness,
            profile_id,
            "mock-model",
            ModelReasoningEffort::Low,
        )
        .expect("selection should validate")
    };
    let both = || with(vec![harness(FIRST), harness(SECOND)]).expect("two harnesses");
    let runtime = both()
        .execution_route("fast", harness_id(SECOND))
        .and_then(|builder| builder.execution_route("careful", harness_id(FIRST)))
        .and_then(AiRuntimeBuilder::build)
        .expect("explicit routes should build");
    for (profile_id, adapter) in [
        ("fast", Some(harness_id(SECOND))),
        ("careful", Some(harness_id(FIRST))),
        (FIRST, Some(harness_id(FIRST))),
        ("unrouted", None),
    ] {
        assert_eq!(
            runtime.provider_adapter_for_selection(&selection(profile_id)),
            adapter.as_ref()
        );
    }
    // A routing name is no provider profile: a manifest cannot use it.
    assert!(
        runtime
            .provider_adapter(&ProviderKind::LocalHarness, "fast")
            .is_none()
    );

    // One name, two adapters.
    assert!(matches!(
        both()
            .execution_route("fast", harness_id(FIRST))
            .and_then(|builder| builder.execution_route("fast", harness_id(SECOND))),
        Err(AiError::AlreadyExists(_))
    ));
    // The name of one harness cannot lead to the other one.
    assert!(matches!(
        both()
            .execution_route(FIRST, harness_id(SECOND))
            .and_then(AiRuntimeBuilder::build),
        Err(AiError::InvalidConfiguration(_))
    ));
    // A route needs its adapter.
    assert!(matches!(
        both()
            .execution_route("gone", harness_id("harness-retired"))
            .and_then(AiRuntimeBuilder::build),
        Err(AiError::InvalidConfiguration(_))
    ));
}

#[tokio::test]
async fn tool_calls_need_the_harness_that_the_session_selected() {
    let fixture = fixture(Vec::new()).await;
    let build = |profiles: &[&str]| {
        profiles
            .iter()
            .try_fold(base_builder(&fixture), |builder, profile_id| {
                builder.provider(Arc::new(harness(profile_id)))
            })
            .expect("distinct harness profiles should register")
    };
    let both = build(&[FIRST, SECOND])
        .execution_route("fast", harness_id(SECOND))
        .and_then(AiRuntimeBuilder::build)
        .expect("explicit route should build");
    both.start_gate()
        .open(&crate::orm_runtime_recovery::open_test_epoch(&fixture.database).await)
        .expect("test runtime should open");
    let both = Arc::new(both);
    let result = executor(&fixture, both.clone())
        .execute(&fixture.lease, harness_plan(&fixture, SECOND, 1))
        .await
        .expect("harness turn should succeed");
    let selection = |profile_id: &str| {
        selection(profile_id)
            .encode()
            .expect("selection should encode")
    };
    for profile_id in [SECOND, "fast"] {
        both.require_selected_adapter(Some(&selection(profile_id)), &result)
            .expect("the selected harness made the call");
    }
    for profile_id in [FIRST, "unrouted"] {
        assert!(matches!(
            both.require_selected_adapter(Some(&selection(profile_id)), &result),
            Err(AiError::Conflict)
        ));
    }
    both.require_selected_adapter(None, &result)
        .expect("a session without a selection is not narrowed");
    // With one harness a routing name without a route stays valid.
    build(&[SECOND])
        .build()
        .expect("one harness should build")
        .require_selected_adapter(Some(&selection("unrouted")), &result)
        .expect("there is no second harness");
}

#[tokio::test]
async fn turns_need_the_harness_that_the_run_selected() {
    let fixture = fixture(Vec::new()).await;
    let first = harness(FIRST);
    let second = harness(SECOND);
    let runtime = base_builder(&fixture)
        .provider(Arc::new(first.clone()))
        .and_then(|builder| builder.provider(Arc::new(second.clone())))
        .and_then(|builder| builder.execution_route("fast", harness_id(SECOND)))
        .and_then(AiRuntimeBuilder::build)
        .expect("explicit route should build");
    runtime
        .start_gate()
        .open(&crate::orm_runtime_recovery::open_test_epoch(&fixture.database).await)
        .expect("test runtime should open");
    let runtime = Arc::new(runtime);
    let pinned = |profile_id: &str| {
        bare_executor(&fixture, runtime.clone()).with_context_compaction_selection_reader(Arc::new(
            RunSelection(Some(selection(profile_id))),
        ))
    };
    // The run is pinned to `fast`, which routes to the second harness. A plan
    // for the first one, from a stale route or a planner fault, is refused
    // before anything is reserved or sent.
    for (executor, plan_profile) in [
        (pinned("fast"), FIRST),
        (pinned(SECOND), FIRST),
        (pinned(FIRST), SECOND),
        (pinned("unrouted"), SECOND),
    ] {
        let error = executor
            .execute(&fixture.lease, harness_plan(&fixture, plan_profile, 1))
            .await
            .expect_err("a turn for another harness than the selected one is refused");
        assert!(matches!(error, AiError::PreTransportProviderFailed));
    }
    // Without a reader the selection is unknown, so the turn is refused too.
    let error = bare_executor(&fixture, runtime.clone())
        .execute(&fixture.lease, harness_plan(&fixture, SECOND, 1))
        .await
        .expect_err("the selection must be readable with several harnesses");
    // Refused as not started, never as an uncertain turn.
    assert!(matches!(error, AiError::PreTransportProviderFailed));
    assert_eq!([first.request_count(), second.request_count()], [0, 0]);
    assert_eq!(reservation_count(&fixture.database).await, 0);

    let result = pinned("fast")
        .execute(&fixture.lease, harness_plan(&fixture, SECOND, 1))
        .await
        .expect("the selected harness runs the turn");
    assert_answer_of(&result, SECOND);
    assert_eq!([first.request_count(), second.request_count()], [0, 1]);

    // With one harness of the kind there is nothing to confuse, and no reader
    // is needed.
    let single = start_runtime(&fixture, &[&first]).await;
    let result = bare_executor(&fixture, single)
        .execute(&fixture.lease, harness_plan(&fixture, FIRST, 2))
        .await
        .expect("one harness needs no selection");
    assert_answer_of(&result, FIRST);
}

async fn binding_count(fixture: &Fixture) -> usize {
    fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<crate::orm_provider_session::AiProviderSessionBindingRecord>()
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("provider-session binding query should succeed")
        .len()
}

#[tokio::test]
async fn a_retained_turn_for_another_harness_creates_no_session() {
    let fixture = fixture(Vec::new()).await;
    insert_input_message(&fixture).await;
    let first = harness(FIRST);
    let second = harness(SECOND);
    let runtime = base_builder(&fixture)
        .provider(Arc::new(first.clone()))
        .and_then(|builder| builder.provider(Arc::new(second.clone())))
        .and_then(|builder| builder.execution_route("fast", harness_id(SECOND)))
        .and_then(AiRuntimeBuilder::build)
        .expect("explicit route should build");
    runtime
        .start_gate()
        .open(&crate::orm_runtime_recovery::open_test_epoch(&fixture.database).await)
        .expect("test runtime should open");
    let runtime = Arc::new(runtime);
    // The run is pinned to `fast`, the second harness; the plan names the
    // first. And a runtime without a reader cannot know the selection.
    for (executor, profile_id) in [
        (
            bare_executor(&fixture, runtime.clone()).with_context_compaction_selection_reader(
                Arc::new(RunSelection(Some(selection("fast")))),
            ),
            FIRST,
        ),
        (bare_executor(&fixture, runtime.clone()), SECOND),
    ] {
        let error = executor
            .execute_with_provider_session(
                Arc::new(Mutex::new(fixture.lease.clone())),
                harness_plan(&fixture, profile_id, 1),
                session_plan(profile_id),
                session_service(&fixture),
                None,
            )
            .await
            .expect_err("the turn is refused before a session exists");
        assert!(
            matches!(error, AiError::PreTransportProviderFailed),
            "{error:?}"
        );
    }
    assert_eq!(binding_count(&fixture).await, 0);
    assert!(first.provider_session_activations().is_empty());
    assert!(second.provider_session_activations().is_empty());
    assert_eq!([first.request_count(), second.request_count()], [0, 0]);
    assert_eq!(reservation_count(&fixture.database).await, 0);
}

#[tokio::test]
async fn a_retained_turn_for_an_unregistered_adapter_creates_no_session_and_is_retryable() {
    struct RecordingFailureSink(std::sync::Mutex<Vec<AiProviderFailureCategory>>);

    impl AiProviderFailureDiagnosticSink for RecordingFailureSink {
        fn record(&self, category: AiProviderFailureCategory) {
            self.0
                .lock()
                .expect("diagnostic sink lock should not be poisoned")
                .push(category);
        }
    }

    let fixture = fixture(Vec::new()).await;
    insert_input_message(&fixture).await;
    let first = harness(FIRST);
    let second = harness(SECOND);
    for adapters in [vec![&first], vec![&first, &second]] {
        let runtime = start_runtime(&fixture, &adapters).await;
        let diagnostics = Arc::new(RecordingFailureSink(std::sync::Mutex::new(Vec::new())));
        let error = executor(&fixture, runtime)
            .with_failure_diagnostic_sink(diagnostics.clone())
            .execute_with_provider_session(
                Arc::new(Mutex::new(fixture.lease.clone())),
                harness_plan(&fixture, "harness-retired", 1),
                session_plan("harness-retired"),
                session_service(&fixture),
                None,
            )
            .await
            .expect_err("an unregistered adapter must fail before session creation");
        assert!(
            matches!(error, AiError::PreTransportProviderFailed),
            "{error:?}"
        );
        assert_eq!(
            *diagnostics
                .0
                .lock()
                .expect("diagnostic sink lock should not be poisoned"),
            vec![ProviderError::UnknownAdapter.safe_category()]
        );
        assert!(matches!(
            crate::orm_coordinator::classify_provider_turn_failure(&error),
            crate::orm_coordinator::ProviderTurnFailure::PreTransportProvider
        ));
        assert!(matches!(
            crate::orm_supervised_coordinator::classify_supervised_turn_failure(&error),
            crate::orm_supervised_coordinator::SupervisedProviderTurnFailure::PreTransportProvider
        ));
    }
    assert_eq!(binding_count(&fixture).await, 0);
    assert!(first.provider_session_activations().is_empty());
    assert!(second.provider_session_activations().is_empty());
    assert_eq!([first.request_count(), second.request_count()], [0, 0]);
    assert_eq!(reservation_count(&fixture.database).await, 0);
}

#[tokio::test]
async fn retained_session_returns_to_its_own_harness_after_a_restart() {
    let fixture = session_of_first_harness().await;
    // A new process registers the same adapters in another order.
    let first = harness(FIRST);
    let second = harness(SECOND);
    let runtime = start_runtime(&fixture, &[&second, &first]).await;
    let result = executor(&fixture, runtime)
        .execute_with_provider_session(
            Arc::new(Mutex::new(fixture.lease.clone())),
            harness_plan(&fixture, FIRST, 2),
            session_plan(FIRST),
            session_service(&fixture),
            None,
        )
        .await
        .expect("the owning harness should resume");
    assert_answer_of(&result, FIRST);
    assert_eq!(
        first.provider_session_activations(),
        vec![AiProviderSessionActivation::ExistingRetained]
    );
    assert_eq!(second.request_count(), 0);
}

#[tokio::test]
async fn another_harness_never_continues_a_retained_session() {
    // Both harnesses are present, and then only the other one.
    for both in [true, false] {
        let fixture = session_of_first_harness().await;
        let first = harness(FIRST);
        let second = harness(SECOND);
        let adapters = if both {
            vec![&first, &second]
        } else {
            vec![&second]
        };
        let runtime = start_runtime(&fixture, &adapters).await;
        let error = executor(&fixture, runtime)
            .execute_with_provider_session(
                Arc::new(Mutex::new(fixture.lease.clone())),
                harness_plan(&fixture, SECOND, 2),
                session_plan(SECOND),
                session_service(&fixture),
                None,
            )
            .await
            .expect_err("a foreign session must not resume");
        assert!(matches!(error, AiError::ProviderSessionDeferred));
        assert_eq!([first.request_count(), second.request_count()], [0, 0]);
        // The row still names its owner, which is the one that deletes it.
        let record = binding(&fixture).await;
        assert_eq!(record.provider_profile_id, FIRST);
        assert_eq!(
            record.state,
            AiProviderSessionState::CleanupRequired.as_str()
        );
    }
}

#[tokio::test]
async fn retained_session_of_a_removed_harness_is_not_given_to_the_remaining_one() {
    let fixture = session_of_first_harness().await;
    let second = harness(SECOND);
    let runtime = start_runtime(&fixture, &[&second]).await;
    let error = executor(&fixture, runtime)
        .execute_with_provider_session(
            Arc::new(Mutex::new(fixture.lease.clone())),
            harness_plan(&fixture, FIRST, 2),
            session_plan(FIRST),
            session_service(&fixture),
            None,
        )
        .await
        .expect_err("the owning harness is gone");
    assert!(
        matches!(error, AiError::PreTransportProviderFailed),
        "{error:?}"
    );
    assert_eq!(second.request_count(), 0);
    assert!(second.provider_session_activations().is_empty());
    assert_eq!(reservation_count(&fixture.database).await, 1);
    assert_eq!(binding(&fixture).await.provider_profile_id, FIRST);
}

#[cfg(all(feature = "provider-codex-app-server", feature = "provider-grok-acp"))]
#[tokio::test]
async fn codex_and_grok_register_side_by_side() {
    struct NoCodex;
    #[async_trait]
    impl AiCodexAppServerRunProcessFactory for NoCodex {
        async fn launch(
            &self,
            _: Arc<AiCodexAppServerRegistration>,
        ) -> Result<AiCodexAppServerLaunchedProcess, ProviderError> {
            Err(ProviderError::Unavailable)
        }
    }
    let codex = AiCodexAppServerProvider::new(
        Arc::new(
            AiCodexAppServerRegistration::new(
                "codex-profile",
                "shared-model",
                "a".repeat(64),
                "1.0.0",
                "sandbox-empty",
                AI_CODEX_APP_SERVER_PROTOCOL_V2,
            )
            .expect("registration should validate"),
        ),
        AiCodexAppServerRunPool::new(Arc::new(NoCodex), AiCodexAppServerRunLimits::default()),
    );
    let fixture = fixture(Vec::new()).await;
    let grok_registration = AiGrokAcpRegistration::new(
        "grok-profile".into(),
        "grok-4.7".into(),
        "a".repeat(64),
        "1.0.40".into(),
        "test-wire-only".into(),
        ModelReasoningEffortProfile::new(
            "grok-4.7",
            [ModelReasoningEffort::Low],
            ModelReasoningEffort::Low,
        )
        .expect("effort profile should validate"),
        ModelReasoningEffort::Low,
        "Use authorized tools".into(),
        tool_plan(&fixture).request.tools,
        16_384,
        2_048,
        8,
    )
    .expect("registration should validate");
    let grok = AiGrokAcpProvider::new(
        Arc::new(grok_registration),
        Arc::new(crate::providers::ReferenceWireFactory::default()),
        2,
        std::time::Duration::from_secs(5),
    )
    .expect("provider should validate");
    let identities = [codex.adapter_id(), grok.adapter_id()];
    assert_eq!(
        identities,
        [harness_id("codex-profile"), harness_id("grok-profile")]
    );

    let runtime = base_builder(&fixture)
        .provider(Arc::new(codex))
        .and_then(|builder| builder.provider(Arc::new(grok)))
        .and_then(AiRuntimeBuilder::build)
        .expect("two kinds of local harness should share a runtime");
    assert_eq!(runtime.provider_adapters().count(), 2);
    for identity in &identities {
        let profile_id = identity.profile_id().expect("both are profile-bound");
        assert_eq!(
            runtime.provider_adapter(&ProviderKind::LocalHarness, profile_id),
            Some(identity)
        );
    }
    // The capabilities are those of each adapter, not of the family.
    assert_ne!(
        runtime.provider_capabilities(&identities[0]),
        runtime.provider_capabilities(&identities[1])
    );
}

#[cfg(all(
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code"
))]
#[tokio::test]
async fn codex_grok_and_claude_register_side_by_side() {
    struct NoCodex;
    #[async_trait]
    impl AiCodexAppServerRunProcessFactory for NoCodex {
        async fn launch(
            &self,
            _: Arc<AiCodexAppServerRegistration>,
        ) -> Result<AiCodexAppServerLaunchedProcess, ProviderError> {
            Err(ProviderError::Unavailable)
        }
    }
    let codex = AiCodexAppServerProvider::new(
        Arc::new(
            AiCodexAppServerRegistration::new(
                "codex-profile",
                "shared-model",
                "a".repeat(64),
                "1.0.0",
                "sandbox-empty",
                AI_CODEX_APP_SERVER_PROTOCOL_V2,
            )
            .expect("registration should validate"),
        ),
        AiCodexAppServerRunPool::new(Arc::new(NoCodex), AiCodexAppServerRunLimits::default()),
    );
    let fixture = fixture(Vec::new()).await;
    let tools = tool_plan(&fixture).request.tools;
    let grok_registration = AiGrokAcpRegistration::new(
        "grok-profile".into(),
        "grok-4.7".into(),
        "a".repeat(64),
        "1.0.40".into(),
        "test-wire-only".into(),
        ModelReasoningEffortProfile::new(
            "grok-4.7",
            [ModelReasoningEffort::Low],
            ModelReasoningEffort::Low,
        )
        .expect("effort profile should validate"),
        ModelReasoningEffort::Low,
        "Use authorized tools".into(),
        tools.clone(),
        16_384,
        2_048,
        8,
    )
    .expect("registration should validate");
    let grok = AiGrokAcpProvider::new(
        Arc::new(grok_registration),
        Arc::new(crate::providers::ReferenceWireFactory::default()),
        2,
        std::time::Duration::from_secs(5),
    )
    .expect("provider should validate");

    let claude_registration = AiClaudeCodeRegistration::new(
        "claude-profile".into(),
        "claude-sonnet-4-6".into(),
        "/opt/claude/.local/share/claude/versions/2.1.351".into(),
        "a".repeat(64),
        "2.1.351".into(),
        "test-wire-only".into(),
        ModelReasoningEffortProfile::new(
            "claude-sonnet-4-6",
            [ModelReasoningEffort::Low],
            ModelReasoningEffort::Low,
        )
        .expect("effort profile should validate"),
        ModelReasoningEffort::Low,
        "Use authorized tools".into(),
        tools.clone(),
        AiClaudeCodeLaunchProfile::broker_only_v1(),
        16_384,
        2_048,
        8,
    )
    .expect("claude registration should validate");
    let claude_factory = Arc::new(crate::providers::ClaudeReferenceWireFactory::default());
    claude_factory.admitted.store(true, Ordering::Release);
    let claude = AiClaudeCodeProvider::new(
        Arc::new(claude_registration),
        claude_factory,
        2,
        std::time::Duration::from_secs(5),
    )
    .expect("claude provider should validate");

    let identities = [codex.adapter_id(), grok.adapter_id(), claude.adapter_id()];
    assert_eq!(
        identities,
        [
            harness_id("codex-profile"),
            harness_id("grok-profile"),
            harness_id("claude-profile"),
        ]
    );

    let runtime = base_builder(&fixture)
        .provider(Arc::new(codex))
        .and_then(|builder| builder.provider(Arc::new(grok)))
        .and_then(|builder| builder.provider(Arc::new(claude)))
        .and_then(AiRuntimeBuilder::build)
        .expect("codex, grok, and claude local harnesses should share one runtime");
    assert_eq!(runtime.provider_adapters().count(), 3);
    for identity in &identities {
        let profile_id = identity.profile_id().expect("all three are profile-bound");
        assert_eq!(
            runtime.provider_adapter(&ProviderKind::LocalHarness, profile_id),
            Some(identity)
        );
    }

    // Profile collision is refused at runtime registration.
    let colliding = AiClaudeCodeProvider::new(
        Arc::new(
            AiClaudeCodeRegistration::new(
                "grok-profile".into(),
                "claude-sonnet-4-6".into(),
                "/opt/claude/.local/share/claude/versions/2.1.351".into(),
                "a".repeat(64),
                "2.1.351".into(),
                "test-wire-only".into(),
                ModelReasoningEffortProfile::new(
                    "claude-sonnet-4-6",
                    [ModelReasoningEffort::Low],
                    ModelReasoningEffort::Low,
                )
                .unwrap(),
                ModelReasoningEffort::Low,
                "Use authorized tools".into(),
                tools,
                AiClaudeCodeLaunchProfile::broker_only_v1(),
                16_384,
                2_048,
                8,
            )
            .unwrap(),
        ),
        Arc::new(crate::providers::ClaudeReferenceWireFactory::default()),
        2,
        std::time::Duration::from_secs(5),
    )
    .unwrap();
    let grok_again = AiGrokAcpProvider::new(
        Arc::new(
            AiGrokAcpRegistration::new(
                "grok-profile".into(),
                "grok-4.7".into(),
                "a".repeat(64),
                "1.0.40".into(),
                "test-wire-only".into(),
                ModelReasoningEffortProfile::new(
                    "grok-4.7",
                    [ModelReasoningEffort::Low],
                    ModelReasoningEffort::Low,
                )
                .unwrap(),
                ModelReasoningEffort::Low,
                "Use authorized tools".into(),
                tool_plan(&fixture).request.tools,
                16_384,
                2_048,
                8,
            )
            .unwrap(),
        ),
        Arc::new(crate::providers::ReferenceWireFactory::default()),
        2,
        std::time::Duration::from_secs(5),
    )
    .unwrap();
    let collision = base_builder(&fixture)
        .provider(Arc::new(grok_again))
        .and_then(|builder| builder.provider(Arc::new(colliding)));
    assert!(matches!(collision, Err(AiError::AlreadyExists(_))));

    // Route mismatch fails pre-transport with PreTransportProviderFailed.
    let executor = AiProviderCallExecutor::new(
        Arc::new(runtime),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
    );
    let mut bad_route = plan(&fixture);
    bad_route.provider_kind = ProviderKind::LocalHarness;
    bad_route.budget.provider_kind = ProviderKind::LocalHarness;
    bad_route.transfers[0].provider_kind = ProviderKind::LocalHarness.as_str().into();
    bad_route.transfers[0].provider_profile_id = "unregistered-harness-profile".into();
    let error = executor
        .execute(&fixture.lease, bad_route)
        .await
        .expect_err("unknown local-harness profile must fail before transport");
    assert!(matches!(error, AiError::PreTransportProviderFailed));
}

#[cfg(all(
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code",
    feature = "provider-antigravity-acp"
))]
fn coexisting_codex() -> AiCodexAppServerProvider {
    struct NoCodex;
    #[async_trait]
    impl AiCodexAppServerRunProcessFactory for NoCodex {
        async fn launch(
            &self,
            _: Arc<AiCodexAppServerRegistration>,
        ) -> Result<AiCodexAppServerLaunchedProcess, ProviderError> {
            Err(ProviderError::Unavailable)
        }
    }

    AiCodexAppServerProvider::new(
        Arc::new(
            AiCodexAppServerRegistration::new(
                "codex-profile",
                "shared-model",
                "a".repeat(64),
                "1.0.0",
                "sandbox-empty",
                AI_CODEX_APP_SERVER_PROTOCOL_V2,
            )
            .expect("codex registration"),
        ),
        AiCodexAppServerRunPool::new(Arc::new(NoCodex), AiCodexAppServerRunLimits::default()),
    )
}

#[cfg(all(
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code",
    feature = "provider-antigravity-acp"
))]
fn coexisting_grok(tools: Vec<crate::ModelToolDefinition>) -> AiGrokAcpProvider {
    AiGrokAcpProvider::new(
        Arc::new(
            AiGrokAcpRegistration::new(
                "grok-profile".into(),
                "grok-4.7".into(),
                "a".repeat(64),
                "1.0.40".into(),
                "test-wire-only".into(),
                ModelReasoningEffortProfile::new(
                    "grok-4.7",
                    [ModelReasoningEffort::Low],
                    ModelReasoningEffort::Low,
                )
                .unwrap(),
                ModelReasoningEffort::Low,
                "Use authorized tools".into(),
                tools,
                16_384,
                2_048,
                8,
            )
            .unwrap(),
        ),
        Arc::new(crate::providers::ReferenceWireFactory::default()),
        2,
        std::time::Duration::from_secs(5),
    )
    .unwrap()
}

#[cfg(all(
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code",
    feature = "provider-antigravity-acp"
))]
fn coexisting_claude(tools: Vec<crate::ModelToolDefinition>) -> AiClaudeCodeProvider {
    let claude_factory = Arc::new(crate::providers::ClaudeReferenceWireFactory::default());
    claude_factory.admitted.store(true, Ordering::Release);
    AiClaudeCodeProvider::new(
        Arc::new(
            AiClaudeCodeRegistration::new(
                "claude-profile".into(),
                "claude-sonnet-4-6".into(),
                "/opt/claude/.local/share/claude/versions/2.1.351".into(),
                "a".repeat(64),
                "2.1.351".into(),
                "test-wire-only".into(),
                ModelReasoningEffortProfile::new(
                    "claude-sonnet-4-6",
                    [ModelReasoningEffort::Low],
                    ModelReasoningEffort::Low,
                )
                .unwrap(),
                ModelReasoningEffort::Low,
                "Use authorized tools".into(),
                tools,
                AiClaudeCodeLaunchProfile::broker_only_v1(),
                16_384,
                2_048,
                8,
            )
            .unwrap(),
        ),
        claude_factory,
        2,
        std::time::Duration::from_secs(5),
    )
    .unwrap()
}

#[cfg(all(
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code",
    feature = "provider-antigravity-acp"
))]
#[tokio::test]
async fn codex_grok_claude_and_antigravity_coexist_with_exact_routing_and_collision_refusal() {
    let fixture = fixture(Vec::new()).await;
    let tools = tool_plan(&fixture).request.tools;
    let codex = coexisting_codex();
    let grok = coexisting_grok(tools.clone());
    let claude = coexisting_claude(tools);

    let antigravity =
        crate::providers::new_admitted_antigravity_provider_for_coexistence_test("agy_coexist");
    assert_eq!(
        antigravity.adapter_id(),
        harness_id(crate::AI_ANTIGRAVITY_ACP_PROFILE_ID)
    );

    let identities = [
        codex.adapter_id(),
        grok.adapter_id(),
        claude.adapter_id(),
        antigravity.adapter_id(),
    ];

    let runtime = base_builder(&fixture)
        .provider(Arc::new(codex))
        .and_then(|builder| builder.provider(Arc::new(grok)))
        .and_then(|builder| builder.provider(Arc::new(claude)))
        .and_then(|builder| builder.provider(Arc::new(antigravity)))
        .and_then(AiRuntimeBuilder::build)
        .expect("all four local harnesses must coexist cleanly in one runtime");
    assert_eq!(runtime.provider_adapters().count(), 4);
    for identity in &identities {
        let profile_id = identity.profile_id().expect("profile-bound");
        assert_eq!(
            runtime.provider_adapter(&ProviderKind::LocalHarness, profile_id),
            Some(identity)
        );
    }

    // Duplicate acp:antigravity profile registration is refused.
    let dup1 =
        crate::providers::new_admitted_antigravity_provider_for_coexistence_test("agy_coexist_a");
    let dup2 =
        crate::providers::new_admitted_antigravity_provider_for_coexistence_test("agy_coexist_b");
    let duplicate_err = base_builder(&fixture)
        .provider(Arc::new(dup1))
        .and_then(|builder| builder.provider(Arc::new(dup2)));
    assert!(matches!(duplicate_err, Err(AiError::AlreadyExists(_))));

    // Kind-wide LocalHarness beside acp:antigravity is refused.
    let kind_wide = Arc::new(
        MockProvider::new(Vec::new())
            .with_adapter_id(ProviderAdapterId::for_kind(ProviderKind::LocalHarness)),
    );
    let agy_alone =
        crate::providers::new_admitted_antigravity_provider_for_coexistence_test("agy_coexist_c");
    let collision_err = base_builder(&fixture)
        .provider(Arc::new(agy_alone))
        .and_then(|builder| builder.provider(kind_wide));
    assert!(matches!(
        collision_err,
        Err(AiError::InvalidConfiguration(_))
    ));

    // Wrong-profile lookup fails pre-transport with zero fallback.
    let executor = AiProviderCallExecutor::new(
        Arc::new(runtime),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
    );
    let mut bad_route = plan(&fixture);
    bad_route.provider_kind = ProviderKind::LocalHarness;
    bad_route.budget.provider_kind = ProviderKind::LocalHarness;
    bad_route.transfers[0].provider_kind = ProviderKind::LocalHarness.as_str().into();
    bad_route.transfers[0].provider_profile_id =
        format!("{}:other", crate::AI_ANTIGRAVITY_ACP_PROFILE_ID);
    let error = executor
        .execute(&fixture.lease, bad_route)
        .await
        .expect_err("wrong profile must fail before transport");
    assert!(matches!(error, AiError::PreTransportProviderFailed));
}

/// A retained Claude Code profile beside a run-scoped one and the other
/// harnesses: each keeps its own identity, and a deletion reaches only the
/// service of the binding's adapter.
#[cfg(all(
    unix,
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code",
    feature = "provider-antigravity-acp"
))]
#[tokio::test]
async fn retained_claude_sessions_stay_with_their_adapter_beside_other_harnesses() {
    use crate::providers::claude_retained_support::{Behaviour, Factory, PROFILE, storage};
    use crate::{
        AiProviderSessionDeletionRequest, AiProviderSessionDeletionRouter,
        AiProviderSessionDeletionService,
    };

    #[derive(Default)]
    struct Counting(AtomicUsize);
    #[async_trait]
    impl AiProviderSessionDeletionService for Counting {
        async fn delete_or_confirm_absent(
            &self,
            request: &AiProviderSessionDeletionRequest,
        ) -> Result<crate::AiProviderSessionAbsenceProof, ProviderError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(crate::AiProviderSessionAbsenceProof::for_request(
                request,
                OffsetDateTime::now_utc(),
            ))
        }
    }

    let fixture = fixture(Vec::new()).await;
    let tools = tool_plan(&fixture).request.tools;
    let storage = storage();
    let registration = Arc::new(storage.registration());
    let factory = Factory::new(Behaviour::default());
    let retained = AiClaudeCodeProvider::new(
        registration.clone(),
        factory.clone(),
        2,
        std::time::Duration::from_secs(5),
    )
    .expect("a retained profile should be admitted");
    let service = retained
        .deletion_service(Arc::new(SystemClock))
        .expect("a retained profile deletes its sessions");
    let run_scoped = coexisting_claude(tools.clone());
    assert!(run_scoped.deletion_service(Arc::new(SystemClock)).is_err());
    let codex = coexisting_codex();
    let (retained_id, codex_id) = (retained.adapter_id(), codex.adapter_id());
    assert_eq!(retained_id, harness_id(PROFILE));
    assert_ne!(retained_id, run_scoped.adapter_id());

    let runtime = base_builder(&fixture)
        .provider(Arc::new(codex))
        .and_then(|builder| builder.provider(Arc::new(coexisting_grok(tools))))
        .and_then(|builder| builder.provider(Arc::new(run_scoped)))
        .and_then(|builder| builder.provider(Arc::new(retained)))
        .and_then(|builder| {
            builder.provider(Arc::new(
                crate::providers::new_admitted_antigravity_provider_for_coexistence_test(
                    "agy_retained",
                ),
            ))
        })
        .and_then(AiRuntimeBuilder::build)
        .expect("both Claude Code modes must coexist with the other harnesses");
    assert_eq!(runtime.provider_adapters().count(), 5);
    assert_eq!(
        runtime.provider_adapter(&ProviderKind::LocalHarness, PROFILE),
        Some(&retained_id)
    );

    let other = Arc::new(Counting::default());
    let router = AiProviderSessionDeletionRouter::new()
        .with_service(retained_id.clone(), Arc::new(service))
        .and_then(|router| router.with_service(codex_id, other.clone()))
        .expect("one deletion service per adapter");
    let session = storage.seed();
    let kept = storage.seed();
    let request = |profile: &str| {
        AiProviderSessionDeletionRequest::new(
            crate::AiProviderSessionCleanupClaim {
                binding_id: Uuid::new_v4(),
                session_id: crate::AiSessionId::new(),
                scope: fixture.scope.clone(),
                descriptor: AiProviderSessionDescriptor::new(
                    ProviderKind::LocalHarness,
                    profile,
                    registration.model(),
                    registration.session_fingerprint(),
                    registration.protocol_version(),
                    "d".repeat(64),
                )
                .expect("test descriptor should validate"),
                cleanup_worker_id: "cleanup".to_owned(),
                cleanup_generation: 1,
                cleanup_expires_at: OffsetDateTime::now_utc() + Duration::minutes(5),
                row_version: 1,
            },
            AiProviderSessionCursor::new(
                registration.cursor_kind().expect("retained cursor kind"),
                session.to_string(),
            )
            .expect("test cursor should validate"),
        )
    };

    // Another harness's binding never reaches the Claude Code store, even with
    // a cursor that names one of its sessions.
    router
        .delete_or_confirm_absent(&request("codex-profile"))
        .await
        .expect("the Codex service answers its own binding");
    assert_eq!(other.0.load(Ordering::SeqCst), 1);
    for profile in ["claude-profile", "grok-profile"] {
        assert!(matches!(
            router.delete_or_confirm_absent(&request(profile)).await,
            Err(ProviderError::UnknownAdapter)
        ));
    }
    assert!(storage.transcript(session).exists());

    router
        .delete_or_confirm_absent(&request(PROFILE))
        .await
        .expect("the owning service deletes the session");
    assert!(!storage.transcript(session).exists() && !storage.work(session).exists());
    assert!(storage.transcript(kept).exists() && storage.work(kept).exists());
    assert_eq!(other.0.load(Ordering::SeqCst), 1);
    assert_eq!(factory.launch_count(), 0);
    storage.assert_untouched_files();
}
