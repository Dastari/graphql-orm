//! Shared fixtures and catalogues for the provider-call tests.

use super::*;

pub(super) const GENERATED_QUERY_SDL: &str = r#"
        schema { query: Query }
        type Query { GeneratedRecord(recordId: ID!): Record! }
        type Record { recordId: ID!, subject: String! }
    "#;

const GENERATED_MUTATION_SDL: &str = r#"
        schema { query: Query, mutation: Mutation }
        type Query { health: Boolean! }
        type Mutation { CreateRecord(input: RecordInput!): Record! }
        input RecordInput { subject: String! }
        type Record { recordId: ID!, subject: String! }
    "#;

fn generated_mutation_catalog(
    execution_policy: AiMutationExecutionPolicy,
) -> (GraphqlSemanticCatalog, AiGraphqlMutationCapabilityCatalog) {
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
    let operation = GraphqlSemanticOperationDescriptor::custom(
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
        GraphqlSemanticTypeRef::named("Record", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("test mutation semantics should validate")
    .with_ai_mutation_execution(execution_policy)
    .expect("mutation classification should validate");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [entity],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [operation],
    )
    .expect("test mutation catalogue should validate");
    let catalog = AiGraphqlMutationCapabilityCatalog::compile_with_options(
        "generated",
        GraphqlExecutionTargetId::parse("generated-application")
            .expect("generated target should validate"),
        GENERATED_MUTATION_SDL,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
        crate::AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
            crate::AiCustomInputDisclosure::new()
                .with_exportable_field("RecordInput", "subject")
                .expect("handwritten input field should be declared"),
        ),
    )
    .expect("automatic mutation capabilities should compile");
    (semantics, catalog)
}

pub(super) fn generated_query_catalog() -> (GraphqlSemanticCatalog, AiGraphqlQueryCapabilityCatalog)
{
    generated_query_catalog_for_sdl(GENERATED_QUERY_SDL)
}

pub(super) fn generated_query_catalog_for_sdl(
    finished_sdl: &str,
) -> (GraphqlSemanticCatalog, AiGraphqlQueryCapabilityCatalog) {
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
    let operation = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "GeneratedRecord",
        "Read one reviewed application record.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "recordId".to_owned(),
            description: "Reviewed record identifier.".to_owned(),
            type_ref: GraphqlSemanticTypeRef::named("ID", GraphqlSemanticTypeKind::Scalar, false),
        }],
        GraphqlSemanticTypeRef::named("Record", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("test query semantics should validate");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [entity],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [operation],
    )
    .expect("test query catalogue should validate");
    let catalog = AiGraphqlQueryCapabilityCatalog::compile(
        "generated-read",
        GraphqlExecutionTargetId::parse("generated-read-application")
            .expect("generated read target should validate"),
        finished_sdl,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("generated query capabilities should compile");
    (semantics, catalog)
}

pub(super) fn generated_subscription_catalog() -> AiGraphqlSubscriptionCapabilityCatalog {
    let scalar = |field_name: &str| GraphqlSemanticFieldMetadata {
        field_name: field_name.to_owned(),
        description: format!("Reviewed public {field_name}."),
        type_ref: GraphqlSemanticTypeRef::named("String", GraphqlSemanticTypeKind::Scalar, false),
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
        has_field_policy: true,
    };
    let entity = GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "Record".to_owned(),
        description: "A reviewed replayable record event.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![scalar("recordId"), scalar("subject")].into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    };
    let operation = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Subscription,
        "RecordChanged",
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
        [entity],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [operation],
    )
    .expect("test subscription catalogue should validate");
    AiGraphqlSubscriptionCapabilityCatalog::compile(
        "generated-subscription",
        GraphqlExecutionTargetId::parse("generated-subscription-application")
            .expect("subscription target should validate"),
        "schema { query: Query, subscription: Subscription }\n\
             type Query { health: Boolean! }\n\
             type Subscription { RecordChanged: Record! }\n\
             type Record { recordId: String!, subject: String! }",
        &semantics,
        AiGraphqlSubscriptionCapabilityLimits::default(),
    )
    .expect("test subscription capabilities should compile")
}

pub(super) async fn fixture(events: Vec<ProviderEvent>) -> Fixture {
    fixture_with_provider(MockProvider::new(events)).await
}

pub(super) async fn fixture_with_event_batches(
    batches: impl IntoIterator<Item = Vec<ProviderEvent>>,
) -> Fixture {
    fixture_with_provider(MockProvider::new(Vec::new()).with_event_batches(batches)).await
}

pub(super) async fn fixture_with_provider(mock: MockProvider) -> Fixture {
    fixture_with_provider_and_access(mock, Arc::new(AllowAccess)).await
}

pub(super) async fn fixture_with_provider_and_access(
    mock: MockProvider,
    access_policy: Arc<dyn AiAccessPolicy>,
) -> Fixture {
    fixture_with_provider_access_and_static_tools(mock, access_policy, true).await
}

pub(super) async fn approval_required_mutation_fixture() -> Fixture {
    fixture_with_optional_provider_and_automatic_static_with_start(
        MockProvider::new(Vec::new()),
        Arc::new(AllowAccess),
        Some(AiMutationExecutionPolicy::ApprovalRequired),
        None,
        false,
        true,
    )
    .await
}

pub(super) async fn automatic_mutation_fixture() -> Fixture {
    fixture_with_provider_access_and_static_tools(
        MockProvider::new(Vec::new()),
        Arc::new(AllowAccess),
        false,
    )
    .await
}

async fn fixture_with_provider_access_and_static_tools(
    mock: MockProvider,
    access_policy: Arc<dyn AiAccessPolicy>,
    include_static_tools: bool,
) -> Fixture {
    fixture_with_optional_provider(mock, access_policy, include_static_tools, None).await
}

pub(super) async fn fixture_with_optional_provider(
    mock: MockProvider,
    access_policy: Arc<dyn AiAccessPolicy>,
    include_static_tools: bool,
    provider: Option<Arc<dyn crate::AiProvider>>,
) -> Fixture {
    fixture_with_optional_provider_and_automatic_static(
        mock,
        access_policy,
        include_static_tools,
        provider,
        false,
    )
    .await
}

pub(super) async fn fixture_with_optional_provider_and_automatic_static(
    mock: MockProvider,
    access_policy: Arc<dyn AiAccessPolicy>,
    include_static_tools: bool,
    provider: Option<Arc<dyn crate::AiProvider>>,
    automatic_static: bool,
) -> Fixture {
    fixture_with_optional_provider_and_automatic_static_with_start(
        mock,
        access_policy,
        (!include_static_tools).then_some(AiMutationExecutionPolicy::Automatic),
        provider,
        automatic_static,
        true,
    )
    .await
}

pub(super) async fn fixture_with_optional_provider_and_automatic_static_with_start(
    mock: MockProvider,
    access_policy: Arc<dyn AiAccessPolicy>,
    generated_mutation_policy: Option<AiMutationExecutionPolicy>,
    provider: Option<Arc<dyn crate::AiProvider>>,
    automatic_static: bool,
    start: bool,
) -> Fixture {
    fixture_with_tools_and_egress(
        mock,
        access_policy,
        generated_mutation_policy,
        provider,
        automatic_static,
        start,
        None,
    )
    .await
}

pub(super) const STATIC_TOOL_SDL: &str = r#"
type Query { record(id: ID!): Record }
type Mutation { updateRecord(id: ID!): Record! }
type Record { recordId: ID!, subject: String! }
"#;

pub(super) fn fixture_with_tools_and_egress(
    mock: MockProvider,
    access_policy: Arc<dyn AiAccessPolicy>,
    generated_mutation_policy: Option<AiMutationExecutionPolicy>,
    provider: Option<Arc<dyn crate::AiProvider>>,
    automatic_static: bool,
    start: bool,
    custom_tools_and_egress: Option<(AiToolCatalog, Arc<dyn AiEgressPolicy>)>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Fixture> + Send>> {
    // Build the fixture future on the heap so thin forwarding wrappers do
    // not repeat its unoptimized poll frame across the 1 MiB stack guard.
    crate::orm_support::heap_future(move || async move {
        let include_static_tools = generated_mutation_policy.is_none() || automatic_static;
        let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
            .await
            .expect("in-memory SQLite should open");
        let module = AiSchemaModule;
        let migration = database
            .schema()
            .plan_migration_to_entities(
                "provider-call-test-v1",
                "Provider call executor test",
                module.entities(),
            )
            .await
            .expect("AI schema should plan");
        database
            .schema()
            .apply_migration(&migration, ApplyOptions::default())
            .await
            .expect("AI schema should apply");
        crate::orm_runtime_recovery::open_test_epoch(&database).await;

        // The supervised fixture tool is HighImpact, so its approvals always
        // need recent MFA. The fixture principal has just completed it.
        let authenticated_at =
            OffsetDateTime::from_unix_timestamp(OffsetDateTime::now_utc().unix_timestamp())
                .expect("current second should be representable");
        let assurance = agql_auth::SessionAssurance::new(
            authenticated_at,
            ["otp", "pwd"],
            Some("urn:test:loa:2".to_owned()),
            Some("test".to_owned()),
            agql_auth::MfaAcceptance::Satisfied,
        )
        .expect("test assurance should validate");
        let principal = AuthPrincipal::from(
            AuthUser::new("provider-user".to_owned(), Uuid::new_v4())
                .with_session(SessionContext::default().with_assurance(assurance))
                .with_token_claims(AccessTokenMetadata {
                    expires_at: Some(
                        time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap(),
                    ),
                    tenant_id: Some("provider-tenant".to_owned()),
                    auth_time: Some(authenticated_at.unix_timestamp()),
                    amr: Some(vec!["otp".to_owned(), "pwd".to_owned()]),
                    acr: Some("urn:test:loa:2".to_owned()),
                    ..AccessTokenMetadata::default()
                }),
        );
        let scope = AiScope::new("tenant", "provider-tenant").with_tenant_id("provider-tenant");
        let session_id = AiSessionId::new();
        let run_id = AiRunId::new();
        let now = OffsetDateTime::now_utc();
        AiSessionRecord::insert(
            &database,
            CreateAiSessionRecordInput {
                execution_selection: None,
                id: session_id.0,
                owner_principal_kind: "user".to_owned(),
                owner_subject: principal.subject().to_owned(),
                tenant_id: scope.tenant_id.clone(),
                scope_kind: scope.kind.clone(),
                scope_id: scope.id.clone(),
                title: "Provider call test".to_owned(),
                title_revision: 0,
                title_source: "default".to_owned(),
                state: "active".to_owned(),
                stream_head: 0,
                message_head: 0,
                last_activity_at: now.unix_timestamp(),
                archived_at: None,
                deleted_at: None,
            },
        )
        .await
        .expect("test session should insert");
        AiRunRecord::insert(
            &database,
            CreateAiRunRecordInput {
                effect_free_generation: None,
                recovery_epoch_id: None,
                execution_selection: None,
                id: run_id.0,
                session_id: session_id.0,
                input_message_id: Uuid::new_v4(),
                principal_reference: serde_json::to_value(principal.reference())
                    .expect("principal reference should serialize"),
                state: AiRunState::Queued.as_str().to_owned(),
                attempt_id: None,
                lease_owner: None,
                lease_generation: 0,
                lease_expires_at: None,
                lease_heartbeat_at: None,
                retry_count: 0,
                next_attempt_at: Some(now.unix_timestamp()),
                error_code: None,
                latest_checkpoint_id: None,
                cancellation_request_id: None,
                cancellation_requested_at: None,
                recovery_examined_at: 0,
            },
        )
        .await
        .expect("test run should insert");
        AiBudgetPolicyRecord::insert(
            &database,
            CreateAiBudgetPolicyRecordInput {
                id: uuid::Uuid::new_v4(),
                provisioned_by: None,
                scope_key: crate::ai_scope_key(&scope),
                scope_kind: scope.kind.clone(),
                scope_id: scope.id.clone(),
                tenant_id: scope.tenant_id.clone(),
                principal_kind: None,
                principal_subject: None,
                interval_kind: "day".to_owned(),
                maximum_input_tokens: Some(10_000),
                maximum_output_tokens: Some(10_000),
                maximum_tool_units: Some(100),
                maximum_image_units: Some(100),
                maximum_cost_microunits: Some(1_000_000),
                maximum_runs: Some(100),
                enabled: true,
            },
        )
        .await
        .expect("test budget policy should insert");

        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let run_limits =
            AiRunServiceLimits::new(Duration::minutes(5), Duration::hours(1), 16, 2, 8)
                .expect("test run limits should validate");
        let run_service = OrmAiRunService::new(database.clone(), clock.clone(), run_limits);
        let lease = run_service
            .claim_next("provider-worker")
            .await
            .expect("test run should claim")
            .expect("test run should be eligible");
        let lease = if start {
            run_service
                .start(&lease)
                .await
                .expect("test run should start")
        } else {
            lease
        };

        let budget_limits = AiBudgetServiceLimits::new(
            AiBudgetAmounts {
                input_tokens: 10_000,
                output_tokens: 10_000,
                tool_units: 100,
                image_units: 100,
                cost_microunits: 1_000_000,
                runs: 1,
            },
            Duration::minutes(5),
            Duration::seconds(30),
            16,
            8,
        )
        .expect("test budget limits should validate");
        let budget_service = Arc::new(OrmAiBudgetService::new(
            database.clone(),
            clock,
            budget_limits,
        ));
        let audit = Arc::new(OrmAiEgressDecisionAudit::new(database.clone()));
        let document =
            "query Record($recordId: ID!) { record(id: $recordId) { recordId subject } }";
        let disclosure = AiDisclosureSchema::new(
            "record-v1",
            AiDisclosureShape::object(
                AiDisclosureRule::exportable(DataClassification::Internal),
                [(
                    "record".to_owned(),
                    AiDisclosureShape::object(
                        AiDisclosureRule::exportable(DataClassification::Internal),
                        [
                            (
                                "recordId".to_owned(),
                                AiDisclosureShape::scalar(AiDisclosureRule::exportable(
                                    DataClassification::Internal,
                                )),
                            ),
                            (
                                "subject".to_owned(),
                                AiDisclosureShape::scalar(AiDisclosureRule::exportable(
                                    DataClassification::Internal,
                                )),
                            ),
                        ],
                    ),
                )],
            ),
        )
        .expect("tool disclosure should validate");
        let contract = GraphqlOperationContract::new(
            GraphqlExecutionTargetId::parse("local-application").expect("target ID should parse"),
            crate::finished_schema_fingerprint(STATIC_TOOL_SDL),
            "Record",
            document,
            "record-projection-v1",
            disclosure.fingerprint().to_owned(),
        )
        .expect("tool contract should validate");
        let descriptor = AiToolDescriptor::new(
            "records.read",
            "Read one authorized record",
            AiToolOperationKind::Query,
            document,
            json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {"recordId": {"type": "string"}},
                "required": ["recordId"],
                "additionalProperties": false
            }),
        )
        .expect("tool descriptor should validate")
        .with_result_projection("record-projection-v1")
        .with_graphql_contract(contract)
        .with_browser_result_preview(
            AiBrowserResultPreviewPolicy::new(4_096, 10, 4, DataClassification::Internal)
                .expect("preview limits should validate"),
        );
        let mut tool_catalog = AiToolCatalog::new();
        if include_static_tools {
            tool_catalog
                .register_with_disclosure(STATIC_TOOL_SDL, descriptor, disclosure)
                .expect("tool should register");
        }
        let write_document = "mutation UpdateRecord($recordId: ID!) { updateRecord(id: $recordId) { recordId subject } }";
        let write_disclosure = AiDisclosureSchema::new(
            "record-update-v1",
            AiDisclosureShape::object(
                AiDisclosureRule::exportable(DataClassification::Internal),
                [(
                    "updateRecord".to_owned(),
                    AiDisclosureShape::object(
                        AiDisclosureRule::exportable(DataClassification::Internal),
                        [
                            (
                                "recordId".to_owned(),
                                AiDisclosureShape::scalar(AiDisclosureRule::exportable(
                                    DataClassification::Internal,
                                )),
                            ),
                            (
                                "subject".to_owned(),
                                AiDisclosureShape::scalar(AiDisclosureRule::exportable(
                                    DataClassification::Internal,
                                )),
                            ),
                        ],
                    ),
                )],
            ),
        )
        .expect("write disclosure should validate");
        let write_contract = GraphqlOperationContract::new(
            GraphqlExecutionTargetId::parse("local-application").expect("target ID should parse"),
            crate::finished_schema_fingerprint(STATIC_TOOL_SDL),
            "UpdateRecord",
            write_document,
            "record-update-projection-v1",
            write_disclosure.fingerprint().to_owned(),
        )
        .expect("write contract should validate");
        let write_descriptor = AiToolDescriptor::new(
            "records.update",
            "Update one authorized record after exact approval",
            AiToolOperationKind::Mutation,
            write_document,
            json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {"recordId": {"type": "string"}},
                "required": ["recordId"],
                "additionalProperties": false
            }),
        )
        .expect("write descriptor should validate")
        .with_result_projection("record-update-projection-v1")
        .with_graphql_contract(write_contract)
        .with_maturity(ToolMaturity::SupervisedWrite)
        .with_risk(AiToolRisk::HighImpact, AiApprovalRule::OneShot);
        if automatic_static {
            let mut automatic = write_descriptor.clone();
            automatic.id = AiToolId::parse("records.automatic").unwrap();
            let automatic = automatic
                .with_maturity(ToolMaturity::AutonomousWrite)
                .with_risk(AiToolRisk::NonIdempotentWrite, AiApprovalRule::None);
            tool_catalog
                .register_with_disclosure(STATIC_TOOL_SDL, automatic, write_disclosure.clone())
                .unwrap();
        }
        if include_static_tools {
            tool_catalog
                .register_with_disclosure(STATIC_TOOL_SDL, write_descriptor, write_disclosure)
                .expect("supervised write should register");
        }
        let mut generated_target_policy = AiGeneratedGraphqlTargetPolicySet::new();
        let mut generated_query_id = None;
        let mut generated_query_fingerprint = None;
        let mut generated_query_schema_fingerprint = None;
        if include_static_tools {
            let (query_semantics, query_catalog) = generated_query_catalog();
            let generated_query = query_catalog
                .capabilities()
                .next()
                .expect("one generated query should compile");
            generated_query_id = Some(generated_query.id().clone());
            generated_query_fingerprint = Some(generated_query.fingerprint().to_owned());
            generated_query_schema_fingerprint =
                Some(query_catalog.finished_schema_fingerprint().to_owned());
            generated_target_policy
                .bind(
                    AiGeneratedGraphqlTargetPolicyBinding::new(
                        generated_query.target_id().clone(),
                        query_catalog.finished_schema_fingerprint(),
                        query_semantics.fingerprint.clone(),
                    )
                    .expect("generated read target binding should validate")
                    .allow_queries(),
                )
                .expect("generated read target should bind once");
            tool_catalog
                .register_query_capability_catalog(&query_catalog)
                .expect("generated query catalogue should register");
        }
        let mut automatic_mutation_id = None;
        let mut automatic_mutation_fingerprint = None;
        let mut automatic_schema_fingerprint = None;
        let mutation_catalog = generated_mutation_policy.map(generated_mutation_catalog);
        if let Some((execution_policy, (mutation_semantics, mutation_catalog))) =
            generated_mutation_policy.zip(mutation_catalog.as_ref())
        {
            let automatic_mutation = mutation_catalog
                .capabilities()
                .next()
                .expect("one automatic mutation should compile");
            automatic_mutation_id = Some(automatic_mutation.id().clone());
            automatic_mutation_fingerprint = Some(automatic_mutation.fingerprint().to_owned());
            automatic_schema_fingerprint =
                Some(mutation_catalog.finished_schema_fingerprint().to_owned());
            let binding = AiGeneratedGraphqlTargetPolicyBinding::new(
                automatic_mutation.target_id().clone(),
                mutation_catalog.finished_schema_fingerprint(),
                mutation_semantics.fingerprint.clone(),
            )
            .expect("generated target binding should validate");
            generated_target_policy
                .bind(match execution_policy {
                    AiMutationExecutionPolicy::ApprovalRequired => {
                        binding.allow_approval_required_mutations()
                    }
                    _ => binding.allow_automatic_mutations(),
                })
                .expect("generated target should bind once");
            tool_catalog
                .register_mutation_capability_catalog(mutation_catalog)
                .expect("automatic mutation catalogue should register");
        }
        let mut targets = GraphqlExecutionTargetRegistry::new();
        targets
            .register(GraphqlExecutionTarget {
                id: GraphqlExecutionTargetId::parse("local-application")
                    .expect("target ID should parse"),
                class: GraphqlExecutionTargetClass::Local,
                audience: None,
                resource_type: None,
                resource_id: None,
                schema_fingerprint: crate::finished_schema_fingerprint(STATIC_TOOL_SDL),
            })
            .expect("target should register");
        if let Some(schema_fingerprint) = automatic_schema_fingerprint {
            targets
                .register(GraphqlExecutionTarget {
                    id: GraphqlExecutionTargetId::parse("generated-application")
                        .expect("generated target ID should parse"),
                    class: GraphqlExecutionTargetClass::Local,
                    audience: None,
                    resource_type: None,
                    resource_id: None,
                    schema_fingerprint,
                })
                .expect("generated target should register");
        }
        if let Some(schema_fingerprint) = generated_query_schema_fingerprint {
            targets
                .register(GraphqlExecutionTarget {
                    id: GraphqlExecutionTargetId::parse("generated-read-application")
                        .expect("generated read target ID should parse"),
                    class: GraphqlExecutionTargetClass::Local,
                    audience: None,
                    resource_type: None,
                    resource_id: None,
                    schema_fingerprint,
                })
                .expect("generated read target should register");
        }
        let tool_policy_version = Arc::new(AtomicUsize::new(1));
        let refusal = Arc::new(AtomicUsize::new(0));
        let fail_execution = Arc::new(AtomicBool::new(false));
        let completed_executions = Arc::new(AtomicUsize::new(0));
        let principal_resolutions = Arc::new(AtomicUsize::new(0));
        let generated_authorization = AiGeneratedGraphqlAuthorizationPolicy::new(
            generated_target_policy.clone(),
            Arc::new(AllowTools(tool_policy_version.clone())),
        );
        let provider = provider.unwrap_or_else(|| Arc::new(mock.clone()));
        let compaction_admission = Arc::new(CompactionAdmissionResolver {
            admitted: AtomicBool::new(true),
            provider: std::sync::Mutex::new(provider.clone()),
            expire_during_admission: std::sync::Mutex::new(None),
        });
        let (tool_catalog, egress_policy) =
            custom_tools_and_egress.unwrap_or_else(|| (tool_catalog, Arc::new(AllowEgress)));
        // A replacement catalog may name a logical target the static fixture
        // did not register. Pin each one to the SDL its capabilities compiled.
        for (target_id, schema_fingerprint) in tool_catalog
            .query_capabilities()
            .map(|capability| {
                (
                    capability.target_id(),
                    capability.finished_schema_fingerprint(),
                )
            })
            .chain(tool_catalog.mutation_capabilities().map(|capability| {
                (
                    capability.target_id(),
                    capability.finished_schema_fingerprint(),
                )
            }))
            .chain(tool_catalog.subscription_capabilities().map(|capability| {
                (
                    capability.target_id(),
                    capability.finished_schema_fingerprint(),
                )
            }))
        {
            if targets.target(target_id).is_none() {
                targets
                    .register(GraphqlExecutionTarget {
                        id: target_id.clone(),
                        class: GraphqlExecutionTargetClass::Local,
                        audience: None,
                        resource_type: None,
                        resource_id: None,
                        schema_fingerprint: schema_fingerprint.to_owned(),
                    })
                    .expect("custom capability target should register");
            }
        }
        let runtime = AiRuntime::builder()
            .principal_resolver(Arc::new(CountingResolver {
                principal: principal.clone(),
                resolutions: principal_resolutions.clone(),
            }))
            .access_policy(access_policy)
            .tool_authorization_policy(Arc::new(generated_authorization))
            .request_context_factory(Arc::new(ContextFactory))
            .graphql_executor(Arc::new(Executor {
                refusal: refusal.clone(),
                fail: fail_execution.clone(),
                completed: completed_executions.clone(),
            }))
            .graphql_targets(targets)
            .egress_policy(egress_policy)
            .deployment_egress(AiDeploymentEgressBoundary {
                allowed_destination_trust: [
                    AiDestinationTrust::Local,
                    AiDestinationTrust::ManagedProvider,
                ]
                .into_iter()
                .collect(),
                allowed_capabilities: [
                    AiEgressCapability::ModelInference,
                    AiEgressCapability::ToolResult,
                    AiEgressCapability::ImageAnalysis,
                    AiEgressCapability::ProviderFile,
                    AiEgressCapability::WebSearch,
                ]
                .into_iter()
                .collect(),
                maximum_classification: DataClassification::Internal,
                maximum_bytes: 16_384,
                maximum_attachments: 8,
            })
            .maximum_tool_maturity(if include_static_tools && !automatic_static {
                ToolMaturity::SupervisedWrite
            } else {
                ToolMaturity::AutonomousWrite
            })
            .generated_graphql_target_policy(generated_target_policy.clone())
            .tool_catalog(tool_catalog)
            .secret_store(Arc::new(EnvironmentSecretStore::new()))
            .content_protection_policy_resolver(Arc::new(ProtectionPolicy))
            .content_protector(Arc::new(DatabaseManagedContentProtector))
            .provider_with_compaction_admission(
                provider,
                "mock-profile",
                compaction_admission.clone(),
            )
            .expect("mock provider should register")
            .build()
            .expect("test runtime should build");
        runtime
            .start_gate()
            .open(&crate::orm_runtime_recovery::open_test_epoch(&database).await)
            .expect("test runtime should open");

        Fixture {
            database,
            runtime: Arc::new(runtime),
            run_service,
            budget_service,
            audit,
            principal,
            mock,
            lease,
            scope,
            tool_policy_version,
            fail_execution,
            refusal,
            completed_executions,
            principal_resolutions,
            compaction_admission,
            generated_query_id,
            generated_query_fingerprint,
            generated_target_policy,
            automatic_mutation_id,
            automatic_mutation_fingerprint,
            mutation_catalog,
        }
    })
}

pub(super) fn automatic_mutation_result(fixture: &Fixture) -> AiProviderCallResult {
    let automatic_mutation_id = fixture
        .automatic_mutation_id
        .as_ref()
        .expect("automatic fixture should expose its exact capability");
    let mut result = AiProviderCallResult::test_result(
        &fixture.lease,
        None,
        "automatic-mutation-response",
        vec![(
            "automatic-mutation-call",
            automatic_mutation_id.as_str(),
            json!({
                "arguments": {"input": {"subject": "created by test"}},
                "fields": {"recordId": true, "subject": true},
                "relationships": {}
            }),
        )],
    );
    result.tool_calls[0].tool_fingerprint = fixture
        .automatic_mutation_fingerprint
        .clone()
        .expect("automatic fixture should expose its exact fingerprint");
    result
}

pub(super) fn automatic_mutation_context(fixture: &Fixture) -> AiApplicationToolCallContext {
    AiApplicationToolCallContext::new(
        0,
        0,
        fixture.scope.clone(),
        "automatic-mutation-fault-test",
        "automatic-mutation-response",
    )
    .expect("automatic mutation context should validate")
}

pub(super) fn automatic_mutation_route() -> AiToolResultEgressRoute {
    AiToolResultEgressRoute::new(
        "mock-profile",
        "local-mock",
        AiDestinationTrust::Local,
        "continue_automatic_mutation_result",
        "none",
        "egress-v1",
    )
    .expect("automatic mutation egress route should validate")
}

pub(super) fn automatic_mutation_service(
    fixture: &Fixture,
    audit: Arc<dyn AiEgressDecisionAudit>,
) -> OrmAiApplicationToolCallService {
    OrmAiApplicationToolCallService::new(
        fixture.run_service.clone(),
        fixture.runtime.clone(),
        audit,
        Arc::new(SystemClock),
        AiApplicationToolCallLimits::new(
            8_192,
            16_384,
            4,
            4,
            Duration::seconds(30),
            Duration::seconds(10),
        )
        .expect("automatic mutation tool limits should validate"),
    )
}

pub(super) async fn static_automatic_fixture() -> Fixture {
    fixture_with_optional_provider_and_automatic_static(
        MockProvider::new(Vec::new()),
        Arc::new(AllowAccess),
        true,
        None,
        true,
    )
    .await
}

pub(super) fn static_automatic_result(fixture: &Fixture, record_id: &str) -> AiProviderCallResult {
    let id = AiToolId::parse("records.automatic").unwrap();
    let mut result = AiProviderCallResult::test_result(
        &fixture.lease,
        None,
        "static-mutation-response",
        vec![(
            "static-mutation-call",
            id.as_str(),
            json!({"recordId": record_id}),
        )],
    );
    result.tool_calls[0].tool_fingerprint = fixture
        .runtime
        .tool_catalog()
        .descriptor(&id)
        .unwrap()
        .fingerprint
        .clone();
    result
}

pub(super) fn consequential_test_service(
    fixture: &Fixture,
) -> (OrmAiConsequentialToolCallService, OrmAiApprovalService) {
    let approval_service = OrmAiApprovalService::new(
        fixture.database.clone(),
        fixture.run_service.clone(),
        Arc::new(Resolver(fixture.principal.clone())),
        Arc::new(AllowApprovals),
        Arc::new(fixture.runtime.tool_catalog().clone()),
        agql_auth::RecentMfaPolicy {
            maximum_age: Duration::minutes(5),
            clock_skew: Duration::seconds(30),
            allowed_amr: Vec::new(),
            allowed_acr: Vec::new(),
            required_amr: Vec::new(),
            required_context: None,
            match_mode: agql_auth::AssuranceMatchMode::All,
        },
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
        Arc::new(SystemClock),
    );
    let service = OrmAiConsequentialToolCallService::new(
        fixture.run_service.clone(),
        fixture.runtime.clone(),
        approval_service.clone(),
        Arc::new(PreviewBuilder),
        fixture.audit.clone(),
        Arc::new(SystemClock),
        AiApplicationToolCallLimits::new(
            8_192,
            16_384,
            4,
            4,
            Duration::seconds(30),
            Duration::seconds(10),
        )
        .expect("test tool limits should validate"),
    );
    (service, approval_service)
}

pub(super) async fn stage_approved_supervised_call(
    fixture: &Fixture,
) -> (
    OrmAiConsequentialToolCallService,
    AiRequestedConsequentialToolCall,
) {
    let provider_executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
            .expect("test provider limits should validate"),
    );
    let provider_result = provider_executor
        .execute(&fixture.lease, supervised_tool_plan(fixture))
        .await
        .expect("supervised provider call should normalize");
    let (service, approval_service) = consequential_test_service(fixture);
    let context = AiApplicationToolCallContext::new(
        0,
        0,
        fixture.scope.clone(),
        "supervised-recovery-test",
        provider_result.budget_reservation_id().0.to_string(),
    )
    .expect("supervised context should validate");
    let requested = service
        .request_approval(
            &fixture.lease,
            &provider_result,
            context,
            OffsetDateTime::now_utc() + Duration::minutes(5),
            false,
        )
        .await
        .expect("supervised call should park for approval");
    let pending = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
        .await
        .expect("approval lookup should succeed")
        .expect("approval should exist");
    approval_service
        .decide_approval(
            &fixture.principal,
            DecideAiApprovalInput {
                id: requested.approval_id().0,
                decision: AiApprovalDecision::Approve,
                expected_version: pending.row_version,
            },
        )
        .await
        .expect("human approval should persist");
    (service, requested)
}

pub(super) async fn reservation_state(database: &Database<SqliteBackend>) -> String {
    database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                let rows = tx
                    .query::<AiBudgetReservationRecord>()
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                if rows.len() != 1 {
                    return Err(OrmPublicError::internal(
                        "expected exactly one budget reservation",
                    ));
                }
                Ok(rows.into_iter().next().expect("one row was checked").state)
            })
        })
        .await
        .expect("reservation state should query")
}

pub(super) async fn reservation_count(database: &Database<SqliteBackend>) -> i64 {
    database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiBudgetReservationRecord>()
                    .count()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("reservation count should query")
}

/// Adopts the checkpoint of a run once for every row of the run, while only that
/// row is hidden, and returns the entities that the adoption reads.
///
/// A hidden row may be one that the adoption does not need. It is never a
/// refusal, because that would close the run.
pub(super) async fn adopt_with_each_row_hidden(
    fixture: &Fixture,
    run_id: Uuid,
    adopt: impl AsyncFn(OrmAiRunService) -> Result<(), AiError>,
) -> BTreeSet<&'static str> {
    let mut rows = Vec::new();
    macro_rules! rows_of_run {
        ($($record:ident => $run:expr),+ $(,)?) => {
            $(rows.extend(
                $record::query(fixture.database.pool())
                    .limit(100)
                    .fetch_all()
                    .await
                    .expect("rows of the run")
                    .into_iter()
                    .filter(|row: &$record| $run(row) == Some(run_id))
                    .map(|row| (stringify!($record), row.id)),
            );)+
        };
    }
    rows_of_run!(
        AiApprovalRecord => |_: &AiApprovalRecord| Some(run_id),
        AiBudgetReservationRecord => |row: &AiBudgetReservationRecord| Some(row.run_id),
        AiEgressEventRecord => |row: &AiEgressEventRecord| row.run_id,
        AiNativeApprovalCandidateRecord => |row: &AiNativeApprovalCandidateRecord| Some(row.run_id),
        AiRunAttemptRecord => |row: &AiRunAttemptRecord| Some(row.run_id),
        AiRunCheckpointRecord => |row: &AiRunCheckpointRecord| Some(row.run_id),
        AiRunStepRecord => |row: &AiRunStepRecord| Some(row.run_id),
        AiSessionRecord => |_: &AiSessionRecord| Some(run_id),
        AiSubscriptionWaitAdoptionRecord => |row: &AiSubscriptionWaitAdoptionRecord| Some(row.run_id),
        AiSubscriptionWaiterRecord => |row: &AiSubscriptionWaiterRecord| Some(row.run_id),
        AiToolCallRecord => |row: &AiToolCallRecord| Some(row.run_id),
    );
    let mut read = BTreeSet::new();
    for (entity, id) in rows {
        let hidden = crate::hidden_rows_test_policy::HiddenRows::default();
        hidden.hide(entity, id);
        let run_service = OrmAiRunService::new(
            hidden.guard(&fixture.database),
            Arc::new(SystemClock),
            AiRunServiceLimits::new(Duration::minutes(5), Duration::hours(1), 16, 2, 8).unwrap(),
        );
        match adopt(run_service).await {
            Ok(()) => {}
            Err(AiError::PersistenceFailed) => {
                read.insert(entity);
            }
            Err(error) => panic!("a hidden {entity} is a refusal: {error:?}"),
        }
    }
    read
}
