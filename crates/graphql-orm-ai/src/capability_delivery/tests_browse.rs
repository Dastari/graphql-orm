//! Hierarchical browse tests.

use std::sync::{Arc, RwLock};

use agql_auth::FixedClock;
use serde_json::json;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::tests::{
    CurrentIndex, DiscoveryCacheFixture, EntityBrokerFixture, PermittedSet, Resolver,
    assert_input_error, brokering, large_static_index, principal, run_binding,
};
use super::{
    AI_CAPABILITY_BROKER_VERSION, AI_CAPABILITY_BROWSE_MAXIMUM_OFFSET,
    AI_CAPABILITY_SELECTION_STALE, AiCapabilityBrokerSession, AiCapabilityDiscoveryBroker,
};
use crate::{AiCapabilityKind, AiError, AiRunId};

#[tokio::test]
async fn browse_lists_the_hierarchy_after_host_policy_and_feeds_describe() {
    let fixture = EntityBrokerFixture::new();
    let namespaces = fixture
        .browse(json!({"level": "namespaces"}))
        .await
        .expect("namespaces");
    assert_eq!(namespaces["version"], AI_CAPABILITY_BROKER_VERSION);
    // Browse keeps canonical fingerprints server-side.
    assert!(namespaces.get("indexFingerprint").is_none(), "{namespaces}");
    let listed = namespaces["namespaces"].as_array().expect("namespaces");
    assert_eq!(listed.len(), 1, "{namespaces}");
    // A namespace is listed without a count, which would need every
    // entry decided.
    assert_eq!(listed[0].as_object().map(|object| object.len()), Some(1));
    let namespace = listed[0]["namespace"]
        .as_str()
        .expect("namespace")
        .to_owned();

    let capabilities = fixture
        .browse(json!({"level": "capabilities", "namespace": namespace}))
        .await
        .expect("capabilities");
    let candidate = capabilities["capabilities"][0].clone();
    assert_eq!(candidate["kind"], "generated_entity", "{capabilities}");
    assert_eq!(candidate["entity"], "Record");
    assert_eq!(capabilities["nextOffset"], serde_json::Value::Null);
    assert!(capabilities.get("indexFingerprint").is_none());
    // An opaque reference replaces the entry fingerprint.
    let entity_fingerprint = fixture
        .index
        .0
        .read()
        .expect("index")
        .entries()
        .find(|entry| entry.kind == AiCapabilityKind::GeneratedEntity)
        .expect("entity")
        .fingerprint
        .clone();
    assert!(
        candidate.get("candidateFingerprint").is_none(),
        "{candidate}"
    );
    assert!(!capabilities.to_string().contains(&entity_fingerprint));
    assert!(crate::valid_sha256(
        candidate["candidateReference"].as_str().expect("reference")
    ));

    let operations = fixture
        .browse(json!({"level": "operations", "namespace": namespace, "entity": "Record"}))
        .await
        .expect("operations");
    assert_eq!(
        operations["capability"]["capabilityId"],
        candidate["capabilityId"]
    );
    // The header lists no operations: the page below is the only list.
    assert!(
        operations["capability"].get("operations").is_none(),
        "{operations}"
    );
    assert!(!operations.to_string().contains(&entity_fingerprint));
    let names = operations["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .map(|operation| operation["operation"].clone())
        .collect::<Vec<_>>();
    assert_eq!(names, [json!("GeneratedRecord"), json!("RecordBySubject")]);
    assert!(operations.to_string().contains("subject heading"));

    // A browsed candidate is describable without discovery, by its
    // reference, which only this run resolves.
    let describe = |arguments: serde_json::Value, session: AiCapabilityBrokerSession| {
        let fixture = &fixture;
        async move {
            fixture
                .broker
                .dispatch_describe(&fixture.principal, &fixture.run, &session, &arguments)
                .await
        }
    };
    let reference = candidate["candidateReference"].clone();
    let mut altered = reference.as_str().expect("reference").to_owned();
    let last = altered.pop().expect("reference");
    altered.push(if last == '0' { '1' } else { '0' });
    for (arguments, session) in [
        (
            json!({"capabilityId": candidate["capabilityId"], "candidateReference": altered}),
            fixture.session.clone(),
        ),
        (
            json!({"capabilityId": candidate["capabilityId"], "candidateReference": reference}),
            DiscoveryCacheFixture::session(),
        ),
    ] {
        let error = describe(arguments, session)
            .await
            .expect_err("unheld reference");
        assert_input_error(&error, AI_CAPABILITY_SELECTION_STALE);
    }
    let error = describe(
        json!({
            "capabilityId": candidate["capabilityId"],
            "candidateReference": reference,
            "candidateFingerprint": entity_fingerprint,
        }),
        fixture.session.clone(),
    )
    .await
    .expect_err("both selectors");
    assert!(matches!(error, AiError::InvalidInput(_)), "{error:?}");
    let described = describe(
        json!({"capabilityId": candidate["capabilityId"], "candidateReference": reference}),
        fixture.session.clone(),
    )
    .await
    .expect("browsed candidate describes");
    assert_eq!(described.operations().len(), 2);
    assert_eq!(fixture.session.amplification().browse_calls, 3);
    assert_eq!(fixture.session.amplification().discover_calls, 0);

    // Paging is over admitted entries only.
    let paged = fixture
        .browse(
            json!({"level": "operations", "namespace": namespace, "entity": "Record", "limit": 1}),
        )
        .await
        .expect("first operation page");
    assert_eq!(paged["operations"].as_array().map(Vec::len), Some(1));
    assert_eq!(paged["nextOffset"], 1);
    fixture.deny("RecordBySubject");
    let paged = fixture
        .browse(
            json!({"level": "operations", "namespace": namespace, "entity": "Record", "limit": 1}),
        )
        .await
        .expect("first operation page");
    assert_eq!(paged["nextOffset"], serde_json::Value::Null, "{paged}");
    let denied_root = fixture
        .browse(json!({"level": "operations", "namespace": namespace, "entity": "Record"}))
        .await
        .expect("operations");
    assert!(
        !denied_root.to_string().contains("RecordBySubject"),
        "{denied_root}"
    );
    assert!(
        !denied_root.to_string().contains("subject heading"),
        "{denied_root}"
    );

    // With every root denied nothing of the entity is listed at any
    // level, and the response matches one for an unknown entity.
    fixture.deny("GeneratedRecord");
    let empty = fixture
        .browse(json!({"level": "namespaces"}))
        .await
        .expect("namespaces");
    assert_eq!(empty["namespaces"], json!([]), "{empty}");
    let none = fixture
        .browse(json!({"level": "capabilities", "namespace": namespace}))
        .await
        .expect("capabilities");
    assert_eq!(none["capabilities"], json!([]), "{none}");
    let denied = fixture
        .browse(json!({"level": "operations", "namespace": namespace, "entity": "Record"}))
        .await
        .expect("operations");
    let unknown = fixture
        .browse(json!({"level": "operations", "namespace": namespace, "entity": "Unknown"}))
        .await
        .expect("operations");
    assert_eq!(denied, unknown);
    assert_eq!(denied["capability"], serde_json::Value::Null);
}

#[tokio::test]
async fn browse_refuses_malformed_levels_and_bounds() {
    let fixture = EntityBrokerFixture::new();
    for arguments in [
        json!({"level": "namespaces", "namespace": "generated-read"}),
        json!({"level": "namespaces", "entity": "Record"}),
        json!({"level": "capabilities"}),
        json!({"level": "operations", "namespace": "generated-read"}),
        json!({"level": "capabilities", "namespace": "generated-read", "limit": 0}),
        json!({"level": "capabilities", "namespace": "generated-read", "limit": 33}),
        json!({
            "level": "capabilities",
            "namespace": "generated-read",
            "offset": AI_CAPABILITY_BROWSE_MAXIMUM_OFFSET + 1,
        }),
        json!({"level": "capabilities", "namespace": " "}),
        json!({"level": "targets"}),
        json!({"level": "namespaces", "text": "record"}),
    ] {
        let error = fixture
            .browse(arguments.clone())
            .await
            .expect_err("malformed");
        assert!(
            matches!(error, AiError::InvalidInput(_)),
            "{arguments}: {error:?}"
        );
    }
    assert_eq!(fixture.session.amplification().browse_calls, 0);
}

#[tokio::test]
async fn browse_over_a_small_policy_batch_still_answers_and_denied_matches_unknown() {
    let mut fixture = EntityBrokerFixture::new();
    let namespace = fixture
        .browse(json!({"level": "namespaces"}))
        .await
        .expect("namespaces")["namespaces"][0]["namespace"]
        .clone();
    // A deep offset that the largest index set can reach is accepted.
    let deep = fixture
        .browse(json!({
            "level": "capabilities",
            "namespace": namespace,
            "offset": AI_CAPABILITY_BROWSE_MAXIMUM_OFFSET,
        }))
        .await
        .expect("deep offset");
    assert_eq!(deep["capabilities"], json!([]));
    let without_references = |mut page: serde_json::Value| {
        for path in ["/capability", "/capabilities/0"] {
            if let Some(object) = page.pointer_mut(path).and_then(|v| v.as_object_mut()) {
                object.remove("candidateReference");
            }
        }
        if let Some(operations) = page["operations"].as_array_mut() {
            for operation in operations {
                let reference = operation
                    .as_object_mut()
                    .expect("operation object")
                    .remove("candidateReference")
                    .expect("operation reference");
                assert!(crate::valid_sha256(
                    reference.as_str().expect("reference string")
                ));
            }
        }
        page
    };
    let unbounded = without_references(
        fixture
            .browse(json!({"level": "operations", "namespace": namespace, "entity": "Record"}))
            .await
            .expect("unbounded"),
    );
    // The entity and its two roots are three decisions: a smaller
    // policy batch decides them alone, with the same response.
    fixture.broker = fixture
        .broker
        .clone()
        .with_maximum_discovery_authorizations(2)
        .expect("bound");
    let bounded = without_references(
        fixture
            .browse(json!({"level": "operations", "namespace": namespace, "entity": "Record"}))
            .await
            .expect("bounded"),
    );
    assert_eq!(bounded, unbounded);
    // A denied entity answers exactly as an unknown one.
    fixture.deny("GeneratedRecord");
    fixture.deny("RecordBySubject");
    for level in ["capabilities", "operations"] {
        let denied = fixture
            .browse(json!({"level": level, "namespace": namespace, "entity": "Record"}))
            .await
            .expect("denied");
        let unknown = fixture
            .browse(json!({"level": level, "namespace": namespace, "entity": "Unknown"}))
            .await
            .expect("unknown");
        assert_eq!(denied, unknown, "{level}");
    }
}

/// Browses a 40-tool catalogue in which only every seventh tool is
/// permitted, under one policy batch bound.
async fn browse_mixed_catalogue(
    bound: Option<u32>,
    arguments: serde_json::Value,
) -> serde_json::Value {
    let index = large_static_index(40);
    let fingerprints = index
        .entries()
        .map(|entry| entry.capability_fingerprint.clone())
        .collect::<Vec<_>>();
    let permitted = index
        .entries()
        .enumerate()
        .filter(|(position, _)| position % 7 == 6)
        .map(|(_, entry)| entry.id.as_str().to_owned())
        .collect::<Vec<_>>();
    let principal = principal();
    let reference = principal.reference();
    let mut broker = AiCapabilityDiscoveryBroker::new(
        Arc::new(Resolver(principal)),
        Arc::new(CurrentIndex(RwLock::new(index))),
        Arc::new(PermittedSet::new(permitted.iter().map(String::as_str))),
        Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH)),
        Duration::seconds(30),
    )
    .expect("broker");
    if let Some(bound) = bound {
        broker = broker
            .with_maximum_discovery_authorizations(bound)
            .expect("bound");
    }
    let mut page = broker
        .dispatch_browse(
            &reference,
            &run_binding(),
            &brokering(&fingerprints),
            &arguments,
        )
        .await
        .expect("browse");
    for candidate in page["capabilities"].as_array_mut().into_iter().flatten() {
        candidate
            .as_object_mut()
            .expect("candidate")
            .remove("candidateReference");
    }
    page
}

#[tokio::test]
async fn hidden_matches_never_change_what_browse_returns() {
    let namespaces = browse_mixed_catalogue(None, json!({"level": "namespaces"})).await;
    let namespace = namespaces["namespaces"][0]["namespace"].clone();
    let mut pages = Vec::new();
    for offset in [0, 2, 4] {
        let arguments = json!({
            "level": "capabilities",
            "namespace": namespace,
            "offset": offset,
            "limit": 2,
        });
        let unbounded = browse_mixed_catalogue(None, arguments.clone()).await;
        // However many hidden tools a policy batch can hold, the page
        // is the same admitted prefix with the same nextOffset.
        for bound in [1, 3, 64] {
            assert_eq!(
                browse_mixed_catalogue(Some(bound), arguments.clone()).await,
                unbounded,
                "offset {offset}, bound {bound}"
            );
        }
        pages.push(unbounded);
    }
    let ids = pages
        .iter()
        .flat_map(|page| page["capabilities"].as_array().cloned().unwrap_or_default())
        .map(|candidate| candidate["capabilityId"].as_str().expect("id").to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        [6, 13, 20, 27, 34]
            .map(|position| format!("catalogue.record_{position:04}"))
            .to_vec()
    );
    assert_eq!(pages[0]["nextOffset"], 2);
    assert_eq!(pages[1]["nextOffset"], 4);
    assert_eq!(pages[2]["nextOffset"], serde_json::Value::Null);
    for bound in [1, 3] {
        assert_eq!(
            browse_mixed_catalogue(Some(bound), json!({"level": "namespaces"})).await,
            namespaces
        );
    }
}

#[tokio::test]
async fn browse_references_resolve_only_for_the_issuing_run() {
    let fixture = EntityBrokerFixture::new();
    let namespace = fixture
        .browse(json!({"level": "namespaces"}))
        .await
        .expect("namespaces")["namespaces"][0]["namespace"]
        .clone();
    let candidate = fixture
        .browse(json!({"level": "capabilities", "namespace": namespace}))
        .await
        .expect("capabilities")["capabilities"][0]
        .clone();
    let arguments = json!({
        "capabilityId": candidate["capabilityId"],
        "candidateReference": candidate["candidateReference"],
    });
    // The same (cloned) session under another run or attempt resolves
    // nothing.
    let mut other_run = fixture.run.clone();
    other_run.run_id = AiRunId::new();
    let mut other_attempt = fixture.run.clone();
    other_attempt.attempt_id = Uuid::new_v4();
    for run in [other_run, other_attempt] {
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
    fixture
        .broker
        .dispatch_describe(
            &fixture.principal,
            &fixture.run,
            &fixture.session,
            &arguments,
        )
        .await
        .expect("issuing run");
}
