//! Unit tests for discovery caching, schema drift, staleness codes, and describe contract bounds.

use std::collections::BTreeSet;
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicBool, Ordering},
};

use agql_auth::{AuthPrincipal, Clock, FixedClock};
use serde_json::json;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::{
    AiCapabilityIndexSet, AiCapabilityKind, AiError, AiRunId, AiSessionId, AiSharedTypePlanSchema,
    AiToolId, ModelReasoningEffort, ProviderCapabilities,
};

use super::surface::discovery_definition;
use super::tests_support::{
    Authority, CurrentIndex, DiscoveryCacheFixture, Resolver, definition, generated_index,
    principal, run_binding, schema_changed_index,
};
use super::{
    AI_CAPABILITY_BROKER_VERSION, AI_CAPABILITY_SELECTION_STALE, AI_CAPABILITY_STALE,
    AiCapabilityBrokerOperation, AiCapabilityBrokerSession, AiCapabilityDeliveryLimits,
    AiCapabilityDeliveryMode, AiCapabilityDeliveryTurn, AiCapabilityDescription,
    AiCapabilityDiscoveryBroker, AiProviderCapabilitySessionBinding, capability_broker_definitions,
};

#[tokio::test]
async fn discovery_cache_reuses_metadata_across_runs_with_fresh_execution_fences() {
    let mut fixture = DiscoveryCacheFixture::new(4);
    fixture.principal.expires_at = Some(fixture.clock.now() + Duration::minutes(75));
    let candidate = fixture.discover(&fixture.run).await;
    let first_session = DiscoveryCacheFixture::session();
    let first = fixture
        .broker
        .dispatch_describe(&fixture.principal, &fixture.run, &first_session, &candidate)
        .await
        .expect("cached candidate describes in first run");
    let mut changed_deadline = fixture.principal.clone();
    changed_deadline.expires_at = Some(fixture.clock.now() + Duration::minutes(90));
    assert!(matches!(
        fixture
            .broker
            .authorize_broker_execution(
                &changed_deadline,
                &fixture.run,
                &first_session,
                &json!({"loadedReference": first.loaded_reference(), "selections": ["records.id"]}),
            )
            .await,
        Err(AiError::Forbidden)
    ));
    fixture.clock.advance_seconds(3_600);
    fixture.principal.expires_at = Some(fixture.clock.now() + Duration::minutes(75));
    let mut next_run = fixture.run.clone();
    next_run.run_id = AiRunId(Uuid::from_u128(200));
    next_run.attempt_id = Uuid::from_u128(201);
    let next_session = DiscoveryCacheFixture::session();
    let next = fixture
        .broker
        .clone()
        .dispatch_describe(&fixture.principal, &next_run, &next_session, &candidate)
        .await
        .expect("one-hour-old candidate describes without another discovery");
    assert_eq!(next_session.amplification().discover_calls, 0);
    assert_eq!(next_session.amplification().describe_calls, 1);
    assert_ne!(first.loaded_reference(), next.loaded_reference());
    let execute = json!({"loadedReference": next.loaded_reference(), "selections": ["records.id"]});
    fixture
        .broker
        .authorize_broker_execution(&fixture.principal, &next_run, &next_session, &execute)
        .await
        .expect("new run has fresh execution authority");
    let old_execute =
        json!({"loadedReference": first.loaded_reference(), "selections": ["records.id"]});
    assert!(matches!(
        fixture
            .broker
            .authorize_broker_execution(&fixture.principal, &next_run, &next_session, &old_execute,)
            .await,
        Err(AiError::InvalidInput(_))
    ));
    assert!(matches!(
        fixture
            .broker
            .authorize_broker_execution(&fixture.principal, &fixture.run, &next_session, &execute,)
            .await,
        Err(AiError::Forbidden)
    ));
    fixture.authority.allowed.store(false, Ordering::SeqCst);
    assert!(matches!(
        fixture
            .broker
            .authorize_broker_execution(&fixture.principal, &next_run, &next_session, &execute,)
            .await,
        Err(AiError::Forbidden)
    ));
    assert!(matches!(
        fixture
            .broker
            .dispatch_describe(
                &fixture.principal,
                &next_run,
                &DiscoveryCacheFixture::session(),
                &candidate,
            )
            .await,
        Err(AiError::Forbidden)
    ));
}

#[test]
fn fixed_broker_binding_and_definitions_survive_a_schema_change() {
    let before = generated_index("target-policy-v1");
    let after = schema_changed_index();
    assert_ne!(before.schema_fingerprint(), after.schema_fingerprint());
    let before_set = AiCapabilityIndexSet::compile([before]).expect("index set before");
    let after_set = AiCapabilityIndexSet::compile([after]).expect("index set after");
    assert_ne!(before_set.fingerprint(), after_set.fingerprint());

    let static_tool = definition("reviewed.records_list");
    let binding = |mode, indexes: &AiCapabilityIndexSet| {
        AiProviderCapabilitySessionBinding::new(
            mode,
            indexes.fingerprint(),
            BTreeSet::from([static_tool.fingerprint.clone()]),
            "provider-projection-v1",
            "model-test",
            ModelReasoningEffort::Unspecified,
            "f".repeat(64),
        )
        .expect("session binding")
    };
    let retained = binding(AiCapabilityDeliveryMode::FixedBroker, &before_set);
    let current = binding(AiCapabilityDeliveryMode::FixedBroker, &after_set);
    assert_eq!(retained, current);
    assert_eq!(retained.fingerprint(), current.fingerprint());
    assert_eq!(retained.capability_index_fingerprint(), None);
    assert_eq!(retained.capability_index_set_fingerprint(), None);

    // Catalogue-derived modes still rotate with the catalogue.
    for mode in [
        AiCapabilityDeliveryMode::EagerExact,
        AiCapabilityDeliveryMode::ProviderDeferred,
        AiCapabilityDeliveryMode::ClientDeferred,
    ] {
        let before = binding(mode, &before_set);
        assert_eq!(
            before.capability_index_fingerprint(),
            Some(before_set.fingerprint())
        );
        assert_ne!(
            before.fingerprint(),
            binding(mode, &after_set).fingerprint()
        );
    }
    assert_ne!(
        discovery_definition(Some(before_set.fingerprint())),
        discovery_definition(Some(after_set.fingerprint()))
    );

    // The binding retained from before the change selects the surface for
    // the changed catalogue, and that surface is byte-identical.
    let capabilities = ProviderCapabilities {
        custom_tools: true,
        capability_delivery_modes: BTreeSet::from([AiCapabilityDeliveryMode::FixedBroker]),
        ..ProviderCapabilities::default()
    };
    let select = |indexes: &AiCapabilityIndexSet| {
        let fixture = DiscoveryCacheFixture::new(1);
        AiCapabilityDeliveryTurn::select(
            &capabilities,
            indexes.fingerprint(),
            vec![static_tool.clone()],
            true,
            retained.clone(),
            Arc::new(fixture.broker),
            DiscoveryCacheFixture::session(),
        )
        .expect("retained fixed-broker binding should select")
    };
    let before_turn = select(&before_set);
    let after_turn = select(&after_set);
    assert_eq!(before_turn.current_tools(), after_turn.current_tools());
    assert!(after_turn.matches_offered_tools(&before_turn.current_tools()));
    let mut broker_tools = capability_broker_definitions();
    broker_tools.push(static_tool.clone());
    broker_tools.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
    assert_eq!(after_turn.current_tools(), broker_tools);
    for operation in [
        AiCapabilityBrokerOperation::Discover,
        AiCapabilityBrokerOperation::Describe,
        AiCapabilityBrokerOperation::Execute,
    ] {
        assert_eq!(
            before_turn.broker_definition(operation),
            after_turn.broker_definition(operation)
        );
    }
}

#[tokio::test]
async fn schema_change_is_a_recoverable_capability_stale_distinct_from_an_unheld_selection() {
    use crate::AiApplicationToolFailureCode as Code;
    let code = |error: &AiError| crate::classify_safe_application_tool_error(error);
    let fixture = DiscoveryCacheFixture::new(4);
    let candidate = fixture.discover(&fixture.run).await;
    let session = DiscoveryCacheFixture::session();
    let described = fixture
        .broker
        .dispatch_describe(&fixture.principal, &fixture.run, &session, &candidate)
        .await
        .expect("candidate describes before the schema change");
    let execute =
        json!({"loadedReference": described.loaded_reference(), "selections": ["recordId"]});
    fixture
        .broker
        .authorize_broker_execution(&fixture.principal, &fixture.run, &session, &execute)
        .await
        .expect("loaded capability executes before the schema change");

    // A selection the run never held is the generic outcome, before and
    // after the change, whether or not the identifier exists.
    let unknown = json!({"loadedReference": "e".repeat(64), "selections": ["recordId"]});
    let mut forged = candidate.clone();
    forged["candidateFingerprint"] = json!("f".repeat(64));
    let mut absent = candidate.clone();
    absent["capabilityId"] = json!("generated.never_published");
    let assert_unheld = |error: AiError| {
        assert!(
            matches!(&error, AiError::InvalidInput(message)
                if message == AI_CAPABILITY_SELECTION_STALE),
            "{error:?}"
        );
        assert_eq!(code(&error), Some(Code::SelectionStale));
    };
    let unheld = || async {
        assert_unheld(
            fixture
                .broker
                .authorize_broker_execution(&fixture.principal, &fixture.run, &session, &unknown)
                .await
                .expect_err("an unknown loaded reference is refused"),
        );
        for selection in [&forged, &absent] {
            assert_unheld(
                fixture
                    .broker
                    .dispatch_describe(&fixture.principal, &fixture.run, &session, selection)
                    .await
                    .expect_err("an unheld candidate is refused"),
            );
        }
    };
    unheld().await;

    *fixture.index.0.write().expect("index") = schema_changed_index();

    let assert_stale = |error: AiError| {
        assert!(
            matches!(&error, AiError::InvalidInput(message) if message == AI_CAPABILITY_STALE),
            "{error:?}"
        );
        assert_eq!(code(&error), Some(Code::CapabilityStale));
    };
    assert_stale(
        fixture
            .broker
            .authorize_broker_execution(&fixture.principal, &fixture.run, &session, &execute)
            .await
            .expect_err("a loaded capability is stale after the schema change"),
    );
    assert_stale(
        fixture
            .broker
            .dispatch_describe(&fixture.principal, &fixture.run, &session, &candidate)
            .await
            .expect_err("a held candidate is stale after the schema change"),
    );
    unheld().await;
    assert!(Code::CapabilityStale.retryable() && Code::SelectionStale.retryable());
    assert_ne!(
        Code::CapabilityStale.as_str(),
        Code::SelectionStale.as_str()
    );

    // The same run and provider-session binding recover by discovering
    // and describing again; nothing is rebound.
    let candidate = fixture.discover(&fixture.run).await;
    let described = fixture
        .broker
        .dispatch_describe(&fixture.principal, &fixture.run, &session, &candidate)
        .await
        .expect("the changed capability describes again");
    let execute = json!({"loadedReference": described.loaded_reference(), "selections": ["note"]});
    fixture
        .broker
        .authorize_broker_execution(&fixture.principal, &fixture.run, &session, &execute)
        .await
        .expect("the re-described capability executes under the same binding");

    // A changed host-policy fingerprint that still allows the capability
    // is drift; a denial is never reported as drift.
    *fixture
        .authority
        .policy_fingerprint
        .write()
        .expect("policy") = "current-policy-v2".to_owned();
    assert_stale(
        fixture
            .broker
            .authorize_broker_execution(&fixture.principal, &fixture.run, &session, &execute)
            .await
            .expect_err("a changed policy fingerprint voids the loaded contract"),
    );
    *fixture
        .authority
        .policy_fingerprint
        .write()
        .expect("policy") = "current-policy-v1".to_owned();
    fixture.authority.allowed.store(false, Ordering::SeqCst);
    assert!(matches!(
        fixture
            .broker
            .authorize_broker_execution(&fixture.principal, &fixture.run, &session, &execute)
            .await,
        Err(AiError::Forbidden)
    ));
}

#[tokio::test]
async fn discovery_cache_isolates_principals_sessions_and_rejects_index_drift() {
    let fixture = DiscoveryCacheFixture::new(4);
    let candidate = fixture.discover(&fixture.run).await;
    let mut other_run = fixture.run.clone();
    other_run.session_id = AiSessionId(Uuid::from_u128(999));
    assert!(matches!(
        fixture
            .broker
            .dispatch_describe(
                &fixture.principal,
                &other_run,
                &DiscoveryCacheFixture::session(),
                &candidate,
            )
            .await,
        Err(AiError::InvalidInput(_))
    ));
    let mut other = principal();
    if let AuthPrincipal::User(user) = &mut other {
        user.user_id = "another-user".to_owned();
    }
    assert!(matches!(
        fixture
            .broker
            .dispatch_describe(
                &other.reference(),
                &fixture.run,
                &DiscoveryCacheFixture::session(),
                &candidate,
            )
            .await,
        Err(AiError::InvalidInput(_))
    ));
    let mut forged = candidate.clone();
    forged["candidateFingerprint"] = json!("f".repeat(64));
    assert!(matches!(
        fixture
            .broker
            .dispatch_describe(
                &fixture.principal,
                &fixture.run,
                &DiscoveryCacheFixture::session(),
                &forged,
            )
            .await,
        Err(AiError::InvalidInput(_))
    ));
    *fixture.index.0.write().expect("index") = generated_index("target-policy-v2");
    assert!(matches!(
        fixture
            .broker
            .dispatch_describe(
                &fixture.principal,
                &fixture.run,
                &DiscoveryCacheFixture::session(),
                &candidate,
            )
            .await,
        Err(AiError::InvalidInput(_))
    ));
}

#[tokio::test]
async fn discovery_cache_expires_evicts_and_stays_optional() {
    let fixture = DiscoveryCacheFixture::new(1);
    let candidate = fixture.discover(&fixture.run).await;
    fixture.clock.advance_seconds(86_400);
    assert!(matches!(
        fixture
            .broker
            .dispatch_describe(
                &fixture.principal,
                &fixture.run,
                &DiscoveryCacheFixture::session(),
                &candidate,
            )
            .await,
        Err(AiError::InvalidInput(_))
    ));
    fixture.discover(&fixture.run).await;
    let mut other_run = fixture.run.clone();
    other_run.session_id = AiSessionId(Uuid::from_u128(999));
    fixture.discover(&other_run).await;
    assert!(matches!(
        fixture
            .broker
            .dispatch_describe(
                &fixture.principal,
                &fixture.run,
                &DiscoveryCacheFixture::session(),
                &candidate,
            )
            .await,
        Err(AiError::InvalidInput(_))
    ));
    fixture
        .broker
        .dispatch_describe(
            &fixture.principal,
            &other_run,
            &DiscoveryCacheFixture::session(),
            &candidate,
        )
        .await
        .expect("newest entry survives eviction");
    let mut uncached = fixture.broker.clone();
    uncached.discovery_cache = None;
    assert!(matches!(
        uncached
            .dispatch_describe(
                &fixture.principal,
                &other_run,
                &DiscoveryCacheFixture::session(),
                &candidate,
            )
            .await,
        Err(AiError::InvalidInput(_))
    ));
    for (ttl, capacity) in [
        (Duration::ZERO, 1),
        (Duration::days(8), 1),
        (Duration::days(1), 0),
        (Duration::days(1), 1_025),
    ] {
        assert!(
            uncached
                .clone()
                .with_discovery_cache(ttl, capacity)
                .is_err()
        );
    }
}

#[tokio::test]
async fn describe_exposes_compiler_owned_result_record_cost_bounds() {
    let principal = principal();
    let principal_reference = principal.reference();
    let current_index = Arc::new(CurrentIndex(RwLock::new(generated_index(
        "target-policy-v1",
    ))));
    let broker = AiCapabilityDiscoveryBroker::new(
        Arc::new(Resolver(principal)),
        current_index,
        Arc::new(Authority {
            allowed: AtomicBool::new(true),
            policy_fingerprint: RwLock::new("current-policy-v1".to_owned()),
        }),
        Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH)),
        Duration::seconds(30),
    )
    .expect("broker");
    let session = AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default())
        .expect("broker session");
    let run = run_binding();
    let discovery = broker
        .dispatch_discover(
            &principal_reference,
            &run,
            &session,
            &json!({
                "text": "reviewed application record",
                "kind": "generated_query",
                "maximumResults": 1
            }),
        )
        .await
        .expect("discovery");
    let candidate = &discovery["candidates"][0];
    let description = broker
        .dispatch_describe(
            &principal_reference,
            &run,
            &session,
            &json!({
                "capabilityId": candidate["capabilityId"],
                "candidateFingerprint": candidate["candidateFingerprint"]
            }),
        )
        .await
        .expect("description");
    assert_eq!(
        description.contract()["resultRecordCost"],
        json!({
            "maximumRootRecords": 1,
            "maximumTotalRecords": 100,
            "rootBoundRequired": false
        })
    );
}

#[test]
fn describe_bounds_the_complete_planning_contract_without_truncation() {
    let description = AiCapabilityDescription {
        loaded_reference: "a".repeat(64),
        capability_id: AiToolId::parse("jim.query.records.auto").expect("capability ID"),
        capability_kind: AiCapabilityKind::GeneratedQuery,
        capability_fingerprint: "b".repeat(64),
        operations: Vec::new(),
        contract: json!({"loadedReference": "a".repeat(64)}),
    };
    let bounded = description
        .clone()
        .with_plan_schema(
            json!({
                "type": "object",
                "properties": {},
                "required": [],
                "additionalProperties": false
            }),
            1_024,
        )
        .expect("small complete contract should fit");
    assert_eq!(bounded.contract()["planSchemaAvailable"], true);
    assert!(bounded.contract().get("planSchema").is_some());

    let oversized = description
        .with_plan_schema(json!({"description": "x".repeat(2_048)}), 1_024)
        .expect("oversized schema should become an explicit unavailable contract");
    assert_eq!(oversized.contract()["planSchemaAvailable"], false);
    assert!(oversized.contract().get("planSchema").is_none());
    assert!(serde_json::to_vec(oversized.contract()).is_ok_and(|value| value.len() <= 1_024));

    let oversized_metadata = AiCapabilityDescription {
        loaded_reference: "a".repeat(64),
        capability_id: AiToolId::parse("jim.query.records.auto").expect("capability ID"),
        capability_kind: AiCapabilityKind::GeneratedQuery,
        capability_fingerprint: "b".repeat(64),
        operations: Vec::new(),
        contract: json!({"description": "x".repeat(2_048)}),
    };
    assert!(matches!(
        oversized_metadata.with_plan_schema(json!({"type": "object"}), 1_024),
        Err(AiError::InvalidConfiguration(_))
    ));
}

#[test]
fn describe_attaches_the_shared_type_plan_schema_within_the_same_bound() {
    let filter = json!({
        "type": "object",
        "properties": {
            "eq": {"type": ["string", "null"], "maxLength": 4096},
            "ne": {"type": ["string", "null"], "maxLength": 4096},
            "contains": {"type": ["string", "null"], "maxLength": 4096},
        },
        "required": [],
        "additionalProperties": false,
    });
    let inline = json!({
        "type": "object",
        "properties": {
            "arguments": {
                "type": "object",
                "properties": {
                    "name": filter, "code": filter, "notes": filter, "owner": filter,
                },
                "required": [],
                "additionalProperties": false,
            },
        },
        "required": ["arguments"],
        "additionalProperties": false,
    });
    let shared = AiSharedTypePlanSchema::compile(&inline, &std::collections::BTreeMap::new())
        .expect("shared types");
    assert_eq!(shared.types().len(), 1);
    let description = || AiCapabilityDescription {
        loaded_reference: "a".repeat(64),
        capability_id: AiToolId::parse("records.lookup").expect("id"),
        capability_kind: AiCapabilityKind::GeneratedQuery,
        capability_fingerprint: "b".repeat(64),
        operations: Vec::new(),
        contract: json!({"version": AI_CAPABILITY_BROKER_VERSION}),
    };

    let attached = description()
        .with_shared_type_plan_schema(&shared, 64 * 1_024)
        .expect("shared plan schema")
        .into_model_result();
    assert_eq!(attached["planSchemaAvailable"], true);
    assert_eq!(attached["planSchema"], shared.to_model_schema());
    assert!(
        attached["planSchemaTypeReferences"]
            .as_str()
            .expect("reference note")
            .contains("planSchema.types")
    );
    let shared_bytes = serde_json::to_vec(&attached).expect("shared").len();
    let inline_bytes = serde_json::to_vec(
        &description()
            .with_plan_schema(inline.clone(), 64 * 1_024)
            .expect("inline plan schema")
            .into_model_result(),
    )
    .expect("inline")
    .len();
    assert!(shared_bytes < inline_bytes);

    // A bound the inline schema exceeds can still admit the shared one.
    let bound = u32::try_from((shared_bytes + inline_bytes) / 2).expect("bound");
    assert_eq!(
        description()
            .with_plan_schema(inline, bound)
            .expect("oversized inline schema")
            .into_model_result()["planSchemaAvailable"],
        false
    );
    assert_eq!(
        description()
            .with_shared_type_plan_schema(&shared, bound)
            .expect("shared schema within the bound")
            .into_model_result()["planSchemaAvailable"],
        true
    );

    // A schema with nothing to share is attached unchanged, without a note.
    let plain = json!({"type": "object", "properties": {}, "additionalProperties": false});
    let unshared = AiSharedTypePlanSchema::compile(&plain, &std::collections::BTreeMap::new())
        .expect("no shared types");
    let attached = description()
        .with_shared_type_plan_schema(&unshared, 64 * 1_024)
        .expect("plain plan schema")
        .into_model_result();
    assert_eq!(attached["planSchema"], plain);
    assert!(attached.get("planSchemaTypeReferences").is_none());
}
