use super::render::{render_index_predicate, validate_mssql_step, validate_step_rendering};
use crate::graphql::orm::core::{
    ColumnModel, SearchIndexModel, SearchIndexStrategy, SqliteRetentionContext,
};
use crate::graphql::orm::dialect::{DatabaseBackend, SqlDialect};
use crate::graphql::orm::owned_schema::StepRef;

/// Two declarations that resolve to the same physical table identifier.
/// Planning refuses the target before emitting any DDL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableIdentifierConflict {
    /// The first declared table path.
    pub table: String,
    /// The other declaration of the same physical identifier.
    pub other_table: String,
}

impl std::fmt::Display for TableIdentifierConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "tables {} and {} resolve to the same physical identifier",
            self.table, self.other_table
        )
    }
}
impl std::error::Error for TableIdentifierConflict {}
impl TableIdentifierConflict {
    /// Read a table identifier conflict carried by an ORM error.
    pub fn from_error(error: &crate::Error) -> Option<&Self> {
        match error {
            sqlx::Error::Decode(source) => source.downcast_ref::<Self>(),
            _ => None,
        }
    }
    pub(crate) fn into_error(self) -> crate::Error {
        sqlx::Error::Decode(Box::new(self))
    }
}

/// A planned unique index whose key already repeats in the table's rows.
///
/// [`SchemaManager::apply_migration`](crate::graphql::orm::SchemaManager::apply_migration)
/// and [`SchemaManager::apply_schema_target`](crate::graphql::orm::SchemaManager::apply_schema_target)
/// look for such rows before they run any statement of the plan, and refuse
/// the whole plan with this error when they find one. Nothing has been
/// changed: no DDL has run and no migration version has been recorded. The
/// host removes or merges the duplicate rows and applies the same plan again.
///
/// The value names the table, the index and its key columns only. It carries
/// no row data.
///
/// The check covers a `CREATE UNIQUE INDEX` step on a table that exists
/// before the plan, over columns that exist before the plan. It reads keys
/// with their pre-plan types and collations. If the plan changes a key's type
/// or collation, duplicates introduced by that change are caught by the
/// database at `CREATE UNIQUE INDEX`, and managed transactional apply rolls
/// back. The preflight follows the
/// backend's own uniqueness rule for `NULL`: PostgreSQL and SQLite treat
/// `NULL` keys as distinct, so rows with a `NULL` key column are ignored;
/// SQL Server treats them as equal, so they are compared. A unique index over
/// a column the same plan adds, a column-level `UNIQUE` and a composite
/// unique constraint are not checked here; if existing rows violate one, the
/// database rejects that statement and the transactional apply rolls back.
/// Conditional indexes apply their structured closed-set predicate to the
/// check, rendered exactly as the `CREATE INDEX` statement renders it (on SQL
/// Server with Unicode `N'...'` literals), so the check reads the rows the
/// index will cover. If the plan adds the predicate column, the check is
/// skipped too. Predicate dependencies are tracked structurally, never
/// inferred from SQL. An opaque SQL Server catalogue filter, which names no
/// column, is checked with its validated text; it is not checked, and the
/// database enforces uniqueness when the index is created, when the same plan
/// adds any column to the table or the filter fails validation (rendering
/// then refuses the plan).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UniqueIndexDuplicates {
    /// The declared table the index belongs to.
    pub table: String,
    /// The unique index the plan creates.
    pub index: String,
    /// The index key columns, in index order.
    pub columns: Vec<String>,
}

impl std::fmt::Display for UniqueIndexDuplicates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "table {} has rows that repeat the key ({}) of planned unique index {}; \
             no migration statement was run",
            self.table,
            self.columns.join(", "),
            self.index
        )
    }
}
impl std::error::Error for UniqueIndexDuplicates {}
impl UniqueIndexDuplicates {
    /// Read a duplicate-key refusal carried by an ORM error.
    pub fn from_error(error: &crate::Error) -> Option<&Self> {
        match error {
            sqlx::Error::Decode(source) => source.downcast_ref::<Self>(),
            _ => None,
        }
    }
    pub(crate) fn into_error(self) -> crate::Error {
        sqlx::Error::Decode(Box::new(self))
    }
}

/// Finds the first planned unique index whose key existing rows repeat.
///
/// Read-only. See [`UniqueIndexDuplicates`] for the exact coverage.
pub(in crate::graphql::orm) async fn unique_index_duplicates<B: crate::graphql::orm::OrmBackend>(
    pool: &B::Pool,
    steps: &[StepRef<'_>],
) -> crate::Result<Option<UniqueIndexDuplicates>> {
    let backend = B::DIALECT;
    if backend == DatabaseBackend::Mysql {
        return Ok(None);
    }
    // A table or column the plan itself creates has no rows or values to
    // repeat yet, and cannot be read before the plan runs.
    let created_tables = steps
        .iter()
        .filter_map(|step| match step {
            StepRef::CreateTable(table) => Some(table.table_name.as_str()),
            _ => None,
        })
        .collect::<std::collections::BTreeSet<_>>();
    let added_columns = steps
        .iter()
        .filter_map(|step| match step {
            StepRef::AddColumn { table_name, column } => {
                Some((table_name.as_str(), column.name.as_str()))
            }
            _ => None,
        })
        .collect::<std::collections::BTreeSet<_>>();
    for step in steps {
        let StepRef::CreateIndex { table_name, index } = step else {
            continue;
        };
        if !index.is_unique
            || index.is_spatial
            || index.columns.is_empty()
            || created_tables.contains(table_name.as_str())
            || index
                .columns
                .iter()
                .any(|column| added_columns.contains(&(table_name.as_str(), column)))
        {
            continue;
        }
        // Closed-set predicates track their sole column explicitly. Do not
        // query a predicate column before this plan creates it (SQLite may
        // even interpret the missing quoted identifier as a string literal).
        // Any future predicate form without known dependencies must skip this
        // preflight and let CREATE UNIQUE INDEX enforce uniqueness instead.
        if index.predicate.as_ref().is_some_and(|predicate| {
            added_columns.contains(&(table_name.as_str(), predicate.column))
        }) {
            continue;
        }
        // An opaque SQL Server catalogue filter names no column. It is probed
        // with the same validated text the index is created with. It is not
        // probed when it fails that validation (the apply refuses the plan
        // before any DDL), on another backend, or when this plan adds a
        // column to the table, which the filter may reference.
        if index.predicate.as_ref().is_some_and(|predicate| {
            predicate.column.is_empty()
                && (backend != DatabaseBackend::Mssql
                    || validate_mssql_step(step).is_err()
                    || added_columns
                        .iter()
                        .any(|(table, _)| *table == table_name.as_str()))
        }) {
            continue;
        }
        let key = index
            .columns
            .iter()
            .map(|column| backend.quote_identifier(column))
            .collect::<Vec<_>>();
        let mut conditions = Vec::new();
        if backend != DatabaseBackend::Mssql {
            conditions.extend(key.iter().map(|column| format!("{column} IS NOT NULL")));
        }
        if let Some(predicate) = index.predicate.as_ref() {
            // The rows the index will cover: the predicate exactly as
            // `CREATE INDEX` renders it.
            conditions.push(render_index_predicate(backend, predicate));
        }
        let filter = if conditions.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conditions.join(" AND "))
        };
        let (top, limit) = if backend == DatabaseBackend::Mssql {
            ("TOP 1 ", "")
        } else {
            ("", " LIMIT 1")
        };
        let sql = format!(
            "SELECT {top}1 AS present FROM {}{filter} GROUP BY {} HAVING COUNT(*) > 1{limit}",
            backend.render_table_identifier_path(table_name),
            key.join(", "),
        );
        if !B::fetch_rows(pool, &sql, &[]).await?.is_empty() {
            return Ok(Some(UniqueIndexDuplicates {
                table: table_name.to_string(),
                index: index.name.to_string(),
                columns: index.columns.iter().map(ToString::to_string).collect(),
            }));
        }
    }
    Ok(None)
}

pub(in crate::graphql::orm) fn table_identifier_conflict<'a>(
    backend: DatabaseBackend,
    tables: impl IntoIterator<Item = &'a str>,
) -> Option<TableIdentifierConflict> {
    let mut seen = std::collections::BTreeMap::new();
    for table in tables {
        let parts = match backend {
            DatabaseBackend::Postgres => {
                crate::graphql::orm::dialect::postgres_resolved_identifier_parts(table)
            }
            DatabaseBackend::Mssql => {
                let Some((schema, table)) = backend.mssql_schema_and_table(table) else {
                    continue;
                };
                vec![schema, table]
            }
            _ => return None,
        };
        if let Some(other) = seen.insert(parts, table) {
            return Some(TableIdentifierConflict {
                table: other.to_owned(),
                other_table: table.to_owned(),
            });
        }
    }
    None
}

// PostgreSQL `format_type` reports one spelling for each built-in type, and
// models may declare any alias of it (`varchar(50)` for
// `character varying(50)`, `int` for `integer`). The spelling below is the
// one `format_type` reports. Only a closed set of built-in names is
// recognised; every other name, including domains, extension types and
// quoted identifiers, is compared case-insensitively as before. This compares
// types only: it never rewrites physical metadata or hashes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::graphql::orm) struct PostgresTypeName {
    /// Canonical base name, without modifiers or a time zone suffix.
    base: &'static str,
    /// Type modifiers, in the form `format_type` reports them.
    modifiers: Vec<u32>,
    /// Whether the type is an array of the base type.
    array: bool,
}

pub(in crate::graphql::orm) fn postgres_type_name(sql_type: &str) -> Option<PostgresTypeName> {
    let mut text = sql_type.trim();
    if text.contains('"') {
        return None;
    }
    let mut array = false;
    while let Some(element) = text.strip_suffix(']') {
        let element = element.trim_end().strip_suffix('[')?;
        text = element.trim_end();
        array = true;
    }
    let (name, modifiers) = match text.find('(') {
        Some(open) => {
            let close = text.rfind(')')?;
            if close < open {
                return None;
            }
            let modifiers = text[open + 1..close]
                .split(',')
                .map(|modifier| modifier.trim().parse::<u32>().ok())
                .collect::<Option<Vec<_>>>()?;
            (
                format!("{} {}", &text[..open], &text[close + 1..]),
                modifiers,
            )
        }
        None => (text.to_string(), Vec::new()),
    };
    let name = name
        .split_ascii_whitespace()
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ");
    let count = modifiers.len();
    let (base, modifiers) = match name.as_str() {
        "varchar" | "character varying" | "char varying" if count <= 1 => {
            ("character varying", modifiers)
        }
        // `character` without a length is `character(1)`.
        "char" | "character" if count == 0 => ("character", vec![1]),
        "char" | "character" | "bpchar" if count == 1 => ("character", modifiers),
        "int2" | "smallint" if count == 0 => ("smallint", modifiers),
        "int" | "int4" | "integer" if count == 0 => ("integer", modifiers),
        "int8" | "bigint" if count == 0 => ("bigint", modifiers),
        "bool" | "boolean" if count == 0 => ("boolean", modifiers),
        "float4" | "real" if count == 0 => ("real", modifiers),
        "float" | "float8" | "double precision" if count == 0 => ("double precision", modifiers),
        // `float(p)` selects a binary precision: up to 24 bits is `real`.
        "float" if count == 1 && (1..=24).contains(&modifiers[0]) => ("real", Vec::new()),
        "float" if count == 1 && (25..=53).contains(&modifiers[0]) => {
            ("double precision", Vec::new())
        }
        "decimal" | "numeric" | "dec" if count == 0 || count == 2 => ("numeric", modifiers),
        // `numeric(p)` has scale zero.
        "decimal" | "numeric" | "dec" if count == 1 => ("numeric", vec![modifiers[0], 0]),
        "timestamptz" | "timestamp with time zone" if count <= 1 => {
            ("timestamp with time zone", modifiers)
        }
        "timestamp" | "timestamp without time zone" if count <= 1 => {
            ("timestamp without time zone", modifiers)
        }
        "timetz" | "time with time zone" if count <= 1 => ("time with time zone", modifiers),
        "time" | "time without time zone" if count <= 1 => ("time without time zone", modifiers),
        "varbit" | "bit varying" if count <= 1 => ("bit varying", modifiers),
        // `bit` without a length is `bit(1)`.
        "bit" if count == 0 => ("bit", vec![1]),
        "bit" if count == 1 => ("bit", modifiers),
        _ => return None,
    };
    Some(PostgresTypeName {
        base,
        modifiers,
        array,
    })
}

/// Whether two PostgreSQL type spellings name the same type.
pub(in crate::graphql::orm) fn postgres_types_equivalent(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
        || matches!(
            (postgres_type_name(left), postgres_type_name(right)),
            (Some(left), Some(right)) if left == right
        )
}

/// Whether PostgreSQL changes `before` to `after` without rewriting the table
/// or rechecking its rows: the same base type with a length or precision that
/// only grows. A foreign key whose members both change this way stays valid
/// throughout, so it does not have to be dropped and re-added.
pub(super) fn postgres_binary_compatible_widening(before: &str, after: &str) -> bool {
    let (Some(before), Some(after)) = (postgres_type_name(before), postgres_type_name(after))
    else {
        return false;
    };
    if before.base != after.base || before.array || after.array {
        return false;
    }
    match (
        before.base,
        before.modifiers.as_slice(),
        after.modifiers.as_slice(),
    ) {
        // A longer limit, or no limit at all.
        ("character varying" | "bit varying", [_], []) => true,
        ("character varying" | "bit varying", [before], [after]) => after >= before,
        // More digits before the decimal point at the same scale, or an
        // unconstrained numeric.
        ("numeric", [_, _], []) => true,
        ("numeric", [before_precision, before_scale], [after_precision, after_scale]) => {
            before_scale == after_scale && after_precision >= before_precision
        }
        _ => false,
    }
}

/// The value domain of a column type, as far as the risk classifier knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ValueDomain {
    /// An integer of this many bits.
    Integer(u32),
    /// IEEE 754 single precision.
    Real,
    /// IEEE 754 double precision.
    Double,
    /// Exact decimal with `(precision, scale)`, or unconstrained.
    Numeric(Option<(u32, u32)>),
    /// Variable-length text with a length limit, or unlimited.
    Text {
        limit: Option<u32>,
        /// Whether the type stores every Unicode character. PostgreSQL and
        /// SQLite text is Unicode for the whole database; SQL Server stores
        /// Unicode only in its `n`-prefixed types, and its other text types
        /// keep only the characters of the collation's code page.
        unicode: bool,
    },
}

/// The domain of the closed set of types whose widenings are known to keep
/// every stored value. Spellings of PostgreSQL, SQLite and SQL Server are
/// recognised; anything else has no known domain.
pub(super) fn value_domain(backend: DatabaseBackend, sql_type: &str) -> Option<ValueDomain> {
    let mssql = backend == DatabaseBackend::Mssql;
    if let Some(name) = postgres_type_name(sql_type) {
        if name.array {
            return None;
        }
        return match (name.base, name.modifiers.as_slice()) {
            ("smallint", []) => Some(ValueDomain::Integer(16)),
            ("integer", []) => Some(ValueDomain::Integer(
                if backend == DatabaseBackend::Sqlite {
                    64
                } else {
                    32
                },
            )),
            ("bigint", []) => Some(ValueDomain::Integer(64)),
            ("real", []) => Some(ValueDomain::Real),
            ("double precision", []) => Some(ValueDomain::Double),
            ("numeric", []) => Some(ValueDomain::Numeric(
                if backend == DatabaseBackend::Postgres {
                    None
                } else {
                    Some((18, 0))
                },
            )),
            ("numeric", [precision, scale]) => {
                Some(ValueDomain::Numeric(Some((*precision, *scale))))
            }
            // SQL Server reads a length-less `varchar` column as `varchar(1)`.
            ("character varying", []) if mssql => None,
            ("character varying", []) => Some(ValueDomain::Text {
                limit: None,
                unicode: true,
            }),
            ("character varying", [length]) => Some(ValueDomain::Text {
                limit: Some(*length),
                unicode: !mssql,
            }),
            _ => None,
        };
    }
    let name = sql_type
        .split_ascii_whitespace()
        .collect::<String>()
        .to_ascii_lowercase();
    // A length-less `nvarchar`, `char` or `nchar` has no domain: SQL Server
    // reads each as a one-character column.
    match name.as_str() {
        "text" | "varchar(max)" => Some(ValueDomain::Text {
            limit: None,
            unicode: !mssql,
        }),
        "nvarchar(max)" => Some(ValueDomain::Text {
            limit: None,
            unicode: true,
        }),
        "tinyint" => Some(ValueDomain::Integer(8)),
        _ => name
            .strip_prefix("nvarchar(")
            .and_then(|rest| rest.strip_suffix(')'))
            .and_then(|length| length.parse().ok())
            .map(|length| ValueDomain::Text {
                limit: Some(length),
                unicode: true,
            }),
    }
}

/// Whether changing a column from `before` to `after` keeps every value the
/// column can hold, exactly. Only a closed set of widenings qualifies: a
/// larger integer, an integer into a wide enough exact numeric or a float
/// that represents it exactly, single into double precision, a numeric with
/// at least the same integer digits and scale, and a longer or unlimited
/// text that stores at least the same characters. Everything else, including
/// every type this function does not recognise, may round, truncate or reject
/// stored values.
pub(super) fn lossless_type_widening(backend: DatabaseBackend, before: &str, after: &str) -> bool {
    use ValueDomain::{Double, Integer, Numeric, Real, Text};
    let (Some(before), Some(after)) = (value_domain(backend, before), value_domain(backend, after))
    else {
        return false;
    };
    // Decimal digits that hold every value of an integer of `bits` bits.
    let digits = |bits: u32| match bits {
        8 => 3,
        16 => 5,
        32 => 10,
        _ => 19,
    };
    match (before, after) {
        (Integer(before), Integer(after)) => after >= before,
        (Integer(_), Numeric(None)) => true,
        (Integer(bits), Numeric(Some((precision, scale)))) => {
            precision.saturating_sub(scale) >= digits(bits)
        }
        // A float represents every integer up to its mantissa width.
        (Integer(bits), Real) => bits <= 16,
        (Integer(bits), Double) => bits <= 32,
        (Real, Double) => true,
        (Numeric(_), Numeric(None)) => true,
        (Numeric(Some((before_precision, before_scale))), Numeric(Some((precision, scale)))) => {
            scale >= before_scale
                && precision.saturating_sub(scale) >= before_precision.saturating_sub(before_scale)
        }
        // Unicode text into a code-page type may replace characters.
        (Text { unicode: true, .. }, Text { unicode: false, .. }) => false,
        (Text { .. }, Text { limit: None, .. }) => true,
        (
            Text {
                limit: Some(before),
                ..
            },
            Text {
                limit: Some(after), ..
            },
        ) => after >= before,
        _ => false,
    }
}

/// Whether a PostgreSQL `AlterColumn` renders `ALTER COLUMN ... TYPE`.
pub(super) fn postgres_type_changed(before: &ColumnModel, after: &ColumnModel) -> bool {
    !postgres_types_equivalent(&before.sql_type, &after.sql_type)
}

// Constraint-backed column flags are not implemented by ALTER TYPE/nullability.
// A standalone unique index is separate metadata and never repairs these flags.
pub(in crate::graphql::orm) fn postgres_alter_metadata_supported(
    before: &ColumnModel,
    after: &ColumnModel,
) -> bool {
    let same_type = postgres_types_equivalent(&before.sql_type, &after.sql_type);
    before.is_primary_key == after.is_primary_key
        && before.is_unique == after.is_unique
        && (before.spatial == after.spatial || !same_type)
}

/// The helper tables that creating `index` makes on `backend`.
pub(super) fn search_helper_tables(
    backend: DatabaseBackend,
    index: &SearchIndexModel,
) -> Vec<String> {
    match backend {
        DatabaseBackend::Postgres => {
            vec![crate::graphql::orm::search_table_name(&index.table_name)]
        }
        DatabaseBackend::Sqlite => match index.strategy {
            SearchIndexStrategy::FallbackTable => vec![
                crate::graphql::orm::search_table_name(&index.table_name),
                crate::graphql::orm::search_token_table_name(&index.table_name),
            ],
            _ => vec![crate::graphql::orm::sqlite_fts_table_name(
                &index.table_name,
            )],
        },
        DatabaseBackend::Mysql | DatabaseBackend::Mssql => Vec::new(),
    }
}

/// Whether two helper table names are one table on `backend`.
///
/// SQLite compares table names without regard to ASCII case. PostgreSQL
/// folds an unquoted identifier to lower case, and the ORM writes helper
/// table names unquoted, so there too names that differ only in ASCII case
/// are one table.
fn same_helper_table(backend: DatabaseBackend, left: &str, right: &str) -> bool {
    match backend {
        DatabaseBackend::Sqlite | DatabaseBackend::Postgres => left.eq_ignore_ascii_case(right),
        DatabaseBackend::Mysql | DatabaseBackend::Mssql => left == right,
    }
}

/// Whether two declared base table names are one table on `backend`.
/// PostgreSQL folds bare non-reserved components; delimited components and
/// names that rendering quotes retain their case.
fn same_base_table(backend: DatabaseBackend, left: &str, right: &str) -> bool {
    match backend {
        DatabaseBackend::Sqlite => left.eq_ignore_ascii_case(right),
        DatabaseBackend::Postgres => {
            crate::graphql::orm::dialect::postgres_resolved_identifier_parts(left)
                == crate::graphql::orm::dialect::postgres_resolved_identifier_parts(right)
        }
        _ => left == right,
    }
}

/// Each `(base table, helper table)` the steps would create. An altered
/// index keeps its base table's own helper table and is not listed.
fn created_search_helpers(
    backend: DatabaseBackend,
    steps: &[StepRef<'_>],
) -> Vec<(String, String)> {
    let mut created = Vec::new();
    let mut add = |index: &SearchIndexModel| {
        for helper in search_helper_tables(backend, index) {
            let entry = (index.table_name.clone(), helper);
            if !created.contains(&entry) {
                created.push(entry);
            }
        }
    };
    for step in steps {
        match step {
            StepRef::CreateTable(table) => table.search_indexes.iter().for_each(&mut add),
            StepRef::CreateSearchIndex { index, .. } => add(index),
            _ => {}
        }
    }
    created
}

/// Two different base tables among `indexes` whose search helper tables are
/// one table on `backend`: base names whose sanitized forms are equal
/// (`a-b` and `a_b`), or that differ only in the case the backend ignores.
pub(in crate::graphql::orm) fn search_helper_collision_among<'a>(
    backend: DatabaseBackend,
    indexes: impl IntoIterator<Item = &'a SearchIndexModel>,
) -> Option<crate::graphql::orm::SearchHelperTableConflict> {
    let mut seen: Vec<(&str, String)> = Vec::new();
    for index in indexes {
        for helper in search_helper_tables(backend, index) {
            if let Some((other, _)) = seen.iter().find(|(other, taken)| {
                same_helper_table(backend, taken, &helper)
                    && !same_base_table(backend, other, &index.table_name)
            }) {
                return Some(crate::graphql::orm::SearchHelperTableConflict {
                    helper_table: helper,
                    table: index.table_name.clone(),
                    other_table: Some((*other).to_owned()),
                });
            }
            seen.push((index.table_name.as_str(), helper));
        }
    }
    None
}

/// [`search_helper_collision_among`] for the search indexes the steps create.
pub(in crate::graphql::orm) fn search_helper_collision(
    backend: DatabaseBackend,
    steps: &[StepRef<'_>],
) -> Option<crate::graphql::orm::SearchHelperTableConflict> {
    let mut created = Vec::new();
    for step in steps {
        match step {
            StepRef::CreateTable(table) => created.extend(table.search_indexes.iter()),
            StepRef::CreateSearchIndex { index, .. } => created.push(*index),
            _ => {}
        }
    }
    search_helper_collision_among(backend, created)
}

/// A helper table the steps would create that already exists in the database
/// without a search metadata row for its base table: it belongs to another
/// base table, to an earlier release's truncated name, or to the host.
///
/// Names are compared as the backend compares the identifiers the ORM
/// writes: without regard to ASCII case on SQLite, and on PostgreSQL as an
/// unquoted identifier, which the server folds to lower case.
///
/// Read-only. A base table that already has its metadata row owns its helper
/// tables, so planning or applying the same plan again reports nothing.
pub(in crate::graphql::orm) async fn search_helper_taken<B: crate::graphql::orm::OrmBackend>(
    pool: &B::Pool,
    steps: &[StepRef<'_>],
) -> crate::Result<Option<crate::graphql::orm::SearchHelperTableConflict>> {
    let backend = B::DIALECT;
    let placeholder = backend.placeholder(1);
    let (exists_sql, recorded_predicate) = match backend {
        // `to_regclass` reads its argument as SQL does: an unquoted name is
        // folded, exactly as the unquoted name in the ORM's `CREATE TABLE`.
        DatabaseBackend::Postgres => (
            format!("SELECT 1 AS present WHERE pg_catalog.to_regclass({placeholder}) IS NOT NULL"),
            format!("table_name = {placeholder}"),
        ),
        DatabaseBackend::Sqlite => (
            format!(
                "SELECT 1 AS present FROM sqlite_master WHERE name = {placeholder} COLLATE NOCASE"
            ),
            format!("table_name = {placeholder} COLLATE NOCASE"),
        ),
        DatabaseBackend::Mysql | DatabaseBackend::Mssql => return Ok(None),
    };
    let exists = |name: String| {
        let exists_sql = &exists_sql;
        async move {
            B::fetch_rows(
                pool,
                exists_sql,
                &[crate::graphql::orm::SqlValue::String(name)],
            )
            .await
            .map(|rows| !rows.is_empty())
        }
    };
    let created = created_search_helpers(backend, steps);
    if created.is_empty() {
        return Ok(None);
    }
    let metadata_table = crate::graphql::orm::search_metadata_table_name();
    let has_metadata = exists(metadata_table.to_owned()).await?;
    for (table, helper) in created {
        if !exists(helper.clone()).await? {
            continue;
        }
        let recorded = has_metadata
            && !B::fetch_rows(
                pool,
                &format!("SELECT 1 AS present FROM {metadata_table} WHERE {recorded_predicate}"),
                &[crate::graphql::orm::SqlValue::String(table.clone())],
            )
            .await?
            .is_empty();
        if !recorded {
            return Ok(Some(crate::graphql::orm::SearchHelperTableConflict {
                helper_table: helper,
                table,
                other_table: None,
            }));
        }
    }
    Ok(None)
}

/// Read the state of the shared SQLite retention context for a plan that
/// creates purge-enabled tables. Read-only, and skipped when `creates_purge` is
/// false. Uses the same rules as introspection. Any other object that has the
/// name makes the `CREATE` fail, so it counts as absent here.
pub(in crate::graphql::orm) async fn sqlite_retention_context<
    B: crate::graphql::orm::OrmBackend,
>(
    pool: &B::Pool,
    creates_purge: bool,
) -> crate::Result<SqliteRetentionContext> {
    if B::DIALECT != DatabaseBackend::Sqlite || !creates_purge {
        return Ok(SqliteRetentionContext::Absent);
    }
    let any = async |sql: &str| {
        B::fetch_rows(pool, sql, &[])
            .await
            .map(|rows| !rows.is_empty())
    };
    if !any(
        "SELECT 1 AS present FROM main.sqlite_master WHERE type = 'table' AND name = '__graphql_orm_retention_context'",
    )
    .await?
    {
        return Ok(SqliteRetentionContext::Absent);
    }
    let exact_shape = any(
        "SELECT 1 AS present WHERE (SELECT COUNT(*) FROM pragma_table_info('__graphql_orm_retention_context', 'main')) = 1 AND EXISTS (SELECT 1 FROM pragma_table_info('__graphql_orm_retention_context', 'main') WHERE name = 'table_name' AND type = 'TEXT' COLLATE NOCASE AND \"notnull\" = 1 AND pk = 1)",
    )
    .await?;
    let usable = exact_shape
        && !any("SELECT 1 AS present FROM main.__graphql_orm_retention_context LIMIT 1").await?;
    Ok(if usable {
        SqliteRetentionContext::Usable
    } else {
        SqliteRetentionContext::Damaged
    })
}

pub(in crate::graphql::orm) fn validate_migration_step_capabilities<'a>(
    backend: DatabaseBackend,
    steps: impl Iterator<Item = StepRef<'a>>,
) -> crate::Result<()> {
    let steps = steps.collect::<Vec<_>>();
    if let Some(conflict) = search_helper_collision(backend, &steps) {
        return Err(conflict.into_error());
    }
    if backend == DatabaseBackend::Postgres {
        for step in &steps {
            if let StepRef::AlterColumn { before, after, .. } = step
                && !postgres_alter_metadata_supported(before, after)
            {
                return Err(sqlx::Error::Protocol(
                    "unsupported PostgreSQL column metadata alteration".into(),
                ));
            }
        }
        if let Some(overlong) = postgres_overlong_identifier(&steps) {
            return Err(sqlx::Error::Protocol(overlong.to_string()));
        }
    }
    for step in &steps {
        validate_step_rendering(backend, step)?;
    }
    Ok(())
}

/// A declared identifier that PostgreSQL would silently truncate.
#[derive(Debug)]
pub(in crate::graphql::orm) struct OverlongPostgresIdentifier {
    pub table_name: String,
    pub kind: &'static str,
    pub name: String,
}

impl std::fmt::Display for OverlongPostgresIdentifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "PostgreSQL {} name `{}` on {} is {} bytes; PostgreSQL truncates identifiers \
             longer than {POSTGRES_MAX_IDENTIFIER_BYTES} bytes, so declare a shorter name",
            self.kind,
            self.name,
            self.table_name,
            self.name.len()
        )
    }
}

/// Returns the first index or constraint a PostgreSQL plan would create under
/// a name longer than 63 bytes. A truncated name never matches its metadata on
/// introspection, so every later plan would drift. Generated names are already
/// bounded; only explicitly declared names reach this check.
pub(in crate::graphql::orm) fn postgres_overlong_identifier(
    steps: &[StepRef<'_>],
) -> Option<OverlongPostgresIdentifier> {
    let mut found = None;
    let mut check = |table_name: &str, kind: &'static str, name: &str| {
        if found.is_none() && name.len() > POSTGRES_MAX_IDENTIFIER_BYTES {
            found = Some(OverlongPostgresIdentifier {
                table_name: table_name.to_owned(),
                kind,
                name: name.to_owned(),
            });
        }
    };
    for step in steps {
        match step {
            StepRef::CreateTable(table) => {
                for index in &table.indexes {
                    check(table.table_name, "index", index.name);
                }
                for foreign_key in table.foreign_keys {
                    if let Some(name) = &foreign_key.constraint_name {
                        check(table.table_name, "foreign key", name);
                    }
                }
                for constraint in table.check_constraints {
                    check(table.table_name, "check constraint", &constraint.name);
                }
                for index in table.search_indexes {
                    check(table.table_name, "search index", &index.name);
                }
            }
            StepRef::CreateIndex { table_name, index } => check(table_name, "index", index.name),
            StepRef::CreateSearchIndex { table_name, index }
            | StepRef::AlterSearchIndex {
                table_name,
                after: index,
                ..
            } => check(table_name, "search index", &index.name),
            StepRef::AddForeignKey {
                table_name,
                foreign_key,
            } => {
                if let Some(name) = &foreign_key.constraint_name {
                    check(table_name, "foreign key", name);
                }
            }
            StepRef::SetCheckConstraints {
                table_name, after, ..
            } => {
                for constraint in after.iter() {
                    check(table_name, "check constraint", &constraint.name);
                }
            }
            _ => {}
        }
    }
    found
}

/// PostgreSQL silently truncates identifiers longer than `NAMEDATALEN - 1`.
pub(super) const POSTGRES_MAX_IDENTIFIER_BYTES: usize = 63;
pub(super) const MSSQL_BIN2_TYPE_SUFFIX: &str = " COLLATE Latin1_General_100_BIN2";

pub(in crate::graphql::orm) fn mssql_column_types_match(current: &str, target: &str) -> bool {
    // A declaration that omits collation adopts the live column's collation.
    // A declaration that explicitly asks for BIN2 must match the catalog.
    let current = if target.ends_with(MSSQL_BIN2_TYPE_SUFFIX) {
        current
    } else {
        current
            .strip_suffix(MSSQL_BIN2_TYPE_SUFFIX)
            .unwrap_or(current)
    };
    current.eq_ignore_ascii_case(target)
}
