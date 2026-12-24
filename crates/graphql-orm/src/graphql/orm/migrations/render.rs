use super::diff::column_changed_for_backend;
use super::preflight::{MSSQL_BIN2_TYPE_SUFFIX, postgres_type_changed};
use crate::graphql::orm::core::{
    ColumnModel, ForeignKeyModel, IndexMethod, MigrationStep, SearchIndexModel, SearchIndexStrategy,
};
use crate::graphql::orm::dialect::{DatabaseBackend, SqlDialect};
use crate::graphql::orm::owned_schema::{IndexRef, StepRef, TableRef};

pub(super) fn render_default_clause(backend: DatabaseBackend, default: &str) -> String {
    if backend != DatabaseBackend::Sqlite {
        return default.to_string();
    }

    // Render from the canonical form so DDL is stable regardless of whether the
    // metadata stored optional outer parentheses.
    let trimmed = crate::graphql::orm::dialect::canonicalize_column_default_expression(default);
    let uppercase = trimmed.to_ascii_uppercase();
    let is_keyword_default = matches!(
        uppercase.as_str(),
        "CURRENT_TIMESTAMP" | "CURRENT_DATE" | "CURRENT_TIME" | "NULL" | "TRUE" | "FALSE"
    );
    let is_numeric_literal = trimmed
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_digit() || c == '-' || c == '+')
        && trimmed
            .chars()
            .all(|c| c.is_ascii_digit() || c == '-' || c == '+' || c == '.');
    let is_string_literal = trimmed.starts_with('\'') || uppercase.starts_with("X'");

    if is_keyword_default || is_numeric_literal || is_string_literal {
        trimmed
    } else {
        format!("({trimmed})")
    }
}

pub(super) fn render_column_definition(
    backend: DatabaseBackend,
    column: &ColumnModel,
    inline_primary_key: bool,
) -> String {
    let mut parts = vec![format!(
        "{} {}",
        backend.render_identifier(&column.name),
        column.sql_type
    )];
    if !column.nullable {
        parts.push("NOT NULL".to_string());
    }
    if inline_primary_key && column.is_primary_key {
        parts.push("PRIMARY KEY".to_string());
    }
    if column.is_unique && !column.is_primary_key {
        parts.push("UNIQUE".to_string());
    }
    if let Some(default) = &column.default {
        parts.push(format!(
            "DEFAULT {}",
            render_default_clause(backend, default)
        ));
    }
    parts.join(" ")
}

pub(super) fn render_create_table_statement(
    backend: DatabaseBackend,
    table: &TableRef<'_>,
) -> String {
    render_create_table_statement_for_name(backend, table, table.table_name)
}

pub(super) fn render_create_table_statement_for_name(
    backend: DatabaseBackend,
    table: &TableRef<'_>,
    table_name: &str,
) -> String {
    let has_composite_primary_key = table.primary_keys().len() > 1;
    let mut parts = table
        .columns
        .iter()
        .map(|column| render_column_definition(backend, column, !has_composite_primary_key))
        .collect::<Vec<_>>();
    if has_composite_primary_key {
        parts.push(format!(
            "PRIMARY KEY ({})",
            backend.render_identifier_list(table.primary_keys().iter().map(String::as_str))
        ));
    }
    parts.extend(table.composite_unique_indexes.iter().map(|columns| {
        format!(
            "UNIQUE ({})",
            backend.render_identifier_list(columns.iter().map(String::as_str))
        )
    }));
    parts.extend(table.foreign_keys.iter().map(|foreign_key| {
        let constraint_name = foreign_key_constraint_name(table_name, foreign_key);
        let constraint_name = backend.quote_identifier(&constraint_name);
        let source_columns = backend.render_identifier_list(foreign_key.source_columns());
        let target_columns = backend.render_identifier_list(foreign_key.target_columns());
        format!(
            "CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {}({}) ON DELETE {}",
            constraint_name,
            source_columns,
            backend.render_identifier_path(&foreign_key.target_table),
            target_columns,
            foreign_key.on_delete.as_sql_for(backend),
        )
    }));
    parts.extend(table.check_constraints.iter().map(|constraint| {
        format!(
            "CONSTRAINT {} CHECK ({})",
            backend.quote_identifier(&constraint.name),
            constraint.expression
        )
    }));
    format!(
        "CREATE TABLE {} ({})",
        backend.render_identifier_path(table_name),
        parts.join(", ")
    )
}

pub(in crate::graphql::orm) fn append_only_name(table_name: &str) -> String {
    let sanitized = table_name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect::<String>();
    let full = format!("graphql_orm_append_only_{sanitized}");
    if full.len() <= 56 {
        return full;
    }
    let mut hash = 0xcbf29ce484222325u64;
    for byte in full.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{}_{}", &full[..39], format_args!("{hash:016x}"))
}

pub(super) fn postgres_dollar_quote(default_tag: &str, body: &str) -> String {
    let default_delim = format!("${default_tag}$");
    if !body.contains(&default_delim) {
        return format!("{default_delim}{body}{default_delim}");
    }
    let mut counter = 0usize;
    loop {
        let delim = format!("$graphql_orm_{counter}$");
        if !body.contains(&delim) {
            return format!("{delim}{body}{delim}");
        }
        counter += 1;
    }
}

/// Creates the SQLite table that marks a bounded retention purge, for a new
/// purge-enabled table. Every purge-enabled delete trigger reads this one table,
/// so an earlier plan or another module may have created it.
///
/// `IF NOT EXISTS` never replaces anything, but it also accepts a view or a
/// changed table with the name. Every apply path therefore runs
/// `check_sqlite_append_only_outcome` before it commits.
pub(in crate::graphql::orm) const SQLITE_ENSURE_RETENTION_CONTEXT_SQL: &str = "CREATE TABLE IF NOT EXISTS __graphql_orm_retention_context (table_name TEXT PRIMARY KEY NOT NULL)";

/// The two SQLite triggers that enforce append-only semantics on a table.
fn sqlite_append_only_triggers(table_name: &str, retention_purge: bool) -> [String; 2] {
    let name = append_only_name(table_name);
    let table = DatabaseBackend::Sqlite.render_identifier_path(table_name);
    let delete_guard = if retention_purge {
        format!(
            "WHEN NOT EXISTS (SELECT 1 FROM __graphql_orm_retention_context WHERE table_name = {}) ",
            sql_string_literal(table_name)
        )
    } else {
        String::new()
    };
    [
        format!(
            "CREATE TRIGGER {name}_update BEFORE UPDATE ON {table} BEGIN SELECT RAISE(ABORT, 'append-only entity'); END"
        ),
        format!(
            "CREATE TRIGGER {name}_delete BEFORE DELETE ON {table} {delete_guard}BEGIN SELECT RAISE(ABORT, 'append-only entity'); END"
        ),
    ]
}

/// Replay witnesses freeze the older, unconditional drops. Normal plans
/// must reserve new objects and check the owner of existing SQLite triggers.
#[derive(Clone, Copy, Debug)]
pub(in crate::graphql::orm) enum AppendOnlyRendering {
    Current,
    #[cfg(feature = "owned-planning-replay")]
    PinnedRecipe,
}

pub(super) const SQLITE_DROP_APPEND_ONLY_PREFIX: &str =
    "SELECT graphql_orm_drop_append_only_triggers(";

/// SQLite has no DROP TRIGGER ... ON table. Carry the original table name
/// through statement-only apply too, since generated names are not injective.
pub(super) fn sqlite_append_only_change(
    table_name: &str,
    enabled: bool,
    retention_purge: bool,
    repair_context: bool,
) -> Vec<String> {
    let mut statements = vec![format!(
        "{SQLITE_DROP_APPEND_ONLY_PREFIX}{})",
        sql_string_literal(table_name)
    )];
    if enabled {
        if retention_purge {
            if repair_context {
                statements.push("DROP TABLE IF EXISTS main.__graphql_orm_retention_context".into());
                statements.push("CREATE TABLE __graphql_orm_retention_context (table_name TEXT PRIMARY KEY NOT NULL)".into());
            } else {
                statements.push(SQLITE_ENSURE_RETENTION_CONTEXT_SQL.into());
            }
        }
        statements.extend(sqlite_append_only_triggers(table_name, retention_purge));
    }
    statements
}

fn render_new_table_append_only_statements(
    backend: DatabaseBackend,
    table: &TableRef<'_>,
    creation: AppendOnlyRendering,
) -> Vec<String> {
    match (backend, creation) {
        (DatabaseBackend::Sqlite, AppendOnlyRendering::Current) => table
            .retention_purge
            .then(|| SQLITE_ENSURE_RETENTION_CONTEXT_SQL.to_owned())
            .into_iter()
            .chain(sqlite_append_only_triggers(
                table.table_name,
                table.retention_purge,
            ))
            .collect(),
        (DatabaseBackend::Postgres, AppendOnlyRendering::Current) => {
            postgres_append_only_statements(table.table_name, table.retention_purge, false)
        }
        _ => render_append_only_statements(backend, table.table_name, true, table.retention_purge),
    }
}

fn postgres_append_only_statements(
    table_name: &str,
    retention_purge: bool,
    maintenance: bool,
) -> Vec<String> {
    let name = append_only_name(table_name);
    let table = DatabaseBackend::Postgres.render_identifier_path(table_name);
    let function_body = if retention_purge {
        format!(
            " BEGIN IF TG_OP = 'DELETE' AND current_setting('graphql_orm.retention_entity', true) = {} THEN RETURN OLD; END IF; RAISE EXCEPTION USING ERRCODE = '23514', MESSAGE = 'append-only entity'; END ",
            postgres_sql_string_literal(table_name)
        )
    } else {
        " BEGIN RAISE EXCEPTION USING ERRCODE = '23514', MESSAGE = 'append-only entity'; END "
            .to_string()
    };
    let owner_body = format!(
        " DECLARE target_owner pg_catalog.name; BEGIN SELECT pg_catalog.pg_get_userbyid(c.relowner) INTO target_owner FROM pg_catalog.pg_class c WHERE c.oid OPERATOR(pg_catalog.=) {}::pg_catalog.regclass::pg_catalog.oid; EXECUTE pg_catalog.format('ALTER FUNCTION {name}() OWNER TO %I', target_owner); END ",
        postgres_sql_string_literal(&table)
    );
    let mut statements = Vec::new();
    let create = if maintenance {
        statements.push(format!("DROP TRIGGER IF EXISTS {name} ON {table}"));
        statements.push(format!("DROP FUNCTION IF EXISTS {name}()"));
        "CREATE OR REPLACE"
    } else {
        "CREATE"
    };
    statements.extend([
                format!(
                    "{create} FUNCTION {name}() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS {}",
                    postgres_dollar_quote("", &function_body)
                ),
                format!("REVOKE ALL ON FUNCTION {name}() FROM PUBLIC"),
                format!(
                    "CREATE TRIGGER {name} BEFORE UPDATE OR DELETE ON {table} FOR EACH ROW EXECUTE FUNCTION {name}()"
                ),
                format!("DO {}", postgres_dollar_quote("graphql_orm", &owner_body)),
            ]);
    statements
}

/// Maintain append-only enforcement on a table that already exists.
pub(super) fn render_append_only_statements(
    backend: DatabaseBackend,
    table_name: &str,
    enabled: bool,
    retention_purge: bool,
) -> Vec<String> {
    let name = append_only_name(table_name);
    let table = backend.render_identifier_path(table_name);
    match (backend, enabled) {
        (DatabaseBackend::Sqlite, true) => {
            let mut statements = Vec::new();
            if retention_purge {
                statements.push("DROP TABLE IF EXISTS __graphql_orm_retention_context".to_string());
                statements.push(
                    "CREATE TABLE __graphql_orm_retention_context (table_name TEXT PRIMARY KEY NOT NULL)"
                        .to_string(),
                );
            }
            statements.extend([
                format!("DROP TRIGGER IF EXISTS {name}_update"),
                format!("DROP TRIGGER IF EXISTS {name}_delete"),
            ]);
            statements.extend(sqlite_append_only_triggers(table_name, retention_purge));
            statements
        }
        (DatabaseBackend::Sqlite, false) => vec![
            format!("DROP TRIGGER IF EXISTS {name}_update"),
            format!("DROP TRIGGER IF EXISTS {name}_delete"),
        ],
        (DatabaseBackend::Postgres, true) => {
            postgres_append_only_statements(table_name, retention_purge, true)
        }
        (DatabaseBackend::Postgres, false) => vec![
            format!("DROP TRIGGER IF EXISTS {name} ON {table}"),
            format!("DROP FUNCTION IF EXISTS {name}()"),
        ],
        (DatabaseBackend::Mssql, _) => {
            let Some((trigger, table)) = mssql_append_only_identifiers(table_name) else {
                return vec![INVALID_MSSQL_APPEND_ONLY_SQL.to_owned()];
            };
            if retention_purge {
                return vec![INVALID_MSSQL_APPEND_ONLY_SQL.to_owned()];
            }
            if enabled {
                vec![format!(
                    "CREATE OR ALTER {}",
                    mssql_append_only_body(&trigger, &table)
                )]
            } else {
                vec![format!("DROP TRIGGER IF EXISTS {trigger}")]
            }
        }
        (DatabaseBackend::Mysql, _) => vec![format!(
            "-- append-only enforcement is not supported on {}",
            backend.name()
        )],
    }
}

pub(super) const INVALID_MSSQL_APPEND_ONLY_SQL: &str = "THROW 50000, 'SQL Server append-only triggers require a local table and no retention purge', 1";

pub(super) fn mssql_append_only_identifiers(table_name: &str) -> Option<(String, String)> {
    let backend = DatabaseBackend::Mssql;
    let (schema, table) = backend.mssql_schema_and_table(table_name)?;
    let schema = backend.delimit_raw_identifier(&schema);
    let table = format!("{schema}.{}", backend.delimit_raw_identifier(&table));
    use sha2::{Digest, Sha256};
    let hash = format!("{:x}", Sha256::digest(table.as_bytes()));
    let trigger = format!("{schema}.[graphql_orm_append_only_{}]", &hash[..32]);
    Some((trigger, table))
}

pub(super) fn mssql_append_only_body(trigger: &str, table: &str) -> String {
    format!(
        "TRIGGER {trigger} ON {table} AFTER UPDATE, DELETE AS BEGIN SET NOCOUNT ON; THROW 50000, N'append-only entity', 1; END"
    )
}

pub(super) fn constraint_comment(expression: &str) -> String {
    let mut out = String::with_capacity("graphql-orm:".len() + expression.len() * 2);
    out.push_str("graphql-orm:");
    crate::graphql::orm::core::push_hex_lower(&mut out, expression.as_bytes());
    out
}

pub(super) fn render_constraint_comments(
    backend: DatabaseBackend,
    table: &TableRef<'_>,
) -> Vec<String> {
    if backend != DatabaseBackend::Postgres {
        return Vec::new();
    }
    table
        .check_constraints
        .iter()
        .map(|constraint| {
            format!(
                "COMMENT ON CONSTRAINT {} ON {} IS '{}'",
                backend.render_identifier(&constraint.name),
                backend.render_identifier_path(table.table_name),
                constraint_comment(&constraint.expression)
            )
        })
        .collect()
}

pub(super) fn foreign_key_constraint_name(
    table_name: &str,
    foreign_key: &ForeignKeyModel,
) -> String {
    if let Some(name) = &foreign_key.constraint_name {
        return name.clone();
    }
    let sources = foreign_key.source_columns().collect::<Vec<_>>().join("_");
    let targets = foreign_key.target_columns().collect::<Vec<_>>().join("_");
    let full = format!(
        "fk_{}_{}_{}_{}",
        table_name, sources, foreign_key.target_table, targets
    );
    if full.len() <= 63 {
        return full;
    }
    let hash = format!(
        "{:016x}",
        crate::graphql::orm::core::fnv1a64(full.as_bytes())
    );
    let mut prefix_len = 63usize.saturating_sub(hash.len() + 1);
    while !full.is_char_boundary(prefix_len) {
        prefix_len = prefix_len.saturating_sub(1);
    }
    format!("{}_{}", &full[..prefix_len], hash)
}

pub(in crate::graphql::orm) fn migration_step_table_name<'a>(
    step: &StepRef<'a>,
) -> Option<&'a str> {
    match step {
        StepRef::EnableExtension { .. } => None,
        StepRef::CreateTable(table) => Some(table.table_name),
        StepRef::DropTable { table_name } => Some(table_name),
        StepRef::AddColumn { table_name, .. } => Some(table_name),
        StepRef::DropColumn { table_name, .. } => Some(table_name),
        StepRef::AlterColumn { table_name, .. } => Some(table_name),
        StepRef::CreateIndex { table_name, .. } => Some(table_name),
        StepRef::DropIndex { table_name, .. } => Some(table_name),
        StepRef::CreateSearchIndex { table_name, .. } => Some(table_name),
        StepRef::DropSearchIndex { table_name, .. } => Some(table_name),
        StepRef::AlterSearchIndex { table_name, .. } => Some(table_name),
        StepRef::AddForeignKey { table_name, .. } => Some(table_name),
        StepRef::DropForeignKey { table_name, .. } => Some(table_name),
        StepRef::SetAppendOnly { table_name, .. } => Some(table_name),
        StepRef::SetCompositeUniques { table_name, .. } => Some(table_name),
        StepRef::SetCheckConstraints { table_name, .. } => Some(table_name),
    }
}

pub(super) fn sqlite_requires_table_rebuild(step: &StepRef<'_>) -> bool {
    match step {
        // SQLite refuses `ADD COLUMN` with a non-constant default such as the
        // runtime `CurrentTimestamp` expression. The rebuild omits the new column
        // from its copy, so the default is evaluated for every existing row.
        StepRef::AddColumn { column, .. } => column
            .default
            .as_deref()
            .is_some_and(|default| !sqlite_constant_default(default)),
        _ => matches!(
            step,
            StepRef::DropColumn { .. }
                | StepRef::AlterColumn { .. }
                | StepRef::AddForeignKey { .. }
                | StepRef::DropForeignKey { .. }
                | StepRef::SetCompositeUniques { .. }
                | StepRef::SetCheckConstraints { .. }
        ),
    }
}

/// Whether SQLite accepts `default` in `ALTER TABLE ADD COLUMN`: a quoted string or
/// blob literal, a signed number, `NULL`, `TRUE` or `FALSE`. `CURRENT_*` keywords and
/// every function or parenthesized expression are not constant.
pub(super) fn sqlite_constant_default(default: &str) -> bool {
    let value = crate::graphql::orm::dialect::canonicalize_column_default_expression(default);
    let quoted = value
        .strip_prefix(['x', 'X'])
        .unwrap_or(&value)
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
        .is_some_and(|inner| !inner.replace("''", "").contains('\''));
    quoted
        || (!value.is_empty()
            && !value.starts_with("CURRENT_")
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+')))
}

pub(super) const INVALID_MSSQL_FILTER_SQL: &str =
    "THROW 50000, 'Invalid SQL Server filtered index predicate', 1";

/// A SQL Server index predicate that cannot be rendered safely.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvalidMssqlIndexPredicate {
    /// The catalog filter marker contains unsafe or unclosed SQL text.
    OpaqueFilter,
    /// A value requiring binary conversion exceeds the supported literal length.
    LineContinuationTooLong,
}

impl std::fmt::Display for InvalidMssqlIndexPredicate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::OpaqueFilter => "invalid SQL Server opaque filtered index predicate",
            Self::LineContinuationTooLong => {
                "SQL Server filtered index value with a line continuation exceeds nvarchar(4000)"
            }
        })
    }
}

impl std::error::Error for InvalidMssqlIndexPredicate {}

pub(super) fn created_indexes<'a, 'schema>(step: &'a StepRef<'schema>) -> &'a [IndexRef<'schema>] {
    match step {
        StepRef::CreateTable(table) => table.indexes.as_slice(),
        StepRef::CreateIndex { index, .. } => std::slice::from_ref(index),
        _ => &[],
    }
}

pub(super) fn validate_step_rendering(
    backend: DatabaseBackend,
    step: &StepRef<'_>,
) -> crate::Result<()> {
    validate_index_include_backend(backend, step)?;
    if backend == DatabaseBackend::Mssql {
        return validate_mssql_step(step);
    }
    for index in created_indexes(step) {
        if index.has_opaque_catalog_metadata() {
            return Err(sqlx::Error::Protocol(format!(
                "cannot recreate index {} with an opaque catalog predicate",
                index.name
            )));
        }
    }
    Ok(())
}

pub(super) fn refused_step_sql(backend: DatabaseBackend, error: sqlx::Error) -> &'static str {
    match (backend, error) {
        (_, sqlx::Error::Protocol(message)) if message == UNSUPPORTED_INDEX_INCLUDE => {
            UNSUPPORTED_INDEX_INCLUDE_SQL
        }
        (DatabaseBackend::Mssql, sqlx::Error::Protocol(_)) => INVALID_MSSQL_APPEND_ONLY_SQL,
        (DatabaseBackend::Mssql, _) => INVALID_MSSQL_FILTER_SQL,
        (DatabaseBackend::Postgres, _) => {
            "DO $$ BEGIN RAISE EXCEPTION 'opaque index predicate cannot be recreated'; END; $$"
        }
        (DatabaseBackend::Sqlite | DatabaseBackend::Mysql, _) => {
            "SELECT /* opaque index predicate cannot be recreated */ FROM"
        }
    }
}

// Infallible renderers return a failing statement before any of the plan's DDL.
const UNSUPPORTED_INDEX_INCLUDE: &str = "index INCLUDE requires SQL Server";
const UNSUPPORTED_INDEX_INCLUDE_SQL: &str = "GRAPHQL_ORM_ERROR: index INCLUDE requires SQL Server";

fn validate_index_include_backend(
    backend: DatabaseBackend,
    step: &StepRef<'_>,
) -> crate::Result<()> {
    if backend != DatabaseBackend::Mssql
        && created_indexes(step)
            .iter()
            .any(|index| !index.included_columns.is_empty())
    {
        return Err(sqlx::Error::Protocol(UNSUPPORTED_INDEX_INCLUDE.into()));
    }
    Ok(())
}

pub(super) fn validate_mssql_step(step: &StepRef<'_>) -> crate::Result<()> {
    let append_only = match step {
        StepRef::CreateTable(table) if table.append_only => {
            Some((table.table_name, table.retention_purge))
        }
        StepRef::SetAppendOnly {
            table_name,
            retention_purge,
            ..
        } => Some((*table_name, *retention_purge)),
        _ => None,
    };
    if append_only.is_some_and(|(table, retention)| {
        retention
            || DatabaseBackend::Mssql
                .mssql_schema_and_table(table)
                .is_none()
    }) {
        return Err(sqlx::Error::Protocol(
            "SQL Server append-only triggers require a local table and no retention purge".into(),
        ));
    }
    for index in created_indexes(step) {
        let Some(predicate) = &index.predicate else {
            continue;
        };
        if predicate.column.is_empty() {
            if matches!(predicate.values.as_slice(), [filter] if mssql_closed_opaque_filter(filter))
            {
                continue;
            }
            return Err(sqlx::Error::Configuration(Box::new(
                InvalidMssqlIndexPredicate::OpaqueFilter,
            )));
        }
        if predicate
            .values
            .iter()
            .any(|value| mssql_has_line_continuation(value) && value.encode_utf16().count() > 4000)
        {
            return Err(sqlx::Error::Configuration(Box::new(
                InvalidMssqlIndexPredicate::LineContinuationTooLong,
            )));
        }
    }
    Ok(())
}

pub(super) fn mssql_closed_opaque_filter(filter: &str) -> bool {
    let filter = filter.trim();
    if !filter.starts_with('(') || !filter.ends_with(')') || filter.contains('\0') {
        return false;
    }
    let Some(positions) = mssql_filter_positions(filter) else {
        return false;
    };
    let mut depth = 0;
    for (offset, outside) in positions {
        if !outside {
            continue;
        }
        let rest = &filter[offset..];
        match rest.as_bytes()[0] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 && rest.len() != 1 {
                    return false;
                }
            }
            // Catalog output brackets identifiers. Refuse other lexical forms
            // that could change which characters SQL Server considers quoted.
            b';' | b'"' | b'\\' => return false,
            b'-' if rest.starts_with("--") => return false,
            b'/' if rest.starts_with("/*") => return false,
            _ => {}
        }
    }
    depth == 0
}

pub(super) fn index_predicates_match(
    backend: DatabaseBackend,
    current: Option<&crate::graphql::orm::owned_schema::IndexPredicateRef<'_>>,
    target: Option<&crate::graphql::orm::owned_schema::IndexPredicateRef<'_>>,
) -> bool {
    if current == target {
        return true;
    }
    if !matches!(backend, DatabaseBackend::Sqlite | DatabaseBackend::Postgres) {
        return false;
    }
    let (Some(current), Some(target)) = (current, target) else {
        return false;
    };
    // Both columns are now in declared form. A catalogue name that itself
    // looks delimited is escaped before it can be decoded as SQL syntax.
    current.values == target.values
        && backend.identifier_part_name(current.column)
            == backend.identifier_part_name(target.column)
}

/// The filter of a partial index, as `CREATE INDEX ... WHERE` takes it. The
/// unique-index duplicate preflight probes with the same text, so it examines
/// exactly the rows the index will cover.
pub(super) fn render_index_predicate(
    backend: DatabaseBackend,
    predicate: &crate::graphql::orm::owned_schema::IndexPredicateRef<'_>,
) -> String {
    if backend == DatabaseBackend::Mssql
        && predicate.column.is_empty()
        && let [filter] = predicate.values.as_slice()
    {
        // Introspection retained the catalog's opaque filter verbatim.
        return (*filter).to_string();
    }
    if predicate.values.is_empty() {
        return format!("{} IS NOT NULL", backend.quote_identifier(predicate.column));
    }
    let values = predicate
        .values
        .iter()
        .map(|value| {
            if backend == DatabaseBackend::Mssql {
                render_mssql_index_literal(value)
            } else if backend == DatabaseBackend::Postgres {
                postgres_sql_string_literal(value)
            } else {
                sql_string_literal(value)
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "{} IN ({values})",
        backend.quote_identifier(predicate.column)
    )
}

pub(super) fn render_create_index_statement(
    backend: DatabaseBackend,
    table_name: &str,
    index: &IndexRef<'_>,
) -> String {
    let unique = if index.is_unique { "UNIQUE " } else { "" };
    let method = match (backend, index.method) {
        (DatabaseBackend::Postgres, IndexMethod::Gist) => " USING GIST",
        _ => "",
    };
    let columns = index
        .columns
        .iter()
        .enumerate()
        .map(|(position, column)| {
            let quoted = backend.quote_identifier(column);
            if index.column_directions.is_empty() {
                quoted
            } else {
                format!("{quoted} {}", index.direction_at(position).as_sql())
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let include = if index.included_columns.is_empty() {
        String::new()
    } else {
        format!(
            " INCLUDE ({})",
            index
                .included_columns
                .iter()
                .map(|column| backend.quote_identifier(column))
                .collect::<Vec<_>>()
                .join(", "),
        )
    };
    let predicate = index
        .predicate
        .as_ref()
        .map_or_else(String::new, |predicate| {
            format!(" WHERE {}", render_index_predicate(backend, predicate))
        });
    format!(
        "CREATE {}INDEX {} ON {}{} ({}){include}{}",
        unique,
        backend.quote_identifier(index.name),
        backend.render_table_identifier_path(table_name),
        method,
        columns,
        predicate,
    )
}

// Existing CREATE TABLE constraints have database-assigned names. Resolve those
// names by their ordered members rather than guessing a backend naming scheme.
pub(super) fn render_composite_unique_changes(
    backend: DatabaseBackend,
    table_name: &str,
    before: &[Vec<String>],
    after: &[Vec<String>],
) -> Vec<String> {
    if backend == DatabaseBackend::Sqlite {
        return vec![sqlite_unique_rebuild_directive(
            table_name, before, after, false,
        )];
    }
    let table = backend.render_identifier_path(table_name);
    let mut statements = Vec::new();
    for columns in before.iter().filter(|columns| !after.contains(columns)) {
        let statement = match backend {
            DatabaseBackend::Postgres => {
                let members = columns
                    .iter()
                    .map(|c| postgres_sql_string_literal(c))
                    .collect::<Vec<_>>()
                    .join(", ");
                let body = format!(
                    "DECLARE r pg_catalog.record; BEGIN FOR r IN SELECT con.conname FROM pg_catalog.pg_constraint con \
                     WHERE con.conrelid OPERATOR(pg_catalog.=) {}::pg_catalog.regclass::pg_catalog.oid \
                     AND con.contype OPERATOR(pg_catalog.=) 'u'::pg_catalog.\"char\" \
                     AND (SELECT pg_catalog.array_agg(a.attname::pg_catalog.text ORDER BY k.ord) FROM pg_catalog.unnest(con.conkey) \
                     WITH ORDINALITY k(num, ord) JOIN pg_catalog.pg_attribute a ON a.attrelid OPERATOR(pg_catalog.=) con.conrelid \
                     AND a.attnum OPERATOR(pg_catalog.=) k.num) OPERATOR(pg_catalog.=) ARRAY[{members}]::pg_catalog.text[] LOOP \
                     EXECUTE pg_catalog.format('ALTER TABLE %s DROP CONSTRAINT %I', {}::pg_catalog.regclass, r.conname); \
                     END LOOP; END",
                    postgres_sql_string_literal(&table),
                    postgres_sql_string_literal(&table)
                );
                format!("DO {}", postgres_sql_string_literal(&body))
            }
            DatabaseBackend::Mssql => {
                let members = columns
                    .iter()
                    .enumerate()
                    .map(|(i, c)| {
                        let raw = c
                            .strip_prefix('[')
                            .and_then(|s| s.strip_suffix(']'))
                            .map(|s| s.replace("]]", "]"))
                            .unwrap_or_else(|| c.clone());
                        format!("({}, N{})", i + 1, sql_string_literal(&raw))
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                // The batch declares a variable, and a rendered plan may be
                // executed as one batch, where a second declaration of the
                // same name is an error. `sp_executesql` gives each statement
                // its own scope.
                let batch = format!(
                    "DECLARE @sql nvarchar(max) = N''; \
                     SELECT @sql = @sql + N'ALTER TABLE ' + QUOTENAME(OBJECT_SCHEMA_NAME(k.parent_object_id)) + N'.' + \
                     QUOTENAME(OBJECT_NAME(k.parent_object_id)) + N' DROP CONSTRAINT ' + QUOTENAME(k.name) + N';' \
                     FROM sys.key_constraints k WHERE k.parent_object_id = OBJECT_ID(N{}) AND k.type = 'UQ' \
                     AND (SELECT COUNT(*) FROM sys.index_columns ic WHERE ic.object_id = k.parent_object_id \
                     AND ic.index_id = k.unique_index_id AND ic.key_ordinal > 0) = {} \
                     AND NOT EXISTS (SELECT 1 FROM (VALUES {members}) v(ord, name) WHERE NOT EXISTS \
                     (SELECT 1 FROM sys.index_columns ic JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
                     WHERE ic.object_id = k.parent_object_id AND ic.index_id = k.unique_index_id AND ic.key_ordinal = v.ord AND c.name = v.name)); \
                     EXEC sp_executesql @sql",
                    sql_string_literal(&table),
                    columns.len()
                );
                format!("EXEC sys.sp_executesql N{}", sql_string_literal(&batch))
            }
            // MySQL is not an executable backend in this workspace.
            DatabaseBackend::Mysql => {
                format!("-- unsupported composite unique change on {table_name}")
            }
            DatabaseBackend::Sqlite => unreachable!(),
        };
        statements.push(statement);
    }
    for columns in after.iter().filter(|columns| !before.contains(columns)) {
        statements.push(format!(
            "ALTER TABLE {table} ADD UNIQUE ({})",
            columns
                .iter()
                .map(|name| backend.quote_identifier(name))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    statements
}

pub(super) fn sql_string_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

pub(super) fn postgres_sql_string_literal(value: &str) -> String {
    DatabaseBackend::Postgres
        .render_string_literal(value)
        .expect("PostgreSQL renders string literals")
}

pub(super) fn render_mssql_index_literal(value: &str) -> String {
    use std::fmt::Write as _;

    let literal = DatabaseBackend::Mssql
        .render_string_literal(value)
        .expect("SQL Server renders string literals");
    if !literal.starts_with('(') {
        return literal;
    }

    // The dialect splits line continuations with concatenation, which SQL
    // Server rejects in filtered indexes. Convert a binary constant instead.
    let units = value.encode_utf16();
    let count = units.clone().count();
    let mut sql = format!("CONVERT(nvarchar({count}), 0x");
    for byte in units.flat_map(u16::to_le_bytes) {
        write!(sql, "{byte:02X}").expect("writing to a string");
    }
    sql.push(')');
    sql
}

pub(super) fn mssql_has_line_continuation(value: &str) -> bool {
    value.contains("\\\n") || value.contains("\\\r\n")
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

fn json_option_string(value: Option<&String>) -> String {
    value
        .map(|value| json_string(value))
        .unwrap_or_else(|| "null".to_string())
}

pub(crate) fn search_index_config_json(index: &SearchIndexModel) -> String {
    let fields = index
        .fields
        .iter()
        .map(|field| {
            format!(
                "{{\"field\":{},\"column\":{},\"weight\":\"{}\",\"alias\":{},\"policy\":{}}}",
                json_string(&field.field_name),
                json_string(&field.column_name),
                field.weight.as_str(),
                json_option_string(field.alias.as_ref()),
                json_option_string(field.policy.as_ref())
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let json_paths = index
        .json_paths
        .iter()
        .map(|json_path| {
            format!(
                "{{\"field\":{},\"column\":{},\"path\":{},\"weight\":\"{}\",\"policy\":{}}}",
                json_string(&json_path.field_name),
                json_string(&json_path.column_name),
                json_string(&json_path.path),
                json_path.weight.as_str(),
                json_option_string(json_path.policy.as_ref())
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let relations = index
        .relations
        .iter()
        .map(|relation| {
            format!(
                "{{\"relation\":{},\"target\":{},\"fields\":[{}],\"weight\":\"{}\",\"max_items\":{},\"policy\":{}}}",
                json_string(&relation.relation_field),
                json_string(&relation.target_type),
                relation
                    .fields
                    .iter()
                    .map(|field| json_string(field))
                    .collect::<Vec<_>>()
                    .join(","),
                relation.weight.as_str(),
                relation.max_items,
                json_option_string(relation.policy.as_ref())
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    // A readiness-tracked index starts `building`; its backfill marks it
    // `ready`. Untracked (static) indexes keep their exact earlier JSON.
    let readiness = if index.readiness_tracked {
        ",\"readiness\":\"building\""
    } else {
        ""
    };
    format!(
        "{{\"name\":{},\"table\":{},\"entity\":{},\"primary_key\":{},\"strategy\":\"{}\",\"language\":{},\"tokenizer\":{},\"min_token_len\":{},\"fallback_enabled\":{},\"fields\":[{}],\"json_paths\":[{}],\"relations\":[{}]{readiness}}}",
        json_string(&index.name),
        json_string(&index.table_name),
        json_string(&index.entity_name),
        json_string(&index.primary_key),
        index.strategy.as_str(),
        json_string(&index.language),
        json_string(&index.tokenizer),
        index.min_token_len,
        index.fallback_enabled,
        fields,
        json_paths,
        relations
    )
}

pub(super) fn render_search_metadata_upsert(
    backend: DatabaseBackend,
    index: &SearchIndexModel,
) -> Vec<String> {
    let metadata_table = crate::graphql::orm::search_metadata_table_name();
    let now_expr = match backend {
        DatabaseBackend::Postgres => "EXTRACT(EPOCH FROM NOW())::bigint",
        DatabaseBackend::Sqlite => "unixepoch()",
        DatabaseBackend::Mysql => "UNIX_TIMESTAMP()",
        DatabaseBackend::Mssql => "DATEDIFF_BIG(second, '1970-01-01', SYSUTCDATETIME())",
    };
    let config = search_index_config_json(index);
    if backend == DatabaseBackend::Mssql {
        // T-SQL has neither `CREATE TABLE IF NOT EXISTS` nor `INSERT OR
        // REPLACE`, and cannot index `NVARCHAR(MAX)`.
        let text = |value: &str| format!("N{}", sql_string_literal(value));
        let (entity, table, strategy, config) = (
            text(&index.entity_name),
            text(&index.table_name),
            text(index.strategy.as_str()),
            text(&config),
        );
        return vec![
            format!(
                "IF OBJECT_ID(N'{metadata_table}', N'U') IS NULL CREATE TABLE {metadata_table} (entity_name NVARCHAR(450) NOT NULL PRIMARY KEY, table_name NVARCHAR(MAX) NOT NULL, strategy NVARCHAR(100) NOT NULL, config_json NVARCHAR(MAX) NOT NULL, updated_at BIGINT NOT NULL)"
            ),
            format!(
                "UPDATE {metadata_table} WITH (UPDLOCK, SERIALIZABLE) SET table_name = {table}, strategy = {strategy}, config_json = {config}, updated_at = {now_expr} WHERE entity_name = {entity}; \
                 IF @@ROWCOUNT = 0 INSERT INTO {metadata_table} (entity_name, table_name, strategy, config_json, updated_at) VALUES ({entity}, {table}, {strategy}, {config}, {now_expr})"
            ),
        ];
    }
    let create = match backend {
        DatabaseBackend::Postgres => format!(
            "CREATE TABLE IF NOT EXISTS {metadata_table} (entity_name TEXT PRIMARY KEY, table_name TEXT NOT NULL, strategy TEXT NOT NULL, config_json JSONB NOT NULL, updated_at BIGINT NOT NULL)"
        ),
        _ => format!(
            "CREATE TABLE IF NOT EXISTS {metadata_table} (entity_name TEXT PRIMARY KEY, table_name TEXT NOT NULL, strategy TEXT NOT NULL, config_json TEXT NOT NULL, updated_at INTEGER NOT NULL)"
        ),
    };
    let insert = match backend {
        DatabaseBackend::Postgres => format!(
            "INSERT INTO {metadata_table} (entity_name, table_name, strategy, config_json, updated_at) VALUES ({}, {}, {}, {}::jsonb, {now_expr}) ON CONFLICT (entity_name) DO UPDATE SET table_name = EXCLUDED.table_name, strategy = EXCLUDED.strategy, config_json = EXCLUDED.config_json, updated_at = EXCLUDED.updated_at",
            postgres_sql_string_literal(&index.entity_name),
            postgres_sql_string_literal(&index.table_name),
            postgres_sql_string_literal(index.strategy.as_str()),
            postgres_sql_string_literal(&config)
        ),
        DatabaseBackend::Sqlite | DatabaseBackend::Mysql | DatabaseBackend::Mssql => format!(
            "INSERT OR REPLACE INTO {metadata_table} (entity_name, table_name, strategy, config_json, updated_at) VALUES ({}, {}, {}, {}, {now_expr})",
            sql_string_literal(&index.entity_name),
            sql_string_literal(&index.table_name),
            sql_string_literal(index.strategy.as_str()),
            sql_string_literal(&config)
        ),
    };
    vec![create, insert]
}

pub(super) fn render_create_search_index_statement(
    backend: DatabaseBackend,
    index: &SearchIndexModel,
) -> Vec<String> {
    let mut statements = render_search_metadata_upsert(backend, index);
    let table = crate::graphql::orm::search_table_name(&index.table_name);
    let fts_table = crate::graphql::orm::sqlite_fts_table_name(&index.table_name);
    let token_table = crate::graphql::orm::search_token_table_name(&index.table_name);
    match backend {
        DatabaseBackend::Postgres => {
            statements.push(format!(
                "CREATE TABLE {table} (entity_pk TEXT PRIMARY KEY, entity_pk_json JSONB NOT NULL, document_text TEXT NOT NULL, document_vector TSVECTOR NOT NULL, updated_at BIGINT NOT NULL)"
            ));
            statements.push(format!(
                "CREATE INDEX {} ON {table} USING GIN (document_vector)",
                backend.render_identifier(&index.name)
            ));
        }
        DatabaseBackend::Sqlite => match index.strategy {
            SearchIndexStrategy::FallbackTable => {
                statements.push(format!(
                    "CREATE TABLE {table} (entity_pk TEXT PRIMARY KEY, entity_pk_json TEXT NOT NULL, document_text TEXT NOT NULL, weight_a TEXT NOT NULL, weight_b TEXT NOT NULL, weight_c TEXT NOT NULL, weight_d TEXT NOT NULL, updated_at INTEGER NOT NULL)"
                ));
                statements.push(format!(
                    "CREATE TABLE {token_table} (entity_pk TEXT NOT NULL, token TEXT NOT NULL, weight INTEGER NOT NULL, frequency INTEGER NOT NULL, PRIMARY KEY (entity_pk, token, weight))"
                ));
                statements.push(format!(
                    "CREATE INDEX idx_gom_search_token_{} ON {token_table} (token)",
                    crate::graphql::orm::sanitize_search_name(&index.table_name)
                ));
            }
            _ => {
                statements.push(format!(
                    "CREATE VIRTUAL TABLE {fts_table} USING fts5(entity_pk UNINDEXED, weight_a, weight_b, weight_c, weight_d, document_text, tokenize = '{}')",
                    index.tokenizer.replace('\'', "''")
                ));
            }
        },
        DatabaseBackend::Mysql | DatabaseBackend::Mssql => {
            statements.push(format!(
                "-- full-text search indexes for {} are planned but not implemented by graphql-orm yet",
                backend.name()
            ));
        }
    }
    statements
}

pub(super) fn render_drop_search_index_statement(
    backend: DatabaseBackend,
    table_name: &str,
    index_name: &str,
) -> Vec<String> {
    let table = crate::graphql::orm::search_table_name(table_name);
    let fts_table = crate::graphql::orm::sqlite_fts_table_name(table_name);
    let token_table = crate::graphql::orm::search_token_table_name(table_name);
    let metadata_table = crate::graphql::orm::search_metadata_table_name();
    match backend {
        DatabaseBackend::Postgres => vec![
            // An RLS entity's delete trigger names this table; never leave it
            // pointing at a dropped search table.
            crate::graphql::orm::rls::render_drop_search_delete_trigger_sql(table_name),
            format!(
                "DROP INDEX IF EXISTS {}",
                backend.render_identifier(index_name)
            ),
            format!("DROP TABLE IF EXISTS {table}"),
            format!(
                "DELETE FROM {metadata_table} WHERE table_name = {}",
                postgres_sql_string_literal(table_name)
            ),
        ],
        DatabaseBackend::Sqlite => vec![
            format!("DROP TABLE IF EXISTS {fts_table}"),
            format!("DROP TABLE IF EXISTS {token_table}"),
            format!("DROP TABLE IF EXISTS {table}"),
            format!(
                "DELETE FROM {metadata_table} WHERE table_name = {}",
                sql_string_literal(table_name)
            ),
        ],
        DatabaseBackend::Mysql | DatabaseBackend::Mssql => vec![format!(
            "-- dropping full-text search index {index_name} for {} is not implemented by graphql-orm yet",
            backend.name()
        )],
    }
}

// This is deliberately not executable outside the ORM migration executor.
// A model-only CREATE TABLE cannot preserve physical SQLite DDL. The executor
// expands this directive from sqlite_master in the migration transaction.
pub(in crate::graphql::orm) const SQLITE_UNIQUE_REBUILD_PREFIX: &str =
    "SELECT graphql_orm_rebuild_composite_unique('";
pub(in crate::graphql::orm) const SQLITE_TABLE_REBUILD_PREFIX: &str =
    "SELECT graphql_orm_rebuild_table('";
pub(in crate::graphql::orm) const SQLITE_TEXT_PRIMARY_KEY_REBUILD_PREFIX: &str =
    "SELECT graphql_orm_tighten_text_primary_key('";

pub(super) fn sqlite_unique_rebuild_directive(
    table: &str,
    before: &[Vec<String>],
    after: &[Vec<String>],
    mixed: bool,
) -> String {
    let json = serde_json::to_string(&(table, before, after, mixed))
        .expect("string tuple is serializable");
    format!(
        "{}{}')",
        SQLITE_UNIQUE_REBUILD_PREFIX,
        json.replace('\'', "''")
    )
}

pub(super) fn render_sqlite_table_rebuild_statements(
    current_table: &TableRef<'_>,
    target_table: &TableRef<'_>,
) -> Vec<String> {
    // Object/enforcement changes need their own ordering around object replay.
    // Refuse mixed plans rather than silently omit those changes.
    if current_table.search_indexes != target_table.search_indexes
        || current_table.append_only != target_table.append_only
        || current_table.retention_purge != target_table.retention_purge
    {
        return vec![sqlite_unique_rebuild_directive(
            target_table.table_name,
            &[],
            &[],
            true,
        )];
    }
    let before = render_create_table_statement(DatabaseBackend::Sqlite, current_table);
    let after = render_create_table_statement(DatabaseBackend::Sqlite, target_table);
    let json = serde_json::to_string(&(target_table.table_name, before, after))
        .expect("string tuple is serializable");
    vec![format!(
        "{SQLITE_TABLE_REBUILD_PREFIX}{}')",
        json.replace('\'', "''")
    )]
}

/// Render one step in isolation.
///
/// On SQLite, creating an append-only table renders `CREATE` statements only, so
/// executing them fails if a trigger, table or index name is already taken. Tables
/// with retention purge share `__graphql_orm_retention_context`, which is created
/// with `IF NOT EXISTS`. Apply the statements with the ORM: it refuses to commit if
/// that name belongs to anything other than the ORM's own empty table.
///
/// SQLite steps that need a table rebuild (dropping or altering a column, foreign-key
/// changes, and adding a column with a non-constant default such as a timestamp
/// expression) cannot be rebuilt from a single step. They render a
/// `-- sqlite requires table rebuild …` marker instead of executable DDL. Use a migration
/// plan, which renders the controlled rebuild.
///
/// If the backend cannot recreate the step's index predicate, the returned SQL
/// fails when executed. Use [`try_render_migration_step`] to receive the error in Rust.
pub fn render_migration_step(backend: DatabaseBackend, step: &MigrationStep) -> Vec<String> {
    try_render_migration_step(backend, step)
        .unwrap_or_else(|error| vec![refused_step_sql(backend, error).to_owned()])
}

/// Render one step and reject index predicates the backend cannot recreate.
pub fn try_render_migration_step(
    backend: DatabaseBackend,
    step: &MigrationStep,
) -> crate::Result<Vec<String>> {
    let step = StepRef::from(step);
    validate_step_rendering(backend, &step)?;
    Ok(render_migration_step_view(backend, &step))
}
pub(super) fn render_create_table_step(
    backend: DatabaseBackend,
    table: &TableRef<'_>,
    creation: AppendOnlyRendering,
) -> Vec<String> {
    let mut statements = vec![render_create_table_statement(backend, table)];
    statements.extend(
        table
            .indexes
            .iter()
            .map(|index| render_create_index_statement(backend, table.table_name, index)),
    );
    statements.extend(
        table
            .search_indexes
            .iter()
            .flat_map(|index| render_create_search_index_statement(backend, index)),
    );
    if table.append_only {
        statements.extend(render_new_table_append_only_statements(
            backend, table, creation,
        ));
    }
    statements.extend(render_constraint_comments(backend, table));
    statements
}
pub(in crate::graphql::orm) fn render_migration_step_view(
    backend: DatabaseBackend,
    step: &StepRef<'_>,
) -> Vec<String> {
    match step {
        StepRef::EnableExtension { name } => match backend {
            DatabaseBackend::Postgres => vec![format!(
                "CREATE EXTENSION IF NOT EXISTS {}",
                backend.render_identifier(name)
            )],
            DatabaseBackend::Sqlite | DatabaseBackend::Mysql | DatabaseBackend::Mssql => {
                vec![format!(
                    "-- extension {} is not supported on {}",
                    name,
                    backend.name()
                )]
            }
        },
        StepRef::CreateTable(table) => {
            render_create_table_step(backend, table, AppendOnlyRendering::Current)
        }
        StepRef::DropTable { table_name } => {
            vec![format!(
                "DROP TABLE {}",
                backend.render_identifier_path(table_name)
            )]
        }
        // Like the other rebuild-only SQLite steps, a single step cannot rebuild
        // its table; owned plans render the rebuild instead of this marker.
        StepRef::AddColumn { table_name, column }
            if backend == DatabaseBackend::Sqlite && sqlite_requires_table_rebuild(step) =>
        {
            vec![format!(
                "-- sqlite requires table rebuild to add column {} with a non-constant default to {}",
                column.name, table_name
            )]
        }
        // T-SQL adds a column with `ADD`, without the `COLUMN` keyword.
        StepRef::AddColumn { table_name, column } => vec![format!(
            "ALTER TABLE {} ADD {}{}",
            backend.render_identifier_path(table_name),
            if backend == DatabaseBackend::Mssql {
                ""
            } else {
                "COLUMN "
            },
            render_column_definition(backend, column, true)
        )],
        StepRef::DropColumn {
            table_name,
            column_name,
        } => match backend {
            DatabaseBackend::Postgres => vec![format!(
                "ALTER TABLE {} DROP COLUMN {}",
                backend.render_identifier_path(table_name),
                backend.render_identifier(column_name)
            )],
            DatabaseBackend::Sqlite => vec![format!(
                "-- sqlite requires table rebuild to drop column {} from {}",
                column_name, table_name
            )],
            DatabaseBackend::Mysql | DatabaseBackend::Mssql => vec![format!(
                "ALTER TABLE {} DROP COLUMN {}",
                backend.render_identifier_path(table_name),
                backend.render_identifier(column_name)
            )],
        },
        StepRef::AlterColumn {
            table_name,
            before,
            after,
        } => match backend {
            DatabaseBackend::Postgres => {
                let table = backend.render_identifier_path(table_name);
                let before_column = backend.render_identifier(&before.name);
                let after_column = backend.render_identifier(&after.name);
                let type_changed = postgres_type_changed(before, after);
                // Reuse the planner's backend comparison, including narrow
                // PostgreSQL deparse equivalences, without changing hash inputs.
                let mut default_target = (**before).clone();
                default_target.default = after.default.clone();
                let default_changed =
                    column_changed_for_backend(DatabaseBackend::Postgres, before, &default_target);
                let mut statements = Vec::new();
                // PostgreSQL may reject a type conversion while its old default
                // remains attached, even when the desired new default is valid.
                if type_changed && before.default.is_some() {
                    statements.push(format!(
                        "ALTER TABLE {} ALTER COLUMN {} DROP DEFAULT",
                        table, before_column
                    ));
                }
                if type_changed {
                    statements.push(format!(
                        "ALTER TABLE {} ALTER COLUMN {} TYPE {}",
                        table, after_column, after.sql_type
                    ));
                }
                if before.nullable != after.nullable {
                    statements.push(format!(
                        "ALTER TABLE {} ALTER COLUMN {} {} NOT NULL",
                        table,
                        after_column,
                        if after.nullable { "DROP" } else { "SET" }
                    ));
                }
                if default_changed || type_changed {
                    if let Some(default) = &after.default {
                        statements.push(format!(
                            "ALTER TABLE {} ALTER COLUMN {} SET DEFAULT {}",
                            table,
                            after_column,
                            render_default_clause(backend, default)
                        ));
                    } else if before.default.is_some() && !type_changed {
                        statements.push(format!(
                            "ALTER TABLE {} ALTER COLUMN {} DROP DEFAULT",
                            table, after_column
                        ));
                    }
                }
                statements
            }
            DatabaseBackend::Sqlite => vec![format!(
                "-- sqlite requires table rebuild to alter column {} on {}",
                after.name, table_name
            )],
            DatabaseBackend::Mysql => vec![format!(
                "ALTER TABLE {} ALTER COLUMN {} {}",
                backend.render_identifier_path(table_name),
                backend.render_identifier(&after.name),
                after.sql_type
            )],
            DatabaseBackend::Mssql => vec![render_mssql_alter_column(table_name, before, after)],
        },
        StepRef::CreateIndex { table_name, index } => {
            vec![render_create_index_statement(backend, table_name, index)]
        }
        StepRef::DropIndex {
            table_name,
            index_name,
        } => match backend {
            DatabaseBackend::Sqlite => {
                vec![format!(
                    "DROP INDEX {}",
                    backend.quote_identifier(index_name)
                )]
            }
            DatabaseBackend::Postgres => {
                vec![format!(
                    "DROP INDEX {}",
                    backend.quote_identifier(index_name)
                )]
            }
            DatabaseBackend::Mysql => {
                vec![format!("DROP INDEX {} ON {}", index_name, table_name)]
            }
            DatabaseBackend::Mssql => {
                vec![format!(
                    "DROP INDEX {} ON {}",
                    backend.quote_identifier(index_name),
                    backend.render_table_identifier_path(table_name)
                )]
            }
        },
        StepRef::CreateSearchIndex {
            table_name: _,
            index,
        } => render_create_search_index_statement(backend, index),
        StepRef::DropSearchIndex {
            table_name,
            index_name,
        } => render_drop_search_index_statement(backend, table_name, index_name),
        StepRef::AlterSearchIndex {
            table_name,
            before,
            after,
        } => {
            let mut statements =
                render_drop_search_index_statement(backend, table_name, &before.name);
            statements.extend(render_create_search_index_statement(backend, after));
            statements
        }
        StepRef::AddForeignKey {
            table_name,
            foreign_key,
        } => {
            let constraint_name = foreign_key_constraint_name(table_name, foreign_key);
            let quoted_constraint_name = backend.quote_identifier(&constraint_name);
            let table = backend.render_identifier_path(table_name);
            let source_columns = backend.render_identifier_list(foreign_key.source_columns());
            let target_columns = backend.render_identifier_list(foreign_key.target_columns());
            let target_table = backend.render_identifier_path(&foreign_key.target_table);
            match backend {
                DatabaseBackend::Postgres => vec![format!(
                    "ALTER TABLE {} ADD CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {}({}) ON DELETE {}",
                    table,
                    quoted_constraint_name,
                    source_columns,
                    target_table,
                    target_columns,
                    foreign_key.on_delete.as_sql_for(backend)
                )],
                DatabaseBackend::Sqlite => vec![format!(
                    "-- sqlite requires table rebuild to add foreign key {} on {}",
                    constraint_name, table_name
                )],
                DatabaseBackend::Mysql | DatabaseBackend::Mssql => vec![format!(
                    "ALTER TABLE {} ADD CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {}({}) ON DELETE {}",
                    table,
                    quoted_constraint_name,
                    source_columns,
                    target_table,
                    target_columns,
                    foreign_key.on_delete.as_sql_for(backend)
                )],
            }
        }
        StepRef::DropForeignKey {
            table_name,
            foreign_key,
        } => {
            let constraint_name = foreign_key_constraint_name(table_name, foreign_key);
            let quoted_constraint_name = backend.quote_identifier(&constraint_name);
            let table = backend.render_identifier_path(table_name);
            match backend {
                DatabaseBackend::Postgres => vec![format!(
                    "ALTER TABLE {} DROP CONSTRAINT {}",
                    table, quoted_constraint_name
                )],
                DatabaseBackend::Sqlite => vec![format!(
                    "-- sqlite requires table rebuild to drop foreign key {} on {}",
                    constraint_name, table_name
                )],
                DatabaseBackend::Mysql => vec![format!(
                    "ALTER TABLE {} DROP FOREIGN KEY {}",
                    table, quoted_constraint_name
                )],
                DatabaseBackend::Mssql => vec![format!(
                    "ALTER TABLE {} DROP CONSTRAINT {}",
                    table, quoted_constraint_name
                )],
            }
        }
        StepRef::SetAppendOnly {
            table_name,
            enabled,
            retention_purge,
        } => {
            if backend == DatabaseBackend::Sqlite {
                sqlite_append_only_change(table_name, *enabled, *retention_purge, false)
            } else {
                render_append_only_statements(backend, table_name, *enabled, *retention_purge)
            }
        }
        StepRef::SetCompositeUniques {
            table_name,
            before,
            after,
        } => render_composite_unique_changes(backend, table_name, before, after),
        StepRef::SetCheckConstraints {
            table_name,
            before,
            after,
        } => match backend {
            DatabaseBackend::Postgres => {
                let table = backend.render_identifier_path(table_name);
                let mut statements = before
                    .iter()
                    .map(|constraint| {
                        format!(
                            "ALTER TABLE {table} DROP CONSTRAINT IF EXISTS {}",
                            backend.quote_identifier(&constraint.name)
                        )
                    })
                    .collect::<Vec<_>>();
                statements.extend(after.iter().map(|constraint| {
                    format!(
                        "ALTER TABLE {table} ADD CONSTRAINT {} CHECK ({})",
                        backend.quote_identifier(&constraint.name),
                        constraint.expression
                    )
                }));
                statements.extend(after.iter().map(|constraint| {
                    format!(
                        "COMMENT ON CONSTRAINT {} ON {} IS '{}'",
                        backend.quote_identifier(&constraint.name),
                        table,
                        constraint_comment(&constraint.expression)
                    )
                }));
                statements
            }
            DatabaseBackend::Sqlite => vec![format!(
                "-- sqlite rebuild required for portable constraints on {table_name}"
            )],
            DatabaseBackend::Mysql | DatabaseBackend::Mssql => vec![format!(
                "-- portable constraints are not supported on {}",
                backend.name()
            )],
        },
    }
}

/// SQL Server `ALTER COLUMN` that keeps the column's nullability and collation.
///
/// Without an explicit `NULL` or `NOT NULL`, SQL Server takes the nullability
/// from session settings instead of keeping the column's own. Without
/// `COLLATE`, it resets a character column to the database default collation,
/// which for a non-Unicode column can change its code page and the stored
/// characters (#742). The model does not record collations, so a character
/// target type reads the column's live collation when the statement runs and
/// names it when it differs from the database default, after checking that
/// the name is one `sys.fn_helpcollations()` lists, so the statement never
/// splices anything else into the dynamic SQL. A target type that holds no
/// characters takes no collation.
pub(super) fn render_mssql_alter_column(
    table_name: &str,
    before: &ColumnModel,
    after: &ColumnModel,
) -> String {
    let backend = DatabaseBackend::Mssql;
    let table = backend.render_identifier_path(table_name);
    let head = format!(
        "ALTER TABLE {table} ALTER COLUMN {} {}",
        backend.render_identifier(&after.name),
        after.sql_type
    );
    let nullability = if after.nullable { "NULL" } else { "NOT NULL" };
    if after.sql_type.ends_with(MSSQL_BIN2_TYPE_SUFFIX) || !mssql_character_type(&after.sql_type) {
        return format!("{head} {nullability}");
    }
    // `sp_executesql` gives the variables their own scope, so a plan that runs
    // as one batch can repeat the statement.
    let batch = format!(
        "DECLARE @gorm_collation sysname = (SELECT c.collation_name FROM sys.columns AS c \
         WHERE c.object_id = OBJECT_ID(N{}) AND c.name = N{}); \
         IF @gorm_collation IS NOT NULL AND NOT EXISTS (SELECT 1 FROM sys.fn_helpcollations() AS h \
         WHERE h.name = @gorm_collation) \
         THROW 50000, N'the column''s collation is not a known collation name', 1; \
         DECLARE @gorm_alter nvarchar(max) = N{} + CASE WHEN @gorm_collation IS NOT NULL \
         AND @gorm_collation <> CONVERT(sysname, DATABASEPROPERTYEX(DB_NAME(), 'Collation')) \
         THEN N' COLLATE ' + @gorm_collation ELSE N'' END + N' {nullability}'; \
         EXEC sys.sp_executesql @gorm_alter;",
        sql_string_literal(&table),
        sql_string_literal(&backend.identifier_part_name(&before.name)),
        sql_string_literal(&head),
    );
    format!("EXEC sys.sp_executesql N{}", sql_string_literal(&batch))
}

/// Whether a SQL Server type holds character data, and so has a collation.
pub(super) fn mssql_character_type(sql_type: &str) -> bool {
    let base = sql_type
        .split('(')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase();
    matches!(
        base.as_str(),
        "CHAR" | "VARCHAR" | "NCHAR" | "NVARCHAR" | "TEXT" | "NTEXT" | "SYSNAME"
    )
}

/// Each character's byte offset in a SQL Server filter, and whether it is
/// outside every string literal (`'...'`, `''` doubled) and bracketed
/// identifier (`[...]`, `]]` doubled). The opening quote or bracket counts
/// as outside; everything up to and including its closing one does not.
/// Offsets are always character boundaries, so a filter on a non-ASCII
/// column such as `[列]` never slices inside a character. `None` for an
/// unterminated literal or identifier.
pub(super) fn mssql_filter_positions(text: &str) -> Option<Vec<(usize, bool)>> {
    let mut positions = Vec::new();
    let mut closing: Option<char> = None;
    let mut characters = text.char_indices().peekable();
    while let Some((index, character)) = characters.next() {
        match closing {
            Some(close) => {
                positions.push((index, false));
                if character == close {
                    if characters.peek().map(|(_, next)| *next) == Some(close) {
                        let (next, _) = characters.next()?;
                        positions.push((next, false));
                    } else {
                        closing = None;
                    }
                }
            }
            None => {
                positions.push((index, true));
                closing = match character {
                    '\'' => Some('\''),
                    '[' => Some(']'),
                    _ => None,
                };
            }
        }
    }
    closing.is_none().then_some(positions)
}
