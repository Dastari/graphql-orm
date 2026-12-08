//! End-to-end public-surface checks for generated write authority binding
//! (#724, #921).
//!
//! `MutationContext::__run_generated_write_hook` is crate-private (`pub(crate)`),
//! so the internal authority-dispatch probes that exercise
//! `__run_generated_write_hook` directly live in the in-crate
//! `graphql::orm::write_pipeline::write_pipeline_authority_tests` unit suite.

#![cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]

use graphql_orm::async_graphql::{Context, ErrorExtensions, Object, Value};
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::orm::{
    __admit_generated_write_request, GeneratedWriteKind, GeneratedWriteRequest,
};
use graphql_orm::prelude::*;
use std::sync::{Arc, Mutex};

type Sqlite = graphql_orm::SqliteBackend;

#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(
    backend = "sqlite",
    table = "bind_orders",
    plural = "BindOrders",
    auth = "required"
)]
#[graphql_orm(operation_authorization(categories = ["delete"], all_scopes = ["orders.delete"]))]
#[graphql_orm(operation_authorization(
    categories = ["update"],
    all_scope_templates = ["orders.{id}.update"]
))]
struct BindOrder {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    label: String,
}

#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(
    backend = "sqlite",
    table = "bind_lines",
    plural = "BindLines",
    auth = "optional"
)]
struct BindLine {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    #[filterable(type = "string")]
    order_id: String,
}

#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(
    backend = "sqlite",
    table = "bind_devices",
    plural = "BindDevices",
    auth = "optional",
    upsert = "mac, name",
    unique_composite = "mac, name"
)]
struct BindDevice {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    #[filterable(type = "string")]
    mac: Option<String>,
    name: String,
    label: Option<String>,
}

const REFUSED: &str =
    "generated write admission does not match this request, operation or database";

fn outcome<T>(result: graphql_orm::async_graphql::Result<T>) -> String {
    match result {
        Ok(_) => "ok".to_owned(),
        Err(error) if error.message == REFUSED => "refused".to_owned(),
        Err(error) => format!("error: {}", error.message),
    }
}

fn admit<T>(
    ctx: &Context<'_>,
    kind: GeneratedWriteKind,
) -> graphql_orm::async_graphql::Result<GeneratedWriteRequest<Sqlite>>
where
    T: DatabaseRls
        + Entity
        + graphql_orm::graphql::orm::GeneratedWriteConfig<Backend = Sqlite>
        + 'static,
{
    __admit_generated_write_request::<T>(ctx, kind, &[])
}

#[derive(Default)]
struct HostMutation;
#[graphql_orm_root_fields]
#[Object]
impl HostMutation {
    async fn probe(
        &self,
        ctx: &Context<'_>,
        case: String,
    ) -> graphql_orm::async_graphql::Result<Vec<String>> {
        use GeneratedWriteKind::{Create, Delete, Update, Upsert};
        let mut out = Vec::new();
        match case.as_str() {
            "config" => {
                out.push(outcome(admit::<BindOrder>(ctx, Delete)));
                for id in ["o1", "o2"] {
                    out.push(outcome(__admit_generated_write_request::<BindOrder>(
                        ctx,
                        Update,
                        &[("id", id)],
                    )));
                }
                out.push(outcome(admit::<BindOrder>(ctx, Create)));
                out.push(outcome(admit::<BindLine>(ctx, Create)));
                out.push(outcome(admit::<BindLine>(ctx, Upsert)));
            }
            "assurance" => {
                out.push(outcome(admit::<BindOrder>(ctx, Delete)));
                out.push(outcome(admit::<BindLine>(ctx, Create)));
            }
            other => panic!("unknown probe case {other}"),
        }
        Ok(out)
    }
}

schema_roots! {
    backend: "sqlite",
    query_custom_ops: [],
    entities: [BindOrder, BindLine, BindDevice],
    extra_mutation_types: [HostMutation]
}

#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<String>>>);

impl MutationHook for Recorder {
    fn on_mutation<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        tx: &'a mut MutationContext<'_>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            self.0.lock().unwrap().push(format!(
                "{:?} {:?} {} {}",
                event.phase, event.action, event.entity_name, event.id
            ));
            tx.__policy()
                .ensure_entity_access(
                    None,
                    event.entity_name,
                    event.metadata.write_policy,
                    EntityAccessKind::Write,
                    EntityAccessSurface::Repository,
                )
                .await
        })
    }
}

impl EntityPolicy for Recorder {
    fn can_access_entity<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessKind,
        _: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { panic!("the ORM calls the with_authority method") })
    }

    fn can_access_entity_with_authority<'a>(
        &'a self,
        authority: PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            if ctx.is_none() && surface == EntityAccessSurface::Repository {
                self.0.lock().unwrap().push(format!(
                    "  presents {}",
                    authority
                        .hook_request()
                        .and_then(|request| request.subject())
                        .map_or_else(|| "none".to_owned(), |subject| subject.id.clone()),
                ));
            }
            Ok(true)
        })
    }
}

struct Fixture {
    db: Database,
    hooks: Recorder,
}

async fn fixture() -> Fixture {
    let mut db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    for sql in [
        "CREATE TABLE bind_orders (id TEXT PRIMARY KEY, label TEXT NOT NULL)",
        "CREATE TABLE bind_lines (id TEXT PRIMARY KEY, order_id TEXT NOT NULL)",
        "CREATE TABLE bind_devices (id TEXT PRIMARY KEY, mac TEXT, name TEXT NOT NULL, label TEXT, UNIQUE (mac, name))",
        "INSERT INTO bind_devices VALUES ('d1', 'm1', 'probe', 'First'), ('d2', 'm2', 'probe', 'Second')",
        "INSERT INTO bind_orders VALUES ('o1', 'first'), ('o2', 'second')",
        "INSERT INTO bind_lines VALUES ('l1', 'o1'), ('l2', 'o1'), ('l3', 'o3')",
    ] {
        graphql_orm::sqlx::query(sql)
            .execute(db.pool())
            .await
            .unwrap();
    }
    db = db.with_request_authority_propagated_to_hooks(true);
    let hooks = Recorder::default();
    db.set_mutation_hook(hooks.clone());
    db.set_entity_policy(hooks.clone());
    Fixture { db, hooks }
}

fn operator(scopes: &[&str]) -> AuthSubject {
    AuthSubject::builder("operator")
        .scopes(scopes.iter().map(|scope| (*scope).to_owned()).collect())
        .build()
}

const ALL_SCOPES: [&str; 2] = ["orders.delete", "orders.o1.update"];

impl Fixture {
    fn schema(&self) -> AppSchema {
        schema_builder(self.db.clone()).finish()
    }

    async fn run(
        &self,
        schema: &AppSchema,
        query: &str,
        subject: Option<AuthSubject>,
    ) -> Vec<Vec<String>> {
        let mut request = async_graphql::Request::new(query);
        if let Some(subject) = subject {
            request = request.data(subject);
        }
        let response = schema.execute(request).await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        let serde_json::Value::Object(fields) = response.data.into_json().unwrap() else {
            panic!("no data");
        };
        fields
            .into_iter()
            .map(|(_, steps)| serde_json::from_value(steps).unwrap())
            .collect()
    }

    fn hooks(&self) -> Vec<String> {
        std::mem::take(&mut *self.hooks.0.lock().unwrap())
    }
}

#[tokio::test]
async fn admission_inputs_come_from_the_entity_configuration() {
    let fixture = fixture().await;
    let schema = fixture.schema();
    let config = "mutation { probe(case: \"config\") }";
    let run = |subject| async { fixture.run(&schema, config, subject).await.remove(0) };
    assert_eq!(
        run(Some(operator(&ALL_SCOPES))).await,
        ["ok", "ok", "error: forbidden", "ok", "ok", "refused"]
    );
    assert_eq!(
        run(Some(operator(&["orders.o2.update"]))).await,
        [
            "error: forbidden",
            "error: forbidden",
            "ok",
            "ok",
            "ok",
            "refused"
        ]
    );
    let anonymous = run(None).await;
    assert!(
        anonymous[..4]
            .iter()
            .all(|step| step.starts_with("error: ")),
        "{anonymous:?}"
    );
    assert_eq!(anonymous[4..], ["ok", "refused"]);
    assert!(fixture.hooks().is_empty());
}

#[derive(Debug, Default)]
struct RefusingAssurance(Mutex<Vec<String>>);
impl AssuranceRequirementEvaluator for RefusingAssurance {
    fn enforce(
        &self,
        check: &AssuranceCheck<'_>,
        _: AssuranceActorClass,
        _: &str,
    ) -> async_graphql::Result<()> {
        self.0.lock().unwrap().push(check.field_name().to_owned());
        Err(async_graphql::Error::new("step up")
            .extend_with(|_, extensions| extensions.set("code", "STEP_UP_REQUIRED")))
    }
}

#[tokio::test]
async fn admission_enforces_the_operations_own_assurance_coordinate() {
    let fixture = fixture().await;
    let mut registry = OperationAssuranceRegistry::builder(
        graphql_orm_operation_catalog(),
        AssuranceSchemaConfig::legacy(),
    );
    registry
        .require(
            GraphqlOperationKind::Mutation,
            "deleteBindOrder",
            "order.assured",
        )
        .unwrap();
    let evaluator = Arc::new(RefusingAssurance::default());
    let schema = schema_builder(fixture.db.clone())
        .data(AssuranceEnforcement::new(
            Arc::new(registry.build().unwrap()),
            evaluator.clone(),
        ))
        .finish();
    let steps = fixture
        .run(
            &schema,
            "mutation { probe(case: \"assurance\") }",
            Some(operator(&ALL_SCOPES)),
        )
        .await
        .remove(0);
    assert_eq!(steps, ["error: step up", "ok"]);
    assert_eq!(*evaluator.0.lock().unwrap(), ["deleteBindOrder"]);
}

#[tokio::test]
async fn generated_mutations_present_their_own_authority() {
    let fixture = fixture().await;
    let schema = fixture.schema();
    for (query, hooks) in [
        (
            r#"mutation { upsertBindDevice(input: { id: "d3", mac: "m3", name: "probe", label: "Third" }) { success } }"#,
            2,
        ),
        (
            r#"mutation { upsertBindDevice(input: { id: "d3", mac: "m3", name: "probe", label: "Updated" }) { success } }"#,
            2,
        ),
        (
            r#"mutation { createBindLine(input: { id: "l9", orderId: "o1" }) { success } }"#,
            2,
        ),
        (
            r#"mutation { updateBindOrder(id: "o1", input: { label: "x" }) { success } }"#,
            2,
        ),
        (
            r#"mutation { updateBindLines(where: { orderId: { eq: "o1" } }, input: { orderId: "o2" }) { success } }"#,
            6,
        ),
        (
            r#"mutation { deleteBindLines(where: { orderId: { eq: "o2" } }) { success } }"#,
            6,
        ),
        (r#"mutation { deleteBindOrder(id: "o1") { success } }"#, 2),
    ] {
        let response = schema
            .execute(async_graphql::Request::new(query).data(operator(&ALL_SCOPES)))
            .await;
        assert!(response.errors.is_empty(), "{query}: {:?}", response.errors);
        let recorded = fixture.hooks();
        assert_eq!(recorded.len(), hooks * 2, "{query}: {recorded:?}");
        for presented in recorded.iter().skip(1).step_by(2) {
            assert_eq!(presented, "  presents operator", "{query}: {recorded:?}");
        }
    }
}

struct IgnoreDeniedDeviceField;

impl FieldPolicy for IgnoreDeniedDeviceField {
    fn ignore_denied_field_write(&self, entity: &'static str, field: &'static str) -> bool {
        entity == "BindDevice" && matches!(field, "mac" | "label")
    }

    fn can_read_field<'a>(
        &'a self,
        _: &'a Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_write_field<'a>(
        &'a self,
        ctx: &'a Context<'_>,
        _: &'a Database,
        _: &'static str,
        field: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move { Ok(ctx.data::<&'static str>()? != &field) })
    }
}

#[tokio::test]
async fn generated_upsert_refuses_denied_optional_conflict_write_in_ignore_mode() {
    let mut fixture = fixture().await;
    fixture.db.set_field_policy(IgnoreDeniedDeviceField);
    let schema = fixture.schema();
    let query = r#"mutation {
        upsertBindDevice(input: { id: "d3", mac: "m3", name: "probe", label: "Third" }) { success }
    }"#;
    let attempt = |denied: &'static str| {
        schema.execute(
            async_graphql::Request::new(query)
                .data(operator(&ALL_SCOPES))
                .data(denied),
        )
    };
    let response = attempt("mac").await;
    let [error] = response.errors.as_slice() else {
        panic!("expected a field denial, got {:?}", response.errors);
    };
    assert_eq!(error.message, "write denied for field mac");
    let extensions = error.extensions.as_ref().unwrap();
    assert_eq!(extensions.get("code"), Some(&Value::from("FORBIDDEN")));
    assert_eq!(
        extensions.get("deniedWriteField"),
        Some(&Value::from("mac"))
    );
    assert!(fixture.hooks().is_empty());

    let stored = || {
        graphql_orm::sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT mac, label FROM bind_devices WHERE id = 'd3'",
        )
        .fetch_optional(fixture.db.pool())
    };
    assert_eq!(stored().await.unwrap(), None);

    let response = attempt("label").await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(
        response.data.into_json().unwrap(),
        serde_json::json!({"upsertBindDevice": {"success": true}}),
    );
    assert_eq!(stored().await.unwrap(), Some(("m3".to_owned(), None)));
    assert_eq!(fixture.hooks().len(), 4);

    // On a hit the conflict field selects the row and is outside the update.
    let response = attempt("mac").await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(
        response.data.into_json().unwrap(),
        serde_json::json!({"upsertBindDevice": {"success": true}}),
    );
    assert_eq!(
        stored().await.unwrap(),
        Some(("m3".to_owned(), Some("Third".to_owned())))
    );
    assert_eq!(fixture.hooks().len(), 4);
}
