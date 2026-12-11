#![cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]

use std::any::Any;
use std::sync::{Arc, Mutex};

use async_graphql::{Context, EmptyMutation, ErrorExtensions, PathSegment, Response, Schema};
use graphql_orm::futures::{Stream, StreamExt, future::BoxFuture};
use graphql_orm::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct ScalarPayload {
    count: i32,
}

async_graphql::scalar!(ScalarPayload);

#[derive(GraphQLEntity, Clone, Debug, Serialize, Deserialize)]
#[graphql_entity(table = "dispatch_records", description = "Dispatch record.")]
#[graphql(rename_fields = "PascalCase")]
struct DispatchRecord {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql(name = "payload")]
    #[graphql_orm(json, description = "Payload.")]
    payload: ScalarPayload,
    #[graphql_orm(read_policy = "dispatch.optional")]
    optional_count: Option<i32>,
    #[graphql_orm(subscribe = false)]
    query_only: String,
    #[cfg(any())]
    omitted: String,
}

fn record() -> DispatchRecord {
    DispatchRecord {
        id: "a".into(),
        payload: ScalarPayload { count: 3 },
        optional_count: None,
        query_only: "query".into(),
    }
}

struct Query;

#[async_graphql::Object]
impl Query {
    async fn records(&self) -> Vec<DispatchRecord> {
        vec![record()]
    }
}

struct Subscription;

#[async_graphql::Subscription]
impl Subscription {
    async fn record(&self) -> impl Stream<Item = DispatchRecord> {
        graphql_orm::futures::stream::once(async { record() })
    }
}

type Call = (&'static str, Option<&'static str>);

struct Policy(Arc<Mutex<Vec<Call>>>);

impl FieldPolicy for Policy {
    fn can_read_field<'a>(
        &'a self,
        ctx: &'a Context<'_>,
        _: &'a Database,
        entity: &'static str,
        field: &'static str,
        key: Option<&'static str>,
        record: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            assert_eq!(entity, "DispatchRecord");
            assert_eq!(
                record.unwrap().downcast_ref::<DispatchRecord>().unwrap().id,
                "a"
            );
            self.0.lock().unwrap().push((field, key));
            match ctx.data_opt::<Refusal>() {
                Some(Refusal::Deny) => Ok(false),
                Some(Refusal::Error) => Err(async_graphql::Error::new("Policy refused")
                    .extend_with(|_, extensions| {
                        extensions.set("code", "CUSTOM_REFUSAL");
                        extensions.set("reason", "explicit");
                    })),
                None => Ok(true),
            }
        })
    }

    fn can_write_field<'a>(
        &'a self,
        _: &'a Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
}

enum Refusal {
    Deny,
    Error,
}

fn assert_error(response: &Response, message: &str, path: Vec<PathSegment>) {
    assert_eq!(response.errors.len(), 1, "{response:?}");
    assert_eq!(response.errors[0].message, message);
    assert_eq!(response.errors[0].path, path);
}

#[tokio::test]
async fn ordinary_scalar_dispatch_preserves_metadata_values_and_policy_errors() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    db.set_field_policy(Policy(Arc::clone(&calls)));
    let schema = Schema::build(Query, EmptyMutation, Subscription)
        .data(db)
        .finish();

    let sdl = schema.sdl();
    assert!(sdl.contains("Dispatch record."), "{sdl}");
    assert!(sdl.contains("Payload."), "{sdl}");
    assert!(sdl.contains("payload: ScalarPayload!"), "{sdl}");
    assert!(sdl.contains("OptionalCount: Int"), "{sdl}");
    assert!(!sdl.contains("Omitted"), "{sdl}");

    let query = "{ list: records { output: payload nullable: OptionalCount } }";
    let response = schema.execute(query).await;
    assert!(response.errors.is_empty(), "{response:?}");
    assert_eq!(
        response.data.into_json().unwrap(),
        json!({"list": [{"output": {"count": 3}, "nullable": null}]}),
    );
    let mut actual = std::mem::take(&mut *calls.lock().unwrap());
    actual.sort_unstable();
    assert_eq!(
        actual,
        [
            ("OptionalCount", Some("dispatch.optional")),
            ("payload", None),
        ]
    );

    let document = "{\n  list: records { renamed: OptionalCount }\n}";
    for (refusal, code) in [
        (Refusal::Deny, "FORBIDDEN"),
        (Refusal::Error, "CUSTOM_REFUSAL"),
    ] {
        let response = schema
            .execute(async_graphql::Request::new(document).data(refusal))
            .await;
        assert_eq!(response.errors.len(), 1, "{response:?}");
        let error = &response.errors[0];
        assert_eq!(
            error.path,
            [
                PathSegment::Field("list".into()),
                PathSegment::Index(0),
                PathSegment::Field("renamed".into()),
            ]
        );
        assert_eq!(
            error.locations,
            [async_graphql::Pos {
                line: 2,
                column: 19
            }]
        );
        let extensions = error.extensions.as_ref().unwrap();
        assert_eq!(
            extensions.get("code"),
            Some(&async_graphql::Value::from(code))
        );
        if code == "CUSTOM_REFUSAL" {
            assert_eq!(error.message, "Policy refused");
            assert_eq!(
                extensions.get("reason"),
                Some(&async_graphql::Value::from("explicit"))
            );
        }
    }
    calls.lock().unwrap().clear();

    let request = "subscription { event: record { renamed: QueryOnly } }";
    let response = schema.execute_stream(request).next().await.unwrap();
    assert_error(
        &response,
        "Field DispatchRecord.QueryOnly is not available in subscriptions",
        vec![
            PathSegment::Field("event".into()),
            PathSegment::Field("renamed".into()),
        ],
    );
    assert!(calls.lock().unwrap().is_empty());

    let response = schema
        .execute_stream("subscription { record { Id } }")
        .next()
        .await
        .unwrap();
    assert!(response.errors.is_empty(), "{response:?}");
    assert_eq!(*calls.lock().unwrap(), [("Id", None)]);
}

#[tokio::test]
async fn missing_database_precedes_scalar_subscription_check() {
    let schema = Schema::build(Query, EmptyMutation, Subscription).finish();
    let response = schema
        .execute_stream("subscription { record { alias: QueryOnly } }")
        .next()
        .await
        .unwrap();
    assert_error(
        &response,
        "internal error",
        vec![
            PathSegment::Field("record".into()),
            PathSegment::Field("alias".into()),
        ],
    );
    super::assert_sanitized_database_error(&response.errors[0]);
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, Serialize, Deserialize)]
#[graphql_entity(
    table = "rich_scalar_dispatch",
    plural = "RichScalarDispatchRecords",
    node_id,
    aggregate = true
)]
struct RichScalarDispatchRecord {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[graphql_orm(version = "managed")]
    #[sortable]
    version: i64,
    #[cfg(feature = "spatial")]
    #[graphql_orm(spatial(kind = "geometry", geometry_type = "Point", srid = 4326))]
    location: serde_json::Value,
}

struct RichQuery;

#[async_graphql::Object]
impl RichQuery {
    async fn rich(&self) -> RichScalarDispatchRecord {
        RichScalarDispatchRecord {
            id: "r1".into(),
            version: 7,
            #[cfg(feature = "spatial")]
            location: json!({"type": "Point", "coordinates": [12.5, 55.7]}),
        }
    }
}

#[tokio::test]
async fn scalar_object_covers_node_id_managed_version_and_spatial_and_input_roundtrips() {
    use async_graphql::{EnumType, InputType};

    // Compile-time proof that the entity uses the static scalar field table.
    let field_names: Vec<&str> =
        <RichScalarDispatchRecord as graphql_orm::graphql::wrapper_object::GeneratedScalarObjectFields>::FIELDS
            .iter()
            .map(|field| field.name)
            .collect();
    #[cfg(feature = "spatial")]
    assert_eq!(
        field_names,
        ["id", "version", "RecordVersion", "location", "NodeId"]
    );
    #[cfg(not(feature = "spatial"))]
    assert_eq!(field_names, ["id", "version", "RecordVersion", "NodeId"]);

    let db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    let schema = Schema::build(RichQuery, EmptyMutation, async_graphql::EmptySubscription)
        .data(db)
        .finish();
    let sdl = schema.sdl();
    assert!(sdl.contains("NodeId: ID!"), "{sdl}");
    assert!(sdl.contains("RecordVersion: Int!"), "{sdl}");
    #[cfg(feature = "spatial")]
    assert!(sdl.contains("location: JSON!"), "{sdl}");

    let query = if cfg!(feature = "spatial") {
        "{ rich { id version RecordVersion NodeId location } }"
    } else {
        "{ rich { id version RecordVersion NodeId } }"
    };
    let response = schema.execute(query).await;
    assert!(response.errors.is_empty(), "{response:?}");
    let data = response.data.into_json().unwrap();
    assert_eq!(data["rich"]["id"], json!("r1"));
    assert_eq!(data["rich"]["version"], json!(7));
    assert_eq!(data["rich"]["RecordVersion"], json!(7));
    #[cfg(feature = "spatial")]
    assert_eq!(data["rich"]["location"]["type"], json!("Point"));
    assert!(
        data["rich"]["NodeId"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );

    // Hand-emitted InputObject & Enum round-trip checks.
    let order = RichScalarDispatchRecordOrderByInput {
        id: Some(OrderDirection::Asc),
        version: Some(OrderDirection::Desc),
    };
    let encoded = order.to_value();
    let decoded = RichScalarDispatchRecordOrderByInput::parse(Some(encoded.clone())).unwrap();
    assert_eq!(decoded.to_value(), encoded);
    assert!(
        RichScalarDispatchRecordOrderByInput::federation_fields()
            .as_deref()
            .is_some_and(|fields| fields.contains("id") && fields.contains("version"))
    );

    let where_input = RichScalarDispatchRecordWhereInput {
        id: Some(StringFilter {
            eq: Some("r1".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let encoded_where = where_input.to_value();
    let decoded_where =
        RichScalarDispatchRecordWhereInput::parse(Some(encoded_where.clone())).unwrap();
    assert_eq!(decoded_where.to_value(), encoded_where);

    let enum_items = RichScalarDispatchRecordAggregateField::items();
    assert!(!enum_items.is_empty());
    let first = enum_items[0].value;
    assert_eq!(
        RichScalarDispatchRecordAggregateField::parse(Some(first.to_value())).unwrap(),
        first
    );
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, Serialize, Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "federated_scalar_records",
    plural = "FederatedScalarRecords",
    federation_key
)]
struct FederatedScalarRecord {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[filterable(type = "string")]
    label: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, Serialize, Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "derived_scalar_dispatch_records",
    plural = "DerivedScalarDispatchRecords",
    federation_key
)]
#[graphql_orm(derived_scalar(
    name = "tier",
    expression = "CASE WHEN score >= 100 THEN 'high' ELSE 'low' END",
    read_policy = "derived.tier",
    description = "Score tier."
))]
#[graphql_orm(derived_scalar(
    name = "window_state",
    expression = "CASE WHEN expires_at <= :now THEN 'expired' ELSE 'open' END",
    description = "Window state."
))]
struct DerivedScalarDispatchRecord {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[graphql_orm(read_policy = "derived.score")]
    score: i64,
    expires_at: i64,
}

struct DerivedFederationQuery;

#[async_graphql::Object]
impl DerivedFederationQuery {
    async fn derived(&self) -> DerivedScalarDispatchRecord {
        DerivedScalarDispatchRecord {
            id: "d1".into(),
            score: 150,
            expires_at: 2_000,
        }
    }
}

struct DerivedFederationSubscription;

#[async_graphql::Subscription]
impl DerivedFederationSubscription {
    async fn derived(&self) -> impl Stream<Item = DerivedScalarDispatchRecord> {
        graphql_orm::futures::stream::once(async {
            DerivedScalarDispatchRecord {
                id: "d1".into(),
                score: 150,
                expires_at: 2_000,
            }
        })
    }
}

struct DerivedPolicy {
    calls: Arc<Mutex<Vec<Call>>>,
    deny_field: Option<&'static str>,
}

impl FieldPolicy for DerivedPolicy {
    fn can_read_field<'a>(
        &'a self,
        _ctx: &'a Context<'_>,
        _db: &'a Database,
        entity: &'static str,
        field: &'static str,
        key: Option<&'static str>,
        record: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            assert_eq!(entity, "DerivedScalarDispatchRecord");
            assert!(record.unwrap().is::<DerivedScalarDispatchRecord>());
            self.calls.lock().unwrap().push((field, key));
            Ok(self.deny_field != Some(field))
        })
    }

    fn can_write_field<'a>(
        &'a self,
        _: &'a Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
}

#[tokio::test]
async fn scalar_object_covers_federation_keys_and_derived_scalars_with_exact_policy_order() {
    // Compile-time proof that federation_key entities stay on GeneratedScalarObjectFields
    // and derived_scalar entities route through GeneratedContextScalarObjectFields.
    let fed_fields: Vec<&str> =
        <FederatedScalarRecord as graphql_orm::graphql::wrapper_object::GeneratedScalarObjectFields>::FIELDS
            .iter()
            .map(|field| field.name)
            .collect();
    assert_eq!(fed_fields, ["id", "label"]);

    let derived_fields: Vec<&str> =
        <DerivedScalarDispatchRecord as graphql_orm::__private::scalar_object::GeneratedContextScalarObjectFields>::FIELDS
            .iter()
            .map(|field| field.name)
            .collect();
    assert_eq!(
        derived_fields,
        ["id", "score", "expiresAt", "tier", "windowState"]
    );

    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    db.set_field_policy(DerivedPolicy {
        calls: Arc::clone(&calls),
        deny_field: None,
    });
    let schema = Schema::build(
        DerivedFederationQuery,
        EmptyMutation,
        DerivedFederationSubscription,
    )
    .data(db)
    .finish();

    let sdl = schema.sdl();
    assert!(sdl.contains("tier: String!"), "{sdl}");
    assert!(sdl.contains("windowState: String!"), "{sdl}");

    let response = schema
        .execute(
            async_graphql::Request::new("{ derived { id tier windowState } }")
                .data(graphql_orm::graphql::orm::PolicyClock::from_unix_seconds(1_000).unwrap()),
        )
        .await;
    assert!(response.errors.is_empty(), "{response:?}");
    assert_eq!(
        response.data.into_json().unwrap(),
        json!({"derived": {"id": "d1", "tier": "high", "windowState": "open"}}),
    );
    let recorded = std::mem::take(&mut *calls.lock().unwrap());
    assert!(
        recorded.contains(&("tier", Some("derived.tier"))),
        "{recorded:?}"
    );
    assert!(
        recorded.contains(&("score", Some("derived.score"))),
        "derived scalar must check referenced source column policy: {recorded:?}"
    );

    // Denying a referenced source column must refuse reading the derived scalar.
    let mut deny_db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    deny_db.set_field_policy(DerivedPolicy {
        calls: Arc::new(Mutex::new(Vec::new())),
        deny_field: Some("score"),
    });
    let deny_schema = Schema::build(
        DerivedFederationQuery,
        EmptyMutation,
        DerivedFederationSubscription,
    )
    .data(deny_db)
    .finish();
    let denied = deny_schema.execute("{ derived { tier } }").await;
    assert_eq!(denied.errors.len(), 1, "{denied:?}");
    assert_eq!(
        denied.errors[0]
            .extensions
            .as_ref()
            .and_then(|ext| ext.get("code")),
        Some(&async_graphql::Value::from("FORBIDDEN"))
    );

    // Derived scalar subscription check must precede missing-database error,
    // matching generated getter order.
    let no_db_schema = Schema::build(
        DerivedFederationQuery,
        EmptyMutation,
        DerivedFederationSubscription,
    )
    .finish();
    let sub_response = no_db_schema
        .execute_stream("subscription { derived { tier } }")
        .next()
        .await
        .unwrap();
    assert_error(
        &sub_response,
        "Field DerivedScalarDispatchRecord.tier is not available in subscriptions",
        vec![
            PathSegment::Field("derived".into()),
            PathSegment::Field("tier".into()),
        ],
    );
}
