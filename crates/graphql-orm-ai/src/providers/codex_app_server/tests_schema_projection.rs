//! Dynamic tool schema projection tests.

use std::collections::BTreeSet;

use graphql_orm::graphql::orm::{
    AiMutationExecutionPolicy, GraphqlEntitySemanticMetadata, GraphqlOperationCatalog,
    GraphqlOperationKind, GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog,
    GraphqlSemanticClassification, GraphqlSemanticExport, GraphqlSemanticOperationDescriptor,
    GraphqlSemanticResultDisclosure, GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
    GraphqlSubscriptionConditionField, GraphqlSubscriptionConditionOperator,
    GraphqlSubscriptionObservationDescriptor, GraphqlSubscriptionReplayMode,
};
use serde_json::{Value, json};

use super::schema_projection::{project_codex_dynamic_tools, project_codex_schema_node};
use super::tests::{
    dynamic_tool, exportable_scalar_field, generated_relational_query_surface,
    initialized_protocol_actor, lifecycle_notification, model_request, named_semantic_type,
    start_bound_dynamic_thread, start_bound_dynamic_turn, thread_started_notification,
    turn_completed_notification,
};
use super::{
    AiCodexAppServerBootstrapInstructions, AiCodexAppServerInbound, AiCodexAppServerTurnInput,
};
use crate::{
    AiGraphqlMutationCapabilityCatalog, AiGraphqlQueryCapabilityCatalog,
    AiGraphqlQueryCapabilityLimits, AiGraphqlSubscriptionCapabilityCatalog,
    AiGraphqlSubscriptionCapabilityLimits, AiToolCatalog, AiToolId, GraphqlExecutionTargetId,
    ModelContinuationMode, ModelReasoningEffort, ModelRequest, ModelToolDefinition,
    ProviderDynamicToolResult, ProviderError,
};

#[test]
fn canonical_generated_schema_projects_closed_bounds_for_codex() {
    let tool = dynamic_tool();
    assert_eq!(
        tool.parameters.pointer("/$schema").and_then(Value::as_str),
        Some("https://json-schema.org/draft/2020-12/schema")
    );
    assert_eq!(
        tool.parameters
            .pointer("/properties/Limit/minimum")
            .and_then(Value::as_i64),
        Some(1)
    );
    assert_eq!(
        tool.parameters
            .pointer("/properties/Limit/maximum")
            .and_then(Value::as_i64),
        Some(25)
    );
    let projected = project_codex_dynamic_tools(std::slice::from_ref(&tool))
        .expect("canonical generated schema should project");
    let schema = &projected.protocol_values[0]["inputSchema"];
    assert!(schema.get("$schema").is_none());
    assert!(schema.pointer("/properties/Limit/minimum").is_none());
    assert!(schema.pointer("/properties/Limit/maximum").is_none());
    let description = schema
        .pointer("/properties/Limit/description")
        .and_then(Value::as_str)
        .expect("Codex projection should preserve constraints semantically");
    assert!(description.contains("minimum 1"));
    assert!(description.contains("maximum 25"));

    let mut reordered = tool.clone();
    reordered.parameters = json!({
        "additionalProperties": false,
        "required": ["Limit"],
        "properties": {
            "Limit": {
                "maximum": 25,
                "minimum": 1,
                "description": "Maximum records to consider",
                "type": "integer"
            }
        },
        "type": "object",
        "$schema": "https://json-schema.org/draft/2020-12/schema"
    });
    let reordered_projection = project_codex_dynamic_tools(&[reordered])
        .expect("object-key ordering must not alter projection");
    assert_eq!(projected.fingerprints, reordered_projection.fingerprints);

    let mut substituted = tool;
    substituted.fingerprint = "f".repeat(64);
    let substituted_projection = project_codex_dynamic_tools(&[substituted])
        .expect("syntactically valid substituted descriptor should project distinctly");
    assert_ne!(projected.fingerprints, substituted_projection.fingerprints);
}

#[test]
fn fixed_broker_definitions_project_their_nullable_scalar_unions_for_codex() {
    let definitions = crate::capability_broker_definitions();
    assert_eq!(definitions.len(), 5);
    let projected = project_codex_dynamic_tools(&definitions)
        .expect("every crate-authored fixed broker schema should project");
    assert_eq!(projected.protocol_values.len(), 5);
    let describe_type = projected
        .protocol_values
        .iter()
        .find(|tool| tool.get("name") == Some(&json!("graphql_capabilities_describe_type")))
        .expect("describe_type projection should exist");
    assert_eq!(
        describe_type.pointer("/inputSchema/required"),
        Some(&json!(["loadedReference", "type"]))
    );

    let discover = projected
        .protocol_values
        .iter()
        .find(|tool| tool.get("name") == Some(&json!("graphql_capabilities_discover")))
        .expect("discover projection should exist");
    assert_eq!(
        discover.pointer("/inputSchema/properties/namespace/type"),
        Some(&json!(["string", "null"]))
    );
    assert_eq!(
        discover.pointer("/inputSchema/properties/kind/enum"),
        Some(&json!([
            "generated_query",
            "generated_entity",
            "reviewed_static",
            "generated_mutation",
            "generated_subscription",
            null
        ]))
    );

    let execute = projected
        .protocol_values
        .iter()
        .find(|tool| tool.get("name") == Some(&json!("graphql_capabilities_execute")))
        .expect("execute projection should exist");
    assert_eq!(
        execute.pointer("/inputSchema/properties/arguments/items/properties/value/type"),
        Some(&json!(["string", "integer", "number", "boolean", "null"]))
    );
    assert_eq!(
        execute.pointer("/inputSchema/properties/maximumItems/type"),
        Some(&json!(["integer", "null"]))
    );
    assert_eq!(
        execute.pointer("/inputSchema/required"),
        Some(&json!(["loadedReference"]))
    );
    let execute_schema =
        jsonschema::validator_for(&execute["inputSchema"]).expect("projected execute schema");
    assert!(execute_schema.is_valid(&json!({
        "loadedReference": "b".repeat(64),
        "selections": ["records.id"]
    })));
    // A continued page sends only its loaded reference and handle.
    assert!(execute_schema.is_valid(&json!({
        "loadedReference": "b".repeat(64),
        "continuation": "c".repeat(64)
    })));
    assert_eq!(
        execute.pointer("/inputSchema/properties/continuation/type"),
        Some(&json!(["string", "null"]))
    );

    let browse = projected
        .protocol_values
        .iter()
        .find(|tool| tool.get("name") == Some(&json!("graphql_capabilities_browse")))
        .expect("browse projection should exist");
    assert_eq!(
        browse.pointer("/inputSchema/required"),
        Some(&json!(["level"]))
    );
    assert_eq!(
        browse.pointer("/inputSchema/properties/level/enum"),
        Some(&json!(["namespaces", "capabilities", "operations"]))
    );
    assert!(
        execute
            .pointer("/inputSchema/properties/maximumItems/description")
            .and_then(Value::as_str)
            .is_some_and(|description| {
                description.contains("minimum 1") && description.contains("maximum 10000")
            })
    );
    for tool in &projected.protocol_values {
        jsonschema::validator_for(&tool["inputSchema"])
            .expect("projected fixed broker schema should remain valid JSON Schema");
    }
}

#[test]
fn codex_nullable_scalar_union_projection_rejects_widened_or_malformed_shapes() {
    for malformed in [
        json!({"type": ["null"]}),
        json!({"type": ["string", "integer"]}),
        json!({"type": ["string", "string", "null"]}),
        json!({"type": ["object", "null"]}),
        json!({
            "type": ["string", "null"],
            "properties": {},
            "additionalProperties": false
        }),
        json!({"type": ["boolean", "null"], "minimum": 1}),
        json!({"type": ["integer", "null"], "enum": ["not-an-integer", null]}),
        json!({"type": ["string", "null"], "enum": [false, null]}),
    ] {
        assert!(matches!(
            project_codex_schema_node(&malformed, 0),
            Err(ProviderError::Rejected)
        ));
    }
}

#[test]
fn finite_relational_query_plan_projects_without_generic_schema_passthrough() {
    let tool = ModelToolDefinition {
        tool_id: "inventory.query.records.auto".to_owned(),
        provider_name: "inventory_records".to_owned(),
        fingerprint: "a".repeat(64),
        description: "Read reviewed inventory records.".to_owned(),
        parameters: json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "arguments": {
                    "type": "object",
                    "properties": {
                        "query": {
                            "anyOf": [
                                { "type": "string", "maxLength": 80 },
                                { "type": "null" }
                            ]
                        }
                    },
                    "required": [],
                    "additionalProperties": false
                },
                "fields": {
                    "type": "array",
                    "items": { "type": "string", "enum": ["id", "name"] },
                    "uniqueItems": true,
                    "maxItems": 2
                },
                "relationships": {
                    "type": "object",
                    "properties": {
                        "children": {
                            "type": "object",
                            "properties": {
                                "fields": {
                                    "type": "array",
                                    "items": { "type": "string", "enum": ["id"] },
                                    "maxItems": 1,
                                    "uniqueItems": true
                                },
                                "maximumItems": {
                                    "type": "integer",
                                    "minimum": 1,
                                    "maximum": 25
                                }
                            },
                            "required": ["fields", "maximumItems"],
                            "additionalProperties": false
                        }
                    },
                    "required": [],
                    "additionalProperties": false
                }
            },
            "required": ["arguments", "fields", "relationships"],
            "additionalProperties": false
        }),
        strict: true,
        defer_loading: false,
    };
    let projected = project_codex_dynamic_tools(&[tool])
        .expect("finite nested capability schema should project");
    let schema = &projected.protocol_values[0]["inputSchema"];
    assert_eq!(
        schema
            .pointer("/properties/relationships/properties/children/type")
            .and_then(Value::as_str),
        Some("object")
    );
    assert_eq!(
        schema
            .pointer("/properties/fields/items/enum/1")
            .and_then(Value::as_str),
        Some("name")
    );
    assert!(
        schema
            .pointer(
                "/properties/relationships/properties/children/properties/maximumItems/description"
            )
            .and_then(Value::as_str)
            .is_some_and(|description| description.contains("maximum 25"))
    );
    assert!(!schema.to_string().contains("anyOf"));
}

fn generated_scalar_query_definition() -> ModelToolDefinition {
    const SDL: &str = r#"
            schema { query: Query }
            type Query { Health: String! }
        "#;
    let operation = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "Health",
        "Read bounded public health status.",
        Vec::new(),
        named_semantic_type("String", false),
        true,
    )
    .expect("scalar query semantics should validate")
    .with_result_disclosure(GraphqlSemanticResultDisclosure::new(
        GraphqlSemanticClassification::Public,
        GraphqlSemanticExport::Exportable,
    ))
    .expect("scalar result disclosure should validate");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [operation],
    )
    .expect("scalar semantic catalogue should validate");
    let compiled = AiGraphqlQueryCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql")
            .expect("scalar target should validate"),
        SDL,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("scalar query capabilities should compile");
    let mut catalog = AiToolCatalog::new();
    catalog
        .register_query_capability_catalog(&compiled)
        .expect("scalar query catalogue should register");
    catalog
        .query_capability_model_definition(
            compiled
                .capabilities()
                .next()
                .expect("scalar query capability should exist")
                .id(),
            "health_status",
        )
        .expect("scalar query definition should project")
}

fn generated_automatic_mutation_definition() -> ModelToolDefinition {
    const SDL: &str = r#"
            schema { query: Query, mutation: Mutation }
            type Query { Health: String! }
            type Mutation { CreateParent(input: ParentMutationInput!): Parent! }
            type Parent { id: String!, name: String! }
            input ParentMutationInput { name: String! }
        "#;
    let parent = GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "Parent".to_owned(),
        description: "A reviewed parent record.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![
            exportable_scalar_field("id", GraphqlSemanticClassification::Internal),
            exportable_scalar_field("name", GraphqlSemanticClassification::Confidential),
        ]
        .into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    };
    let mutation = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Mutation,
        "CreateParent",
        "Create one reviewed parent record.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "input".to_owned(),
            description: "Reviewed parent mutation input.".to_owned(),
            type_ref: GraphqlSemanticTypeRef::named(
                "ParentMutationInput",
                GraphqlSemanticTypeKind::Object,
                false,
            ),
        }],
        GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("mutation semantics should validate")
    .with_ai_mutation_execution(AiMutationExecutionPolicy::Automatic)
    .expect("automatic mutation classification should validate");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [parent],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [mutation],
    )
    .expect("mutation semantic catalogue should validate");
    let compiled = AiGraphqlMutationCapabilityCatalog::compile_with_options(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql")
            .expect("mutation target should validate"),
        SDL,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
        crate::AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
            crate::AiCustomInputDisclosure::new()
                .with_exportable_field("ParentMutationInput", "name")
                .expect("handwritten input field should be declared"),
        ),
    )
    .expect("automatic mutation capabilities should compile");
    let mut catalog = AiToolCatalog::new();
    catalog
        .register_mutation_capability_catalog(&compiled)
        .expect("mutation catalogue should register");
    catalog
        .mutation_capability_model_definition(
            compiled
                .capabilities()
                .next()
                .expect("automatic mutation should exist")
                .id(),
            "create_parent",
        )
        .expect("mutation definition should project")
}

fn generated_subscription_definition() -> ModelToolDefinition {
    const SDL: &str = r#"
            schema { query: Query, subscription: Subscription }
            type Query { Health: Boolean! }
            type Subscription { ParentChanged: Parent! }
            type Parent { id: String!, name: String! }
        "#;
    let parent = GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "Parent".to_owned(),
        description: "A reviewed parent event.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![
            exportable_scalar_field("id", GraphqlSemanticClassification::Internal),
            exportable_scalar_field("name", GraphqlSemanticClassification::Confidential),
        ]
        .into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    };
    let subscription = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Subscription,
        "ParentChanged",
        "Observe reviewed parent changes.",
        Vec::new(),
        GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("subscription semantics should validate")
    .with_subscription_observation(GraphqlSubscriptionObservationDescriptor {
        replay_mode: GraphqlSubscriptionReplayMode::ReplayThenLive,
        maximum_duration_seconds: Some(120),
        maximum_events: Some(20),
        condition_fields: vec![GraphqlSubscriptionConditionField {
            field_name: "id".to_owned(),
            operators: vec![GraphqlSubscriptionConditionOperator::Equal],
        }],
    })
    .expect("replayable subscription should validate");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [parent],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [subscription],
    )
    .expect("subscription semantic catalogue should validate");
    let compiled = AiGraphqlSubscriptionCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql")
            .expect("subscription target should validate"),
        SDL,
        &semantics,
        AiGraphqlSubscriptionCapabilityLimits::default(),
    )
    .expect("subscription capabilities should compile");
    let mut catalog = AiToolCatalog::new();
    catalog
        .register_subscription_capability_catalog(&compiled)
        .expect("subscription catalogue should register");
    catalog
        .subscription_capability_model_definition(
            compiled
                .capabilities()
                .next()
                .expect("subscription capability should exist")
                .id(),
            "parent_changed",
        )
        .expect("subscription definition should project")
}

fn closed_object_schema(required: Option<Value>) -> Value {
    let mut schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "optional": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        "additionalProperties": false
    });
    if let Some(required) = required {
        schema
            .as_object_mut()
            .expect("fixture schema should be an object")
            .insert("required".to_owned(), required);
    }
    schema
}

fn assert_projected_objects_are_closed(schema: &Value) {
    match schema {
        Value::Object(object) => {
            if object.get("type").and_then(Value::as_str) == Some("object") {
                assert_eq!(
                    object.get("additionalProperties"),
                    Some(&Value::Bool(false))
                );
                let required = object
                    .get("required")
                    .and_then(Value::as_array)
                    .expect("projected objects must emit a required array");
                let properties = object
                    .get("properties")
                    .and_then(Value::as_object)
                    .expect("projected objects must emit properties");
                let mut names = BTreeSet::new();
                for value in required {
                    let name = value.as_str().expect("required names must be strings");
                    assert!(properties.contains_key(name));
                    assert!(names.insert(name));
                }
            }
            for value in object.values() {
                assert_projected_objects_are_closed(value);
            }
        }
        Value::Array(values) => {
            for value in values {
                assert_projected_objects_are_closed(value);
            }
        }
        _ => {}
    }
}

#[test]
fn compact_generated_query_projects_closed_maps_and_exact_selection_paths() {
    let (_compiled, catalog, definition, plan) = generated_relational_query_surface();
    assert_eq!(
        definition
            .parameters
            .pointer("/properties/relationshipArguments/additionalProperties"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        definition
            .parameters
            .pointer("/properties/relationshipMaximumItems/additionalProperties"),
        Some(&Value::Bool(false))
    );
    assert!(
        definition
            .parameters
            .pointer("/properties/selections/items/enum")
            .and_then(Value::as_array)
            .is_some_and(|values| values.contains(&json!("children.id")))
    );
    assert!(
        definition
            .parameters
            .pointer("/properties/selections/items/oneOf")
            .is_none()
    );

    let projected = project_codex_dynamic_tools(std::slice::from_ref(&definition))
        .expect("canonical generated query schema should project");
    let schema = &projected.protocol_values[0]["inputSchema"];
    assert_eq!(
        schema.pointer("/properties/relationshipArguments/required"),
        Some(&json!([]))
    );
    assert_eq!(
        schema.pointer("/properties/relationshipArguments/additionalProperties"),
        Some(&Value::Bool(false))
    );
    assert!(
        schema
            .pointer("/properties/selections/items/enum")
            .and_then(Value::as_array)
            .is_some_and(|values| values.contains(&json!("children.id")))
    );
    assert_projected_objects_are_closed(schema);

    let scalar = generated_scalar_query_definition();
    assert!(
        scalar
            .parameters
            .pointer("/properties/selections")
            .is_none()
    );
    assert!(
        scalar
            .parameters
            .pointer("/properties/relationshipArguments")
            .is_none()
    );
    let scalar_projected = project_codex_dynamic_tools(std::slice::from_ref(&scalar))
        .expect("scalar generated query empty objects should project");
    assert!(
        scalar_projected.protocol_values[0]
            .pointer("/inputSchema/properties/selections")
            .is_none()
    );
    assert_projected_objects_are_closed(&scalar_projected.protocol_values[0]["inputSchema"]);

    let compiled = catalog
        .compile_query_capability(
            &AiToolId::parse(&definition.tool_id).expect("capability ID should parse"),
            &definition.fingerprint,
            plan,
        )
        .expect("nested generated relationship plan should compile");
    assert!(compiled.descriptor().document.contains("children"));
}

#[test]
fn generated_and_mixed_definition_sets_start_persistent_empty_threads() {
    let (_, _, generated, _) = generated_relational_query_surface();
    let static_tool = dynamic_tool();
    let mut generated_only = initialized_protocol_actor();
    let _ = start_bound_dynamic_thread(&mut generated_only, std::slice::from_ref(&generated));

    let mut mixed = initialized_protocol_actor();
    let mixed_tools = [static_tool, generated];
    let create = String::from_utf8(
        mixed
            .start_persistent_empty_thread(
                "model-1",
                ModelReasoningEffort::Unspecified,
                &AiCodexAppServerBootstrapInstructions::disabled(),
                &mixed_tools,
            )
            .expect("mixed static and generated definitions should start"),
    )
    .expect("create frame should be UTF-8");
    assert!(create.contains("\"dynamicTools\""));
    assert!(create.contains("inventory_count"));
    assert!(create.contains("read_parent"));
}

#[test]
fn generated_nested_plan_follows_catalog_definition_dynamic_call_and_compile_path() {
    let (_compiled, catalog, definition, plan) = generated_relational_query_surface();
    let mut actor = initialized_protocol_actor();
    let thread_id = start_bound_dynamic_thread(&mut actor, std::slice::from_ref(&definition));
    let input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
        ModelRequest {
            instructions: Vec::new(),
            continuation_mode: ModelContinuationMode::ProviderRetained,
            tools: vec![definition.clone()],
            ..model_request()
        },
        &AiCodexAppServerBootstrapInstructions::disabled(),
    )
    .expect("generated query retained input should validate");
    start_bound_dynamic_turn(&mut actor, &thread_id, &input, "turn-generated-1", 3);

    let started = lifecycle_notification(
        "item/started",
        json!({
            "item": {
                "arguments": plan,
                "id": "call-generated-1",
                "namespace": null,
                "status": "inProgress",
                "tool": "read_parent",
                "type": "dynamicToolCall"
            },
            "startedAtMs": 1,
            "threadId": thread_id,
            "turnId": "turn-generated-1"
        }),
    );
    assert!(matches!(
        actor.accept(&started),
        Ok(AiCodexAppServerInbound::DynamicToolLifecycle {
            completed: false,
            ..
        })
    ));

    let request = serde_json::to_vec(&json!({
        "id": 0,
        "method": "item/tool/call",
        "params": {
            "arguments": plan,
            "callId": "call-generated-1",
            "namespace": null,
            "threadId": thread_id,
            "tool": "read_parent",
            "turnId": "turn-generated-1"
        }
    }))
    .expect("generated query call should encode");
    let (request_id, call) = match actor
        .accept(&request)
        .expect("canonical generated nested plan should be admitted")
    {
        AiCodexAppServerInbound::DynamicToolCall {
            request_id, call, ..
        } => (request_id, call),
        other => panic!("unexpected inbound: {other:?}"),
    };
    assert_eq!(call.tool_id(), definition.tool_id);
    assert_eq!(call.tool_fingerprint(), definition.fingerprint);
    let compiled = catalog
        .compile_query_capability(
            &AiToolId::parse(call.tool_id()).expect("admitted capability ID should parse"),
            call.tool_fingerprint(),
            call.arguments().clone(),
        )
        .expect("admitted generated plan should compile");
    assert!(
        compiled
            .descriptor()
            .document
            .contains("children(page: $v1) { edges { node { id label } } }")
    );
    let result = ProviderDynamicToolResult::new(&call, json!({"ok": true}))
        .expect("compiled generated result should validate");
    actor
        .dynamic_tool_response(request_id, &result)
        .expect("exact generated responder path should encode");
}

#[test]
fn generated_query_retained_create_and_resume_keep_the_frozen_definition_set() {
    let (_, _, definition, _) = generated_relational_query_surface();
    let input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
        ModelRequest {
            instructions: Vec::new(),
            continuation_mode: ModelContinuationMode::ProviderRetained,
            tools: vec![definition.clone()],
            ..model_request()
        },
        &AiCodexAppServerBootstrapInstructions::disabled(),
    )
    .expect("frozen generated input should validate");
    let mut actor = initialized_protocol_actor();
    let thread_id = start_bound_dynamic_thread(&mut actor, input.tools());
    start_bound_dynamic_turn(&mut actor, &thread_id, &input, "turn-generated-1", 3);
    actor
        .accept(&turn_completed_notification(&thread_id, "turn-generated-1"))
        .expect("first generated turn should complete");

    let cursor = crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", &thread_id)
        .expect("generated cursor should validate");
    actor
        .resume_thread(&cursor, &input)
        .expect("unchanged frozen generated definitions should resume");
    actor
        .accept(br#"{"id":4,"result":{"thread":{"id":"thread-generated-1"}}}"#)
        .expect("resume response should bind");
    actor
        .accept(&thread_started_notification(&thread_id))
        .expect("resume notification should bind");
    start_bound_dynamic_turn(&mut actor, &thread_id, &input, "turn-generated-2", 5);

    let mut changed = definition;
    changed.description = "Changed after binding.".to_owned();
    let changed_input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
        ModelRequest {
            instructions: Vec::new(),
            continuation_mode: ModelContinuationMode::ProviderRetained,
            tools: vec![changed],
            ..model_request()
        },
        &AiCodexAppServerBootstrapInstructions::disabled(),
    )
    .expect("changed generated definition remains structurally valid");
    actor
        .accept(&turn_completed_notification(&thread_id, "turn-generated-2"))
        .expect("second generated turn should complete");
    assert!(matches!(
        actor.resume_thread(&cursor, &changed_input),
        Err(ProviderError::Rejected)
    ));
    actor
        .resume_thread(&cursor, &input)
        .expect("exact frozen generated definitions should remain resumable");
}

#[test]
fn codex_projection_rejects_malformed_required_and_unrepresentable_generated_shapes() {
    let (_compiled, catalog, definition, plan) = generated_relational_query_surface();
    let catalog_id = AiToolId::parse(&definition.tool_id).expect("capability ID should parse");
    assert!(matches!(
        catalog.compile_query_capability(&catalog_id, "stale-fingerprint", plan.clone()),
        Err(crate::AiError::Forbidden)
    ));

    let mutation = generated_automatic_mutation_definition();
    let mutation_id = AiToolId::parse(&mutation.tool_id).expect("mutation ID should parse");
    assert!(matches!(
        catalog.query_capability_model_definition(&mutation_id, "create_parent"),
        Err(crate::AiError::Forbidden)
    ));
    assert!(matches!(
        catalog.compile_query_capability(&mutation_id, &mutation.fingerprint, plan),
        Err(crate::AiError::Forbidden)
    ));

    let subscription = generated_subscription_definition();
    assert!(
        serde_json::to_string(&subscription.parameters)
            .expect("subscription schema should encode")
            .contains("oneOf")
    );
    assert!(matches!(
        project_codex_dynamic_tools(std::slice::from_ref(&subscription)),
        Err(ProviderError::Rejected)
    ));

    for required in [
        json!("fields"),
        json!({"fields": true}),
        json!([1]),
        json!(["fields", "fields"]),
        json!(["unknown"]),
    ] {
        let mut malformed = definition.clone();
        malformed.parameters = closed_object_schema(Some(required));
        malformed
            .parameters
            .as_object_mut()
            .expect("schema")
            .insert(
                "properties".to_owned(),
                json!({
                    "fields": {
                        "type": "object",
                        "properties": {},
                        "additionalProperties": false
                    }
                }),
            );
        assert!(
            matches!(
                project_codex_dynamic_tools(std::slice::from_ref(&malformed)),
                Err(ProviderError::Rejected)
            ),
            "malformed required must remain rejected"
        );
    }

    let mut unknown_keyword = definition.clone();
    unknown_keyword.parameters = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "fields": { "$ref": "#/definitions/fields" }
        },
        "required": ["fields"],
        "additionalProperties": false
    });
    assert!(matches!(
        project_codex_dynamic_tools(std::slice::from_ref(&unknown_keyword)),
        Err(ProviderError::Rejected)
    ));

    let mut unbounded = definition.clone();
    unbounded.parameters = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "fields": {
                "type": "object",
                "properties": {},
                "additionalProperties": true
            }
        },
        "required": [],
        "additionalProperties": false
    });
    assert!(matches!(
        project_codex_dynamic_tools(std::slice::from_ref(&unbounded)),
        Err(ProviderError::Rejected)
    ));

    let omitted = ModelToolDefinition {
        tool_id: "closed.optional".to_owned(),
        provider_name: "closed_optional".to_owned(),
        fingerprint: "b".repeat(64),
        description: "Closed optional object.".to_owned(),
        parameters: closed_object_schema(None),
        strict: true,
        defer_loading: false,
    };
    let explicit_empty = ModelToolDefinition {
        parameters: closed_object_schema(Some(json!([]))),
        ..omitted.clone()
    };
    let omitted_projection = project_codex_dynamic_tools(std::slice::from_ref(&omitted))
        .expect("omitted required is the empty set");
    let explicit_projection = project_codex_dynamic_tools(std::slice::from_ref(&explicit_empty))
        .expect("explicit empty required remains admitted");
    assert_eq!(
        omitted_projection.protocol_values[0]["inputSchema"],
        explicit_projection.protocol_values[0]["inputSchema"]
    );
    assert_eq!(
        omitted_projection.protocol_values[0].pointer("/inputSchema/required"),
        Some(&json!([]))
    );
    assert_eq!(
        omitted_projection.protocol_values[0].pointer("/inputSchema/properties/optional/required"),
        Some(&json!([]))
    );
    assert_ne!(
        omitted_projection.fingerprints,
        explicit_projection.fingerprints
    );
}
