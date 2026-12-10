//! End-to-end verification for the final #724 write-pipeline seal:
//! - `dependent_deletes` roots, cascade deletes, `SET NULL` updates, and direct
//!   updates all run inside `write_pipeline` with zero macro `Hook::dispatch`
//!   calls.
//! - Request-authority propagation works across direct update, dependent-delete
//!   root, cascade child, and `SET NULL` child hooks, while public
//!   `MutationContext::run_mutation_hook` never attaches request authority.
//! - Scope templates, conditional `update_assurance`, `transient_input`,
//!   `delete_expected_version`, binary primary keys, rollback atomicity, and
//!   GraphQL SDL are preserved.

#![cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]

use graphql_orm::async_graphql::{Context, ErrorExtensions, Object, Request};
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::prelude::*;
use std::sync::{Arc, Mutex};

#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[graphql_entity(
    backend = "sqlite",
    table = "seal_workspaces",
    plural = "SealWorkspaces",
    dependent_deletes,
    delete_expected_version = "required",
    notify_with = "Self::on_committed",
    transient_input(
        type = "String",
        on = "delete,update",
        name = "reason",
        required = true
    ),
    default_sort = "id ASC"
)]
#[graphql_orm(operation_authorization(
    categories = ["delete"],
    all_scope_templates = ["workspaces.{id}.delete"]
))]
#[graphql_orm(operation_authorization(
    categories = ["update"],
    all_scope_templates = ["workspaces.{id}.update"]
))]
struct SealWorkspace {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    name: String,
    #[graphql_orm(version = "managed", default = "0")]
    row_version: i64,
}

impl SealWorkspaceMutations {
    async fn on_committed(
        ctx: &Context<'_>,
        _pool: &graphql_orm::DbPool,
        entity: &SealWorkspace,
        action: ChangeAction,
    ) -> async_graphql::Result<()> {
        if let Some(log) = ctx.data_opt::<SealProbe>() {
            log.notifications
                .lock()
                .unwrap()
                .push(format!("{:?} {}", action, entity.id));
        }
        Ok(())
    }
}

#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[graphql_entity(
    backend = "sqlite",
    table = "seal_documents",
    plural = "SealDocuments",
    dependent_deletes,
    default_sort = "id ASC"
)]
#[graphql_orm(operation_authorization(
    categories = ["delete"],
    all_scope_templates = ["docs.{id}.delete"]
))]
struct SealDocument {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    workspace_id: String,
    title: String,
    #[relation(
        target = "SealWorkspace",
        from = "workspace_id",
        to = "id",
        on_delete = "cascade"
    )]
    workspace: Option<SealWorkspace>,
}

#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[graphql_entity(
    backend = "sqlite",
    table = "seal_links",
    plural = "SealLinks",
    dependent_deletes,
    default_sort = "id ASC"
)]
#[graphql_orm(operation_authorization(
    categories = ["update"],
    all_scope_templates = ["links.{id}.update"]
))]
struct SealLink {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    workspace_id: Option<String>,
    sensitive: bool,
    #[relation(
        target = "SealWorkspace",
        from = "workspace_id",
        to = "id",
        on_delete = "set_null"
    )]
    workspace: Option<SealWorkspace>,
}

#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[graphql_entity(
    backend = "sqlite",
    table = "seal_binary_records",
    plural = "SealBinaryRecords",
    dependent_deletes,
    default_sort = "id ASC"
)]
struct SealBinaryRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: Vec<u8>,
    label: String,
}

#[derive(Default)]
struct CustomSealMutation;

#[graphql_orm_root_fields]
#[Object]
impl CustomSealMutation {
    async fn custom_hook_dispatch(&self, ctx: &Context<'_>) -> async_graphql::Result<bool> {
        let db = ctx.data::<Database>()?;
        let mut tx = MutationContext::begin(db, TransactionMode::Default)
            .await
            .map_err(graphql_orm::graphql::errors::graphql_error_from_sqlx)?;
        let event = MutationEvent {
            phase: MutationPhase::Before,
            action: ChangeAction::Deleted,
            entity_name: "SealWorkspace",
            table_name: "seal_workspaces",
            metadata: SealWorkspace::metadata(),
            id: "ws-1".to_owned(),
            changes: Vec::new(),
            before_state: None,
            after_state: None,
        };
        let outcome = tx.run_mutation_hook(Some(ctx), &event).await;
        tx.rollback()
            .await
            .map_err(graphql_orm::graphql::errors::graphql_error_from_sqlx)?;
        Ok(outcome.is_ok())
    }
}

schema_roots! {
    backend: "sqlite",
    query_custom_ops: [],
    entities: [SealWorkspace, SealDocument, SealLink, SealBinaryRecord],
    extra_mutation_types: [CustomSealMutation]
}

type RecordedHook = (
    MutationPhase,
    ChangeAction,
    &'static str,
    String,
    Option<String>,
    Option<String>,
);

#[derive(Clone, Default)]
struct SealProbe {
    hooks: Arc<Mutex<Vec<RecordedHook>>>,
    last_presented: Arc<Mutex<Option<String>>>,
    notifications: Arc<Mutex<Vec<String>>>,
    fail_after_workspace: Arc<std::sync::atomic::AtomicBool>,
}

impl SealProbe {
    fn clear(&self) {
        self.hooks.lock().unwrap().clear();
        self.notifications.lock().unwrap().clear();
        *self.last_presented.lock().unwrap() = None;
    }
}

impl EntityPolicy for SealProbe {
    fn can_access_entity<'a>(
        &'a self,
        _: Option<&'a Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessKind,
        _: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_access_entity_with_authority<'a>(
        &'a self,
        authority: PolicyAuthority<'a>,
        ctx: Option<&'a Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            if ctx.is_none() && surface == EntityAccessSurface::Repository {
                *self.last_presented.lock().unwrap() = authority
                    .hook_request()
                    .and_then(|req| req.subject())
                    .map(|sub| sub.id.clone());
            }
            Ok(true)
        })
    }
}

impl MutationHook for SealProbe {
    fn on_mutation<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        tx: &'a mut MutationContext<'_>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            let reason = tx.transient_input::<String>().cloned();
            *self.last_presented.lock().unwrap() = None;
            tx.__policy()
                .ensure_entity_access(
                    None,
                    event.entity_name,
                    event.metadata.write_policy,
                    EntityAccessKind::Write,
                    EntityAccessSurface::Repository,
                )
                .await?;
            let presented = self.last_presented.lock().unwrap().clone();
            self.hooks.lock().unwrap().push((
                event.phase.clone(),
                event.action,
                event.entity_name,
                event.id.clone(),
                reason,
                presented.clone(),
            ));
            if event.entity_name == "SealWorkspace"
                && event.phase == MutationPhase::After
                && self
                    .fail_after_workspace
                    .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err(async_graphql::Error::new("forced after-hook failure"));
            }
            if ctx.is_some() && presented.is_none() && event.entity_name == "SealWorkspace" {
                return Err(async_graphql::Error::new("no hook request authority"));
            }
            Ok(())
        })
    }
}

#[derive(Debug, Default)]
struct LevelAssurance(Arc<std::sync::atomic::AtomicBool>);

impl AssuranceRequirementEvaluator for LevelAssurance {
    fn enforce(
        &self,
        _check: &AssuranceCheck<'_>,
        _actor: AssuranceActorClass,
        policy: &str,
    ) -> async_graphql::Result<()> {
        if policy == "elevated" && !self.0.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(async_graphql::Error::new("step up required")
                .extend_with(|_, ext| ext.set("code", "STEP_UP_REQUIRED")));
        }
        Ok(())
    }
}

async fn setup_db(probe: &SealProbe) -> Database {
    let mut db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap()
        .with_request_authority_propagated_to_hooks(true);
    for ddl in [
        "PRAGMA foreign_keys = ON",
        "CREATE TABLE seal_workspaces (id TEXT PRIMARY KEY, name TEXT NOT NULL, row_version INTEGER NOT NULL DEFAULT 0)",
        "CREATE TABLE seal_documents (id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL REFERENCES seal_workspaces(id) ON DELETE CASCADE, title TEXT NOT NULL)",
        "CREATE TABLE seal_links (id TEXT PRIMARY KEY, workspace_id TEXT REFERENCES seal_workspaces(id) ON DELETE SET NULL, sensitive INTEGER NOT NULL DEFAULT 0)",
        "CREATE TABLE seal_binary_records (id BLOB PRIMARY KEY, label TEXT NOT NULL)",
        "INSERT INTO seal_workspaces VALUES ('ws-1', 'Alpha', 0)",
        "INSERT INTO seal_documents VALUES ('doc-1', 'ws-1', 'Spec')",
        "INSERT INTO seal_links VALUES ('lnk-1', 'ws-1', 1)",
    ] {
        graphql_orm::sqlx::query(ddl)
            .execute(db.pool())
            .await
            .unwrap();
    }
    graphql_orm::sqlx::query("INSERT INTO seal_binary_records VALUES (?, ?)")
        .bind(vec![0x0au8, 0xbc, 0x01])
        .bind("initial")
        .execute(db.pool())
        .await
        .unwrap();
    db.set_mutation_hook(probe.clone());
    db.set_entity_policy(probe.clone());
    db
}

fn subject(scopes: &[&str]) -> AuthSubject {
    AuthSubject::builder("operator-724")
        .scopes(scopes.iter().map(|s| (*s).to_owned()).collect())
        .build()
}

fn dependent_registry() -> StaticDependentDeletes<SqliteBackend> {
    StaticDependentDeletes::new(RuntimeDependentLimits::new(16, 4).unwrap())
        .register::<SealWorkspace>()
        .unwrap()
        .register::<SealDocument>()
        .unwrap()
        .register::<SealLink>()
        .unwrap()
        .register::<SealBinaryRecord>()
        .unwrap()
}

#[tokio::test]
async fn dependent_delete_propagates_request_authority_scopes_assurance_and_transient_input() {
    let probe = SealProbe::default();
    let db = setup_db(&probe).await;
    let elevated = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut assurance_builder = OperationAssuranceRegistry::builder(
        graphql_orm_operation_catalog(),
        AssuranceSchemaConfig::legacy(),
    );
    assurance_builder
        .require(GraphqlOperationKind::Mutation, "updateSealLink", "elevated")
        .unwrap();
    let assurance_registry = assurance_builder.build().unwrap();
    let schema = schema_builder(db.clone())
        .data(dependent_registry())
        .data(probe.clone())
        .data(AssuranceEnforcement::new(
            Arc::new(assurance_registry),
            Arc::new(LevelAssurance(elevated.clone())),
        ))
        .finish();

    // SDL check: deleteMany is excluded on dependent_deletes entities; expectedVersion and reason are present.
    let sdl = schema.sdl();
    assert!(!sdl.contains("deleteSealWorkspaces"));
    assert!(!sdl.contains("deleteSealDocuments"));
    assert!(!sdl.contains("deleteSealLinks"));
    assert!(sdl.contains("deleteSealWorkspace("));
    assert!(sdl.contains("expectedVersion: Int!"));
    assert!(sdl.contains("reason: String!"));

    // Custom resolver calling public `run_mutation_hook` never attaches originating-request authority.
    let custom = schema
        .execute(
            Request::new("mutation { customHookDispatch }").data(subject(&[
                "workspaces.ws-1.delete",
                "workspaces.ws-1.update",
                "docs.doc-1.delete",
                "links.lnk-1.update",
            ])),
        )
        .await;
    assert!(custom.errors.is_empty(), "{:?}", custom.errors);
    assert_eq!(
        custom.data.into_json().unwrap()["customHookDispatch"],
        false
    );
    assert_eq!(probe.hooks.lock().unwrap()[0].5, None);
    probe.clear();

    // Direct update on dependent_deletes entity propagates request authority and transient input, advancing row_version 0 -> 1.
    let update = schema
        .execute(
            Request::new(
                r#"mutation { updateSealWorkspace(id: "ws-1", input: { name: "Beta" }, reason: "rename-724") { success sealWorkspace { name rowVersion } } }"#,
            )
            .data(subject(&["workspaces.ws-1.update"])),
        )
        .await;
    assert!(update.errors.is_empty(), "{:?}", update.errors);
    assert_eq!(
        update.data.into_json().unwrap()["updateSealWorkspace"]["sealWorkspace"]["rowVersion"],
        1
    );
    {
        let hooks = probe.hooks.lock().unwrap();
        assert_eq!(hooks.len(), 2, "{hooks:?}");
        assert!(hooks.iter().all(|h| {
            h.1 == ChangeAction::Updated
                && h.2 == "SealWorkspace"
                && h.3 == "ws-1"
                && h.4.as_deref() == Some("rename-724")
                && h.5.as_deref() == Some("operator-724")
        }));
    }
    probe.clear();

    // Missing scope template for cascade child refuses atomically with zero writes.
    let missing_child_scope = schema
        .execute(
            Request::new(
                r#"mutation { deleteSealWorkspace(id: "ws-1", expectedVersion: 1, reason: "purge-724") { success } }"#,
            )
            .data(subject(&["workspaces.ws-1.delete", "links.lnk-1.update"])),
        )
        .await;
    assert!(!missing_child_scope.errors.is_empty());
    assert!(
        SealWorkspace::find_by_id(&db, &"ws-1".to_owned())
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        SealDocument::find_by_id(&db, &"doc-1".to_owned())
            .await
            .unwrap()
            .is_some()
    );
    probe.clear();

    // Conditional update_assurance on SET NULL child refuses when elevated assurance is absent.
    let full_scopes = [
        "workspaces.ws-1.delete",
        "docs.doc-1.delete",
        "links.lnk-1.update",
    ];
    let missing_assurance = schema
        .execute(
            Request::new(
                r#"mutation { deleteSealWorkspace(id: "ws-1", expectedVersion: 1, reason: "purge-724") { success } }"#,
            )
            .data(subject(&full_scopes)),
        )
        .await;
    assert!(!missing_assurance.errors.is_empty());
    assert!(
        SealWorkspace::find_by_id(&db, &"ws-1".to_owned())
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        SealLink::find_by_id(&db, &"lnk-1".to_owned())
            .await
            .unwrap()
            .unwrap()
            .workspace_id
            .as_deref(),
        Some("ws-1")
    );
    probe.clear();

    // Enable elevated assurance: root delete, cascade child delete, and SET NULL child update all succeed with hook authority and transient input.
    elevated.store(true, std::sync::atomic::Ordering::SeqCst);
    let delete = schema
        .execute(
            Request::new(
                r#"mutation { deleteSealWorkspace(id: "ws-1", expectedVersion: 1, reason: "purge-724") { success } }"#,
            )
            .data(subject(&full_scopes)),
        )
        .await;
    assert!(delete.errors.is_empty(), "{:?}", delete.errors);
    assert_eq!(
        delete.data.into_json().unwrap()["deleteSealWorkspace"]["success"],
        true
    );
    assert!(
        SealWorkspace::find_by_id(&db, &"ws-1".to_owned())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        SealDocument::find_by_id(&db, &"doc-1".to_owned())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        SealLink::find_by_id(&db, &"lnk-1".to_owned())
            .await
            .unwrap()
            .unwrap()
            .workspace_id,
        None
    );

    let hooks = probe.hooks.lock().unwrap().clone();
    assert_eq!(hooks.len(), 6, "{hooks:?}");
    // All Before hooks precede all After hooks in dependent-delete execution.
    assert!(hooks[..3].iter().all(|h| h.0 == MutationPhase::Before));
    assert!(hooks[3..].iter().all(|h| h.0 == MutationPhase::After));
    for hook in &hooks {
        assert_eq!(hook.4.as_deref(), Some("purge-724"), "{hook:?}");
        assert_eq!(hook.5.as_deref(), Some("operator-724"), "{hook:?}");
    }
    assert_eq!(
        *probe.notifications.lock().unwrap(),
        vec!["Deleted ws-1".to_owned()]
    );
}

#[tokio::test]
async fn dependent_delete_binary_key_hooks_and_after_hook_rollback() {
    let probe = SealProbe::default();
    let db = setup_db(&probe).await;
    let elevated = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let mut assurance_builder = OperationAssuranceRegistry::builder(
        graphql_orm_operation_catalog(),
        AssuranceSchemaConfig::legacy(),
    );
    assurance_builder
        .require(GraphqlOperationKind::Mutation, "updateSealLink", "elevated")
        .unwrap();
    let assurance_registry = assurance_builder.build().unwrap();
    let schema = schema_builder(db.clone())
        .data(dependent_registry())
        .data(probe.clone())
        .data(AssuranceEnforcement::new(
            Arc::new(assurance_registry),
            Arc::new(LevelAssurance(elevated)),
        ))
        .finish();

    // Binary primary key update & dependent delete both report hex binary_key_id in Before/After hooks.
    let update = schema
        .execute(
            Request::new(
                r#"mutation { updateSealBinaryRecord(id: [10, 188, 1], input: { label: "updated" }) { success } }"#,
            )
            .data(subject(&[])),
        )
        .await;
    assert!(update.errors.is_empty(), "{:?}", update.errors);
    {
        let hooks = probe.hooks.lock().unwrap();
        assert_eq!(hooks.len(), 2, "{hooks:?}");
        let expected_id = graphql_orm::graphql::orm::binary_key_id(&[0x0au8, 0xbc, 0x01]);
        assert_eq!(hooks[0].3, expected_id);
        assert_eq!(hooks[1].3, expected_id);
        assert_eq!(hooks[0].5.as_deref(), Some("operator-724"));
        assert_eq!(hooks[1].5.as_deref(), Some("operator-724"));
    }
    probe.clear();

    let delete = schema
        .execute(
            Request::new(r#"mutation { deleteSealBinaryRecord(id: [10, 188, 1]) { success } }"#)
                .data(subject(&[])),
        )
        .await;
    assert!(delete.errors.is_empty(), "{:?}", delete.errors);
    {
        let hooks = probe.hooks.lock().unwrap();
        assert_eq!(hooks.len(), 2, "{hooks:?}");
        let expected_id = graphql_orm::graphql::orm::binary_key_id(&[0x0au8, 0xbc, 0x01]);
        assert_eq!(hooks[0].3, expected_id);
        assert_eq!(hooks[1].3, expected_id);
    }
    probe.clear();

    // Root After-hook failure rolls back the entire dependent-delete graph atomically (parent, cascade, set_null).
    probe
        .fail_after_workspace
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let failed = schema
        .execute(
            Request::new(
                r#"mutation { deleteSealWorkspace(id: "ws-1", expectedVersion: 0, reason: "rollback-724") { success } }"#,
            )
            .data(subject(&[
                "workspaces.ws-1.delete",
                "docs.doc-1.delete",
                "links.lnk-1.update",
            ])),
        )
        .await;
    assert!(!failed.errors.is_empty());
    assert!(
        SealWorkspace::find_by_id(&db, &"ws-1".to_owned())
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        SealDocument::find_by_id(&db, &"doc-1".to_owned())
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        SealLink::find_by_id(&db, &"lnk-1".to_owned())
            .await
            .unwrap()
            .unwrap()
            .workspace_id
            .as_deref(),
        Some("ws-1")
    );
    assert!(probe.notifications.lock().unwrap().is_empty());
}

mod dependent_delete_hook_id {
    use graphql_orm::futures::future::BoxFuture;
    use graphql_orm::prelude::*;
    use sqlx::sqlite::{SqliteTypeInfo, SqliteValueRef};
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
    struct CustomKey(i32);

    impl CustomKey {
        #[allow(clippy::inherent_to_string_shadow_display)]
        fn to_string(self) -> String {
            format!("inherent-{}", self.0)
        }
    }

    impl std::fmt::Display for CustomKey {
        fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            std::fmt::Display::fmt(&self.0, out)
        }
    }

    impl sqlx::Type<sqlx::Sqlite> for CustomKey {
        fn type_info() -> SqliteTypeInfo {
            <String as sqlx::Type<sqlx::Sqlite>>::type_info()
        }
    }

    impl sqlx::Decode<'_, sqlx::Sqlite> for CustomKey {
        fn decode(value: SqliteValueRef<'_>) -> Result<Self, sqlx::error::BoxDynError> {
            let value = <String as sqlx::Decode<'_, sqlx::Sqlite>>::decode(value)?;
            Ok(Self(value.parse()?))
        }
    }

    #[async_graphql::Scalar]
    impl async_graphql::ScalarType for CustomKey {
        fn parse(value: async_graphql::Value) -> async_graphql::InputValueResult<Self> {
            match value {
                async_graphql::Value::String(value) => value
                    .parse::<i32>()
                    .map(Self)
                    .map_err(async_graphql::InputValueError::custom),
                other => Err(async_graphql::InputValueError::expected_type(other)),
            }
        }

        fn to_value(&self) -> async_graphql::Value {
            async_graphql::Value::String(self.0.to_string())
        }
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "dep_inherent_keys",
        plural = "DepInherentKeys",
        dependent_deletes,
        auth = "required"
    )]
    struct DepInherentKey {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        id: CustomKey,
        label: String,
    }

    schema_roots! {
        backend: "sqlite",
        query_custom_ops: [],
        entities: [DepInherentKey]
    }

    #[derive(Clone, Default)]
    struct Seen(Arc<Mutex<Vec<String>>>);

    impl MutationHook for Seen {
        fn on_mutation<'a>(
            &'a self,
            _: Option<&'a async_graphql::Context<'_>>,
            _: &'a mut MutationContext<'_>,
            event: &'a MutationEvent,
        ) -> BoxFuture<'a, async_graphql::Result<()>> {
            Box::pin(async move {
                self.0.lock().unwrap().push(format!(
                    "{}/{:?}/{:?}/{}",
                    event.entity_name, event.action, event.phase, event.id
                ));
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn dependent_delete_and_update_use_inherent_key_to_string_in_both_hooks() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE dep_inherent_keys (id TEXT NOT NULL PRIMARY KEY, label TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO dep_inherent_keys VALUES ('42', 'before')")
            .execute(&pool)
            .await
            .unwrap();
        let mut db = Database::<SqliteBackend>::new(pool);
        let seen = Seen::default();
        db.set_mutation_hook(seen.clone());
        let registry = StaticDependentDeletes::new(RuntimeDependentLimits::new(8, 2).unwrap())
            .register::<DepInherentKey>()
            .unwrap();
        let schema = schema_builder(db).data(registry).finish();

        let update = schema
            .execute(
                async_graphql::Request::new(
                    r#"mutation { updateDepInherentKey(id: "42", input: { label: "after" }) { success } }"#,
                )
                .data(AuthSubject::new("hook-id-tester")),
            )
            .await;
        assert!(update.errors.is_empty(), "{update:?}");

        let delete = schema
            .execute(
                async_graphql::Request::new(
                    r#"mutation { deleteDepInherentKey(id: "42") { success } }"#,
                )
                .data(AuthSubject::new("hook-id-tester")),
            )
            .await;
        assert!(delete.errors.is_empty(), "{delete:?}");

        assert_eq!(
            *seen.0.lock().unwrap(),
            [
                "DepInherentKey/Updated/Before/inherent-42",
                "DepInherentKey/Updated/After/inherent-42",
                "DepInherentKey/Deleted/Before/inherent-42",
                "DepInherentKey/Deleted/After/inherent-42",
            ]
        );
    }
}
