//! Brokered static tool tests.

use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};

use agql_auth::{FixedClock, PrincipalReference};
use graphql_orm::graphql::orm::{
    GeneratedGraphqlOperationDescriptor, GraphqlOperationCatalog, GraphqlSemanticCatalog,
};
use serde_json::json;
use time::{Duration, OffsetDateTime};

use super::tests::{
    Authority, CurrentIndex, CurrentIndexes, Resolver, brokering, candidate_kinds, definition,
    describe_type_matches_unknown, generated_index, index, principal, run_binding,
};
use super::{
    AI_CAPABILITY_SELECTION_STALE, AiCapabilityBrokerSession, AiCapabilityDeliveryLimits,
    AiCapabilityDeliveryMode, AiCapabilityDeliveryTurn, AiCapabilityDiscoveryBroker,
    AiCapabilityRunBinding, AiProviderCapabilitySessionBinding,
};
use crate::{
    AiCapabilityIndex, AiCapabilityIndexEntry, AiCapabilityIndexSet, AiCapabilityKind, AiError,
    ModelReasoningEffort, ProviderCapabilities,
};

fn static_broker_fixture() -> (
    AiCapabilityDiscoveryBroker,
    PrincipalReference,
    AiCapabilityRunBinding,
    AiCapabilityIndexEntry,
) {
    let principal = principal();
    let principal_reference = principal.reference();
    let indexes = AiCapabilityIndexSet::compile([
        index("target-policy-v1"),
        generated_index("target-policy-v1"),
    ])
    .expect("index set");
    let static_entry = indexes
        .indexes()
        .flat_map(|index| index.entries())
        .find(|entry| entry.kind == AiCapabilityKind::ReviewedStatic)
        .expect("reviewed static entry")
        .clone();
    let broker = AiCapabilityDiscoveryBroker::new(
        Arc::new(Resolver(principal)),
        Arc::new(CurrentIndexes(RwLock::new(Arc::new(indexes)))),
        Arc::new(Authority {
            allowed: AtomicBool::new(true),
            policy_fingerprint: RwLock::new("current-policy-v1".to_owned()),
        }),
        Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH)),
        Duration::seconds(30),
    )
    .expect("broker");
    (broker, principal_reference, run_binding(), static_entry)
}

#[tokio::test]
async fn a_static_tool_reaches_the_broker_only_in_a_run_that_admits_its_fingerprint() {
    let (broker, principal, run, static_entry) = static_broker_fixture();
    let search = json!({"text": "list the latest jobs", "maximumResults": 8});

    // Default run: the static tool is in the index and never surfaces.
    let default = AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default())
        .expect("broker session");
    let discovery = broker
        .dispatch_discover(&principal, &run, &default, &search)
        .await
        .expect("default discovery");
    assert!(!candidate_kinds(&discovery).contains("reviewed_static"));
    assert!(matches!(
        broker
            .dispatch_discover(
                &principal,
                &run,
                &default,
                &json!({"text": "jobs", "kind": "reviewed_static", "maximumResults": 8}),
            )
            .await,
        Err(AiError::InvalidInput(_))
    ));
    // A run that brokers some other fingerprint does not admit this one.
    let other = brokering(&[&"e".repeat(64)]);
    let discovery = broker
        .dispatch_discover(&principal, &run, &other, &search)
        .await
        .expect("other discovery");
    assert!(!candidate_kinds(&discovery).contains("reviewed_static"));

    let session = brokering(&[&static_entry.capability_fingerprint]);
    let discovery = broker
        .dispatch_discover(
            &principal,
            &run,
            &session,
            &json!({"text": "list the latest jobs", "kind": "reviewed_static", "maximumResults": 8}),
        )
        .await
        .expect("brokered discovery");
    let candidate = &discovery["candidates"][0];
    assert_eq!(candidate["capabilityId"], static_entry.id.as_str());
    assert_eq!(candidate["kind"], "reviewed_static");
    // An unfiltered search still returns generated queries.
    let mixed = broker
        .dispatch_discover(
            &principal,
            &run,
            &session,
            &json!({"text": "reviewed application record jobs", "maximumResults": 8}),
        )
        .await
        .expect("mixed discovery");
    assert_eq!(
        candidate_kinds(&mixed),
        BTreeSet::from(["generated_entity".to_owned(), "reviewed_static".to_owned()])
    );
    // A session that opts into neither keeps mutations and
    // subscriptions outside the broker.
    for kind in ["generated_mutation", "generated_subscription"] {
        assert!(matches!(
            broker
                .dispatch_discover(
                    &principal,
                    &run,
                    &session,
                    &json!({"text": "jobs", "kind": kind, "maximumResults": 8}),
                )
                .await,
            Err(AiError::InvalidInput(_))
        ));
    }

    let describe = json!({
        "capabilityId": candidate["capabilityId"],
        "candidateReference": candidate["candidateReference"],
    });
    // A candidate this run did not broker is a stale selection, even when
    // its search result and reference are at hand.
    default.record_search(session.issued_search_holding(&static_entry.id));
    assert!(matches!(
        broker
            .dispatch_describe(&principal, &run, &default, &describe)
            .await,
        Err(AiError::InvalidInput(message)) if message.contains("stale")
    ));

    let description = broker
        .dispatch_describe(&principal, &run, &session, &describe)
        .await
        .expect("brokered description");
    assert_eq!(
        description.capability_kind(),
        AiCapabilityKind::ReviewedStatic
    );
    assert_eq!(
        description.capability_fingerprint(),
        static_entry.capability_fingerprint
    );
    assert_eq!(description.contract()["risk"], json!(static_entry.risk));
    assert_eq!(
        description.contract()["approval"],
        json!(static_entry.approval)
    );
    let loaded_reference = description.loaded_reference().to_owned();

    let execution = broker
        .authorize_broker_execution(
            &principal,
            &run,
            &session,
            &json!({
                "loadedReference": loaded_reference,
                "arguments": [
                    {"name": "limit", "value": 5},
                    {"name": "filter.status", "value": "open"}
                ],
                "selections": []
            }),
        )
        .await
        .expect("brokered execution");
    assert_eq!(
        execution.capability_kind(),
        AiCapabilityKind::ReviewedStatic
    );
    assert_eq!(execution.capability_id(), &static_entry.id);
    assert_eq!(
        execution.capability_fingerprint(),
        static_entry.capability_fingerprint
    );
    // The plan of a static tool is its argument object and nothing else.
    assert_eq!(
        execution.plan(),
        &json!({"limit": 5, "filter": {"status": "open"}})
    );

    // A static tool has a fixed document: it takes no selection or bound.
    for arguments in [
        json!({"loadedReference": loaded_reference, "selections": ["id"]}),
        json!({"loadedReference": loaded_reference, "selections": [], "maximumItems": 5}),
        json!({
            "loadedReference": loaded_reference,
            "selections": [],
            "relationshipMaximumItems": [{"path": "items", "maximumItems": 5}]
        }),
    ] {
        assert!(matches!(
            broker
                .authorize_broker_execution(&principal, &run, &session, &arguments)
                .await,
            Err(AiError::InvalidInput(_))
        ));
    }

    // The same loaded binding in run state that no longer brokers the
    // tool does not execute, and is indistinguishable from an unknown
    // reference.
    let revoked = AiCapabilityBrokerSession {
        inner: Arc::clone(&session.inner),
        limits: session.limits,
        brokered_static_tools: Arc::new(BTreeSet::new()),
        inline_describe_schema: false,
        scoped_discovery_descriptions: false,
        brokered_mutations: false,
        mutation_rules: None,
        brokered_subscriptions: false,
        changed_where_ceiling: session.changed_where_ceiling,
    };
    assert!(matches!(
        broker
            .authorize_broker_execution(
                &principal,
                &run,
                &revoked,
                &json!({"loadedReference": loaded_reference, "selections": []}),
            )
            .await,
        Err(AiError::InvalidInput(message)) if message == AI_CAPABILITY_SELECTION_STALE
    ));
    describe_type_matches_unknown(
        &broker,
        &principal,
        &run,
        &revoked,
        &loaded_reference,
        "excluded static tool",
    )
    .await;
}

#[tokio::test]
async fn a_static_tool_that_is_not_an_approval_free_low_classification_read_is_never_brokered() {
    let principal = principal();
    let principal_reference = principal.reference();
    let semantics = GraphqlSemanticCatalog::compose(
        Vec::new(),
        &GraphqlOperationCatalog::compose(Vec::<(
            &'static [GeneratedGraphqlOperationDescriptor],
            bool,
            bool,
        )>::new()),
    )
    .expect("semantic catalogue");
    let descriptor = |id: &str| {
        crate::AiToolDescriptor::new(
            id,
            "List reviewed warehouse records.",
            crate::AiToolOperationKind::Query,
            "query Reviewed { records }",
            json!({"type": "object", "properties": {}, "additionalProperties": false}),
        )
        .expect("descriptor")
    };
    let plain = descriptor("warehouse.plain")
        .with_maximum_classification(crate::DataClassification::Confidential);
    let restricted = descriptor("warehouse.restricted")
        .with_maximum_classification(crate::DataClassification::Restricted);
    let supervised = descriptor("warehouse.supervised")
        .with_maximum_classification(crate::DataClassification::Public)
        .with_risk(crate::AiToolRisk::ReadOnly, crate::AiApprovalRule::OneShot);
    let fingerprints =
        [&plain, &restricted, &supervised].map(|descriptor| descriptor.fingerprint.clone());
    let index = Arc::new(
        AiCapabilityIndex::compile(
            crate::GraphqlExecutionTargetId::parse("warehouse").expect("target"),
            "schema-v1",
            &semantics,
            None,
            None,
            None,
            [plain, restricted, supervised],
            "target-policy-v1",
            crate::AiCapabilityIndexLimits::default(),
        )
        .expect("capability index"),
    );
    let broker = AiCapabilityDiscoveryBroker::new(
        Arc::new(Resolver(principal)),
        Arc::new(CurrentIndex(RwLock::new(index))),
        Arc::new(Authority {
            allowed: AtomicBool::new(true),
            policy_fingerprint: RwLock::new("current-policy-v1".to_owned()),
        }),
        Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH)),
        Duration::seconds(30),
    )
    .expect("broker");
    let session = brokering(&fingerprints.each_ref().map(String::as_str));
    let discovery = broker
        .dispatch_discover(
            &principal_reference,
            &run_binding(),
            &session,
            &json!({"text": "reviewed warehouse records", "maximumResults": 8}),
        )
        .await
        .expect("discovery");
    assert_eq!(
        discovery["candidates"]
            .as_array()
            .expect("candidates")
            .iter()
            .map(|candidate| candidate["capabilityId"].as_str().expect("id"))
            .collect::<Vec<_>>(),
        ["warehouse.plain"]
    );
}

#[test]
fn brokered_static_tools_need_the_fixed_broker_and_are_never_also_bootstrap_tools() {
    let (broker, _, _, static_entry) = static_broker_fixture();
    let broker = Arc::new(broker);
    let index_fingerprint = "a".repeat(64);
    let bootstrap = definition("records.lookup");
    let select = |modes: &[AiCapabilityDeliveryMode],
                  mode: AiCapabilityDeliveryMode,
                  bootstrap_fingerprints: BTreeSet<String>,
                  session: AiCapabilityBrokerSession| {
        AiCapabilityDeliveryTurn::select(
            &ProviderCapabilities {
                custom_tools: true,
                capability_delivery_modes: modes.iter().copied().collect(),
                ..ProviderCapabilities::default()
            },
            &index_fingerprint,
            vec![bootstrap.clone()],
            mode == AiCapabilityDeliveryMode::FixedBroker,
            AiProviderCapabilitySessionBinding::new(
                mode,
                index_fingerprint.clone(),
                bootstrap_fingerprints,
                "provider-projection-v1",
                "gpt-test",
                ModelReasoningEffort::Unspecified,
                "f".repeat(64),
            )
            .expect("session binding"),
            Arc::clone(&broker),
            session,
        )
    };
    let brokered = || brokering(&[&static_entry.capability_fingerprint]);

    let delivery = select(
        &[AiCapabilityDeliveryMode::FixedBroker],
        AiCapabilityDeliveryMode::FixedBroker,
        BTreeSet::from([bootstrap.fingerprint.clone()]),
        brokered(),
    )
    .expect("fixed broker with a brokered static tool");
    // The brokered tool adds no provider definition.
    assert_eq!(delivery.current_tools().len(), 6);
    assert_eq!(
        delivery.session().brokered_static_tool_fingerprints(),
        &BTreeSet::from([static_entry.capability_fingerprint.clone()])
    );

    assert!(matches!(
        select(
            &[AiCapabilityDeliveryMode::EagerExact],
            AiCapabilityDeliveryMode::EagerExact,
            BTreeSet::new(),
            brokered(),
        ),
        Err(AiError::InvalidConfiguration(_))
    ));
    assert!(matches!(
        select(
            &[AiCapabilityDeliveryMode::FixedBroker],
            AiCapabilityDeliveryMode::FixedBroker,
            BTreeSet::from([bootstrap.fingerprint.clone()]),
            brokering(&[&bootstrap.fingerprint]),
        ),
        Err(AiError::InvalidConfiguration(_))
    ));
    assert!(
        AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default())
            .expect("broker session")
            .with_brokered_static_tools(BTreeSet::from(["not-a-fingerprint".to_owned()]))
            .is_err()
    );
}
