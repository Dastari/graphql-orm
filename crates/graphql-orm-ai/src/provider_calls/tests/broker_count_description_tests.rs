use async_graphql_parser::types::{TypeKind, TypeSystemDefinition};

use super::*;
use crate::AiAgentReadOnlyToolExecutor;

mod surface {
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "count_records",
        plural = "CountRecords",
        default_sort = "id ASC",
        aggregate = true,
        description = "Records for the count description fixture"
    )]
    pub struct CountRecord {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
    }

    schema_roots! {
        backend: "sqlite",
        schema_policy: "managed",
        entities: [CountRecord],
    }
}

const ALTERNATE_AGGREGATE: &str = "countRecordsAlternate";

#[derive(Default)]
struct CountAuthority(AtomicBool);

#[async_trait]
impl AiCapabilityAuthorityPolicy for CountAuthority {
    async fn authorize(
        &self,
        _principal: &ResolvedPrincipal,
        _owning_index: &AiCapabilityIndex,
        entry: &AiCapabilityIndexEntry,
        _run: &AiCapabilityRunBinding,
    ) -> Result<AiCapabilityAuthorityDecision, AiError> {
        Ok(AiCapabilityAuthorityDecision {
            allowed: entry.operation_name != ALTERNATE_AGGREGATE || self.0.load(Ordering::SeqCst),
            policy_fingerprint: "current-policy-v1".to_owned(),
        })
    }
}

struct CountEgress {
    allowed: AtomicBool,
    calls: AtomicUsize,
}

#[async_trait]
impl AiEgressPolicy for CountEgress {
    async fn authorize(
        &self,
        principal: &ResolvedPrincipal,
        manifest: &AiEgressManifest,
    ) -> AiEgressDecision {
        let subject = principal.principal().subject();
        if manifest.capability == AiEgressCapability::ToolResult {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if !self.allowed.load(Ordering::SeqCst) {
                return AiEgressDecision::deny(
                    manifest,
                    AiEgressReason::PolicyDenied,
                    "egress-v1",
                    subject,
                );
            }
        }
        AiEgressDecision::allow(manifest, "egress-v1", subject)
    }
}

#[tokio::test]
async fn count_description_reaches_provider_input_only_with_egress() {
    let db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    let schema = surface::schema_builder(db).finish();
    let semantics = surface::graphql_orm_semantic_catalog();
    // Give the same entity a second valid aggregate to exercise ambiguity
    // after both of its aggregate roots are admitted.
    let aggregate = semantics
        .operations
        .iter()
        .find(|operation| {
            operation.generated_category
                == Some(graphql_orm_operation_catalog::GeneratedGraphqlOperationCategory::Aggregate)
        })
        .unwrap();
    let sdl = schema.sdl();
    let document = async_graphql_parser::parse_schema(&sdl).unwrap();
    let (query_type, aggregate_field) = document
        .definitions
        .iter()
        .find_map(|definition| {
            let TypeSystemDefinition::Type(definition) = definition else {
                return None;
            };
            let TypeKind::Object(object) = &definition.node.kind else {
                return None;
            };
            let field = object
                .fields
                .iter()
                .find(|field| field.node.name.node.as_str() == aggregate.field_name)?;
            Some((&definition.node.name.node, &field.node))
        })
        .unwrap();
    let arguments = aggregate_field
        .arguments
        .iter()
        .map(|argument| {
            let argument = &argument.node;
            let mut declaration = format!("{}: {}", argument.name.node, argument.ty.node);
            if let Some(default) = &argument.default_value {
                declaration.push_str(&format!(" = {}", default.node));
            }
            declaration
        })
        .collect::<Vec<_>>()
        .join(", ");
    let query_header = format!("type {query_type} {{");
    assert!(sdl.contains(&query_header));
    let sdl = sdl.replacen(
        &query_header,
        &format!(
            "{query_header}\n  {ALTERNATE_AGGREGATE}({arguments}): {}",
            aggregate_field.ty.node
        ),
        1,
    );
    let alternate = GraphqlSemanticOperationDescriptor::generated(
        GraphqlOperationKind::Query,
        aggregate.generated_category.unwrap(),
        aggregate.generated_entity_name.as_ref().unwrap(),
        ALTERNATE_AGGREGATE,
        "An alternate aggregate of count records",
        aggregate.arguments.clone(),
        aggregate.result_type.clone(),
        aggregate.has_authorization_policy,
    )
    .unwrap();
    let semantics = GraphqlSemanticCatalog::compose_descriptors(
        semantics.entities.iter().cloned(),
        semantics.operations.iter().cloned().chain([alternate]),
    )
    .unwrap();
    let target = GraphqlExecutionTargetId::parse("count-fixture").unwrap();
    let queries = AiGraphqlQueryCapabilityCatalog::compile(
        "countfixture",
        target.clone(),
        &sdl,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .unwrap();
    let index = Arc::new(
        AiCapabilityIndex::compile(
            target,
            queries.finished_schema_fingerprint(),
            &semantics,
            Some(&queries),
            None,
            None,
            [],
            "count-policy-v1",
            AiCapabilityIndexLimits::default(),
        )
        .unwrap(),
    );
    let index_set = AiCapabilityIndexSet::compile([Arc::clone(&index)]).unwrap();
    let mut catalog = AiToolCatalog::new();
    catalog.register_query_capability_catalog(&queries).unwrap();
    let egress = Arc::new(CountEgress {
        allowed: AtomicBool::new(true),
        calls: AtomicUsize::new(0),
    });
    let fixture = fixture_with_tools_and_egress(
        MockProvider::new(Vec::new()),
        Arc::new(AllowAccess),
        None,
        None,
        false,
        true,
        Some((catalog, egress.clone())),
    )
    .await;
    let authority = Arc::new(CountAuthority::default());
    let broker = Arc::new(
        AiCapabilityDiscoveryBroker::new(
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(BrokerCurrentIndex(index)),
            authority.clone(),
            Arc::new(SystemClock),
            Duration::seconds(30),
        )
        .unwrap(),
    );
    let binding = AiProviderCapabilitySessionBinding::new(
        AiCapabilityDeliveryMode::FixedBroker,
        index_set.fingerprint(),
        BTreeSet::new(),
        "test-provider-projection-v1",
        "coordinator-test-model",
        ModelReasoningEffort::Unspecified,
        "f".repeat(64),
    )
    .unwrap();
    let new_delivery = || {
        AiCapabilityDeliveryTurn::select(
            &ProviderCapabilities {
                custom_tools: true,
                capability_delivery_modes: BTreeSet::from([AiCapabilityDeliveryMode::FixedBroker]),
                ..Default::default()
            },
            index_set.fingerprint(),
            Vec::new(),
            true,
            binding.clone(),
            broker.clone(),
            AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default()).unwrap(),
        )
        .unwrap()
    };
    let delivery = new_delivery();
    let run = AiCapabilityRunBinding::from_lease(
        &fixture.lease,
        ProviderKind::OpenAi,
        delivery.session_binding(),
    );
    let definition = delivery
        .broker_definition(AiCapabilityBrokerOperation::Describe)
        .unwrap();
    let definitions = delivery.current_tools();
    let mut fixed_definitions = capability_broker_definitions();
    fixed_definitions.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
    assert_eq!(definitions, fixed_definitions);

    let mut lease = fixture.lease.clone();
    let mut enriched_fingerprint = None;
    let mut plain_bytes = 0;
    // The third call's limit allows signatures and suppresses only the example.
    // The fourth call leaves the aggregate shape ambiguous.
    for (turn, allow) in [true, false, true, true].into_iter().enumerate() {
        authority.0.store(turn == 3, Ordering::SeqCst);
        let discovered = delivery
            .broker()
            .dispatch_discover(
                fixture.lease.principal_reference(),
                &run,
                delivery.session(),
                &json!({"text": "count records", "maximumResults": 1}),
            )
            .await
            .unwrap();
        let candidate = &discovered["candidates"][0];
        let arguments = json!({
            "capabilityId": candidate["capabilityId"],
            "candidateReference": candidate["candidateReference"],
        });

        let maximum_output_bytes = if turn == 2 { plain_bytes } else { 16_384 };
        egress.allowed.store(allow, Ordering::SeqCst);
        let name = format!("count-describe-{turn}");
        let result = commit_broker_provider_budget(
            &fixture,
            broker_provider_result(&lease, None, &name, &name, &definition, arguments),
        )
        .await;
        let tool_service = OrmAiApplicationToolCallService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            fixture.audit.clone(),
            Arc::new(SystemClock),
            AiApplicationToolCallLimits::new(
                8_192,
                maximum_output_bytes,
                8,
                4,
                Duration::seconds(30),
                Duration::seconds(10),
            )
            .unwrap(),
        );
        let context = AiApplicationToolCallContext::new(
            turn as u32,
            0,
            fixture.scope.clone(),
            "count-broker-test",
            &name,
        )
        .unwrap();
        let persisted = tool_service
            .execute_capability_broker_call(
                &lease,
                &result,
                context,
                automatic_mutation_route(),
                &delivery,
            )
            .await
            .unwrap();
        let row = AiToolCallRecord::find_by_id(&fixture.database, &persisted.id().0)
            .await
            .unwrap()
            .unwrap();
        lease = persisted.lease().clone();

        if !allow {
            assert_eq!(persisted.state(), AiApplicationToolCallState::EgressDenied);
            assert!(persisted.model_input().is_none());
            assert_eq!(row.disclosure_schema_fingerprint, enriched_fingerprint);
            continue;
        }
        assert_eq!(persisted.state(), AiApplicationToolCallState::Completed);
        let output = broker_output(&persisted);
        if turn == 3 {
            let operations = output["operations"].as_array().unwrap();
            let aggregates = operations
                .iter()
                .filter(|operation| operation["shape"] == "aggregate")
                .collect::<Vec<_>>();
            assert_eq!(aggregates.len(), 2);
            assert!(aggregates.iter().all(|operation| {
                operation["signature"].is_string() && operation.get("ungroupedCount").is_none()
            }));
            assert_ne!(row.disclosure_schema_fingerprint, enriched_fingerprint);
            continue;
        }
        let position = output["operations"]
            .as_array()
            .unwrap()
            .iter()
            .position(|operation| operation["shape"] == "aggregate")
            .unwrap();
        let aggregate = &output["operations"][position];
        assert!(aggregate["signature"].is_string());
        if turn == 2 {
            assert!(aggregate.get("ungroupedCount").is_none());
            assert_ne!(row.disclosure_schema_fingerprint, enriched_fingerprint);
            continue;
        }

        assert!(aggregate["ungroupedCount"].is_object());
        enriched_fingerprint = row.disclosure_schema_fingerprint;
        assert!(enriched_fingerprint.is_some());
        let mut plain = output.clone();
        plain["operations"][position]
            .as_object_mut()
            .unwrap()
            .remove("ungroupedCount");
        plain_bytes = serde_json::to_vec(&plain).unwrap().len();
        let manifest = persisted.egress_manifest().unwrap();
        assert_eq!(
            manifest.estimated_bytes as usize,
            serde_json::to_vec(output).unwrap().len() + name.len() + definition.tool_id.len()
        );

        #[cfg(feature = "provider-openai-core")]
        {
            let mut request = result.request_snapshot.clone();
            request.input = vec![persisted.model_input().unwrap().clone()];
            request.continuation = Some(ModelContinuation::ProviderResponse {
                response_id: name.clone(),
            });
            request.tools = definitions.clone();
            let wire = crate::providers::OpenAiProvider::serialize_fixture_request(&request);
            assert_eq!(wire["input"][0]["type"], "function_call_output");
            assert_eq!(wire["input"][0]["call_id"], name);
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(
                    wire["input"][0]["output"].as_str().unwrap()
                )
                .unwrap(),
                *output
            );
            let tools = wire["tools"].as_array().unwrap();
            assert_eq!(tools.len(), definitions.len());
            assert!(
                tools
                    .iter()
                    .all(|tool| !tool.to_string().contains("ungroupedCount"))
            );
        }
    }
    authority.0.store(false, Ordering::SeqCst);
    let recovery_delivery = new_delivery();
    let discover_args = json!({"text": "count records", "maximumResults": 1});
    let discovered = delivery
        .broker()
        .dispatch_discover(
            lease.principal_reference(),
            &run,
            recovery_delivery.session(),
            &discover_args,
        )
        .await
        .unwrap();
    let candidate = &discovered["candidates"][0];
    let describe_args = |candidate: &serde_json::Value| {
        json!({
            "capabilityId": candidate["capabilityId"],
            "candidateReference": candidate["candidateReference"],
        })
    };
    let scratch = AiCapabilityBrokerSession::new(delivery.session().limits()).unwrap();
    let scratch_discovered = delivery
        .broker()
        .dispatch_discover(lease.principal_reference(), &run, &scratch, &discover_args)
        .await
        .unwrap();
    let base = delivery
        .broker()
        .dispatch_describe(
            lease.principal_reference(),
            &run,
            &scratch,
            &describe_args(&scratch_discovered["candidates"][0]),
        )
        .await
        .unwrap();
    let mut unsigned = base.into_model_result();
    unsigned["signaturesAvailable"] = json!(false);
    let cap = serde_json::to_vec(&unsigned).unwrap().len();
    assert!(cap < plain_bytes);
    assert!(cap < recovery_delivery.session().limits().maximum_describe_bytes as usize);

    let service = |arguments, output| {
        OrmAiApplicationToolCallService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            fixture.audit.clone(),
            Arc::new(SystemClock),
            AiApplicationToolCallLimits::new(
                arguments,
                output,
                16,
                4,
                Duration::seconds(30),
                Duration::seconds(10),
            )
            .unwrap(),
        )
    };
    let recovery_service = service(8192, cap);
    let fixture = &fixture;
    let recovery_delivery = &recovery_delivery;
    let recovery_service = &recovery_service;
    let call = |lease: AiRunLease, turn, operation, arguments| async move {
        let definition = recovery_delivery.broker_definition(operation).unwrap();
        let name = format!("count-broker-{turn}");
        let result = commit_broker_provider_budget(
            fixture,
            broker_provider_result(&lease, None, &name, &name, &definition, arguments),
        )
        .await;
        let context = AiApplicationToolCallContext::new(
            turn,
            0,
            fixture.scope.clone(),
            "count-broker-test",
            &name,
        )
        .unwrap();
        let persisted = recovery_service
            .execute_capability_broker_call(
                &lease,
                &result,
                context,
                automatic_mutation_route(),
                recovery_delivery,
            )
            .await
            .unwrap();
        let reply = serde_json::to_vec(broker_output(&persisted)).unwrap();
        assert!(reply.len() <= cap);
        assert_eq!(
            persisted.egress_manifest().unwrap().estimated_bytes as usize,
            reply.len() + name.len() + definition.tool_id.len(),
        );
        persisted
    };
    let failed = call(
        lease,
        4,
        AiCapabilityBrokerOperation::Describe,
        describe_args(candidate),
    )
    .await;
    assert_eq!(failed.state(), AiApplicationToolCallState::ExecutionFailed);
    assert_eq!(recovery_delivery.session().loaded_binding_count(), 0);
    assert_eq!(
        recovery_delivery.session().amplification().describe_calls,
        0
    );
    let correction = broker_output(&failed);
    assert!(correction.get("loadedReference").is_none());
    let text = correction["correction"].as_str().unwrap();
    assert!(text.contains("limit 1"));
    assert!(text.contains("capabilityId and candidateReference"));
    let browsed = call(failed.lease().clone(), 5, AiCapabilityBrokerOperation::Browse, json!({
        "level": "operations", "namespace": candidate["namespace"], "entity": candidate["entity"],
        "limit": 1,
    })).await;
    let operation = &broker_output(&browsed)["operations"][0];
    let exact = call(
        browsed.lease().clone(),
        6,
        AiCapabilityBrokerOperation::Describe,
        describe_args(operation),
    )
    .await;
    assert_eq!(exact.state(), AiApplicationToolCallState::Completed);
    let exact_output = broker_output(&exact);
    assert_eq!(exact_output["capabilityId"], operation["capabilityId"]);
    assert_eq!(exact_output["operations"].as_array().unwrap().len(), 1);
    assert_eq!(
        exact_output["operations"][0]["operation"],
        operation["operation"]
    );
    assert!(exact_output["operations"][0]["signature"].is_string());
    assert_eq!(recovery_delivery.session().loaded_binding_count(), 1);
    eprintln!(
        "durable provider recovery at {cap} bytes: unsigned entity would fit, entity with signatures {plain_bytes} bytes; correction {}, browse {}, exact describe {}",
        serde_json::to_vec(correction).unwrap().len(),
        serde_json::to_vec(broker_output(&browsed)).unwrap().len(),
        serde_json::to_vec(exact_output).unwrap().len(),
    );

    let tiny_delivery = new_delivery();
    let discover = tiny_delivery
        .broker_definition(AiCapabilityBrokerOperation::Discover)
        .unwrap();
    let invalid = AiApplicationToolFailureCode::InvalidArguments;
    let envelope = AiApplicationToolFailureEnvelope::new(invalid).to_json();
    let envelope_len = serde_json::to_vec(&envelope).unwrap().len();
    let mut lease = exact.lease().clone();
    // Drive the coordinator's executor and safe-failure methods with a real
    // normalized provider call, then check the continuation boundary.
    for (turn, (argument_cap, output_cap, allow_egress)) in [
        (1, 1, true),
        (1, envelope_len, true),
        (1, envelope_len, false),
        (8192, 1, true),
    ]
    .into_iter()
    .enumerate()
    {
        egress.allowed.store(allow_egress, Ordering::SeqCst);
        let egress_before = egress.calls.load(Ordering::SeqCst);
        let tools = service(argument_cap, output_cap);
        let name = format!("count-failure-{turn}");
        let result = commit_broker_provider_budget(
            fixture,
            broker_provider_result(&lease, None, &name, &name, &discover, discover_args.clone()),
        )
        .await;
        let mut guard = AiAgentLoopGuard::new(&lease, AiAgentLoopLimits::new(8, 8).unwrap());
        guard.observe_provider_turn(&result).unwrap();
        let context = AiApplicationToolCallContext::new(
            turn as u32 + 7,
            0,
            fixture.scope.clone(),
            "count-broker-test",
            &name,
        )
        .unwrap();
        let dispatch = tools
            .execute_capability_broker(
                &lease,
                &result,
                context.clone(),
                automatic_mutation_route(),
                &tiny_delivery,
            )
            .await;
        let persisted = if argument_cap == 1 {
            let code =
                crate::classify_safe_application_tool_error(&dispatch.err().unwrap()).unwrap();
            assert_eq!(code, invalid);
            tools
                .persist_safe_failure(&lease, &result, context, automatic_mutation_route(), code)
                .await
                .unwrap()
        } else {
            dispatch.unwrap()
        };
        assert_eq!(egress.calls.load(Ordering::SeqCst), egress_before + 1);
        assert_eq!(tiny_delivery.session().loaded_binding_count(), 0);
        assert_eq!(tiny_delivery.session().amplification().discover_calls, 0);
        assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 0);
        if output_cap == 1 {
            assert_eq!(
                persisted.state(),
                AiApplicationToolCallState::ExecutionFailed
            );
            assert!(persisted.model_input().is_none());
            assert!(persisted.egress_manifest().is_none());
            let row = AiToolCallRecord::find_by_id(&fixture.database, &persisted.id().0)
                .await
                .unwrap()
                .unwrap();
            assert!(row.result_egress_decision_id.is_none());
            assert!(row.result_egress_manifest_hash.is_none());
            assert!(guard.observe_tool_result(&persisted).is_err());
        } else if allow_egress {
            assert_eq!(broker_output(&persisted), &envelope);
            assert_eq!(
                serde_json::to_vec(broker_output(&persisted)).unwrap().len(),
                output_cap
            );
            guard.observe_tool_result(&persisted).unwrap();
            assert!(guard.continuation().is_ok());
            #[cfg(feature = "provider-openai-core")]
            {
                let mut request = result.request_snapshot.clone();
                request.input = vec![persisted.model_input().unwrap().clone()];
                request.continuation =
                    Some(ModelContinuation::ProviderResponse { response_id: name });
                let wire = crate::providers::OpenAiProvider::serialize_fixture_request(&request);
                assert_eq!(wire["input"][0]["type"], "function_call_output");
                assert_eq!(
                    wire["input"][0]["output"].as_str().unwrap().as_bytes(),
                    serde_json::to_vec(&envelope).unwrap(),
                );
            }
        } else {
            assert_eq!(persisted.state(), AiApplicationToolCallState::EgressDenied);
            assert!(persisted.model_input().is_none());
            assert!(guard.observe_tool_result(&persisted).is_err());
        }
        lease = persisted.lease().clone();
    }
    eprintln!(
        "durable metadata failure boundary: zero provider bytes at cap 1; {envelope_len} bytes at the exact envelope cap with egress approval"
    );
    assert_eq!(delivery.current_tools(), definitions);
    assert_eq!(fixture.mock.request_count(), 0);
}
