//! Retained-session creation, resume, isolation and deletion tests.

use std::collections::BTreeSet;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agql_auth::{
    AccessTokenMetadata, AuthPrincipal, AuthUser, PrincipalReference, SessionContext, SystemClock,
};
use futures::StreamExt;
use serde_json::Value;
use uuid::Uuid;

use super::tests_retained_support::{
    Behaviour, Factory, PROFILE, RetainedTransport, Storage, private_dir, private_file, storage,
    unmarked_storage,
};
use super::{
    AiClaudeCodeDeletionService, AiClaudeCodeLaunchProfile, AiClaudeCodeProvider,
    AiClaudeCodeRegistration, AiClaudeCodeRetainedSessions, AiClaudeCodeSessionLaunch,
};
use crate::providers::claude_code_wire::AiClaudeCodeWireProcess;
use crate::providers::claude_code_wire::tests_support::{
    FakeClaudeTransport, GOLDEN_MODEL, GOLDEN_SESSION_ID, golden_registration,
    registration_with_profile,
};
use crate::{
    AiCapabilityDeliveryMode, AiOpenedProviderSession, AiProvider,
    AiProviderCapabilitySessionBinding, AiProviderDispatchOutcome, AiProviderRunBinding,
    AiProviderRunCloseReason, AiProviderSessionCursor, AiProviderSessionDeletionRequest,
    AiProviderSessionDeletionService, AiProviderSessionDescriptor, AiRunId, AiSessionId,
    ModelContinuation, ModelContinuationMode, ModelInputBlock, ModelReasoningEffort,
    ModelReasoningSummaryRequest, ModelRequest, ProviderError, ProviderEvent, ProviderKind,
    ProviderRequestContext,
};

fn provider(
    registration: AiClaudeCodeRegistration,
    factory: &Arc<Factory>,
) -> Arc<AiClaudeCodeProvider> {
    Arc::new(
        AiClaudeCodeProvider::new(
            Arc::new(registration),
            factory.clone(),
            2,
            Duration::from_secs(5),
        )
        .unwrap(),
    )
}

fn principal(name: &str) -> PrincipalReference {
    AuthPrincipal::from(
        AuthUser::new(name.to_owned(), Uuid::from_u128(7))
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                ..AccessTokenMetadata::default()
            }),
    )
    .reference()
}

fn request() -> ModelRequest {
    ModelRequest {
        model: GOLDEN_MODEL.to_owned(),
        instructions: Vec::new(),
        input: vec![ModelInputBlock::Text {
            text: "hello".to_owned(),
        }],
        continuation: None,
        continuation_mode: ModelContinuationMode::ProviderRetained,
        tools: Vec::new(),
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        reasoning_summary: ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: ModelReasoningEffort::Low,
        output_schema: None,
        maximum_output_tokens: Some(128),
    }
}

/// One run of one durable session under one owner.
struct Run {
    session_id: AiSessionId,
    run_id: AiRunId,
    attempt_id: Uuid,
    owner: PrincipalReference,
    binding: AiProviderRunBinding,
}

fn run() -> Run {
    run_for("owner")
}

fn run_for(owner: &str) -> Run {
    let owner = principal(owner);
    let (session_id, run_id, attempt_id) = (AiSessionId::new(), AiRunId::new(), Uuid::new_v4());
    Run {
        binding: AiProviderRunBinding::new(
            session_id,
            run_id,
            attempt_id,
            1,
            crate::provider_run::provider_run_owner_fingerprint(&owner),
        )
        .unwrap(),
        session_id,
        run_id,
        attempt_id,
        owner,
    }
}

fn descriptor(registration: &AiClaudeCodeRegistration) -> AiProviderSessionDescriptor {
    AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        registration.provider_profile_id(),
        registration.model(),
        registration.session_fingerprint(),
        registration.protocol_version(),
        "d".repeat(64),
    )
    .unwrap()
}

impl Run {
    fn session(
        &self,
        descriptor: AiProviderSessionDescriptor,
        cursor: AiProviderSessionCursor,
    ) -> AiOpenedProviderSession {
        AiOpenedProviderSession::new(
            crate::AiProviderSessionClaim {
                binding_id: Uuid::new_v4(),
                session_id: self.session_id,
                run_id: self.run_id,
                attempt_id: self.attempt_id,
                run_lease_generation: 1,
                binding_claim_generation: 1,
                binding_row_version: 1,
                claim_expires_at: time::OffsetDateTime::now_utc() + time::Duration::minutes(1),
                through_message_sequence: 0,
                transcript_fingerprint: "c".repeat(64),
                principal_reference: self.owner.clone(),
                descriptor,
            },
            cursor,
        )
    }

    fn context(&self, session: Option<AiOpenedProviderSession>) -> ProviderRequestContext {
        let request = request();
        let manifest = crate::AiEgressManifest {
            provider_profile_id: PROFILE.to_owned(),
            provider_kind: ProviderKind::LocalHarness.as_str().to_owned(),
            model: request.model.clone(),
            destination: "local-claude".to_owned(),
            destination_trust: crate::AiDestinationTrust::Local,
            capability: crate::AiEgressCapability::ModelInference,
            scope: crate::AiScope::new("project", "test"),
            session_id: Some(self.session_id),
            run_id: Some(self.run_id),
            sources: vec![crate::AiDataSourceRef {
                kind: "message".to_owned(),
                reference: "synthetic".to_owned(),
                classification: crate::DataClassification::Public,
                trust: crate::AiSourceTrust::UserProvided,
            }],
            estimated_bytes: request.conservative_egress_bytes(),
            estimated_tokens: 100,
            attachment_count: 0,
            purpose: "test".to_owned(),
            retention: "none".to_owned(),
            residency: None,
            policy_version: "test".to_owned(),
            consent_reference: None,
        };
        let proof = crate::AiEgressDecision::allow(&manifest, "test", "owner")
            .authorize(&manifest)
            .unwrap();
        let now = time::OffsetDateTime::now_utc();
        let budget = crate::AiBudgetReservation::new_reserved_with_reasoning_effort(
            crate::AiBudgetReservationId::new(),
            self.run_id,
            self.attempt_id,
            1,
            ProviderKind::LocalHarness,
            &request.model,
            request.reasoning_effort,
            "test-pricing-v1",
            crate::AiBudgetAmounts {
                input_tokens: 1_000,
                output_tokens: 1_000,
                runs: 1,
                ..crate::AiBudgetAmounts::default()
            },
            now + time::Duration::hours(1),
        )
        .unwrap()
        .authorize_provider_call_with_reasoning_effort(
            self.run_id,
            self.attempt_id,
            1,
            &ProviderKind::LocalHarness,
            &request.model,
            request.reasoning_effort,
            128,
            0,
            now,
        )
        .unwrap();
        let context = ProviderRequestContext::new(
            self.session_id,
            self.run_id,
            "test",
            budget,
            manifest,
            proof,
        )
        .unwrap()
        .with_run_binding(self.binding)
        .unwrap();
        match session {
            Some(session) => context.with_provider_session(session).unwrap(),
            None => context,
        }
    }
}

fn cursor(
    registration: &AiClaudeCodeRegistration,
    value: impl ToString,
) -> AiProviderSessionCursor {
    AiProviderSessionCursor::new(registration.cursor_kind().unwrap(), value.to_string()).unwrap()
}

async fn finish(outcome: AiProviderDispatchOutcome) -> Result<Vec<ProviderEvent>, ProviderError> {
    match outcome {
        AiProviderDispatchOutcome::Dispatched(stream) => {
            stream.collect::<Vec<_>>().await.into_iter().collect()
        }
        AiProviderDispatchOutcome::RejectedBeforeDispatch(error)
        | AiProviderDispatchOutcome::FailedAfterPossibleDispatch(error) => Err(error),
    }
}

/// Creates a session, binds it, runs its first turn and closes the run.
async fn first_turn(provider: &AiClaudeCodeProvider) -> AiProviderSessionCursor {
    let run = run();
    let descriptor = descriptor(provider.registration());
    let cursor = provider
        .create_empty_session(&run.binding, &descriptor, &request())
        .await
        .unwrap();
    let session = run
        .session(descriptor, cursor.clone())
        .activate_newly_bound_empty(run.binding, &cursor)
        .unwrap();
    let events = finish(
        provider
            .dispatch(request().into(), run.context(Some(session)))
            .await,
    )
    .await
    .unwrap();
    assert!(matches!(
        events.last(),
        Some(ProviderEvent::ResponseCompleted { .. })
    ));
    provider
        .close_run(&run.binding, AiProviderRunCloseReason::Completed)
        .await
        .unwrap();
    cursor
}

async fn resume(
    provider: &AiClaudeCodeProvider,
    run: &Run,
    cursor: &AiProviderSessionCursor,
) -> AiProviderDispatchOutcome {
    let session = run.session(descriptor(provider.registration()), cursor.clone());
    provider
        .dispatch(request().into(), run.context(Some(session)))
        .await
}

fn id_of(cursor: &AiProviderSessionCursor) -> Uuid {
    cursor.expose_to_provider_adapter().parse().unwrap()
}

fn assert_refused_before_dispatch(outcome: AiProviderDispatchOutcome, case: &str) {
    assert!(
        matches!(
            outcome,
            AiProviderDispatchOutcome::RejectedBeforeDispatch(_)
        ),
        "{case} must be refused before dispatch"
    );
}

#[test]
fn storage_registration_accepts_only_exact_separate_roots() {
    let digest = "e".repeat(64);
    let valid = |config: &str, working: &str| {
        AiClaudeCodeRetainedSessions::new(config, working, &digest).is_ok()
    };
    assert!(valid("/srv/claude/config", "/srv/claude/work"));
    assert!(valid("/srv/claude", "/srv/claude-work"));
    for bad in [
        "",
        "/",
        "relative/path",
        "/srv/claude/",
        "/srv//claude",
        "/srv/./claude",
        "/srv/../claude",
        "/srv/cla ude",
        "/srv/cläude",
        "/srv/claude\n",
    ] {
        assert!(!valid(bad, "/srv/work"), "{bad:?}");
        assert!(!valid("/srv/config", bad), "{bad:?}");
    }
    assert!(!valid("/srv/claude", "/srv/claude"));
    assert!(!valid("/srv/claude", "/srv/claude/work"));
    assert!(!valid("/srv/work/config", "/srv/work"));
    // `<root>/<uuid>` must stay within the 200 bytes mapped without a hash.
    let longest = format!("/{}", "w".repeat(162));
    assert!(valid("/srv/config", &longest));
    assert!(!valid("/srv/config", &format!("{longest}w")));
    for bad in ["", "E", &"E".repeat(64)] {
        assert!(AiClaudeCodeRetainedSessions::new("/srv/config", "/srv/work", bad).is_err());
    }

    let namespaces = [
        ("/srv/a", "/srv/b", "e"),
        ("/srv/c", "/srv/b", "e"),
        ("/srv/a", "/srv/c", "e"),
        ("/srv/a", "/srv/b", "f"),
    ]
    .map(|(config, working, digit)| {
        AiClaudeCodeRetainedSessions::new(config, working, digit.repeat(64))
            .unwrap()
            .namespace()
            .to_owned()
    });
    assert_eq!(namespaces.iter().collect::<BTreeSet<_>>().len(), 4);

    let retained =
        AiClaudeCodeRetainedSessions::new("/srv/a.b/c_d", "/srv/w.x/y_z", &digest).unwrap();
    let id = Uuid::from_u128(0x1111_1111_2222_4333_8444_5555_5555_5555);
    assert_eq!(retained.project_directory(id), format!("-srv-w-x-y-z-{id}"));
    let debug = format!("{retained:?}");
    assert!(!debug.contains("srv") && !debug.contains(retained.namespace()));
}

#[test]
fn opting_in_changes_only_the_retained_identity_and_launch() {
    let storage = unmarked_storage();
    let plain = golden_registration(PROFILE, vec![], false);
    let retained = storage.registration();
    assert!(plain.cursor_kind().is_none());
    assert_ne!(plain.identity(), retained.identity());
    // The public run-scoped vector and denylist are the same either way.
    assert_eq!(plain.launch_arguments(), retained.launch_arguments());
    assert!(
        AiClaudeCodeSessionLaunch::new(&plain, Uuid::new_v4(), false).is_err(),
        "a run-scoped registration has no session launch"
    );

    let id = Uuid::new_v4();
    let (last, shared) = plain.launch_arguments().split_last().unwrap();
    assert_eq!(last, "--no-session-persistence");
    for (resumes, flag) in [(false, "--session-id"), (true, "--resume")] {
        let launch = AiClaudeCodeSessionLaunch::new(&retained, id, resumes).unwrap();
        assert_eq!(&launch.arguments()[..shared.len()], shared);
        assert_eq!(
            launch.arguments()[shared.len()..],
            [flag.to_owned(), id.to_string()]
        );
        assert_eq!(
            launch.working_directory(),
            storage.work(id).to_str().unwrap()
        );
        assert!(!format!("{launch:?}").contains(&id.to_string()));
        let own = storage.launch(id);
        let path = |path: &Path| path.to_str().unwrap().to_owned();
        assert_eq!(
            launch.environment(),
            [
                ("CLAUDE_CONFIG_DIR", path(&storage.config)),
                ("HOME", path(&own.join("home"))),
                ("XDG_CACHE_HOME", path(&own.join("cache"))),
                ("TMPDIR", path(&own.join("tmp"))),
                ("CLAUDE_CODE_TMPDIR", path(&own.join("tmp"))),
            ]
        );
        assert!(AiClaudeCodeLaunchProfile::validate_cli_arguments(launch.arguments()).is_err());
    }
}

/// A forwarded host variable must not move session files out of the storage.
#[test]
fn a_launch_refuses_an_allowlist_that_moves_its_files() {
    let storage = unmarked_storage();
    let launch = |variable: &str| {
        let profile = AiClaudeCodeLaunchProfile::broker_only_v1()
            .with_environment_allowlist(
                crate::AiHarnessEnvironmentAllowlist::new([variable.to_owned()]).unwrap(),
            )
            .unwrap();
        let registration = registration_with_profile(PROFILE, vec![], profile)
            .with_retained_sessions(storage.retained.clone());
        AiClaudeCodeSessionLaunch::new(&registration, Uuid::new_v4(), false)
    };
    launch("LANG").unwrap();
    for variable in [
        "HOME",
        "XDG_CACHE_HOME",
        "XDG_STATE_HOME",
        "TMPDIR",
        "TMP",
        "TEMP",
        "CLAUDE_CONFIG_DIR",
        "CLAUDE_CODE_TMPDIR",
    ] {
        assert!(launch(variable).is_err(), "{variable}");
    }
}

#[test]
fn capability_binding_is_exact_and_dropped_when_the_identity_changes() {
    let storage = unmarked_storage();
    let registration = golden_registration(PROFILE, crate::capability_broker_definitions(), false)
        .with_retained_sessions(storage.retained.clone());
    let bind = |mode, identity: &str, bootstrap: BTreeSet<String>| {
        AiProviderCapabilitySessionBinding::new(
            mode,
            "b".repeat(64),
            bootstrap,
            "claude-code-v1",
            GOLDEN_MODEL,
            ModelReasoningEffort::Low,
            identity,
        )
        .unwrap()
    };
    let broker = AiCapabilityDeliveryMode::FixedBroker;
    let exact = bind(broker, registration.identity(), BTreeSet::new());
    let bound = registration
        .clone()
        .with_capability_binding(exact.clone())
        .unwrap();
    assert_eq!(bound.session_fingerprint(), exact.fingerprint());
    assert!(!bound.matches(&descriptor(&registration)));
    assert!(bound.matches(&descriptor(&bound)));

    for wrong in [
        bind(broker, &"a".repeat(64), BTreeSet::new()),
        bind(
            broker,
            registration.identity(),
            BTreeSet::from(["f".repeat(64)]),
        ),
        bind(
            AiCapabilityDeliveryMode::EagerExact,
            registration.identity(),
            BTreeSet::new(),
        ),
    ] {
        assert!(registration.clone().with_capability_binding(wrong).is_err());
    }
    let changed = bound
        .with_usage_model("other-usage-model".to_owned())
        .unwrap();
    assert_eq!(changed.session_fingerprint(), changed.identity());
    assert!(changed.with_capability_binding(exact).is_err());
    assert!(
        registration
            .provider_session_fingerprint(ModelReasoningEffort::Medium)
            .is_err()
    );
}

#[test]
fn provisioning_marks_fresh_private_storage_once() {
    let storage = unmarked_storage();
    let id = Uuid::new_v4();
    assert!(super::retained_store::create(&storage.retained, id).is_err());
    assert!(super::retained_store::delete(&storage.retained, id).is_err());
    assert!(super::retained_store::list(&storage.retained).is_err());
    storage.retained.provision().unwrap();
    storage.retained.provision().unwrap();
    super::retained_store::delete(&storage.retained, id).unwrap();

    // Another account on the same paths does not adopt the storage.
    let other = AiClaudeCodeRetainedSessions::new(
        storage.config.to_str().unwrap(),
        storage.working.to_str().unwrap(),
        "f".repeat(64),
    )
    .unwrap();
    assert!(other.provision().is_err());
    assert!(super::retained_store::delete(&other, id).is_err());

    // One root replaced by an empty directory, as when a mount is missing.
    let swapped = self::storage();
    std::fs::remove_dir_all(&swapped.config).unwrap();
    private_dir(&swapped.config);
    assert!(super::retained_store::delete(&swapped.retained, id).is_err());
    assert!(swapped.retained.provision().is_err());

    let used = unmarked_storage();
    private_dir(&used.working.join("data"));
    assert!(used.retained.provision().is_err());

    let shared = unmarked_storage();
    std::fs::set_permissions(&shared.working, std::fs::Permissions::from_mode(0o770)).unwrap();
    assert!(shared.retained.provision().is_err());
}

#[tokio::test]
async fn sessions_are_created_then_resumed_in_their_own_directory() {
    let storage = storage();
    let factory = Factory::new(Behaviour::default());
    let provider = provider(storage.registration(), &factory);
    assert!(provider.capabilities().provider_retained_continuation);

    let first = first_turn(&provider).await;
    let second = first_turn(&provider).await;
    let id = id_of(&first);
    assert_ne!(id, id_of(&second));
    let events = finish(resume(&provider, &run(), &first).await)
        .await
        .unwrap();
    assert!(events.iter().any(|event| matches!(
        event,
        ProviderEvent::Usage {
            input_tokens: 425,
            output_tokens: 40,
            cached_input_tokens: 250
        }
    )));

    let launches = factory.launches.lock().unwrap().clone();
    assert_eq!(launches.len(), 3);
    assert_eq!(
        launches.iter().map(|l| l.resumes()).collect::<Vec<_>>(),
        [false, false, true]
    );
    assert_eq!(
        launches[0].working_directory(),
        launches[2].working_directory()
    );
    assert_ne!(
        launches[0].working_directory(),
        launches[1].working_directory()
    );
    assert_eq!(factory.run_scoped_launches.load(Ordering::SeqCst), 0);
    let transcript = std::fs::read_to_string(storage.transcript(id)).unwrap();
    assert_eq!(
        transcript.lines().count(),
        2,
        "the resume continued the transcript"
    );

    // A transcript line's `sessionId` is what the usage scan compares.
    let line: Value = serde_json::from_str(transcript.lines().next().unwrap()).unwrap();
    let excluded = provider.excluded_session_ids().await.unwrap();
    assert!(excluded.contains(line["sessionId"].as_str().unwrap()));
    // A provider built after a restart reports the same retained sessions.
    let restarted = self::provider(storage.registration(), &factory);
    assert_eq!(restarted.excluded_session_ids().await.unwrap(), excluded);
    assert_eq!(excluded.len(), 2);

    std::fs::remove_file(storage.working.join(".graphql-orm-ai-claude-sessions")).unwrap();
    assert!(provider.excluded_session_ids().await.is_err());
}

#[tokio::test]
async fn run_scoped_turns_keep_their_launch_and_report_their_session() {
    let factory = Factory::new(Behaviour::default());
    let provider = provider(golden_registration(PROFILE, vec![], false), &factory);
    assert!(!provider.capabilities().provider_retained_continuation);
    assert!(provider.deletion_service(Arc::new(SystemClock)).is_err());
    assert!(provider.excluded_session_ids().await.unwrap().is_empty());
    finish(
        provider
            .dispatch(request().into(), run().context(None))
            .await,
    )
    .await
    .unwrap();
    assert_eq!(factory.run_scoped_launches.load(Ordering::SeqCst), 1);
    assert_eq!(factory.launch_count(), 0);
    assert_eq!(
        provider.excluded_session_ids().await.unwrap(),
        BTreeSet::from([GOLDEN_SESSION_ID.to_owned()])
    );
}

#[tokio::test]
async fn neither_mode_serves_the_other() {
    let storage = storage();
    let factory = Factory::new(Behaviour::default());
    let registration = storage.registration();
    let session_cursor = cursor(&registration, storage.seed());

    let retained = provider(registration.clone(), &factory);
    assert_refused_before_dispatch(
        retained
            .dispatch(request().into(), run().context(None))
            .await,
        "a retained registration without a session",
    );
    assert_eq!(
        factory.run_scoped_launches.load(Ordering::SeqCst),
        0,
        "a retained registration never falls back to a run-scoped launch"
    );
    let plain = provider(golden_registration(PROFILE, vec![], false), &factory);
    let run = run();
    let session = run.session(descriptor(&registration), session_cursor);
    assert_refused_before_dispatch(
        plain
            .dispatch(request().into(), run.context(Some(session)))
            .await,
        "a run-scoped registration with a session",
    );
    assert!(
        plain
            .create_empty_session(&run.binding, &descriptor(plain.registration()), &request())
            .await
            .is_err()
    );
    // A run-scoped process actor cannot stand in for a retained one.
    let transport = Arc::new(FakeClaudeTransport::new(
        Arc::new(registration.clone()),
        false,
        false,
        1,
    ));
    assert!(AiClaudeCodeWireProcess::new(Arc::new(registration), transport).is_err());

    // A factory that has not opted in, or does not apply the session's
    // environment, keeps the profile disabled.
    for (admits_retained, applies_environment) in [(false, true), (true, false)] {
        let mut unreviewed = Factory::new(Behaviour::default());
        let settings = Arc::get_mut(&mut unreviewed).unwrap();
        settings.admits_retained = admits_retained;
        settings.applies_environment = applies_environment;
        let disabled = provider(storage.registration(), &unreviewed);
        assert!(!disabled.is_admitted());
        assert!(!disabled.capabilities().provider_retained_continuation);
        assert!(matches!(
            disabled
                .create_empty_session(
                    &run.binding,
                    &descriptor(disabled.registration()),
                    &request()
                )
                .await,
            Err(ProviderError::Unsupported)
        ));
        assert_eq!(unreviewed.launch_count(), 0);
        let run_scoped = provider(golden_registration(PROFILE, vec![], false), &unreviewed);
        assert!(run_scoped.is_admitted(), "run-scoped turns need neither");
    }
    assert_eq!(factory.launch_count(), 0);
}

/// An approved outcome may only continue a session that already had a turn.
#[tokio::test]
async fn approved_outcomes_only_continue_an_existing_session() {
    let mut approved = request();
    approved.continuation = Some(ModelContinuation::ProviderResponse {
        response_id: "claude-parked".to_owned(),
    });
    approved.input = vec![ModelInputBlock::Json {
        value: serde_json::json!({
            "formatVersion": 1,
            "kind": "FrameworkApprovedToolOutcome",
            "toolCallId": Uuid::new_v4(),
            "providerCallId": "call-1",
            "toolId": "records.update",
            "state": "completed",
            "output": {},
        }),
    }];
    let storage = storage();
    let retained = storage.registration();
    retained.validate_request(&approved).unwrap();
    let plain = golden_registration(PROFILE, vec![], false);
    assert!(plain.validate_request(&approved).is_err());
    plain.validate_request(&request()).unwrap();

    // Any other continuation stays refused.
    let mut other = approved.clone();
    other.input = request().input;
    assert!(retained.validate_request(&other).is_err());

    let factory = Factory::new(Behaviour::default());
    let provider = provider(retained, &factory);
    let run = run();
    let descriptor = descriptor(provider.registration());
    let cursor = provider
        .create_empty_session(&run.binding, &descriptor, &request())
        .await
        .unwrap();
    let session = run
        .session(descriptor, cursor.clone())
        .activate_newly_bound_empty(run.binding, &cursor)
        .unwrap();
    // `Rejected` is this check; a missing approval receipt is `EgressDenied`.
    assert!(matches!(
        provider
            .dispatch(approved.into(), run.context(Some(session)))
            .await,
        AiProviderDispatchOutcome::RejectedBeforeDispatch(ProviderError::Rejected)
    ));
    assert!(
        factory
            .written
            .lock()
            .unwrap()
            .iter()
            .all(|f| f["type"] != "user")
    );
}

#[tokio::test]
async fn resume_refuses_every_identity_mismatch_before_launch() {
    let storage = storage();
    let factory = Factory::new(Behaviour::default());
    let registration = storage.registration();
    let provider = provider(registration.clone(), &factory);
    let id = storage.seed();
    let good_cursor = cursor(&registration, id);
    let exact = descriptor(&registration);

    let other = |profile: &str, model: &str, fingerprint: String, protocol: &str| {
        AiProviderSessionDescriptor::new(
            ProviderKind::LocalHarness,
            profile,
            model,
            fingerprint,
            protocol,
            "d".repeat(64),
        )
        .unwrap()
    };
    let identity = registration.identity().to_owned();
    let protocol = registration.protocol_version();
    // Executable digest, version, tools, effort and capability set all enter
    // the registration fingerprint; two of them are shown changing it.
    let upgraded = registration
        .clone()
        .with_usage_model("other-usage-model".to_owned())
        .unwrap();
    let retooled = golden_registration(PROFILE, crate::capability_broker_definitions(), false)
        .with_retained_sessions(storage.retained.clone());
    for (case, descriptor) in [
        (
            "profile",
            other("other", GOLDEN_MODEL, identity.clone(), protocol),
        ),
        (
            "model",
            other(PROFILE, "other-model", identity.clone(), protocol),
        ),
        (
            "protocol",
            other(PROFILE, GOLDEN_MODEL, identity.clone(), "v0"),
        ),
        ("registration", descriptor(&upgraded)),
        ("tools", descriptor(&retooled)),
        (
            "run-scoped registration",
            descriptor(&golden_registration(PROFILE, vec![], false)),
        ),
    ] {
        let run = run();
        let session = run.session(descriptor, good_cursor.clone());
        assert_refused_before_dispatch(
            provider
                .dispatch(request().into(), run.context(Some(session)))
                .await,
            case,
        );
    }

    let kind = registration.cursor_kind().unwrap();
    for (case, kind, value) in [
        (
            "other storage",
            format!("claude.code.session.v1.{}", "0".repeat(64)),
            id.to_string(),
        ),
        (
            "other provider",
            "grok.acp.session.v1".to_owned(),
            id.to_string(),
        ),
        ("session name", kind.clone(), "my session".to_owned()),
        ("upper case", kind.clone(), id.to_string().to_uppercase()),
        ("unhyphenated", kind.clone(), id.simple().to_string()),
        ("braced", kind.clone(), id.braced().to_string()),
        ("nil", kind.clone(), Uuid::nil().to_string()),
        ("traversal", kind.clone(), format!("../work/{id}")),
        ("flag", kind, "--continue".to_owned()),
    ] {
        let cursor = AiProviderSessionCursor::new(kind, value).unwrap();
        let run = run();
        let session = run.session(exact.clone(), cursor);
        assert_refused_before_dispatch(
            provider
                .dispatch(request().into(), run.context(Some(session)))
                .await,
            case,
        );
    }

    // Another principal's claim, presented by this run.
    let mut run = run();
    run.owner = principal("intruder");
    let session = run.session(exact, good_cursor);
    assert!(provider.validate_session(&session, &run.binding).is_err());
    assert_eq!(factory.launch_count(), 0);
}

/// `ProviderRequestContext` compares the same fields first, so the provider's
/// own check is exercised directly.
#[test]
fn a_claim_must_match_the_run_in_every_field() {
    let storage = storage();
    let provider = provider(storage.registration(), &Factory::new(Behaviour::default()));
    let run = run();
    let session = run.session(
        descriptor(provider.registration()),
        cursor(provider.registration(), Uuid::new_v4()),
    );
    let owner = crate::provider_run::provider_run_owner_fingerprint(&run.owner);
    let bound = |session_id, run_id, attempt_id, lease| {
        let binding =
            AiProviderRunBinding::new(session_id, run_id, attempt_id, lease, owner).unwrap();
        provider.validate_session(&session, &binding).is_ok()
    };
    assert!(bound(run.session_id, run.run_id, run.attempt_id, 1));
    assert!(!bound(AiSessionId::new(), run.run_id, run.attempt_id, 1));
    assert!(!bound(run.session_id, AiRunId::new(), run.attempt_id, 1));
    assert!(!bound(run.session_id, run.run_id, Uuid::new_v4(), 1));
    assert!(!bound(run.session_id, run.run_id, run.attempt_id, 2));
}

#[tokio::test]
async fn creation_refuses_a_descriptor_of_another_registration() {
    let storage = storage();
    let factory = Factory::new(Behaviour::default());
    let provider = provider(storage.registration(), &factory);
    let changed = storage
        .registration()
        .with_usage_model("other-usage-model".to_owned())
        .unwrap();
    assert!(matches!(
        provider
            .create_empty_session(&run().binding, &descriptor(&changed), &request())
            .await,
        Err(ProviderError::Rejected)
    ));
    assert_eq!(factory.launch_count(), 0);
    assert!(provider.excluded_session_ids().await.unwrap().is_empty());
}

#[test]
fn a_process_refuses_the_launch_of_another_registration() {
    let storage = storage();
    let registration = storage.registration();
    let launch = AiClaudeCodeSessionLaunch::new(&registration, Uuid::new_v4(), false).unwrap();
    let build = |registration: AiClaudeCodeRegistration| {
        let registration = Arc::new(registration);
        let transport = FakeClaudeTransport::new(registration.clone(), false, false, 1);
        AiClaudeCodeWireProcess::new_retained(registration, &launch, Arc::new(transport))
    };
    assert!(build(registration.clone()).is_ok());
    let changed = registration
        .with_usage_model("other-usage-model".to_owned())
        .unwrap();
    assert!(build(changed).is_err());
}

/// A created session is empty exactly once. After its first activation it can
/// be neither activated as empty again nor discarded, which would delete it.
#[tokio::test]
async fn a_created_session_is_used_as_empty_only_once() {
    let storage = storage();
    let factory = Factory::new(Behaviour::default());
    let provider = provider(storage.registration(), &factory);
    let run = run();
    let descriptor = descriptor(provider.registration());
    let cursor = provider
        .create_empty_session(&run.binding, &descriptor, &request())
        .await
        .unwrap();
    let activate = || {
        let session = run
            .session(descriptor.clone(), cursor.clone())
            .activate_newly_bound_empty(run.binding, &cursor)
            .unwrap();
        provider.dispatch(request().into(), run.context(Some(session)))
    };
    finish(activate().await).await.unwrap();
    let prompts = || {
        let written = factory.written.lock().unwrap();
        written.iter().filter(|f| f["type"] == "user").count()
    };
    assert_eq!(prompts(), 1);

    assert!(
        provider
            .discard_empty_session(&run.binding, &descriptor, &cursor)
            .await
            .is_err()
    );
    assert!(storage.transcript(id_of(&cursor)).exists());
    assert_eq!(factory.killed(), 0, "the refused discard changed nothing");
    assert_refused_before_dispatch(activate().await, "a second activation as empty");
    assert_eq!(prompts(), 1);
    assert_eq!(factory.launch_count(), 1);
}

#[tokio::test]
async fn resume_requires_the_stored_session_to_be_intact() {
    type Damage = fn(&Storage, Uuid);
    let cases: [(&str, Damage); 10] = [
        ("missing transcript", |s, id| {
            std::fs::remove_file(s.transcript(id)).unwrap();
        }),
        ("empty transcript", |s, id| {
            std::fs::File::create(s.transcript(id)).unwrap();
        }),
        ("linked transcript", |s, id| {
            let real = s.config.join("elsewhere.jsonl");
            std::fs::rename(s.transcript(id), &real).unwrap();
            symlink(real, s.transcript(id)).unwrap();
        }),
        ("shared transcript", |s, id| {
            std::fs::hard_link(s.transcript(id), s.config.join("copy")).unwrap();
        }),
        ("linked project", |s, id| {
            let real = s.config.join("elsewhere");
            std::fs::rename(s.project(id), &real).unwrap();
            symlink(real, s.project(id)).unwrap();
        }),
        ("missing directory", |s, id| {
            std::fs::remove_dir(s.work(id)).unwrap();
        }),
        ("planted file", |s, id| {
            private_file(&s.work(id).join("CLAUDE.md"), "x");
        }),
        ("writable directory", |s, id| {
            std::fs::set_permissions(s.work(id), std::fs::Permissions::from_mode(0o777)).unwrap();
        }),
        ("group-writable transcript", |s, id| {
            std::fs::set_permissions(s.transcript(id), std::fs::Permissions::from_mode(0o620))
                .unwrap();
        }),
        ("unmarked storage", |s, _| {
            std::fs::remove_file(s.config.join(".graphql-orm-ai-claude-sessions")).unwrap();
        }),
    ];
    for (case, damage) in cases {
        let storage = storage();
        let factory = Factory::new(Behaviour::default());
        let provider = provider(storage.registration(), &factory);
        let id = storage.seed();
        damage(&storage, id);
        let cursor = cursor(provider.registration(), id);
        assert_refused_before_dispatch(resume(&provider, &run(), &cursor).await, case);
        assert_eq!(factory.launch_count(), 0, "{case}");
        assert_eq!(provider.binding_count(), 0, "{case}");
    }

    // The same seeded session, undamaged, does resume.
    let storage = storage();
    let factory = Factory::new(Behaviour::default());
    let provider = provider(storage.registration(), &factory);
    let cursor = cursor(provider.registration(), storage.seed());
    finish(resume(&provider, &run(), &cursor).await)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_process_on_another_session_or_directory_yields_no_output() {
    let storage = storage();
    let factory = Factory::new(Behaviour::default());
    let provider = provider(storage.registration(), &factory);
    let session = cursor(provider.registration(), storage.seed());
    for (case, behaviour) in [
        (
            "session",
            Behaviour {
                reported_session: Some(Uuid::new_v4().to_string()),
                ..Behaviour::default()
            },
        ),
        (
            "directory",
            Behaviour {
                reported_cwd: Some(storage.working.to_str().unwrap().to_owned()),
                ..Behaviour::default()
            },
        ),
        (
            "original directory",
            Behaviour {
                reported_original_cwd: Some(storage.working.to_str().unwrap().to_owned()),
                ..Behaviour::default()
            },
        ),
    ] {
        factory.behave(behaviour);
        let before = factory.killed();
        let outcome = resume(&provider, &run(), &session).await;
        let AiProviderDispatchOutcome::Dispatched(stream) = outcome else {
            panic!("{case}: only system/init, after the prompt, can reveal the mismatch");
        };
        let events = stream.collect::<Vec<_>>().await;
        assert!(
            matches!(
                events.as_slice(),
                [Err(ProviderError::Classified(
                    crate::AiProviderFailureCategory::ProtocolSessionMismatch
                ))]
            ),
            "{case}: {events:?}"
        );
        assert_eq!(factory.killed(), before + 1, "{case}");
        assert_eq!(provider.binding_count(), 0, "{case}");
    }

    factory.behave(Behaviour {
        unpinned: true,
        ..Behaviour::default()
    });
    let before = factory.killed();
    assert_refused_before_dispatch(
        resume(&provider, &run(), &session).await,
        "a process that does not state its session",
    );
    assert_eq!(factory.killed(), before + 1);
}

#[tokio::test]
async fn interrupting_a_turn_kills_the_process_and_leaves_the_session_resumable() {
    let storage = storage();
    let factory = Factory::new(Behaviour {
        stall_turn: true,
        ..Behaviour::default()
    });
    let provider = provider(storage.registration(), &factory);
    let id = storage.seed();
    let session = cursor(provider.registration(), id);
    let first = run();
    let outcome = resume(&provider, &first, &session).await;
    let AiProviderDispatchOutcome::Dispatched(mut stream) = outcome else {
        panic!("the turn must start");
    };
    // The session is held: neither a second turn nor a deletion may enter.
    assert!(matches!(
        resume(&provider, &run_for("other-owner"), &session).await,
        AiProviderDispatchOutcome::RejectedBeforeDispatch(ProviderError::RetainedSessionUnused(
            crate::AiProviderUnusedSessionReason::SessionBusy
        ))
    ));
    assert!(matches!(
        super::retained_store::delete(&storage.retained, id),
        Err(ProviderError::RateLimited)
    ));
    assert!(storage.transcript(id).exists());

    let turn = tokio::spawn(async move { stream.next().await });
    provider.interrupt_run(&first.binding).await.unwrap();
    assert!(matches!(
        turn.await.unwrap(),
        Some(Err(ProviderError::Cancelled))
    ));
    assert_eq!(factory.killed(), 1);
    assert_eq!(provider.binding_count(), 0);
    let sent_interrupt = |value: &Value| value["request"]["subtype"] == "interrupt";
    assert!(factory.written.lock().unwrap().iter().any(sent_interrupt));

    factory.behave(Behaviour::default());
    finish(resume(&provider, &run(), &session).await)
        .await
        .unwrap();
}

/// The paused clock jumps to the deadline once the blocked write is all that is
/// left to wait for.
#[tokio::test(start_paused = true)]
async fn an_abandoned_resolved_write_poisons_a_resumed_process() {
    use super::{AiClaudeCodePromptInput, AiClaudeCodeRunProcess};
    let storage = storage();
    let registration = Arc::new(
        storage
            .registration()
            .with_resolved_entity_reference_delivery(Duration::from_secs(5))
            .unwrap(),
    );
    let id = storage.seed();
    let launch = AiClaudeCodeSessionLaunch::new(&registration, id, true).unwrap();
    let written = Arc::new(Mutex::new(Vec::new()));
    let transport = Arc::new(RetainedTransport {
        inner: FakeClaudeTransport::new(registration.clone(), false, false, 1),
        launch: launch.clone(),
        transcript: storage.transcript(id),
        behaviour: Behaviour {
            stall_write: true,
            ..Behaviour::default()
        },
        prompted: AtomicBool::new(false),
        prompt_seen: Arc::default(),
        written: written.clone(),
    });
    let process = AiClaudeCodeWireProcess::new_retained(registration, &launch, transport).unwrap();
    process.initialize().await.unwrap();
    let input = AiClaudeCodePromptInput::for_test(
        vec![("marker".to_owned(), Some("resolved".to_owned()))],
        Some(std::time::Instant::now() + Duration::from_secs(3_600)),
    );
    assert!(process.prompt_dispatch(input, None).await.is_err());
    assert!(process.dispatch_started());
    assert!(
        process.interrupt().await.is_err(),
        "nothing more may be written"
    );
    assert_eq!(
        written.lock().unwrap().len(),
        1,
        "only the initialize request"
    );
}

#[tokio::test]
async fn unused_sessions_leave_nothing_behind() {
    let storage = storage();
    let factory = Factory::new(Behaviour {
        fail_launch: true,
        ..Behaviour::default()
    });
    let provider = provider(storage.registration(), &factory);
    let descriptor = descriptor(provider.registration());
    let run = run();
    let empty = request();
    let create = || provider.create_empty_session(&run.binding, &descriptor, &empty);
    assert!(create().await.is_err());
    assert_eq!(factory.launch_count(), 1);
    assert!(provider.excluded_session_ids().await.unwrap().is_empty());
    let mentions = |id: &str| walk(&storage.config).iter().any(|p| p.contains(id));
    let failed = factory.launches.lock().unwrap()[0].session_id().to_owned();
    assert!(!mentions(&failed));

    factory.behave(Behaviour::default());
    let cursor = create().await.unwrap();
    assert!(create().await.is_err(), "one session per run");
    let foreign = self::cursor(provider.registration(), Uuid::new_v4());
    let discard = |cursor| provider.discard_empty_session(&run.binding, &descriptor, cursor);
    assert!(discard(&foreign).await.is_err());
    assert_eq!(provider.excluded_session_ids().await.unwrap().len(), 1);
    assert!(mentions(&id_of(&cursor).to_string()));
    discard(&cursor).await.unwrap();
    assert!(!mentions(&id_of(&cursor).to_string()));
    assert_eq!(factory.killed(), 1);
    assert!(provider.excluded_session_ids().await.unwrap().is_empty());
    assert!(discard(&cursor).await.is_err());

    // At capacity nothing is created, which the executor may safely defer.
    let holders = [run_for("a"), run_for("b")];
    for holder in &holders {
        provider
            .create_empty_session(&holder.binding, &descriptor, &request())
            .await
            .unwrap();
    }
    assert!(matches!(create().await, Err(ProviderError::RateLimited)));
    assert_eq!(provider.excluded_session_ids().await.unwrap().len(), 2);
}

fn deletion_request(
    descriptor: AiProviderSessionDescriptor,
    cursor: AiProviderSessionCursor,
) -> AiProviderSessionDeletionRequest {
    AiProviderSessionDeletionRequest::new(
        crate::AiProviderSessionCleanupClaim {
            binding_id: Uuid::new_v4(),
            session_id: AiSessionId::new(),
            scope: crate::AiScope::new("project", "test"),
            descriptor,
            cleanup_worker_id: "worker".to_owned(),
            cleanup_generation: 1,
            cleanup_expires_at: time::OffsetDateTime::now_utc() + time::Duration::minutes(1),
            row_version: 1,
        },
        cursor,
    )
}

#[tokio::test]
async fn deletion_removes_exactly_one_session_and_repeats_safely() {
    let storage = storage();
    let factory = Factory::new(Behaviour::default());
    let provider = provider(storage.registration(), &factory);
    let service = provider.deletion_service(Arc::new(SystemClock)).unwrap();
    let doomed = first_turn(&provider).await;
    let kept = first_turn(&provider).await;
    for id in [id_of(&doomed), id_of(&kept)] {
        for directory in ["tasks", "file-history", "session-env"] {
            let own = storage.config.join(directory).join(id.to_string());
            private_dir(&own.join("nested"));
            private_file(&own.join("nested/file"), "x");
        }
        let results = storage
            .project(id)
            .join(id.to_string())
            .join("tool-results");
        private_dir(&results);
        private_file(&results.join("large.txt"), "x");
        private_dir(&storage.config.join("debug"));
        private_file(&storage.config.join(format!("debug/{id}.txt")), "x");
    }
    let launches = factory.launch_count();
    // Sessions of an earlier registration in the same storage stay deletable.
    let earlier = AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        PROFILE,
        GOLDEN_MODEL,
        "9".repeat(64),
        provider.registration().protocol_version(),
        "d".repeat(64),
    )
    .unwrap();
    let request = deletion_request(earlier, doomed.clone());
    for _ in 0..2 {
        let proof = service.delete_or_confirm_absent(&request).await.unwrap();
        assert_eq!(proof.binding_id(), request.claim().binding_id());
    }
    assert_eq!(
        factory.launch_count(),
        launches,
        "deletion starts no process"
    );

    let left = walk(&storage.config);
    let gone = id_of(&doomed).to_string();
    assert!(!left.iter().any(|path| path.contains(&gone)), "{left:?}");
    assert!(!storage.work(id_of(&doomed)).exists());
    let other = id_of(&kept).to_string();
    // 3 trees of 3 entries, the project's 5, the debug log, and the launch
    // directory with its 3 subdirectories and the 4 levels of the MCP log.
    assert_eq!(left.iter().filter(|path| path.contains(&other)).count(), 23);
    let records = std::fs::read_dir(storage.config.join("sessions")).unwrap();
    let records = records
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(records.len(), 1, "one per launch of the kept session");
    assert!(records[0].contains(&other));
    storage.assert_untouched_files();
    finish(resume(&provider, &run(), &kept).await)
        .await
        .unwrap();
    assert_refused_before_dispatch(
        resume(&provider, &run(), &doomed).await,
        "a deleted session",
    );
}

fn walk(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        found.push(path.to_str().unwrap().to_owned());
        if path.symlink_metadata().unwrap().is_dir() {
            found.extend(walk(&path));
        }
    }
    found
}

#[tokio::test]
async fn deletion_refuses_requests_for_anything_else() {
    let storage = storage();
    let registration = Arc::new(storage.registration());
    let service =
        AiClaudeCodeDeletionService::new(registration.clone(), Arc::new(SystemClock)).unwrap();
    let id = storage.seed();
    let good = descriptor(&registration);
    let kind = registration.cursor_kind().unwrap();
    let with = |kind: &str, value: &str| {
        deletion_request(
            good.clone(),
            AiProviderSessionCursor::new(kind, value).unwrap(),
        )
    };
    let other_profile = AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        "other",
        GOLDEN_MODEL,
        registration.identity(),
        registration.protocol_version(),
        "d".repeat(64),
    )
    .unwrap();
    for request in [
        deletion_request(other_profile, cursor(&registration, id)),
        with("claude.code.session.v1.other", &id.to_string()),
        with(&kind, ".."),
        with(&kind, "../../config"),
        with(&kind, &format!("{id}/..")),
        with(&kind, &id.to_string().to_uppercase()),
        with(&kind, "*"),
    ] {
        assert!(matches!(
            service.delete_or_confirm_absent(&request).await,
            Err(ProviderError::Rejected)
        ));
    }
    assert!(storage.transcript(id).exists() && storage.work(id).exists());
}

#[test]
fn deletion_never_leaves_its_roots_and_reports_what_it_could_not_remove() {
    type Damage = fn(&Storage, Uuid, &Path);
    // Each case puts something in the way; `outside` must survive all of them.
    let cases: [(&str, Damage); 12] = [
        ("linked launch directories", |s, _, outside| {
            symlink(outside, s.config.join("graphql-orm-ai-launch")).unwrap();
        }),
        ("linked ancestor of the roots", |s, _, _| {
            let base = s.config.parent().unwrap();
            let moved = base.with_extension("moved");
            std::fs::rename(base, &moved).unwrap();
            symlink(moved, base).unwrap();
        }),
        ("linked project", |s, id, outside| {
            std::fs::remove_dir_all(s.project(id)).unwrap();
            std::fs::rename(
                outside.join("id.jsonl"),
                outside.join(format!("{id}.jsonl")),
            )
            .unwrap();
            symlink(outside, s.project(id)).unwrap();
        }),
        ("linked transcript", |s, id, outside| {
            std::fs::remove_file(s.transcript(id)).unwrap();
            symlink(outside.join("id.jsonl"), s.transcript(id)).unwrap();
        }),
        ("linked attachments", |s, id, outside| {
            symlink(outside, s.project(id).join(id.to_string())).unwrap();
        }),
        ("linked parent", |s, _, outside| {
            symlink(outside, s.config.join("tasks")).unwrap();
        }),
        ("link inside a tree", |s, id, outside| {
            let own = s.config.join("tasks").join(id.to_string());
            private_dir(&own);
            symlink(outside, own.join("link")).unwrap();
        }),
        ("second hard link", |s, id, _| {
            std::fs::hard_link(s.transcript(id), s.config.join("copy")).unwrap();
        }),
        ("unknown project file", |s, id, _| {
            private_file(&s.project(id).join("other.jsonl"), "x");
        }),
        ("unknown name carrying the session", |s, id, _| {
            private_dir(&s.config.join("plans"));
            private_file(&s.config.join(format!("plans/{id}.md")), "x");
        }),
        ("used working directory", |s, id, _| {
            private_file(&s.work(id).join("notes"), "x");
        }),
        ("linked root", |s, _, _| {
            let moved = s.config.with_file_name("moved");
            std::fs::rename(&s.config, &moved).unwrap();
            symlink(moved, &s.config).unwrap();
        }),
    ];
    for (case, damage) in cases {
        let storage = storage();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("id.jsonl"), "keep").unwrap();
        let id = storage.seed();
        let neighbour = storage.seed();
        damage(&storage, id, outside.path());
        for attempt in 0..2 {
            assert!(
                super::retained_store::delete(&storage.retained, id).is_err(),
                "{case}, attempt {attempt}"
            );
        }
        assert_eq!(
            std::fs::read_dir(outside.path()).unwrap().count(),
            1,
            "{case}"
        );
        for file in std::fs::read_dir(outside.path()).unwrap() {
            assert_eq!(
                std::fs::read_to_string(file.unwrap().path()).unwrap(),
                "keep"
            );
        }
        assert!(storage.work(id).exists(), "{case}: still pending deletion");
        assert!(storage.transcript(neighbour).exists(), "{case}");
        storage.assert_untouched_files();
    }

    // Once the obstacle is gone, the same deletion completes.
    let storage = storage();
    let id = storage.seed();
    let obstacle = storage.project(id).join("other.jsonl");
    private_file(&obstacle, "x");
    assert!(super::retained_store::delete(&storage.retained, id).is_err());
    assert!(
        !storage.transcript(id).exists(),
        "the session's own data goes first"
    );
    std::fs::remove_file(obstacle).unwrap();
    super::retained_store::delete(&storage.retained, id).unwrap();
    assert!(!storage.work(id).exists() && !storage.project(id).exists());
}
