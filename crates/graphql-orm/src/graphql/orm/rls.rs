use super::core::{
    RlsEntityMetadata, RlsOperation, RlsOperationPolicy, RlsPolicyPlan, RlsSchemaModel,
    SchemaPolicy, SchemaTarget,
};
use super::dialect::{DatabaseBackend, SqlDialect};

#[cfg(feature = "postgres")]
mod postgres;

#[cfg(feature = "postgres")]
pub(crate) use postgres::*;

/// One PostgreSQL helper function the RLS plan installs in `graphql_orm`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RlsHelperFunction {
    /// Function name in schema `graphql_orm`.
    pub(crate) name: &'static str,
    /// Arguments, as `pg_get_function_identity_arguments` renders them.
    pub(crate) arguments: &'static str,
    /// Result type, as `pg_get_function_result` renders it.
    pub(crate) returns: &'static str,
    /// `LANGUAGE sql` body, exactly as stored in `pg_proc.prosrc`.
    pub(crate) body: &'static str,
}

/// The helper functions RLS predicates call. Each is `LANGUAGE sql STABLE`,
/// `SECURITY INVOKER`, not `STRICT`, with no `SET` options.
pub(crate) const RLS_HELPER_FUNCTIONS: &[RlsHelperFunction] = &[
    RlsHelperFunction {
        name: "current_user_id",
        arguments: "",
        returns: "text",
        body: " SELECT NULLIF(current_setting('app.user_id', true), '') ",
    },
    RlsHelperFunction {
        name: "current_subject",
        arguments: "",
        returns: "text",
        body: " SELECT NULLIF(current_setting('app.subject', true), '') ",
    },
    RlsHelperFunction {
        name: "current_tenant_id",
        arguments: "",
        returns: "text",
        body: " SELECT NULLIF(current_setting('app.tenant_id', true), '') ",
    },
    RlsHelperFunction {
        name: "current_roles",
        arguments: "",
        returns: "text[]",
        body: " SELECT ARRAY(SELECT jsonb_array_elements_text(COALESCE(NULLIF(current_setting('app.roles', true), '')::jsonb, '[]'::jsonb))) ",
    },
    RlsHelperFunction {
        name: "current_scopes",
        arguments: "",
        returns: "text[]",
        body: " SELECT ARRAY(SELECT jsonb_array_elements_text(COALESCE(NULLIF(current_setting('app.scopes', true), '')::jsonb, '[]'::jsonb))) ",
    },
    RlsHelperFunction {
        name: "claims",
        arguments: "",
        returns: "jsonb",
        body: " SELECT COALESCE(NULLIF(current_setting('app.claims', true), '')::jsonb, '{}'::jsonb) ",
    },
    RlsHelperFunction {
        name: "has_scope",
        arguments: "scope text",
        returns: "boolean",
        body: " SELECT scope = ANY(graphql_orm.current_scopes()) ",
    },
];

/// Render deterministic PostgreSQL helper function SQL for RLS predicates.
///
/// The helpers read transaction-local `app.*` settings set from
/// [`DbAuthContext`](crate::graphql::orm::DbAuthContext).
pub fn postgres_rls_helper_sql() -> Vec<String> {
    let mut statements = vec!["CREATE SCHEMA IF NOT EXISTS graphql_orm".to_string()];
    statements.extend(RLS_HELPER_FUNCTIONS.iter().map(|helper| {
        format!(
            "CREATE OR REPLACE FUNCTION graphql_orm.{}({}) RETURNS {} LANGUAGE sql STABLE AS $${}$$",
            helper.name, helper.arguments, helper.returns, helper.body
        )
    }));
    statements
}

/// Fail closed when a generated GraphQL resolver reaches a PostgreSQL RLS
/// entity without request database authorization.
///
/// Generated resolvers call this before database work for every entity they
/// read or write. For a PostgreSQL entity with `#[graphql_rls]` metadata under
/// [`AuthorizationMode::DeclaredPoliciesRequired`] or stricter, the request
/// must carry a [`DbAuthContext`](super::DbAuthContext), or the named trusted
/// bypass [`SystemAccess`](crate::graphql::auth::SystemAccess). Otherwise this
/// returns an `AUTHORIZATION_MISCONFIGURED` error rather than running the query
/// without `app.*` settings. Non-RLS entities, other backends and
/// [`AuthorizationMode::LegacyPermissive`] are unaffected.
///
/// [`AuthorizationMode::DeclaredPoliciesRequired`]: crate::graphql::auth::AuthorizationMode::DeclaredPoliciesRequired
/// [`AuthorizationMode::LegacyPermissive`]: crate::graphql::auth::AuthorizationMode::LegacyPermissive
pub fn ensure_rls_request_context<T, B>(
    ctx: &async_graphql::Context<'_>,
    entity_name: &'static str,
) -> async_graphql::Result<()>
where
    T: super::DatabaseRls,
    B: super::OrmBackend,
{
    if B::DIALECT != DatabaseBackend::Postgres || T::rls_metadata().is_none() {
        return Ok(());
    }
    let mode = crate::db::request_database_opt::<B>(ctx)
        .map(crate::db::Database::authorization_mode)
        .unwrap_or_default();
    rls_request_context_by_mode(ctx, entity_name, mode)
}

/// [`ensure_rls_request_context`] under the authorization mode of the
/// database that serves entity `T` itself, which is the only database a
/// schema serving several root sets on one backend has for it.
#[doc(hidden)]
pub fn __ensure_entity_rls_request_context<T, B>(
    ctx: &async_graphql::Context<'_>,
    entity_name: &'static str,
) -> async_graphql::Result<()>
where
    T: super::DatabaseRls + 'static,
    B: super::OrmBackend,
{
    if B::DIALECT != DatabaseBackend::Postgres || T::rls_metadata().is_none() {
        return Ok(());
    }
    let mode = crate::db::request_entity_database_opt::<T, B>(ctx)
        .map(crate::db::Database::authorization_mode)
        .unwrap_or_default();
    rls_request_context_by_mode(ctx, entity_name, mode)
}

fn rls_request_context_by_mode(
    ctx: &async_graphql::Context<'_>,
    entity_name: &'static str,
    mode: crate::graphql::auth::AuthorizationMode,
) -> async_graphql::Result<()> {
    if mode == crate::graphql::auth::AuthorizationMode::LegacyPermissive
        || ctx.data_opt::<super::DbAuthContext>().is_some()
        || ctx
            .data_opt::<crate::graphql::auth::SystemAccess>()
            .is_some()
    {
        return Ok(());
    }
    Err(crate::graphql::errors::OrmPublicError::new(
        crate::graphql::errors::OrmErrorCode::AuthorizationMisconfigured,
    )
    .with_internal(format!(
        "entity {entity_name} declares PostgreSQL row-level security but the request carries no DbAuthContext"
    ))
    .into_graphql_error())
}

/// Build the RLS portion of a full schema target plan.
///
/// Statements are produced only for PostgreSQL under `Managed` or `PlanOnly`.
/// External policies and non-Postgres backends intentionally produce an empty
/// plan.
pub fn build_rls_policy_plan(
    backend: DatabaseBackend,
    policy: SchemaPolicy,
    target: &RlsSchemaModel,
) -> RlsPolicyPlan {
    let include_rls = backend == DatabaseBackend::Postgres
        && matches!(policy, SchemaPolicy::Managed | SchemaPolicy::PlanOnly)
        && !target.entities.is_empty();
    let mut statements = Vec::new();

    if include_rls {
        statements.extend(postgres_rls_helper_sql());
        for entity in sorted_entities(target) {
            statements.extend(render_postgres_entity_rls_sql(entity));
        }
    }

    RlsPolicyPlan {
        backend: backend.name(),
        target_rls_hash: target.stable_hash(),
        statements,
    }
}

/// Build the complete RLS portion of a full schema target plan.
///
/// In addition to [`build_rls_policy_plan`], this covers the ORM-managed
/// tables that hold tenant data on behalf of RLS entities:
///
/// - each RLS entity's PostgreSQL search document table
///   (`__graphql_orm_search_<table>`) gets `ENABLE`, `FORCE` (when the entity
///   forces RLS) and per-command policies that expose a document only while
///   its base row is visible, plus a `BEFORE DELETE` trigger on the base table
///   that removes the document while the base row is still visible;
/// - an existing `__graphql_orm_change_log` gets RLS enabled with no
///   policies, so a role subject to RLS can neither read nor write it.
///
/// With the `change-journal` feature, the plan also creates the change
/// journal and its database-side recorder: a `SECURITY DEFINER` trigger
/// function and an `AFTER INSERT OR UPDATE OR DELETE` row trigger on every
/// single-key table in the target. Each trigger records the journal's
/// schema when it is created.
///
/// Statements are produced only for PostgreSQL under `Managed` or `PlanOnly`,
/// when the target declares at least one RLS entity or the `change-journal`
/// feature is enabled.
pub fn build_schema_target_rls_plan(
    backend: DatabaseBackend,
    policy: SchemaPolicy,
    target: &SchemaTarget,
) -> RlsPolicyPlan {
    let mut plan = build_rls_policy_plan(backend, policy, &target.rls);
    #[cfg(feature = "postgres")]
    postgres::append_schema_target_rls_statements(backend, policy, target, &mut plan);
    #[cfg(not(feature = "postgres"))]
    let _ = &mut plan;
    plan
}

/// Name of the ORM-managed change journal table.
pub(crate) const CHANGE_LOG_TABLE: &str = "__graphql_orm_change_log";

/// Trigger name used on every RLS base table with a search index.
pub(crate) const SEARCH_DELETE_TRIGGER: &str = "graphql_orm_search_delete";

/// Trigger function that removes a base row's search document.
pub(crate) const SEARCH_DELETE_FUNCTION: &str = "delete_search_document";

/// Drop the search-document delete trigger from `base_table`, if present.
#[cfg_attr(
    not(any(feature = "sqlite", feature = "postgres", feature = "_mssql")),
    allow(dead_code)
)]
pub(crate) fn render_drop_search_delete_trigger_sql(base_table: &str) -> String {
    let backend = DatabaseBackend::Postgres;
    let base = backend.render_identifier_path(base_table);
    format!(
        "DO $graphql_orm$ BEGIN IF pg_catalog.to_regclass({}) IS NOT NULL THEN DROP TRIGGER IF EXISTS {} ON {}; END IF; END $graphql_orm$",
        sql_string_literal(&base),
        backend.quote_identifier(SEARCH_DELETE_TRIGGER),
        base,
    )
}

/// Body of `graphql_orm.delete_search_document()`.
///
/// Arguments: search table schema, search table name, base key column, key
/// encoding (`text` or `bin`). The function runs as the invoker with a pinned
/// `search_path`, so the document delete is subject to the same row security
/// as the base delete; it runs before the base row disappears, while the
/// search policies can still see that row. A missing table raises instead of
/// silently leaving the document behind.
pub(crate) const SEARCH_DELETE_FUNCTION_BODY: &str = " DECLARE document_key pg_catalog.text; BEGIN IF TG_NARGS <> 4 OR TG_OP <> 'DELETE' OR TG_WHEN <> 'BEFORE' OR TG_LEVEL <> 'ROW' THEN RAISE EXCEPTION 'graphql-orm search document trigger is misconfigured'; END IF; IF to_regclass(format('%I.%I', TG_ARGV[0], TG_ARGV[1])) IS NULL THEN RAISE EXCEPTION USING ERRCODE = '42P01', MESSAGE = format('graphql-orm search document table %I.%I is missing', TG_ARGV[0], TG_ARGV[1]); END IF; IF TG_ARGV[3] = 'bin' THEN EXECUTE format('SELECT ''bin:''::pg_catalog.text || pg_catalog.encode(($1).%I, ''hex'')', TG_ARGV[2]) INTO document_key USING OLD; ELSIF TG_ARGV[3] = 'text' THEN EXECUTE format('SELECT ($1).%I::pg_catalog.text', TG_ARGV[2]) INTO document_key USING OLD; ELSE RAISE EXCEPTION 'graphql-orm search document trigger has an unknown key encoding'; END IF; EXECUTE format('DELETE FROM %I.%I WHERE entity_pk = $1', TG_ARGV[0], TG_ARGV[1]) USING document_key; RETURN OLD; END ";

/// Trigger function removing a deleted base row's search document.
pub fn postgres_search_delete_function_sql() -> String {
    format!(
        "CREATE OR REPLACE FUNCTION graphql_orm.{SEARCH_DELETE_FUNCTION}() RETURNS trigger LANGUAGE plpgsql SECURITY INVOKER SET search_path = pg_catalog, pg_temp AS $graphql_orm${SEARCH_DELETE_FUNCTION_BODY}$graphql_orm$"
    )
}

/// Make an existing change journal readable and writable only by its owner.
///
/// RLS is enabled (not forced) with no policies, so a role subject to RLS can
/// neither read nor write entries. The `INSERT` policy that earlier releases
/// created is dropped, and every table or column privilege other than
/// `SELECT` that any role other than the owner holds on the journal, `PUBLIC`
/// included, is revoked; the statement raises, rolling back the plan, if one
/// survives. Entries are recorded by the
/// database-side recorder, `graphql_orm.record_change_journal_entry()`, which
/// runs as the journal owner, so a role that could add a trigger to the
/// journal could run code as that owner. `SELECT` grants are kept: they cannot
/// write or add triggers, and with no policies they read nothing unless the
/// role also has `BYPASSRLS`, as a dedicated backup export role does.
pub fn postgres_change_log_rls_sql() -> String {
    let backend = DatabaseBackend::Postgres;
    let table = backend.quote_identifier(CHANGE_LOG_TABLE);
    let policy = backend.quote_identifier(&legacy_change_log_policy_name());
    render_secure_relation(
        &sql_string_literal(&table),
        &format!(
            "ALTER TABLE {table} ENABLE ROW LEVEL SECURITY; DROP POLICY IF EXISTS {policy} ON {table};"
        ),
        "change journal",
    )
}

/// Name of the `INSERT ... WITH CHECK (true)` journal policy created by
/// graphql-orm 0.120.0 to 0.124.x. Current plans drop it.
pub(crate) fn legacy_change_log_policy_name() -> String {
    policy_name(CHANGE_LOG_TABLE, RlsOperation::Insert)
}

/// PostgreSQL setting that selects which transactions the change journal
/// records.
///
/// The ORM turns it `on`, transaction-locally, for its own write
/// transactions. The entity, key and action of every entry come from the
/// trigger and the changed row, so a session that sets it can at most journal
/// its own real changes. A transaction that sets it to `off` declares that it
/// writes without journaling, as a restore does; only such a transaction may
/// `TRUNCATE` a journaled table.
pub const CHANGE_JOURNAL_SETTING: &str = "graphql_orm.change_journal";

/// A foreign key through which the database changes rows of a table the
/// change journal cannot record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeJournalCascadeGap {
    /// Declared path of the table without a recorder.
    pub table_name: String,
    /// Declared path of the journaled table its foreign key references.
    pub journaled_table: String,
    /// The foreign key's action when a referenced row is deleted.
    pub on_delete: super::core::DeletePolicy,
}

impl std::fmt::Display for ChangeJournalCascadeGap {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "the change journal cannot record table {child} (it needs a single-column primary key), but its foreign key to journaled table {parent} changes its rows when a {parent} row is deleted ({action:?}); give {child} a single-column primary key or make the foreign key restrict the delete",
            child = self.table_name,
            parent = self.journaled_table,
            action = self.on_delete,
        )
    }
}

impl std::error::Error for ChangeJournalCascadeGap {}

impl ChangeJournalCascadeGap {
    /// The gap carried by `error`, if that is what it reports.
    pub fn from_error(error: &crate::Error) -> Option<&Self> {
        match error {
            sqlx::Error::Decode(source) => source.downcast_ref::<Self>(),
            _ => None,
        }
    }
}

/// Every foreign key in `schema` from a table without a recorder to a
/// journaled table whose delete action changes the referencing rows.
///
/// A cascading or nulling delete runs inside the database. On a journaled
/// table the recorder trigger sees those row changes; on a table without one
/// they would leave no journal entry, so an incremental restore would bring
/// the rows back or keep stale references.
pub fn change_journal_cascade_gaps(
    schema: &super::core::SchemaModel,
) -> Vec<ChangeJournalCascadeGap> {
    let journaled = schema
        .tables
        .iter()
        .filter(|table| table.primary_keys().len() == 1)
        .map(|table| table.table_name.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let mut gaps = Vec::new();
    for table in &schema.tables {
        if journaled.contains(table.table_name.as_str()) {
            continue;
        }
        for foreign_key in &table.foreign_keys {
            if foreign_key.on_delete != super::core::DeletePolicy::Restrict
                && journaled.contains(foreign_key.target_table.as_str())
            {
                gaps.push(ChangeJournalCascadeGap {
                    table_name: table.table_name.clone(),
                    journaled_table: foreign_key.target_table.clone(),
                    on_delete: foreign_key.on_delete.clone(),
                });
            }
        }
    }
    gaps.sort_by(|left, right| {
        (&left.table_name, &left.journaled_table).cmp(&(&right.table_name, &right.journaled_table))
    });
    gaps.dedup();
    gaps
}

/// PL/pgSQL statements revoking every table and column privilege other than
/// `SELECT` that a role other than its owner holds on the relation in the
/// `target` variable, `PUBLIC` included, and raising if one survives. They
/// use the variables `grantee_name`, `privilege_name` and `column_name`.
fn revoke_beyond_select_statements(what: &str) -> String {
    format!(
        "FOR grantee_name, privilege_name IN SELECT DISTINCT CASE WHEN a.grantee OPERATOR(pg_catalog.=) 0::pg_catalog.oid THEN 'PUBLIC' ELSE pg_catalog.quote_ident(pg_catalog.pg_get_userbyid(a.grantee)) END, a.privilege_type FROM pg_catalog.pg_class c CROSS JOIN LATERAL pg_catalog.aclexplode(c.relacl) a WHERE c.oid OPERATOR(pg_catalog.=) target AND a.grantee OPERATOR(pg_catalog.<>) c.relowner AND a.privilege_type OPERATOR(pg_catalog.<>) 'SELECT' LOOP \
         EXECUTE pg_catalog.format('REVOKE %s ON %s FROM %s CASCADE', privilege_name, target, grantee_name); END LOOP; \
         FOR grantee_name, privilege_name, column_name IN SELECT DISTINCT CASE WHEN a.grantee OPERATOR(pg_catalog.=) 0::pg_catalog.oid THEN 'PUBLIC' ELSE pg_catalog.quote_ident(pg_catalog.pg_get_userbyid(a.grantee)) END, a.privilege_type, pg_catalog.quote_ident(att.attname) FROM pg_catalog.pg_class c JOIN pg_catalog.pg_attribute att ON att.attrelid OPERATOR(pg_catalog.=) c.oid AND att.attnum OPERATOR(pg_catalog.>) 0 AND NOT att.attisdropped CROSS JOIN LATERAL pg_catalog.aclexplode(att.attacl) a WHERE c.oid OPERATOR(pg_catalog.=) target AND a.grantee OPERATOR(pg_catalog.<>) c.relowner AND a.privilege_type OPERATOR(pg_catalog.<>) 'SELECT' LOOP \
         EXECUTE pg_catalog.format('REVOKE %s (%s) ON %s FROM %s CASCADE', privilege_name, column_name, target, grantee_name); END LOOP; \
         IF EXISTS (SELECT 1 FROM pg_catalog.pg_class c CROSS JOIN LATERAL pg_catalog.aclexplode(c.relacl) a WHERE c.oid OPERATOR(pg_catalog.=) target AND a.grantee OPERATOR(pg_catalog.<>) c.relowner AND a.privilege_type OPERATOR(pg_catalog.<>) 'SELECT') \
            OR EXISTS (SELECT 1 FROM pg_catalog.pg_class c JOIN pg_catalog.pg_attribute att ON att.attrelid OPERATOR(pg_catalog.=) c.oid AND att.attnum OPERATOR(pg_catalog.>) 0 AND NOT att.attisdropped CROSS JOIN LATERAL pg_catalog.aclexplode(att.attacl) a WHERE c.oid OPERATOR(pg_catalog.=) target AND a.grantee OPERATOR(pg_catalog.<>) c.relowner AND a.privilege_type OPERATOR(pg_catalog.<>) 'SELECT') \
         THEN RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'graphql-orm could not revoke every non-owner table or column privilege beyond SELECT on the {what}; revoke the remaining grants as their grantor and re-apply'; END IF;"
    )
}

/// Run [`revoke_beyond_select_statements`] for `regclass_literal`, when the
/// relation exists, preceded by `before`.
fn render_secure_relation(regclass_literal: &str, before: &str, what: &str) -> String {
    format!(
        "DO $graphql_orm$ DECLARE target pg_catalog.regclass := pg_catalog.to_regclass({regclass_literal}); grantee_name pg_catalog.text; privilege_name pg_catalog.text; column_name pg_catalog.text; BEGIN IF target IS NOT NULL THEN {before} {} END IF; END $graphql_orm$",
        revoke_beyond_select_statements(what)
    )
}

pub(super) fn sql_string_literal(value: &str) -> String {
    DatabaseBackend::Postgres
        .render_string_literal(value)
        .expect("PostgreSQL renders string literals")
}

/// Render deterministic RLS statements for one PostgreSQL entity.
///
/// Output includes `ENABLE ROW LEVEL SECURITY`, optional `FORCE ROW LEVEL
/// SECURITY`, and create-or-replace policy statements for operations with a
/// configured predicate. The generated policy of every other operation is
/// dropped, so removing an operation from `#[graphql_rls]` removes its policy.
pub fn render_postgres_entity_rls_sql(entity: &RlsEntityMetadata) -> Vec<String> {
    let table = DatabaseBackend::Postgres.render_identifier_path(entity.table_name);
    let mut statements = vec![format!("ALTER TABLE {table} ENABLE ROW LEVEL SECURITY")];
    if entity.force {
        statements.push(format!("ALTER TABLE {table} FORCE ROW LEVEL SECURITY"));
    }

    for operation in RLS_OPERATIONS {
        let policy_name =
            DatabaseBackend::Postgres.quote_identifier(&policy_name(entity.table_name, operation));
        statements.push(format!("DROP POLICY IF EXISTS {policy_name} ON {table}"));
        for policy in sorted_policies(entity) {
            if policy.operation != operation {
                continue;
            }
            let Some(predicate) = render_policy_predicate(DatabaseBackend::Postgres, policy) else {
                continue;
            };
            statements.push(render_create_policy_statement(
                &policy_name,
                &table,
                operation,
                &predicate,
            ));
        }
    }

    statements
}

/// Every policy operation, in policy-name order.
const RLS_OPERATIONS: [RlsOperation; 4] = [
    RlsOperation::Select,
    RlsOperation::Insert,
    RlsOperation::Update,
    RlsOperation::Delete,
];

/// Render the SQL predicate for one operation policy.
///
/// Custom predicates are returned exactly. Generated predicates combine scope,
/// tenant, and owner conditions in deterministic order, each in parentheses.
/// Tenant and owner columns are always quoted as one identifier, so a value
/// that is not a plain column name cannot change the predicate. Returns `None`
/// when the operation intentionally has no policy.
pub fn render_policy_predicate(
    _backend: DatabaseBackend,
    policy: &RlsOperationPolicy,
) -> Option<String> {
    if let Some(predicate) = policy.predicate {
        return Some(predicate.to_string());
    }

    let mut conditions = Vec::new();
    if let Some(scope) = policy.scope {
        conditions.push(format!(
            "graphql_orm.has_scope({})",
            sql_string_literal(scope)
        ));
    }
    if let Some(column) = policy.tenant_column {
        conditions.push(format!(
            "{} = graphql_orm.current_tenant_id()",
            quote_policy_column(column)
        ));
    }
    if let Some(column) = policy.owner_column {
        conditions.push(format!(
            "{} = graphql_orm.current_user_id()",
            quote_policy_column(column)
        ));
    }

    if conditions.is_empty() {
        None
    } else {
        Some(
            conditions
                .iter()
                .map(|condition| format!("({condition})"))
                .collect::<Vec<_>>()
                .join(" AND "),
        )
    }
}

/// Render a policy column as exactly one PostgreSQL identifier naming the
/// column the ORM's DDL creates. As the DDL does, a plain name stays bare and
/// exactly one well-formed quoted identifier is kept; anything else is quoted
/// in full, so the text cannot change the predicate.
fn quote_policy_column(column: &str) -> String {
    if super::dialect::postgres_delimited_identifier(column).is_some() {
        return column.to_string();
    }
    let rendered = DatabaseBackend::Postgres.render_identifier(column);
    if rendered == column && !column.starts_with('"') {
        rendered.into_owned()
    } else {
        format!("\"{}\"", column.replace('"', "\"\""))
    }
}

fn render_create_policy_statement(
    policy_name: &str,
    table_name: &str,
    operation: RlsOperation,
    predicate: &str,
) -> String {
    match operation {
        RlsOperation::Select => format!(
            "CREATE POLICY {} ON {} FOR SELECT USING ({})",
            policy_name, table_name, predicate
        ),
        RlsOperation::Insert => format!(
            "CREATE POLICY {} ON {} FOR INSERT WITH CHECK ({})",
            policy_name, table_name, predicate
        ),
        RlsOperation::Update => format!(
            "CREATE POLICY {} ON {} FOR UPDATE USING ({}) WITH CHECK ({})",
            policy_name, table_name, predicate, predicate
        ),
        RlsOperation::Delete => format!(
            "CREATE POLICY {} ON {} FOR DELETE USING ({})",
            policy_name, table_name, predicate
        ),
    }
}

fn sorted_entities(target: &RlsSchemaModel) -> Vec<&RlsEntityMetadata> {
    let mut entities = target.entities.iter().collect::<Vec<_>>();
    entities.sort_by(|left, right| left.table_name.cmp(right.table_name));
    entities
}

fn sorted_policies(entity: &RlsEntityMetadata) -> Vec<&RlsOperationPolicy> {
    let mut policies = entity.policies.iter().collect::<Vec<_>>();
    policies.sort_by_key(|left| left.operation);
    policies
}

/// Return the deterministic generated policy name for a table operation.
///
/// Names use the `graphql_orm_<table>_<operation>` shape and are sanitized and
/// shortened deterministically to fit PostgreSQL's identifier length limit.
pub fn policy_name(table_name: &str, operation: RlsOperation) -> String {
    let mut sanitized = String::new();
    for ch in unquote_identifier_path(table_name).chars() {
        if ch.is_ascii_alphanumeric() {
            sanitized.push(ch.to_ascii_lowercase());
        } else if !sanitized.ends_with('_') {
            sanitized.push('_');
        }
    }
    let sanitized = sanitized.trim_matches('_');
    let full = format!("graphql_orm_{}_{}", sanitized, operation.as_str());
    if full.len() <= 63 {
        return full;
    }
    let hash = stable_name_hash(&full);
    format!("{}_{hash}", &full[..54])
}

fn unquote_identifier_path(value: &str) -> String {
    value
        .split('.')
        .map(|part| {
            part.trim()
                .trim_matches('"')
                .trim_matches('[')
                .trim_matches(']')
                .replace("\"\"", "\"")
                .replace("]]", "]")
        })
        .collect::<Vec<_>>()
        .join("_")
}

fn stable_name_hash(value: &str) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in value.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:08x}")
}

#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveRlsPolicy {
    pub policy_name: String,
    pub operation: RlsOperation,
    pub using_expression: Option<String>,
    pub check_expression: Option<String>,
}

#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveRlsTable {
    pub table_name: String,
    pub enabled: bool,
    pub forced: bool,
    pub policies: Vec<LiveRlsPolicy>,
}

/// One table whose RLS state target validation reads, with the declared
/// policy expressions PostgreSQL renders for comparison.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RlsTableProbe {
    /// Table path exactly as the plan's statements render it.
    pub table_sql: String,
    /// Declared policy expressions on the table, without duplicates.
    pub expressions: Vec<RlsProbeExpression>,
    /// Whether to render the declared and live policy expressions. Without
    /// it only the table and its policies' other attributes are read.
    pub render: bool,
}

/// One declared policy expression of an [`RlsTableProbe`].
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RlsProbeExpression {
    /// The predicate exactly as the plan writes it; the key of
    /// [`LiveRlsTableState::expected`].
    pub declared: String,
    /// For a search-document predicate, its parts. Its base table is resolved
    /// like the probe's table and the predicate rendered with the resolved,
    /// schema-qualified base, so it compares under a pinned `search_path`.
    pub search_document: Option<RlsSearchDocumentProbe>,
}

/// The parts of a search-document predicate, see [`RlsProbeExpression`].
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RlsSearchDocumentProbe {
    /// Base table path as the plan's SQL writes it.
    pub base_table_sql: String,
    /// Search table as the plan's SQL writes it; also the column qualifier.
    pub search_table_sql: String,
    /// Base primary-key column.
    pub primary_key: String,
    /// Declared base primary-key SQL type.
    pub primary_key_sql_type: String,
}

/// A policy command as `pg_policy.polcmd` records it.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveRlsCommand {
    /// `FOR SELECT`.
    Select,
    /// `FOR INSERT`.
    Insert,
    /// `FOR UPDATE`.
    Update,
    /// `FOR DELETE`.
    Delete,
    /// `FOR ALL`.
    All,
}

impl LiveRlsCommand {
    /// The SQL keyword after `FOR`.
    pub const fn sql(self) -> &'static str {
        match self {
            Self::Select => "SELECT",
            Self::Insert => "INSERT",
            Self::Update => "UPDATE",
            Self::Delete => "DELETE",
            Self::All => "ALL",
        }
    }

    #[cfg(feature = "postgres")]
    fn of(operation: RlsOperation) -> Self {
        match operation {
            RlsOperation::Select => Self::Select,
            RlsOperation::Insert => Self::Insert,
            RlsOperation::Update => Self::Update,
            RlsOperation::Delete => Self::Delete,
        }
    }
}

/// PostgreSQL's rendering of one policy expression, or why it could not
/// render it.
#[doc(hidden)]
pub type RenderedRlsExpression = Result<String, String>;

/// One live policy on a probed table.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveRlsPolicyState {
    /// `pg_policy.polname`.
    pub name: String,
    /// `pg_policy.polcmd`.
    pub command: LiveRlsCommand,
    /// `pg_policy.polpermissive`.
    pub permissive: bool,
    /// Role names the policy applies to; `public` stands for `PUBLIC`.
    pub roles: Vec<String>,
    /// Rendered `USING` expression, when the policy has one.
    pub using: Option<RenderedRlsExpression>,
    /// Rendered `WITH CHECK` expression, when the policy has one.
    pub check: Option<RenderedRlsExpression>,
}

/// Live RLS state of one probed table.
#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveRlsTableState {
    /// [`RlsTableProbe::table_sql`] of the probe.
    pub table_sql: String,
    /// Schema and name the path resolves to; `None` when it does not resolve.
    pub relation: Option<(String, String)>,
    /// `pg_class.relrowsecurity`.
    pub enabled: bool,
    /// `pg_class.relforcerowsecurity`.
    pub forced: bool,
    /// `row_security_active(table)` for the introspecting role.
    pub row_security_active: bool,
    /// Every policy on the table, `FOR ALL` and restrictive ones included.
    pub policies: Vec<LiveRlsPolicyState>,
    /// Each probe expression with PostgreSQL's rendering of it.
    pub expected: Vec<(String, RenderedRlsExpression)>,
}

/// One live function in schema `graphql_orm` named like an RLS helper.
#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveRlsHelperFunction {
    /// `pg_proc.proname`.
    pub name: String,
    /// `pg_get_function_identity_arguments`.
    pub arguments: String,
    /// `pg_get_function_result`.
    pub returns: String,
    /// `pg_proc.prosrc`.
    pub body: String,
    /// `pg_language.lanname`.
    pub language: String,
    /// `pg_proc.provolatile`.
    pub volatility: String,
    /// `pg_proc.prokind`.
    pub kind: String,
    /// `pg_proc.prosecdef`.
    pub security_definer: bool,
    /// `pg_proc.proisstrict`.
    pub strict: bool,
    /// `pg_proc.proretset`.
    pub returns_set: bool,
    /// `pg_proc.proconfig`.
    pub config: Vec<String>,
}

/// Live RLS state read for target validation.
#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveRlsTarget {
    /// One state per probe, in probe order.
    pub tables: Vec<LiveRlsTableState>,
    /// Functions in `graphql_orm` named like an RLS helper.
    pub helper_functions: Vec<LiveRlsHelperFunction>,
}

/// Live PostgreSQL facts that decide whether RLS is enforced for the current
/// connection role.
#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveRlsEnforcement {
    /// `current_user` of the introspecting connection.
    pub role: String,
    /// `pg_roles.rolsuper` for the current role.
    pub superuser: bool,
    /// `pg_roles.rolbypassrls` for the current role.
    pub bypass_rls: bool,
    /// ORM search-document delete triggers, by the `change_journal_table_key`
    /// of the base table they are on.
    pub search_delete_triggers: std::collections::BTreeMap<String, LiveSearchDeleteTrigger>,
    /// Live `graphql_orm.delete_search_document()` definition, when present.
    pub search_delete_function: Option<LiveSearchDeleteFunction>,
    /// Row security of the change journal the connection's `search_path`
    /// resolves, when it resolves.
    pub change_journal_table: Option<LiveChangeJournalTable>,
    /// ORM change journal triggers, by `change_journal_table_key`.
    pub change_journal_triggers: std::collections::BTreeMap<String, LiveChangeJournalTrigger>,
    /// Schema of the change journal the connection's `search_path` resolves.
    pub change_journal_schema: Option<String>,
    /// Rows of the change journal registry.
    pub change_journal_registry: Vec<LiveChangeJournalBinding>,
    /// Whether the change journal registry exists.
    pub change_journal_registry_present: bool,
    /// Whether the registry's owner also owns the recorder function.
    pub change_journal_registry_owned_by_recorder_owner: bool,
    /// Roles other than the registry owner (`PUBLIC` included) holding a
    /// table or column privilege other than `SELECT` on the registry.
    pub change_journal_registry_writers: Vec<String>,
    /// Live `graphql_orm.record_change_journal_entry()` definition, when present.
    pub change_journal_function: Option<LiveChangeJournalFunction>,
    /// Every trigger that calls `graphql_orm.record_change_journal_entry()`,
    /// as (`change_journal_table_key`, trigger name).
    pub change_journal_recorder_triggers: Vec<(String, String)>,
    /// `pg_proc.prosrc` of `graphql_orm.refuse_change_journal_truncate()`,
    /// when present.
    pub change_journal_truncate_function: Option<String>,
    /// Cascading foreign keys into live tables without an enabled recorder.
    pub change_journal_cascade_gaps: Vec<(String, String, String)>,
    /// `change_journal_table_key` of every table with an enabled,
    /// unconditional `BEFORE TRUNCATE` statement trigger named
    /// `graphql_orm_change_journal_truncate` that calls that function.
    pub change_journal_truncate_guards: std::collections::BTreeSet<String>,
    /// Whether the current role is a member of the change journal's owner
    /// (a superuser is a member of every role).
    pub change_journal_owned_by_current_role: bool,
    /// Non-internal triggers and rules on the change journal, by name.
    pub change_journal_table_triggers: Vec<String>,
    /// Roles other than the journal owner (`PUBLIC` included) holding a
    /// table or column privilege other than `SELECT` on the change journal.
    pub change_journal_writers: Vec<String>,
    /// Roles other than the recorder owner (`PUBLIC` included) holding
    /// `EXECUTE` on `graphql_orm.record_change_journal_entry()`.
    pub change_journal_recorder_executors: Vec<String>,
}

/// Row security of the change journal the connection's `search_path`
/// resolves.
#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveChangeJournalTable {
    /// Schema the journal resolves to.
    pub schema: String,
    /// `pg_class.relrowsecurity`.
    pub enabled: bool,
    /// `row_security_active(journal)` for the introspecting role.
    pub row_security_active: bool,
    /// Every policy on the journal by name, including `FOR ALL` policies.
    pub policies: Vec<String>,
}

/// A live trigger named `CHANGE_JOURNAL_TRIGGER`.
#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveChangeJournalTrigger {
    /// `pg_trigger.tgenabled` (`O` fires in ordinary sessions).
    pub enabled: String,
    /// `pg_trigger.tgtype`; 29 is `AFTER INSERT OR UPDATE OR DELETE ... FOR EACH ROW`.
    pub trigger_type: i32,
    /// Whether the trigger has a `WHEN` condition.
    pub conditional: bool,
    /// Whether it executes `graphql_orm.record_change_journal_entry()`.
    pub calls_orm_function: bool,
    /// Whether the function owner also owns the table.
    pub function_owns_table: bool,
    /// Trigger arguments in order.
    pub arguments: Vec<String>,
    /// Schema of the table the trigger is on.
    pub relation_schema: String,
    /// Name of the table the trigger is on.
    pub relation_name: String,
    /// Whether the schema named by the first argument holds a change journal
    /// owned by the function owner.
    pub journal_owned_by_function_owner: bool,
}

/// One row of the change journal registry.
#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveChangeJournalBinding {
    /// Journal schema the binding belongs to.
    pub journal_schema: String,
    /// Declared table path.
    pub declared_table: String,
    /// Bound entity name.
    pub entity_name: String,
    /// Bound key column.
    pub key_column: String,
    /// Schema and name of the bound table, when it still exists.
    pub relation: Option<(String, String)>,
    /// Schema and name the ORM's writes resolve the declared path to through
    /// the connection's `search_path`, when it resolves.
    pub orm_relation: Option<(String, String)>,
}

/// The live `graphql_orm.record_change_journal_entry()` definition.
#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveChangeJournalFunction {
    /// `pg_proc.prosrc`.
    pub body: String,
    /// `pg_proc.proconfig`.
    pub config: Vec<String>,
    /// `pg_proc.prosecdef`.
    pub security_definer: bool,
}

/// A live trigger named `SEARCH_DELETE_TRIGGER`.
#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveSearchDeleteTrigger {
    /// `pg_trigger.tgenabled` (`O` fires in ordinary sessions).
    pub enabled: String,
    /// `pg_trigger.tgtype`; 11 is `BEFORE DELETE ... FOR EACH ROW`.
    pub trigger_type: i32,
    /// Whether it executes `graphql_orm.delete_search_document()`.
    pub calls_orm_function: bool,
    /// Trigger arguments in order.
    pub arguments: Vec<String>,
    /// Whether the schema-qualified search table named by the arguments exists.
    pub target_exists: bool,
}

/// The live `graphql_orm.delete_search_document()` definition.
#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveSearchDeleteFunction {
    /// `pg_proc.prosrc`.
    pub body: String,
    /// `pg_proc.proconfig`.
    pub config: Vec<String>,
    /// `pg_proc.prosecdef`.
    pub security_definer: bool,
}
