//! Generated Changed filters through the typed subscription capability compiler.

#![cfg(feature = "sqlite")]
#![allow(missing_docs)]

use futures::{StreamExt, future::poll_fn};
use graphql_orm::async_graphql::{Request, Variables};
use graphql_orm::graphql::orm::{
    GraphqlOperationKind, GraphqlSemanticCatalog, GraphqlSubscriptionObservationDescriptor,
    GraphqlSubscriptionReplayMode,
};
use graphql_orm::prelude::*;
use graphql_orm_ai::{
    AiError, AiGraphqlSubscriptionCapabilityCatalog, AiGraphqlSubscriptionCapabilityLimits,
    AiToolCatalog, GraphqlExecutionTargetId,
};
use serde_json::{Value, json};
use std::task::Poll;
use std::time::Duration;

#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(
    backend = "sqlite",
    table = "broker_changed_records",
    plural = "BrokerChangedRecords",
    auth = "none"
)]
pub struct BrokerChangedRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    #[filterable(type = "string")]
    pub id: String,
    #[filterable(type = "string")]
    #[subscription_filterable]
    pub status: String,
    #[filterable(type = "string")]
    #[subscription_filterable]
    #[graphql_orm(read_policy = "review_state.read")]
    pub review_state: String,
}

#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(
    backend = "sqlite",
    table = "subgraph_only_records",
    plural = "SubgraphOnlyRecords"
)]
pub struct SubgraphOnlyRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    #[subscription_filterable]
    pub status: String,
}

schema_roots! { backend: "sqlite", entities: [BrokerChangedRecord, SubgraphOnlyRecord], }

#[tokio::test]
async fn changed_where_capability_projects_only_admitted_predicates() {
    let db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap()
        .with_subscription_key_limit(2);
    let migration = db
        .schema()
        .plan_migration_to_entities(
            "broker-changed",
            "broker Changed fixture",
            &[
                BrokerChangedRecord::metadata(),
                SubgraphOnlyRecord::metadata(),
            ],
        )
        .await
        .unwrap();
    db.schema()
        .apply_migration(&migration, ApplyOptions::default())
        .await
        .unwrap();
    let schema = schema_builder(db.clone()).finish();
    let generated = graphql_orm_semantic_catalog();
    let semantics = GraphqlSemanticCatalog::compose_descriptors(
        generated.entities.iter().cloned(),
        generated
            .operations
            .iter()
            .filter(|operation| operation.kind == GraphqlOperationKind::Subscription)
            .cloned()
            .map(|operation| {
                operation
                    .with_subscription_observation(GraphqlSubscriptionObservationDescriptor {
                        replay_mode: GraphqlSubscriptionReplayMode::ReplayThenLive,
                        maximum_duration_seconds: Some(120),
                        maximum_events: Some(20),
                        condition_fields: Vec::new(),
                    })
                    .unwrap()
            }),
    )
    .unwrap();
    let operation = semantics
        .operations
        .iter()
        .find(|operation| operation.generated_entity_name.as_deref() == Some("BrokerChangedRecord"))
        .unwrap();
    let root = &operation.field_name;
    let where_arg = &operation
        .arguments
        .iter()
        .find(|argument| argument.graphql_name.eq_ignore_ascii_case("where"))
        .unwrap()
        .graphql_name;
    let entity = semantics
        .entities
        .iter()
        .find(|entity| entity.entity_name == "BrokerChangedRecord")
        .unwrap();
    let field = |name: &str| {
        entity
            .fields
            .iter()
            .find(|field| field.field_name.eq_ignore_ascii_case(name))
            .unwrap()
            .field_name
            .as_str()
    };
    let sdl = schema.sdl();
    assert!(sdl.contains("@changedWhere("));
    let sdl_limit = graphql_orm::db::DEFAULT_SUBSCRIPTION_KEY_LIMIT;
    assert_ne!(sdl_limit, db.subscription_key_limit());
    assert!(sdl.contains(&format!("maxItems: {sdl_limit}")));
    let (id, status) = (field("id"), field("status"));
    let guarded = entity
        .fields
        .iter()
        .find(|field| field.has_field_policy)
        .unwrap();
    assert!(sdl.contains(&format!("{}:String", guarded.field_name)));
    let (eq, inclusion) = match status {
        "Status" => ("Eq", "In"),
        "STATUS" => ("EQ", "IN"),
        _ => ("eq", "in"),
    };
    let limits = AiGraphqlSubscriptionCapabilityLimits {
        changed_where_target_maximum_items: Some(db.subscription_key_limit().try_into().unwrap()),
        ..Default::default()
    };
    let catalog = AiGraphqlSubscriptionCapabilityCatalog::compile(
        "broker-changed",
        GraphqlExecutionTargetId::parse("broker.changed").unwrap(),
        &sdl,
        &semantics,
        limits,
    )
    .unwrap();
    let capabilities = catalog.capabilities().collect::<Vec<_>>();
    assert_eq!(capabilities.len(), 2);
    let capability = capabilities
        .iter()
        .find(|capability| capability.field_name() == root)
        .unwrap();
    let subgraph_only = capabilities
        .iter()
        .find(|capability| capability.field_name() != root)
        .unwrap();
    let mut tools = AiToolCatalog::new();
    tools
        .register_subscription_capability_catalog(&catalog)
        .unwrap();
    let definition = tools
        .subscription_capability_model_definition(capability.id(), "changed_record")
        .unwrap();
    assert_eq!(&definition.parameters, capability.compact_argument_schema());
    let compile_registered = |plan| {
        tools.compile_subscription_capability(capability.id(), capability.fingerprint(), plan)
    };
    let operand = json!({"type": "string", "maxLength": limits.query.maximum_string_bytes});
    let expected = json!({
        "type": "object", "additionalProperties": false, "minProperties": 1,
        "properties": {
            (status): {
                "type": "object", "additionalProperties": false, "minProperties": 1,
                "properties": {
                    (eq): operand,
                    (inclusion): {"type": "array", "items": operand, "maxItems": 2, "description": "At most 2 operands."}
                }
            }
        }
    });
    for (description, subgraph_only_description) in [
        (
            capability.argument_schema(),
            subgraph_only.argument_schema(),
        ),
        (
            capability.compact_argument_schema(),
            subgraph_only.compact_argument_schema(),
        ),
    ] {
        let mut projected = description["properties"]["arguments"]["properties"][where_arg].clone();
        if let Some(object) = projected.as_object_mut() {
            object.remove("description");
        }
        assert_eq!(projected, expected);
        assert!(
            subgraph_only_description["properties"]["arguments"]["properties"]
                .get(where_arg)
                .is_none()
        );
    }
    let full = |predicate: Value| {
        json!({
            "arguments": {(where_arg): predicate}, "fields": {(id): true}, "relationships": {},
            "timeoutSeconds": 60, "maximumEvents": 2
        })
    };
    let compact = |predicate: Value| {
        json!({
            "arguments": {(where_arg): predicate}, "selections": [id],
            "relationshipArguments": {}, "relationshipMaximumItems": {},
            "timeoutSeconds": 60, "maximumEvents": 2
        })
    };
    for invalid in [
        json!({(id): {(eq): "ready"}}),
        json!({(&guarded.field_name): {(eq): "ready"}}),
        json!({(status): {"ne": "pending"}}),
        json!({(status): {(eq): true}}),
        json!({(status): {(inclusion): ["ready", "open", "closed"]}}),
        json!({}),
        json!({(status): {}}),
    ] {
        assert!(matches!(
            capability.compile(full(invalid.clone())),
            Err(AiError::InvalidInput(_))
        ));
        assert!(matches!(
            compile_registered(compact(invalid)),
            Err(AiError::InvalidInput(_))
        ));
    }
    let predicate = json!({(status): {(eq): "ready", (inclusion): ["ready", "open"]}});
    let compiled = capability.compile(full(predicate.clone())).unwrap();
    let compiled_compact = compile_registered(compact(predicate)).unwrap();
    for compiled in [&compiled, &compiled_compact] {
        let variable = format!("{where_arg}: $v0");
        assert!(compiled.descriptor().document.contains(&variable));
        assert!(
            compiled
                .descriptor()
                .document
                .contains("$v0: ChangedWhereInput")
        );
    }
    assert_eq!(compiled.variables(), compiled_compact.variables());

    let mut compiled_stream = Box::pin(
        schema.execute_stream(
            Request::new(&compiled_compact.descriptor().document)
                .variables(Variables::from_json(compiled_compact.variables().clone()))
                .data(AuthSubject::new("broker-changed-test")),
        ),
    );
    let mut direct_stream = Box::pin(schema.execute_stream(
        Request::new(format!(
            r#"subscription {{ {root}({where_arg}: {{ {status}: {{ {eq}: "ready" }} }}) {{ {id} }} }}"#
        ))
        .data(AuthSubject::new("broker-changed-test")),
    ));
    for stream in [&mut compiled_stream, &mut direct_stream] {
        poll_fn(|cx| match stream.poll_next_unpin(cx) {
            Poll::Pending => Poll::Ready(()),
            Poll::Ready(response) => panic!("subscription admission failed: {response:?}"),
        })
        .await;
    }
    for (record_id, state) in [("skip", "open"), ("match", "ready")] {
        BrokerChangedRecord::insert(
            &db,
            CreateBrokerChangedRecordInput {
                id: record_id.to_owned(),
                status: state.to_owned(),
                review_state: "internal".to_owned(),
            },
        )
        .await
        .unwrap();
    }
    for (stream, compiled) in [(&mut compiled_stream, true), (&mut direct_stream, false)] {
        let response = tokio::time::timeout(Duration::from_secs(3), stream.next())
            .await
            .expect("matching Changed event arrives")
            .expect("subscription remains open");
        assert!(response.errors.is_empty(), "{response:?}");
        let data = response.data.into_json().unwrap();
        let event = &data[root];
        let selected = if compiled {
            let fields = event.as_object().expect("compiled event wrapper");
            assert_eq!(fields.len(), 1, "{event}");
            fields.values().next().unwrap()
        } else {
            event
        };
        assert_eq!(selected[id], "match", "{data}");
    }
}
