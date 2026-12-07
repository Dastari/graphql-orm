use super::*;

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

pub(super) async fn automatic_mutation_fixture() -> Fixture {
    fixture_with_provider_access_and_static_tools(
        MockProvider::new(Vec::new()),
        Arc::new(AllowAccess),
        false,
    )
    .await
}

pub(super) async fn fixture_with_provider_access_and_static_tools(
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
    let include_static_tools = generated_mutation_policy.is_none();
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
    let principal = AuthPrincipal::User(AuthUser {
        user_id: "provider-user".to_owned(),
        session_id: Uuid::new_v4(),
        roles: vec![],
        scopes: vec![],
        session: SessionContext::default().with_assurance(assurance),
        token_claims: AccessTokenMetadata {
            tenant_id: Some("provider-tenant".to_owned()),
            auth_time: Some(authenticated_at.unix_timestamp()),
            amr: Some(vec!["otp".to_owned(), "pwd".to_owned()]),
            acr: Some("urn:test:loa:2".to_owned()),
            ..AccessTokenMetadata::default()
        },
    });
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
    let run_limits = AiRunServiceLimits::new(Duration::minutes(5), Duration::hours(1), 16, 2, 8)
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
    let document = "query Record($recordId: ID!) { record(id: $recordId) { recordId subject } }";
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
        "schema-v1",
        "Record",
        document,
        "record-projection-v1",
        disclosure.fingerprint.clone(),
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
            .register_with_disclosure(descriptor, disclosure)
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
        "schema-v1",
        "UpdateRecord",
        write_document,
        "record-update-projection-v1",
        write_disclosure.fingerprint.clone(),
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
            .register_with_disclosure(automatic, write_disclosure.clone())
            .unwrap();
    }
    if include_static_tools {
        tool_catalog
            .register_with_disclosure(write_descriptor, write_disclosure)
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
    if let Some(execution_policy) = generated_mutation_policy {
        let (mutation_semantics, mutation_catalog) = generated_mutation_catalog(execution_policy);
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
            .register_mutation_capability_catalog(&mutation_catalog)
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
            schema_fingerprint: "schema-v1".to_owned(),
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
        .egress_policy(Arc::new(AllowEgress))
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
        .provider_with_compaction_admission(provider, "mock-profile", compaction_admission.clone())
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
    }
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

pub(super) fn plan(fixture: &Fixture) -> AiProviderCallPlan {
    let request = ModelRequest {
        model: "mock-model".to_owned(),
        instructions: vec!["Return a bounded test response".to_owned()],
        input: vec![ModelInputBlock::Text {
            text: "hello".to_owned(),
        }],
        continuation: None,
        continuation_mode: crate::ModelContinuationMode::ProviderRetained,
        tools: vec![],
        builtin_tools: vec![],
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(100),
    };
    let budget = AiBudgetReservationRequest {
        scope: fixture.scope.clone(),
        session_id: fixture.lease.session_id(),
        run_id: fixture.lease.run_id(),
        attempt_id: fixture.lease.attempt_id(),
        lease_generation: fixture.lease.lease_generation(),
        provider_kind: ProviderKind::OpenAiCompatible,
        model: request.model.clone(),
        reasoning_effort: request.reasoning_effort,
        pricing_policy_version: "test-pricing-v1".to_owned(),
        estimate: AiBudgetAmounts {
            input_tokens: 100,
            output_tokens: 100,
            tool_units: 0,
            image_units: 0,
            cost_microunits: 100,
            runs: 1,
        },
        idempotency_key: format!("provider:{}:1", fixture.lease.attempt_id()),
        expires_at: OffsetDateTime::now_utc() + Duration::minutes(2),
    };
    let estimated_bytes = request.conservative_egress_bytes();
    let manifest = AiEgressManifest {
        provider_profile_id: "mock-profile".to_owned(),
        provider_kind: ProviderKind::OpenAiCompatible.as_str().to_owned(),
        model: request.model.clone(),
        destination: "local-mock".to_owned(),
        destination_trust: AiDestinationTrust::ManagedProvider,
        capability: AiEgressCapability::ModelInference,
        scope: fixture.scope.clone(),
        session_id: Some(fixture.lease.session_id()),
        run_id: Some(fixture.lease.run_id()),
        sources: vec![AiDataSourceRef {
            kind: "message_block".to_owned(),
            reference: "test-source".to_owned(),
            classification: DataClassification::Internal,
            trust: AiSourceTrust::UserProvided,
        }],
        estimated_bytes,
        estimated_tokens: 100,
        attachment_count: 0,
        purpose: "test_inference".to_owned(),
        retention: "none".to_owned(),
        residency: None,
        policy_version: "egress-v1".to_owned(),
        consent_reference: None,
    };
    AiProviderCallPlan::new(
        ProviderKind::OpenAiCompatible,
        request,
        budget,
        vec![manifest],
        "provider-call-test",
    )
    .expect("test provider plan should validate")
}

pub(super) fn web_search_plan(
    fixture: &Fixture,
    maximum_builtin_tool_calls: u64,
) -> AiProviderCallPlan {
    let mut base = plan(fixture);
    base.request.builtin_tools = vec![ModelBuiltinTool::WebSearch {
        domains: crate::ModelWebSearchDomainPolicy::AllowedDomains {
            domains: vec!["example.com".to_owned()],
        },
    }];
    base.request.maximum_builtin_tool_calls = Some(maximum_builtin_tool_calls);
    base.budget.estimate.tool_units = maximum_builtin_tool_calls;
    base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
    let mut web_search_manifest = base.transfers[0].clone();
    web_search_manifest.capability = AiEgressCapability::WebSearch;
    base.transfers.push(web_search_manifest);
    AiProviderCallPlan::new(
        base.provider_kind,
        base.request,
        base.budget,
        base.transfers,
        base.correlation_id,
    )
    .expect("web-search provider plan should validate")
}

pub(super) fn tool_plan(fixture: &Fixture) -> AiProviderCallPlan {
    let descriptor = fixture
        .runtime
        .tool_catalog()
        .descriptor(&AiToolId::parse("records.read").expect("tool ID should parse"))
        .expect("tool should be registered");
    let mut policy = AiToolPolicySet::new(ToolMaturity::ReadOnly);
    policy.bind(AiToolPolicyBinding {
        tool_id: descriptor.id.clone(),
        fingerprint: descriptor.fingerprint.clone(),
        enabled: true,
    });
    let mut base = plan(fixture);
    base.request.tools = vec![ModelToolDefinition {
        tool_id: descriptor.id.as_str().to_owned(),
        provider_name: "records_read".to_owned(),
        fingerprint: descriptor.fingerprint.clone(),
        description: descriptor.description.clone(),
        parameters: descriptor.argument_schema.clone(),
        strict: true,
        defer_loading: false,
    }];
    base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
    AiProviderCallPlan::new_with_tools(
        base.provider_kind,
        base.request,
        base.budget,
        base.transfers,
        base.correlation_id,
        fixture.runtime.tool_catalog(),
        &policy,
    )
    .expect("registered enabled read-only tool plan should validate")
}

pub(super) fn dynamic_web_search_plan(
    fixture: &Fixture,
    maximum_builtin_tool_calls: u64,
) -> AiProviderCallPlan {
    let mut base = tool_plan(fixture);
    base.request.builtin_tools = vec![ModelBuiltinTool::WebSearch {
        domains: crate::ModelWebSearchDomainPolicy::AllowedDomains {
            domains: vec!["example.com".to_owned()],
        },
    }];
    base.request.maximum_builtin_tool_calls = Some(maximum_builtin_tool_calls);
    base.budget.estimate.tool_units = maximum_builtin_tool_calls;
    base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
    let mut web_search_manifest = base.transfers[0].clone();
    web_search_manifest.capability = AiEgressCapability::WebSearch;
    base.transfers.push(web_search_manifest);
    AiProviderCallPlan::new_with_tools(
        base.provider_kind,
        base.request,
        base.budget,
        base.transfers,
        base.correlation_id,
        fixture.runtime.tool_catalog(),
        &static_read_policy(fixture),
    )
    .expect("dynamic-tool and web-search provider plan should validate")
}

pub(super) fn static_read_policy(fixture: &Fixture) -> AiToolPolicySet {
    let descriptor = fixture
        .runtime
        .tool_catalog()
        .descriptor(&AiToolId::parse("records.read").expect("tool ID should parse"))
        .expect("static read tool should be registered");
    let mut policy = AiToolPolicySet::new(ToolMaturity::ReadOnly);
    policy.bind(AiToolPolicyBinding {
        tool_id: descriptor.id.clone(),
        fingerprint: descriptor.fingerprint.clone(),
        enabled: true,
    });
    policy
}

pub(super) fn mixed_read_definitions(fixture: &Fixture) -> Vec<ModelToolDefinition> {
    let static_id = AiToolId::parse("records.read").expect("tool ID should parse");
    let generated_id = fixture
        .generated_query_id
        .as_ref()
        .expect("mixed fixture should expose its generated query");
    vec![
        fixture
            .runtime
            .tool_catalog()
            .read_only_model_definition(&static_id, "records_read")
            .expect("static read definition should project"),
        fixture
            .runtime
            .tool_catalog()
            .query_capability_model_definition(generated_id, "generated_record")
            .expect("generated query definition should project"),
    ]
}

pub(super) fn mixed_read_plan(fixture: &Fixture) -> AiProviderCallPlan {
    read_capability_plan_with(
        fixture,
        mixed_read_definitions(fixture),
        &static_read_policy(fixture),
        &fixture.generated_target_policy,
    )
    .expect("mixed read capability plan should validate")
}

pub(super) fn read_rule_binding_snapshot(
    plan: &AiProviderCallPlan,
) -> Vec<(String, ToolMaturity, AiApprovalRule)> {
    plan.tool_rule_bindings
        .iter()
        .map(|binding| {
            (
                binding.fingerprint.clone(),
                binding.maturity,
                binding.approval,
            )
        })
        .collect()
}

pub(super) fn read_capability_plan_with(
    fixture: &Fixture,
    definitions: Vec<ModelToolDefinition>,
    static_policy: &AiToolPolicySet,
    generated_targets: &AiGeneratedGraphqlTargetPolicySet,
) -> Result<AiProviderCallPlan, AiError> {
    let mut base = plan(fixture);
    base.request.tools = definitions;
    base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
    AiProviderCallPlan::new_with_read_capabilities(
        base.provider_kind,
        base.request,
        base.budget,
        base.transfers,
        base.correlation_id,
        fixture.runtime.tool_catalog(),
        static_policy,
        generated_targets,
    )
}

pub(super) fn static_read_request(fixture: &Fixture, correlation_id: &str) -> ToolGraphqlRequest {
    let descriptor = fixture
        .runtime
        .tool_catalog()
        .descriptor(&AiToolId::parse("records.read").expect("tool ID should parse"))
        .expect("static read tool should be registered");
    let contract = descriptor
        .graphql_contract
        .clone()
        .expect("static read tool should bind GraphQL");
    ToolGraphqlRequest {
        document: descriptor.document.clone(),
        operation_name: contract.operation_name.clone(),
        contract,
        variables: json!({"recordId": correlation_id}),
        invocation: GraphqlInvocationContext {
            run_id: fixture.lease.run_id(),
            tool_call_id: AiToolCallId::new(),
            scope: fixture.scope.clone(),
            correlation_id: correlation_id.to_owned(),
            causation_id: correlation_id.to_owned(),
            delegation_reference: None,
            idempotency_key: None,
        },
    }
}

pub(super) fn generated_read_plan() -> serde_json::Value {
    json!({
        "arguments": {"recordId": "generated-1"},
        "fields": {"recordId": true, "subject": true},
        "relationships": {}
    })
}

pub(super) fn generated_read_invocation(
    fixture: &Fixture,
    correlation_id: &str,
) -> GraphqlInvocationContext {
    GraphqlInvocationContext {
        run_id: fixture.lease.run_id(),
        tool_call_id: AiToolCallId::new(),
        scope: fixture.scope.clone(),
        correlation_id: correlation_id.to_owned(),
        causation_id: correlation_id.to_owned(),
        delegation_reference: None,
        idempotency_key: None,
    }
}

pub(super) fn stateless_tool_plan(fixture: &Fixture) -> AiProviderCallPlan {
    let mut plan = tool_plan(fixture);
    plan.request.continuation_mode = ModelContinuationMode::StatelessReplay;
    plan.transfers[0].estimated_bytes = plan.request.conservative_egress_bytes();
    plan
}

pub(super) fn attachment_plan(fixture: &Fixture, bytes: &[u8]) -> AiProviderCallPlan {
    let mut base = plan(fixture);
    let attachment = ModelInputBlock::Attachment {
        attachment_id: Uuid::new_v4().to_string(),
        mime: "image/png".to_owned(),
        byte_count: bytes.len() as u64,
        sha256: hex::encode(sha2::Sha256::digest(bytes)),
    };
    let exact_reference = attachment
        .attachment_egress_reference()
        .expect("attachment source should be canonical");
    base.request.input.push(attachment);
    base.budget.estimate.image_units = 1;
    let estimated_bytes = base.request.conservative_egress_bytes();
    base.transfers[0].attachment_count = 1;
    base.transfers[0].estimated_bytes = estimated_bytes;
    let image_manifest = AiEgressManifest {
        provider_profile_id: "mock-profile".to_owned(),
        provider_kind: ProviderKind::OpenAiCompatible.as_str().to_owned(),
        model: base.request.model.clone(),
        destination: "local-mock".to_owned(),
        destination_trust: AiDestinationTrust::Local,
        capability: AiEgressCapability::ImageAnalysis,
        scope: fixture.scope.clone(),
        session_id: Some(fixture.lease.session_id()),
        run_id: Some(fixture.lease.run_id()),
        sources: vec![AiDataSourceRef {
            kind: "attachment".to_owned(),
            reference: exact_reference,
            classification: DataClassification::Internal,
            trust: AiSourceTrust::UserProvided,
        }],
        estimated_bytes,
        estimated_tokens: 100,
        attachment_count: 1,
        purpose: "test_image_analysis".to_owned(),
        retention: "none".to_owned(),
        residency: None,
        policy_version: "egress-v1".to_owned(),
        consent_reference: None,
    };
    base.transfers.push(image_manifest);
    AiProviderCallPlan::new(
        base.provider_kind,
        base.request,
        base.budget,
        base.transfers,
        base.correlation_id,
    )
    .expect("exact attachment provider plan should validate")
}

pub(super) fn supervised_tool_plan(fixture: &Fixture) -> AiProviderCallPlan {
    let descriptor = fixture
        .runtime
        .tool_catalog()
        .descriptor(&AiToolId::parse("records.update").expect("tool ID should parse"))
        .expect("supervised tool should be registered");
    let mut policy = AiToolPolicySet::new(ToolMaturity::SupervisedWrite);
    policy.bind(AiToolPolicyBinding {
        tool_id: descriptor.id.clone(),
        fingerprint: descriptor.fingerprint.clone(),
        enabled: true,
    });
    let mut base = plan(fixture);
    base.request.tools = vec![ModelToolDefinition {
        tool_id: descriptor.id.as_str().to_owned(),
        provider_name: "records_update".to_owned(),
        fingerprint: descriptor.fingerprint.clone(),
        description: descriptor.description.clone(),
        parameters: descriptor.argument_schema.clone(),
        strict: true,
        defer_loading: false,
    }];
    base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
    AiProviderCallPlan::new_with_supervised_tools(
        base.provider_kind,
        base.request,
        base.budget,
        base.transfers,
        base.correlation_id,
        fixture.runtime.tool_catalog(),
        &policy,
    )
    .expect("registered enabled supervised tool plan should validate")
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
