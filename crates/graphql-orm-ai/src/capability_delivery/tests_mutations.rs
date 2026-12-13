//! Brokered generated mutation tests.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use agql_auth::FixedClock;
use graphql_orm::graphql::orm::{
    GraphqlEntitySemanticMetadata, GraphqlOperationCatalog, GraphqlOperationKind,
    GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog, GraphqlSemanticClassification,
    GraphqlSemanticExport, GraphqlSemanticFieldMetadata, GraphqlSemanticOperationDescriptor,
    GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
};
use serde_json::json;
use time::{Duration, OffsetDateTime};

use super::admission::brokered_mutation_binding;
use super::definitions::fixed_broker_definitions;
use super::tests::{
    Authority, CurrentIndexes, Resolver, candidate_kinds, describe_type_matches_unknown,
    generated_index, mutation_rules, principal, run_binding,
};
use super::{
    AI_CAPABILITY_SELECTION_STALE, AI_CAPABILITY_STALE, AiCapabilityBrokerSession,
    AiCapabilityDeliveryLimits, AiCapabilityDiscoveryBroker,
};
use crate::{AiApprovalRule, AiCapabilityIndex, AiCapabilityIndexSet, AiCapabilityKind, AiError};

/// One automatic `CreateRecord` and one approval-required
/// `ArchiveRecord` mutation of the `Record` entity.
fn mutation_index(target_policy: &str) -> Arc<AiCapabilityIndex> {
    compile_mutation_index(target_policy, false).expect("mutation capability index")
}

fn compile_mutation_index(
    target_policy: &str,
    transient_argument: bool,
) -> Result<Arc<AiCapabilityIndex>, AiError> {
    let sdl = "schema { query: Query, mutation: Mutation }
            type Query { health: Boolean! }
            type Mutation { CreateRecord(input: RecordInput!): Record!, ArchiveRecord(recordId: ID!): Record! }
            input RecordInput { subject: String! }
            type Record { recordId: ID!, subject: String! }";
    let marked_sdl;
    let sdl = if transient_argument {
        marked_sdl = format!(
            "directive @transientInput on ARGUMENT_DEFINITION\n{}",
            sdl.replace("input: RecordInput!", "input: RecordInput! @transientInput")
        );
        marked_sdl.as_str()
    } else {
        sdl
    };
    let scalar = |field_name: &str, scalar_name: &str| GraphqlSemanticFieldMetadata {
        field_name: field_name.to_owned(),
        description: format!("Reviewed public {field_name}."),
        type_ref: GraphqlSemanticTypeRef::named(
            scalar_name,
            GraphqlSemanticTypeKind::Scalar,
            false,
        ),
        selectable: true,
        filter_operators: Vec::new(),
        filter_input: None,
        sortable: false,
        groupable: false,
        aggregate_operators: Vec::new(),
        aggregate_value_kind: None,
        relationship: None,
        classification: GraphqlSemanticClassification::Internal,
        export: GraphqlSemanticExport::Exportable,
        has_field_policy: false,
    };
    let entity = GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "Record".to_owned(),
        description: "A reviewed application record.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![scalar("recordId", "ID"), scalar("subject", "String")].into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    };
    let record = GraphqlSemanticTypeRef::named("Record", GraphqlSemanticTypeKind::Object, false);
    let create = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Mutation,
        "CreateRecord",
        "Create one reviewed application record.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "input".to_owned(),
            description: "Reviewed record input.".to_owned(),
            type_ref: GraphqlSemanticTypeRef::named(
                "RecordInput",
                GraphqlSemanticTypeKind::Object,
                false,
            ),
        }],
        record.clone(),
        true,
    )
    .expect("create semantics")
    .with_ai_mutation_execution(graphql_orm::graphql::orm::AiMutationExecutionPolicy::Automatic)
    .expect("automatic classification");
    let archive = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Mutation,
        "ArchiveRecord",
        "Archive one reviewed application record.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "recordId".to_owned(),
            description: "Reviewed record identifier.".to_owned(),
            type_ref: GraphqlSemanticTypeRef::named("ID", GraphqlSemanticTypeKind::Scalar, false),
        }],
        record,
        true,
    )
    .expect("archive semantics")
    .with_ai_mutation_execution(
        graphql_orm::graphql::orm::AiMutationExecutionPolicy::ApprovalRequired,
    )
    .expect("approval classification");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [entity],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [create, archive],
    )
    .expect("mutation semantics");
    let target =
        crate::GraphqlExecutionTargetId::parse("generated-application").expect("generated target");
    let catalogue = crate::AiGraphqlMutationCapabilityCatalog::compile_with_options(
        "generated",
        target.clone(),
        sdl,
        &semantics,
        crate::AiGraphqlQueryCapabilityLimits::default(),
        crate::AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
            crate::AiCustomInputDisclosure::new()
                .with_exportable_field("RecordInput", "subject")
                .expect("custom input disclosure"),
        ),
    )?;
    AiCapabilityIndex::compile(
        target,
        catalogue.finished_schema_fingerprint(),
        &semantics,
        None,
        Some(&catalogue),
        None,
        [],
        target_policy,
        crate::AiCapabilityIndexLimits::default(),
    )
    .map(Arc::new)
}

#[tokio::test]
async fn broker_discovery_requires_mutations_checked_against_finished_sdl() {
    assert!(matches!(
        compile_mutation_index("target-policy-v1", true),
        Err(AiError::InvalidConfiguration(message)) if message.contains("transient")
    ));
    let principal = principal();
    let principal_reference = principal.reference();
    let index = mutation_index("target-policy-v1");
    // Transporting the index leaves only discovery metadata. It cannot
    // prove the original mutation compiler checked @transientInput.
    let decoded: AiCapabilityIndex =
        serde_json::from_value(serde_json::to_value(index.as_ref()).unwrap()).unwrap();
    let indexes = |index| Arc::new(AiCapabilityIndexSet::compile([index]).expect("index set"));
    let current = Arc::new(CurrentIndexes(RwLock::new(indexes(index))));
    let broker = AiCapabilityDiscoveryBroker::new(
        Arc::new(Resolver(principal)),
        current.clone(),
        Arc::new(Authority {
            allowed: AtomicBool::new(true),
            policy_fingerprint: RwLock::new("current-policy-v1".to_owned()),
        }),
        Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH)),
        Duration::seconds(30),
    )
    .expect("broker");
    let session = AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default())
        .expect("session")
        .with_brokered_mutations()
        .bind_mutation_rules(&mutation_rules(None))
        .expect("bind rules");
    let run = run_binding();
    let search =
        json!({"text": "create record", "kind": "generated_mutation", "maximumResults": 8});

    let discovery = broker
        .dispatch_discover(&principal_reference, &run, &session, &search)
        .await
        .expect("discovery using the compiled index");
    assert!(candidate_kinds(&discovery).contains("generated_mutation"));

    *current.0.write().unwrap() = indexes(Arc::new(decoded));
    let discovery = broker
        .dispatch_discover(&principal_reference, &run, &session, &search)
        .await
        .expect("discovery using serialized metadata");
    assert!(discovery["candidates"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn generated_mutations_reach_the_broker_only_under_bound_rules_and_are_only_resolved() {
    let principal = principal();
    let principal_reference = principal.reference();
    let indexes = AiCapabilityIndexSet::compile([
        generated_index("target-policy-v1"),
        mutation_index("target-policy-v1"),
    ])
    .expect("index set");
    let entry = |operation: &str| {
        indexes
            .indexes()
            .flat_map(|index| index.entries())
            .find(|entry| {
                entry.kind == AiCapabilityKind::GeneratedMutation
                    && entry.operation_name == operation
            })
            .expect("mutation entry")
            .clone()
    };
    let (create, archive) = (entry("CreateRecord"), entry("ArchiveRecord"));
    assert_eq!(create.approval, AiApprovalRule::None);
    assert_eq!(archive.approval, AiApprovalRule::OneShot);
    let authority = Arc::new(Authority {
        allowed: AtomicBool::new(true),
        policy_fingerprint: RwLock::new("current-policy-v1".to_owned()),
    });
    let current = Arc::new(CurrentIndexes(RwLock::new(Arc::new(indexes))));
    let broker = AiCapabilityDiscoveryBroker::new(
        Arc::new(Resolver(principal)),
        current.clone(),
        authority.clone(),
        Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH)),
        Duration::seconds(30),
    )
    .expect("broker");
    let run = run_binding();
    let search =
        json!({"text": "archive create reviewed application record", "maximumResults": 16});
    let mutation_search =
        json!({"text": "archive create record", "kind": "generated_mutation", "maximumResults": 8});

    // Default session: mutations stay outside the broker.
    let default =
        AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default()).expect("session");
    let discovery = broker
        .dispatch_discover(&principal_reference, &run, &default, &search)
        .await
        .expect("default discovery");
    assert!(!candidate_kinds(&discovery).contains("generated_mutation"));
    assert!(matches!(
        broker
            .dispatch_discover(&principal_reference, &run, &default, &mutation_search)
            .await,
        Err(AiError::InvalidInput(_))
    ));
    // Opted in but no coordinator bound rules (the read-only path):
    // nothing consequential is discoverable.
    let unbound = AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default())
        .expect("session")
        .with_brokered_mutations();
    let discovery = broker
        .dispatch_discover(&principal_reference, &run, &unbound, &mutation_search)
        .await
        .expect("unbound discovery");
    assert!(discovery["candidates"].as_array().unwrap().is_empty());
    // Rules that admit only other fingerprints (for example the broker's
    // own) never admit a mutation.
    let narrow = AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default())
        .expect("session")
        .with_brokered_mutations()
        .bind_mutation_rules(&mutation_rules(Some(BTreeSet::from([
            fixed_broker_definitions()[0].fingerprint.clone(),
        ]))))
        .expect("bind narrow rules");
    let discovery = broker
        .dispatch_discover(&principal_reference, &run, &narrow, &mutation_search)
        .await
        .expect("narrow discovery");
    assert!(discovery["candidates"].as_array().unwrap().is_empty());

    // Rules admitting the approval-required mutation alone. Binding
    // returns the bound session; the session it was taken from, and any
    // clone of it, stays closed.
    let opted = AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default())
        .expect("session")
        .with_brokered_mutations();
    let unbound_clone = opted.clone();
    let rules = mutation_rules(Some(BTreeSet::from([archive
        .capability_fingerprint
        .clone()])));
    let session = opted.bind_mutation_rules(&rules).expect("bind rules");
    session
        .bind_mutation_rules(&rules)
        .expect("same rules rebind");
    assert!(matches!(
        session.bind_mutation_rules(&mutation_rules(None)),
        Err(AiError::Conflict)
    ));
    for closed in [&opted, &unbound_clone] {
        let discovery = broker
            .dispatch_discover(&principal_reference, &run, closed, &mutation_search)
            .await
            .expect("unbound clone discovery");
        assert!(
            discovery["candidates"].as_array().unwrap().is_empty(),
            "a clone never inherits another plan's rules"
        );
    }
    let discovery = broker
        .dispatch_discover(&principal_reference, &run, &session, &mutation_search)
        .await
        .expect("mutation discovery");
    let candidates = discovery["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1, "{discovery}");
    assert_eq!(candidates[0]["capabilityId"], archive.id.as_str());
    assert_eq!(candidates[0]["kind"], "generated_mutation");
    // Unfiltered discovery covers reads and the admitted mutation.
    let mixed = broker
        .dispatch_discover(&principal_reference, &run, &session, &search)
        .await
        .expect("mixed discovery");
    assert!(candidate_kinds(&mixed).contains("generated_mutation"));
    assert!(
        !mixed.to_string().contains(create.id.as_str()),
        "a mutation the rules refuse is never listed"
    );
    // Browse lists the same admitted mutation.
    let browsed = broker
        .dispatch_browse(
            &principal_reference,
            &run,
            &session,
            &json!({"level": "capabilities", "namespace": archive.namespace}),
        )
        .await
        .expect("browse");
    assert!(
        browsed.to_string().contains(archive.id.as_str()),
        "{browsed}"
    );
    assert!(!browsed.to_string().contains(create.id.as_str()));

    let listed = browsed["capabilities"]
        .as_array()
        .expect("capabilities")
        .iter()
        .find(|candidate| candidate["capabilityId"] == archive.id.as_str())
        .expect("browsed mutation")
        .clone();
    let describe = json!({
        "capabilityId": archive.id.as_str(),
        "candidateReference": listed["candidateReference"],
    });
    // The same candidate in a session whose rules refuse it is stale,
    // even with its search result and reference at hand.
    narrow.record_search(session.issued_search_holding(&archive.id));
    assert!(matches!(
        broker
            .dispatch_describe(&principal_reference, &run, &narrow, &describe)
            .await,
        Err(AiError::InvalidInput(message)) if message == AI_CAPABILITY_SELECTION_STALE
    ));
    let description = broker
        .dispatch_describe(&principal_reference, &run, &session, &describe)
        .await
        .expect("mutation description");
    assert_eq!(
        description.capability_kind(),
        AiCapabilityKind::GeneratedMutation
    );
    assert_eq!(description.contract()["effect"], "approval_required");
    assert_eq!(
        description.contract()["approval"],
        json!(AiApprovalRule::OneShot)
    );
    assert_eq!(description.operations().len(), 1);
    let loaded_reference = description.loaded_reference().to_owned();
    assert!(session.holds_loaded_mutation(&json!({"loadedReference": loaded_reference})));
    assert!(!default.holds_loaded_mutation(&json!({"loadedReference": loaded_reference})));

    let execute = json!({
        "loadedReference": loaded_reference,
        "arguments": [{"name": "recordId", "value": "record-7"}],
        "selections": ["recordId", "subject"]
    });
    let execution = broker
        .authorize_broker_execution(&principal_reference, &run, &session, &execute)
        .await
        .expect("mutation resolution");
    assert!(execution.is_consequential());
    assert_eq!(execution.capability_id(), &archive.id);
    assert_eq!(
        execution.capability_fingerprint(),
        archive.capability_fingerprint
    );
    assert_eq!(
        execution.plan()["arguments"],
        json!({"recordId": "record-7"})
    );
    // A mutation is never continued.
    assert!(matches!(
        broker
            .authorize_broker_execution(
                &principal_reference,
                &run,
                &session,
                &json!({"loadedReference": loaded_reference, "continuation": "a".repeat(64)}),
            )
            .await,
        Err(AiError::Forbidden)
    ));
    // The loaded binding in a run whose rules no longer admit the
    // mutation does not resolve.
    let revoked_rules = AiCapabilityBrokerSession {
        inner: Arc::clone(&session.inner),
        limits: session.limits,
        brokered_static_tools: Arc::new(BTreeSet::new()),
        inline_describe_schema: false,
        scoped_discovery_descriptions: false,
        brokered_mutations: true,
        mutation_rules: Some(Arc::new(mutation_rules(Some(BTreeSet::new())))),
        brokered_subscriptions: false,
        changed_where_ceiling: session.changed_where_ceiling,
    };
    // An unbound clone sharing this run's broker state still describes
    // no mutation.
    assert!(matches!(
        broker
            .dispatch_describe(&principal_reference, &run, &opted, &describe)
            .await,
        Err(AiError::InvalidInput(message)) if message == AI_CAPABILITY_SELECTION_STALE
    ));
    // A session whose rules do not admit the loaded mutation (revoked
    // rules, rules admitting only other fingerprints, no bound rules, or
    // no mutation brokering at all) answers exactly as for an unknown
    // reference, with or without a continuation.
    let unknown = "f".repeat(64);
    assert_ne!(unknown, loaded_reference);
    let calls = |reference: &str| {
        [
            json!({
                "loadedReference": reference,
                "arguments": [{"name": "recordId", "value": "record-7"}],
                "selections": ["recordId", "subject"]
            }),
            json!({"loadedReference": reference, "continuation": "a".repeat(64)}),
        ]
    };
    // Every refusing session below shares this run's loaded state, so
    // each holds the reference.
    let narrow_shared = AiCapabilityBrokerSession {
        mutation_rules: Some(Arc::new(mutation_rules(Some(BTreeSet::from([
            fixed_broker_definitions()[0].fingerprint.clone(),
        ]))))),
        ..session.clone()
    };
    let default_shared = AiCapabilityBrokerSession {
        brokered_mutations: false,
        mutation_rules: None,
        ..session.clone()
    };
    assert!(Arc::ptr_eq(&opted.inner, &session.inner));
    for (label, refusing) in [
        ("revoked rules", &revoked_rules),
        ("narrow rules", &narrow_shared),
        ("unbound rules", &opted),
        ("default session", &default_shared),
    ] {
        assert!(refusing.loaded(&loaded_reference).is_some(), "{label}");
        describe_type_matches_unknown(
            &broker,
            &principal_reference,
            &run,
            refusing,
            &loaded_reference,
            label,
        )
        .await;
        for (held, unknown_call) in calls(&loaded_reference).into_iter().zip(calls(&unknown)) {
            let held = broker
                .authorize_broker_execution(&principal_reference, &run, refusing, &held)
                .await;
            let unknown = broker
                .authorize_broker_execution(&principal_reference, &run, refusing, &unknown_call)
                .await;
            assert!(
                matches!(&held, Err(AiError::InvalidInput(message)) if message == AI_CAPABILITY_SELECTION_STALE),
                "{label}: {held:?}"
            );
            assert_eq!(
                format!("{:?}", held.err()),
                format!("{:?}", unknown.err()),
                "{label}"
            );
        }
    }
    // Host policy revoked between describe and execute refuses.
    authority.allowed.store(false, Ordering::SeqCst);
    assert!(matches!(
        broker
            .authorize_broker_execution(&principal_reference, &run, &session, &execute)
            .await,
        Err(AiError::Forbidden)
    ));
    authority.allowed.store(true, Ordering::SeqCst);

    // After a catalogue change, a held mutation candidate the turn's
    // rules refuse is the same stale selection as before; only a turn
    // that may reach it learns of the drift.
    *current.0.write().unwrap() = Arc::new(
        AiCapabilityIndexSet::compile([generated_index("target-policy-v1")]).expect("index set"),
    );
    assert!(matches!(
        broker
            .dispatch_describe(&principal_reference, &run, &narrow, &describe)
            .await,
        Err(AiError::InvalidInput(message)) if message == AI_CAPABILITY_SELECTION_STALE
    ));
    assert!(matches!(
        broker
            .dispatch_describe(&principal_reference, &run, &session, &describe)
            .await,
        Err(AiError::InvalidInput(message)) if message == AI_CAPABILITY_STALE
    ));
}

#[test]
fn only_reviewed_automatic_and_approval_required_mutations_have_a_broker_binding() {
    assert_eq!(
        brokered_mutation_binding(AiApprovalRule::OneShot),
        Some((
            crate::ToolMaturity::SupervisedWrite,
            AiApprovalRule::OneShot
        ))
    );
    assert_eq!(
        brokered_mutation_binding(AiApprovalRule::None),
        Some((crate::ToolMaturity::AutonomousWrite, AiApprovalRule::None))
    );
    assert_eq!(brokered_mutation_binding(AiApprovalRule::Never), None);
}
