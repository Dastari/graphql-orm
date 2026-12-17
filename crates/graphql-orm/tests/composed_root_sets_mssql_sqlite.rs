#![cfg(all(feature = "sqlite", feature = "_mssql"))]
//! Live container-backed acceptance suite for `compose_schema_roots!` (#247).
//!
//! Exercises a composed GraphQL schema uniting:
//! - an externally managed read-only SQL Server root set (`erp`: `Customer`,
//!   `Item`, `Order`) backed by a test-owned disposable SQL Server container
//!   connected through a restricted `db_datareader`-only login with explicit
//!   DML/DDL `DENY` rules, `AFTER INSERT/UPDATE/DELETE` audit triggers, a
//!   database DDL audit trigger, and `Database::with_read_query_observer`; and
//! - a service-owned SQLite projection root set (`picker`: `PickerOptionGroup`,
//!   `PickerOption`, `PickerSnapshot`, `CustomerProjection`, `ItemProjection`,
//!   `PickerFreshness`) backed by a temporary SQLite file with
//!   `generated_mutations: "none"`, allowlisted `PickerFreshnessChanged`,
//!   internal transactional repository maintenance, multi-scope + org-bound
//!   policies, and live-session subscription authority recheck.

#[path = "support/owned_mssql.rs"]
mod owned_mssql;

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

use graphql_orm::async_graphql::{
    self, Context, Error, ErrorExtensions, Request, Response, Schema, SimpleObject,
};
use graphql_orm::db::Database;
use graphql_orm::futures::future::{BoxFuture, poll_fn};
use graphql_orm::futures::{Stream, StreamExt};
use graphql_orm::graphql::assurance::{
    AssuranceActorClass, AssuranceCheck, AssuranceEnforcement, AssuranceRequirementEvaluator,
    AssuranceSchemaConfig, OperationAssuranceRegistry,
};
use graphql_orm::graphql::auth::AuthAssurance;
use graphql_orm::graphql::federation::encode_node_id;
use graphql_orm::graphql::orm::{
    ApplyOptions, EntityAccessKind, EntityAccessSurface, EntityPolicy, FieldPolicy,
    GraphqlOrmBackupRuntime, ReadPredicate, ReadPredicateOp, ReadQueryObserver, ReadVisibility,
    RowPolicy, SchemaPolicy, SqlValue, TransactionMode, query_count, reset_query_count,
};
use graphql_orm::prelude::*;
#[cfg(not(feature = "router-protocol"))]
use graphql_orm_router_protocol::{
    ArgumentDescriptor, AuthorizationRequirement, OperationDescriptor, UnrepresentablePolicy,
    UnrepresentablePolicyCode,
};
use graphql_orm_router_protocol::{
    CapabilitySet, Fingerprint, RootOperationType, SubgraphDescriptorBuilder,
};
use tokio::time::timeout;

type TestResult = Result<(), Box<dyn std::error::Error>>;

// ---------------------------------------------------------------------------
// MSSQL (`external_read_only`) fixture entities
// ---------------------------------------------------------------------------

#[graphql_orm::graphql_policy_object]
#[derive(
    GraphQLEntity,
    GraphQLOperations,
    GraphQLRelations,
    SimpleObject,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[graphql_entity(
    backend = "mssql",
    table = "dbo.Customers",
    plural = "Customers",
    schema_policy = "external_read_only",
    default_sort = "[id] ASC",
    auth = "required",
    read_policy = "customers.read",
    federation_key,
    node_id
)]
pub struct Customer {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    #[sortable]
    pub org_id: String,
    #[filterable(type = "string")]
    #[sortable]
    pub name: String,
    #[graphql_orm(read_policy = "customers.internal_note.read")]
    pub internal_note: String,
    #[graphql_orm(read_policy = "customers.credit_limit.assured")]
    pub credit_limit: i64,
    #[graphql(skip)]
    #[relation(
        target = "Order",
        from = "id",
        to = "customer_id",
        multiple,
        emit_fk = false
    )]
    pub orders: Vec<Order>,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "mssql",
    table = "dbo.Items",
    plural = "Items",
    schema_policy = "external_read_only",
    default_sort = "[id] ASC",
    auth = "required",
    read_policy = "items.read",
    federation_key,
    node_id
)]
pub struct Item {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    #[sortable]
    pub org_id: String,
    #[filterable(type = "string")]
    #[sortable]
    pub sku: String,
    #[filterable(type = "string")]
    pub title: String,
}

#[derive(
    GraphQLEntity,
    GraphQLOperations,
    GraphQLRelations,
    SimpleObject,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[graphql_entity(
    backend = "mssql",
    table = "dbo.Orders",
    plural = "Orders",
    schema_policy = "external_read_only",
    default_sort = "[id] ASC",
    auth = "required",
    read_policy = "orders.read",
    federation_key,
    node_id
)]
pub struct Order {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    #[sortable]
    pub org_id: String,
    #[filterable(type = "string")]
    pub customer_id: String,
    #[filterable(type = "string")]
    pub item_id: String,
    #[filterable(type = "number")]
    pub quantity: i32,
    #[graphql(skip)]
    #[relation(target = "Customer", from = "customer_id", to = "id", emit_fk = false)]
    pub customer: Option<Customer>,
    #[graphql(skip)]
    #[relation(target = "Item", from = "item_id", to = "id", emit_fk = false)]
    pub item: Option<Item>,
}

// ---------------------------------------------------------------------------
// SQLite (`managed`) projection fixture entities
// ---------------------------------------------------------------------------

#[derive(
    GraphQLEntity,
    GraphQLOperations,
    GraphQLRelations,
    SimpleObject,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[graphql_entity(
    backend = "sqlite",
    table = "picker_option_groups",
    plural = "PickerOptionGroups",
    schema_policy = "managed",
    default_sort = "id ASC",
    auth = "required",
    read_policy = "picker.read",
    federation_key,
    node_id
)]
pub struct PickerOptionGroup {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    #[sortable]
    pub org_id: String,
    #[filterable(type = "string")]
    pub label: String,
    #[graphql(skip)]
    #[relation(target = "PickerOption", from = "id", to = "group_id", multiple)]
    pub options: Vec<PickerOption>,
}

#[graphql_orm::graphql_policy_object]
#[derive(
    GraphQLEntity,
    GraphQLOperations,
    GraphQLRelations,
    SimpleObject,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[graphql_entity(
    backend = "sqlite",
    table = "picker_options",
    plural = "PickerOptions",
    schema_policy = "managed",
    default_sort = "id ASC",
    auth = "required",
    read_policy = "picker.read",
    federation_key,
    node_id
)]
pub struct PickerOption {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    #[sortable]
    pub org_id: String,
    #[filterable(type = "string")]
    pub group_id: String,
    #[filterable(type = "string")]
    pub code: String,
    #[graphql_orm(read_policy = "picker.option.internal_rank.read")]
    pub internal_rank: i32,
    #[graphql_orm(read_policy = "picker.option.audit_tag.assured")]
    pub audit_tag: String,
    #[graphql(skip)]
    #[relation(target = "PickerOptionGroup", from = "group_id", to = "id")]
    pub group: Option<PickerOptionGroup>,
}

#[derive(
    GraphQLEntity,
    GraphQLOperations,
    GraphQLRelations,
    SimpleObject,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[graphql_entity(
    backend = "sqlite",
    table = "picker_snapshots",
    plural = "PickerSnapshots",
    schema_policy = "managed",
    default_sort = "id ASC",
    auth = "required",
    read_policy = "picker.read",
    federation_key,
    node_id
)]
pub struct PickerSnapshot {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    #[sortable]
    pub org_id: String,
    #[filterable(type = "number")]
    pub generation: i64,
    #[graphql(skip)]
    #[relation(
        target = "CustomerProjection",
        from = "id",
        to = "snapshot_id",
        multiple
    )]
    pub customers: Vec<CustomerProjection>,
    #[graphql(skip)]
    #[relation(target = "ItemProjection", from = "id", to = "snapshot_id", multiple)]
    pub items: Vec<ItemProjection>,
}

#[derive(
    GraphQLEntity,
    GraphQLOperations,
    GraphQLRelations,
    SimpleObject,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[graphql_entity(
    backend = "sqlite",
    table = "customer_projections",
    plural = "CustomerProjections",
    schema_policy = "managed",
    default_sort = "id ASC",
    auth = "required",
    read_policy = "picker.read",
    federation_key,
    node_id
)]
pub struct CustomerProjection {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    #[sortable]
    pub org_id: String,
    #[filterable(type = "string")]
    pub snapshot_id: String,
    #[filterable(type = "string")]
    pub external_customer_id: String,
    #[filterable(type = "string")]
    pub display_name: String,
    #[graphql(skip)]
    #[relation(target = "PickerSnapshot", from = "snapshot_id", to = "id")]
    pub snapshot: Option<PickerSnapshot>,
}

#[derive(
    GraphQLEntity,
    GraphQLOperations,
    GraphQLRelations,
    SimpleObject,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[graphql_entity(
    backend = "sqlite",
    table = "item_projections",
    plural = "ItemProjections",
    schema_policy = "managed",
    default_sort = "id ASC",
    auth = "required",
    read_policy = "picker.read",
    federation_key,
    node_id
)]
pub struct ItemProjection {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    #[sortable]
    pub org_id: String,
    #[filterable(type = "string")]
    pub snapshot_id: String,
    #[filterable(type = "string")]
    pub external_item_id: String,
    #[filterable(type = "string")]
    pub sku: String,
    #[graphql(skip)]
    #[relation(target = "PickerSnapshot", from = "snapshot_id", to = "id")]
    pub snapshot: Option<PickerSnapshot>,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "picker_freshness",
    plural = "PickerFreshnesses",
    schema_policy = "managed",
    default_sort = "id ASC",
    auth = "required",
    read_policy = "picker.freshness.read",
    changed_started = true,
    federation_key,
    node_id
)]
pub struct PickerFreshness {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    #[sortable]
    pub org_id: String,
    #[filterable(type = "number")]
    pub generation: i64,
    #[filterable(type = "string")]
    pub status: String,
}

pub mod schema {
    use super::*;

    graphql_orm::compose_schema_roots! {
        auth: "required",
        require_policies: true,
        max_page_limit: 200,
        client_metadata: true,
        federation: true,
        root_sets: {
            erp: {
                backend: "mssql",
                schema_policy: "external_read_only",
                generated_mutations: "none",
                generated_subscriptions: "none",
                entities: [Customer, Item, Order],
            },
            picker: {
                backend: "sqlite",
                schema_policy: "managed",
                generated_mutations: "none",
                generated_subscriptions: "allowlist",
                generated_subscription_allowlist: [PickerFreshness],
                entities: [
                    PickerOptionGroup,
                    PickerOption,
                    PickerSnapshot,
                    CustomerProjection,
                    ItemProjection,
                    PickerFreshness,
                ],
            },
        },
    }
}

// ---------------------------------------------------------------------------
// Observers, authority policies, and temp-file RAII cleanup
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct RecordingReadObserver {
    queries: Arc<Mutex<Vec<(String, usize)>>>,
}

impl RecordingReadObserver {
    fn snapshot(&self) -> Vec<(String, usize)> {
        self.queries.lock().expect("observer lock").clone()
    }

    fn count(&self) -> usize {
        self.queries.lock().expect("observer lock").len()
    }
}

impl ReadQueryObserver for RecordingReadObserver {
    fn on_read(&self, sql: &str, fetched_rows: usize) {
        self.queries
            .lock()
            .expect("observer lock")
            .push((sql.to_owned(), fetched_rows));
    }
}

#[derive(Clone, Default)]
struct LiveRevocationState {
    revoked_subjects: Arc<Mutex<BTreeSet<String>>>,
}

impl LiveRevocationState {
    fn revoke(&self, subject_id: &str) {
        self.revoked_subjects
            .lock()
            .expect("revocation lock")
            .insert(subject_id.to_owned());
    }

    fn is_revoked(&self, subject_id: &str) -> bool {
        self.revoked_subjects
            .lock()
            .expect("revocation lock")
            .contains(subject_id)
    }
}

#[derive(Clone)]
struct ComposedAuthority {
    revocations: LiveRevocationState,
}

fn subject_is_active(
    ctx: Option<&Context<'_>>,
    revocations: &LiveRevocationState,
) -> Option<AuthSubject> {
    let subject = ctx?.auth_subject_opt()?.clone();
    if revocations.is_revoked(&subject.id) {
        return None;
    }
    Some(subject)
}

fn has_mfa_assurance(subject: &AuthSubject) -> bool {
    subject
        .assurance
        .as_ref()
        .is_some_and(|assurance| assurance.mfa_satisfied)
}

fn step_up_error() -> Error {
    Error::new("additional authentication is required")
        .extend_with(|_, ext| ext.set("code", "STEP_UP_REQUIRED"))
}

fn erp_row_org(row: &(dyn Any + Send + Sync)) -> Option<&str> {
    row.downcast_ref::<Customer>()
        .map(|r| r.org_id.as_str())
        .or_else(|| row.downcast_ref::<Item>().map(|r| r.org_id.as_str()))
        .or_else(|| row.downcast_ref::<Order>().map(|r| r.org_id.as_str()))
}

fn picker_row_org(row: &(dyn Any + Send + Sync)) -> Option<&str> {
    row.downcast_ref::<PickerOptionGroup>()
        .map(|r| r.org_id.as_str())
        .or_else(|| {
            row.downcast_ref::<PickerOption>()
                .map(|r| r.org_id.as_str())
        })
        .or_else(|| {
            row.downcast_ref::<PickerSnapshot>()
                .map(|r| r.org_id.as_str())
        })
        .or_else(|| {
            row.downcast_ref::<CustomerProjection>()
                .map(|r| r.org_id.as_str())
        })
        .or_else(|| {
            row.downcast_ref::<ItemProjection>()
                .map(|r| r.org_id.as_str())
        })
        .or_else(|| {
            row.downcast_ref::<PickerFreshness>()
                .map(|r| r.org_id.as_str())
        })
}

impl EntityPolicy<MssqlBackend> for ComposedAuthority {
    fn can_access_entity<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        _: &'a Database<MssqlBackend>,
        _: &'static str,
        policy: Option<&'static str>,
        access: EntityAccessKind,
        _: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            if access != EntityAccessKind::Read {
                return Ok(false);
            }
            let Some(subject) = subject_is_active(ctx, &self.revocations) else {
                return Ok(false);
            };
            if subject.organization_id.is_none() {
                return Ok(false);
            }
            Ok(match policy {
                Some(scope) => subject.has_scope(scope),
                None => false,
            })
        })
    }
}

impl RowPolicy<MssqlBackend> for ComposedAuthority {
    fn read_visibility<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        _: &'a Database<MssqlBackend>,
        entity: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        Box::pin(async move {
            let Some(org_id) =
                subject_is_active(ctx, &self.revocations).and_then(|s| s.organization_id)
            else {
                return Err(OrmPublicError::new(OrmErrorCode::Forbidden).into_graphql_error());
            };
            let value = SqlValue::String(org_id);
            let predicate = match entity {
                "Customer" => ReadPredicate::column::<MssqlBackend, Customer>(
                    "org_id",
                    ReadPredicateOp::Eq,
                    value,
                )?,
                "Item" => ReadPredicate::column::<MssqlBackend, Item>(
                    "org_id",
                    ReadPredicateOp::Eq,
                    value,
                )?,
                "Order" => ReadPredicate::column::<MssqlBackend, Order>(
                    "org_id",
                    ReadPredicateOp::Eq,
                    value,
                )?,
                _ => return Err(OrmPublicError::new(OrmErrorCode::Forbidden).into_graphql_error()),
            };
            Ok(ReadVisibility::Complete(predicate))
        })
    }

    fn can_read_row<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        _: &'a Database<MssqlBackend>,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let Some(subject) = subject_is_active(ctx, &self.revocations) else {
                return Ok(false);
            };
            let Some(org_id) = subject.organization_id.as_deref() else {
                return Ok(false);
            };
            Ok(erp_row_org(row) == Some(org_id))
        })
    }

    fn can_write_row<'a>(
        &'a self,
        _: Option<&'a Context<'_>>,
        _: &'a Database<MssqlBackend>,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        _: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
}

impl FieldPolicy<MssqlBackend> for ComposedAuthority {
    fn can_read_field<'a>(
        &'a self,
        ctx: &'a Context<'_>,
        _: &'a Database<MssqlBackend>,
        _: &'static str,
        _: &'static str,
        policy: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let Some(subject) = subject_is_active(Some(ctx), &self.revocations) else {
                return Ok(false);
            };
            match policy {
                Some("customers.internal_note.read") => {
                    Ok(subject.has_scope("customers.internal_note.read"))
                }
                Some("customers.credit_limit.assured") => Ok(has_mfa_assurance(&subject)),
                Some(other) => Ok(subject.has_scope(other)),
                None => Ok(true),
            }
        })
    }

    fn can_write_field<'a>(
        &'a self,
        _: &'a Context<'_>,
        _: &'a Database<MssqlBackend>,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
}

impl EntityPolicy<SqliteBackend> for ComposedAuthority {
    fn can_access_entity<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        _: &'a Database<SqliteBackend>,
        entity: &'static str,
        policy: Option<&'static str>,
        access: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            // Internal background projection refresh writes run via repository
            // transactions outside GraphQL request contexts.
            if access == EntityAccessKind::Write && ctx.is_none() {
                return Ok(true);
            }
            if access != EntityAccessKind::Read {
                return Ok(false);
            }
            let Some(subject) = subject_is_active(ctx, &self.revocations) else {
                return Ok(false);
            };
            if subject.organization_id.is_none() {
                return Ok(false);
            }
            // Multi-scope + org-binding policy on PickerFreshness (both reads
            // and Changed subscriptions require BOTH `picker.read` and
            // `picker.freshness.read`).
            if entity == "PickerFreshness" {
                let _ = surface;
                return Ok(subject.has_all_scopes(&["picker.read", "picker.freshness.read"]));
            }
            Ok(match policy {
                Some(scope) => subject.has_scope(scope),
                None => false,
            })
        })
    }
}

impl RowPolicy<SqliteBackend> for ComposedAuthority {
    fn read_visibility<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        _: &'a Database<SqliteBackend>,
        entity: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        Box::pin(async move {
            let Some(org_id) =
                subject_is_active(ctx, &self.revocations).and_then(|s| s.organization_id)
            else {
                return Err(OrmPublicError::new(OrmErrorCode::Forbidden).into_graphql_error());
            };
            let value = SqlValue::String(org_id);
            let predicate = match entity {
                "PickerOptionGroup" => ReadPredicate::column::<SqliteBackend, PickerOptionGroup>(
                    "org_id",
                    ReadPredicateOp::Eq,
                    value,
                )?,
                "PickerOption" => ReadPredicate::column::<SqliteBackend, PickerOption>(
                    "org_id",
                    ReadPredicateOp::Eq,
                    value,
                )?,
                "PickerSnapshot" => ReadPredicate::column::<SqliteBackend, PickerSnapshot>(
                    "org_id",
                    ReadPredicateOp::Eq,
                    value,
                )?,
                "CustomerProjection" => ReadPredicate::column::<SqliteBackend, CustomerProjection>(
                    "org_id",
                    ReadPredicateOp::Eq,
                    value,
                )?,
                "ItemProjection" => ReadPredicate::column::<SqliteBackend, ItemProjection>(
                    "org_id",
                    ReadPredicateOp::Eq,
                    value,
                )?,
                "PickerFreshness" => ReadPredicate::column::<SqliteBackend, PickerFreshness>(
                    "org_id",
                    ReadPredicateOp::Eq,
                    value,
                )?,
                _ => return Err(OrmPublicError::new(OrmErrorCode::Forbidden).into_graphql_error()),
            };
            Ok(ReadVisibility::Complete(predicate))
        })
    }

    fn can_read_row<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        _: &'a Database<SqliteBackend>,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let Some(subject) = subject_is_active(ctx, &self.revocations) else {
                return Ok(false);
            };
            let Some(org_id) = subject.organization_id.as_deref() else {
                return Ok(false);
            };
            Ok(picker_row_org(row) == Some(org_id))
        })
    }

    fn can_write_row<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        _: &'a Database<SqliteBackend>,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        _: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move { Ok(ctx.is_none()) })
    }
}

impl FieldPolicy<SqliteBackend> for ComposedAuthority {
    fn can_read_field<'a>(
        &'a self,
        ctx: &'a Context<'_>,
        _: &'a Database<SqliteBackend>,
        _: &'static str,
        _: &'static str,
        policy: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let Some(subject) = subject_is_active(Some(ctx), &self.revocations) else {
                return Ok(false);
            };
            match policy {
                Some("picker.option.internal_rank.read") => {
                    Ok(subject.has_scope("picker.option.internal_rank.read"))
                }
                Some("picker.option.audit_tag.assured") => Ok(has_mfa_assurance(&subject)),
                Some(other) => Ok(subject.has_scope(other)),
                None => Ok(true),
            }
        })
    }

    fn can_write_field<'a>(
        &'a self,
        _: &'a Context<'_>,
        _: &'a Database<SqliteBackend>,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

struct MfaOperationAssuranceEvaluator;

impl fmt::Debug for MfaOperationAssuranceEvaluator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MfaOperationAssuranceEvaluator").finish()
    }
}

impl AssuranceRequirementEvaluator for MfaOperationAssuranceEvaluator {
    fn enforce(
        &self,
        check: &AssuranceCheck<'_>,
        _: AssuranceActorClass,
        _policy_id: &str,
    ) -> async_graphql::Result<()> {
        if check
            .data_opt::<AuthSubject>()
            .is_some_and(has_mfa_assurance)
        {
            Ok(())
        } else {
            Err(step_up_error())
        }
    }
}

struct TempSqliteFile {
    path: PathBuf,
}

impl TempSqliteFile {
    fn create() -> Self {
        let token = graphql_orm::uuid::Uuid::new_v4().simple().to_string();
        let path = std::env::temp_dir().join(format!("graphql-orm-composed-247-{token}.sqlite3"));
        Self { path }
    }

    fn url(&self) -> String {
        format!("sqlite://{}?mode=rwc", self.path.display())
    }
}

impl Drop for TempSqliteFile {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm"] {
            let mut candidate = self.path.as_os_str().to_os_string();
            candidate.push(suffix);
            let _ = std::fs::remove_file(PathBuf::from(candidate));
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn full_subject(id: &str, org_id: &str, mfa_satisfied: bool) -> AuthSubject {
    let mut builder = AuthSubject::builder(id).organization_id(org_id).scopes(
        [
            "customers.read",
            "customers.internal_note.read",
            "items.read",
            "orders.read",
            "picker.read",
            "picker.freshness.read",
            "picker.option.internal_rank.read",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
    );
    if mfa_satisfied {
        builder = builder.assurance(AuthAssurance {
            authenticated_at: 1_765_000_000,
            methods: vec!["pwd".to_owned(), "webauthn".to_owned()],
            acr: Some("aal2".to_owned()),
            context: Some("composed-247".to_owned()),
            mfa_satisfied: true,
        });
    }
    builder.build()
}

fn standard_subject_without_sensitive_fields(id: &str, org_id: &str) -> AuthSubject {
    AuthSubject::builder(id)
        .organization_id(org_id)
        .scopes(
            [
                "customers.read",
                "items.read",
                "orders.read",
                "picker.read",
                "picker.freshness.read",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        )
        .build()
}

fn assert_no_mssql_permission_denied(resp: &Response, label: &str) {
    for err in &resp.errors {
        let lower = err.message.to_ascii_lowercase();
        assert!(
            !lower.contains("permission was denied")
                && !lower.contains("select permission")
                && !lower.contains("insert permission")
                && !lower.contains("update permission")
                && !lower.contains("delete permission")
                && !lower.contains("create table permission"),
            "{label}: unexpected SQL Server permission-denied error: {:?}",
            resp.errors
        );
    }
}

fn error_code(resp: &Response) -> Option<String> {
    resp.errors.first().and_then(|err| {
        err.extensions
            .as_ref()
            .and_then(|ext| ext.get("code"))
            .and_then(|val| match val {
                async_graphql::Value::String(s) => Some(s.clone()),
                _ => None,
            })
    })
}

async fn registered<S: Stream<Item = Response> + Unpin>(stream: &mut S) {
    poll_fn(|cx| match stream.poll_next_unpin(cx) {
        Poll::Pending => Poll::Ready(()),
        other => panic!("unexpected initial subscription item before commit: {other:?}"),
    })
    .await;
}

/// Extract top-level field names defined on `type <TypeName> { ... }` in SDL.
fn sdl_object_fields(sdl: &str, type_name: &str) -> BTreeSet<String> {
    let header = format!("type {type_name} {{");
    let Some(start) = sdl.find(&header) else {
        return BTreeSet::new();
    };
    let rest = &sdl[start + header.len()..];
    let end = rest.find("\n}").unwrap_or(rest.len());
    let body = &rest[..end];
    let mut fields = BTreeSet::new();
    let mut in_block_comment = false;
    let mut paren_depth: usize = 0;
    for raw_line in body.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("\"\"\"") {
            if rest.is_empty() || !rest.contains("\"\"\"") {
                in_block_comment = !in_block_comment;
            }
            continue;
        }
        if in_block_comment || line.starts_with('"') || line.starts_with('#') {
            continue;
        }
        if paren_depth == 0 {
            let name: String = line
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() && !name.starts_with('_') {
                fields.insert(name);
            }
        }
        for ch in line.chars() {
            match ch {
                '(' => paren_depth += 1,
                ')' => paren_depth = paren_depth.saturating_sub(1),
                _ => {}
            }
        }
    }
    fields
}

fn replace_ado_credentials(sa_ado: &str, user: &str, password: &str) -> String {
    sa_ado
        .split(';')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let lower = part.to_ascii_lowercase();
            if lower.starts_with("user id=") {
                format!("user id={user}")
            } else if lower.starts_with("password=") {
                format!("password={password}")
            } else {
                part.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// Set up external SQL Server tables, seed rows, audit triggers (DML + DDL),
/// and a restricted `db_datareader`-only login with explicit DML/DDL DENYs.
async fn setup_instrumented_mssql(sa_ado: &str) -> Result<String, Box<dyn std::error::Error>> {
    // 1. Create fixture tables and audit log table.
    owned_mssql::execute_batch(
        sa_ado,
        "CREATE TABLE dbo.Customers (
            id NVARCHAR(64) NOT NULL PRIMARY KEY,
            org_id NVARCHAR(64) NOT NULL,
            name NVARCHAR(128) NOT NULL,
            internal_note NVARCHAR(256) NOT NULL,
            credit_limit BIGINT NOT NULL
        );
        CREATE TABLE dbo.Items (
            id NVARCHAR(64) NOT NULL PRIMARY KEY,
            org_id NVARCHAR(64) NOT NULL,
            sku NVARCHAR(64) NOT NULL,
            title NVARCHAR(128) NOT NULL
        );
        CREATE TABLE dbo.Orders (
            id NVARCHAR(64) NOT NULL PRIMARY KEY,
            org_id NVARCHAR(64) NOT NULL,
            customer_id NVARCHAR(64) NOT NULL,
            item_id NVARCHAR(64) NOT NULL,
            quantity INT NOT NULL
        );
        CREATE TABLE dbo.AuditEvents (
            id INT IDENTITY(1,1) NOT NULL PRIMARY KEY,
            event_kind NVARCHAR(64) NOT NULL,
            object_name NVARCHAR(256) NOT NULL,
            detail NVARCHAR(MAX) NULL
        );",
    )
    .await?;

    // 2. Seed rows for org-alpha (multiple customers & orders for batching) and org-beta.
    owned_mssql::execute_batch(
        sa_ado,
        "INSERT INTO dbo.Customers (id, org_id, name, internal_note, credit_limit) VALUES
            ('cust-a1', 'org-alpha', 'Acme Alpha', 'alpha-vip-note', 50000),
            ('cust-a2', 'org-alpha', 'Beacon Alpha', 'alpha-secondary-note', 25000),
            ('cust-b1', 'org-beta', 'Beta Corp', 'beta-secret-note', 99000);
        INSERT INTO dbo.Items (id, org_id, sku, title) VALUES
            ('item-a1', 'org-alpha', 'SKU-A1', 'Alpha Valve'),
            ('item-a2', 'org-alpha', 'SKU-A2', 'Alpha Pump'),
            ('item-b1', 'org-beta', 'SKU-B1', 'Beta Widget');
        INSERT INTO dbo.Orders (id, org_id, customer_id, item_id, quantity) VALUES
            ('ord-a1', 'org-alpha', 'cust-a1', 'item-a1', 3),
            ('ord-a2', 'org-alpha', 'cust-a1', 'item-a2', 5),
            ('ord-a3', 'org-alpha', 'cust-a2', 'item-a1', 2),
            ('ord-b1', 'org-beta', 'cust-b1', 'item-b1', 9);",
    )
    .await?;

    // 3. Create restricted read-only login & database user BEFORE installing DDL trigger.
    let ro_user = "erp_ro_user";
    let ro_password = format!("Ro_{}Z8!", graphql_orm::uuid::Uuid::new_v4().simple());
    owned_mssql::execute_batch(
        sa_ado,
        &format!(
            "CREATE LOGIN [{ro_user}] WITH PASSWORD = '{ro_password}', CHECK_POLICY = OFF;
             CREATE USER [{ro_user}] FOR LOGIN [{ro_user}];
             ALTER ROLE [db_datareader] ADD MEMBER [{ro_user}];
             DENY INSERT, UPDATE, DELETE, ALTER, EXECUTE ON SCHEMA::[dbo] TO [{ro_user}];
             DENY CREATE TABLE TO [{ro_user}];
             DENY SELECT ON OBJECT::[dbo].[AuditEvents] TO [{ro_user}];"
        ),
    )
    .await?;

    // 4. Install AFTER INSERT, UPDATE, DELETE triggers on every fixture table
    //    (each CREATE TRIGGER must be the first statement in its own batch).
    for table in ["Customers", "Items", "Orders"] {
        owned_mssql::execute_batch(
            sa_ado,
            &format!(
                "CREATE TRIGGER dbo.trg_audit_dml_{table}
                 ON dbo.{table}
                 AFTER INSERT, UPDATE, DELETE
                 AS
                 BEGIN
                     SET NOCOUNT ON;
                     INSERT INTO dbo.AuditEvents (event_kind, object_name, detail)
                     VALUES ('DML', 'dbo.{table}', 'unexpected DML on external fixture');
                 END;"
            ),
        )
        .await?;
    }

    // 5. Install database-level DDL audit trigger.
    owned_mssql::execute_batch(
        sa_ado,
        "CREATE TRIGGER trg_audit_ddl_database
         ON DATABASE
         FOR DDL_DATABASE_LEVEL_EVENTS
         AS
         BEGIN
             SET NOCOUNT ON;
             INSERT INTO dbo.AuditEvents (event_kind, object_name, detail)
             VALUES (
                 'DDL',
                 ISNULL(EVENTDATA().value('(/EVENT_INSTANCE/ObjectName)[1]', 'NVARCHAR(256)'), 'unknown'),
                 CONVERT(NVARCHAR(MAX), EVENTDATA())
             );
         END;",
    )
    .await?;

    Ok(replace_ado_credentials(sa_ado, ro_user, &ro_password))
}

async fn count_mssql_audit_events(sa_ado: &str) -> Result<i64, Box<dyn std::error::Error>> {
    let sa_pool = graphql_orm::db::mssql::MssqlPool::connect_ado(sa_ado).await?;
    let rows = sa_pool
        .fetch_rows("SELECT COUNT_BIG(*) AS total FROM dbo.AuditEvents", &[])
        .await?;
    assert_eq!(rows.len(), 1);
    let total: i64 = rows[0].try_get("total")?;
    Ok(total)
}

async fn seed_sqlite_picker(picker_db: &Database<SqliteBackend>) -> TestResult {
    // Apply owned SQLite migrations using the `picker` root set only.
    let picker_target = schema::picker::graphql_orm_schema_target();
    assert_eq!(picker_target.schema.tables.len(), 6);
    let entities = schema::picker::graphql_orm_entity_metadata();
    let plan = picker_db
        .schema()
        .plan_migration_to_entities("20261207_picker_init", "picker projection init", &entities)
        .await?;
    picker_db
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await?;

    // Seed via internal repository transaction (public mutations are empty).
    picker_db
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.insert::<PickerOptionGroup>(CreatePickerOptionGroupInput {
                    id: "grp-a1".to_owned(),
                    org_id: "org-alpha".to_owned(),
                    label: "Priorities".to_owned(),
                })
                .await?;
                tx.insert::<PickerOptionGroup>(CreatePickerOptionGroupInput {
                    id: "grp-a2".to_owned(),
                    org_id: "org-alpha".to_owned(),
                    label: "Regions".to_owned(),
                })
                .await?;
                tx.insert::<PickerOptionGroup>(CreatePickerOptionGroupInput {
                    id: "grp-b1".to_owned(),
                    org_id: "org-beta".to_owned(),
                    label: "Beta Group".to_owned(),
                })
                .await?;

                tx.insert::<PickerOption>(CreatePickerOptionInput {
                    id: "opt-a1".to_owned(),
                    org_id: "org-alpha".to_owned(),
                    group_id: "grp-a1".to_owned(),
                    code: "P1".to_owned(),
                    internal_rank: 10,
                    audit_tag: "alpha-audit-p1".to_owned(),
                })
                .await?;
                tx.insert::<PickerOption>(CreatePickerOptionInput {
                    id: "opt-a2".to_owned(),
                    org_id: "org-alpha".to_owned(),
                    group_id: "grp-a2".to_owned(),
                    code: "EU".to_owned(),
                    internal_rank: 20,
                    audit_tag: "alpha-audit-eu".to_owned(),
                })
                .await?;
                tx.insert::<PickerOption>(CreatePickerOptionInput {
                    id: "opt-b1".to_owned(),
                    org_id: "org-beta".to_owned(),
                    group_id: "grp-b1".to_owned(),
                    code: "B1".to_owned(),
                    internal_rank: 99,
                    audit_tag: "beta-audit-b1".to_owned(),
                })
                .await?;

                tx.insert::<PickerSnapshot>(CreatePickerSnapshotInput {
                    id: "snap-a1".to_owned(),
                    org_id: "org-alpha".to_owned(),
                    generation: 1,
                })
                .await?;
                tx.insert::<PickerSnapshot>(CreatePickerSnapshotInput {
                    id: "snap-b1".to_owned(),
                    org_id: "org-beta".to_owned(),
                    generation: 1,
                })
                .await?;

                tx.insert::<CustomerProjection>(CreateCustomerProjectionInput {
                    id: "cproj-a1".to_owned(),
                    org_id: "org-alpha".to_owned(),
                    snapshot_id: "snap-a1".to_owned(),
                    external_customer_id: "cust-a1".to_owned(),
                    display_name: "Acme Alpha (Projected)".to_owned(),
                })
                .await?;
                tx.insert::<CustomerProjection>(CreateCustomerProjectionInput {
                    id: "cproj-b1".to_owned(),
                    org_id: "org-beta".to_owned(),
                    snapshot_id: "snap-b1".to_owned(),
                    external_customer_id: "cust-b1".to_owned(),
                    display_name: "Beta Corp (Projected)".to_owned(),
                })
                .await?;

                tx.insert::<ItemProjection>(CreateItemProjectionInput {
                    id: "iproj-a1".to_owned(),
                    org_id: "org-alpha".to_owned(),
                    snapshot_id: "snap-a1".to_owned(),
                    external_item_id: "item-a1".to_owned(),
                    sku: "SKU-A1".to_owned(),
                })
                .await?;
                tx.insert::<ItemProjection>(CreateItemProjectionInput {
                    id: "iproj-b1".to_owned(),
                    org_id: "org-beta".to_owned(),
                    snapshot_id: "snap-b1".to_owned(),
                    external_item_id: "item-b1".to_owned(),
                    sku: "SKU-B1".to_owned(),
                })
                .await?;

                tx.insert::<PickerFreshness>(CreatePickerFreshnessInput {
                    id: "fresh-a1".to_owned(),
                    org_id: "org-alpha".to_owned(),
                    generation: 1,
                    status: "seeded".to_owned(),
                })
                .await?;
                tx.insert::<PickerFreshness>(CreatePickerFreshnessInput {
                    id: "fresh-b1".to_owned(),
                    org_id: "org-beta".to_owned(),
                    generation: 1,
                    status: "seeded".to_owned(),
                })
                .await?;
                Ok(())
            })
        })
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Criterion 1: Live-built schema SDL / catalogue / router parity
// ---------------------------------------------------------------------------

async fn verify_criterion_1_sdl_catalog_router_parity(schema: &schema::AppSchema) -> TestResult {
    let sdl = schema.sdl();
    assert!(
        !sdl.contains("type Mutation {"),
        "live-built composed schema must not expose Mutation type:\n{sdl}"
    );

    let introspect = schema
        .execute(Request::new(
            "{ __schema { mutationType { name } subscriptionType { name fields { name } } } }",
        ))
        .await;
    assert!(introspect.errors.is_empty(), "{:?}", introspect.errors);
    let introspect_json = introspect.data.into_json()?;
    assert_eq!(
        introspect_json["__schema"]["mutationType"],
        serde_json::Value::Null
    );
    let sub_fields = introspect_json["__schema"]["subscriptionType"]["fields"]
        .as_array()
        .expect("subscription fields");
    assert_eq!(sub_fields.len(), 1, "only PickerFreshnessChanged exposed");
    assert_eq!(
        sub_fields[0]["name"],
        PickerFreshness::__GOM_CHANGED_ROOT_NAME
    );

    let op_catalog = schema::graphql_orm_operation_catalog();
    let exposed_queries: BTreeSet<String> = op_catalog
        .exposed_operations()
        .filter(|op| op.kind() == GraphqlOperationKind::Query)
        .map(|op| op.field_name().to_owned())
        .collect();
    let exposed_mutations: Vec<_> = op_catalog
        .exposed_operations()
        .filter(|op| op.kind() == GraphqlOperationKind::Mutation)
        .collect();
    let exposed_subscriptions: BTreeSet<String> = op_catalog
        .exposed_operations()
        .filter(|op| op.kind() == GraphqlOperationKind::Subscription)
        .map(|op| op.field_name().to_owned())
        .collect();
    assert!(exposed_mutations.is_empty());
    assert_eq!(sdl_object_fields(&sdl, "Query"), exposed_queries);
    assert_eq!(
        sdl_object_fields(&sdl, "Subscription"),
        exposed_subscriptions
    );
    assert_eq!(
        exposed_subscriptions,
        BTreeSet::from([PickerFreshness::__GOM_CHANGED_ROOT_NAME.to_owned()])
    );

    let semantic = schema::graphql_orm_semantic_catalog();
    semantic.validate()?;
    let resolvers = schema::graphql_orm_resolver_catalog()?;
    assert!(resolvers.entities.iter().any(|e| e.type_name == "Customer"));
    assert!(
        resolvers
            .entities
            .iter()
            .any(|e| e.type_name == "PickerOption")
    );
    let client_meta = schema::graphql_orm_client_metadata();
    client_meta.validate_against(semantic)?;
    assert!(
        client_meta
            .entities
            .iter()
            .all(|e| (e.entity_name == "PickerFreshness") == e.changed_stream.is_some())
    );

    let mut router_builder = SubgraphDescriptorBuilder::new(
        "first-assist-composed",
        "composed",
        "https://composed.example/graphql",
        "https://composed.example/schema.graphql",
        Fingerprint::sha256(&sdl),
    )?
    .capabilities(CapabilitySet {
        authorization_metadata: true,
        schema_fingerprints: true,
        ..CapabilitySet::default()
    })
    .require_semantic("authorizationMetadata");

    #[cfg(feature = "router-protocol")]
    {
        for operation in op_catalog.router_protocol_operations()? {
            router_builder = router_builder.operation(operation);
        }
    }
    #[cfg(not(feature = "router-protocol"))]
    {
        for op in op_catalog.exposed_operations() {
            let root_type = match op.kind() {
                GraphqlOperationKind::Query => RootOperationType::Query,
                GraphqlOperationKind::Mutation => RootOperationType::Mutation,
                GraphqlOperationKind::Subscription => RootOperationType::Subscription,
                _ => unreachable!("unexpected operation kind"),
            };
            router_builder = router_builder.operation(OperationDescriptor {
                root_type,
                field_name: op.field_name().to_owned(),
                arguments: op
                    .arguments()
                    .iter()
                    .map(|arg| ArgumentDescriptor {
                        name: arg.graphql_name().to_owned(),
                        graphql_type: arg.graphql_type().to_owned(),
                        required: arg.graphql_type().trim_end().ends_with('!'),
                    })
                    .collect(),
                authorization: AuthorizationRequirement::SubgraphOnly {
                    policy: UnrepresentablePolicy {
                        code: UnrepresentablePolicyCode::Custom,
                        detail: "subgraph enforces authoritative row and field policy".to_owned(),
                    },
                },
            });
        }
    }
    let descriptor = router_builder.build()?;
    assert!(
        descriptor
            .operations
            .iter()
            .all(|op| op.root_type != RootOperationType::Mutation)
    );
    assert_eq!(
        descriptor
            .operations
            .iter()
            .filter(|op| op.root_type == RootOperationType::Subscription)
            .count(),
        1
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Criterion 2: Dual contexts, RelationLoader batching, _entities/NodeId,
// missing context fail-closed, DatabasePolicyMismatch
// ---------------------------------------------------------------------------

async fn verify_criterion_2_contexts_loaders_entities_and_fail_closed(
    schema: &schema::AppSchema,
    erp_db: &Database<MssqlBackend>,
    picker_db: &Database<SqliteBackend>,
    mssql_observer: &RecordingReadObserver,
    sqlite_observer: &RecordingReadObserver,
    sa_ado: &str,
) -> TestResult {
    let alpha = full_subject("alice-alpha", "org-alpha", true);

    // 2a. Combined query across BOTH MSSQL and SQLite with nested relations;
    //     verify RelationLoader batching via observer statement counts.
    let mssql_before = mssql_observer.count();
    let sqlite_before = sqlite_observer.count();
    let resp = schema
        .execute(
            Request::new(
                r#"{
                    customers {
                        edges {
                            node {
                                id
                                NodeId
                                name
                                internalNote
                                creditLimit
                                orders {
                                    edges {
                                        node {
                                            id
                                            quantity
                                            item { id sku title }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    pickerOptionGroups {
                        edges {
                            node {
                                id
                                NodeId
                                label
                                options {
                                    edges {
                                        node {
                                            id
                                            code
                                            internalRank
                                            auditTag
                                        }
                                    }
                                }
                            }
                        }
                    }
                }"#,
            )
            .data(alpha.clone()),
        )
        .await;
    assert_no_mssql_permission_denied(&resp, "criterion 2a combined query");
    assert!(
        resp.errors.is_empty(),
        "combined query errors: {:?}",
        resp.errors
    );
    let data = resp.data.into_json()?;
    let customers = data["customers"]["edges"].as_array().expect("customers");
    assert_eq!(customers.len(), 2, "only org-alpha customers visible");
    assert_eq!(customers[0]["node"]["id"], "cust-a1");
    assert_eq!(customers[0]["node"]["internalNote"], "alpha-vip-note");
    assert_eq!(customers[0]["node"]["creditLimit"], 50000);
    assert_eq!(
        customers[0]["node"]["orders"]["edges"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(customers[1]["node"]["id"], "cust-a2");
    assert_eq!(
        customers[1]["node"]["orders"]["edges"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let groups = data["pickerOptionGroups"]["edges"]
        .as_array()
        .expect("pickerOptionGroups");
    assert_eq!(groups.len(), 2, "only org-alpha option groups visible");
    assert_eq!(
        groups[0]["node"]["options"]["edges"][0]["node"]["code"],
        "P1"
    );
    assert_eq!(
        groups[0]["node"]["options"]["edges"][0]["node"]["internalRank"],
        10
    );
    assert_eq!(
        groups[0]["node"]["options"]["edges"][0]["node"]["auditTag"],
        "alpha-audit-p1"
    );
    assert_eq!(
        groups[1]["node"]["options"]["edges"][0]["node"]["code"],
        "EU"
    );

    let mssql_delta = mssql_observer.count() - mssql_before;
    let sqlite_delta = sqlite_observer.count() - sqlite_before;
    assert_eq!(
        mssql_delta, 3,
        "expected 3 MSSQL reads (1 root customers + 1 batched orders + 1 batched items), got {mssql_delta}"
    );
    assert_eq!(
        sqlite_delta, 2,
        "expected 2 SQLite reads (1 root pickerOptionGroups + 1 batched options), got {sqlite_delta}"
    );

    // Verify `RelationLoader` batching per backend via `query_count()` (one batched
    // statement per relation target, not N+1 across 2 customers / 3 orders / 2 groups).
    reset_query_count();
    let mssql_batch_resp = schema
        .execute(
            Request::new(
                r#"{
                    customers {
                        edges {
                            node {
                                id
                                orders {
                                    edges {
                                        node {
                                            id
                                            item { id sku }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }"#,
            )
            .data(alpha.clone()),
        )
        .await;
    assert_no_mssql_permission_denied(&mssql_batch_resp, "criterion 2a MSSQL batching");
    assert!(
        mssql_batch_resp.errors.is_empty(),
        "{:?}",
        mssql_batch_resp.errors
    );
    // 1 root customers query + 1 batched Order query (across 2 customers) + 1 batched Item query (across 3 orders) == 3 (not N+1 = 6).
    assert_eq!(
        query_count(),
        3,
        "MSSQL RelationLoader must batch orders across 2 customers and items across 3 orders (1 root + 2 batched loader queries = 3)"
    );

    reset_query_count();
    let sqlite_batch_resp = schema
        .execute(
            Request::new(
                r#"{
                    pickerOptionGroups {
                        edges {
                            node {
                                id
                                options {
                                    edges {
                                        node { id code }
                                    }
                                }
                            }
                        }
                    }
                }"#,
            )
            .data(alpha.clone()),
        )
        .await;
    assert!(
        sqlite_batch_resp.errors.is_empty(),
        "{:?}",
        sqlite_batch_resp.errors
    );
    // 1 root groups query + 1 batched PickerOption query (across 2 groups) == 2 (not N+1 = 3).
    assert_eq!(
        query_count(),
        2,
        "SQLite RelationLoader must batch options across 2 groups (1 root + 1 batched loader query = 2)"
    );

    // 2b. Federation `_entities` by primary key AND by `NodeId` on BOTH MSSQL and SQLite in one query.
    let cust_node_id = encode_node_id("Customer", vec![serde_json::json!("cust-a1")]).0;
    let opt_node_id = encode_node_id("PickerOption", vec![serde_json::json!("opt-a1")]).0;
    let snap_node_id = encode_node_id("PickerSnapshot", vec![serde_json::json!("snap-a1")]).0;
    let entities_query = format!(
        r#"{{
            byKey: _entities(representations: [
                {{ __typename: "Customer", id: "cust-a1" }},
                {{ __typename: "Item", id: "item-a1" }},
                {{ __typename: "PickerOption", id: "opt-a1" }}
            ]) {{
                __typename
                ... on Customer {{ id name NodeId }}
                ... on Item {{ id sku NodeId }}
                ... on PickerOption {{ id code NodeId }}
            }}
            byNodeId: _entities(representations: [
                {{ __typename: "Customer", NodeId: "{cust_node_id}" }},
                {{ __typename: "PickerOption", NodeId: "{opt_node_id}" }},
                {{ __typename: "PickerSnapshot", NodeId: "{snap_node_id}" }}
            ]) {{
                __typename
                ... on Customer {{ id name orders {{ edges {{ node {{ id }} }} }} }}
                ... on PickerOption {{ id code group {{ label }} }}
                ... on PickerSnapshot {{ id generation }}
            }}
        }}"#
    );
    let resp = schema
        .execute(Request::new(entities_query).data(alpha.clone()))
        .await;
    assert_no_mssql_permission_denied(&resp, "criterion 2b _entities");
    assert!(
        resp.errors.is_empty(),
        "_entities errors: {:?}",
        resp.errors
    );
    let data = resp.data.into_json()?;
    assert_eq!(data["byKey"][0]["id"], "cust-a1");
    assert_eq!(data["byKey"][0]["NodeId"], cust_node_id);
    assert_eq!(data["byKey"][1]["sku"], "SKU-A1");
    assert_eq!(data["byKey"][2]["code"], "P1");
    assert_eq!(data["byKey"][2]["NodeId"], opt_node_id);
    assert_eq!(data["byNodeId"][0]["id"], "cust-a1");
    assert_eq!(
        data["byNodeId"][0]["orders"]["edges"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(data["byNodeId"][1]["group"]["label"], "Priorities");
    assert_eq!(data["byNodeId"][2]["generation"], 1);

    // 2c. Missing-context fail-closed on BOTH sides with ZERO SQL executed.
    let missing_mssql_schema: schema::AppSchema = Schema::build(
        schema::QueryRoot::default(),
        schema::MutationRoot::default(),
        schema::SubscriptionRoot::default(),
    )
    .data(picker_db.clone())
    .extension(graphql_orm::graphql::input_validation::GeneratedInputValidation)
    .finish();
    let mssql_before = mssql_observer.count();
    let resp = missing_mssql_schema
        .execute(Request::new("{ customers { edges { node { id } } } }").data(alpha.clone()))
        .await;
    assert!(!resp.errors.is_empty(), "missing MSSQL db must error");
    assert_eq!(resp.data, async_graphql::Value::Null);
    assert_eq!(error_code(&resp).as_deref(), Some("INTERNAL_ERROR"));
    assert_eq!(
        mssql_observer.count(),
        mssql_before,
        "missing MSSQL context must issue zero SQL"
    );

    let missing_sqlite_schema: schema::AppSchema = Schema::build(
        schema::QueryRoot::default(),
        schema::MutationRoot::default(),
        schema::SubscriptionRoot::default(),
    )
    .data(erp_db.clone())
    .extension(graphql_orm::graphql::input_validation::GeneratedInputValidation)
    .finish();
    let sqlite_before = sqlite_observer.count();
    let resp = missing_sqlite_schema
        .execute(
            Request::new("{ pickerOptionGroups { edges { node { id } } } }").data(alpha.clone()),
        )
        .await;
    assert!(!resp.errors.is_empty(), "missing SQLite db must error");
    assert_eq!(resp.data, async_graphql::Value::Null);
    assert_eq!(error_code(&resp).as_deref(), Some("INTERNAL_ERROR"));
    assert_eq!(
        sqlite_observer.count(),
        sqlite_before,
        "missing SQLite context must issue zero SQL"
    );

    // 2d. Writable MSSQL handle refused with `DatabasePolicyMismatch`.
    let writable_pool =
        graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(sa_ado).await?;
    let writable_mssql_db = Database::<MssqlBackend>::builder(writable_pool)
        .schema_policy(SchemaPolicy::ExternalWritable)
        .max_page_limit(Some(200))
        .build();
    let err = schema::try_schema_builder(schema::RootSetDatabases {
        erp: writable_mssql_db,
        picker: picker_db.clone(),
    })
    .err()
    .expect("writable MSSQL handle must be refused");
    assert_eq!(
        err,
        RootSetCompositionError::DatabasePolicyMismatch {
            set: "erp",
            expected: SchemaPolicy::ExternalReadOnly,
            actual: SchemaPolicy::ExternalWritable,
        }
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Criterion 3: SQLite snapshot-to-customer/item relation graph +
// transactional commit delivers PickerFreshnessChanged; rollback emits nothing
// ---------------------------------------------------------------------------

async fn verify_criterion_3_sqlite_projections_and_changed_transactions(
    schema: &schema::AppSchema,
    picker_db: &Database<SqliteBackend>,
) -> TestResult {
    let alpha = full_subject("alice-alpha", "org-alpha", true);

    // 3a. SQLite snapshot-to-customer/item projection relation graph resolves.
    let resp = schema
        .execute(
            Request::new(
                r#"{
                    pickerSnapshots {
                        edges {
                            node {
                                id
                                generation
                                customers {
                                    edges {
                                        node {
                                            id
                                            externalCustomerId
                                            displayName
                                            snapshot { id }
                                        }
                                    }
                                }
                                items {
                                    edges {
                                        node {
                                            id
                                            externalItemId
                                            sku
                                            snapshot { id }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }"#,
            )
            .data(alpha.clone()),
        )
        .await;
    assert!(
        resp.errors.is_empty(),
        "snapshot graph errors: {:?}",
        resp.errors
    );
    let data = resp.data.into_json()?;
    let snapshots = data["pickerSnapshots"]["edges"]
        .as_array()
        .expect("snapshots");
    assert_eq!(snapshots.len(), 1, "only org-alpha snapshot visible");
    assert_eq!(snapshots[0]["node"]["id"], "snap-a1");
    assert_eq!(
        snapshots[0]["node"]["customers"]["edges"][0]["node"]["externalCustomerId"],
        "cust-a1"
    );
    assert_eq!(
        snapshots[0]["node"]["customers"]["edges"][0]["node"]["snapshot"]["id"],
        "snap-a1"
    );
    assert_eq!(
        snapshots[0]["node"]["items"]["edges"][0]["node"]["sku"],
        "SKU-A1"
    );
    assert_eq!(
        snapshots[0]["node"]["items"]["edges"][0]["node"]["snapshot"]["id"],
        "snap-a1"
    );

    // 3b. Register PickerFreshnessChanged subscriber for org-alpha.
    let mut stream = Box::pin(
        schema.execute_stream(
            Request::new(
                "subscription { pickerFreshnessChanged { id pickerFreshness { id orgId generation status } } }",
            )
            .data(alpha.clone()),
        ),
    );
    registered(&mut stream).await;

    // 3c. Rolled-back internal transaction on picker_db must emit NO event.
    let rollback_result: Result<(), _> = picker_db
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.update_by_id::<PickerFreshness>(
                    &"fresh-a1".to_owned(),
                    UpdatePickerFreshnessInput {
                        org_id: None,
                        generation: Some(999),
                        status: Some("rolled-back".to_owned()),
                    },
                )
                .await?;
                Err(OrmPublicError::with_message(
                    OrmErrorCode::Conflict,
                    "intentional rollback",
                ))
            })
        })
        .await;
    assert!(rollback_result.is_err(), "transaction must roll back");
    assert!(
        timeout(Duration::from_millis(350), stream.next())
            .await
            .is_err(),
        "rolled-back SQLite write must not emit PickerFreshnessChanged"
    );

    // Verify DB state did not change after rollback.
    let resp = schema
        .execute(
            Request::new(r#"{ pickerFreshness(id: "fresh-a1") { generation status } }"#)
                .data(alpha.clone()),
        )
        .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    let data = resp.data.into_json()?;
    assert_eq!(data["pickerFreshness"]["generation"], 1);
    assert_eq!(data["pickerFreshness"]["status"], "seeded");

    // 3d. Committed internal transaction updates both org-beta (must NOT leak to
    //     org-alpha subscriber) and org-alpha (MUST deliver to subscriber).
    picker_db
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.update_by_id::<PickerFreshness>(
                    &"fresh-b1".to_owned(),
                    UpdatePickerFreshnessInput {
                        org_id: None,
                        generation: Some(2),
                        status: Some("beta-refreshed".to_owned()),
                    },
                )
                .await?;
                tx.update_by_id::<PickerFreshness>(
                    &"fresh-a1".to_owned(),
                    UpdatePickerFreshnessInput {
                        org_id: None,
                        generation: Some(2),
                        status: Some("alpha-refreshed".to_owned()),
                    },
                )
                .await?;
                Ok(())
            })
        })
        .await?;

    let event = timeout(Duration::from_secs(3), stream.next())
        .await
        .expect("committed refresh must deliver PickerFreshnessChanged")
        .expect("stream yielded event");
    assert!(event.errors.is_empty(), "event errors: {:?}", event.errors);
    let payload = event.data.into_json()?;
    assert_eq!(payload["pickerFreshnessChanged"]["id"], "fresh-a1");
    assert_eq!(
        payload["pickerFreshnessChanged"]["pickerFreshness"]["generation"],
        2
    );
    assert_eq!(
        payload["pickerFreshnessChanged"]["pickerFreshness"]["status"],
        "alpha-refreshed"
    );
    assert!(!payload.to_string().contains("beta-refreshed"));
    assert!(
        timeout(Duration::from_millis(250), stream.next())
            .await
            .is_err(),
        "org-beta commit must not leak to org-alpha subscriber"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Criterion 4: Full authorization & assurance matrix on BOTH graphs +
// live-session recheck revocation on PickerFreshnessChanged
// ---------------------------------------------------------------------------

async fn verify_criterion_4_authorization_matrix_and_live_recheck(
    schema: &schema::AppSchema,
    erp_db: &Database<MssqlBackend>,
    picker_db: &Database<SqliteBackend>,
    revocations: &LiveRevocationState,
) -> TestResult {
    let alpha_full = full_subject("alice-alpha", "org-alpha", true);
    let alpha_no_sensitive = standard_subject_without_sensitive_fields("alice-basic", "org-alpha");
    let no_scopes = AuthSubject::builder("nobody")
        .organization_id("org-alpha")
        .build();

    let cust_a1_node = encode_node_id("Customer", vec![serde_json::json!("cust-a1")]).0;
    let cust_b1_node = encode_node_id("Customer", vec![serde_json::json!("cust-b1")]).0;
    let opt_a1_node = encode_node_id("PickerOption", vec![serde_json::json!("opt-a1")]).0;
    let opt_b1_node = encode_node_id("PickerOption", vec![serde_json::json!("opt-b1")]).0;

    // --- 4a. Denied principal (unauthenticated & missing scope) on BOTH graphs ---
    let denied_queries = [
        // Root reads (MSSQL + SQLite)
        r#"{ customer(id: "cust-a1") { id name } }"#.to_owned(),
        r#"{ pickerOption(id: "opt-a1") { id code } }"#.to_owned(),
        // Relations (MSSQL + SQLite)
        r#"{ order(id: "ord-a1") { id customer { id name } } }"#.to_owned(),
        r#"{ pickerOptionGroup(id: "grp-a1") { id options { edges { node { id code } } } } }"#.to_owned(),
        // Batched aliases (MSSQL + SQLite)
        r#"{ a: customer(id: "cust-a1") { id } b: pickerOption(id: "opt-a1") { id } }"#.to_owned(),
        // _entities by key (MSSQL + SQLite)
        r#"{ _entities(representations: [{ __typename: "Customer", id: "cust-a1" }, { __typename: "PickerOption", id: "opt-a1" }]) { ... on Customer { id } ... on PickerOption { id } } }"#.to_owned(),
        // _entities by NodeId (MSSQL + SQLite)
        format!(
            r#"{{ _entities(representations: [{{ __typename: "Customer", NodeId: "{cust_a1_node}" }}, {{ __typename: "PickerOption", NodeId: "{opt_a1_node}" }}]) {{ ... on Customer {{ id }} ... on PickerOption {{ id }} }} }}"#
        ),
    ];

    for query in &denied_queries {
        // Unauthenticated
        let resp = schema.execute(Request::new(query.as_str())).await;
        assert_no_mssql_permission_denied(&resp, "4a unauthenticated");
        assert!(
            !resp.errors.is_empty(),
            "unauthenticated query must fail: {query}"
        );
        assert!(!resp.data.to_string().contains("Acme Alpha"));
        assert!(!resp.data.to_string().contains("P1"));

        // Authenticated without required scopes
        let resp = schema
            .execute(Request::new(query.as_str()).data(no_scopes.clone()))
            .await;
        assert_no_mssql_permission_denied(&resp, "4a missing scopes");
        assert!(
            !resp.errors.is_empty(),
            "missing-scope query must fail: {query}"
        );
        assert!(!resp.data.to_string().contains("Acme Alpha"));
        assert!(!resp.data.to_string().contains("P1"));
    }

    // --- 4b. Wrong tenant/org row (`org-alpha` requesting `org-beta`) across all 5 surfaces ---
    let tenant_resp = schema
        .execute(
            Request::new(format!(
                r#"{{
                    erpRoot: customer(id: "cust-b1") {{ id name }}
                    erpRel: order(id: "ord-b1") {{ id customer {{ id name }} }}
                    erpAliasA: customer(id: "cust-a1") {{ id name }}
                    erpAliasB: customer(id: "cust-b1") {{ id name }}
                    pickerRoot: pickerOption(id: "opt-b1") {{ id code }}
                    pickerRel: pickerOptionGroup(id: "grp-b1") {{ id options {{ edges {{ node {{ id code }} }} }} }}
                    pickerAliasA: pickerOption(id: "opt-a1") {{ id code }}
                    pickerAliasB: pickerOption(id: "opt-b1") {{ id code }}
                    byKey: _entities(representations: [
                        {{ __typename: "Customer", id: "cust-a1" }},
                        {{ __typename: "Customer", id: "cust-b1" }},
                        {{ __typename: "PickerOption", id: "opt-a1" }},
                        {{ __typename: "PickerOption", id: "opt-b1" }}
                    ]) {{
                        ... on Customer {{ id name }}
                        ... on PickerOption {{ id code }}
                    }}
                    byNode: _entities(representations: [
                        {{ __typename: "Customer", NodeId: "{cust_a1_node}" }},
                        {{ __typename: "Customer", NodeId: "{cust_b1_node}" }},
                        {{ __typename: "PickerOption", NodeId: "{opt_a1_node}" }},
                        {{ __typename: "PickerOption", NodeId: "{opt_b1_node}" }}
                    ]) {{
                        ... on Customer {{ id name }}
                        ... on PickerOption {{ id code }}
                    }}
                }}"#
            ))
            .data(alpha_full.clone()),
        )
        .await;
    assert_no_mssql_permission_denied(&tenant_resp, "4b tenant isolation");
    assert!(
        tenant_resp.errors.is_empty(),
        "tenant isolation query errors: {:?}",
        tenant_resp.errors
    );
    let data = tenant_resp.data.into_json()?;
    assert!(
        data["erpRoot"].is_null(),
        "org-beta MSSQL root must be null"
    );
    assert!(
        data["erpRel"].is_null(),
        "org-beta MSSQL relation must be null"
    );
    assert_eq!(data["erpAliasA"]["id"], "cust-a1");
    assert!(data["erpAliasB"].is_null());
    assert!(
        data["pickerRoot"].is_null(),
        "org-beta SQLite root must be null"
    );
    assert!(
        data["pickerRel"].is_null(),
        "org-beta SQLite relation must be null"
    );
    assert_eq!(data["pickerAliasA"]["id"], "opt-a1");
    assert!(data["pickerAliasB"].is_null());
    assert_eq!(data["byKey"][0]["id"], "cust-a1");
    assert!(data["byKey"][1].is_null());
    assert_eq!(data["byKey"][2]["id"], "opt-a1");
    assert!(data["byKey"][3].is_null());
    assert_eq!(data["byNode"][0]["id"], "cust-a1");
    assert!(data["byNode"][1].is_null());
    assert_eq!(data["byNode"][2]["id"], "opt-a1");
    assert!(data["byNode"][3].is_null());
    assert!(!data.to_string().contains("Beta Corp"));
    assert!(!data.to_string().contains("B1"));

    // --- 4c. Denied field policy on BOTH graphs across all 5 surfaces ---
    let denied_field_queries = [
        // MSSQL Customer.internalNote
        (r#"{ customer(id: "cust-a1") { id internalNote } }"#.to_owned(), "alpha-vip-note"),
        (r#"{ order(id: "ord-a1") { customer { id internalNote } } }"#.to_owned(), "alpha-vip-note"),
        (r#"{ a: customer(id: "cust-a1") { internalNote } b: customer(id: "cust-a2") { internalNote } }"#.to_owned(), "alpha-vip-note"),
        (r#"{ _entities(representations: [{ __typename: "Customer", id: "cust-a1" }]) { ... on Customer { internalNote } } }"#.to_owned(), "alpha-vip-note"),
        (format!(r#"{{ _entities(representations: [{{ __typename: "Customer", NodeId: "{cust_a1_node}" }}]) {{ ... on Customer {{ internalNote }} }} }}"#), "alpha-vip-note"),
        // SQLite PickerOption.internalRank
        (r#"{ pickerOption(id: "opt-a1") { id internalRank } }"#.to_owned(), "10"),
        (r#"{ pickerOptionGroup(id: "grp-a1") { options { edges { node { id internalRank } } } } }"#.to_owned(), "10"),
        (r#"{ a: pickerOption(id: "opt-a1") { internalRank } b: pickerOption(id: "opt-a2") { internalRank } }"#.to_owned(), "10"),
        (r#"{ _entities(representations: [{ __typename: "PickerOption", id: "opt-a1" }]) { ... on PickerOption { internalRank } } }"#.to_owned(), "10"),
        (format!(r#"{{ _entities(representations: [{{ __typename: "PickerOption", NodeId: "{opt_a1_node}" }}]) {{ ... on PickerOption {{ internalRank }} }} }}"#), "10"),
    ];
    for (query, secret) in &denied_field_queries {
        let resp = schema
            .execute(Request::new(query.as_str()).data(alpha_no_sensitive.clone()))
            .await;
        assert_no_mssql_permission_denied(&resp, "4c denied field");
        assert!(
            !resp.errors.is_empty(),
            "denied field must error for unprivileged subject: {query}"
        );
        assert!(
            !resp.data.to_string().contains(secret),
            "denied field value leaked in {query}: {:?}",
            resp.data
        );
    }

    // --- 4d. Insufficient assurance (field-level + operation-level) on BOTH graphs across all 5 surfaces ---
    let unassured_alpha = full_subject("alice-unassured", "org-alpha", false);
    let field_assurance_queries = [
        // MSSQL Customer.creditLimit
        (r#"{ customer(id: "cust-a1") { id creditLimit } }"#.to_owned(), "50000"),
        (r#"{ order(id: "ord-a1") { customer { id creditLimit } } }"#.to_owned(), "50000"),
        (r#"{ a: customer(id: "cust-a1") { creditLimit } b: customer(id: "cust-a2") { creditLimit } }"#.to_owned(), "50000"),
        (r#"{ _entities(representations: [{ __typename: "Customer", id: "cust-a1" }]) { ... on Customer { creditLimit } } }"#.to_owned(), "50000"),
        (format!(r#"{{ _entities(representations: [{{ __typename: "Customer", NodeId: "{cust_a1_node}" }}]) {{ ... on Customer {{ creditLimit }} }} }}"#), "50000"),
        // SQLite PickerOption.auditTag
        (r#"{ pickerOption(id: "opt-a1") { id auditTag } }"#.to_owned(), "alpha-audit-p1"),
        (r#"{ pickerOptionGroup(id: "grp-a1") { options { edges { node { id auditTag } } } } }"#.to_owned(), "alpha-audit-p1"),
        (r#"{ a: pickerOption(id: "opt-a1") { auditTag } b: pickerOption(id: "opt-a2") { auditTag } }"#.to_owned(), "alpha-audit-p1"),
        (r#"{ _entities(representations: [{ __typename: "PickerOption", id: "opt-a1" }]) { ... on PickerOption { auditTag } } }"#.to_owned(), "alpha-audit-p1"),
        (format!(r#"{{ _entities(representations: [{{ __typename: "PickerOption", NodeId: "{opt_a1_node}" }}]) {{ ... on PickerOption {{ auditTag }} }} }}"#), "alpha-audit-p1"),
    ];
    for (query, secret) in &field_assurance_queries {
        let denied = schema
            .execute(Request::new(query.as_str()).data(unassured_alpha.clone()))
            .await;
        assert_no_mssql_permission_denied(&denied, "4d field assurance denied");
        assert_eq!(
            error_code(&denied).as_deref(),
            Some("FORBIDDEN"),
            "expected FORBIDDEN for unassured field read {query}, got {:?}",
            denied.errors
        );
        assert!(!denied.data.to_string().contains(secret));

        let allowed = schema
            .execute(Request::new(query.as_str()).data(alpha_full.clone()))
            .await;
        assert_no_mssql_permission_denied(&allowed, "4d field assurance allowed");
        assert!(
            allowed.errors.is_empty(),
            "assured subject must read {query}: {:?}",
            allowed.errors
        );
        assert!(allowed.data.to_string().contains(secret));
    }

    // Operation-level assurance on BOTH graphs using OperationAssuranceRegistry + AssuranceEnforcement.
    let mut assurance_builder = OperationAssuranceRegistry::builder(
        schema::graphql_orm_operation_catalog(),
        AssuranceSchemaConfig::legacy(),
    );
    assurance_builder.require(GraphqlOperationKind::Query, "customer", "erp.step-up")?;
    assurance_builder.require(
        GraphqlOperationKind::Query,
        "pickerOption",
        "picker.step-up",
    )?;
    let enforcement = AssuranceEnforcement::new(
        Arc::new(assurance_builder.build()?),
        Arc::new(MfaOperationAssuranceEvaluator),
    );
    let assured_schema = schema::try_schema_builder(schema::RootSetDatabases {
        erp: erp_db.clone(),
        picker: picker_db.clone(),
    })?
    .data(enforcement)
    .finish();

    let op_assurance_queries = [
        r#"{ customer(id: "cust-a1") { id name } }"#.to_owned(),
        r#"{ order(id: "ord-a1") { customer { id name } } }"#.to_owned(),
        r#"{ a: customer(id: "cust-a1") { name } b: customer(id: "cust-a2") { name } }"#.to_owned(),
        r#"{ _entities(representations: [{ __typename: "Customer", id: "cust-a1" }]) { ... on Customer { name } } }"#.to_owned(),
        format!(r#"{{ _entities(representations: [{{ __typename: "Customer", NodeId: "{cust_a1_node}" }}]) {{ ... on Customer {{ name }} }} }}"#),
        r#"{ pickerOption(id: "opt-a1") { id code } }"#.to_owned(),
        r#"{ pickerOptionGroup(id: "grp-a1") { options { edges { node { id code } } } } }"#.to_owned(),
        r#"{ a: pickerOption(id: "opt-a1") { code } b: pickerOption(id: "opt-a2") { code } }"#.to_owned(),
        r#"{ _entities(representations: [{ __typename: "PickerOption", id: "opt-a1" }]) { ... on PickerOption { code } } }"#.to_owned(),
        format!(r#"{{ _entities(representations: [{{ __typename: "PickerOption", NodeId: "{opt_a1_node}" }}]) {{ ... on PickerOption {{ code }} }} }}"#),
    ];
    for query in &op_assurance_queries {
        let denied = assured_schema
            .execute(Request::new(query.as_str()).data(unassured_alpha.clone()))
            .await;
        assert_no_mssql_permission_denied(&denied, "4d op assurance denied");
        assert_eq!(
            error_code(&denied).as_deref(),
            Some("STEP_UP_REQUIRED"),
            "operation assurance must refuse unassured {query}: {:?}",
            denied.errors
        );
        let allowed = assured_schema
            .execute(Request::new(query.as_str()).data(alpha_full.clone()))
            .await;
        assert_no_mssql_permission_denied(&allowed, "4d op assurance allowed");
        assert!(
            allowed.errors.is_empty(),
            "assured subject must pass {query}: {:?}",
            allowed.errors
        );
    }

    // --- 4e. Multi-scope subscription gate + live-session authority recheck ---
    // Subject with ONLY `picker.read` (missing `picker.freshness.read`) is denied at registration.
    let single_scope_subject = AuthSubject::builder("single-scope")
        .organization_id("org-alpha")
        .scopes(vec!["picker.read".to_owned()])
        .build();
    let mut denied_stream = Box::pin(schema.execute_stream(
        Request::new("subscription { pickerFreshnessChanged { id } }").data(single_scope_subject),
    ));
    let denied_item = timeout(Duration::from_secs(2), denied_stream.next())
        .await?
        .expect("denied subscription yields error");
    assert!(
        !denied_item.errors.is_empty(),
        "missing second scope must deny PickerFreshnessChanged"
    );

    // Authorized live subscriber receives an update, then has authority revoked;
    // the short `subscription_authority_recheck_interval` terminates/denies the stream.
    let live_subject = full_subject("alice-live-revoke", "org-alpha", true);
    let mut live_stream = Box::pin(
        schema.execute_stream(
            Request::new(
                "subscription { pickerFreshnessChanged { id pickerFreshness { generation status } } }",
            )
            .data(live_subject),
        ),
    );
    registered(&mut live_stream).await;

    // Deliver one live update before revocation to prove the stream is active.
    picker_db
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.update_by_id::<PickerFreshness>(
                    &"fresh-a1".to_owned(),
                    UpdatePickerFreshnessInput {
                        org_id: None,
                        generation: Some(3),
                        status: Some("pre-revoke".to_owned()),
                    },
                )
                .await?;
                Ok(())
            })
        })
        .await?;
    let pre_revoke_item = timeout(Duration::from_secs(3), live_stream.next())
        .await
        .expect("active subscriber receives pre-revocation event")
        .expect("pre-revocation event present");
    assert!(
        pre_revoke_item.errors.is_empty(),
        "{:?}",
        pre_revoke_item.errors
    );
    assert_eq!(
        pre_revoke_item.data.into_json()?["pickerFreshnessChanged"]["pickerFreshness"]["generation"],
        3
    );

    // Revoke live subject authority while stream is open and idle.
    revocations.revoke("alice-live-revoke");

    // Stream must terminate with FORBIDDEN on the next authority recheck tick
    // (interval = 1s; allow up to 4s for jitter).
    let revoked_item = timeout(Duration::from_secs(4), live_stream.next())
        .await
        .expect("revoked live subscription must terminate on recheck tick")
        .expect("revoked subscription yields terminal error");
    assert_eq!(
        error_code(&revoked_item).as_deref(),
        Some("FORBIDDEN"),
        "expected FORBIDDEN after live revocation, got {:?}",
        revoked_item.errors
    );
    assert!(
        timeout(Duration::from_secs(2), live_stream.next())
            .await?
            .is_none(),
        "stream must end after revocation error"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Criterion 5: Zero MSSQL DML/DDL/schema-management/restore + SQLite backup
// ---------------------------------------------------------------------------

async fn verify_criterion_5_zero_mssql_writes_and_sqlite_backup(
    schema: &schema::AppSchema,
    picker_db: &Database<SqliteBackend>,
    mssql_observer: &RecordingReadObserver,
    sa_ado: &str,
) -> TestResult {
    let alpha = full_subject("alice-alpha", "org-alpha", true);

    // Attempt a GraphQL mutation — rejected because Mutation type is absent.
    let mut_resp = schema
        .execute(
            Request::new(
                r#"mutation { createCustomer(input: { id: "x", orgId: "org-alpha", name: "X", internalNote: "n", creditLimit: 1 }) { success } }"#,
            )
            .data(alpha),
        )
        .await;
    assert_no_mssql_permission_denied(&mut_resp, "criterion 5 attempted mutation");
    assert!(
        !mut_resp.errors.is_empty(),
        "public GraphQL mutation must be rejected when Mutation root is absent"
    );

    // Run backup export strictly on the owned `picker` SQLite root set.
    let backup_descriptors = schema::picker::graphql_orm_backup_entities();
    assert_eq!(backup_descriptors.len(), 6);
    assert!(
        backup_descriptors
            .iter()
            .all(|desc| !desc.table_name.contains("dbo.")),
        "backup descriptors must contain only SQLite picker tables"
    );
    let mut snapshot = picker_db.begin_consistent_snapshot().await?;
    let mut exported_counts: BTreeMap<String, usize> = BTreeMap::new();
    for descriptor in &backup_descriptors {
        let rows = picker_db
            .export_table_rows(&mut snapshot, descriptor)
            .await?;
        exported_counts.insert(descriptor.table_name.clone(), rows.len());
    }
    drop(snapshot);
    assert_eq!(exported_counts.get("picker_option_groups"), Some(&3));
    assert_eq!(exported_counts.get("picker_options"), Some(&3));
    assert_eq!(exported_counts.get("picker_snapshots"), Some(&2));
    assert_eq!(exported_counts.get("customer_projections"), Some(&2));
    assert_eq!(exported_counts.get("item_projections"), Some(&2));
    assert_eq!(exported_counts.get("picker_freshness"), Some(&2));

    // Verify EVERY single observed MSSQL query is a read (`SELECT` / `WITH`).
    let observed_mssql = mssql_observer.snapshot();
    assert!(
        !observed_mssql.is_empty(),
        "expected live MSSQL read queries to be observed"
    );
    for (sql, _) in &observed_mssql {
        let trimmed = sql.trim_start().to_ascii_uppercase();
        assert!(
            trimmed.starts_with("SELECT ") || trimmed.starts_with("WITH "),
            "unexpected non-read MSSQL statement observed: {sql}"
        );
    }

    // Verify the MSSQL DML + DDL audit table is completely EMPTY after the entire run!
    let audit_count = count_mssql_audit_events(sa_ado).await?;
    assert_eq!(
        audit_count, 0,
        "MSSQL audit table must remain empty across the entire composed scenario"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// End-to-end live acceptance test orchestrating all criteria on one disposable
// SQL Server container + temp-file SQLite database
// ---------------------------------------------------------------------------

#[tokio::test]
async fn composed_root_sets_live_mssql_readonly_and_sqlite_managed_acceptance() -> TestResult {
    // 1. Start test-owned disposable SQL Server container & instrument it as `sa`.
    let mut mssql_owner = owned_mssql::OwnedSqlServer::start().await?;
    let sa_ado = mssql_owner.connection_string.clone();
    let ro_ado = setup_instrumented_mssql(&sa_ado).await?;

    // 2. Create temp-file SQLite database (RAII cleaned on drop).
    let sqlite_file = TempSqliteFile::create();

    let revocations = LiveRevocationState::default();
    let authority = ComposedAuthority {
        revocations: revocations.clone(),
    };
    let mssql_observer = RecordingReadObserver::default();
    let sqlite_observer = RecordingReadObserver::default();

    // 3. Build restricted read-only MSSQL handle (`erp_ro_user`, `ExternalReadOnly`).
    let ro_pool = graphql_orm::db::mssql::MssqlPool::connect_ado(&ro_ado).await?;
    let mut erp_db = Database::<MssqlBackend>::builder(ro_pool)
        .schema_policy(SchemaPolicy::ExternalReadOnly)
        .max_page_limit(Some(200))
        .build()
        .with_read_query_observer(mssql_observer.clone());
    erp_db.set_entity_policy(authority.clone());
    erp_db.set_row_policy(authority.clone());
    erp_db.set_field_policy(authority.clone());

    // 4. Build owned SQLite handle (`Managed`, short subscription recheck interval).
    let sqlite_pool = graphql_orm::sqlx::SqlitePool::connect(&sqlite_file.url()).await?;
    let mut picker_db = Database::<SqliteBackend>::builder(sqlite_pool)
        .schema_policy(SchemaPolicy::Managed)
        .max_page_limit(Some(200))
        .subscription_authority_recheck_interval(Duration::from_secs(1))
        .build()
        .with_read_query_observer(sqlite_observer.clone());
    picker_db.set_entity_policy(authority.clone());
    picker_db.set_row_policy(authority.clone());
    picker_db.set_field_policy(authority.clone());

    seed_sqlite_picker(&picker_db).await?;

    // 5. Assemble the composed schema via `compose_schema_roots!`.
    let schema: schema::AppSchema = schema::try_schema_builder(schema::RootSetDatabases {
        erp: erp_db.clone(),
        picker: picker_db.clone(),
    })?
    .finish();

    // 6. Execute all live acceptance criteria end-to-end.
    verify_criterion_1_sdl_catalog_router_parity(&schema).await?;
    verify_criterion_2_contexts_loaders_entities_and_fail_closed(
        &schema,
        &erp_db,
        &picker_db,
        &mssql_observer,
        &sqlite_observer,
        &sa_ado,
    )
    .await?;
    verify_criterion_3_sqlite_projections_and_changed_transactions(&schema, &picker_db).await?;
    verify_criterion_4_authorization_matrix_and_live_recheck(
        &schema,
        &erp_db,
        &picker_db,
        &revocations,
    )
    .await?;
    verify_criterion_5_zero_mssql_writes_and_sqlite_backup(
        &schema,
        &picker_db,
        &mssql_observer,
        &sa_ado,
    )
    .await?;

    // 7. Tear down handles and cleanly remove the disposable SQL Server container.
    drop(schema);
    drop(erp_db);
    drop(picker_db);
    drop(sqlite_file);
    mssql_owner.cleanup()?;
    Ok(())
}
