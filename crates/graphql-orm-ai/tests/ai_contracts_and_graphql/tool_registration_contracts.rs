//! Static tool documents and generated capabilities are admitted only for
//! exact application operations outside the AI control plane.

use graphql_orm::graphql::orm::{
    AiMutationExecutionPolicy, GraphqlEntitySemanticMetadata, GraphqlOperationCatalog,
    GraphqlOperationKind, GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog,
    GraphqlSemanticClassification, GraphqlSemanticExport, GraphqlSemanticFieldMetadata,
    GraphqlSemanticOperationDescriptor, GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
    GraphqlSubscriptionConditionField, GraphqlSubscriptionConditionOperator,
    GraphqlSubscriptionObservationDescriptor, GraphqlSubscriptionReplayMode,
};
use graphql_orm_ai::*;
use serde_json::json;

fn disclosure_schema() -> AiDisclosureSchema {
    AiDisclosureSchema::new(
        "records-v1",
        AiDisclosureShape::object(
            AiDisclosureRule::exportable(DataClassification::Internal),
            [(
                "records".to_owned(),
                AiDisclosureShape::list(
                    AiDisclosureRule::exportable(DataClassification::Internal),
                    100,
                    AiDisclosureShape::object(
                        AiDisclosureRule::exportable(DataClassification::Internal),
                        [(
                            "id".to_owned(),
                            AiDisclosureShape::scalar(AiDisclosureRule::exportable(
                                DataClassification::Internal,
                            )),
                        )],
                    ),
                ),
            )],
        ),
    )
    .expect("disclosure schema should validate")
}

const STATIC_TOOL_SDL: &str = r#"
type Query { records: [Record!]! }
type Mutation { updateRecord(id: ID!): Record! }
type Record { id: ID! }
"#;

fn register(kind: AiToolOperationKind, document: &str) -> Result<(), AiError> {
    register_against(STATIC_TOOL_SDL, kind, document)
}

fn register_against(sdl: &str, kind: AiToolOperationKind, document: &str) -> Result<(), AiError> {
    let disclosure = disclosure_schema();
    let contract = GraphqlOperationContract::new(
        GraphqlExecutionTargetId::parse("application").expect("target ID"),
        finished_schema_fingerprint(sdl),
        "Search",
        document,
        "records-projection-v1",
        disclosure.fingerprint().to_owned(),
    )
    .expect("operation contract should validate");
    let descriptor = AiToolDescriptor::new(
        "records.search",
        "Search records",
        kind,
        document,
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object"
        }),
    )
    .expect("descriptor construction is separate from catalog admission")
    .with_result_projection("records-projection-v1")
    .with_graphql_contract(contract);
    AiToolCatalog::new().register_with_disclosure(sdl, descriptor, disclosure)
}

#[test]
fn static_registration_requires_one_operation_of_the_declared_kind_and_name() {
    register(
        AiToolOperationKind::Query,
        "query Search { records { id } }",
    )
    .expect("exact query registers");
    register(
        AiToolOperationKind::Mutation,
        "mutation Search($id: ID!) { updateRecord(id: $id) { id } }",
    )
    .expect("exact mutation registers");

    for (kind, document) in [
        // A mutation labelled as a query would skip mutation supervision.
        (
            AiToolOperationKind::Query,
            "mutation Search($id: ID!) { deleteRecord(id: $id) { id } }",
        ),
        (
            AiToolOperationKind::Query,
            "subscription Search { records { id } }",
        ),
        (
            AiToolOperationKind::Mutation,
            "query Search { records { id } }",
        ),
        // Exactly one operation, with the contract's name.
        (
            AiToolOperationKind::Query,
            "query Search { records { id } } mutation Other { deleteRecord(id: \"1\") { id } }",
        ),
        (AiToolOperationKind::Query, "query Other { records { id } }"),
        (AiToolOperationKind::Query, "{ records { id } }"),
        (AiToolOperationKind::Query, "query Search { records { id }"),
    ] {
        assert!(
            matches!(
                register(kind, document),
                Err(AiError::InvalidConfiguration(_))
            ),
            "{kind:?} {document}"
        );
    }
}

#[test]
fn standalone_registration_refuses_transient_arguments_in_named_fragments() {
    let document = "mutation Search($id: ID!) { ...Change } fragment Change on Mutation { alias: updateRecord(id: $id) { id } }";
    register(AiToolOperationKind::Mutation, document).unwrap();
    let marked = STATIC_TOOL_SDL.replace(
        "updateRecord(id: ID!)",
        "updateRecord(id: ID! @transientInput)",
    );
    let result = register_against(&marked, AiToolOperationKind::Mutation, document);
    assert!(matches!(
        result,
        Err(AiError::InvalidConfiguration(message))
            if message == "GraphQL tool document maps a transient argument at Mutation.updateRecord"
    ));
}

#[test]
fn standalone_registration_checks_sdl_with_only_a_nested_input_marker() {
    let sdl = r#"
        directive @transientInput on INPUT_FIELD_DEFINITION
        type Query { records(filters: [Filter!]!): [Record!]! }
        type Record { id: ID! }
        input Filter { nested: [Nested!]! }
        input Nested { proof: String @transientInput }
    "#;
    let result = register_against(
        sdl,
        AiToolOperationKind::Query,
        "query Search($filters: [Filter!]!) { alias: records(filters: $filters) { id } }",
    );
    assert!(matches!(
        result,
        Err(AiError::InvalidConfiguration(message))
            if message == "GraphQL tool document maps a transient argument at Nested.proof"
    ));
}

#[test]
fn internal_registration_refuses_graphql_documents_and_contracts() {
    let document = "query Search { records { id } }";
    let contract = GraphqlOperationContract::new(
        target(),
        finished_schema_fingerprint(STATIC_TOOL_SDL),
        "Search",
        document,
        "records-projection-v1",
        disclosure_schema().fingerprint(),
    )
    .unwrap();
    let internal = |document| {
        AiToolDescriptor::new(
            "records.internal",
            "Internal record lookup",
            AiToolOperationKind::Internal,
            document,
            json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "object"}),
        )
        .unwrap()
    };

    for descriptor in [
        internal(document),
        internal("").with_graphql_contract(contract.clone()),
        internal(document).with_graphql_contract(contract),
    ] {
        assert!(descriptor.has_valid_fingerprint());
        assert!(matches!(
            AiToolCatalog::new().register(descriptor),
            Err(AiError::InvalidConfiguration(_))
        ));
    }
    AiToolCatalog::new().register(internal("")).unwrap();
}

#[test]
fn standalone_interface_and_union_selections_ignore_unrelated_transient_arguments() {
    let sdl = r#"
        directive @transientInput on ARGUMENT_DEFINITION
        type Query { record: Node!, search: SearchResult! }
        type Mutation { updateRecord(id: ID! @transientInput): Record! }
        interface Node { id: ID! }
        type Record implements Node { id: ID! }
        union SearchResult = Record
    "#;
    register_against(
        sdl,
        AiToolOperationKind::Query,
        "query Search { record { id } search { ...Result } } fragment Result on SearchResult { ... on Record { id } }",
    ).unwrap();
}

#[test]
fn interface_arguments_are_checked_on_reachable_implementations() {
    let sdl = r#"
        directive @transientInput on ARGUMENT_DEFINITION
        type Query { archive: Node!, current: Record! }
        interface Node { label(format: String): String! }
        type Record implements Node { label(format: String): String! }
        type ArchivedRecord implements Node { label(format: String @transientInput): String! }
    "#;
    register_against(
        sdl,
        AiToolOperationKind::Query,
        "query Search { current { ...Labels } } fragment Labels on Node { label(format: \"short\") }",
    ).unwrap();
    let result = register_against(
        sdl,
        AiToolOperationKind::Query,
        "query Search { archive { ...Labels } } fragment Labels on Node { alias: label(format: \"short\") }",
    );
    assert!(matches!(
        result,
        Err(AiError::InvalidConfiguration(message))
            if message == "GraphQL tool document maps a transient argument at ArchivedRecord.label"
    ));
}

const KNOWN_CONTROL_PLANE_ROOTS: &[&str] = &[
    "aiSessions",
    "decideAiApproval",
    "reviewAiProposal",
    "upsertAiSkill",
    "publishAiSkillVersion",
    "setAiRulePolicy",
    "aiBudgetScopeCapacity",
    "aiBudgetPolicySummaries",
    "aiProviderProfileSummaries",
    "reclaimAiBudgetReservation",
    "aiUsage",
    "aiUsageSummaries",
    "aiSessionEvents",
];

fn assert_root_refused(root: &str) {
    for (kind, operation) in [
        (AiToolOperationKind::Query, "query"),
        (AiToolOperationKind::Mutation, "mutation"),
        (AiToolOperationKind::Subscription, "subscription"),
    ] {
        for document in [
            format!("{operation} Search {{ {root} {{ id }} }}"),
            format!("{operation} Search {{ alias: {root} }}"),
            format!("{operation} Search {{ ... on Root {{ {root} }} }}"),
            format!("{operation} Search {{ ...Roots }} fragment Roots on Root {{ {root} }}"),
        ] {
            assert!(
                matches!(
                    register(kind, &document),
                    Err(AiError::InvalidConfiguration(_))
                ),
                "{document}"
            );
        }
    }
}

#[test]
fn static_registration_refuses_ai_control_plane_roots_in_every_case() {
    for root in KNOWN_CONTROL_PLANE_ROOTS {
        assert_root_refused(root);
        let mut pascal = root.to_string().into_bytes();
        pascal[0] = pascal[0].to_ascii_uppercase();
        assert_root_refused(&String::from_utf8(pascal).expect("ASCII root"));
    }
    assert!(
        register(
            AiToolOperationKind::Query,
            "query Search { __schema { queryType { name } } }"
        )
        .is_err()
    );
    // A control-plane root nested under another field, and federation
    // service fields, are refused like introspection.
    for document in [
        "query Search { ai { aiSessions { id } } }",
        "query Search { records { id ...Nested } } fragment Nested on Record { ai { decideAiApproval } }",
        "query Search { _service { sdl } }",
        "query Search { _entities(representations: []) { __typename } }",
    ] {
        assert!(
            matches!(
                register(AiToolOperationKind::Query, document),
                Err(AiError::InvalidConfiguration(_))
            ),
            "{document}"
        );
    }
    assert!(
        register(
            AiToolOperationKind::Query,
            "query Search { records { id ...Meta } } fragment Meta on Record { __type(name: \"Record\") { name } }"
        )
        .is_err()
    );
}

#[test]
fn control_plane_roots_are_derived_from_every_composable_ai_root() {
    let roots = ai_control_plane_root_fields();
    for expected in KNOWN_CONTROL_PLANE_ROOTS {
        assert!(
            roots.iter().any(|root| root.eq_ignore_ascii_case(expected)),
            "{expected} is missing from {roots:?}"
        );
    }
    for root in &roots {
        assert_root_refused(root);
    }
}

fn record_entity() -> GraphqlEntitySemanticMetadata {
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
    GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "Record".to_owned(),
        description: "A reviewed application record.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![scalar("recordId", "ID"), scalar("subject", "String")].into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    }
}

fn record_operation(
    kind: GraphqlOperationKind,
    field_name: &str,
) -> GraphqlSemanticOperationDescriptor {
    let operation = GraphqlSemanticOperationDescriptor::custom(
        kind,
        field_name,
        "Operate on one reviewed application record.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "recordId".to_owned(),
            description: "Reviewed record identifier.".to_owned(),
            type_ref: GraphqlSemanticTypeRef::named("ID", GraphqlSemanticTypeKind::Scalar, false),
        }],
        GraphqlSemanticTypeRef::named("Record", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("test operation semantics should validate");
    if kind == GraphqlOperationKind::Mutation {
        operation
            .with_ai_mutation_execution(AiMutationExecutionPolicy::Automatic)
            .expect("test mutation policy should validate")
    } else {
        operation
    }
}

fn target() -> GraphqlExecutionTargetId {
    GraphqlExecutionTargetId::parse("private-router").expect("target should validate")
}

fn query_catalog(root: &str) -> AiGraphqlQueryCapabilityCatalog {
    let sdl = format!(
        "schema {{ query: Query }} type Query {{ {root}(recordId: ID!): Record! }} type Record {{ recordId: ID!, subject: String! }}"
    );
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [record_entity()],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [record_operation(GraphqlOperationKind::Query, root)],
    )
    .expect("query catalogue should validate");
    AiGraphqlQueryCapabilityCatalog::compile(
        "generated-read",
        target(),
        &sdl,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("query capabilities compile without AI knowledge")
}

fn mutation_catalog(root: &str) -> AiGraphqlMutationCapabilityCatalog {
    let sdl = format!(
        "schema {{ query: Query, mutation: Mutation }} type Query {{ GeneratedRecord(recordId: ID!): Record! }} type Mutation {{ {root}(recordId: ID!): Record! }} type Record {{ recordId: ID!, subject: String! }}"
    );
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [record_entity()],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [
            record_operation(GraphqlOperationKind::Query, "GeneratedRecord"),
            record_operation(GraphqlOperationKind::Mutation, root),
        ],
    )
    .expect("mutation catalogue should validate");
    AiGraphqlMutationCapabilityCatalog::compile(
        "generated-write",
        target(),
        &sdl,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("mutation capabilities compile without AI knowledge")
}

#[test]
fn generated_capabilities_refuse_ai_control_plane_roots_all_or_nothing() {
    let mut catalog = AiToolCatalog::new();
    catalog
        .register_query_capability_catalog(&query_catalog("GeneratedRecord"))
        .expect("application query capability registers");
    for root in ["aiSessions", "AiApprovals", "ai_skills"] {
        let mut catalog = AiToolCatalog::new();
        assert!(
            matches!(
                catalog.register_query_capability_catalog(&query_catalog(root)),
                Err(AiError::InvalidConfiguration(_))
            ),
            "{root}"
        );
        assert_eq!(catalog.query_capabilities().count(), 0);
    }

    let mut catalog = AiToolCatalog::new();
    catalog
        .register_mutation_capability_catalog(&mutation_catalog("UpdateRecord"))
        .expect("application mutation capability registers");
    for root in [
        "decideAiApproval",
        "ReviewAiProposal",
        "reclaim_ai_budget_reservation",
    ] {
        let mut catalog = AiToolCatalog::new();
        assert!(
            matches!(
                catalog.register_mutation_capability_catalog(&mutation_catalog(root)),
                Err(AiError::InvalidConfiguration(_))
            ),
            "{root}"
        );
        assert_eq!(catalog.mutation_capabilities().count(), 0);
    }
}

fn subscription_catalog(root: &str) -> AiGraphqlSubscriptionCapabilityCatalog {
    let sdl = format!(
        "schema {{ query: Query, subscription: Subscription }} type Query {{ health: Boolean! }} type Subscription {{ {root}: Record! }} type Record {{ recordId: ID!, subject: String! }}"
    );
    let operation = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Subscription,
        root,
        "Observe reviewed record changes.",
        Vec::new(),
        GraphqlSemanticTypeRef::named("Record", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("test subscription semantics should validate")
    .with_subscription_observation(GraphqlSubscriptionObservationDescriptor {
        replay_mode: GraphqlSubscriptionReplayMode::ReplayThenLive,
        maximum_duration_seconds: Some(120),
        maximum_events: Some(20),
        condition_fields: vec![GraphqlSubscriptionConditionField {
            field_name: "recordId".to_owned(),
            operators: vec![GraphqlSubscriptionConditionOperator::Equal],
        }],
    })
    .expect("test replayable subscription should validate");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [record_entity()],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [operation],
    )
    .expect("subscription catalogue should validate");
    AiGraphqlSubscriptionCapabilityCatalog::compile(
        "generated-subscription",
        target(),
        &sdl,
        &semantics,
        AiGraphqlSubscriptionCapabilityLimits::default(),
    )
    .expect("subscription capabilities compile without AI knowledge")
}

#[test]
fn generated_subscription_capabilities_refuse_ai_control_plane_roots() {
    AiToolCatalog::new()
        .register_subscription_capability_catalog(&subscription_catalog("RecordChanged"))
        .expect("application subscription capability registers");
    for root in ["aiSessionEvents", "AiSessionEvents"] {
        let mut catalog = AiToolCatalog::new();
        assert!(
            matches!(
                catalog.register_subscription_capability_catalog(&subscription_catalog(root)),
                Err(AiError::InvalidConfiguration(_))
            ),
            "{root}"
        );
        assert_eq!(catalog.subscription_capabilities().count(), 0);
    }
}

#[tokio::test]
async fn direct_broker_host_with_active_targets_rejects_stale_index() {
    use std::sync::Arc;

    use agql_auth::{
        AccessTokenMetadata, AuthPrincipal, AuthUser, CurrentPrincipalResolver, PrincipalReference,
        ResolvedPrincipal, SessionContext, SystemClock,
    };
    use async_trait::async_trait;
    use time::{Duration, OffsetDateTime};
    use uuid::Uuid;

    struct StaticResolver(AuthPrincipal);

    #[async_trait]
    impl CurrentPrincipalResolver for StaticResolver {
        async fn resolve(
            &self,
            reference: &PrincipalReference,
        ) -> agql_auth::AuthResult<ResolvedPrincipal> {
            ResolvedPrincipal::new(reference.clone(), self.0.clone(), OffsetDateTime::now_utc())
        }
    }

    struct StaticIndex(Arc<AiCapabilityIndex>);

    impl AiCurrentCapabilityIndex for StaticIndex {
        fn current_index(
            &self,
            _run: &AiCapabilityRunBinding,
        ) -> Result<Arc<AiCapabilityIndex>, AiError> {
            Ok(Arc::clone(&self.0))
        }
    }

    struct AllowAll;

    #[async_trait]
    impl AiCapabilityAuthorityPolicy for AllowAll {
        async fn authorize(
            &self,
            _principal: &ResolvedPrincipal,
            _owning_index: &AiCapabilityIndex,
            _entry: &AiCapabilityIndexEntry,
            _run: &AiCapabilityRunBinding,
        ) -> Result<AiCapabilityAuthorityDecision, AiError> {
            Ok(AiCapabilityAuthorityDecision {
                allowed: true,
                policy_fingerprint: "direct-host-policy-v1".to_owned(),
            })
        }
    }

    let old_sdl = "schema { query: Query } type Query { GeneratedRecord(recordId: ID!): Record! } type Record { recordId: ID!, subject: String! }";
    let active_sdl = "schema { query: Query } type Query { GeneratedRecord(recordId: ID!): Record! } type Record { recordId: ID!, subject: String!, version: Int! }";
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [record_entity()],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [record_operation(
            GraphqlOperationKind::Query,
            "GeneratedRecord",
        )],
    )
    .expect("semantics should compose");
    let old_queries = AiGraphqlQueryCapabilityCatalog::compile(
        "generated-read",
        target(),
        old_sdl,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("old query catalog should compile");
    let old_index = Arc::new(
        AiCapabilityIndex::compile(
            target(),
            old_queries.finished_schema_fingerprint(),
            &semantics,
            Some(&old_queries),
            None,
            None,
            [],
            "target-policy-v1",
            AiCapabilityIndexLimits::default(),
        )
        .expect("old index should compile"),
    );

    let registry_for = |sdl: &str| {
        let mut targets = GraphqlExecutionTargetRegistry::new();
        targets
            .register(GraphqlExecutionTarget {
                id: target(),
                class: GraphqlExecutionTargetClass::Local,
                audience: None,
                resource_type: None,
                resource_id: None,
                schema_fingerprint: finished_schema_fingerprint(sdl),
            })
            .expect("target should register");
        Arc::new(targets)
    };
    let active_targets = registry_for(active_sdl);
    let old_targets = registry_for(old_sdl);
    assert!(active_targets.matches_schema(&target(), &finished_schema_fingerprint(active_sdl)));
    assert!(!active_targets.matches_schema(&target(), old_index.schema_fingerprint()));

    let mut catalog = AiToolCatalog::new();
    catalog
        .register_query_capability_catalog(&old_queries)
        .expect("catalog should register");

    let principal = AuthPrincipal::from(
        AuthUser::new("direct-broker-user".to_owned(), Uuid::from_u128(912))
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                ..AccessTokenMetadata::default()
            }),
    );
    let principal_ref = principal.reference();
    let base_broker = AiCapabilityDiscoveryBroker::new(
        Arc::new(StaticResolver(principal)),
        Arc::new(StaticIndex(Arc::clone(&old_index))),
        Arc::new(AllowAll),
        Arc::new(SystemClock),
        Duration::seconds(30),
    )
    .expect("broker should construct");
    let active_broker = base_broker
        .clone()
        .with_active_targets(active_targets)
        .with_active_tool_catalog(&catalog);
    let matching_broker = base_broker
        .with_active_targets(old_targets)
        .with_active_tool_catalog(&catalog);

    let session = AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default())
        .expect("session should construct");
    let run = AiCapabilityRunBinding {
        session_id: AiSessionId(Uuid::from_u128(1)),
        run_id: AiRunId(Uuid::from_u128(2)),
        attempt_id: Uuid::from_u128(3),
        lease_generation: 1,
        provider_kind: ProviderKind::OpenAi,
        provider_session_fingerprint: "a".repeat(64),
    };
    let search = json!({
        "text": "record",
        "namespace": "generated-read",
        "kind": "generated_entity",
        "maximumResults": 1
    });

    let err = active_broker
        .dispatch_discover(&principal_ref, &run, &session, &search)
        .await
        .expect_err("direct broker bound to active targets must reject stale index");
    assert!(
        matches!(&err, AiError::InvalidInput(msg) if msg == AI_CAPABILITY_STALE),
        "expected AI_CAPABILITY_STALE, got {err:?}"
    );
    assert_eq!(
        classify_safe_application_tool_error(&err),
        Some(AiApplicationToolFailureCode::CapabilityStale)
    );

    let ok = matching_broker
        .dispatch_discover(&principal_ref, &run, &session, &search)
        .await
        .expect("direct broker bound to matching targets admits discovery");
    assert_eq!(ok["candidates"].as_array().map(Vec::len), Some(1));
}
