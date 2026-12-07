//! Unit tests for brokered static tools, entity capabilities, broker v2 protocol, and signature bounds.

use std::collections::BTreeSet;
use std::sync::{Arc, RwLock, atomic::AtomicBool};

use agql_auth::FixedClock;
use graphql_orm::graphql::orm::{
    GeneratedGraphqlOperationDescriptor, GraphqlOperationCatalog, GraphqlSemanticCatalog,
};
use serde_json::json;
use time::{Duration, OffsetDateTime};

use crate::{
    AiCapabilityIndex, AiCapabilityKind, AiError, AiToolId, ModelReasoningEffort,
    ProviderCapabilities,
};

use super::binding::hash_json;
use super::tests_support::{
    Authority, CurrentIndex, DiscoveryCacheFixture, EntityBrokerFixture, Resolver,
    assert_input_error, brokering, candidate_kinds, definition, generated_index_with_schema,
    principal, run_binding, static_broker_fixture,
};
use super::{
    AI_CAPABILITY_DESCRIBE_TOOL_ID, AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID,
    AI_CAPABILITY_DISCOVER_TOOL_ID, AI_CAPABILITY_EXECUTE_TOOL_ID, AI_CAPABILITY_OPERATION_INVALID,
    AI_CAPABILITY_SELECTION_STALE, AI_CAPABILITY_STALE, AiCapabilityBrokerSession,
    AiCapabilityDeliveryLimits, AiCapabilityDeliveryMode, AiCapabilityDeliveryTurn,
    AiCapabilityDescribedOperation, AiCapabilityDescription, AiCapabilityDiscoveryBroker,
    AiProviderCapabilitySessionBinding, capability_broker_definitions,
};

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
    // Mutations and subscriptions stay outside the broker.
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
        "candidateFingerprint": candidate["candidateFingerprint"],
    });
    // A candidate this run did not broker is a stale selection, even when
    // its search result is at hand.
    default.record_search(
        session
            .candidate_search(&static_entry.id, &static_entry.fingerprint)
            .expect("recorded search"),
    );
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
    // tool does not execute.
    let revoked = AiCapabilityBrokerSession {
        inner: Arc::clone(&session.inner),
        limits: session.limits,
        brokered_static_tools: Arc::new(BTreeSet::new()),
        inline_describe_schema: false,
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
        Err(AiError::Forbidden)
    ));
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
    assert_eq!(delivery.current_tools().len(), 5);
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

#[tokio::test]
async fn one_entity_capability_covers_its_roots_with_per_root_authority() {
    let fixture = EntityBrokerFixture::new();
    let discovered = fixture.discover().await;
    assert_eq!(discovered["version"], 2);
    let candidates = discovered["candidates"].as_array().expect("candidates");
    assert_eq!(
        candidates.len(),
        1,
        "one candidate per entity: {discovered}"
    );
    let candidate = &candidates[0];
    assert_eq!(candidate["kind"], "generated_entity");
    assert_eq!(candidate["entity"], "Record");
    assert_eq!(
        candidate["operations"],
        json!([
            {"operation": "GeneratedRecord", "shape": "custom"},
            {"operation": "RecordBySubject", "shape": "custom"}
        ])
    );

    let described = fixture.describe().await.expect("describe");
    assert_eq!(
        described.capability_kind(),
        AiCapabilityKind::GeneratedEntity
    );
    let operations = described
        .operations()
        .iter()
        .map(|operation| {
            (
                operation.operation_name().to_owned(),
                operation.capability_id().clone(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        operations,
        [
            (
                "GeneratedRecord".to_owned(),
                fixture.root_id("GeneratedRecord")
            ),
            (
                "RecordBySubject".to_owned(),
                fixture.root_id("RecordBySubject")
            ),
        ]
    );
    let contract = described.contract();
    assert_eq!(contract["version"], 2);
    assert!(contract.get("planSchema").is_none());
    assert_eq!(contract["operations"][1]["operation"], "RecordBySubject");
    let loaded_reference = described.loaded_reference().to_owned();

    // Execute resolves the exact root; the plan compiles against it.
    let execution = fixture
        .execute(json!({
            "loadedReference": loaded_reference,
            "operation": "RecordBySubject",
            "arguments": [{"name": "subject", "value": "quarterly"}],
            "selections": ["recordId"]
        }))
        .await
        .expect("execute one operation");
    assert_eq!(
        execution.capability_id(),
        &fixture.root_id("RecordBySubject")
    );
    assert_eq!(
        execution.capability_kind(),
        AiCapabilityKind::GeneratedQuery
    );
    assert_eq!(execution.plan()["arguments"]["subject"], "quarterly");

    // Several operations: the call must name one the description returned.
    for operation in [None, Some("SomethingElse")] {
        let mut arguments =
            json!({"loadedReference": loaded_reference, "selections": ["recordId"]});
        if let Some(operation) = operation {
            arguments["operation"] = json!(operation);
        }
        let error = fixture
            .execute(arguments)
            .await
            .expect_err("operation is required");
        assert_input_error(&error, AI_CAPABILITY_OPERATION_INVALID);
        assert_eq!(
            crate::classify_safe_application_tool_error(&error),
            Some(crate::AiApplicationToolFailureCode::InvalidArguments)
        );
    }

    // describe_type is fenced by the same loaded reference and operation.
    let request = fixture
        .broker
        .dispatch_describe_type(
            &fixture.principal,
            &fixture.run,
            &fixture.session,
            &json!({"loadedReference": loaded_reference, "operation": "GeneratedRecord", "type": "select"}),
        )
        .await
        .expect("describe type");
    assert_eq!(
        request.operation().capability_id(),
        &fixture.root_id("GeneratedRecord")
    );
    assert_eq!(request.type_name(), "select");
    assert_eq!(
        (request.offset(), request.limit()),
        (0, crate::AI_CAPABILITY_TYPE_PAGE_DEFAULT)
    );
    assert_eq!(fixture.session.amplification().describe_type_calls, 1);

    // Host policy decides each root. A root denied at describe is absent
    // from the description and unreachable; one revoked afterwards is
    // refused at execute.
    fixture
        .authority
        .denied
        .write()
        .expect("policy")
        .insert(fixture.root_id("GeneratedRecord").as_str().to_owned());
    let narrowed = fixture.describe().await.expect("narrowed describe");
    assert_eq!(
        narrowed
            .operations()
            .iter()
            .map(AiCapabilityDescribedOperation::operation_name)
            .collect::<Vec<_>>(),
        ["RecordBySubject"]
    );
    assert_eq!(
        narrowed.contract()["operations"].as_array().map(Vec::len),
        Some(1)
    );
    let only = fixture
        .execute(
            json!({"loadedReference": narrowed.loaded_reference(), "selections": ["recordId"]}),
        )
        .await
        .expect("the single admitted operation needs no name");
    assert_eq!(only.capability_id(), &fixture.root_id("RecordBySubject"));
    let denied = fixture
        .execute(json!({
            "loadedReference": narrowed.loaded_reference(),
            "operation": "GeneratedRecord",
            "selections": ["recordId"]
        }))
        .await
        .expect_err("a root denied at describe is not loaded");
    assert_input_error(&denied, AI_CAPABILITY_OPERATION_INVALID);
    assert!(matches!(
        fixture
            .execute(json!({
                "loadedReference": loaded_reference,
                "operation": "GeneratedRecord",
                "selections": ["recordId"]
            }))
            .await,
        Err(AiError::Forbidden)
    ));
    // With every root denied the entity is neither discovered nor, from a
    // candidate the run already holds, loadable.
    let held = fixture.discover().await["candidates"][0].clone();
    fixture
        .authority
        .denied
        .write()
        .expect("policy")
        .insert(fixture.root_id("RecordBySubject").as_str().to_owned());
    assert_eq!(fixture.discover().await["candidates"], json!([]));
    assert!(matches!(
        fixture
            .broker
            .dispatch_describe(
                &fixture.principal,
                &fixture.run,
                &fixture.session,
                &json!({
                    "capabilityId": held["capabilityId"],
                    "candidateFingerprint": held["candidateFingerprint"],
                }),
            )
            .await,
        Err(AiError::Forbidden)
    ));
}

#[tokio::test]
async fn broker_v1_selections_and_bindings_are_refused_and_v2_works() {
    let fixture = EntityBrokerFixture::new();
    let index = fixture.index.0.read().expect("index").clone();
    // A version 1 discovery returned the root itself, with the root
    // entry's fingerprint. Version 2 never returns it, so a retained
    // transcript that replays it holds no selection.
    let root = index
        .entry(&fixture.root_id("GeneratedRecord"))
        .expect("root entry")
        .clone();
    let v1_candidate = json!({
        "capabilityId": root.id.as_str(),
        "candidateFingerprint": root.fingerprint,
    });
    fixture.discover().await;
    let error = fixture
        .broker
        .dispatch_describe(
            &fixture.principal,
            &fixture.run,
            &fixture.session,
            &v1_candidate,
        )
        .await
        .expect_err("a version 1 candidate is not held");
    assert_input_error(&error, AI_CAPABILITY_SELECTION_STALE);
    assert_eq!(
        crate::classify_safe_application_tool_error(&error),
        Some(crate::AiApplicationToolFailureCode::SelectionStale)
    );
    for call in [
        json!({"loadedReference": "e".repeat(64), "selections": ["recordId"]}),
        json!({"loadedReference": "e".repeat(64), "type": "select"}),
    ] {
        let error = if call.get("type").is_some() {
            fixture
                .broker
                .dispatch_describe_type(&fixture.principal, &fixture.run, &fixture.session, &call)
                .await
                .expect_err("an unheld reference is refused")
        } else {
            fixture
                .execute(call)
                .await
                .expect_err("an unheld reference is refused")
        };
        assert_input_error(&error, AI_CAPABILITY_SELECTION_STALE);
    }

    // A retained fixed-broker binding minted under version 1 differs from
    // every version 2 binding, so the provider session rebinds once.
    let fields = (
        BTreeSet::<String>::new(),
        "provider-projection-v1",
        "model-test",
        ModelReasoningEffort::Unspecified,
        "f".repeat(64),
    );
    let v1_binding = hash_json(&json!({
        "version": 2,
        "delivery_mode": AiCapabilityDeliveryMode::FixedBroker,
        "broker_version": 1,
        "static_bootstrap_tool_fingerprints": fields.0,
        "provider_projection_version": fields.1,
        "model": fields.2,
        "reasoning_effort": fields.3,
        "registration_identity": fields.4,
    }));
    let v2_binding = AiProviderCapabilitySessionBinding::new(
        AiCapabilityDeliveryMode::FixedBroker,
        "a".repeat(64),
        fields.0.clone(),
        fields.1,
        fields.2,
        fields.3,
        fields.4.clone(),
    )
    .expect("binding");
    assert_ne!(v2_binding.fingerprint(), v1_binding);

    // The version 1 surface was three definitions; a turn offering it is
    // not the crate-owned version 2 surface and is refused.
    let definitions = capability_broker_definitions();
    assert_eq!(
        definitions
            .iter()
            .map(|definition| definition.tool_id.as_str())
            .collect::<Vec<_>>(),
        [
            AI_CAPABILITY_DISCOVER_TOOL_ID,
            AI_CAPABILITY_DESCRIBE_TOOL_ID,
            AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID,
            AI_CAPABILITY_EXECUTE_TOOL_ID,
        ]
    );
    for definition in &definitions {
        let v1_fingerprint = hash_json(&json!({
            "version": 2,
            "tool_id": definition.tool_id,
            "broker_version": 1,
            "parameters": definition.parameters,
        }));
        assert_ne!(definition.fingerprint, v1_fingerprint);
    }
    let capabilities = ProviderCapabilities {
        custom_tools: true,
        capability_delivery_modes: BTreeSet::from([AiCapabilityDeliveryMode::FixedBroker]),
        ..ProviderCapabilities::default()
    };
    let turn = AiCapabilityDeliveryTurn::select(
        &capabilities,
        &"a".repeat(64),
        Vec::new(),
        true,
        v2_binding,
        Arc::new(fixture.broker.clone()),
        DiscoveryCacheFixture::session(),
    )
    .expect("version 2 turn");
    let v1_surface = definitions
        .iter()
        .filter(|definition| definition.tool_id != AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID)
        .cloned()
        .collect::<Vec<_>>();
    assert!(!turn.matches_offered_tools(&v1_surface));
    let mut sorted = definitions.clone();
    sorted.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
    assert!(turn.matches_offered_tools(&sorted));

    // Version 2 discover, describe, describe_type and execute work.
    let described = fixture.describe().await.expect("describe");
    let page = fixture
        .broker
        .dispatch_describe_type(
            &fixture.principal,
            &fixture.run,
            &fixture.session,
            &json!({"loadedReference": described.loaded_reference(), "operation": "GeneratedRecord", "type": "select", "offset": 0, "limit": 8}),
        )
        .await
        .expect("describe type");
    assert_eq!(page.limit(), 8);
    fixture
        .execute(json!({
            "loadedReference": described.loaded_reference(),
            "operation": "GeneratedRecord",
            "arguments": [{"name": "recordId", "value": "record-1"}],
            "selections": ["recordId"]
        }))
        .await
        .expect("execute");
    // After a schema change, the held selection is capability_stale.
    *fixture.index.0.write().expect("index") = generated_index_with_schema(
        "generated-read-application",
        "generated-read",
        "target-policy-v1",
        Some("note"),
        true,
    );
    for error in [
        fixture
            .broker
            .dispatch_describe_type(
                &fixture.principal,
                &fixture.run,
                &fixture.session,
                &json!({"loadedReference": described.loaded_reference(), "operation": "GeneratedRecord", "type": "select"}),
            )
            .await
            .expect_err("stale"),
        fixture
            .execute(json!({
                "loadedReference": described.loaded_reference(),
                "operation": "GeneratedRecord",
                "selections": ["recordId"]
            }))
            .await
            .expect_err("stale"),
    ] {
        assert_input_error(&error, AI_CAPABILITY_STALE);
        assert_eq!(
            crate::classify_safe_application_tool_error(&error),
            Some(crate::AiApplicationToolFailureCode::CapabilityStale)
        );
    }
}

#[test]
fn operation_signatures_fit_the_bound_or_are_withheld_without_truncation() {
    let description = || AiCapabilityDescription {
        loaded_reference: "a".repeat(64),
        capability_id: AiToolId::parse("records.entity.record").expect("id"),
        capability_kind: AiCapabilityKind::GeneratedEntity,
        capability_fingerprint: "b".repeat(64),
        operations: vec![AiCapabilityDescribedOperation {
            operation_name: "Records".to_owned(),
            capability_id: AiToolId::parse("records.query.records").expect("id"),
            capability_kind: AiCapabilityKind::GeneratedQuery,
            capability_fingerprint: "c".repeat(64),
        }],
        contract: json!({"version": 2, "operations": [{"operation": "Records"}]}),
    };
    let summary = json!({
        "operation": "Records",
        "signature": "Records(where?: RecordWhereInput) -> select",
        "planSchema": {"padding": "x".repeat(4_096)},
    });
    let with_schema = description()
        .with_operation_signatures(vec![summary.clone()], 64 * 1_024)
        .expect("fits");
    assert!(
        with_schema.contract()["operations"][0]
            .get("planSchema")
            .is_some()
    );
    let without_schema = description()
        .with_operation_signatures(vec![summary.clone()], 1_024)
        .expect("signature fits without the inline schema");
    assert_eq!(
        without_schema.contract()["operations"][0]["signature"],
        "Records(where?: RecordWhereInput) -> select"
    );
    assert!(
        without_schema.contract()["operations"][0]
            .get("planSchema")
            .is_none()
    );
    let mut long = summary;
    long["signature"] = json!("y".repeat(4_096));
    let withheld = description()
        .with_operation_signatures(vec![long], 1_024)
        .expect("contract fits without signatures");
    assert_eq!(withheld.contract()["signaturesAvailable"], false);
    assert!(
        withheld.contract()["operations"][0]
            .get("signature")
            .is_none()
    );
    assert!(
        description()
            .with_operation_signatures(Vec::new(), 1_024)
            .is_err(),
        "one summary per operation"
    );
}

#[tokio::test]
async fn discover_lists_and_ranks_only_admitted_roots() {
    let fixture = EntityBrokerFixture::new();
    // `heading` appears only in RecordBySubject's description.
    let found = fixture.discover_text("subject heading").await;
    assert_eq!(found["candidates"].as_array().map(Vec::len), Some(1));
    let only_heading = fixture.discover_text("heading").await;
    assert_eq!(only_heading["candidates"].as_array().map(Vec::len), Some(1));

    fixture.deny("RecordBySubject");
    // The denied root is not listed.
    let discovered = fixture.discover_text("reviewed application record").await;
    assert_eq!(
        discovered["candidates"][0]["operations"],
        json!([{"operation": "GeneratedRecord", "shape": "custom"}]),
        "{discovered}"
    );
    // A term only the denied root's description holds no longer surfaces
    // the entity.
    let hidden = fixture.discover_text("heading").await;
    assert_eq!(hidden["candidates"], json!([]), "{hidden}");
    // Nor does the denied root's operation name.
    let by_name = fixture
        .broker
        .dispatch_discover(
            &fixture.principal,
            &fixture.run,
            &fixture.session,
            &json!({"text": "record", "entityOrClass": "RecordBySubject", "maximumResults": 4}),
        )
        .await
        .expect("discovery");
    assert_eq!(by_name["candidates"], json!([]), "{by_name}");

    // An entity whose roots are all denied is not listed at all.
    fixture.deny("GeneratedRecord");
    let none = fixture.discover_text("reviewed application record").await;
    assert_eq!(none["candidates"], json!([]), "{none}");

    // An entity the policy denies hides its admitted roots too.
    fixture.authority.denied.write().expect("policy").clear();
    let entity = fixture.entity_id();
    fixture
        .authority
        .denied
        .write()
        .expect("policy")
        .insert(entity.as_str().to_owned());
    let denied_entity = fixture.discover_text("reviewed application record").await;
    assert_eq!(denied_entity["candidates"], json!([]), "{denied_entity}");
}

#[tokio::test]
async fn describe_shapes_and_cost_count_only_admitted_roots() {
    let fixture = EntityBrokerFixture::new();
    fixture.deny("RecordBySubject");
    let described = fixture.describe().await.expect("describe");
    let index = fixture.index.0.read().expect("index").clone();
    let entity = index
        .entries()
        .find(|entry| entry.kind == AiCapabilityKind::GeneratedEntity)
        .expect("entity")
        .clone();
    let admitted = BTreeSet::from([fixture.root_id("GeneratedRecord")]);
    let contract = described.contract();
    assert_eq!(
        contract["resultDescription"],
        entity.admitted_result_description(&admitted)
    );
    assert_eq!(
        contract["resultRecordCost"],
        json!(entity.admitted_result_record_cost(&admitted))
    );
    assert_eq!(contract["operations"].as_array().map(Vec::len), Some(1));
    assert!(!contract.to_string().contains("RecordBySubject"));
    assert!(!contract.to_string().contains("heading"));
}

#[tokio::test]
async fn client_deferred_roots_need_their_entity_admitted() {
    let fixture = EntityBrokerFixture::new();
    let session =
        AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default()).expect("session");
    let discover = |session: AiCapabilityBrokerSession| {
        let fixture = &fixture;
        async move {
            fixture
                .broker
                .dispatch_client_deferred_discover(
                    &fixture.principal,
                    &fixture.run,
                    &session,
                    &json!({"text": "reviewed application record", "maximumResults": 4}),
                )
                .await
                .map(|value| (value, session))
        }
    };
    let (allowed, session) = discover(session).await.expect("discover");
    let roots = allowed["candidates"].as_array().expect("roots");
    assert_eq!(roots.len(), 2, "{allowed}");
    assert!(roots.iter().all(|root| root["kind"] == "generated_query"));
    let loaded = session.loaded_bindings();
    assert_eq!(loaded.len(), 2);

    // Denying the entity hides its roots from per-root discovery and
    // refuses execution of a root already loaded.
    let entity = fixture.entity_id();
    fixture
        .authority
        .denied
        .write()
        .expect("policy")
        .insert(entity.as_str().to_owned());
    for binding in &loaded {
        assert!(matches!(
            fixture
                .broker
                .authorize_execution(&fixture.principal, &fixture.run, binding)
                .await,
            Err(AiError::Forbidden)
        ));
    }
    let fresh =
        AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default()).expect("session");
    let (hidden, _) = discover(fresh).await.expect("discover");
    assert_eq!(hidden["candidates"], json!([]), "{hidden}");

    // A denied root is not discovered; its sibling still is.
    fixture.authority.denied.write().expect("policy").clear();
    fixture.deny("RecordBySubject");
    let fresh =
        AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default()).expect("session");
    let (narrowed, _) = discover(fresh).await.expect("discover");
    assert_eq!(narrowed["candidates"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        narrowed["candidates"][0]["capabilityId"],
        fixture.root_id("GeneratedRecord").as_str()
    );
}
