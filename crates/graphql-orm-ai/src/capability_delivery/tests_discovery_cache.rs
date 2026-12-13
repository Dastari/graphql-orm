//! Discovery cache, schema drift and run isolation tests.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use agql_auth::{AuthPrincipal, Clock};
use serde_json::json;
use time::Duration;
use uuid::Uuid;

use super::definitions::discovery_definition;
use super::tests::{
    DiscoveryCacheFixture, assert_input_error, definition, generated_index,
    generated_index_with_schema, principal,
};
use super::{
    AI_CAPABILITY_SELECTION_STALE, AI_CAPABILITY_STALE, AiCapabilityBrokerOperation,
    AiCapabilityDeliveryMode, AiCapabilityDeliveryTurn, AiProviderCapabilitySessionBinding,
    capability_broker_definitions,
};
use crate::{
    AiCapabilityIndex, AiCapabilityIndexSet, AiError, AiRunId, AiSessionId, ModelReasoningEffort,
    ProviderCapabilities,
};

#[tokio::test]
async fn discovery_cache_answers_only_the_run_its_references_were_issued_to() {
    let mut fixture = DiscoveryCacheFixture::new(4);
    fixture.principal.expires_at = Some(fixture.clock.now() + Duration::minutes(75));
    let candidate = fixture.discover(&fixture.run).await;
    // A fresh session of the issuing run resolves the reference from the
    // cache.
    let first_session = DiscoveryCacheFixture::session();
    let first = fixture
        .broker
        .dispatch_describe(&fixture.principal, &fixture.run, &first_session, &candidate)
        .await
        .expect("cached candidate describes in the issuing run");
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

    // No later run, and no other attempt of this run, resolves it, so a
    // reference never crosses runs through the cache.
    fixture.clock.advance_seconds(3_600);
    fixture.principal.expires_at = Some(fixture.clock.now() + Duration::minutes(75));
    let mut next_run = fixture.run.clone();
    next_run.run_id = AiRunId(Uuid::from_u128(200));
    next_run.attempt_id = Uuid::from_u128(201);
    let mut next_attempt = fixture.run.clone();
    next_attempt.attempt_id = Uuid::from_u128(202);
    let mut next_provider_session = fixture.run.clone();
    next_provider_session.provider_session_fingerprint = "provider-session-v2".to_owned();
    for run in [&next_run, &next_attempt, &next_provider_session] {
        let session = DiscoveryCacheFixture::session();
        let error = fixture
            .broker
            .clone()
            .dispatch_describe(&fixture.principal, run, &session, &candidate)
            .await
            .expect_err("another run holds no selection");
        assert_input_error(&error, AI_CAPABILITY_SELECTION_STALE);
        assert_eq!(session.amplification().describe_calls, 0);
    }

    // The next run discovers again and loads with fresh fences.
    let rediscovered = fixture.discover(&next_run).await;
    assert_ne!(
        rediscovered["candidateReference"], candidate["candidateReference"],
        "every discovery issues fresh references"
    );
    let next_session = DiscoveryCacheFixture::session();
    let next = fixture
        .broker
        .dispatch_describe(&fixture.principal, &next_run, &next_session, &rediscovered)
        .await
        .expect("rediscovered candidate describes");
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
                &rediscovered,
            )
            .await,
        Err(AiError::Forbidden)
    ));
}

fn schema_changed_index() -> Arc<AiCapabilityIndex> {
    generated_index_with_schema(
        "generated-read-application",
        "generated-read",
        "target-policy-v1",
        Some("note"),
        false,
    )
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
    forged["candidateReference"] = json!("f".repeat(64));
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

    // A changed host-policy fingerprint that still admits the same view
    // shows the principal nothing new: the binding is refreshed and the
    // call proceeds. A denial is never reported as drift.
    *fixture
        .authority
        .policy_fingerprint
        .write()
        .expect("policy") = "current-policy-v2".to_owned();
    fixture
        .broker
        .authorize_broker_execution(&fixture.principal, &fixture.run, &session, &execute)
        .await
        .expect("a changed policy fingerprint refreshes the loaded binding");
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
    forged["candidateReference"] = json!("f".repeat(64));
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
    // A target-policy change shows the principal nothing new: the
    // cached candidate loads from the current index.
    *fixture.index.0.write().expect("index") = generated_index("target-policy-v2");
    fixture
        .broker
        .dispatch_describe(
            &fixture.principal,
            &fixture.run,
            &DiscoveryCacheFixture::session(),
            &candidate,
        )
        .await
        .expect("target-policy change refreshes");
    // A schema change it can see is drift.
    *fixture.index.0.write().expect("index") = schema_changed_index();
    let error = fixture
        .broker
        .dispatch_describe(
            &fixture.principal,
            &fixture.run,
            &DiscoveryCacheFixture::session(),
            &candidate,
        )
        .await
        .expect_err("visible drift");
    assert_input_error(&error, AI_CAPABILITY_STALE);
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
    let evicted = fixture.discover(&fixture.run).await;
    let mut other_run = fixture.run.clone();
    other_run.session_id = AiSessionId(Uuid::from_u128(999));
    let newest = fixture.discover(&other_run).await;
    assert!(matches!(
        fixture
            .broker
            .dispatch_describe(
                &fixture.principal,
                &fixture.run,
                &DiscoveryCacheFixture::session(),
                &evicted,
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
            &newest,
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
                &newest,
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
