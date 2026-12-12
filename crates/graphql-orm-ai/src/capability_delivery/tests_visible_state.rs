//! Candidate reference and hidden-state independence tests.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};

use agql_auth::FixedClock;
use serde_json::json;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::tests::{
    Authority, CurrentIndexes, DiscoveryCacheFixture, EntityBrokerFixture, Resolver,
    assert_input_error, first_page, generated_index_for, generated_index_with_roots,
    generated_index_with_schema, more, principal, principal_named, run_binding,
    two_root_entity_index, without_references,
};
use super::{
    AI_CAPABILITY_SELECTION_STALE, AI_CAPABILITY_STALE, AiCapabilityBrokerSession,
    AiCapabilityDeliveryLimits, AiCapabilityDiscoveryBroker,
};
use crate::{
    AiCapabilityIndex, AiCapabilityIndexSet, AiCapabilityKind, AiError, AiRunId, AiSessionId,
};

/// What one principal sees of the `Record` entity through discover and
/// describe, when `RecordBySubject` carries `hidden_description` and,
/// with `deny_hidden`, host policy denies it that root.
async fn observe_record_entity(
    user_id: &str,
    hidden_description: &str,
    deny_hidden: bool,
) -> (serde_json::Value, serde_json::Value) {
    let fixture = EntityBrokerFixture::with_principal(
        principal_named(user_id),
        generated_index_with_roots(
            "generated-read-application",
            "generated-read",
            "target-policy-v1",
            None,
            Some(hidden_description),
        ),
    );
    if deny_hidden {
        fixture.deny("RecordBySubject");
    }
    let discovered = fixture.discover().await;
    let described = fixture
        .describe()
        .await
        .expect("describe")
        .into_model_result();
    (
        without_references(discovered),
        without_references(described),
    )
}

#[tokio::test]
async fn discover_and_describe_never_vary_with_hidden_operations() {
    const HIDDEN: &str = "Read one reviewed application record by its subject heading.";
    const REVISED: &str = "Read one reviewed application record by its revised subject heading.";
    // `restricted` is denied RecordBySubject; `full` may use both roots.
    let restricted = observe_record_entity("restricted-user", HIDDEN, true).await;
    let revised = observe_record_entity("restricted-user", REVISED, true).await;
    // A change to a root host policy hides changes nothing this
    // principal receives: no index, entry or candidate fingerprint, and
    // no other artifact, follows it.
    assert_eq!(restricted, revised);
    for response in [&restricted.0, &restricted.1] {
        let text = response.to_string();
        assert!(!text.contains("RecordBySubject"), "{text}");
        assert!(!text.contains("heading"), "{text}");
    }

    // Two principals with different policy see the operation they share
    // identically, and the same candidate apart from the operation list.
    let full = observe_record_entity("full-user", HIDDEN, false).await;
    let shared = |described: &serde_json::Value| {
        described["operations"]
            .as_array()
            .expect("operations")
            .iter()
            .find(|operation| operation["operation"] == "GeneratedRecord")
            .cloned()
            .expect("shared operation")
    };
    assert_eq!(shared(&full.1), shared(&restricted.1));
    assert_eq!(full.1["operations"].as_array().map(Vec::len), Some(2));
    let mut full_candidate = full.0["candidates"][0].clone();
    full_candidate["operations"] = restricted.0["candidates"][0]["operations"].clone();
    assert_eq!(full_candidate, restricted.0["candidates"][0]);
    let mut full_discovery = full.0.clone();
    full_discovery["candidates"] = restricted.0["candidates"].clone();
    assert_eq!(full_discovery, restricted.0);
    for key in [
        "version",
        "capabilityId",
        "kind",
        "name",
        "description",
        "namespace",
        "entity",
        "risk",
        "approval",
        "usage",
    ] {
        assert_eq!(full.1[key], restricted.1[key], "{key}");
    }
}

#[tokio::test]
async fn discover_references_resolve_only_for_the_issuing_run() {
    let fixture = EntityBrokerFixture::new();
    let discovered = fixture.discover().await;
    assert!(discovered.get("indexFingerprint").is_none(), "{discovered}");
    let candidate = discovered["candidates"][0].clone();
    assert!(candidate.get("candidateFingerprint").is_none());
    let arguments = json!({
        "capabilityId": candidate["capabilityId"],
        "candidateReference": candidate["candidateReference"],
    });
    // The same (cloned) session under another run, attempt, provider
    // session, AI session or principal resolves nothing.
    let mut other_run = fixture.run.clone();
    other_run.run_id = AiRunId::new();
    let mut other_attempt = fixture.run.clone();
    other_attempt.attempt_id = Uuid::new_v4();
    let mut other_provider_session = fixture.run.clone();
    other_provider_session.provider_session_fingerprint = "provider-session-v2".to_owned();
    let mut other_session = fixture.run.clone();
    other_session.session_id = AiSessionId::new();
    for run in [
        other_run,
        other_attempt,
        other_provider_session,
        other_session,
    ] {
        let error = fixture
            .broker
            .dispatch_describe(
                &fixture.principal,
                &run,
                &fixture.session.clone(),
                &arguments,
            )
            .await
            .expect_err("another run");
        assert_input_error(&error, AI_CAPABILITY_SELECTION_STALE);
    }
    let error = fixture
        .broker
        .dispatch_describe(
            &principal_named("another-user").reference(),
            &fixture.run,
            &fixture.session,
            &arguments,
        )
        .await
        .expect_err("another principal");
    assert_input_error(&error, AI_CAPABILITY_SELECTION_STALE);
    // A fresh session of the same run, without the discovery cache,
    // holds nothing either.
    let error = fixture
        .broker
        .dispatch_describe(
            &fixture.principal,
            &fixture.run,
            &DiscoveryCacheFixture::session(),
            &arguments,
        )
        .await
        .expect_err("fresh session");
    assert_input_error(&error, AI_CAPABILITY_SELECTION_STALE);
    // The server-held entry fingerprint is no substitute: an earlier
    // contract's candidateFingerprint is an unheld selection.
    let entity = fixture.entity_id();
    let entry = fixture
        .index
        .0
        .read()
        .expect("index")
        .entries()
        .find(|entry| entry.id == entity)
        .expect("entity entry")
        .fingerprint
        .clone();
    let error = fixture
        .broker
        .dispatch_describe(
            &fixture.principal,
            &fixture.run,
            &fixture.session,
            &json!({"capabilityId": entity.as_str(), "candidateFingerprint": entry}),
        )
        .await
        .expect_err("entry fingerprint");
    assert_input_error(&error, AI_CAPABILITY_SELECTION_STALE);
    // A reference named under another capability resolves nothing.
    let error = fixture
        .broker
        .dispatch_describe(
            &fixture.principal,
            &fixture.run,
            &fixture.session,
            &json!({
                "capabilityId": fixture.root_id("GeneratedRecord").as_str(),
                "candidateReference": candidate["candidateReference"],
            }),
        )
        .await
        .expect_err("another capability");
    assert_input_error(&error, AI_CAPABILITY_SELECTION_STALE);
    let described = fixture
        .broker
        .dispatch_describe(
            &fixture.principal,
            &fixture.run,
            &fixture.session,
            &arguments,
        )
        .await
        .expect("issuing run");
    assert!(described.contract().get("candidateFingerprint").is_none());
    // Discovering again issues a fresh reference; both stay usable in
    // the issuing run.
    let again = fixture.discover().await["candidates"][0]["candidateReference"].clone();
    assert_ne!(again, candidate["candidateReference"]);
}

/// The `Record` entity with both roots, `RecordBySubject` described by
/// `hidden_description` and, with `note`, one more `Record` field.
fn record_roots_index(hidden_description: &str, note: bool) -> Arc<AiCapabilityIndex> {
    generated_index_with_roots(
        "generated-read-application",
        "generated-read",
        "target-policy-v1",
        note.then_some("note"),
        Some(hidden_description),
    )
}

const HIDDEN_ROOT: &str = "Read one reviewed application record by its subject heading.";

const REVISED_HIDDEN_ROOT: &str =
    "Read one reviewed application record by its revised subject heading.";

#[tokio::test]
async fn hidden_only_revisions_keep_candidate_loaded_and_continuation_references() {
    let fixture = EntityBrokerFixture::with_principal(
        principal_named("restricted-user"),
        record_roots_index(HIDDEN_ROOT, false),
    );
    fixture.deny("RecordBySubject");
    let held = fixture.discover().await["candidates"][0].clone();
    let (described, first) = first_page(&fixture, "GeneratedRecord").await;
    let loaded = described.loaded_reference().to_owned();
    let continuation = fixture
        .broker
        .record_continuation(&fixture.session, &first, &more("cursor-1"))
        .expect("continuation");
    let before = fixture.index.0.read().expect("index").clone();

    // Only the root this principal is denied changes: every server-side
    // fingerprint moves, but nothing it was shown does.
    *fixture.index.0.write().expect("index") = record_roots_index(REVISED_HIDDEN_ROOT, false);
    let after = fixture.index.0.read().expect("index").clone();
    assert_ne!(before.fingerprint(), after.fingerprint());
    let root = fixture.root_id("GeneratedRecord");
    let old_root = before
        .entry(&root)
        .expect("root")
        .capability_fingerprint
        .clone();
    let new_root = after
        .entry(&root)
        .expect("root")
        .capability_fingerprint
        .clone();
    assert_ne!(old_root, new_root, "the catalogue-wide fingerprint moved");

    // The held candidate still describes, to the same view.
    let redescribed = fixture
        .broker
        .dispatch_describe(
            &fixture.principal,
            &fixture.run,
            &fixture.session,
            &json!({
                "capabilityId": held["capabilityId"],
                "candidateReference": held["candidateReference"],
            }),
        )
        .await
        .expect("held candidate after a hidden-only revision");
    assert_eq!(
        without_references(redescribed.into_model_result()),
        without_references(described.contract().clone())
    );
    // The loaded reference still expands types and executes, against
    // the exact current root.
    fixture
        .broker
        .dispatch_describe_type(
            &fixture.principal,
            &fixture.run,
            &fixture.session,
            &json!({"loadedReference": loaded, "operation": "GeneratedRecord", "type": "select"}),
        )
        .await
        .expect("describe_type after a hidden-only revision");
    let executed = fixture
        .execute(json!({
            "loadedReference": loaded,
            "operation": "GeneratedRecord",
            "arguments": [{"name": "recordId", "value": "record-1"}],
            "selections": ["subject"],
        }))
        .await
        .expect("execute after a hidden-only revision");
    assert_eq!(executed.capability_fingerprint(), new_root);
    assert_eq!(executed.audit_reference(), loaded);
    // The continuation of the first page continues against it too.
    let second = fixture
        .execute(json!({
            "loadedReference": loaded,
            "continuation": continuation.handle(),
        }))
        .await
        .expect("continuation after a hidden-only revision");
    assert_eq!(second.capability_fingerprint(), new_root);
    assert_eq!(second.plan(), first.plan());

    // A change this principal can see is still stale everywhere.
    let held = fixture.discover().await["candidates"][0].clone();
    *fixture.index.0.write().expect("index") = record_roots_index(REVISED_HIDDEN_ROOT, true);
    let stale = [
        fixture
            .broker
            .dispatch_describe(
                &fixture.principal,
                &fixture.run,
                &fixture.session,
                &json!({
                    "capabilityId": held["capabilityId"],
                    "candidateReference": held["candidateReference"],
                }),
            )
            .await
            .map(|_| ())
            .expect_err("visible change at describe"),
        fixture
            .execute(json!({
                "loadedReference": loaded,
                "operation": "GeneratedRecord",
                "arguments": [{"name": "recordId", "value": "record-1"}],
                "selections": ["subject"],
            }))
            .await
            .map(|_| ())
            .expect_err("visible change at execute"),
    ];
    for error in &stale {
        assert_input_error(error, AI_CAPABILITY_STALE);
    }

    // The same revision is visible to a principal that may use the
    // revised root, so its loaded reference is stale.
    let full = EntityBrokerFixture::with_principal(
        principal_named("full-user"),
        record_roots_index(HIDDEN_ROOT, false),
    );
    let described = full.describe().await.expect("describe");
    *full.index.0.write().expect("index") = record_roots_index(REVISED_HIDDEN_ROOT, false);
    let error = full
        .execute(json!({
            "loadedReference": described.loaded_reference(),
            "operation": "GeneratedRecord",
            "arguments": [{"name": "recordId", "value": "record-1"}],
            "selections": ["subject"],
        }))
        .await
        .expect_err("visible revision");
    assert_input_error(&error, AI_CAPABILITY_STALE);
}

#[tokio::test]
async fn references_resolve_only_against_their_issuing_snapshot() {
    // Eviction: a session retaining one search drops the first
    // search's references with it.
    let mut fixture = EntityBrokerFixture::new();
    fixture.session = AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits {
        maximum_retained_searches: 1,
        ..AiCapabilityDeliveryLimits::default()
    })
    .expect("session");
    let evicted = fixture.discover().await["candidates"][0].clone();
    let newest = fixture.discover().await["candidates"][0].clone();
    let describe = |candidate: &serde_json::Value| {
        json!({
            "capabilityId": candidate["capabilityId"],
            "candidateReference": candidate["candidateReference"],
        })
    };
    let error = fixture
        .broker
        .dispatch_describe(
            &fixture.principal,
            &fixture.run,
            &fixture.session,
            &describe(&evicted),
        )
        .await
        .expect_err("evicted issuing search");
    assert_input_error(&error, AI_CAPABILITY_SELECTION_STALE);
    fixture
        .broker
        .dispatch_describe(
            &fixture.principal,
            &fixture.run,
            &fixture.session,
            &describe(&newest),
        )
        .await
        .expect("retained issuing search");
    // A browse retains its own snapshot and evicts the discovery.
    let namespace = newest["namespace"].clone();
    let browsed = fixture
        .browse(json!({"level": "capabilities", "namespace": namespace}))
        .await
        .expect("browse")["capabilities"][0]
        .clone();
    let error = fixture
        .broker
        .dispatch_describe(
            &fixture.principal,
            &fixture.run,
            &fixture.session,
            &describe(&newest),
        )
        .await
        .expect_err("evicted by browse");
    assert_input_error(&error, AI_CAPABILITY_SELECTION_STALE);
    fixture
        .broker
        .dispatch_describe(
            &fixture.principal,
            &fixture.run,
            &fixture.session,
            &describe(&browsed),
        )
        .await
        .expect("browsed reference");

    // An unrelated target change: references and loaded handles of the
    // first target stay usable, before and after rediscovery, each
    // against its own snapshot.
    let first = generated_index_for("first-application", "first-read", "first-policy-v1");
    let second = generated_index_for("second-application", "second-read", "second-policy-v1");
    let first_id = first
        .entries()
        .find(|entry| entry.kind == AiCapabilityKind::GeneratedEntity)
        .expect("first entity")
        .id
        .clone();
    let indexes = Arc::new(CurrentIndexes(RwLock::new(Arc::new(
        AiCapabilityIndexSet::compile([Arc::clone(&first), second]).expect("set"),
    ))));
    let principal = principal();
    let principal_reference = principal.reference();
    let broker = AiCapabilityDiscoveryBroker::new(
        Arc::new(Resolver(principal)),
        indexes.clone(),
        Arc::new(Authority {
            allowed: AtomicBool::new(true),
            policy_fingerprint: RwLock::new("current-policy-v1".to_owned()),
        }),
        Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH)),
        Duration::seconds(30),
    )
    .expect("broker");
    let run = run_binding();
    let session = DiscoveryCacheFixture::session();
    let discover = || async {
        let found = broker
            .dispatch_discover(
                &principal_reference,
                &run,
                &session,
                &json!({"text": "reviewed record", "kind": "generated_entity", "maximumResults": 4}),
            )
            .await
            .expect("discover");
        found["candidates"]
            .as_array()
            .expect("candidates")
            .iter()
            .find(|candidate| candidate["capabilityId"] == first_id.as_str())
            .cloned()
            .expect("first-target candidate")
    };
    let held = discover().await;
    let loaded = broker
        .dispatch_describe(&principal_reference, &run, &session, &describe(&held))
        .await
        .expect("describe")
        .loaded_reference()
        .to_owned();
    *indexes.0.write().expect("indexes") = Arc::new(
        AiCapabilityIndexSet::compile([
            Arc::clone(&first),
            generated_index_with_schema(
                "second-application",
                "second-read",
                "second-policy-v1",
                Some("note"),
                false,
            ),
        ])
        .expect("set"),
    );
    let rediscovered = discover().await;
    for candidate in [&held, &rediscovered] {
        broker
            .dispatch_describe(&principal_reference, &run, &session, &describe(candidate))
            .await
            .expect("first-target reference after an unrelated target change");
    }
    broker
        .authorize_broker_execution(
            &principal_reference,
            &run,
            &session,
            &json!({"loadedReference": loaded, "selections": ["recordId"]}),
        )
        .await
        .expect("first-target execution after an unrelated target change");
}

#[tokio::test]
async fn sibling_policy_changes_give_the_same_outcome_with_or_without_hidden_drift() {
    let mut outcomes = Vec::new();
    for hidden_drift in [false, true] {
        let fixture = EntityBrokerFixture::new();
        let held = fixture.discover().await["candidates"][0].clone();
        let described = fixture.describe().await.expect("describe");
        let loaded = described.loaded_reference().to_owned();
        // A sibling of the operation used is revoked; optionally the
        // target policy changes too, which this principal cannot see.
        fixture.deny("RecordBySubject");
        if hidden_drift {
            *fixture.index.0.write().expect("index") = two_root_entity_index("target-policy-v2");
        }
        let describe_type = fixture
            .broker
            .dispatch_describe_type(
                &fixture.principal,
                &fixture.run,
                &fixture.session,
                &json!({"loadedReference": loaded, "operation": "GeneratedRecord", "type": "select"}),
            )
            .await
            .map(|_| ());
        let execute = fixture
            .execute(json!({
                "loadedReference": loaded,
                "operation": "GeneratedRecord",
                "selections": ["recordId"],
            }))
            .await
            .map(|_| ());
        let redescribe = fixture
            .broker
            .dispatch_describe(
                &fixture.principal,
                &fixture.run,
                &fixture.session,
                &json!({
                    "capabilityId": held["capabilityId"],
                    "candidateReference": held["candidateReference"],
                }),
            )
            .await
            .map(|_| ());
        for outcome in [&describe_type, &execute, &redescribe] {
            let error = outcome.as_ref().expect_err("the admitted view changed");
            assert_input_error(error, AI_CAPABILITY_STALE);
        }
        outcomes.push(format!("{describe_type:?} {execute:?} {redescribe:?}"));
    }
    assert_eq!(outcomes[0], outcomes[1]);
}

#[tokio::test]
async fn a_legacy_candidate_fingerprint_is_an_unheld_selection_before_parsing() {
    let fixture = EntityBrokerFixture::new();
    for arguments in [
        json!({"capabilityId": "x", "candidateFingerprint": null}),
        json!({"candidateFingerprint": "f".repeat(64), "candidateReference": "e".repeat(64), "capabilityId": "x"}),
        json!({"candidateFingerprint": 7, "capabilityId": 5, "unknown": true}),
        json!({"candidateFingerprint": "f".repeat(64)}),
    ] {
        let error = fixture
            .broker
            .dispatch_describe(
                &fixture.principal,
                &fixture.run,
                &fixture.session,
                &arguments,
            )
            .await
            .expect_err("legacy selection");
        assert_input_error(&error, AI_CAPABILITY_SELECTION_STALE);
    }
    // Without the legacy member, malformed arguments stay malformed.
    let error = fixture
        .broker
        .dispatch_describe(
            &fixture.principal,
            &fixture.run,
            &fixture.session,
            &json!({"capabilityId": 5, "unknown": true}),
        )
        .await
        .expect_err("malformed");
    assert!(
        matches!(&error, AiError::InvalidInput(message) if message != AI_CAPABILITY_SELECTION_STALE),
        "{error:?}"
    );
}
