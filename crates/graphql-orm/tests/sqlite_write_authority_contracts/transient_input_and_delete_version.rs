//! Integration tests for #1171:
//! - `transient_input` on `create`, `update`, `delete`, and combined
//!   `create,update,delete,upsert` (delivery to `WriteInputTransform` and
//!   `Before`/`After` `MutationHook`, redaction in rendered documents,
//!   coercion errors, variable defaults, `MutationEvent`, `Changed` events,
//!   and change journal, plus clean rollback on refusal).
//! - `delete_expected_version = "required"` on versioned entities (non-null
//!   `expectedVersion` in SDL and operation catalog, atomic enforcement in
//!   `DELETE ... WHERE pk = ? AND version = ?`, `CONFLICT` vs `NOT_FOUND`,
//!   runtime IR refusal, and dependent-delete support).
#![cfg(any(
    all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))),
    all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql"))),
    all(feature = "_mssql", not(any(feature = "sqlite", feature = "postgres")))
))]
#![cfg_attr(not(feature = "sqlite"), allow(dead_code, unused_imports))]

#[path = "../support/graphql_case.rs"]
mod graphql_case;

use graphql_case::{argument_name as a, field_name as f, resolver_name as r};
use graphql_orm::async_graphql::extensions::{
    Extension, ExtensionContext, ExtensionFactory, NextParseQuery,
};
use graphql_orm::async_graphql::parser::types::ExecutableDocument;
use graphql_orm::async_graphql::{self, Request, ServerResult, Variables};
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{
    ChangeAction, EntityState, GeneratedGraphqlOperationCategory, MutationContext, MutationEvent,
    MutationHook, MutationPhase, WriteInputContext, WriteInputTransform, WriteOrigin,
};
use graphql_orm::prelude::*;
use serde_json::{Value, json};
use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Transient input object carrying a non-persisted audit reason and an
/// optional ephemeral secret to be sealed inside `WriteInputTransform`.
#[derive(async_graphql::InputObject, Clone, Debug, PartialEq, Eq)]
struct MutationAuditInput {
    reason: String,
    plaintext_secret: Option<String>,
    tags: Option<Vec<i32>>,
}

/// Versioned entity combining `delete_expected_version = "required"` and
/// `transient_input` across `create`, `update`, and `delete`.
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "audited_secret_records",
        plural = "AuditedSecretRecords",
        auth = "none",
        mutation_error_codes,
        mutation_shapes = "create,update,delete",
        delete_expected_version = "required",
        transient_input(
            type = "MutationAuditInput",
            on = "create,update,delete",
            name = "audit",
            max_bytes = 512,
            max_nodes = 16
        ),
        notify_with = "record_notification",
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "audited_secret_records",
        plural = "AuditedSecretRecords",
        auth = "none",
        mutation_error_codes,
        mutation_shapes = "create,update,delete",
        delete_expected_version = "required",
        transient_input(
            type = "MutationAuditInput",
            on = "create,update,delete",
            name = "audit",
            max_bytes = 512,
            max_nodes = 16
        ),
        notify_with = "record_notification",
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "audited_secret_records",
        plural = "AuditedSecretRecords",
        auth = "none",
        mutation_error_codes,
        mutation_shapes = "create,update,delete",
        delete_expected_version = "required",
        transient_input(
            type = "MutationAuditInput",
            on = "create,update,delete",
            name = "audit",
            max_bytes = 512,
            max_nodes = 16
        ),
        notify_with = "record_notification",
        default_sort = "id ASC"
    )
)]
struct AuditedSecretRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[filterable(type = "string")]
    title: String,
    #[graphql_orm(skip_input, sensitive)]
    sealed_secret: String,
    #[graphql_orm(version = "managed", default = "0")]
    #[filterable(type = "number")]
    row_version: i64,
}

/// Audit log written transactionally by the mutation hook on hard delete.
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "hard_delete_audit_entries",
        plural = "HardDeleteAuditEntries",
        auth = "none",
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "hard_delete_audit_entries",
        plural = "HardDeleteAuditEntries",
        auth = "none",
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "hard_delete_audit_entries",
        plural = "HardDeleteAuditEntries",
        auth = "none",
        default_sort = "id ASC"
    )
)]
struct HardDeleteAuditEntry {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    target_id: String,
    reason: String,
}

/// Entity combining scalar `transient_input` across ALL four mutations
/// (`create,update,delete,upsert`) with `required = false`.
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "combined_transient_items",
        plural = "CombinedTransientItems",
        auth = "none",
        upsert = "code",
        transient_input(
            type = "String",
            on = "create,update,delete,upsert",
            name = "reason",
            required = false
        ),
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "combined_transient_items",
        plural = "CombinedTransientItems",
        auth = "none",
        upsert = "code",
        transient_input(
            type = "String",
            on = "create,update,delete,upsert",
            name = "reason",
            required = false
        ),
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "combined_transient_items",
        plural = "CombinedTransientItems",
        auth = "none",
        upsert = "code",
        transient_input(
            type = "String",
            on = "create,update,delete,upsert",
            name = "reason",
            required = false
        ),
        default_sort = "id ASC"
    )
)]
struct CombinedTransientItem {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[unique]
    #[filterable(type = "string")]
    code: String,
    label: String,
}

/// Plain versioned entity without `transient_input` or
/// `delete_expected_version`, proving non-breaking default SDL.
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "plain_versioned_records",
        plural = "PlainVersionedRecords",
        auth = "none",
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "plain_versioned_records",
        plural = "PlainVersionedRecords",
        auth = "none",
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "plain_versioned_records",
        plural = "PlainVersionedRecords",
        auth = "none",
        default_sort = "id ASC"
    )
)]
struct PlainVersionedRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    label: String,
    #[graphql_orm(version = "managed", default = "0")]
    row_version: i64,
}

#[cfg(any(feature = "sqlite", feature = "postgres"))]
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "guarded_folders",
        plural = "GuardedFolders",
        auth = "none",
        dependent_deletes,
        delete_expected_version = "required",
        transient_input(
            type = "String",
            on = "delete,update",
            name = "reason",
            required = true
        ),
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "guarded_folders",
        plural = "GuardedFolders",
        auth = "none",
        dependent_deletes,
        delete_expected_version = "required",
        transient_input(
            type = "String",
            on = "delete,update",
            name = "reason",
            required = true
        ),
        default_sort = "id ASC"
    )
)]
struct GuardedFolder {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    name: String,
    #[graphql_orm(version = "managed", default = "0")]
    row_version: i64,
}

#[cfg(any(feature = "sqlite", feature = "postgres"))]
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "guarded_folder_items",
        plural = "GuardedFolderItems",
        auth = "none",
        dependent_deletes,
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "guarded_folder_items",
        plural = "GuardedFolderItems",
        auth = "none",
        dependent_deletes,
        default_sort = "id ASC"
    )
)]
struct GuardedFolderItem {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    folder_id: String,
    #[relation(
        target = "GuardedFolder",
        from = "folder_id",
        to = "id",
        on_delete = "cascade"
    )]
    #[graphql(skip)]
    #[serde(skip)]
    #[allow(dead_code)]
    folder: (),
}

async fn record_notification(
    ctx: &async_graphql::Context<'_>,
    _pool: &graphql_orm::DbPool,
    _entity: &AuditedSecretRecord,
    _event: ChangeAction,
) -> async_graphql::Result<()> {
    if let Some(probe) = ctx.data_opt::<Arc<Probe>>() {
        probe.notifications.fetch_add(1, Ordering::SeqCst);
    }
    Ok(())
}

#[cfg(feature = "sqlite")]
schema_roots! {
    backend: "sqlite",
    query_custom_ops: [],
    entities: [
        AuditedSecretRecord,
        HardDeleteAuditEntry,
        CombinedTransientItem,
        PlainVersionedRecord,
        GuardedFolder,
        GuardedFolderItem,
    ],
}
#[cfg(feature = "postgres")]
schema_roots! {
    backend: "postgres",
    query_custom_ops: [],
    entities: [
        AuditedSecretRecord,
        HardDeleteAuditEntry,
        CombinedTransientItem,
        PlainVersionedRecord,
        GuardedFolder,
        GuardedFolderItem,
    ],
}
#[cfg(feature = "_mssql")]
schema_roots! {
    backend: "mssql",
    schema_policy: "external_writable",
    generated_mutations: "allowlist",
    generated_mutation_allowlist: [
        AuditedSecretRecord,
        HardDeleteAuditEntry,
        CombinedTransientItem,
        PlainVersionedRecord,
    ],
    query_custom_ops: [],
    entities: [
        AuditedSecretRecord,
        HardDeleteAuditEntry,
        CombinedTransientItem,
        PlainVersionedRecord,
    ],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FailureMode {
    None,
    RefuseTransform,
    RefuseBeforeHook,
    RefuseAfterHook,
    BumpVersionInBeforeHook,
}

type HookCall = (MutationPhase, ChangeAction, &'static str, Option<String>);

#[derive(Default)]
struct Probe {
    transforms: Mutex<Vec<String>>,
    hooks: Mutex<Vec<HookCall>>,
    event_dumps: Mutex<Vec<String>>,
    notifications: AtomicUsize,
    deferred_ran: AtomicBool,
}

impl Probe {
    fn clear(&self) {
        self.transforms.lock().unwrap().clear();
        self.hooks.lock().unwrap().clear();
        self.event_dumps.lock().unwrap().clear();
        self.notifications.store(0, Ordering::SeqCst);
        self.deferred_ran.store(false, Ordering::SeqCst);
    }
}

struct AuditTransform(Arc<Probe>);

impl WriteInputTransform for AuditTransform {
    fn before_create_with_context<'a>(
        &'a self,
        write_ctx: &'a mut WriteInputContext<'_, '_>,
        input: &'a mut (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            if write_ctx.origin() != WriteOrigin::GraphqlMutation {
                return Ok(());
            }
            if write_ctx
                .graphql_ctx()
                .and_then(|ctx| ctx.data_opt::<FailureMode>())
                == Some(&FailureMode::RefuseTransform)
            {
                return Err(OrmPublicError::with_message(
                    OrmErrorCode::InvalidInput,
                    "transform refused create",
                )
                .into_graphql_error());
            }
            if let Some(record) = input.downcast_mut::<CreateAuditedSecretRecordInput>() {
                let audit = write_ctx
                    .transient_input::<MutationAuditInput>()
                    .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InvalidInput))?;
                self.0
                    .transforms
                    .lock()
                    .unwrap()
                    .push(format!("create:{}", audit.reason));
                let secret = audit.plaintext_secret.as_deref().unwrap_or("none");
                record.sealed_secret = format!("sealed:len={}", secret.len());
            } else if let Some(item) = input.downcast_mut::<CreateCombinedTransientItemInput>() {
                let reason = write_ctx
                    .transient_input::<String>()
                    .cloned()
                    .unwrap_or_else(|| "<none>".to_owned());
                self.0
                    .transforms
                    .lock()
                    .unwrap()
                    .push(format!("create_item={reason}"));
                let _ = item;
            }
            Ok(())
        })
    }

    fn before_update_with_context<'a>(
        &'a self,
        write_ctx: &'a mut WriteInputContext<'_, '_>,
        _existing: Option<&'a (dyn Any + Send + Sync)>,
        input: &'a mut (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            if write_ctx.origin() != WriteOrigin::GraphqlMutation {
                return Ok(());
            }
            if write_ctx
                .graphql_ctx()
                .and_then(|ctx| ctx.data_opt::<FailureMode>())
                == Some(&FailureMode::RefuseTransform)
            {
                return Err(OrmPublicError::with_message(
                    OrmErrorCode::InvalidInput,
                    "transform refused update",
                )
                .into_graphql_error());
            }
            if let Some(record) = input.downcast_mut::<UpdateAuditedSecretRecordInput>() {
                let audit = write_ctx
                    .transient_input::<MutationAuditInput>()
                    .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InvalidInput))?;
                self.0
                    .transforms
                    .lock()
                    .unwrap()
                    .push(format!("update:{}", audit.reason));
                if let Some(secret) = &audit.plaintext_secret {
                    record.sealed_secret = Some(format!("sealed:len={}", secret.len()));
                }
            } else if input
                .downcast_mut::<UpdateCombinedTransientItemInput>()
                .is_some()
            {
                let reason = write_ctx
                    .transient_input::<String>()
                    .cloned()
                    .unwrap_or_else(|| "<none>".to_owned());
                self.0
                    .transforms
                    .lock()
                    .unwrap()
                    .push(format!("update_item={reason}"));
            } else {
                #[cfg(any(feature = "sqlite", feature = "postgres"))]
                if input.downcast_mut::<UpdateGuardedFolderInput>().is_some() {
                    let reason = write_ctx
                        .transient_input::<String>()
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InvalidInput))?;
                    self.0
                        .transforms
                        .lock()
                        .unwrap()
                        .push(format!("update_folder={reason}"));
                }
            }
            Ok(())
        })
    }

    fn before_upsert_with_context<'a>(
        &'a self,
        write_ctx: &'a mut WriteInputContext<'_, '_>,
        input: &'a mut (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            if write_ctx.origin() != WriteOrigin::GraphqlMutation {
                return Ok(());
            }
            if input
                .downcast_mut::<CreateCombinedTransientItemInput>()
                .is_some()
            {
                let reason = write_ctx
                    .transient_input::<String>()
                    .cloned()
                    .unwrap_or_else(|| "<none>".to_owned());
                self.0
                    .transforms
                    .lock()
                    .unwrap()
                    .push(format!("upsert_item={reason}"));
            }
            Ok(())
        })
    }
}

struct AuditHook(Arc<Probe>);

impl MutationHook for AuditHook {
    fn on_mutation<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        hook_ctx: &'a mut MutationContext<'_>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            if ctx.is_none() || event.entity_name == "HardDeleteAuditEntry" {
                return Ok(());
            }
            let mode = ctx
                .and_then(|ctx| ctx.data_opt::<FailureMode>())
                .copied()
                .unwrap_or(FailureMode::None);

            // Capture full MutationEvent payload to verify zero leaks.
            self.0.event_dumps.lock().unwrap().push(format!(
                "id={} changes={:?} before={:?} after={:?}",
                event.id,
                event.changes,
                event.before_state.as_ref().map(EntityState::as_json),
                event.after_state.as_ref().map(EntityState::as_json),
            ));

            let transient_summary = if event.entity_name == "AuditedSecretRecord" {
                let audit = hook_ctx
                    .transient_input::<MutationAuditInput>()
                    .cloned()
                    .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InvalidInput))?;
                Some(audit.reason)
            } else {
                hook_ctx.transient_input::<String>().cloned()
            };

            self.0.hooks.lock().unwrap().push((
                event.phase.clone(),
                event.action,
                event.entity_name,
                transient_summary.clone(),
            ));

            if event.phase == MutationPhase::Before && mode == FailureMode::RefuseBeforeHook {
                return Err(OrmPublicError::with_message(
                    OrmErrorCode::Forbidden,
                    "before hook refused",
                )
                .into_graphql_error());
            }
            if event.phase == MutationPhase::After && mode == FailureMode::RefuseAfterHook {
                return Err(OrmPublicError::with_message(
                    OrmErrorCode::Forbidden,
                    "after hook refused",
                )
                .into_graphql_error());
            }
            if event.phase == MutationPhase::Before
                && event.action == ChangeAction::Deleted
                && event.entity_name == "AuditedSecretRecord"
                && mode == FailureMode::BumpVersionInBeforeHook
            {
                // Simulate concurrent version advance before DELETE executes.
                hook_ctx
                    .execute(
                        "UPDATE audited_secret_records SET row_version = row_version + 1 WHERE id = ?",
                        &[graphql_orm::graphql::orm::SqlValue::String(event.id.clone())],
                    )
                    .await
                    .map_err(graphql_orm::graphql::errors::graphql_error_from_sqlx)?;
            }
            if event.phase == MutationPhase::After
                && event.action == ChangeAction::Deleted
                && event.entity_name == "AuditedSecretRecord"
            {
                let reason = transient_summary.unwrap_or_default();
                HardDeleteAuditEntry::insert_in_mutation_context(
                    hook_ctx,
                    CreateHardDeleteAuditEntryInput {
                        id: format!("audit-{}", event.id),
                        target_id: event.id.clone(),
                        reason,
                    },
                )
                .await
                .map_err(graphql_orm::graphql::errors::graphql_error_from_sqlx)?;
                let probe = Arc::clone(&self.0);
                hook_ctx.defer(move |_db| async move {
                    probe.deferred_ran.store(true, Ordering::SeqCst);
                    Ok::<_, graphql_orm::sqlx::Error>(())
                });
            }
            Ok(())
        })
    }
}

#[derive(Clone, Default)]
struct RenderedDocuments(Arc<Mutex<Vec<String>>>);

struct RenderDocuments;

impl ExtensionFactory for RenderDocuments {
    fn create(&self) -> Arc<dyn Extension> {
        Arc::new(RenderDocumentsExtension)
    }
}

struct RenderDocumentsExtension;

#[async_graphql::async_trait::async_trait]
impl Extension for RenderDocumentsExtension {
    async fn parse_query(
        &self,
        ctx: &ExtensionContext<'_>,
        query: &str,
        variables: &Variables,
        next: NextParseQuery<'_>,
    ) -> ServerResult<ExecutableDocument> {
        let document = next.run(ctx, query, variables).await?;
        if let Ok(rendered) = ctx.data::<RenderedDocuments>() {
            rendered
                .0
                .lock()
                .unwrap()
                .push(ctx.stringify_execute_doc(&document, variables));
        }
        Ok(document)
    }
}

fn root_arguments<'a>(sdl: &'a str, field: &str) -> Option<&'a str> {
    let start = sdl
        .lines()
        .find(|line| line.trim_start().starts_with(&format!("{field}(")))
        .map(|line| line.as_ptr() as usize - sdl.as_ptr() as usize)?;
    let rest = &sdl[start..];
    let end = rest.find("): ")?;
    Some(&rest[..end])
}

fn error_code(response: &async_graphql::Response) -> Option<String> {
    response
        .errors
        .first()
        .and_then(|error| error.extensions.as_ref())
        .and_then(|extensions| extensions.get("code"))
        .map(|code| code.to_string().trim_matches('"').to_owned())
}

#[cfg(feature = "sqlite")]
async fn setup_sqlite(probe: &Arc<Probe>) -> Result<Database, Box<dyn std::error::Error>> {
    let db = Database::connect_sqlite("sqlite::memory:")
        .await?
        .with_schema_policy(SchemaPolicy::Managed);
    #[cfg(feature = "change-journal")]
    let db = db.with_change_journal();
    let mut db = db;
    let entities = [
        AuditedSecretRecord::metadata(),
        HardDeleteAuditEntry::metadata(),
        CombinedTransientItem::metadata(),
        PlainVersionedRecord::metadata(),
        GuardedFolder::metadata(),
        GuardedFolderItem::metadata(),
    ];
    let plan = db
        .schema()
        .plan_migration_to_entities("001", "init", &entities)
        .await?;
    db.schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await?;
    #[cfg(feature = "change-journal")]
    {
        db.ensure_change_journal_recorder(&entities).await?;
    }
    db.set_write_input_transform(AuditTransform(Arc::clone(probe)));
    db.set_mutation_hook(AuditHook(Arc::clone(probe)));
    Ok(db)
}

#[cfg(feature = "sqlite")]
fn build_schema(db: Database) -> AppSchema {
    let deletes = StaticDependentDeletes::new(RuntimeDependentLimits::default())
        .register::<GuardedFolder>()
        .expect("register GuardedFolder")
        .register::<GuardedFolderItem>()
        .expect("register GuardedFolderItem");
    schema_builder(db)
        .data(deletes)
        .extension(RenderDocuments)
        .finish()
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sdl_catalog_and_runtime_ir_reflect_transient_inputs_and_delete_expected_version()
-> TestResult {
    let probe = Arc::new(Probe::default());
    let db = setup_sqlite(&probe).await?;
    let sdl = build_schema(db).sdl();

    let expected_arg = a("expectedVersion");
    let audit_arg = a("audit");
    let reason_arg = a("reason");

    // AuditedSecretRecord: transient_input on create/update/delete + delete_expected_version = "required"
    let create_args = root_arguments(&sdl, r("createAuditedSecretRecord")).ok_or("create root")?;
    assert!(
        create_args.contains(&format!("{audit_arg}: MutationAuditInput!"))
            && create_args.contains("@transientInput"),
        "{create_args}"
    );
    let update_args = root_arguments(&sdl, r("updateAuditedSecretRecord")).ok_or("update root")?;
    assert!(
        update_args.contains(&format!("{audit_arg}: MutationAuditInput!"))
            && update_args.contains("@transientInput")
            && update_args.contains(&format!("{expected_arg}: Int"))
            && !update_args.contains(&format!("{expected_arg}: Int!")),
        "update should keep optional expectedVersion and carry required audit: {update_args}"
    );
    let delete_args = root_arguments(&sdl, r("deleteAuditedSecretRecord")).ok_or("delete root")?;
    assert!(
        delete_args.contains(&format!("{expected_arg}: Int!"))
            && delete_args.contains(&format!("{audit_arg}: MutationAuditInput!"))
            && delete_args.contains("@transientInput"),
        "delete should require expectedVersion and carry required audit: {delete_args}"
    );
    assert!(!sdl.contains(r("deleteAuditedSecretRecords")));

    // CombinedTransientItem: optional scalar String transient_input on create/update/delete/upsert
    for field in [
        r("createCombinedTransientItem"),
        r("updateCombinedTransientItem"),
        r("deleteCombinedTransientItem"),
        r("upsertCombinedTransientItem"),
    ] {
        let args = root_arguments(&sdl, field).ok_or(field)?;
        assert!(
            args.contains(&format!("{reason_arg}: String"))
                && !args.contains(&format!("{reason_arg}: String!"))
                && args.contains("@transientInput"),
            "{field}: {args}"
        );
    }
    for bulk in [
        r("updateCombinedTransientItems"),
        r("deleteCombinedTransientItems"),
    ] {
        let args = root_arguments(&sdl, bulk).ok_or(bulk)?;
        assert!(!args.contains("@transientInput"), "{bulk}: {args}");
    }

    // PlainVersionedRecord: unchanged optional expectedVersion and zero @transientInput
    let plain_delete =
        root_arguments(&sdl, r("deletePlainVersionedRecord")).ok_or("plain delete")?;
    assert!(
        plain_delete.contains(&format!("{expected_arg}: Int"))
            && !plain_delete.contains(&format!("{expected_arg}: Int!"))
            && !plain_delete.contains("@transientInput"),
        "{plain_delete}"
    );

    // Operation catalog records declared types (not BoundedTransientInput) and non-null expectedVersion.
    let catalog = graphql_orm_operation_catalog();
    let delete_op = catalog
        .operations()
        .iter()
        .find(|op| op.field_name() == r("deleteAuditedSecretRecord"))
        .ok_or("delete operation in catalog")?;
    assert_eq!(
        delete_op.category(),
        GeneratedGraphqlOperationCategory::Delete
    );
    let ev_desc = delete_op
        .arguments()
        .iter()
        .find(|arg| arg.graphql_name() == expected_arg)
        .ok_or("expectedVersion in catalog")?;
    assert_eq!(
        (ev_desc.graphql_type(), ev_desc.rust_type()),
        ("Int!", "i64")
    );
    let audit_desc = delete_op
        .arguments()
        .iter()
        .find(|arg| arg.graphql_name() == audit_arg)
        .ok_or("audit in catalog")?;
    assert_eq!(
        (audit_desc.graphql_type(), audit_desc.rust_type()),
        ("MutationAuditInput!", "MutationAuditInput")
    );

    // Runtime IR fails closed on entities declaring delete_expected_version = "required".
    use graphql_orm::graphql::orm::RuntimeSchema;
    const DELETE_GUARD_MSG: &str = "delete_expected_version is not represented in the runtime IR";
    let has_delete_guard =
        |result: Result<RuntimeSchema, graphql_orm::graphql::orm::RuntimeSchemaDiagnostics>| {
            result.err().is_some_and(|diagnostics| {
                diagnostics
                    .diagnostics()
                    .iter()
                    .any(|d| d.message.contains(DELETE_GUARD_MSG))
            })
        };
    assert!(has_delete_guard(RuntimeSchema::from_static_entities(&[
        AuditedSecretRecord::metadata()
    ])));
    assert!(has_delete_guard(
        RuntimeSchema::from_static_entities_for_repository(&[AuditedSecretRecord::metadata()])
    ));
    let mut copy = AuditedSecretRecord::metadata().clone();
    copy.entity_name = "AuditedSecretRecordCopy";
    assert!(has_delete_guard(RuntimeSchema::from_static_entities(&[
        &copy
    ])));
    assert!(!has_delete_guard(RuntimeSchema::from_static_entities(&[
        PlainVersionedRecord::metadata()
    ])));
    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn create_update_and_audited_hard_delete_deliver_and_redact_transient_inputs() -> TestResult {
    const SECRET_CREATE: &str = "ephemeral-secret-create-9f2c";
    const SECRET_UPDATE: &str = "ephemeral-secret-update-7a4b";
    const REASON_CREATE: &str = "initial-provisioning-reason";
    const REASON_UPDATE: &str = "key-rotation-reason";
    const REASON_DELETE: &str = "gdpr-erasure-ticket-42";

    let probe = Arc::new(Probe::default());
    let db = setup_sqlite(&probe).await?;
    let schema = build_schema(db.clone());
    let rendered = RenderedDocuments::default();
    let mut events = db
        .ensure_event_sender::<AuditedSecretRecordChangedEvent>()
        .subscribe();

    let run = |query: String, variables: Value, mode: FailureMode| {
        let schema = schema.clone();
        let probe = Arc::clone(&probe);
        let rendered = rendered.clone();
        async move {
            schema
                .execute(
                    Request::new(query)
                        .variables(Variables::from_json(variables))
                        .data(probe)
                        .data(rendered)
                        .data(mode),
                )
                .await
        }
    };

    // 1. Create with transient input (variable) -> transform seals secret, Before & After see audit.
    let create_q = format!(
        "mutation($audit: MutationAuditInput!) {{ {}({}: {{ {}: \"rec-1\", {}: \"First\" }}, {}: $audit) {{ {} {} {{ {} {} }} }} }}",
        r("createAuditedSecretRecord"),
        a("input"),
        f("id"),
        f("title"),
        a("audit"),
        f("success"),
        f("auditedSecretRecord"),
        f("sealedSecret"),
        f("rowVersion"),
    );
    let resp = run(
        create_q.clone(),
        json!({ "audit": { "reason": REASON_CREATE, "plaintextSecret": SECRET_CREATE } }),
        FailureMode::None,
    )
    .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    let data = resp.data.into_json()?;
    assert_eq!(
        data[r("createAuditedSecretRecord")][f("success")],
        json!(true)
    );
    assert_eq!(
        data[r("createAuditedSecretRecord")][f("auditedSecretRecord")][f("sealedSecret")],
        json!(format!("sealed:len={}", SECRET_CREATE.len()))
    );
    assert_eq!(
        data[r("createAuditedSecretRecord")][f("auditedSecretRecord")][f("rowVersion")],
        json!(0)
    );
    assert_eq!(
        *probe.transforms.lock().unwrap(),
        vec![format!("create:{REASON_CREATE}")]
    );
    assert_eq!(
        *probe.hooks.lock().unwrap(),
        vec![
            (
                MutationPhase::Before,
                ChangeAction::Created,
                "AuditedSecretRecord",
                Some(REASON_CREATE.to_owned()),
            ),
            (
                MutationPhase::After,
                ChangeAction::Created,
                "AuditedSecretRecord",
                Some(REASON_CREATE.to_owned()),
            ),
        ]
    );
    assert_eq!(probe.notifications.load(Ordering::SeqCst), 1);

    // Check rendered doc redaction, MutationEvent redaction, and Changed event redaction.
    {
        let docs = rendered.0.lock().unwrap();
        assert!(docs.last().unwrap().contains("<secret>"), "{docs:?}");
        assert!(!docs.last().unwrap().contains(SECRET_CREATE));
        assert!(!docs.last().unwrap().contains(REASON_CREATE));
    }
    for dump in probe.event_dumps.lock().unwrap().iter() {
        assert!(
            !dump.contains(SECRET_CREATE),
            "secret leaked in MutationEvent: {dump}"
        );
        assert!(
            !dump.contains(REASON_CREATE),
            "transient reason leaked in MutationEvent: {dump}"
        );
        assert!(
            !dump.contains("sealed:len="),
            "sensitive column leaked in MutationEvent: {dump}"
        );
    }
    let created_evt = events.try_recv()?;
    let evt_json = serde_json::to_string(&created_evt)?;
    assert!(!evt_json.contains(SECRET_CREATE));
    assert!(!evt_json.contains(REASON_CREATE));

    // 2. Update with transient input -> advances version 0 -> 1, seals new secret.
    probe.clear();
    let update_q = format!(
        "mutation($audit: MutationAuditInput!) {{ {}({}: \"rec-1\", {}: {{ {}: \"Second\" }}, {}: $audit) {{ {} {} {{ {} {} }} }} }}",
        r("updateAuditedSecretRecord"),
        a("id"),
        a("input"),
        f("title"),
        a("audit"),
        f("success"),
        f("auditedSecretRecord"),
        f("sealedSecret"),
        f("rowVersion"),
    );
    let resp = run(
        update_q.clone(),
        json!({ "audit": { "reason": REASON_UPDATE, "plaintextSecret": SECRET_UPDATE } }),
        FailureMode::None,
    )
    .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    let data = resp.data.into_json()?;
    assert_eq!(
        data[r("updateAuditedSecretRecord")][f("auditedSecretRecord")][f("rowVersion")],
        json!(1)
    );
    assert_eq!(
        data[r("updateAuditedSecretRecord")][f("auditedSecretRecord")][f("sealedSecret")],
        json!(format!("sealed:len={}", SECRET_UPDATE.len()))
    );
    assert_eq!(
        *probe.transforms.lock().unwrap(),
        vec![format!("update:{REASON_UPDATE}")]
    );
    assert_eq!(
        *probe.hooks.lock().unwrap(),
        vec![
            (
                MutationPhase::Before,
                ChangeAction::Updated,
                "AuditedSecretRecord",
                Some(REASON_UPDATE.to_owned()),
            ),
            (
                MutationPhase::After,
                ChangeAction::Updated,
                "AuditedSecretRecord",
                Some(REASON_UPDATE.to_owned()),
            ),
        ]
    );
    for dump in probe.event_dumps.lock().unwrap().iter() {
        assert!(!dump.contains(SECRET_UPDATE));
        assert!(!dump.contains(REASON_UPDATE));
        assert!(!dump.contains("sealed:len="));
    }
    let _ = events.try_recv()?;

    // 3. Refusal on create/update leaves no row changes and no leaked transient state.
    probe.clear();
    for mode in [
        FailureMode::RefuseTransform,
        FailureMode::RefuseBeforeHook,
        FailureMode::RefuseAfterHook,
    ] {
        let resp = run(
            create_q.clone(),
            json!({ "audit": { "reason": "rollback-create", "plaintextSecret": "top-secret-rb" } }),
            mode,
        )
        .await;
        assert!(!resp.errors.is_empty(), "expected error for create");
        assert!(
            AuditedSecretRecord::find_by_id(&db, &"rec-1".to_owned())
                .await?
                .is_some()
        );
        assert!(events.try_recv().is_err());

        let resp = run(
            update_q.clone(),
            json!({ "audit": { "reason": "rollback-update", "plaintextSecret": "top-secret-rb2" } }),
            mode,
        )
        .await;
        assert!(!resp.errors.is_empty(), "expected error for update");
        let still = AuditedSecretRecord::find_by_id(&db, &"rec-1".to_owned())
            .await?
            .expect("row intact");
        assert_eq!(still.row_version, 1);
        assert_eq!(still.title, "Second");
        assert!(events.try_recv().is_err());
    }

    // 4. Size bounds, coercion error redaction, and variable default refusal across create/update/delete.
    const LEAK: &str = "must-never-appear-in-error-8c1e";
    let oversize = "x".repeat(600);
    let delete_q = format!(
        "mutation($ev: Int!, $audit: MutationAuditInput!) {{ {}({}: \"rec-1\", {}: $ev, {}: $audit) {{ {} {} {} }} }}",
        r("deleteAuditedSecretRecord"),
        a("id"),
        a("expectedVersion"),
        a("audit"),
        f("success"),
        f("error"),
        f("errorCode"),
    );
    for (label, query, vars) in [
        (
            "create oversize",
            create_q.clone(),
            json!({ "audit": { "reason": oversize } }),
        ),
        (
            "update oversize",
            update_q.clone(),
            json!({ "audit": { "reason": oversize } }),
        ),
        (
            "delete oversize",
            delete_q.clone(),
            json!({ "ev": 1, "audit": { "reason": oversize } }),
        ),
        (
            "delete nodes",
            delete_q.clone(),
            json!({ "ev": 1, "audit": { "reason": "ok", "tags": vec![1; 20] } }),
        ),
    ] {
        let resp = run(query, vars, FailureMode::None).await;
        assert_eq!(resp.errors.len(), 1, "{label}");
        assert!(
            resp.errors[0]
                .message
                .contains("transient input exceeds its size limit"),
            "{label}: {:?}",
            resp.errors
        );
        assert!(
            !serde_json::to_string(&resp)?.contains(&oversize),
            "{label}"
        );
    }
    let bad_coercion = run(
        delete_q.clone(),
        json!({ "ev": 1, "audit": { "reason": "ok", "tags": [LEAK] } }),
        FailureMode::None,
    )
    .await;
    assert_eq!(bad_coercion.errors.len(), 1);
    assert_eq!(
        bad_coercion.errors[0].message,
        "transient input is not a valid value"
    );
    assert!(!serde_json::to_string(&bad_coercion)?.contains(LEAK));

    for (label, query) in [
        (
            "create default",
            create_q.replace(
                "$audit: MutationAuditInput!",
                &format!("$audit: MutationAuditInput! = {{ reason: \"{LEAK}\" }}"),
            ),
        ),
        (
            "update default",
            update_q.replace(
                "$audit: MutationAuditInput!",
                &format!("$audit: MutationAuditInput! = {{ reason: \"{LEAK}\" }}"),
            ),
        ),
        (
            "delete default",
            delete_q.replace(
                "$audit: MutationAuditInput!",
                &format!("$audit: MutationAuditInput! = {{ reason: \"{LEAK}\" }}"),
            ),
        ),
    ] {
        let resp = run(query, json!({ "ev": 1 }), FailureMode::None).await;
        assert_eq!(
            error_code(&resp).as_deref(),
            Some("INVALID_INPUT"),
            "{label}: {:?}",
            resp.errors
        );
        assert!(!serde_json::to_string(&resp)?.contains(LEAK), "{label}");
    }

    // 5. delete_expected_version = "required": omitted/null fails validation.
    let omitted_ev = format!(
        "mutation {{ {}({}: \"rec-1\", {}: {{ reason: \"x\" }}) {{ {} }} }}",
        r("deleteAuditedSecretRecord"),
        a("id"),
        a("audit"),
        f("success"),
    );
    let resp = run(omitted_ev, json!({}), FailureMode::None).await;
    assert!(
        !resp.errors.is_empty(),
        "omitted expectedVersion must fail validation"
    );

    let null_ev = format!(
        "mutation {{ {}({}: \"rec-1\", {}: null, {}: {{ reason: \"x\" }}) {{ {} }} }}",
        r("deleteAuditedSecretRecord"),
        a("id"),
        a("expectedVersion"),
        a("audit"),
        f("success"),
    );
    let resp = run(null_ev, json!({}), FailureMode::None).await;
    assert!(
        !resp.errors.is_empty(),
        "null expectedVersion must fail validation"
    );

    // 6. Missing row -> NotFound (zero hooks, zero notifications, zero events).
    probe.clear();
    let missing_q = format!(
        "mutation($ev: Int!, $audit: MutationAuditInput!) {{ {}({}: \"does-not-exist\", {}: $ev, {}: $audit) {{ {} {} }} }}",
        r("deleteAuditedSecretRecord"),
        a("id"),
        a("expectedVersion"),
        a("audit"),
        f("success"),
        f("errorCode"),
    );
    let resp = run(
        missing_q,
        json!({ "ev": 0, "audit": { "reason": "missing-check" } }),
        FailureMode::None,
    )
    .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    let data = resp.data.into_json()?;
    assert_eq!(
        data[r("deleteAuditedSecretRecord")][f("success")],
        json!(false)
    );
    assert_eq!(
        data[r("deleteAuditedSecretRecord")][f("errorCode")],
        json!("NOT_FOUND")
    );
    assert!(probe.hooks.lock().unwrap().is_empty());
    assert_eq!(probe.notifications.load(Ordering::SeqCst), 0);
    assert!(events.try_recv().is_err());

    // 7. Stale expectedVersion -> CONFLICT, row intact, zero hooks, zero audit, zero notifications, zero events.
    probe.clear();
    let resp = run(
        delete_q.clone(),
        json!({ "ev": 0, "audit": { "reason": "stale-delete" } }),
        FailureMode::None,
    )
    .await;
    assert_eq!(
        error_code(&resp).as_deref(),
        Some("CONFLICT"),
        "{:?}",
        resp.errors
    );
    assert!(probe.hooks.lock().unwrap().is_empty());
    assert_eq!(probe.notifications.load(Ordering::SeqCst), 0);
    assert!(events.try_recv().is_err());
    assert!(
        AuditedSecretRecord::find_by_id(&db, &"rec-1".to_owned())
            .await?
            .is_some()
    );
    assert!(
        HardDeleteAuditEntry::query(db.pool())
            .fetch_all()
            .await?
            .is_empty()
    );

    // 8. Concurrent version advance inside Before hook -> atomic WHERE pk = ? AND row_version = 1 rejects delete!
    probe.clear();
    let resp = run(
        delete_q.clone(),
        json!({ "ev": 1, "audit": { "reason": "raced-delete" } }),
        FailureMode::BumpVersionInBeforeHook,
    )
    .await;
    assert!(
        !resp.errors.is_empty(),
        "atomic version check must reject raced delete"
    );
    assert_eq!(
        probe.hooks.lock().unwrap().len(),
        1,
        "only Before ran; After must not run"
    );
    assert_eq!(probe.notifications.load(Ordering::SeqCst), 0);
    assert!(events.try_recv().is_err());
    let still = AuditedSecretRecord::find_by_id(&db, &"rec-1".to_owned())
        .await?
        .expect("row intact after rolled-back race");
    assert_eq!(still.row_version, 1, "Before-hook bump rolled back cleanly");
    assert!(
        HardDeleteAuditEntry::query(db.pool())
            .fetch_all()
            .await?
            .is_empty()
    );

    // 9. Matching expectedVersion + audit -> succeeds, writes transactional audit entry, emits event, runs deferred action.
    probe.clear();
    let resp = run(
        delete_q.clone(),
        json!({ "ev": 1, "audit": { "reason": REASON_DELETE } }),
        FailureMode::None,
    )
    .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    let data = resp.data.into_json()?;
    assert_eq!(
        data[r("deleteAuditedSecretRecord")][f("success")],
        json!(true)
    );
    assert!(
        AuditedSecretRecord::find_by_id(&db, &"rec-1".to_owned())
            .await?
            .is_none()
    );
    assert_eq!(
        *probe.hooks.lock().unwrap(),
        vec![
            (
                MutationPhase::Before,
                ChangeAction::Deleted,
                "AuditedSecretRecord",
                Some(REASON_DELETE.to_owned()),
            ),
            (
                MutationPhase::After,
                ChangeAction::Deleted,
                "AuditedSecretRecord",
                Some(REASON_DELETE.to_owned()),
            ),
        ]
    );
    assert_eq!(probe.notifications.load(Ordering::SeqCst), 1);
    assert!(probe.deferred_ran.load(Ordering::SeqCst));
    let audits = HardDeleteAuditEntry::query(db.pool()).fetch_all().await?;
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].target_id, "rec-1");
    assert_eq!(audits[0].reason, REASON_DELETE);
    let del_evt = events.try_recv()?;
    assert_eq!(del_evt.action, ChangeAction::Deleted);
    assert!(!serde_json::to_string(&del_evt)?.contains(REASON_DELETE));

    #[cfg(feature = "change-journal")]
    {
        let changes = db
            .export_changes(graphql_orm::graphql::orm::ChangeWindow {
                after_sequence: None,
                until: i64::MAX,
            })
            .await?;
        let serialized = format!("{changes:?}");
        assert!(!changes.is_empty());
        assert!(!serialized.contains(SECRET_CREATE));
        assert!(!serialized.contains(SECRET_UPDATE));
        assert!(!serialized.contains(REASON_CREATE));
        assert!(!serialized.contains(REASON_UPDATE));
        assert!(!serialized.contains(REASON_DELETE));
    }

    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn combined_all_four_mutations_support_optional_scalar_transient_input() -> TestResult {
    let probe = Arc::new(Probe::default());
    let db = setup_sqlite(&probe).await?;
    let schema = build_schema(db.clone());

    let run = |query: String| {
        let schema = schema.clone();
        let probe = Arc::clone(&probe);
        async move { schema.execute(Request::new(query).data(probe)).await }
    };

    // Create WITHOUT optional reason
    let resp = run(format!(
        "mutation {{ {}({}: {{ {}: \"c1\", {}: \"k1\", {}: \"v1\" }}) {{ {} }} }}",
        r("createCombinedTransientItem"),
        a("input"),
        f("id"),
        f("code"),
        f("label"),
        f("success"),
    ))
    .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    assert_eq!(
        *probe.transforms.lock().unwrap(),
        vec!["create_item=<none>"]
    );
    assert_eq!(probe.hooks.lock().unwrap()[0].3, None);

    // Create WITH reason
    probe.clear();
    let resp = run(format!(
        "mutation {{ {}({}: {{ {}: \"c2\", {}: \"k2\", {}: \"v2\" }}, {}: \"seed-create\") {{ {} }} }}",
        r("createCombinedTransientItem"),
        a("input"),
        f("id"),
        f("code"),
        f("label"),
        a("reason"),
        f("success"),
    ))
    .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    assert_eq!(
        *probe.transforms.lock().unwrap(),
        vec!["create_item=seed-create"]
    );
    assert_eq!(
        probe.hooks.lock().unwrap()[0].3.as_deref(),
        Some("seed-create")
    );

    // Update WITH reason
    probe.clear();
    let resp = run(format!(
        "mutation {{ {}({}: \"c2\", {}: {{ {}: \"v2b\" }}, {}: \"patch-update\") {{ {} }} }}",
        r("updateCombinedTransientItem"),
        a("id"),
        a("input"),
        f("label"),
        a("reason"),
        f("success"),
    ))
    .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    assert_eq!(
        *probe.transforms.lock().unwrap(),
        vec!["update_item=patch-update"]
    );
    assert_eq!(
        probe.hooks.lock().unwrap()[0].3.as_deref(),
        Some("patch-update")
    );

    // Upsert WITH reason
    probe.clear();
    let resp = run(format!(
        "mutation {{ {}({}: {{ {}: \"c2\", {}: \"k2\", {}: \"v2c\" }}, {}: \"sync-upsert\") {{ {} }} }}",
        r("upsertCombinedTransientItem"),
        a("input"),
        f("id"),
        f("code"),
        f("label"),
        a("reason"),
        f("success"),
    ))
    .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    assert_eq!(
        *probe.transforms.lock().unwrap(),
        vec!["upsert_item=sync-upsert"]
    );
    assert_eq!(
        probe.hooks.lock().unwrap()[0].3.as_deref(),
        Some("sync-upsert")
    );

    // Delete WITHOUT reason (c1) and WITH reason (c2)
    probe.clear();
    let resp = run(format!(
        "mutation {{ {}({}: \"c1\") {{ {} }} }}",
        r("deleteCombinedTransientItem"),
        a("id"),
        f("success"),
    ))
    .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    assert_eq!(probe.hooks.lock().unwrap()[0].3, None);

    probe.clear();
    let resp = run(format!(
        "mutation {{ {}({}: \"c2\", {}: \"final-delete\") {{ {} }} }}",
        r("deleteCombinedTransientItem"),
        a("id"),
        a("reason"),
        f("success"),
    ))
    .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    assert_eq!(
        probe.hooks.lock().unwrap()[0].3.as_deref(),
        Some("final-delete")
    );
    assert!(
        CombinedTransientItem::query(db.pool())
            .fetch_all()
            .await?
            .is_empty()
    );
    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn dependent_delete_enforces_required_expected_version_and_delivers_transient_input()
-> TestResult {
    let probe = Arc::new(Probe::default());
    let db = setup_sqlite(&probe).await?;
    let schema = build_schema(db.clone());
    let mut folder_events = db
        .ensure_event_sender::<GuardedFolderChangedEvent>()
        .subscribe();

    GuardedFolder::insert(
        &db,
        CreateGuardedFolderInput {
            id: "f-1".to_owned(),
            name: "Initial".to_owned(),
        },
    )
    .await?;
    GuardedFolderItem::insert(
        &db,
        CreateGuardedFolderItemInput {
            id: "fi-1".to_owned(),
            folder_id: "f-1".to_owned(),
        },
    )
    .await?;

    // Update dependent_deletes entity with transient input (advances row_version 0 -> 1).
    probe.clear();
    let resp = schema
        .execute(
            Request::new(format!(
                "mutation {{ {}({}: \"f-1\", {}: {{ {}: \"Renamed\" }}, {}: \"folder-rename\") {{ {} {} {{ {} }} }} }}",
                r("updateGuardedFolder"),
                a("id"),
                a("input"),
                f("name"),
                a("reason"),
                f("success"),
                f("guardedFolder"),
                f("rowVersion"),
            ))
            .data(Arc::clone(&probe)),
        )
        .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    assert_eq!(
        *probe.transforms.lock().unwrap(),
        vec!["update_folder=folder-rename"]
    );
    assert_eq!(
        probe.hooks.lock().unwrap()[0].3.as_deref(),
        Some("folder-rename")
    );
    while folder_events.try_recv().is_ok() {}

    // Stale expectedVersion = 0 on dependent delete -> CONFLICT; zero folder OR child deletion!
    probe.clear();
    let resp = schema
        .execute(
            Request::new(format!(
                "mutation {{ {}({}: \"f-1\", {}: 0, {}: \"stale-folder-delete\") {{ {} }} }}",
                r("deleteGuardedFolder"),
                a("id"),
                a("expectedVersion"),
                a("reason"),
                f("success"),
            ))
            .data(Arc::clone(&probe)),
        )
        .await;
    assert_eq!(
        error_code(&resp).as_deref(),
        Some("CONFLICT"),
        "{:?}",
        resp.errors
    );
    assert!(probe.hooks.lock().unwrap().is_empty());
    assert!(folder_events.try_recv().is_err());
    assert!(
        GuardedFolder::find_by_id(&db, &"f-1".to_owned())
            .await?
            .is_some()
    );
    assert_eq!(
        GuardedFolderItem::query(db.pool()).fetch_all().await?.len(),
        1
    );

    // Matching expectedVersion = 1 + reason -> deletes folder and cascades child atomically with transient input delivered!
    probe.clear();
    let resp = schema
        .execute(
            Request::new(format!(
                "mutation {{ {}({}: \"f-1\", {}: 1, {}: \"purge-folder\") {{ {} }} }}",
                r("deleteGuardedFolder"),
                a("id"),
                a("expectedVersion"),
                a("reason"),
                f("success"),
            ))
            .data(Arc::clone(&probe)),
        )
        .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    assert!(
        GuardedFolder::find_by_id(&db, &"f-1".to_owned())
            .await?
            .is_none()
    );
    assert!(
        GuardedFolderItem::query(db.pool())
            .fetch_all()
            .await?
            .is_empty()
    );
    assert!(
        probe
            .hooks
            .lock()
            .unwrap()
            .iter()
            .any(|(phase, action, entity, reason)| {
                *phase == MutationPhase::Before
                    && *action == ChangeAction::Deleted
                    && *entity == "GuardedFolder"
                    && reason.as_deref() == Some("purge-folder")
            })
    );
    assert!(
        probe
            .hooks
            .lock()
            .unwrap()
            .iter()
            .any(|(phase, action, entity, reason)| {
                *phase == MutationPhase::After
                    && *action == ChangeAction::Deleted
                    && *entity == "GuardedFolder"
                    && reason.as_deref() == Some("purge-folder")
            })
    );
    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn transient_delete_requires_generated_input_validation() -> TestResult {
    let probe = Arc::new(Probe::default());
    let db = setup_sqlite(&probe).await?;
    AuditedSecretRecord::insert(
        &db,
        CreateAuditedSecretRecordInput {
            id: "s-val".to_owned(),
            title: "Val".to_owned(),
            sealed_secret: "sealed".to_owned(),
        },
    )
    .await?;
    GuardedFolder::insert(
        &db,
        CreateGuardedFolderInput {
            id: "f-val".to_owned(),
            name: "Folder".to_owned(),
        },
    )
    .await?;

    let deletes = StaticDependentDeletes::new(RuntimeDependentLimits::default())
        .register::<GuardedFolder>()
        .expect("register GuardedFolder")
        .register::<GuardedFolderItem>()
        .expect("register GuardedFolderItem");
    // Hand-built schema intentionally omitting GeneratedInputValidation.
    let unvalidated_schema = async_graphql::Schema::build(
        QueryRoot::default(),
        MutationRoot::default(),
        async_graphql::EmptySubscription,
    )
    .data(db.clone())
    .data(deletes)
    .finish();

    let standalone = unvalidated_schema
        .execute(Request::new(format!(
            "mutation {{ {}({}: \"s-val\", {}: 0, {}: {{ {}: \"audit-reason\" }}) {{ {} }} }}",
            r("deleteAuditedSecretRecord"),
            a("id"),
            a("expectedVersion"),
            a("audit"),
            f("reason"),
            f("success"),
        )))
        .await;
    assert_eq!(
        error_code(&standalone).as_deref(),
        Some("INPUT_VALIDATION_REQUIRED"),
        "{:?}",
        standalone.errors
    );
    assert!(
        AuditedSecretRecord::find_by_id(&db, &"s-val".to_owned())
            .await?
            .is_some()
    );

    let dependent = unvalidated_schema
        .execute(Request::new(format!(
            "mutation {{ {}({}: \"f-val\", {}: 0, {}: \"audit-reason\") {{ {} }} }}",
            r("deleteGuardedFolder"),
            a("id"),
            a("expectedVersion"),
            a("reason"),
            f("success"),
        )))
        .await;
    assert_eq!(
        error_code(&dependent).as_deref(),
        Some("INPUT_VALIDATION_REQUIRED"),
        "{:?}",
        dependent.errors
    );
    assert!(
        GuardedFolder::find_by_id(&db, &"f-val".to_owned())
            .await?
            .is_some()
    );
    Ok(())
}
