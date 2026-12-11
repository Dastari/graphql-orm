#[cfg(feature = "_mssql")]
use super::super::MssqlBackend;
#[cfg(feature = "postgres")]
use super::super::PostgresBackend;
#[cfg(feature = "sqlite")]
use super::super::SqliteBackend;
use super::super::core::{
    ColumnDef, EntityMetadata, IndexDef, RelationMetadata, SchemaPolicy, SearchIndexDef, SqlValue,
};
use super::super::dialect::{DatabaseBackend, SqlDialect};
use super::super::{DefaultBackend, OrmBackend};
use super::expressions::{FilterExpression, SortExpression};
use super::filter_sql::default_filter_expression;
use super::pagination::{ClientPaginationConfig, PaginationConfig};
use std::any::Any;

/// One default order term of a static entity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DefaultSortTerm {
    /// The column declaration as recorded in `FieldMetadata::name`.
    pub column: &'static str,
    /// The rendered column reference, including any table qualifier.
    pub expression: &'static str,
    /// Whether the values sort in descending order.
    pub descending: bool,
}

pub trait DatabaseEntity {
    const TABLE_NAME: &'static str;
    const PLURAL_NAME: &'static str;
    /// Compatibility accessor for the first primary-key column.
    const PRIMARY_KEY: &'static str;
    /// All primary-key columns in declaration order.
    const PRIMARY_KEYS: &'static [&'static str] = &[Self::PRIMARY_KEY];
    const SCHEMA_POLICY: Option<SchemaPolicy> = None;
    const DEFAULT_SORT: &'static str;
    /// Structured counterparts of the SQL terms in `DEFAULT_SORT`.
    /// Handwritten entities with a default order supply these for runtime conversion.
    /// With no structured terms, query helpers use the order text directly.
    const DEFAULT_SORT_TERMS: &'static [DefaultSortTerm] = &[];

    /// Explicit SQL Server column types keyed by rendered column name.
    #[doc(hidden)]
    const MSSQL_PARAMETER_TYPES: &'static [(&'static str, &'static str)] = &[];

    fn column_names() -> &'static [&'static str];
}

pub(crate) fn mssql_parameter_type<T: DatabaseEntity>(column: &str) -> Option<&'static str> {
    if T::MSSQL_PARAMETER_TYPES.is_empty() {
        return None;
    }
    let rendered = DatabaseBackend::Mssql.quote_identifier_path(column);
    T::MSSQL_PARAMETER_TYPES
        .iter()
        .find(|(name, _)| *name == rendered)
        .map(|(_, sql_type)| *sql_type)
}

pub trait DatabaseSchema {
    fn columns() -> &'static [ColumnDef];
    fn indexes() -> &'static [IndexDef];
    fn composite_unique_indexes() -> &'static [&'static [&'static str]];
    fn check_constraints() -> &'static [super::super::core::CheckConstraintDef] {
        &[]
    }
    /// Whether the entity's generated update requires `ExpectedVersion` or
    /// selects assurance per request (#851). Derive output overrides it;
    /// metadata built through a typed constructor then records the table.
    #[doc(hidden)]
    fn __gom_guarded_update() -> bool {
        false
    }
    /// Whether the entity's generated delete requires `ExpectedVersion`
    /// (#1171). Derive output overrides it; metadata built through a typed
    /// constructor then records the table.
    #[doc(hidden)]
    fn __gom_guarded_delete() -> bool {
        false
    }
    /// Whether the entity declares one or more `sort_normalizer` shadow
    /// columns (#1237). Derive output overrides it; metadata built through a
    /// typed constructor then records the table so static-to-runtime IR
    /// conversion fails closed.
    #[doc(hidden)]
    fn __gom_has_sort_keys() -> bool {
        false
    }
}

pub trait EntityRelations {
    fn relation_metadata() -> &'static [RelationMetadata] {
        &[]
    }
}

/// Compile-time declaration of persisted columns eligible for GraphQL relation reads.
///
/// Generated automatically by the entity derives, including metadata-only entities.
/// Hand-written relation targets must explicitly implement this contract: list every
/// persisted physical column (not its Rust or GraphQL alias), with `true` only when
/// it is readable, non-private and not input-only. Omitted columns fail closed.
/// Names are unquoted physical identifiers; the relation's backend determines SQL
/// case matching. Never mark a hidden column readable to bypass a relation check.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "relation target `{Self}` has no generated column-readability metadata",
    label = "readable relations require target column-readability metadata",
    note = "derive GraphQLEntity or GraphQLSchemaEntity with current graphql-orm macros, or explicitly implement GeneratedRelationReadability for a hand-written target"
)]
pub trait GeneratedRelationReadability {
    /// Every persisted physical column and its static GraphQL readability.
    const COLUMNS: &'static [(&'static str, bool)];
    /// Persisted physical columns with no generated GraphQL surface at all: not
    /// readable, filterable, orderable, subscribable, accepted as input or part
    /// of the primary key. Only these may be a relation's `server_only_key`
    /// target. The default is empty, so a hand-written target fails closed.
    const SERVER_ONLY_COLUMNS: &'static [&'static str] = &[];
    /// Persisted physical columns that stay off every public GraphQL projection
    /// (every field mapping the column is statically unreadable, not part of
    /// the primary key, not a version or searchable column, and marked
    /// `#[graphql(skip)]` when the derive does not generate the GraphQL
    /// object), while retaining repository writes or admitted non-read surfaces
    /// (such as typed filters, ordering or inputs). Eligible as an
    /// `internal_key(..., side = "target" | "both")` target. The default is
    /// empty, so a hand-written target fails closed.
    const INTERNAL_UNREADABLE_COLUMNS: &'static [&'static str] = &[];
    /// Persisted physical columns certified safe for by-match server-side joins
    /// (`internal_key(..., side = "source")`), where the target retains its
    /// existing admitted surface and the entity's table and column names
    /// satisfy the by-match loader's identifier safety rules (ASCII, at most
    /// 63 bytes, and no `__gom_` prefix). The default is empty, so a
    /// hand-written target fails closed.
    const INTERNAL_JOIN_COLUMNS: &'static [&'static str] = &[];
}

/// Compare two unquoted physical column names, folding ASCII case unless
/// `case_sensitive`.
const fn generated_relation_column_name_eq(left: &str, right: &str, case_sensitive: bool) -> bool {
    let left = left.as_bytes();
    let right = right.as_bytes();
    if left.len() != right.len() {
        return false;
    }
    let mut byte = 0;
    while byte < left.len() {
        let mut a = left[byte];
        let mut b = right[byte];
        if !case_sensitive {
            a = a.to_ascii_lowercase();
            b = b.to_ascii_lowercase();
        }
        if a != b {
            return false;
        }
        byte += 1;
    }
    true
}

/// Check whether `column` appears in a certified column list.
const fn generated_relation_column_in_list(
    columns: &[&str],
    column: &str,
    case_sensitive: bool,
) -> bool {
    let mut index = 0;
    while index < columns.len() {
        if generated_relation_column_name_eq(columns[index], column, case_sensitive) {
            return true;
        }
        index += 1;
    }
    false
}

/// Check a relation's `server_only_key` target column at compile time: it must
/// be declared server-only by the target's generated metadata. Unknown columns
/// and every column with any GraphQL surface fail closed.
#[doc(hidden)]
pub const fn generated_relation_column_is_server_only(
    columns: &[&str],
    column: &str,
    case_sensitive: bool,
) -> bool {
    generated_relation_column_in_list(columns, column, case_sensitive)
}

/// Check an `internal_key(..., side = "target" | "both")` target column at
/// compile time: every field mapping the physical column must stay off public
/// GraphQL projections and primary-key surfaces while retaining repository
/// writes or other admitted non-read surfaces.
#[doc(hidden)]
pub const fn generated_relation_column_is_internal_unreadable(
    columns: &[&str],
    column: &str,
    case_sensitive: bool,
) -> bool {
    generated_relation_column_in_list(columns, column, case_sensitive)
}

/// Check an `internal_key(..., side = "source")` target column at compile time:
/// it must be a declared persisted physical column on an identifier-safe
/// target entity.
#[doc(hidden)]
pub const fn generated_relation_column_is_internal_join_target(
    columns: &[&str],
    column: &str,
    case_sensitive: bool,
) -> bool {
    generated_relation_column_in_list(columns, column, case_sensitive)
}

/// Check a generated relation's physical target column at compile time.
///
/// Unknown columns and any unreadable matching declaration fail closed. PostgreSQL
/// uses case-sensitive normalized SQL names; SQLite and MSSQL fold ASCII case.
#[doc(hidden)]
pub const fn generated_relation_column_is_readable(
    columns: &[(&str, bool)],
    column: &str,
    case_sensitive: bool,
) -> bool {
    let mut found = false;
    let mut index = 0;
    while index < columns.len() {
        let (name, readable) = columns[index];
        let left = name.as_bytes();
        let right = column.as_bytes();
        let mut equal = left.len() == right.len();
        let mut byte = 0;
        while equal && byte < left.len() {
            let mut a = left[byte];
            let mut b = right[byte];
            if !case_sensitive {
                a = a.to_ascii_lowercase();
                b = b.to_ascii_lowercase();
            }
            equal = a == b;
            byte += 1;
        }
        if equal {
            if !readable {
                return false;
            }
            found = true;
        }
        index += 1;
    }
    found
}

pub trait DatabaseSearchSchema {
    fn search_index() -> Option<&'static SearchIndexDef> {
        None
    }
}

/// Repository authorization metadata for one persisted field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RepositoryFieldPolicyDef {
    /// Rust field identifier used by generated projections.
    pub rust_name: &'static str,
    /// Public API/policy field identity after configured naming rules.
    pub api_name: &'static str,
    /// Optional repository read-policy key.
    pub read_policy: Option<&'static str>,
    /// Optional repository write-policy key.
    pub write_policy: Option<&'static str>,
    /// Whether generated diagnostics and debug output must redact the value.
    pub sensitive: bool,
}

/// Fixed GraphQL name of the read-only field that every entity with a managed
/// record version exposes. It never follows the selected field case, so a
/// client recognises a type's record version by this name alone.
pub const RECORD_VERSION_FIELD: &str = "RecordVersion";

/// An ORM entity with a table mapping, schema, relations, and optional search metadata.
pub trait Entity: DatabaseEntity + DatabaseSchema + EntityRelations + DatabaseSearchSchema {
    /// Return the entity's declared name.
    fn entity_name() -> &'static str;
    /// Return the entity's persisted mapping and policy declarations.
    fn metadata() -> &'static EntityMetadata;

    /// Whether the entity's declaration records an explicit policy decision:
    /// an entity `read_policy` or `write_policy`, an entity-level
    /// `auth = "none"`, or the `policy = "open"` marker that states it is
    /// deliberately open to every subject the schema's `auth` setting admits. `schema_roots!` checks it at compile
    /// time under `require_policies: true`. It changes nothing at run time.
    /// Handwritten implementations default to `false`.
    const POLICY_DECISION_DECLARED: bool = false;

    /// Public field name of the entity's managed record version, if it has one.
    ///
    /// Generated entities with `#[graphql_orm(version = "managed")]` return the
    /// declared field's GraphQL name; the same value is also exposed as
    /// [`RECORD_VERSION_FIELD`]. CAS-only versions return none.
    fn managed_version_field() -> Option<&'static str> {
        None
    }

    /// Returns optional public semantic descriptions emitted by the derive.
    /// Handwritten implementations remain source-compatible and return none.
    fn graphql_semantic_metadata() -> Option<&'static super::super::GraphqlEntitySemanticMetadata> {
        None
    }

    /// The field holding a record's expiry time and its encoding, declared
    /// with `#[graphql_entity(lifetime(field = "...", ...))]`. Descriptive
    /// only: the ORM never hides or removes a row because it has expired.
    /// Handwritten implementations return none.
    fn graphql_lifetime() -> Option<super::super::GraphqlEntityLifetimeMetadata> {
        None
    }

    /// Persisted field policy metadata used by non-GraphQL repository paths.
    fn repository_field_policies() -> &'static [RepositoryFieldPolicyDef] {
        &[]
    }

    /// Serialized JSON keys for sensitive persisted fields, including any
    /// `#[serde(rename = "...")]` or `#[serde(rename_all = "...")]` names.
    #[doc(hidden)]
    fn __gom_sensitive_json_keys() -> &'static [&'static str] {
        &[]
    }

    /// Handwritten resolver fields hosted by the generated GraphQL object,
    /// declared with `#[graphql_orm(object_fields)]` and
    /// `#[graphql_orm::graphql_object_fields]`. They are computed and
    /// read-only: none is a column, a filter, an ordering or an aggregate.
    fn computed_object_fields() -> &'static [super::super::ComputedObjectFieldDef] {
        &[]
    }

    /// Subscription availability and read policy for one public field identity.
    /// Unknown fields fail closed during event preflight. Derives also include
    /// relation availability and subscription-specific scalar restrictions.
    fn subscription_field_policy(
        field: &str,
    ) -> Option<(&'static str, bool, Option<&'static str>)> {
        Self::repository_field_policies()
            .iter()
            .find(|definition| definition.api_name == field)
            .map(|definition| (definition.api_name, true, definition.read_policy))
    }

    /// Type-erased record used by repository row/field policy callbacks.
    ///
    /// The source-compatible default supplies no record. Generated
    /// repository-only entities override it; callers then fail closed if an
    /// application row policy requires a record from a third-party entity that
    /// has not opted into this capability.
    fn repository_policy_record(&self) -> Option<&(dyn Any + Send + Sync)> {
        None
    }

    /// Authorize fields supplied by a generated repository create input.
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    fn authorize_repository_create_fields<'a, B: OrmBackend>(
        _db: &'a crate::db::Database<B>,
        _input: &'a (dyn Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, crate::Result<()>> {
        Box::pin(async { Ok(()) })
    }

    /// Authorize fields supplied by a generated repository update input.
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    fn authorize_repository_update_fields<'a, B: OrmBackend>(
        _db: &'a crate::db::Database<B>,
        _existing: Option<&'a (dyn Any + Send + Sync)>,
        _input: &'a (dyn Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, crate::Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

/// Optional generated PostgreSQL row-level security metadata for an entity.
///
/// Entities without `#[graphql_rls]` use the default `None` implementation and
/// keep existing schema-management behavior.
pub trait DatabaseRls {
    /// Return generated RLS metadata for this entity, when configured.
    fn rls_metadata() -> Option<&'static super::super::core::RlsEntityMetadata> {
        None
    }
}

pub trait FromSqlRow<B: OrmBackend = DefaultBackend>: Sized {
    fn from_row(row: &B::Row) -> crate::Result<Self>;
}

pub trait DatabaseFilter {
    /// Validate a filter before any database work.
    ///
    /// Generated filters use this checked seam for constraints that cannot be
    /// represented by the historical infallible SQL-rendering interface.
    fn validate(&self) -> crate::Result<()> {
        Ok(())
    }

    fn to_sql_conditions(&self) -> (Vec<String>, Vec<SqlValue>);
    fn is_empty(&self) -> bool;

    /// Stable caller-visible filter intent for keyset cursor binding.
    /// This must exclude private authorization predicates and policy parameters.
    /// Handwritten filters retain their existing cursor behavior by default.
    fn keyset_filter_identity(&self) -> Option<String> {
        None
    }

    /// Whether this filter carries request-authorized non-scalar predicates.
    /// Generated relation filters supply this evidence only after preparation.
    fn has_request_authorized_predicates(&self) -> bool {
        false
    }

    /// Public field identities referenced by active predicates.
    ///
    /// Generated filters override this so aggregate execution can authorize
    /// every predicate field before the database observes it. Handwritten
    /// filters must provide field identities or request authorization evidence.
    fn referenced_fields(&self) -> Vec<&'static str> {
        Vec::new()
    }

    /// Whether active predicates in this filter depend on a server-supplied
    /// [`super::super::PolicyClock`].
    fn requires_policy_clock(&self) -> bool {
        false
    }

    /// Whether active predicates in this filter reference any derived scalar.
    #[doc(hidden)]
    fn has_derived_filters(&self) -> bool {
        false
    }

    /// The server-supplied [`super::super::PolicyClock`] bound to this filter, if any.
    fn policy_clock(&self) -> Option<super::super::PolicyClock> {
        None
    }

    /// Render SQL conditions using an explicit server [`super::super::PolicyClock`].
    fn to_sql_conditions_at_clock(
        &self,
        _clock: super::super::PolicyClock,
    ) -> (Vec<String>, Vec<SqlValue>) {
        self.to_sql_conditions()
    }

    /// Render generated search conditions bound to `table` using an explicit
    /// server [`super::super::PolicyClock`].
    #[doc(hidden)]
    fn to_sql_search_conditions_at_clock(
        &self,
        backend: DatabaseBackend,
        table: &str,
        _clock: super::super::PolicyClock,
    ) -> (Vec<String>, Vec<SqlValue>) {
        self.to_sql_search_conditions(backend, table)
    }

    /// Render SQL prefilter conditions using an explicit server [`super::super::PolicyClock`].
    #[doc(hidden)]
    fn to_sql_prefilter_conditions_at_clock(
        &self,
        backend: DatabaseBackend,
        _clock: super::super::PolicyClock,
    ) -> (Vec<String>, Vec<SqlValue>) {
        self.to_sql_prefilter_conditions(backend)
    }

    /// Validate all non-clock aspects of this filter before a server clock is
    /// bound to the query.
    #[doc(hidden)]
    fn validate_without_clock(&self) -> crate::Result<()> {
        self.validate()
    }

    /// Evaluate an in-memory predicate using one query-scoped calendar date and
    /// optional server [`super::super::PolicyClock`].
    #[doc(hidden)]
    fn matches_entity_at_clock(
        &self,
        entity: &(dyn Any + Send + Sync),
        calendar_today: super::super::CalendarDate,
        _clock: Option<super::super::PolicyClock>,
    ) -> crate::Result<bool> {
        self.matches_entity_at(entity, calendar_today)
    }

    /// Return true when at least one predicate must be evaluated against decoded
    /// Rust entities instead of being rendered entirely into SQL.
    fn requires_in_memory_filtering(&self, _backend: DatabaseBackend) -> bool {
        false
    }

    /// Return SQL predicates that are safe to apply before a residual in-memory
    /// matcher runs.
    ///
    /// Generated filters override this for backends such as SQLite spatial
    /// fallback, where ordinary field predicates can still shrink the candidate
    /// set before exact topology checks run in Rust.
    fn to_sql_prefilter_conditions(
        &self,
        backend: DatabaseBackend,
    ) -> (Vec<String>, Vec<SqlValue>) {
        if self.requires_in_memory_filtering(backend) {
            (Vec::new(), Vec::new())
        } else {
            self.to_sql_conditions()
        }
    }

    /// Render generated search conditions bound to the entity table.
    #[doc(hidden)]
    fn to_sql_search_conditions(
        &self,
        backend: DatabaseBackend,
        _table: &str,
    ) -> (Vec<String>, Vec<SqlValue>) {
        if self.requires_in_memory_filtering(backend) {
            self.to_sql_prefilter_conditions(backend)
        } else {
            self.to_sql_conditions()
        }
    }

    fn matches_entity(&self, _entity: &(dyn Any + Send + Sync)) -> crate::Result<bool> {
        Ok(true)
    }

    /// Evaluate an in-memory predicate using one query-scoped calendar date.
    #[doc(hidden)]
    fn matches_entity_at(
        &self,
        entity: &(dyn Any + Send + Sync),
        _calendar_today: super::super::CalendarDate,
    ) -> crate::Result<bool> {
        self.matches_entity(entity)
    }

    /// This filter's conditions as one expression, each condition with as
    /// many of the filter's bind values as it has placeholders.
    ///
    /// [`Self::to_sql_conditions`] is called once. Where the ORM composes
    /// the filter with a read policy (`ReadPredicate::from_filter`,
    /// related-row filters, aggregates under a row policy) it makes this
    /// call for the executing dialect and refuses a filter whose
    /// placeholders in total differ from its values with
    /// `AUTHORIZATION_MISCONFIGURED`: no value is dropped or moved.
    /// Called directly, the conditions are divided as written.
    fn to_filter_expression(&self) -> Option<FilterExpression> {
        let (conditions, values) = self.to_sql_conditions();
        default_filter_expression(&conditions, &values)
    }

    /// Validate and convert this filter to the backend-neutral query IR.
    fn to_filter_expression_checked(&self) -> crate::Result<Option<FilterExpression>> {
        self.validate()?;
        Ok(self.to_filter_expression())
    }
}

pub(super) fn invalid_filter_input() -> sqlx::Error {
    crate::graphql::errors::sqlx_error_from_public(
        crate::graphql::errors::OrmPublicError::new(
            crate::graphql::errors::OrmErrorCode::InvalidInput,
        )
        .with_internal("generated filter validation failed"),
    )
}

pub trait DatabaseOrderBy {
    fn to_sql_order(&self) -> Option<String>;

    fn requires_context(&self) -> bool {
        false
    }

    fn to_sort_expression(&self) -> Option<SortExpression> {
        self.to_sql_order().map(SortExpression::unbound)
    }

    /// Report whether this order may be rendered on a policy-aware read.
    ///
    /// Generated inputs return an error when an `order_aggregate` term is set
    /// but was not authorized for the current request. Every query builder
    /// treats that as invalid input and refuses to execute, so related-row
    /// counts never bypass the target's read visibility.
    fn validate_order(&self) -> crate::Result<()> {
        Ok(())
    }

    /// Public field identities this order reads.
    ///
    /// Generated order inputs report every scalar field they sort by so the
    /// field's read policy is authorized before any SQL. Handwritten orders
    /// keep the source-compatible empty default.
    fn referenced_fields(&self) -> Vec<&'static str> {
        Vec::new()
    }

    /// Resolve an ordering expression whose bind values come from trusted
    /// server context rather than GraphQL input.
    fn to_sort_expression_with_context(
        &self,
        ctx: &async_graphql::Context<'_>,
    ) -> async_graphql::Result<Option<SortExpression>> {
        if self.requires_policy_clock() {
            let clock = super::super::require_policy_clock(ctx)?;
            return Ok(self.to_sort_expression_at_clock(clock));
        }
        Ok(self.to_sort_expression())
    }

    /// Whether active ordering terms depend on a server-supplied
    /// [`super::super::PolicyClock`].
    fn requires_policy_clock(&self) -> bool {
        false
    }

    /// Whether active ordering terms reference any derived scalar.
    #[doc(hidden)]
    fn has_derived_orders(&self) -> bool {
        false
    }

    /// Render active ordering terms using an explicit server
    /// [`super::super::PolicyClock`].
    fn to_sort_expression_at_clock(
        &self,
        _clock: super::super::PolicyClock,
    ) -> Option<SortExpression> {
        self.to_sort_expression()
    }
}

/// One orderable field of a generated entity, for ordering with explicit
/// precedence.
///
/// The entity derives generate `<Entity>OrderField`, an enum with one variant
/// per field of `<Entity>OrderByInput`, and implement this trait for it. A
/// field and a direction make the single-field order input that
/// `order_by` accepts, so `order_by_fields([(Field::A, Asc), (Field::B, Asc)])`
/// equals `.order_by({a: Asc}).order_by({b: Asc})` and sorts by `a` first
/// whatever the declaration order of the entity's fields.
pub trait DatabaseOrderField: Copy {
    /// The generated order input this field belongs to.
    type OrderBy: DatabaseOrderBy;

    /// The order input that sorts by this field only.
    fn order(self, direction: OrderDirection) -> Self::OrderBy;
}

/// Internal bridge used by the generated complex-object composition macro.
///
/// This is public only because macro expansion occurs in the consuming crate.
#[doc(hidden)]
pub trait GeneratedRelationsObject {
    type Object<'a>: crate::async_graphql::ObjectType
    where
        Self: 'a;

    /// GraphQL names of the generated identity fields (`NodeId`, `RecordVersion`)
    /// that the composed object serves.
    const GENERATED_IDENTITY_FIELDS: &'static [&'static str];

    fn generated_relations_object(&self) -> Self::Object<'_>;
}

/// Whether `names` contains `name`, usable in constant evaluation.
#[doc(hidden)]
pub const fn generated_field_names_contain(names: &[&str], name: &str) -> bool {
    let mut index = 0;
    while index < names.len() {
        let candidate = names[index].as_bytes();
        let wanted = name.as_bytes();
        if candidate.len() == wanted.len() {
            let mut byte = 0;
            while byte < wanted.len() && candidate[byte] == wanted[byte] {
                byte += 1;
            }
            if byte == wanted.len() {
                return true;
            }
        }
        index += 1;
    }
    false
}

/// Internal proof that `GraphQLRelations` mounted the generated identity fields.
///
/// `GraphQLEntity` requires it for a `#[graphql(complex)]` entity with `node_id`
/// whose complex object it does not own, so a resolvable `NodeId` key is never
/// declared without its field.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` declares `node_id` on a `#[graphql(complex)]` SimpleObject entity, but nothing adds the `NodeId` field to its complex object",
    label = "`NodeId` is not mounted on this complex object",
    note = "add `#[graphql_orm(compose_complex_object)]` to the entity and replace `#[ComplexObject]` with `#[graphql_orm::graphql_complex_object]` on its handwritten impl; the generated `NodeId` and `RecordVersion` are then composed with the handwritten fields",
    note = "an entity with no handwritten complex fields can instead derive `GraphQLRelations`, which adds them to the complex object it generates"
)]
pub trait GeneratedComplexIdentityFields {}

/// Internal proof that `#[graphql_complex_object]` mounted the composed object.
///
/// `GraphQLEntity` requires it when it owns the composed object of a `node_id`
/// entity, so a plain `#[ComplexObject]` cannot leave the key without its field.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` declares `node_id` and `compose_complex_object`, but no `#[graphql_complex_object]` impl mounts the generated `NodeId`",
    label = "`NodeId` is not mounted on this complex object",
    note = "replace `#[ComplexObject]` with `#[graphql_orm::graphql_complex_object]` on the entity's handwritten impl"
)]
pub trait GeneratedComplexObjectMounted {}

#[derive(async_graphql::Enum, Copy, Clone, Debug, Eq, PartialEq)]
pub enum OrderDirection {
    Asc,
    Desc,
}

impl OrderDirection {
    pub fn to_sql(self) -> &'static str {
        match self {
            Self::Asc => "ASC",
            Self::Desc => "DESC",
        }
    }
}

impl DatabaseFilter for () {
    fn to_sql_conditions(&self) -> (Vec<String>, Vec<SqlValue>) {
        (Vec::new(), Vec::new())
    }

    fn is_empty(&self) -> bool {
        true
    }
}

impl DatabaseOrderBy for () {
    fn to_sql_order(&self) -> Option<String> {
        None
    }
}

#[derive(
    async_graphql::Enum, serde::Serialize, serde::Deserialize, Copy, Clone, Debug, Eq, PartialEq,
)]
pub enum ChangeAction {
    Created,
    Updated,
    Deleted,
}

#[derive(
    async_graphql::Enum, serde::Serialize, serde::Deserialize, Copy, Clone, Debug, Eq, PartialEq,
)]
pub enum ChangeKind {
    Direct,
    Propagated,
}

#[derive(async_graphql::InputObject, Clone, Debug, Default)]
#[cfg_attr(
    graphql_orm_field_case = "pascal",
    graphql(rename_fields = "PascalCase")
)]
#[cfg_attr(
    graphql_orm_field_case = "snake",
    graphql(rename_fields = "snake_case")
)]
#[cfg_attr(
    graphql_orm_field_case = "screaming_snake",
    graphql(rename_fields = "SCREAMING_SNAKE_CASE")
)]
#[cfg_attr(graphql_orm_field_case = "lower", graphql(rename_fields = "lowercase"))]
#[cfg_attr(graphql_orm_field_case = "upper", graphql(rename_fields = "UPPERCASE"))]
pub struct SubscriptionFilterInput {
    /// Restrict delivered actions; an empty list matches no events.
    pub actions: Option<Vec<ChangeAction>>,
    /// Unsupported compatibility placeholder. Supplying any value is rejected
    /// with INVALID_INPUT at generated subscription admission.
    pub dummy: Option<bool>,
}

pub trait PoolProvider<B: OrmBackend = DefaultBackend> {
    fn pool(&self) -> &B::Pool;

    fn pagination_config(&self) -> PaginationConfig {
        PaginationConfig::default()
    }

    /// Client pagination policy; existing providers keep the default clamping behavior.
    fn client_pagination_config(&self) -> ClientPaginationConfig {
        self.pagination_config().into()
    }

    /// Observe a completed read without disclosing parameter values.
    fn observe_read(&self, _sql: &str, _rows: usize) {}
}

pub trait DatabaseExecutor<B: OrmBackend = DefaultBackend>: PoolProvider<B> {
    fn backend(&self) -> DatabaseBackend {
        B::DIALECT
    }
}

#[cfg(feature = "sqlite")]
impl PoolProvider<SqliteBackend> for sqlx::SqlitePool {
    fn pool(&self) -> &<SqliteBackend as OrmBackend>::Pool {
        self
    }
}

#[cfg(feature = "sqlite")]
impl DatabaseExecutor<SqliteBackend> for sqlx::SqlitePool {}

#[cfg(feature = "postgres")]
impl PoolProvider<PostgresBackend> for sqlx::PgPool {
    fn pool(&self) -> &<PostgresBackend as OrmBackend>::Pool {
        self
    }
}

#[cfg(feature = "postgres")]
impl DatabaseExecutor<PostgresBackend> for sqlx::PgPool {}

#[cfg(feature = "_mssql")]
impl PoolProvider<MssqlBackend> for crate::db::mssql::MssqlPool {
    fn pool(&self) -> &<MssqlBackend as OrmBackend>::Pool {
        self
    }
}

#[cfg(feature = "_mssql")]
impl DatabaseExecutor<MssqlBackend> for crate::db::mssql::MssqlPool {}

impl<B: OrmBackend> PoolProvider<B> for crate::db::Database<B> {
    fn observe_read(&self, sql: &str, rows: usize) {
        crate::db::Database::observe_read(self, sql, rows);
    }

    fn pool(&self) -> &B::Pool {
        self.pool()
    }

    fn pagination_config(&self) -> PaginationConfig {
        crate::db::Database::pagination_config(self)
    }

    fn client_pagination_config(&self) -> ClientPaginationConfig {
        crate::db::Database::client_pagination_config(self)
    }
}

impl<B: OrmBackend> DatabaseExecutor<B> for crate::db::Database<B> {}
