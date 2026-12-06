#[cfg(feature = "mssql")]
use super::OrmBackend;
#[cfg(feature = "mssql")]
use super::TableModel;
#[cfg(any(feature = "sqlite", feature = "postgres"))]
use super::core::ForeignKeyColumnPairModel;
#[cfg(feature = "postgres")]
use super::core::RlsOperation;
#[cfg(feature = "mssql")]
use super::core::SqlValue;
use super::core::{
    ColumnModel, ForeignKeyModel, IndexMethod, MigrationPlan, MigrationRisk, MigrationStep,
    PlannedMigrationStep, SchemaDiff, SchemaModel, SearchIndexModel, SearchIndexStrategy,
};
#[cfg(any(feature = "sqlite", feature = "postgres"))]
use super::core::{SearchFieldModel, SearchJsonPathModel, SearchRelationFieldModel, SearchWeight};
#[cfg(feature = "postgres")]
use super::core::{SpatialColumnDef, SpatialGeometryType};
pub(super) use super::default_equivalence::DefaultEquivalence;
use super::dialect::{DatabaseBackend, SqlDialect};
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
use super::owned_schema::{IndexModel, IndexPredicateModel};
use super::owned_schema::{
    IndexPredicateRef, IndexRef, OwnedMigrationPlan, OwnedMigrationStep, SchemaRef, StepRef,
    TableRef,
};
#[cfg(any(feature = "sqlite", feature = "postgres"))]
use super::owned_schema::{OwnedSchemaModel, OwnedTableModel};
use super::query::PoolProvider;
#[cfg(feature = "postgres")]
use super::rls::{LiveRlsEnforcement, LiveRlsPolicy, LiveRlsTable, LiveRlsTarget, RlsTableProbe};
use super::{IntrospectionBackend, RlsIntrospectionBackend};
#[cfg(any(feature = "sqlite", feature = "postgres"))]
use sqlx::Row;

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
fn is_internal_graphql_orm_table(table_name: &str) -> bool {
    table_name.starts_with("__graphql_orm_") || table_name == "spatial_ref_sys"
}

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
/// [`SchemaManager::apply_migration`](super::SchemaManager::apply_migration)
/// and [`SchemaManager::apply_schema_target`](super::SchemaManager::apply_schema_target)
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
pub(super) async fn unique_index_duplicates<B: super::OrmBackend>(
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

pub(super) fn table_identifier_conflict<'a>(
    backend: DatabaseBackend,
    tables: impl IntoIterator<Item = &'a str>,
) -> Option<TableIdentifierConflict> {
    let mut seen = std::collections::BTreeMap::new();
    for table in tables {
        let parts = match backend {
            DatabaseBackend::Postgres => super::dialect::postgres_resolved_identifier_parts(table),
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

// Comparison-only catalog equivalences: never feed these spellings into persisted hashes.
fn timestamp_default_for_comparison(backend: DatabaseBackend, default: &str) -> String {
    let value = super::dialect::canonicalize_column_default_expression(default);
    // Catalog deparsing of these exact ORM expressions only. Quoted format
    // literals remain case-sensitive; no arbitrary SQL is interpreted.
    let postgres_text =
        r#"to_char((now() AT TIME ZONE 'UTC'::text), 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'::text)"#;
    if backend == DatabaseBackend::Postgres && value == postgres_text {
        return super::dialect::implicit_timestamp_defaults(DatabaseBackend::Postgres)
            .unwrap()
            .1
            .into();
    }
    if backend == DatabaseBackend::Mssql
        && (value == "datediff_big(second,'1970-01-01',sysutcdatetime())"
            || value == "datediff_big([second],'1970-01-01',sysutcdatetime())")
    {
        return super::dialect::implicit_timestamp_defaults(DatabaseBackend::Mssql)
            .unwrap()
            .0
            .into();
    }
    if backend == DatabaseBackend::Mssql
        && (value == "CONVERT([varchar](27),sysutcdatetime(),(126))+'Z'"
            || value == "CONVERT([varchar](27),sysutcdatetime(),126)+'Z'")
    {
        return super::dialect::implicit_timestamp_defaults(DatabaseBackend::Mssql)
            .unwrap()
            .1
            .into();
    }

    if (backend == DatabaseBackend::Postgres && value.eq_ignore_ascii_case("NOW()"))
        || (backend == DatabaseBackend::Mssql
            && (value.eq_ignore_ascii_case("SYSUTCDATETIME()")
                || value.eq_ignore_ascii_case("SYSDATETIMEOFFSET()")))
    {
        return value.to_ascii_uppercase();
    }
    value
}

// PostgreSQL adds ::text when deparsing a TEXT literal default. Compare only
// complete literals here: changing the shared canonicalizer would change
// persisted physical/plan hash identities. E-strings emitted by PostgreSQL's
// deparser escape backslashes and quotes; unsupported escape syntax stays
// distinct rather than being interpreted as arbitrary SQL.
fn postgres_text_default_literal(default: &str) -> Option<String> {
    let expression = super::dialect::canonicalize_column_default_expression(default);
    let bytes = expression.as_bytes();
    let escaped = matches!(bytes.first(), Some(b'e' | b'E'));
    let mut index = usize::from(escaped);
    if bytes.get(index) != Some(&b'\'') {
        return None;
    }
    index += 1;
    let mut value = String::new();
    while index < bytes.len() {
        match bytes[index] {
            b'\'' => {
                index += 1;
                if bytes.get(index) == Some(&b'\'') {
                    value.push('\'');
                    index += 1;
                } else {
                    let suffix = expression[index..].trim();
                    return (suffix.is_empty() || suffix.eq_ignore_ascii_case("::text"))
                        .then_some(value);
                }
            }
            b'\\' if escaped => {
                index += 1;
                match bytes.get(index) {
                    Some(b'\\') => value.push('\\'),
                    Some(b'\'') => value.push('\''),
                    _ => return None,
                }
                index += 1;
            }
            _ => {
                let character = expression[index..].chars().next()?;
                value.push(character);
                index += character.len_utf8();
            }
        }
    }
    None
}

#[cfg(test)]
mod search_helper_conflict_tests {
    use super::*;
    use crate::graphql::orm::{MigrationStep, SearchHelperTableConflict};

    fn create(table: &str, strategy: SearchIndexStrategy) -> MigrationStep {
        MigrationStep::CreateSearchIndex {
            table_name: table.to_owned(),
            index: SearchIndexModel {
                name: format!("idx_{}_search", table.len()),
                table_name: table.to_owned(),
                entity_name: table.to_owned(),
                primary_key: "id".into(),
                strategy,
                language: "english".into(),
                tokenizer: "unicode61".into(),
                min_token_len: 2,
                fallback_enabled: false,
                fields: Vec::new(),
                json_paths: Vec::new(),
                relations: Vec::new(),
                readiness_tracked: false,
            },
        }
    }

    /// Two base tables of one plan that need one helper table are refused
    /// with the typed conflict before anything is rendered or run (#528).
    #[test]
    fn a_plan_whose_search_helper_tables_collide_is_refused() {
        // `audit.logs` and `audit_logs` sanitize to the same helper name.
        for (backend, strategy, helper) in [
            (
                DatabaseBackend::Postgres,
                SearchIndexStrategy::PostgresTsvector,
                "__graphql_orm_search_audit_logs",
            ),
            (
                DatabaseBackend::Sqlite,
                SearchIndexStrategy::SqliteFts5,
                "__graphql_orm_fts_audit_logs",
            ),
            (
                DatabaseBackend::Sqlite,
                SearchIndexStrategy::FallbackTable,
                "__graphql_orm_search_audit_logs",
            ),
        ] {
            let steps = [
                create("audit.logs", strategy),
                create("audit_logs", strategy),
            ];
            let refs = steps.iter().map(StepRef::from).collect::<Vec<_>>();
            let expected = SearchHelperTableConflict {
                helper_table: helper.into(),
                table: "audit_logs".into(),
                other_table: Some("audit.logs".into()),
            };
            assert_eq!(
                search_helper_collision(backend, &refs),
                Some(expected.clone()),
                "{backend:?}"
            );
            let error =
                validate_migration_step_capabilities(backend, steps.iter().map(StepRef::from))
                    .unwrap_err();
            assert_eq!(
                SearchHelperTableConflict::from_error(&error),
                Some(&expected)
            );
        }
        // Names that differ only in the case the backend ignores are one
        // helper table as well.
        for (backend, strategy) in [
            (
                DatabaseBackend::Postgres,
                SearchIndexStrategy::PostgresTsvector,
            ),
            (DatabaseBackend::Sqlite, SearchIndexStrategy::SqliteFts5),
        ] {
            let steps = [
                create("Audit-Logs", strategy),
                create("audit_logs", strategy),
            ];
            let refs = steps.iter().map(StepRef::from).collect::<Vec<_>>();
            let conflict = search_helper_collision(backend, &refs).expect("one helper table");
            assert_eq!(conflict.table, "audit_logs", "{backend:?}");
            assert_eq!(conflict.other_table.as_deref(), Some("Audit-Logs"));
        }
        // Bare case variants are one base table on both backends. PostgreSQL
        // target declarations are rejected separately as typed table aliases,
        // rather than misclassified as two owners of a search helper.
        let steps = [
            create("Notes", SearchIndexStrategy::SqliteFts5),
            create("notes", SearchIndexStrategy::SqliteFts5),
        ];
        let refs = steps.iter().map(StepRef::from).collect::<Vec<_>>();
        assert_eq!(
            search_helper_collision(DatabaseBackend::Sqlite, &refs),
            None
        );
        assert_eq!(
            search_helper_collision(DatabaseBackend::Postgres, &refs),
            None
        );
        assert!(table_identifier_conflict(DatabaseBackend::Postgres, ["Notes", "notes"]).is_some());
        assert!(
            table_identifier_conflict(DatabaseBackend::Postgres, ["\"Notes\"", "notes"]).is_none()
        );
        // A whole target is checked the same way as a plan's steps.
        let indexes =
            ["a-b", "a_b"].map(
                |table| match create(table, SearchIndexStrategy::SqliteFts5) {
                    MigrationStep::CreateSearchIndex { index, .. } => index,
                    _ => unreachable!(),
                },
            );
        assert_eq!(
            search_helper_collision_among(DatabaseBackend::Sqlite, &indexes)
                .map(|conflict| conflict.helper_table),
            Some("__graphql_orm_fts_a_b".to_owned())
        );
        // Distinct helper names, and one base table named twice, are fine.
        let steps = [
            create("audit_logs", SearchIndexStrategy::PostgresTsvector),
            create("audit_logs", SearchIndexStrategy::PostgresTsvector),
            create(&"t".repeat(43), SearchIndexStrategy::PostgresTsvector),
            create(
                &format!("{}_80383f974f22964f", "t".repeat(25)),
                SearchIndexStrategy::PostgresTsvector,
            ),
        ];
        let refs = steps.iter().map(StepRef::from).collect::<Vec<_>>();
        assert_eq!(
            search_helper_collision(DatabaseBackend::Postgres, &refs),
            None
        );
    }
}

#[cfg(test)]
mod sqlite_add_column_default_tests {
    use super::*;

    #[test]
    fn timestamp_catalog_equivalences_are_comparison_only_and_literal_sensitive() {
        use super::timestamp_default_for_comparison as compare;
        for (backend, catalog, expected) in [
            (
                DatabaseBackend::Postgres,
                r#"to_char((now() AT TIME ZONE 'UTC'::text), 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'::text)"#,
                super::super::dialect::implicit_timestamp_defaults(DatabaseBackend::Postgres)
                    .unwrap()
                    .1,
            ),
            (
                DatabaseBackend::Mssql,
                "(CONVERT([varchar](27),sysutcdatetime(),(126))+'Z')",
                super::super::dialect::implicit_timestamp_defaults(DatabaseBackend::Mssql)
                    .unwrap()
                    .1,
            ),
            (
                DatabaseBackend::Mssql,
                "(datediff_big(second,'1970-01-01',sysutcdatetime()))",
                super::super::dialect::implicit_timestamp_defaults(DatabaseBackend::Mssql)
                    .unwrap()
                    .0,
            ),
        ] {
            assert_eq!(compare(backend, catalog), expected);
            let different = catalog
                .replace("'UTC'", "'utc'")
                .replace("'Z'", "'z'")
                .replace("'1970-01-01'", "'2000-01-01'");
            assert_ne!(compare(backend, &different), expected);
        }
    }

    #[test]
    fn only_constant_defaults_are_added_in_place() {
        for constant in [
            "'plain'", "'it''s'", "''", "X'00ff'", "7", "-1.5", "NULL", "TRUE",
        ] {
            assert!(sqlite_constant_default(constant), "{constant}");
        }
        for expression in [
            "strftime('%Y-%m-%dT%H:%M:%f000Z', 'now')",
            "(strftime('%s', 'now'))",
            "CURRENT_TIMESTAMP",
            "current_timestamp",
            "'a' || 'b'",
            "(1 + 1)",
        ] {
            assert!(!sqlite_constant_default(expression), "{expression}");
        }
    }

    #[test]
    fn single_step_rendering_marks_non_constant_sqlite_add_column() {
        let column = |default: &str| ColumnModel {
            name: "stamped".into(),
            sql_type: "TEXT".into(),
            spatial: None,
            nullable: false,
            is_primary_key: false,
            is_unique: false,
            default: Some(default.into()),
        };
        let step = |default: &str| MigrationStep::AddColumn {
            table_name: "notes".into(),
            column: column(default),
        };
        let now = "strftime('%Y-%m-%dT%H:%M:%f000Z', 'now')";
        assert_eq!(
            render_migration_step(DatabaseBackend::Sqlite, &step(now)),
            vec![
                "-- sqlite requires table rebuild to add column stamped with a non-constant default to notes"
                    .to_string()
            ]
        );
        assert!(
            render_migration_step(DatabaseBackend::Sqlite, &step("'x'"))[0]
                .starts_with("ALTER TABLE notes ADD COLUMN")
        );
        assert!(
            render_migration_step(DatabaseBackend::Postgres, &step("CURRENT_TIMESTAMP"))[0]
                .starts_with("ALTER TABLE notes ADD COLUMN")
        );
    }
}

#[cfg(test)]
mod postgres_text_default_tests {
    use super::*;

    fn column(default: &str) -> ColumnModel {
        ColumnModel {
            name: "label".into(),
            sql_type: "TEXT".into(),
            spatial: None,
            nullable: false,
            is_primary_key: false,
            is_unique: false,
            default: Some(default.into()),
        }
    }

    #[test]
    fn legacy_text_timestamp_defaults_are_directionally_compatible_on_every_backend() {
        for backend in [
            DatabaseBackend::Sqlite,
            DatabaseBackend::Postgres,
            DatabaseBackend::Mssql,
        ] {
            let (epoch, text) =
                super::super::dialect::implicit_timestamp_defaults(backend).unwrap();
            let mut old = column(epoch);
            let mut new = column(text);
            if backend == DatabaseBackend::Mssql {
                old.sql_type = "NVARCHAR(MAX)".into();
                new.sql_type = "NVARCHAR(MAX)".into();
            }
            assert!(!column_changed_for_backend(backend, &old, &new));
            if backend == DatabaseBackend::Postgres {
                let mut deparsed = old.clone();
                deparsed.default = Some("((EXTRACT(epoch FROM now()))::bigint)::text".into());
                assert!(!column_changed_for_backend(backend, &deparsed, &new));
            }
            assert!(!column_changed_for_backend(backend, &new, &new));
            // No global equivalence, and no suppressing unrelated changes.
            assert!(column_changed_for_backend(backend, &new, &old));
            assert_ne!(
                super::super::dialect::canonicalize_column_default_expression(epoch),
                super::super::dialect::canonicalize_column_default_expression(text)
            );
            let mut unrelated = new.clone();
            unrelated.default = Some("'fixed'".into());
            assert!(column_changed_for_backend(backend, &old, &unrelated));
            old.sql_type = "BIGINT".into();
            new.sql_type = "BIGINT".into();
            assert!(column_changed_for_backend(backend, &old, &new));
        }
    }

    #[test]
    fn compares_complete_text_literals_without_changing_hash_inputs() {
        for (plain, deparsed) in [
            ("''", "''::text"),
            ("'O''Reilly'", "'O''Reilly'::text"),
            ("'雪🦀'", "'雪🦀'::text"),
            ("'x::text'", "'x::text'::text"),
            ("'line\n\tend'", "'line\n\tend'::text"),
            (r"'path\file'", r"E'path\\file'::text"),
            ("'quote'''", r"E'quote\''::text"),
        ] {
            let before = column(deparsed);
            let after = column(plain);
            assert!(!column_changed_for_backend(
                DatabaseBackend::Postgres,
                &before,
                &after
            ));
            assert!(!column_changed_for_backend(
                DatabaseBackend::Postgres,
                &after,
                &before
            ));
            assert!(column_changed_for_backend(
                DatabaseBackend::Sqlite,
                &before,
                &after
            ));
            assert_eq!(before.default.as_deref(), Some(deparsed));
            assert_eq!(after.default.as_deref(), Some(plain));
            assert_eq!(
                super::super::dialect::canonicalize_column_default_expression(deparsed),
                deparsed
            );
        }
    }

    #[test]
    fn preserves_different_values_types_and_unsupported_sql() {
        for expression in [
            "'other'::text",
            "'x'::varchar",
            "'x'::name",
            "'x'::text || ''",
            "lower('x')",
            "'x'::text::text",
            "'x",
            r"E'\x78'::text",
            r"E'\n'::text",
        ] {
            assert!(
                column_changed_for_backend(
                    DatabaseBackend::Postgres,
                    &column(expression),
                    &column("'x'")
                ),
                "{expression}"
            );
        }
        let mut nontext = column("'x'::text");
        nontext.sql_type = "VARCHAR".into();
        let mut target = nontext.clone();
        target.default = Some("'x'".into());
        assert!(column_changed_for_backend(
            DatabaseBackend::Postgres,
            &nontext,
            &target
        ));
        assert!(column_changed_for_backend(
            DatabaseBackend::Postgres,
            &column("'x::text'"),
            &column("'x'")
        ));
    }
}

#[cfg(feature = "sqlite")]
fn parse_sqlite_check_constraints(
    create_sql: &str,
) -> crate::Result<Vec<super::core::CheckConstraintModel>> {
    fn identifier_byte(byte: u8) -> bool {
        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$')
    }

    fn constraint_name(prefix: &str) -> Option<String> {
        let mut tokens = prefix.split_ascii_whitespace();
        while let Some(token) = tokens.next() {
            if token.eq_ignore_ascii_case("constraint") {
                return tokens
                    .next()
                    .map(|name| name.trim_matches(['"', '`', '[', ']']).to_string());
            }
        }
        None
    }

    let bytes = create_sql.as_bytes();
    let mut constraints = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'\'' | b'"' | b'`' => {
                let delimiter = bytes[index];
                index += 1;
                while index < bytes.len() {
                    if bytes[index] == delimiter {
                        if index + 1 < bytes.len() && bytes[index + 1] == delimiter {
                            index += 2;
                        } else {
                            index += 1;
                            break;
                        }
                    } else {
                        index += 1;
                    }
                }
            }
            b'[' => {
                index += 1;
                while index < bytes.len() && bytes[index] != b']' {
                    index += 1;
                }
                index = (index + 1).min(bytes.len());
            }
            b'-' if bytes.get(index + 1) == Some(&b'-') => {
                index += 2;
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index += 2;
                while index + 1 < bytes.len() && !(bytes[index] == b'*' && bytes[index + 1] == b'/')
                {
                    index += 1;
                }
                index = (index + 2).min(bytes.len());
            }
            _ if index + 5 <= bytes.len()
                && bytes[index..index + 5].eq_ignore_ascii_case(b"check")
                && (index == 0 || !identifier_byte(bytes[index - 1]))
                && (index + 5 == bytes.len() || !identifier_byte(bytes[index + 5])) =>
            {
                let keyword = index;
                index += 5;
                while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
                    index += 1;
                }
                if bytes.get(index) != Some(&b'(') {
                    return Err(sqlx::Error::Protocol(
                        "SQLite CHECK constraint is missing its expression".to_string(),
                    ));
                }
                let open = index;
                let mut depth = 0usize;
                let mut delimiter = None;
                let mut close = None;
                while index < bytes.len() {
                    let byte = bytes[index];
                    if let Some(active) = delimiter {
                        if byte == active {
                            if index + 1 < bytes.len() && bytes[index + 1] == active {
                                index += 2;
                                continue;
                            }
                            delimiter = None;
                        }
                    } else {
                        match byte {
                            b'\'' | b'"' | b'`' => delimiter = Some(byte),
                            b'(' => depth += 1,
                            b')' => {
                                depth = depth.checked_sub(1).ok_or_else(|| {
                                    sqlx::Error::Protocol(
                                        "SQLite CHECK constraint has unbalanced parentheses"
                                            .to_string(),
                                    )
                                })?;
                                if depth == 0 {
                                    close = Some(index);
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    index += 1;
                }
                let close = close.ok_or_else(|| {
                    sqlx::Error::Protocol(
                        "SQLite CHECK constraint has an unterminated expression".to_string(),
                    )
                })?;
                let clause_start = create_sql[..keyword]
                    .rfind(',')
                    .or_else(|| create_sql[..keyword].rfind('('))
                    .map_or(0, |position| position + 1);
                let name = constraint_name(&create_sql[clause_start..keyword])
                    .unwrap_or_else(|| format!("__sqlite_unnamed_check_{}", constraints.len()));
                constraints.push(super::core::CheckConstraintModel {
                    name,
                    expression: create_sql[open + 1..close].trim().to_string(),
                });
                index = close + 1;
            }
            _ => index += 1,
        }
    }
    constraints.sort();
    Ok(constraints)
}

#[cfg(all(test, feature = "sqlite"))]
mod sqlite_unicode_check_tests {
    #[test]
    fn unicode_default_before_check_retains_the_constraint() {
        let checks = super::parse_sqlite_check_constraints(
            "CREATE TABLE notes (label TEXT DEFAULT '雪🦀', score INTEGER CONSTRAINT positive CHECK (score >= 0))",
        ).unwrap();
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].name, "positive");
        assert_eq!(checks[0].expression, "score >= 0");
    }
}

pub(crate) fn canonical_check_tokens(expression: &str) -> Option<Vec<String>> {
    let bytes = expression.trim().as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index].is_ascii_whitespace() {
            index += 1;
            continue;
        }
        match bytes[index] {
            b'\'' => {
                index += 1;
                let mut value = String::new();
                let mut closed = false;
                while index < bytes.len() {
                    if bytes[index] == b'\'' {
                        if bytes.get(index + 1) == Some(&b'\'') {
                            value.push('\'');
                            index += 2;
                        } else {
                            index += 1;
                            closed = true;
                            break;
                        }
                    } else {
                        value.push(bytes[index] as char);
                        index += 1;
                    }
                }
                if !closed {
                    return None;
                }
                tokens.push(format!("string:{}:{value}", value.len()));
            }
            b'"' | b'`' | b'[' => {
                let opener = bytes[index];
                let closer = if opener == b'[' { b']' } else { opener };
                index += 1;
                let mut identifier = Vec::new();
                let mut closed = false;
                while index < bytes.len() {
                    if bytes[index] == closer {
                        if bytes.get(index + 1) == Some(&closer) {
                            identifier.push(closer);
                            index += 2;
                            continue;
                        }
                        index += 1;
                        closed = true;
                        break;
                    }
                    identifier.push(bytes[index]);
                    index += 1;
                }
                if !closed {
                    return None;
                }
                let identifier = String::from_utf8(identifier).ok()?;
                if identifier.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b'_' | b'$')
                }) {
                    tokens.push(identifier);
                } else {
                    tokens.push(format!(
                        "quoted_identifier:{}:{identifier}",
                        identifier.len()
                    ));
                }
            }
            byte if byte.is_ascii_alphabetic() || byte == b'_' => {
                let start = index;
                index += 1;
                while index < bytes.len()
                    && (bytes[index].is_ascii_alphanumeric()
                        || matches!(bytes[index], b'_' | b'.' | b'$'))
                {
                    index += 1;
                }
                tokens.push(
                    String::from_utf8(bytes[start..index].to_vec())
                        .ok()?
                        .to_ascii_lowercase(),
                );
            }
            byte if byte.is_ascii_digit()
                || ((byte == b'-' || byte == b'+')
                    && bytes.get(index + 1).is_some_and(u8::is_ascii_digit)) =>
            {
                let start = index;
                index += 1;
                while index < bytes.len()
                    && (bytes[index].is_ascii_digit()
                        || matches!(bytes[index], b'.' | b'e' | b'E' | b'+' | b'-'))
                {
                    index += 1;
                }
                tokens.push(String::from_utf8(bytes[start..index].to_vec()).ok()?);
            }
            b'>' | b'<' | b'=' | b'!' => {
                let start = index;
                index += 1;
                if bytes.get(index) == Some(&b'=')
                    || (bytes[start] == b'<' && bytes.get(index) == Some(&b'>'))
                {
                    index += 1;
                }
                tokens.push(String::from_utf8(bytes[start..index].to_vec()).ok()?);
            }
            b'(' | b')' | b',' => {
                tokens.push((bytes[index] as char).to_string());
                index += 1;
            }
            _ => return None,
        }
    }

    loop {
        if tokens.first().map(String::as_str) != Some("(")
            || tokens.last().map(String::as_str) != Some(")")
        {
            break;
        }
        let mut depth = 0i64;
        let mut wraps_all = true;
        for (position, token) in tokens.iter().enumerate() {
            match token.as_str() {
                "(" => depth += 1,
                ")" => depth -= 1,
                _ => {}
            }
            if depth == 0 && position + 1 < tokens.len() {
                wraps_all = false;
                break;
            }
            if depth < 0 {
                return None;
            }
        }
        if !wraps_all || depth != 0 {
            break;
        }
        tokens.remove(0);
        tokens.pop();
    }
    Some(tokens)
}

fn check_constraints_equivalent(
    current: &[super::core::CheckConstraintModel],
    target: &[super::core::CheckConstraintModel],
) -> bool {
    let canonical = |constraints: &[super::core::CheckConstraintModel]| {
        let mut values = constraints
            .iter()
            .map(|constraint| canonical_check_tokens(&constraint.expression))
            .collect::<Option<Vec<_>>>()?;
        values.sort();
        Some(values)
    };
    match (canonical(current), canonical(target)) {
        (Some(current), Some(target)) => current == target,
        _ => current == target,
    }
}

fn render_default_clause(backend: DatabaseBackend, default: &str) -> String {
    if backend != DatabaseBackend::Sqlite {
        return default.to_string();
    }

    // Render from the canonical form so DDL is stable regardless of whether the
    // metadata stored optional outer parentheses.
    let trimmed = super::dialect::canonicalize_column_default_expression(default);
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

fn render_column_definition(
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

fn render_create_table_statement(backend: DatabaseBackend, table: &TableRef<'_>) -> String {
    render_create_table_statement_for_name(backend, table, table.table_name)
}

fn render_create_table_statement_for_name(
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

pub(super) fn append_only_name(table_name: &str) -> String {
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

fn postgres_dollar_quote(default_tag: &str, body: &str) -> String {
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

fn render_append_only_statements(
    backend: DatabaseBackend,
    table_name: &str,
    enabled: bool,
    retention_purge: bool,
) -> Vec<String> {
    let name = append_only_name(table_name);
    let table = backend.render_identifier_path(table_name);
    match (backend, enabled) {
        (DatabaseBackend::Sqlite, true) => {
            let table_literal = sql_string_literal(table_name);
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
                format!(
                    "CREATE TRIGGER {name}_update BEFORE UPDATE ON {table} BEGIN SELECT RAISE(ABORT, 'append-only entity'); END"
                ),
                if retention_purge {
                    format!(
                        "CREATE TRIGGER {name}_delete BEFORE DELETE ON {table} WHEN NOT EXISTS (SELECT 1 FROM __graphql_orm_retention_context WHERE table_name = {table_literal}) BEGIN SELECT RAISE(ABORT, 'append-only entity'); END"
                    )
                } else {
                    format!(
                        "CREATE TRIGGER {name}_delete BEFORE DELETE ON {table} BEGIN SELECT RAISE(ABORT, 'append-only entity'); END"
                    )
                },
            ]);
            statements
        }
        (DatabaseBackend::Sqlite, false) => vec![
            format!("DROP TRIGGER IF EXISTS {name}_update"),
            format!("DROP TRIGGER IF EXISTS {name}_delete"),
        ],
        (DatabaseBackend::Postgres, true) => {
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
            vec![
                format!("DROP TRIGGER IF EXISTS {name} ON {table}"),
                format!("DROP FUNCTION IF EXISTS {name}()"),
                format!(
                    "CREATE OR REPLACE FUNCTION {name}() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS {}",
                    postgres_dollar_quote("", &function_body)
                ),
                format!("REVOKE ALL ON FUNCTION {name}() FROM PUBLIC"),
                format!(
                    "CREATE TRIGGER {name} BEFORE UPDATE OR DELETE ON {table} FOR EACH ROW EXECUTE FUNCTION {name}()"
                ),
                format!("DO {}", postgres_dollar_quote("graphql_orm", &owner_body)),
            ]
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

const INVALID_MSSQL_APPEND_ONLY_SQL: &str = "THROW 50000, 'SQL Server append-only triggers require a local table and no retention purge', 1";

fn mssql_append_only_identifiers(table_name: &str) -> Option<(String, String)> {
    let backend = DatabaseBackend::Mssql;
    let (schema, table) = backend.mssql_schema_and_table(table_name)?;
    let schema = backend.delimit_raw_identifier(&schema);
    let table = format!("{schema}.{}", backend.delimit_raw_identifier(&table));
    use sha2::{Digest, Sha256};
    let hash = format!("{:x}", Sha256::digest(table.as_bytes()));
    let trigger = format!("{schema}.[graphql_orm_append_only_{}]", &hash[..32]);
    Some((trigger, table))
}

fn mssql_append_only_body(trigger: &str, table: &str) -> String {
    format!(
        "TRIGGER {trigger} ON {table} AFTER UPDATE, DELETE AS BEGIN SET NOCOUNT ON; THROW 50000, N'append-only entity', 1; END"
    )
}

fn constraint_comment(expression: &str) -> String {
    let hex = expression
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!("graphql-orm:{hex}")
}

#[cfg(feature = "postgres")]
fn decode_constraint_comment(comment: &str) -> Option<String> {
    let hex = comment.strip_prefix("graphql-orm:")?;
    if !hex.len().is_multiple_of(2) || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).ok())
        .collect::<Option<Vec<_>>>()?;
    String::from_utf8(bytes).ok()
}

fn render_constraint_comments(backend: DatabaseBackend, table: &TableRef<'_>) -> Vec<String> {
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

// PostgreSQL `format_type` reports one spelling for each built-in type, and
// models may declare any alias of it (`varchar(50)` for
// `character varying(50)`, `int` for `integer`). The spelling below is the
// one `format_type` reports. Only a closed set of built-in names is
// recognised; every other name, including domains, extension types and
// quoted identifiers, is compared case-insensitively as before. This compares
// types only: it never rewrites physical metadata or hashes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PostgresTypeName {
    /// Canonical base name, without modifiers or a time zone suffix.
    base: &'static str,
    /// Type modifiers, in the form `format_type` reports them.
    modifiers: Vec<u32>,
    /// Whether the type is an array of the base type.
    array: bool,
}

pub(super) fn postgres_type_name(sql_type: &str) -> Option<PostgresTypeName> {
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
pub(super) fn postgres_types_equivalent(left: &str, right: &str) -> bool {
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
fn postgres_binary_compatible_widening(before: &str, after: &str) -> bool {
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
enum ValueDomain {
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
fn value_domain(backend: DatabaseBackend, sql_type: &str) -> Option<ValueDomain> {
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
fn lossless_type_widening(backend: DatabaseBackend, before: &str, after: &str) -> bool {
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
fn postgres_type_changed(before: &ColumnModel, after: &ColumnModel) -> bool {
    !postgres_types_equivalent(&before.sql_type, &after.sql_type)
}

// Constraint-backed column flags are not implemented by ALTER TYPE/nullability.
// A standalone unique index is separate metadata and never repairs these flags.
pub(super) fn postgres_alter_metadata_supported(before: &ColumnModel, after: &ColumnModel) -> bool {
    let same_type = postgres_types_equivalent(&before.sql_type, &after.sql_type);
    before.is_primary_key == after.is_primary_key
        && before.is_unique == after.is_unique
        && (before.spatial == after.spatial || !same_type)
}

/// The helper tables that creating `index` makes on `backend`.
fn search_helper_tables(backend: DatabaseBackend, index: &SearchIndexModel) -> Vec<String> {
    match backend {
        DatabaseBackend::Postgres => vec![super::search_table_name(&index.table_name)],
        DatabaseBackend::Sqlite => match index.strategy {
            SearchIndexStrategy::FallbackTable => vec![
                super::search_table_name(&index.table_name),
                super::search_token_table_name(&index.table_name),
            ],
            _ => vec![super::sqlite_fts_table_name(&index.table_name)],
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
            super::dialect::postgres_resolved_identifier_parts(left)
                == super::dialect::postgres_resolved_identifier_parts(right)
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
pub(super) fn search_helper_collision_among<'a>(
    backend: DatabaseBackend,
    indexes: impl IntoIterator<Item = &'a SearchIndexModel>,
) -> Option<super::SearchHelperTableConflict> {
    let mut seen: Vec<(&str, String)> = Vec::new();
    for index in indexes {
        for helper in search_helper_tables(backend, index) {
            if let Some((other, _)) = seen.iter().find(|(other, taken)| {
                same_helper_table(backend, taken, &helper)
                    && !same_base_table(backend, other, &index.table_name)
            }) {
                return Some(super::SearchHelperTableConflict {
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
pub(super) fn search_helper_collision(
    backend: DatabaseBackend,
    steps: &[StepRef<'_>],
) -> Option<super::SearchHelperTableConflict> {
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
pub(super) async fn search_helper_taken<B: super::OrmBackend>(
    pool: &B::Pool,
    steps: &[StepRef<'_>],
) -> crate::Result<Option<super::SearchHelperTableConflict>> {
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
            B::fetch_rows(pool, exists_sql, &[super::SqlValue::String(name)])
                .await
                .map(|rows| !rows.is_empty())
        }
    };
    let created = created_search_helpers(backend, steps);
    if created.is_empty() {
        return Ok(None);
    }
    let metadata_table = super::search_metadata_table_name();
    let has_metadata = exists(metadata_table.to_owned()).await?;
    for (table, helper) in created {
        if !exists(helper.clone()).await? {
            continue;
        }
        let recorded = has_metadata
            && !B::fetch_rows(
                pool,
                &format!("SELECT 1 AS present FROM {metadata_table} WHERE {recorded_predicate}"),
                &[super::SqlValue::String(table.clone())],
            )
            .await?
            .is_empty();
        if !recorded {
            return Ok(Some(super::SearchHelperTableConflict {
                helper_table: helper,
                table,
                other_table: None,
            }));
        }
    }
    Ok(None)
}

pub(super) fn validate_migration_step_capabilities<'a>(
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
pub(super) struct OverlongPostgresIdentifier {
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
pub(super) fn postgres_overlong_identifier(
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
const POSTGRES_MAX_IDENTIFIER_BYTES: usize = 63;
const MSSQL_BIN2_TYPE_SUFFIX: &str = " COLLATE Latin1_General_100_BIN2";

pub(super) fn mssql_column_types_match(current: &str, target: &str) -> bool {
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

pub(super) fn column_changed_for_backend(
    backend: DatabaseBackend,
    before: &ColumnModel,
    after: &ColumnModel,
) -> bool {
    column_changed_with(backend, before, after, DefaultEquivalence::Pinned8e1)
}

pub(super) fn column_changed_with(
    backend: DatabaseBackend,
    before: &ColumnModel,
    after: &ColumnModel,
    equivalence: DefaultEquivalence,
) -> bool {
    let mut before = before.clone();
    let mut after = after.clone();
    if backend == DatabaseBackend::Sqlite {
        // Spatial metadata is not represented in SQLite DDL the same way as Postgres.
        before.spatial = None;
        after.spatial = None;
    }

    let sql_type_changed = if matches!(backend, DatabaseBackend::Postgres | DatabaseBackend::Mssql)
    {
        if backend == DatabaseBackend::Postgres {
            !postgres_types_equivalent(&before.sql_type, &after.sql_type)
        } else {
            !mssql_column_types_match(&before.sql_type, &after.sql_type)
        }
    } else {
        before.sql_type != after.sql_type
    };
    let name_changed = if backend == DatabaseBackend::Mssql {
        backend.identifier_part_name(&before.name) != backend.identifier_part_name(&after.name)
    } else {
        before.name != after.name
    };
    if name_changed
        || sql_type_changed
        || before.nullable != after.nullable
        || before.is_primary_key != after.is_primary_key
        || before.is_unique != after.is_unique
        || before.spatial != after.spatial
    {
        return true;
    }

    let live_default = before
        .default
        .as_deref()
        .map(|default| timestamp_default_for_comparison(backend, default));
    let target_default = after
        .default
        .as_deref()
        .map(|default| timestamp_default_for_comparison(backend, default));
    if live_default == target_default {
        return false;
    }

    // Retain pre-0.92 text timestamp defaults in existing databases. This is a
    // directional compatibility rule, not SQL expression equivalence: changing
    // an existing default between these exact forms requires explicit SQL.
    if (after.sql_type.eq_ignore_ascii_case("TEXT")
        || after.sql_type.eq_ignore_ascii_case("NVARCHAR(MAX)"))
        && let (Some(live), Some(target)) = (&live_default, &target_default)
        && let Some((epoch, text)) = super::dialect::implicit_timestamp_defaults(backend)
        && target == text
        && (live == epoch
            || (backend == DatabaseBackend::Postgres
                && (live.eq_ignore_ascii_case("((extract(epoch from now()))::bigint)::text")
                    || live.eq_ignore_ascii_case("(extract(epoch from now())::bigint)::text"))))
    {
        return false;
    }

    if backend == DatabaseBackend::Postgres
        && before.sql_type.eq_ignore_ascii_case("TEXT")
        && after.sql_type.eq_ignore_ascii_case("TEXT")
        && let (Some(before), Some(after)) = (&before.default, &after.default)
        && let (Some(before), Some(after)) = (
            postgres_text_default_literal(before),
            postgres_text_default_literal(after),
        )
    {
        return before != after;
    }
    if equivalence == DefaultEquivalence::TypedLiteralsV1
        && backend == DatabaseBackend::Postgres
        && let (Some(live), Some(target)) = (&before.default, &after.default)
        && let Some(equal) =
            super::default_equivalence::postgres_typed_defaults_equal(&after.sql_type, live, target)
    {
        return !equal;
    }
    true
}

fn order_tables_by_foreign_keys<'a>(
    tables: &std::collections::BTreeMap<String, &'a TableRef<'a>>,
) -> Vec<&'a TableRef<'a>> {
    fn visit<'a>(
        table_name: &str,
        tables: &std::collections::BTreeMap<String, &'a TableRef<'a>>,
        visiting: &mut std::collections::BTreeSet<String>,
        visited: &mut std::collections::BTreeSet<String>,
        ordered: &mut Vec<&'a TableRef<'a>>,
    ) {
        if visited.contains(table_name) || visiting.contains(table_name) {
            return;
        }
        let Some(table) = tables.get(table_name) else {
            return;
        };

        visiting.insert(table_name.to_string());
        for foreign_key in table.foreign_keys {
            if tables.contains_key(&foreign_key.target_table) {
                visit(
                    &foreign_key.target_table,
                    tables,
                    visiting,
                    visited,
                    ordered,
                );
            }
        }
        visiting.remove(table_name);
        visited.insert(table_name.to_string());
        ordered.push(*table);
    }

    let mut ordered = Vec::new();
    let mut visiting = std::collections::BTreeSet::new();
    let mut visited = std::collections::BTreeSet::new();
    for table_name in tables.keys() {
        visit(
            table_name,
            tables,
            &mut visiting,
            &mut visited,
            &mut ordered,
        );
    }
    ordered
}

fn unique_identifier(name: &str) -> (String, bool) {
    for (open, close) in [('"', '"'), ('`', '`'), ('[', ']')] {
        if let Some(inner) = name.strip_prefix(open).and_then(|s| s.strip_suffix(close)) {
            return (
                inner.replace(&format!("{close}{close}"), &close.to_string()),
                true,
            );
        }
    }
    (name.to_string(), false)
}

fn canonical_unique_key(
    backend: DatabaseBackend,
    key: &[String],
    existing_columns: &[ColumnModel],
) -> Vec<String> {
    key.iter()
        .map(|name| {
            let (name, quoted) = unique_identifier(name);
            match backend {
                DatabaseBackend::Sqlite => name.to_ascii_lowercase(),
                DatabaseBackend::Postgres
                    if !quoted
                        && !existing_columns
                            .iter()
                            .any(|c| unique_identifier(&c.name).0 == name) =>
                {
                    name.to_ascii_lowercase()
                }
                // MSSQL identifier sensitivity depends on database collation, which
                // is not in SchemaModel. Never assume a case-insensitive collation.
                _ => name,
            }
        })
        .collect()
}

/// Compare the current and desired schema models using PostgreSQL rules.
///
/// This is equivalent to calling [`diff_schema_models_for_backend`] with
/// [`DatabaseBackend::Postgres`], regardless of which database features are
/// enabled. Use the explicit backend variant for SQLite or SQL Server.
///
/// The returned [`SchemaDiff`] contains proposed changes for review. Computing
/// it only reads the supplied models.
///
/// # Examples
///
/// ```
/// use graphql_orm::graphql::orm::{MigrationStep, SchemaModel, diff_schema_models};
///
/// let current = SchemaModel {
///     extensions: vec![],
///     tables: vec![],
/// };
/// let target = SchemaModel {
///     extensions: vec!["pgcrypto".into()],
///     tables: vec![],
/// };
///
/// let diff = diff_schema_models(&current, &target);
/// assert!(matches!(
///     diff.steps.as_slice(),
///     [MigrationStep::EnableExtension { name }] if name == "pgcrypto"
/// ));
/// ```
pub fn diff_schema_models(current: &SchemaModel, target: &SchemaModel) -> SchemaDiff {
    diff_schema_models_for_backend(DatabaseBackend::Postgres, current, target)
}

/// Compare the current and desired schema models using the selected backend's rules.
///
/// The backend affects which column types and defaults compare as equivalent,
/// how composite unique keys are compared, and how foreign-key changes are
/// ordered. For example, PostgreSQL and SQLite treat a composite unique key
/// identical to the ordered primary key as redundant. SQL Server treats it
/// as a separate constraint.
///
/// This in-memory comparison returns proposed [`MigrationStep`]s. Use
/// [`try_build_migration_plan`] with the same backend and models to report
/// opaque-index conflicts and render SQL. A diff alone performs no live schema
/// or data checks.
/// For managed runtime migrations, use
/// [`SchemaManager::plan_owned_migration`](super::SchemaManager::plan_owned_migration)
/// followed by the separate, guarded
/// [`SchemaManager::apply_owned_migration`](super::SchemaManager::apply_owned_migration)
/// on a supported backend.
///
/// # Examples
///
/// ```
/// use graphql_orm::graphql::orm::{
///     DatabaseBackend, SchemaModel, diff_schema_models_for_backend,
/// };
///
/// let current = SchemaModel {
///     extensions: vec![],
///     tables: vec![],
/// };
/// let target = current.clone();
///
/// let diff = diff_schema_models_for_backend(DatabaseBackend::Sqlite, &current, &target);
/// assert!(diff.steps.is_empty());
/// ```
pub fn diff_schema_models_for_backend(
    backend: DatabaseBackend,
    current: &SchemaModel,
    target: &SchemaModel,
) -> SchemaDiff {
    SchemaDiff {
        steps: diff_schema_steps(
            backend,
            &SchemaRef::from(current),
            &SchemaRef::from(target),
            DefaultEquivalence::Pinned8e1,
            false,
            super::core::PlanSettings::default_settings(),
        )
        .expect("a structural diff only lists proposed steps")
        .into_iter()
        .map(|step| step.into_legacy(current, target))
        .collect(),
    }
}
/// Reject a declared index that conflicts with a live index we cannot replace.
#[cfg(any(feature = "sqlite", feature = "owned-planning-replay"))]
pub(super) fn diff_schema_views_with(
    backend: DatabaseBackend,
    current: &SchemaRef<'_>,
    target: &SchemaRef<'_>,
    equivalence: DefaultEquivalence,
) -> crate::Result<Vec<OwnedMigrationStep>> {
    diff_schema_views_with_settings(
        backend,
        current,
        target,
        equivalence,
        super::core::PlanSettings::default_settings(),
    )
}

pub(super) fn diff_schema_views_with_settings(
    backend: DatabaseBackend,
    current: &SchemaRef<'_>,
    target: &SchemaRef<'_>,
    equivalence: DefaultEquivalence,
    settings: super::core::PlanSettings<'_>,
) -> crate::Result<Vec<OwnedMigrationStep>> {
    diff_schema_steps(backend, current, target, equivalence, true, settings)
}

pub(super) fn opaque_index_mismatch_message(table: &str, name: &str) -> String {
    format!("Index {table}.{name} has opaque catalog metadata and differs from the declaration")
}

/// Project a successfully planned stage, keeping opaque indexes on retained tables.
pub(super) fn schema_after_stage(current: &SchemaModel, target: &SchemaModel) -> SchemaModel {
    let mut projected = target.clone();
    for table in &mut projected.tables {
        if let Some(live) = current
            .tables
            .iter()
            .find(|live| live.table_name == table.table_name)
        {
            for index in &live.indexes {
                if index
                    .predicate
                    .as_ref()
                    .is_some_and(|p| p.column.is_empty())
                    && !table.indexes.iter().any(|target| target.name == index.name)
                {
                    table.indexes.push(index.clone());
                }
            }
        }
    }
    projected
}

fn diff_schema_steps(
    backend: DatabaseBackend,
    current: &SchemaRef<'_>,
    target: &SchemaRef<'_>,
    equivalence: DefaultEquivalence,
    reject_opaque_conflicts: bool,
    settings: super::core::PlanSettings<'_>,
) -> crate::Result<Vec<OwnedMigrationStep>> {
    let current_tables = current
        .tables
        .iter()
        .map(|table| (table.table_name.clone(), table))
        .collect::<std::collections::BTreeMap<_, _>>();
    let target_tables = target
        .tables
        .iter()
        .map(|table| (table.table_name.clone(), table))
        .collect::<std::collections::BTreeMap<_, _>>();

    let mut steps = Vec::new();
    let mut dropped_foreign_keys = Vec::new();
    let mut added_foreign_keys = Vec::new();

    let current_extensions = current
        .extensions
        .iter()
        .map(|extension| extension.to_ascii_lowercase())
        .collect::<std::collections::BTreeSet<_>>();
    for extension in target.extensions {
        if !current_extensions.contains(&extension.to_ascii_lowercase()) {
            steps.push(OwnedMigrationStep::EnableExtension {
                name: extension.clone(),
            });
        }
    }

    for table in order_tables_by_foreign_keys(&target_tables) {
        let table_name = table.table_name;
        if !current_tables.contains_key(table_name) {
            steps.push(OwnedMigrationStep::CreateTable(table.to_owned()));
        }
    }

    for table in order_tables_by_foreign_keys(&current_tables)
        .into_iter()
        .rev()
    {
        let table_name = table.table_name;
        if !target_tables.contains_key(table_name) {
            if backend != DatabaseBackend::Sqlite {
                for foreign_key in table.foreign_keys {
                    dropped_foreign_keys.push(OwnedMigrationStep::DropForeignKey {
                        table_name: table_name.clone(),
                        foreign_key: foreign_key.clone(),
                    });
                }
            }
            for search_index in table.search_indexes {
                steps.push(OwnedMigrationStep::DropSearchIndex {
                    table_name: table_name.clone(),
                    index_name: search_index.name.clone(),
                });
            }
            steps.push(OwnedMigrationStep::DropTable {
                table_name: table_name.clone(),
            });
            continue;
        }

        let target_table = target_tables[table_name];
        let column_key = |column: &ColumnModel| {
            if backend == DatabaseBackend::Mssql {
                backend.identifier_part_name(&column.name)
            } else {
                column.name.clone()
            }
        };
        let current_columns = table
            .columns
            .iter()
            .map(|column| (column_key(column), column))
            .collect::<std::collections::BTreeMap<_, _>>();
        let target_columns = target_table
            .columns
            .iter()
            .map(|column| (column_key(column), column))
            .collect::<std::collections::BTreeMap<_, _>>();

        for (column_name, column) in &target_columns {
            if !current_columns.contains_key(column_name) {
                steps.push(OwnedMigrationStep::AddColumn {
                    table_name: table_name.clone(),
                    column: (*column).clone(),
                });
            }
        }

        for (column_name, column) in &current_columns {
            if !target_columns.contains_key(column_name) {
                steps.push(OwnedMigrationStep::DropColumn {
                    table_name: table_name.clone(),
                    column_name: column.name.clone(),
                });
                continue;
            }

            let target_column = target_columns[column_name];
            if column_changed_with(backend, column, target_column, equivalence) {
                steps.push(OwnedMigrationStep::AlterColumn {
                    table_name: table_name.clone(),
                    before: (*column).clone(),
                    after: (*target_column).clone(),
                });
            }
        }

        let current_indexes = table
            .indexes
            .iter()
            .map(|index| (index.name.to_string(), index))
            .collect::<std::collections::BTreeMap<_, _>>();
        let target_indexes = target_table
            .indexes
            .iter()
            .map(|index| (index.name.to_string(), index))
            .collect::<std::collections::BTreeMap<_, _>>();

        for (index_name, index) in &target_indexes {
            if let Some(current_index) = current_indexes.get(index_name) {
                let predicates_match = index_predicates_match(
                    backend,
                    current_index.predicate.as_ref(),
                    index.predicate.as_ref(),
                );
                if current_index.has_opaque_catalog_metadata() {
                    if !current_index.same_definition(index, predicates_match) {
                        if settings.allows_replacing_opaque_index(backend, table_name, index_name) {
                            steps.push(OwnedMigrationStep::DropIndex {
                                table_name: table_name.clone(),
                                index_name: index_name.clone(),
                            });
                            steps.push(OwnedMigrationStep::CreateIndex {
                                table_name: table_name.clone(),
                                index: (*index).to_owned(),
                            });
                        } else if reject_opaque_conflicts {
                            return Err(sqlx::Error::Protocol(opaque_index_mismatch_message(
                                table_name, index_name,
                            )));
                        }
                    }
                } else if !current_index.same_definition(index, predicates_match) {
                    steps.push(OwnedMigrationStep::DropIndex {
                        table_name: table_name.clone(),
                        index_name: index_name.clone(),
                    });
                    steps.push(OwnedMigrationStep::CreateIndex {
                        table_name: table_name.clone(),
                        index: (*index).to_owned(),
                    });
                }
            } else {
                steps.push(OwnedMigrationStep::CreateIndex {
                    table_name: table_name.clone(),
                    index: (*index).to_owned(),
                });
            }
        }

        for (index_name, index) in &current_indexes {
            if !index.has_opaque_catalog_metadata() && !target_indexes.contains_key(index_name) {
                steps.push(OwnedMigrationStep::DropIndex {
                    table_name: table_name.clone(),
                    index_name: index_name.clone(),
                });
            }
        }

        let current_search_indexes = table
            .search_indexes
            .iter()
            .map(|index| (index.name.clone(), index))
            .collect::<std::collections::BTreeMap<_, _>>();
        let target_search_indexes = target_table
            .search_indexes
            .iter()
            .map(|index| (index.name.clone(), index))
            .collect::<std::collections::BTreeMap<_, _>>();

        for (index_name, index) in &target_search_indexes {
            if let Some(current_index) = current_search_indexes.get(index_name) {
                if *current_index != *index {
                    steps.push(OwnedMigrationStep::AlterSearchIndex {
                        table_name: table_name.clone(),
                        before: (*current_index).clone(),
                        after: (*index).clone(),
                    });
                }
            } else {
                steps.push(OwnedMigrationStep::CreateSearchIndex {
                    table_name: table_name.clone(),
                    index: (*index).to_owned(),
                });
            }
        }

        for index_name in current_search_indexes.keys() {
            if !target_search_indexes.contains_key(index_name) {
                steps.push(OwnedMigrationStep::DropSearchIndex {
                    table_name: table_name.clone(),
                    index_name: index_name.clone(),
                });
            }
        }

        let current_foreign_keys = table.foreign_keys.iter().fold(
            std::collections::BTreeMap::<_, Vec<_>>::new(),
            |mut grouped, foreign_key| {
                grouped
                    .entry((
                        foreign_key.column_pairs.clone(),
                        foreign_key.target_table.clone(),
                        foreign_key.on_delete.clone(),
                    ))
                    .or_default()
                    .push(foreign_key);
                grouped
            },
        );
        let target_foreign_keys = target_table.foreign_keys.iter().fold(
            std::collections::BTreeMap::<_, Vec<_>>::new(),
            |mut grouped, foreign_key| {
                grouped
                    .entry((
                        foreign_key.column_pairs.clone(),
                        foreign_key.target_table.clone(),
                        foreign_key.on_delete.clone(),
                    ))
                    .or_default()
                    .push(foreign_key);
                grouped
            },
        );

        let foreign_key_identities = current_foreign_keys
            .keys()
            .chain(target_foreign_keys.keys())
            .collect::<std::collections::BTreeSet<_>>();
        // A replaced foreign key (for example a changed delete policy) keeps its generated
        // constraint name, so every drop precedes every add: otherwise PostgreSQL
        // could add the new constraint while the old one still holds the name.
        // PostgreSQL and MSSQL use plan-wide phases (see `order_foreign_key_phases`);
        // SQLite renders FK changes as table rebuilds, so it keeps per-table order.
        let mut table_added_foreign_keys = Vec::new();
        for key in foreign_key_identities {
            let mut current = current_foreign_keys.get(key).cloned().unwrap_or_default();
            let mut target = target_foreign_keys.get(key).cloned().unwrap_or_default();
            current.sort_by_key(|foreign_key| &foreign_key.constraint_name);
            target.sort_by_key(|foreign_key| &foreign_key.constraint_name);
            let common = current.len().min(target.len());
            for foreign_key in current.into_iter().skip(common) {
                let drop = OwnedMigrationStep::DropForeignKey {
                    table_name: table_name.clone(),
                    foreign_key: foreign_key.clone(),
                };
                if backend == DatabaseBackend::Sqlite {
                    steps.push(drop);
                } else {
                    dropped_foreign_keys.push(drop);
                }
            }
            for foreign_key in target.into_iter().skip(common) {
                table_added_foreign_keys.push(OwnedMigrationStep::AddForeignKey {
                    table_name: table_name.clone(),
                    foreign_key: foreign_key.clone(),
                });
            }
        }
        if backend == DatabaseBackend::Sqlite {
            steps.extend(table_added_foreign_keys);
        } else {
            added_foreign_keys.extend(table_added_foreign_keys);
        }
        if table.append_only != target_table.append_only
            || table.retention_purge != target_table.retention_purge
        {
            steps.push(OwnedMigrationStep::SetAppendOnly {
                table_name: table_name.clone(),
                enabled: target_table.append_only,
                retention_purge: target_table.retention_purge,
            });
        }
        let unique_set = |candidate: &TableRef<'_>| {
            let primary = canonical_unique_key(backend, candidate.primary_keys(), table.columns);
            candidate
                .composite_unique_indexes
                .iter()
                .map(|key| canonical_unique_key(backend, key, table.columns))
                // SQLite and PostgreSQL coalesce a CREATE TABLE UNIQUE
                // identical to its ordered PRIMARY KEY into the PK index.
                // SQL Server retains a distinct UNIQUE constraint.
                .filter(|key| {
                    !matches!(backend, DatabaseBackend::Sqlite | DatabaseBackend::Postgres)
                        || *key != primary
                })
                .collect::<std::collections::BTreeSet<_>>()
        };
        let before = unique_set(table);
        let after = unique_set(target_table);
        if before != after {
            steps.push(OwnedMigrationStep::SetCompositeUniques {
                table_name: table_name.clone(),
                before: before.into_iter().collect(),
                after: after.into_iter().collect(),
            });
        }
        if !check_constraints_equivalent(table.check_constraints, target_table.check_constraints) {
            steps.push(OwnedMigrationStep::SetCheckConstraints {
                table_name: table_name.clone(),
                before: table.check_constraints.clone(),
                after: target_table.check_constraints.clone(),
            });
        }
    }

    if backend == DatabaseBackend::Sqlite {
        // SQLite rebuilds install each table's complete target FK set while
        // enforcement is suspended, and validate it once after the last
        // statement, so FK placement cannot observe an incomplete key.
        return Ok(steps);
    }
    Ok(order_foreign_key_phases(
        backend,
        &current_tables,
        &target_tables,
        steps,
        dropped_foreign_keys,
        added_foreign_keys,
    ))
}

/// Normalized referenced/unique key member, for dependency matching only.
/// Over-matching is safe: it detaches or defers a foreign key needlessly.
fn dependency_column(name: &str) -> String {
    unique_identifier(name).0.to_ascii_lowercase()
}

fn dependency_key<'a>(
    columns: impl IntoIterator<Item = &'a str>,
) -> std::collections::BTreeSet<String> {
    columns.into_iter().map(dependency_column).collect()
}

/// Every key a foreign key could reference: the primary key, single-column and
/// composite UNIQUE constraints and, when requested, full unique indexes.
fn referenceable_keys(
    table: &TableRef<'_>,
    include_indexes: bool,
) -> Vec<std::collections::BTreeSet<String>> {
    let mut keys = vec![dependency_key(
        table.primary_keys().iter().map(String::as_str),
    )];
    keys.extend(
        table
            .columns
            .iter()
            // A composite primary key member is not unique on its own.
            .filter(|column| column.is_unique)
            .map(|column| dependency_key([column.name.as_str()])),
    );
    keys.extend(
        table
            .composite_unique_indexes
            .iter()
            .map(|key| dependency_key(key.iter().map(String::as_str))),
    );
    if include_indexes {
        keys.extend(
            table
                .indexes
                .iter()
                .filter(|index| index.is_unique && index.predicate.is_none())
                .map(|index| dependency_key(index.columns.iter().copied())),
        );
    }
    keys
}

/// What the structural phase does to one table's FK dependencies.
#[derive(Default)]
struct KeyChanges {
    /// Keys removed or replaced, on every backend.
    removed_keys: Vec<std::collections::BTreeSet<String>>,
    /// MSSQL: columns altered or dropped. Any FK using them is detached.
    changed_columns: std::collections::BTreeSet<String>,
    /// PostgreSQL: columns whose type changes. An FK is detached only when one
    /// of its source columns and the corresponding referenced column both
    /// change type.
    retyped_columns: std::collections::BTreeSet<String>,
    /// PostgreSQL: the subset of `retyped_columns` whose change is a
    /// binary-compatible widening (see
    /// [`postgres_binary_compatible_widening`]).
    widened_columns: std::collections::BTreeSet<String>,
}

impl KeyChanges {
    fn disturbs(&self, key: &std::collections::BTreeSet<String>) -> bool {
        self.removed_keys.contains(key) || key.iter().any(|c| self.changed_columns.contains(c))
    }
}

/// Order PostgreSQL and MSSQL foreign keys by the target dependency graph.
///
/// FK constraints require their referenced key to be unique when attached and
/// prevent that key from being dropped or altered while attached. The plan
/// therefore runs in three phases. PostgreSQL managed apply runs them in one
/// transaction; MSSQL atomicity depends on the host's executor:
///
/// 1. drop removed FKs and detach retained FKs whose referenced key is removed
///    or replaced (a dropped or replaced unique index, a removed UNIQUE
///    constraint, or a changed primary key or column UNIQUE flag). MSSQL also
///    detaches FKs whose referenced or source columns are altered or dropped,
///    because SQL Server refuses `ALTER COLUMN` on a column an FK uses.
///    PostgreSQL detaches an FK only for a paired type change: one of its source
///    columns and the corresponding referenced column both change type (for
///    example uuid to text). `ALTER COLUMN TYPE` re-adds an attached FK at
///    once, so the first ALTER would fail on mismatched member types. The
///    re-add in phase 3 revalidates every referencing row. A pair whose
///    members both only widen within one base type (a longer `varchar` or
///    `varbit`, or a `numeric` with more precision at the same scale) keeps
///    its FK attached, because the members stay comparable throughout. Every other
///    PostgreSQL column change keeps FKs attached: defaults and nullability do
///    not interact with FKs, a binary-coercible one-sided widening (such as
///    `varchar(50)` to `varchar(100)` or to `text`) stays metadata-only, and an
///    incompatible one-sided change fails whether or not the FK is attached;
/// 2. apply every structural step, so all target tables, primary keys, unique
///    constraints and unique indexes exist;
/// 3. attach added, detached and deferred FKs.
///
/// A new table keeps an inline FK only when the referenced key already exists
/// at its `CREATE TABLE`, which keeps ordinary table creation additive.
/// Cycles, self references to a separately created index, and references to
/// keys established later in the plan are deferred to phase 3.
fn order_foreign_key_phases(
    backend: DatabaseBackend,
    current_tables: &std::collections::BTreeMap<String, &TableRef<'_>>,
    target_tables: &std::collections::BTreeMap<String, &TableRef<'_>>,
    mut steps: Vec<OwnedMigrationStep>,
    mut dropped_foreign_keys: Vec<OwnedMigrationStep>,
    mut added_foreign_keys: Vec<OwnedMigrationStep>,
) -> Vec<OwnedMigrationStep> {
    let mut changes = std::collections::BTreeMap::<String, KeyChanges>::new();
    for step in &steps {
        match step {
            OwnedMigrationStep::DropIndex {
                table_name,
                index_name,
            } => {
                if let Some(index) = current_tables.get(table_name).and_then(|table| {
                    table
                        .indexes
                        .iter()
                        .find(|index| index.name == index_name.as_str())
                }) && index.is_unique
                {
                    changes
                        .entry(table_name.clone())
                        .or_default()
                        .removed_keys
                        .push(dependency_key(index.columns.iter().copied()));
                }
            }
            OwnedMigrationStep::SetCompositeUniques {
                table_name,
                before,
                after,
            } => {
                let entry = changes.entry(table_name.clone()).or_default();
                for key in before.iter().filter(|key| !after.contains(key)) {
                    entry
                        .removed_keys
                        .push(dependency_key(key.iter().map(String::as_str)));
                }
            }
            OwnedMigrationStep::AlterColumn {
                table_name,
                before,
                after,
            } => {
                let entry = changes.entry(table_name.clone()).or_default();
                if before.is_primary_key != after.is_primary_key
                    && let Some(table) = current_tables.get(table_name)
                {
                    entry.removed_keys.push(dependency_key(
                        table.primary_keys().iter().map(String::as_str),
                    ));
                }
                if before.is_unique && !after.is_unique {
                    entry
                        .removed_keys
                        .push(dependency_key([before.name.as_str()]));
                }
                if backend == DatabaseBackend::Mssql {
                    entry
                        .changed_columns
                        .insert(dependency_column(&before.name));
                } else if postgres_type_changed(before, after) {
                    entry
                        .retyped_columns
                        .insert(dependency_column(&before.name));
                    if backend == DatabaseBackend::Postgres
                        && postgres_binary_compatible_widening(&before.sql_type, &after.sql_type)
                    {
                        entry
                            .widened_columns
                            .insert(dependency_column(&before.name));
                    }
                }
            }
            OwnedMigrationStep::DropColumn {
                table_name,
                column_name,
            } => {
                let entry = changes.entry(table_name.clone()).or_default();
                if let Some(table) = current_tables.get(table_name) {
                    let column = dependency_column(column_name);
                    let primary = dependency_key(table.primary_keys().iter().map(String::as_str));
                    if primary.contains(&column) {
                        entry.removed_keys.push(primary);
                    }
                    if table
                        .columns
                        .iter()
                        .any(|c| c.is_unique && dependency_column(&c.name) == column)
                    {
                        entry
                            .removed_keys
                            .push(dependency_key([column_name.as_str()]));
                    }
                }
                if backend == DatabaseBackend::Mssql {
                    entry.changed_columns.insert(dependency_column(column_name));
                }
            }
            _ => {}
        }
    }
    let unchanged = KeyChanges::default();
    let changes_for = |table: &str| changes.get(table).unwrap_or(&unchanged);

    // Detach retained FKs whose dependency is disturbed by the structural phase.
    for (table_name, table) in current_tables {
        if !target_tables.contains_key(table_name) {
            continue;
        }
        for foreign_key in table.foreign_keys {
            let source = dependency_key(foreign_key.source_columns());
            let referenced = dependency_key(foreign_key.target_columns());
            let target_changes = changes_for(&foreign_key.target_table);
            let source_changes = changes_for(table_name);
            // PostgreSQL's ALTER COLUMN TYPE re-adds an attached FK at once, so
            // retyping both members of a pair fails on the first ALTER (42804).
            // A one-sided change keeps the FK attached: a binary-coercible
            // widening stays metadata-only, and an incompatible one fails
            // either way. A pair whose members both only widen within one
            // base type (`varchar(50)` to `varchar(100)`, `numeric(10,2)` to
            // `numeric(12,2)`) also keeps the FK: the members stay comparable
            // at every step and PostgreSQL rewrites neither table, so
            // re-adding the FK would only rescan every referencing row.
            let paired_retype = foreign_key.column_pairs.iter().any(|pair| {
                let source = dependency_column(&pair.source_column);
                let target = dependency_column(&pair.target_column);
                source_changes.retyped_columns.contains(&source)
                    && target_changes.retyped_columns.contains(&target)
                    && !(source_changes.widened_columns.contains(&source)
                        && target_changes.widened_columns.contains(&target))
            });
            let disturbed = target_changes.disturbs(&referenced)
                || paired_retype
                || source
                    .iter()
                    .any(|c| source_changes.changed_columns.contains(c));
            let already_dropped = dropped_foreign_keys.iter().any(|step| {
                matches!(step,
                    OwnedMigrationStep::DropForeignKey { table_name: name, foreign_key: dropped }
                    if name == table_name && dropped == foreign_key)
            });
            if disturbed && !already_dropped {
                dropped_foreign_keys.push(OwnedMigrationStep::DropForeignKey {
                    table_name: table_name.clone(),
                    foreign_key: foreign_key.clone(),
                });
                added_foreign_keys.push(OwnedMigrationStep::AddForeignKey {
                    table_name: table_name.clone(),
                    foreign_key: foreign_key.clone(),
                });
            }
        }
    }

    // Defer inline FKs of new tables whose referenced key is not yet in place.
    let mut created = std::collections::BTreeSet::<String>::new();
    for step in &mut steps {
        let OwnedMigrationStep::CreateTable(table) = step else {
            continue;
        };
        let foreign_keys = std::mem::take(&mut table.foreign_keys);
        for foreign_key in foreign_keys {
            let referenced = dependency_key(foreign_key.target_columns());
            let target = &foreign_key.target_table;
            let available = if *target == table.table_name {
                // Constraints in the same CREATE TABLE exist for its FKs; its
                // ordinary indexes are created by later statements.
                target_tables
                    .get(target)
                    .is_some_and(|t| referenceable_keys(t, false).contains(&referenced))
            } else if created.contains(target) {
                target_tables
                    .get(target)
                    .is_some_and(|t| referenceable_keys(t, true).contains(&referenced))
            } else if target_tables.contains_key(target) && !current_tables.contains_key(target) {
                // Created later in the plan: a cycle among new tables.
                false
            } else if let Some(current) = current_tables.get(target) {
                // A new table is created before existing tables are altered,
                // so an inline FK would see a retyped key's old type. The new
                // table is empty, so attaching it last costs nothing.
                let target_changes = changes_for(target);
                referenceable_keys(current, true).contains(&referenced)
                    && !target_changes.disturbs(&referenced)
                    && !referenced
                        .iter()
                        .any(|c| target_changes.retyped_columns.contains(c))
            } else {
                // Unmanaged reference: preserve the historical inline DDL.
                true
            };
            if available {
                table.foreign_keys.push(foreign_key);
            } else {
                added_foreign_keys.push(OwnedMigrationStep::AddForeignKey {
                    table_name: table.table_name.clone(),
                    foreign_key,
                });
            }
        }
        created.insert(table.table_name.clone());
    }

    dropped_foreign_keys.extend(steps);
    dropped_foreign_keys.extend(added_foreign_keys);
    dropped_foreign_keys
}

fn foreign_key_constraint_name(table_name: &str, foreign_key: &ForeignKeyModel) -> String {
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
    let hash = format!("{:016x}", super::core::fnv1a64(full.as_bytes()));
    let mut prefix_len = 63usize.saturating_sub(hash.len() + 1);
    while !full.is_char_boundary(prefix_len) {
        prefix_len = prefix_len.saturating_sub(1);
    }
    format!("{}_{}", &full[..prefix_len], hash)
}

pub(super) fn migration_step_table_name<'a>(step: &StepRef<'a>) -> Option<&'a str> {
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

fn sqlite_requires_table_rebuild(step: &StepRef<'_>) -> bool {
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
fn sqlite_constant_default(default: &str) -> bool {
    let value = super::dialect::canonicalize_column_default_expression(default);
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

const INVALID_MSSQL_FILTER_SQL: &str =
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

fn created_indexes<'a, 'schema>(step: &'a StepRef<'schema>) -> &'a [IndexRef<'schema>] {
    match step {
        StepRef::CreateTable(table) => table.indexes.as_slice(),
        StepRef::CreateIndex { index, .. } => std::slice::from_ref(index),
        _ => &[],
    }
}

fn validate_step_rendering(backend: DatabaseBackend, step: &StepRef<'_>) -> crate::Result<()> {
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

fn refused_step_sql(backend: DatabaseBackend, error: sqlx::Error) -> &'static str {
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

fn validate_mssql_step(step: &StepRef<'_>) -> crate::Result<()> {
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

fn mssql_closed_opaque_filter(filter: &str) -> bool {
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

fn index_predicates_match(
    backend: DatabaseBackend,
    current: Option<&IndexPredicateRef<'_>>,
    target: Option<&IndexPredicateRef<'_>>,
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
fn render_index_predicate(backend: DatabaseBackend, predicate: &IndexPredicateRef<'_>) -> String {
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

fn render_create_index_statement(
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
fn render_composite_unique_changes(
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

fn sql_string_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn postgres_sql_string_literal(value: &str) -> String {
    DatabaseBackend::Postgres
        .render_string_literal(value)
        .expect("PostgreSQL renders string literals")
}

fn render_mssql_index_literal(value: &str) -> String {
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

fn mssql_has_line_continuation(value: &str) -> bool {
    value.contains("\\\n") || value.contains("\\\r\n")
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg(any(feature = "sqlite", feature = "postgres"))]
enum StructuralSqlToken {
    Ident(String),
    String(String),
    Number(String),
    LeftParen,
    RightParen,
    LeftBracket,
    RightBracket,
    Comma,
    Equals,
    DoubleColon,
    Semicolon,
}

#[cfg(any(feature = "sqlite", feature = "postgres"))]
fn tokenize_structural_sql(sql: &str) -> Option<Vec<StructuralSqlToken>> {
    let mut chars = sql.char_indices().peekable();
    let mut tokens = Vec::new();
    while let Some((_, character)) = chars.next() {
        if character.is_whitespace() {
            continue;
        }
        let token = match character {
            '(' => StructuralSqlToken::LeftParen,
            ')' => StructuralSqlToken::RightParen,
            '[' => StructuralSqlToken::LeftBracket,
            ']' => StructuralSqlToken::RightBracket,
            ',' => StructuralSqlToken::Comma,
            '=' => StructuralSqlToken::Equals,
            ';' => StructuralSqlToken::Semicolon,
            ':' => {
                chars.next_if(|(_, next)| *next == ':')?;
                StructuralSqlToken::DoubleColon
            }
            '\'' => {
                let mut value = String::new();
                loop {
                    let (_, next) = chars.next()?;
                    if next == '\'' {
                        if chars.next_if(|(_, escaped)| *escaped == '\'').is_some() {
                            value.push('\'');
                        } else {
                            break;
                        }
                    } else {
                        value.push(next);
                    }
                }
                StructuralSqlToken::String(value)
            }
            '"' => {
                let mut value = String::new();
                loop {
                    let (_, next) = chars.next()?;
                    if next == '"' {
                        if chars.next_if(|(_, escaped)| *escaped == '"').is_some() {
                            value.push('"');
                        } else {
                            break;
                        }
                    } else {
                        value.push(next);
                    }
                }
                StructuralSqlToken::Ident(value)
            }
            first if first.is_ascii_alphabetic() || first == '_' => {
                let mut value = first.to_string();
                while let Some((_, next)) = chars.peek() {
                    if next.is_ascii_alphanumeric() || *next == '_' {
                        value.push(*next);
                        chars.next();
                    } else {
                        break;
                    }
                }
                StructuralSqlToken::Ident(value)
            }
            first if first.is_ascii_digit() => {
                let mut value = first.to_string();
                while let Some((_, next)) = chars.peek() {
                    if next.is_ascii_digit() {
                        value.push(*next);
                        chars.next();
                    } else {
                        break;
                    }
                }
                StructuralSqlToken::Number(value)
            }
            _ => return None,
        };
        tokens.push(token);
    }
    Some(tokens)
}

#[cfg(any(feature = "sqlite", feature = "postgres"))]
fn structural_ident(token: Option<&StructuralSqlToken>, expected: &str) -> bool {
    matches!(token, Some(StructuralSqlToken::Ident(value)) if value.eq_ignore_ascii_case(expected))
}

#[cfg(any(feature = "sqlite", feature = "postgres"))]
fn strip_redundant_outer_parentheses(mut tokens: &[StructuralSqlToken]) -> &[StructuralSqlToken] {
    loop {
        if tokens.first() != Some(&StructuralSqlToken::LeftParen)
            || tokens.last() != Some(&StructuralSqlToken::RightParen)
        {
            return tokens;
        }
        let mut depth = 0usize;
        let mut encloses_all = true;
        for (index, token) in tokens.iter().enumerate() {
            match token {
                StructuralSqlToken::LeftParen => depth += 1,
                StructuralSqlToken::RightParen => {
                    depth = depth.checked_sub(1).unwrap_or(usize::MAX);
                    if depth == 0 && index + 1 != tokens.len() {
                        encloses_all = false;
                        break;
                    }
                }
                _ => {}
            }
        }
        if !encloses_all || depth != 0 {
            return tokens;
        }
        tokens = &tokens[1..tokens.len() - 1];
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres"))]
fn parse_structural_string_value(
    tokens: &[StructuralSqlToken],
    offset: &mut usize,
) -> Option<String> {
    let StructuralSqlToken::String(value) = tokens.get(*offset)? else {
        return None;
    };
    *offset += 1;
    if tokens.get(*offset) == Some(&StructuralSqlToken::DoubleColon) {
        *offset += 1;
        if !structural_ident(tokens.get(*offset), "text") {
            return None;
        }
        *offset += 1;
    }
    Some(value.clone())
}

#[cfg(any(feature = "sqlite", feature = "postgres"))]
pub(super) fn parse_closed_set_index_predicate(
    backend: DatabaseBackend,
    expression: &str,
) -> Option<IndexPredicateModel> {
    let tokens = tokenize_structural_sql(expression)?;
    let tokens = strip_redundant_outer_parentheses(&tokens);
    let StructuralSqlToken::Ident(column) = tokens.first()? else {
        return None;
    };
    if column.is_empty() {
        return None;
    }
    if tokens.len() == 4
        && structural_ident(tokens.get(1), "is")
        && structural_ident(tokens.get(2), "not")
        && structural_ident(tokens.get(3), "null")
    {
        return Some(IndexPredicateModel {
            column: column.clone(),
            values: Vec::new(),
        });
    }
    // PostgreSQL folds a one-element IN list to equality in the catalog.
    if backend == DatabaseBackend::Postgres
        && let [
            _,
            StructuralSqlToken::Equals,
            StructuralSqlToken::String(value),
            StructuralSqlToken::DoubleColon,
            cast,
        ] = tokens
        && structural_ident(Some(cast), "text")
    {
        return Some(IndexPredicateModel {
            column: column.clone(),
            values: vec![value.clone()],
        });
    }
    let mut offset = 1;
    let is_in = structural_ident(tokens.get(offset), "in");
    if is_in {
        offset += 1;
    } else {
        if tokens.get(offset) != Some(&StructuralSqlToken::Equals)
            || !structural_ident(tokens.get(offset + 1), "any")
        {
            return None;
        }
        offset += 2;
    }
    if tokens.get(offset) != Some(&StructuralSqlToken::LeftParen) {
        return None;
    }
    offset += 1;
    let is_array = !is_in && structural_ident(tokens.get(offset), "array");
    if !is_in {
        if !is_array || tokens.get(offset + 1) != Some(&StructuralSqlToken::LeftBracket) {
            return None;
        }
        offset += 2;
    }
    let mut values = Vec::new();
    loop {
        values.push(parse_structural_string_value(tokens, &mut offset)?);
        if tokens.get(offset) == Some(&StructuralSqlToken::Comma) {
            offset += 1;
            continue;
        }
        break;
    }
    if is_array {
        if tokens.get(offset) != Some(&StructuralSqlToken::RightBracket) {
            return None;
        }
        offset += 1;
        if tokens.get(offset) == Some(&StructuralSqlToken::DoubleColon) {
            offset += 1;
            if !structural_ident(tokens.get(offset), "text")
                || tokens.get(offset + 1) != Some(&StructuralSqlToken::LeftBracket)
                || tokens.get(offset + 2) != Some(&StructuralSqlToken::RightBracket)
            {
                return None;
            }
            offset += 3;
        }
    }
    if tokens.get(offset) != Some(&StructuralSqlToken::RightParen) || offset + 1 != tokens.len() {
        return None;
    }
    values.sort();
    values.dedup();
    Some(IndexPredicateModel {
        column: column.clone(),
        values,
    })
}

#[cfg(all(test, any(feature = "sqlite", feature = "postgres")))]
#[test]
fn parses_non_null_index_predicate_without_accepting_other_conditions() {
    for expression in [r#""ref" IS NOT NULL"#, "(ref IS NOT NULL)"] {
        let predicate =
            parse_closed_set_index_predicate(DatabaseBackend::Sqlite, expression).unwrap();
        assert_eq!(predicate.column, "ref");
        assert!(predicate.values.is_empty());
    }
    assert!(parse_closed_set_index_predicate(DatabaseBackend::Sqlite, "ref IS NULL").is_none());
    assert!(
        parse_closed_set_index_predicate(
            DatabaseBackend::Sqlite,
            "ref IS NOT NULL OR id IS NOT NULL"
        )
        .is_none()
    );
}

#[cfg(feature = "sqlite")]
pub(super) fn sqlite_append_only_trigger_matches(
    sql: &str,
    expected_name: &str,
    expected_table: &str,
    expected_event: &str,
) -> bool {
    let Some(tokens) = tokenize_structural_sql(sql) else {
        return false;
    };
    if !(tokens.len() == 17 || tokens.len() == 18)
        || ![
            (0, "create"),
            (1, "trigger"),
            (3, "before"),
            (4, expected_event),
            (5, "on"),
            (7, "begin"),
            (8, "select"),
            (9, "raise"),
            (11, "abort"),
            (16, "end"),
        ]
        .into_iter()
        .all(|(offset, expected)| structural_ident(tokens.get(offset), expected))
        || !structural_ident(tokens.get(2), expected_name)
        || !structural_ident(tokens.get(6), expected_table)
        || tokens.get(10) != Some(&StructuralSqlToken::LeftParen)
        || tokens.get(12) != Some(&StructuralSqlToken::Comma)
        || tokens.get(14) != Some(&StructuralSqlToken::RightParen)
        || tokens.get(15) != Some(&StructuralSqlToken::Semicolon)
        || (tokens.len() == 18 && tokens.get(17) != Some(&StructuralSqlToken::Semicolon))
    {
        return false;
    }
    matches!(tokens.get(13), Some(StructuralSqlToken::String(message)) if message == "append-only entity")
}

#[cfg(feature = "sqlite")]
pub(super) fn sqlite_retention_delete_trigger_matches(
    sql: &str,
    expected_name: &str,
    expected_table: &str,
) -> bool {
    let expected = format!(
        "CREATE TRIGGER {expected_name} BEFORE DELETE ON {} WHEN NOT EXISTS (SELECT 1 FROM __graphql_orm_retention_context WHERE table_name = {}) BEGIN SELECT RAISE(ABORT, 'append-only entity'); END",
        DatabaseBackend::Sqlite.render_identifier_path(expected_table),
        sql_string_literal(expected_table),
    );
    matches!(
        (tokenize_structural_sql(sql), tokenize_structural_sql(&expected)),
        (Some(actual), Some(expected)) if actual == expected
    )
}

#[cfg(feature = "postgres")]
fn postgres_append_only_function_body_matches(body: &str) -> bool {
    let Some(tokens) = tokenize_structural_sql(body) else {
        return false;
    };
    if !(tokens.len() == 13 || tokens.len() == 14) {
        return false;
    }
    structural_ident(tokens.first(), "begin")
        && structural_ident(tokens.get(1), "raise")
        && structural_ident(tokens.get(2), "exception")
        && structural_ident(tokens.get(3), "using")
        && structural_ident(tokens.get(4), "errcode")
        && tokens.get(5) == Some(&StructuralSqlToken::Equals)
        && tokens.get(6) == Some(&StructuralSqlToken::String("23514".to_string()))
        && tokens.get(7) == Some(&StructuralSqlToken::Comma)
        && structural_ident(tokens.get(8), "message")
        && tokens.get(9) == Some(&StructuralSqlToken::Equals)
        && tokens.get(10)
            == Some(&StructuralSqlToken::String(
                "append-only entity".to_string(),
            ))
        && tokens.get(11) == Some(&StructuralSqlToken::Semicolon)
        && structural_ident(tokens.get(12), "end")
        && (tokens.len() == 13 || tokens.get(13) == Some(&StructuralSqlToken::Semicolon))
}

#[cfg(feature = "postgres")]
fn postgres_retention_function_body_matches(body: &str, expected_table: &str) -> bool {
    let expected = format!(
        "BEGIN IF TG_OP = 'DELETE' AND current_setting('graphql_orm.retention_entity', true) = {} THEN RETURN OLD; END IF; RAISE EXCEPTION USING ERRCODE = '23514', MESSAGE = 'append-only entity'; END",
        postgres_sql_string_literal(expected_table),
    );
    matches!(
        (
            tokenize_structural_sql(body),
            tokenize_structural_sql(&expected)
        ),
        (Some(actual), Some(expected)) if actual == expected
    )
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

fn render_search_metadata_upsert(
    backend: DatabaseBackend,
    index: &SearchIndexModel,
) -> Vec<String> {
    let metadata_table = super::search_metadata_table_name();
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

fn render_create_search_index_statement(
    backend: DatabaseBackend,
    index: &SearchIndexModel,
) -> Vec<String> {
    let mut statements = render_search_metadata_upsert(backend, index);
    let table = super::search_table_name(&index.table_name);
    let fts_table = super::sqlite_fts_table_name(&index.table_name);
    let token_table = super::search_token_table_name(&index.table_name);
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
                    super::sanitize_search_name(&index.table_name)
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

fn render_drop_search_index_statement(
    backend: DatabaseBackend,
    table_name: &str,
    index_name: &str,
) -> Vec<String> {
    let table = super::search_table_name(table_name);
    let fts_table = super::sqlite_fts_table_name(table_name);
    let token_table = super::search_token_table_name(table_name);
    let metadata_table = super::search_metadata_table_name();
    match backend {
        DatabaseBackend::Postgres => vec![
            // An RLS entity's delete trigger names this table; never leave it
            // pointing at a dropped search table.
            super::rls::render_drop_search_delete_trigger_sql(table_name),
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

#[cfg(any(feature = "sqlite", feature = "postgres"))]
fn parse_search_weight(value: &str) -> SearchWeight {
    match value {
        "A" => SearchWeight::A,
        "B" => SearchWeight::B,
        "C" => SearchWeight::C,
        _ => SearchWeight::D,
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres"))]
fn parse_search_strategy(value: &str) -> SearchIndexStrategy {
    match value {
        "postgres_tsvector" => SearchIndexStrategy::PostgresTsvector,
        "sqlite_fts5" => SearchIndexStrategy::SqliteFts5,
        "mysql_fulltext" => SearchIndexStrategy::MysqlFullText,
        "mssql_fulltext" => SearchIndexStrategy::MssqlFullText,
        _ => SearchIndexStrategy::FallbackTable,
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres"))]
fn parse_search_index_config(config_json: &str) -> Option<SearchIndexModel> {
    let value = serde_json::from_str::<serde_json::Value>(config_json).ok()?;
    let fields = value
        .get("fields")
        .and_then(|value| value.as_array())
        .map(|fields| {
            fields
                .iter()
                .filter_map(|field| {
                    Some(SearchFieldModel {
                        field_name: field.get("field")?.as_str()?.to_string(),
                        column_name: field.get("column")?.as_str()?.to_string(),
                        weight: parse_search_weight(
                            field
                                .get("weight")
                                .and_then(|value| value.as_str())
                                .unwrap_or("D"),
                        ),
                        alias: field
                            .get("alias")
                            .and_then(|value| value.as_str())
                            .map(str::to_string),
                        policy: field
                            .get("policy")
                            .and_then(|value| value.as_str())
                            .map(str::to_string),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let relations = value
        .get("relations")
        .and_then(|value| value.as_array())
        .map(|relations| {
            relations
                .iter()
                .filter_map(|relation| {
                    Some(SearchRelationFieldModel {
                        relation_field: relation.get("relation")?.as_str()?.to_string(),
                        target_type: relation.get("target")?.as_str()?.to_string(),
                        fields: relation
                            .get("fields")
                            .and_then(|value| value.as_array())
                            .map(|fields| {
                                fields
                                    .iter()
                                    .filter_map(|field| field.as_str().map(str::to_string))
                                    .collect()
                            })
                            .unwrap_or_default(),
                        weight: parse_search_weight(
                            relation
                                .get("weight")
                                .and_then(|value| value.as_str())
                                .unwrap_or("D"),
                        ),
                        max_items: relation
                            .get("max_items")
                            .and_then(|value| value.as_u64())
                            .unwrap_or(100) as usize,
                        policy: relation
                            .get("policy")
                            .and_then(|value| value.as_str())
                            .map(str::to_string),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let json_paths = value
        .get("json_paths")
        .and_then(|value| value.as_array())
        .map(|json_paths| {
            json_paths
                .iter()
                .filter_map(|json_path| {
                    Some(SearchJsonPathModel {
                        field_name: json_path.get("field")?.as_str()?.to_string(),
                        column_name: json_path.get("column")?.as_str()?.to_string(),
                        path: json_path.get("path")?.as_str()?.to_string(),
                        weight: parse_search_weight(
                            json_path
                                .get("weight")
                                .and_then(|value| value.as_str())
                                .unwrap_or("D"),
                        ),
                        policy: json_path
                            .get("policy")
                            .and_then(|value| value.as_str())
                            .map(str::to_string),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Some(SearchIndexModel {
        name: value.get("name")?.as_str()?.to_string(),
        table_name: value.get("table")?.as_str()?.to_string(),
        entity_name: value.get("entity")?.as_str()?.to_string(),
        primary_key: value.get("primary_key")?.as_str()?.to_string(),
        strategy: parse_search_strategy(value.get("strategy")?.as_str()?),
        language: value
            .get("language")
            .and_then(|value| value.as_str())
            .unwrap_or("english")
            .to_string(),
        tokenizer: value
            .get("tokenizer")
            .and_then(|value| value.as_str())
            .unwrap_or("unicode61")
            .to_string(),
        min_token_len: value
            .get("min_token_len")
            .and_then(|value| value.as_u64())
            .unwrap_or(2) as usize,
        fallback_enabled: value
            .get("fallback_enabled")
            .and_then(|value| value.as_bool())
            .unwrap_or(true),
        fields,
        json_paths,
        relations,
        readiness_tracked: value.get("readiness").is_some(),
    })
}

#[cfg(any(feature = "sqlite", feature = "postgres"))]
fn attach_search_indexes(tables: &mut [OwnedTableModel], search_indexes: Vec<SearchIndexModel>) {
    for search_index in search_indexes {
        if let Some(table) = tables
            .iter_mut()
            .find(|table| table.table_name == search_index.table_name)
        {
            table.search_indexes.push(search_index);
        }
    }
}

// This is deliberately not executable outside the ORM migration executor.
// A model-only CREATE TABLE cannot preserve physical SQLite DDL. The executor
// expands this directive from sqlite_master in the migration transaction.
pub(super) const SQLITE_UNIQUE_REBUILD_PREFIX: &str =
    "SELECT graphql_orm_rebuild_composite_unique('";
pub(super) const SQLITE_TABLE_REBUILD_PREFIX: &str = "SELECT graphql_orm_rebuild_table('";
pub(super) const SQLITE_TEXT_PRIMARY_KEY_REBUILD_PREFIX: &str =
    "SELECT graphql_orm_tighten_text_primary_key('";

fn sqlite_unique_rebuild_directive(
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

#[cfg(feature = "sqlite")]
#[path = "sqlite_unique_rebuild.rs"]
pub(super) mod sqlite_unique_rebuild;

fn render_sqlite_table_rebuild_statements(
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
pub(super) fn render_migration_step_view(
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
                statements.extend(render_append_only_statements(
                    backend,
                    table.table_name,
                    true,
                    table.retention_purge,
                ));
            }
            statements.extend(render_constraint_comments(backend, table));
            statements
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
        } => render_append_only_statements(backend, table_name, *enabled, *retention_purge),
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
fn render_mssql_alter_column(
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
fn mssql_character_type(sql_type: &str) -> bool {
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

/// Classify without a backend or source schema.
///
/// A type widening must preserve values on every supported backend. Enabling
/// append-only enforcement without retention purge is additive; enabling
/// retention purge is destructive because the prior enforcement state is
/// unknown, and disabling append-only enforcement is always destructive.
/// Database planners and [`PlannedSchemaStage::steps`](super::PlannedSchemaStage::steps)
/// classify with their backend and source schema instead.
pub fn classify_migration_step(step: &MigrationStep) -> PlannedMigrationStep {
    let (risk, reason) = classify_migration_step_view(&StepRef::from(step));
    PlannedMigrationStep {
        step: step.clone(),
        risk,
        reason: reason.into(),
    }
}
pub(super) fn classify_migration_step_view(step: &StepRef<'_>) -> (MigrationRisk, &'static str) {
    classify_migration_step_context(None, step, None)
}

pub(super) fn classify_migration_step_context(
    backend: Option<DatabaseBackend>,
    step: &StepRef<'_>,
    prior_append_only: Option<(bool, bool)>,
) -> (MigrationRisk, &'static str) {
    let (risk, reason) = match step {
        StepRef::EnableExtension { .. } => (
            MigrationRisk::Additive,
            "enables a database extension without changing row data",
        ),
        StepRef::CreateTable(_) => (
            MigrationRisk::Additive,
            "creates a new table without changing existing data",
        ),
        StepRef::DropTable { .. } => (
            MigrationRisk::Destructive,
            "drops an existing table and its data",
        ),
        StepRef::AddColumn { column, .. } if column.nullable || column.default.is_some() => (
            MigrationRisk::Additive,
            "adds a nullable or defaulted column",
        ),
        StepRef::AddColumn { .. } => (
            MigrationRisk::Risky,
            "adds a required column without a default",
        ),
        StepRef::DropColumn { .. } => (
            MigrationRisk::Destructive,
            "drops an existing column and its data",
        ),
        StepRef::AlterColumn { before, after, .. } => {
            let type_changed = !postgres_types_equivalent(&before.sql_type, &after.sql_type);
            // A type change that can lose stored values outranks every other
            // change the same step makes.
            if (before.is_unique && !after.is_unique)
                || (before.is_primary_key && !after.is_primary_key)
            {
                (
                    MigrationRisk::Destructive,
                    "removes column uniqueness or primary-key enforcement",
                )
            } else if type_changed
                && !backend.map_or_else(
                    || {
                        [
                            DatabaseBackend::Postgres,
                            DatabaseBackend::Sqlite,
                            DatabaseBackend::Mssql,
                        ]
                        .into_iter()
                        .all(|backend| {
                            lossless_type_widening(backend, &before.sql_type, &after.sql_type)
                        })
                    },
                    |backend| lossless_type_widening(backend, &before.sql_type, &after.sql_type),
                )
            {
                (
                    MigrationRisk::Destructive,
                    "changes an existing column to a type that may round, truncate, or reject stored values",
                )
            } else if before.nullable && !after.nullable {
                (
                    MigrationRisk::Risky,
                    "tightens nullability on an existing column",
                )
            } else if !type_changed {
                (
                    MigrationRisk::Compatible,
                    "changes column metadata without changing the SQL type",
                )
            } else {
                (
                    MigrationRisk::Risky,
                    "widens an existing column type without losing stored values",
                )
            }
        }
        StepRef::CreateIndex { .. } => (
            MigrationRisk::Additive,
            "creates an index without changing row data",
        ),
        // The step names the index but not whether it is unique, and a unique
        // index is a constraint: every index drop needs the destructive gate.
        StepRef::DropIndex { .. } => (
            MigrationRisk::Destructive,
            "drops an existing index and any uniqueness it enforces",
        ),
        StepRef::CreateSearchIndex { .. } => (
            MigrationRisk::Additive,
            "creates full-text search structures without backfilling row data",
        ),
        StepRef::DropSearchIndex { .. } => {
            (MigrationRisk::Risky, "drops full-text search structures")
        }
        StepRef::AlterSearchIndex { .. } => (
            MigrationRisk::Risky,
            "recreates full-text search structures and requires an explicit rebuild",
        ),
        StepRef::AddForeignKey { .. } => (
            MigrationRisk::Risky,
            "adds a constraint that may reject existing rows",
        ),
        StepRef::DropForeignKey { .. } => (
            MigrationRisk::Destructive,
            "drops an existing referential constraint",
        ),
        // Enforcement without the retention-purge exception is the strictest
        // append-only state, so reaching it never relaxes anything.
        StepRef::SetAppendOnly {
            enabled: true,
            retention_purge: false,
            ..
        } => (
            MigrationRisk::Additive,
            "adds append-only database enforcement that prevents row mutation",
        ),
        // Purge-enabled enforcement adds protection to an unprotected table
        // but relaxes a table that already rejects every delete. Without a
        // known prior state the step fails closed.
        StepRef::SetAppendOnly {
            enabled: true,
            retention_purge: true,
            ..
        } if prior_append_only.is_some_and(|(enabled, purge)| !enabled || purge) => (
            MigrationRisk::Additive,
            "adds append-only database enforcement that admits bounded retention purge",
        ),
        StepRef::SetAppendOnly { enabled: true, .. } => (
            MigrationRisk::Destructive,
            "enables retention purge on append-only enforcement, or has no known prior enforcement state",
        ),
        StepRef::SetAppendOnly { enabled: false, .. } => (
            MigrationRisk::Destructive,
            "removes append-only database enforcement",
        ),
        StepRef::SetCompositeUniques { before, after, .. }
            if before.iter().any(|unique| !after.contains(unique)) =>
        {
            (
                MigrationRisk::Destructive,
                "removes or changes existing composite uniqueness",
            )
        }
        StepRef::SetCompositeUniques { .. } => (
            MigrationRisk::Risky,
            "adds composite uniqueness that may reject existing duplicate rows",
        ),
        StepRef::SetCheckConstraints { before, after, .. }
            if before.iter().any(|constraint| !after.contains(constraint)) =>
        {
            (
                MigrationRisk::Destructive,
                "removes or changes existing same-row check constraints",
            )
        }
        StepRef::SetCheckConstraints { .. } => (
            MigrationRisk::Risky,
            "adds same-row check constraints that may reject existing rows",
        ),
    };

    (risk, reason)
}

pub(super) fn classify_migration_steps_for_backend(
    backend: DatabaseBackend,
    steps: &[MigrationStep],
    current: &SchemaModel,
) -> Vec<PlannedMigrationStep> {
    steps
        .iter()
        .map(|step| {
            let prior = match step {
                MigrationStep::SetAppendOnly { table_name, .. } => current
                    .tables
                    .iter()
                    .find(|t| &t.table_name == table_name)
                    .map(|t| (t.append_only, t.retention_purge)),
                _ => None,
            };
            let (risk, reason) =
                classify_migration_step_context(Some(backend), &StepRef::from(step), prior);
            PlannedMigrationStep {
                step: step.clone(),
                risk,
                reason: reason.into(),
            }
        })
        .collect()
}

pub fn classify_migration_steps(steps: &[MigrationStep]) -> Vec<PlannedMigrationStep> {
    steps.iter().map(classify_migration_step).collect()
}

/// Build a migration plan. An unresolved opaque-index conflict or a step
/// the backend cannot render produces a statement that fails when executed.
/// Use [`try_build_migration_plan`] to report an opaque-index conflict in Rust.
pub fn build_migration_plan(
    backend: DatabaseBackend,
    current: &SchemaModel,
    target: &SchemaModel,
) -> MigrationPlan {
    try_build_migration_plan(backend, current, target).unwrap_or_else(|_| MigrationPlan {
        backend,
        steps: Vec::new(),
        statements: vec![
            match backend {
                DatabaseBackend::Postgres => {
                    "DO $$ BEGIN RAISE EXCEPTION 'conflicting opaque catalog index'; END; $$"
                }
                DatabaseBackend::Mssql => "THROW 50000, 'Conflicting opaque catalog index', 1",
                DatabaseBackend::Sqlite | DatabaseBackend::Mysql => {
                    "SELECT /* conflicting opaque catalog index */ FROM"
                }
            }
            .to_owned(),
        ],
    })
}

/// Build a migration plan and report a conflicting opaque catalog index.
/// The plan preserves opaque indexes on retained tables.
pub fn try_build_migration_plan(
    backend: DatabaseBackend,
    current: &SchemaModel,
    target: &SchemaModel,
) -> crate::Result<MigrationPlan> {
    try_build_migration_plan_with_settings(
        backend,
        current,
        target,
        super::core::PlanSettings::default_settings(),
    )
}

pub(super) fn try_build_migration_plan_with_settings(
    backend: DatabaseBackend,
    current: &SchemaModel,
    target: &SchemaModel,
    settings: super::core::PlanSettings<'_>,
) -> crate::Result<MigrationPlan> {
    let plan = build_migration_plan_views_with_settings(
        backend,
        &SchemaRef::from(current),
        &SchemaRef::from(target),
        DefaultEquivalence::Pinned8e1,
        settings,
    )?;
    Ok(MigrationPlan {
        backend: plan.backend,
        steps: plan
            .steps
            .into_iter()
            .map(|step| step.into_legacy(current, target))
            .collect(),
        statements: plan.statements,
    })
}

/// Plan with an explicit default comparison profile. Statement rendering is
/// shared and unchanged; the profile only decides whether a column differs.
pub(super) fn build_migration_plan_views_with(
    backend: DatabaseBackend,
    current: &SchemaRef<'_>,
    target: &SchemaRef<'_>,
    equivalence: DefaultEquivalence,
) -> crate::Result<OwnedMigrationPlan> {
    build_migration_plan_views_with_settings(
        backend,
        current,
        target,
        equivalence,
        super::core::PlanSettings::default_settings(),
    )
}

pub(super) fn build_migration_plan_views_with_settings(
    backend: DatabaseBackend,
    current: &SchemaRef<'_>,
    target: &SchemaRef<'_>,
    equivalence: DefaultEquivalence,
    settings: super::core::PlanSettings<'_>,
) -> crate::Result<OwnedMigrationPlan> {
    let empty_extensions = Vec::new();
    let mut target_for_backend = target.clone();
    if backend != DatabaseBackend::Postgres {
        target_for_backend.extensions = &empty_extensions;
    }
    let steps = diff_schema_views_with_settings(
        backend,
        current,
        &target_for_backend,
        equivalence,
        settings,
    )?;
    let statements = render_owned_plan_steps(backend, current, &target_for_backend, &steps);
    Ok(OwnedMigrationPlan {
        backend,
        steps,
        statements,
    })
}

pub(super) fn render_owned_plan_steps(
    backend: DatabaseBackend,
    current: &SchemaRef<'_>,
    target_for_backend: &SchemaRef<'_>,
    steps: &[OwnedMigrationStep],
) -> Vec<String> {
    if let Some(error) = steps
        .iter()
        .find_map(|step| validate_step_rendering(backend, &StepRef::from(step)).err())
    {
        return vec![refused_step_sql(backend, error).to_owned()];
    }
    match backend {
        DatabaseBackend::Sqlite => {
            let current_tables = current
                .tables
                .iter()
                .map(|table| (table.table_name.as_str(), table))
                .collect::<std::collections::BTreeMap<_, _>>();
            let target_tables = target_for_backend
                .tables
                .iter()
                .map(|table| (table.table_name.as_str(), table))
                .collect::<std::collections::BTreeMap<_, _>>();
            let rebuild_tables = steps
                .iter()
                .filter(|step| sqlite_requires_table_rebuild(&StepRef::from(*step)))
                .filter_map(|step| migration_step_table_name(&StepRef::from(step)))
                .collect::<std::collections::BTreeSet<_>>();
            let mut statements = Vec::new();
            let mut rebuilt_tables = std::collections::BTreeSet::new();

            if !rebuild_tables.is_empty() {
                statements.push("PRAGMA foreign_keys = OFF".to_string());
            }

            for step in steps {
                let table_name = migration_step_table_name(&StepRef::from(step));
                if let Some(table_name) = table_name
                    && rebuild_tables.contains(table_name)
                {
                    if rebuilt_tables.insert(table_name.to_string())
                        && let (Some(current_table), Some(target_table)) = (
                            current_tables.get(table_name),
                            target_tables.get(table_name),
                        )
                    {
                        if let Some((before, after)) = steps.iter().find_map(|step| match step {
                            OwnedMigrationStep::SetCompositeUniques {
                                table_name: name,
                                before,
                                after,
                            } if name == table_name => Some((before, after)),
                            _ => None,
                        }) {
                            let is_additive_sqlite_add_column =
                                |step: &OwnedMigrationStep| match step {
                                    OwnedMigrationStep::AddColumn { column, .. } => {
                                        !sqlite_requires_table_rebuild(&StepRef::from(step))
                                            && !column.is_primary_key
                                            && !column.is_unique
                                    }
                                    _ => false,
                                };
                            let mixed = steps.iter().any(|step| {
                                migration_step_table_name(&StepRef::from(step)) == Some(table_name)
                                    && !matches!(
                                        step,
                                        OwnedMigrationStep::SetCompositeUniques { .. }
                                            | OwnedMigrationStep::CreateIndex { .. }
                                            | OwnedMigrationStep::DropIndex { .. }
                                    )
                                    && !is_additive_sqlite_add_column(step)
                            });
                            if !mixed {
                                for add_step in steps.iter().filter(|step| {
                                    migration_step_table_name(&StepRef::from(*step))
                                        == Some(table_name)
                                        && is_additive_sqlite_add_column(step)
                                }) {
                                    statements.extend(render_migration_step_view(
                                        backend,
                                        &StepRef::from(add_step),
                                    ));
                                }
                            }
                            statements.push(sqlite_unique_rebuild_directive(
                                table_name, before, after, mixed,
                            ));
                        } else {
                            statements.extend(render_sqlite_table_rebuild_statements(
                                current_table,
                                target_table,
                            ));
                        }
                    }
                    if matches!(
                        step,
                        OwnedMigrationStep::CreateIndex { .. }
                            | OwnedMigrationStep::DropIndex { .. }
                    ) {
                        statements
                            .extend(render_migration_step_view(backend, &StepRef::from(step)));
                    }
                    continue;
                }
                statements.extend(render_migration_step_view(backend, &StepRef::from(step)));
            }

            if !rebuild_tables.is_empty() {
                statements.push("PRAGMA foreign_keys = ON".to_string());
            }

            statements
        }
        _ => steps
            .iter()
            .flat_map(|step| render_migration_step_view(backend, &StepRef::from(step)))
            .collect::<Vec<_>>(),
    }
}

pub fn migration_filename(version: &str, description: &str) -> String {
    let normalized = description
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim_matches('_')
        .to_string();
    format!("{}_{}.sql", version, normalized)
}

pub fn render_migration_file(plan: &MigrationPlan, version: &str, description: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!("-- version: {}\n", version));
    out.push_str(&format!("-- description: {}\n", description));
    out.push_str(&format!("-- backend: {:?}\n\n", plan.backend));
    for statement in &plan.statements {
        out.push_str(statement);
        if !statement.trim_end().ends_with(';') {
            out.push(';');
        }
        out.push('\n');
    }
    out
}

/// Render a migration and write it to the named directory, creating parent
/// directories as needed. If the file already exists, this overwrites it.
///
/// This function performs blocking filesystem I/O. From async code, call it
/// on a blocking thread, for example with `tokio::task::spawn_blocking`.
///
/// # Errors
///
/// Returns the I/O error if creating the directory or writing the file fails.
pub fn write_migration_file(
    directory: impl AsRef<std::path::Path>,
    plan: &MigrationPlan,
    version: &str,
    description: &str,
) -> Result<std::path::PathBuf, std::io::Error> {
    let path = directory
        .as_ref()
        .join(migration_filename(version, description));
    std::fs::create_dir_all(directory.as_ref())?;
    std::fs::write(&path, render_migration_file(plan, version, description))?;
    Ok(path)
}

pub async fn introspect_schema<B, P>(provider: &P) -> crate::Result<SchemaModel>
where
    B: IntrospectionBackend,
    P: PoolProvider<B>,
{
    B::introspect_schema(provider.pool()).await
}

#[cfg(feature = "sqlite")]
async fn sqlite_retention_context_is_valid(
    connection: &mut sqlx::SqliteConnection,
) -> crate::Result<bool> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '__graphql_orm_retention_context')",
    )
    .fetch_one(&mut *connection)
    .await?;
    if !exists {
        return Ok(false);
    }
    let columns = sqlx::query("PRAGMA table_info(__graphql_orm_retention_context)")
        .fetch_all(&mut *connection)
        .await?;
    if columns.len() != 1 {
        return Ok(false);
    }
    let column = &columns[0];
    let valid_column = column.try_get::<String, _>("name")? == "table_name"
        && column
            .try_get::<String, _>("type")?
            .eq_ignore_ascii_case("TEXT")
        && column.try_get::<i64, _>("notnull")? == 1
        && column.try_get::<i64, _>("pk")? == 1;
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM __graphql_orm_retention_context")
        .fetch_one(&mut *connection)
        .await?;
    Ok(valid_column && rows == 0)
}

#[cfg(feature = "sqlite")]
pub async fn introspect_sqlite_schema(
    provider: &impl PoolProvider<super::SqliteBackend>,
) -> crate::Result<SchemaModel> {
    introspect_owned_sqlite_schema(provider)
        .await
        .map(OwnedSchemaModel::into_legacy)
}
#[cfg(feature = "sqlite")]
pub(super) async fn introspect_owned_sqlite_schema(
    provider: &impl PoolProvider<super::SqliteBackend>,
) -> crate::Result<OwnedSchemaModel> {
    #[cfg(all(test, feature = "owned-planning-replay"))]
    super::runtime_migration::REPLAY_OBSERVATIONS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);

    let mut connection = provider.pool().acquire().await?;
    introspect_owned_sqlite_connection(&mut connection).await
}
#[cfg(feature = "sqlite")]
pub(super) async fn introspect_owned_sqlite_connection(
    connection: &mut sqlx::SqliteConnection,
) -> crate::Result<OwnedSchemaModel> {
    introspect_owned_sqlite_connection_with_internal(connection, false).await
}
#[cfg(feature = "sqlite")]
pub(super) async fn introspect_owned_sqlite_connection_with_internal(
    connection: &mut sqlx::SqliteConnection,
    include_internal: bool,
) -> crate::Result<OwnedSchemaModel> {
    let retention_context_valid = sqlite_retention_context_is_valid(&mut *connection).await?;
    // SQLite reserves the literal sqlite_ prefix case-insensitively; LIKE would
    // also hide user tables whose seventh character is not an underscore.
    let table_rows = sqlx::query(
        "SELECT name, sql FROM sqlite_master WHERE type = 'table' AND substr(name, 1, 7) <> 'sqlite_' COLLATE NOCASE ORDER BY name",
    )
    .fetch_all(&mut *connection)
    .await?;

    let mut tables = Vec::new();
    for row in table_rows {
        let table_name: String = row.try_get("name")?;
        let create_sql: String = row.try_get::<Option<String>, _>("sql")?.unwrap_or_default();
        if !include_internal && is_internal_graphql_orm_table(&table_name) {
            continue;
        }

        let pragma_table_info = format!(
            "PRAGMA main.table_info({})",
            DatabaseBackend::Sqlite.delimit_raw_identifier(&table_name)
        );
        let column_rows = sqlx::query(&pragma_table_info)
            .fetch_all(&mut *connection)
            .await?;
        let column_name = |name: String| DatabaseBackend::Sqlite.raw_name_in_declared_form(&name);
        let mut ordered_keys = column_rows
            .iter()
            .map(|row| {
                Ok((
                    row.try_get::<i64, _>("pk")?,
                    column_name(row.try_get("name")?),
                ))
            })
            .collect::<crate::Result<Vec<_>>>()?;
        ordered_keys.retain(|(ordinal, _)| *ordinal > 0);
        ordered_keys.sort_by_key(|(ordinal, _)| *ordinal);
        let primary_keys = ordered_keys
            .into_iter()
            .map(|(_, name)| name)
            .collect::<Vec<_>>();
        let mut columns = column_rows
            .into_iter()
            .map(|row| {
                let name = column_name(row.try_get("name")?);
                let sql_type: String = row.try_get("type")?;
                let nullable = row.try_get::<i64, _>("notnull")? == 0;
                let default = row
                    .try_get::<Option<String>, _>("dflt_value")?
                    .map(|value| super::dialect::canonicalize_column_default_expression(&value));
                let is_primary_key = row.try_get::<i64, _>("pk")? > 0;
                Ok(ColumnModel {
                    name,
                    sql_type,
                    spatial: None,
                    nullable,
                    is_primary_key,
                    // Populated below from UNIQUE constraint autoindexes.
                    is_unique: false,
                    default,
                })
            })
            .collect::<crate::Result<Vec<_>>>()?;
        let primary_key = primary_keys
            .first()
            .cloned()
            .unwrap_or_else(|| "id".to_string());

        let pragma_index_list = format!(
            "PRAGMA main.index_list({})",
            DatabaseBackend::Sqlite.delimit_raw_identifier(&table_name)
        );
        let index_rows = sqlx::query(&pragma_index_list)
            .fetch_all(&mut *connection)
            .await?;
        let mut indexes = Vec::new();
        let mut composite_unique_indexes = Vec::new();
        for row in index_rows {
            let index_name: String = row.try_get("name")?;
            let unique = row.try_get::<i64, _>("unique")? != 0;
            // SQLite 3.16+: origin is "c" (CREATE INDEX), "u" (UNIQUE constraint),
            // or "pk" (PRIMARY KEY). Older builds omit the column; treat missing as "c".
            let origin = row
                .try_get::<String, _>("origin")
                .unwrap_or_else(|_| "c".to_string());

            let pragma_index_info = format!(
                "PRAGMA main.index_xinfo({})",
                DatabaseBackend::Sqlite.delimit_raw_identifier(&index_name)
            );
            let index_info_rows = sqlx::query(&pragma_index_info)
                .fetch_all(&mut *connection)
                .await?;
            let mut index_columns = Vec::new();
            let mut custom_collation = false;
            for index_row in index_info_rows {
                // index_xinfo also returns the auxiliary rowid column with
                // key=0. It is not part of the declared index key.
                if index_row.try_get::<i64, _>("key").unwrap_or(1) == 0 {
                    continue;
                }
                let seqno: i64 = index_row.try_get("seqno").unwrap_or(0);
                let name = index_row
                    .try_get::<Option<String>, _>("name")?
                    .ok_or_else(|| {
                        sqlx::Error::Protocol(format!(
                            "SQLite expression index {index_name} is not representable by graphql-orm"
                        ))
                    })?;
                let direction = if index_row.try_get::<i64, _>("desc").unwrap_or(0) != 0 {
                    super::core::IndexDirection::Desc
                } else {
                    super::core::IndexDirection::Asc
                };
                custom_collation |= !index_row
                    .try_get::<String, _>("coll")?
                    .eq_ignore_ascii_case("BINARY");
                index_columns.push((seqno, column_name(name), direction));
            }
            index_columns.sort_by_key(|(seqno, ..)| *seqno);
            let column_names = index_columns
                .iter()
                .map(|(_, name, _)| name.clone())
                .collect::<Vec<_>>();
            let column_directions = index_columns
                .iter()
                .map(|(_, _, direction)| *direction)
                .collect::<Vec<_>>();

            // Inline UNIQUE / PRIMARY KEY constraints become sqlite_autoindex_*
            // entries. Named CREATE INDEX / CREATE UNIQUE INDEX keep their names.
            if index_name.starts_with("sqlite_autoindex_") || origin == "u" || origin == "pk" {
                // Map UNIQUE constraints back onto column / composite metadata so
                // #[unique] fields replan as no-ops after file reopen. PRIMARY KEY
                // autoindexes (origin pk) do not set is_unique.
                if unique && origin == "u" {
                    if column_names.len() == 1 {
                        if let Some(column) = columns
                            .iter_mut()
                            .find(|column| column.name == column_names[0])
                        {
                            // Keep primary-key identity separate; generated
                            // schemas mark PK via is_primary_key, not is_unique.
                            if !column.is_primary_key {
                                column.is_unique = true;
                            }
                        }
                    } else if column_names.len() > 1 {
                        composite_unique_indexes.push(column_names);
                    }
                }
                continue;
            }

            let predicate = if custom_collation || row.try_get::<i64, _>("partial")? != 0 {
                let index_sql: Option<String> = sqlx::query_scalar(
                    "SELECT sql FROM main.sqlite_master WHERE type = 'index' AND name = ?",
                )
                .bind(&index_name)
                .fetch_optional(&mut *connection)
                .await?
                .flatten();
                let expression = index_sql
                    .as_deref()
                    .and_then(sqlite_unique_rebuild::index_filter);
                let parsed = expression.and_then(|expression| {
                    let mut predicate =
                        parse_closed_set_index_predicate(DatabaseBackend::Sqlite, expression)?;
                    predicate.column = column_name(predicate.column);
                    Some(predicate)
                });
                Some(if custom_collation {
                    IndexPredicateModel::opaque_definition(index_sql.ok_or_else(|| {
                        sqlx::Error::Protocol(format!(
                            "Missing SQLite definition for index {index_name}"
                        ))
                    })?)
                } else {
                    parsed.unwrap_or_else(|| {
                        IndexPredicateModel::opaque(
                            expression.or(index_sql.as_deref()).map(str::to_owned),
                        )
                    })
                })
            } else {
                None
            };

            indexes.push(IndexModel {
                name: index_name,
                columns: column_names,
                column_directions,
                included_columns: Vec::new(),
                is_unique: unique,
                method: IndexMethod::Default,
                is_spatial: false,
                predicate,
            });
        }

        let pragma_fk_list = format!(
            "PRAGMA main.foreign_key_list({})",
            DatabaseBackend::Sqlite.delimit_raw_identifier(&table_name)
        );
        let foreign_key_rows = sqlx::query(&pragma_fk_list)
            .fetch_all(&mut *connection)
            .await?;
        let mut grouped_foreign_keys =
            std::collections::BTreeMap::<i64, Vec<(i64, String, String, String, String)>>::new();
        for row in foreign_key_rows {
            grouped_foreign_keys
                .entry(row.try_get("id")?)
                .or_default()
                .push((
                    row.try_get("seq")?,
                    row.try_get("from")?,
                    row.try_get("table")?,
                    row.try_get("to")?,
                    row.try_get("on_delete")?,
                ));
        }
        let mut foreign_keys = Vec::with_capacity(grouped_foreign_keys.len());
        for (constraint_id, mut members) in grouped_foreign_keys {
            members.sort_by_key(|(sequence, ..)| *sequence);
            if members
                .iter()
                .enumerate()
                .any(|(expected, (actual, ..))| *actual != expected as i64)
            {
                return Err(sqlx::Error::Protocol(format!(
                    "SQLite foreign key {constraint_id} on {table_name} has invalid member ordinals"
                )));
            }
            let Some((_, _, target_table, _, delete_rule)) = members.first() else {
                continue;
            };
            if members
                .iter()
                .any(|(_, _, member_target, _, member_delete)| {
                    member_target != target_table || member_delete != delete_rule
                })
            {
                return Err(sqlx::Error::Protocol(format!(
                    "SQLite foreign key {constraint_id} on {table_name} has inconsistent member metadata"
                )));
            }
            let column_pairs = members
                .iter()
                .map(
                    |(_, source_column, _, target_column, _)| ForeignKeyColumnPairModel {
                        source_column: column_name(source_column.clone()),
                        target_column: column_name(target_column.clone()),
                    },
                )
                .collect();
            foreign_keys.push(ForeignKeyModel {
                // PRAGMA foreign_key_list does not expose the optional SQLite
                // constraint name. Semantic identity is the ordered key.
                constraint_name: None,
                column_pairs,
                target_table: target_table.clone(),
                is_multiple: false,
                on_delete: match delete_rule.as_str() {
                    "CASCADE" => super::core::DeletePolicy::Cascade,
                    "SET NULL" => super::core::DeletePolicy::SetNull,
                    _ => super::core::DeletePolicy::Restrict,
                },
            });
        }
        let append_name = append_only_name(&table_name);
        let append_trigger_rows = sqlx::query(
            "SELECT name, sql FROM sqlite_master
             WHERE type = 'trigger' AND name IN (?, ?)",
        )
        .bind(format!("{append_name}_update"))
        .bind(format!("{append_name}_delete"))
        .fetch_all(&mut *connection)
        .await?;
        let mut valid_update = false;
        let mut valid_delete = false;
        let mut retention_delete = false;
        for row in append_trigger_rows {
            let trigger_name: String = row.try_get("name")?;
            let trigger_sql: Option<String> = row.try_get("sql")?;
            let Some(trigger_sql) = trigger_sql else {
                continue;
            };
            if trigger_name == format!("{append_name}_update") {
                valid_update = sqlite_append_only_trigger_matches(
                    &trigger_sql,
                    &trigger_name,
                    &table_name,
                    "update",
                );
            } else if trigger_name == format!("{append_name}_delete") {
                valid_delete = sqlite_append_only_trigger_matches(
                    &trigger_sql,
                    &trigger_name,
                    &table_name,
                    "delete",
                );
                retention_delete = sqlite_retention_delete_trigger_matches(
                    &trigger_sql,
                    &trigger_name,
                    &table_name,
                );
            }
        }

        tables.push(OwnedTableModel {
            entity_name: table_name.clone(),
            table_name,
            primary_key: primary_key.clone(),
            primary_keys,
            default_sort: primary_key.clone(),
            columns,
            indexes,
            composite_unique_indexes,
            foreign_keys,
            search_indexes: Vec::new(),
            append_only: valid_update && (valid_delete || retention_delete),
            retention_purge: retention_context_valid && valid_update && retention_delete,
            check_constraints: parse_sqlite_check_constraints(&create_sql)?,
        });
    }

    let metadata_exists = sqlx::query(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = '__graphql_orm_search_metadata'",
    )
    .fetch_optional(&mut *connection)
    .await?
    .is_some();
    if metadata_exists {
        let rows = sqlx::query(
            "SELECT config_json FROM __graphql_orm_search_metadata ORDER BY entity_name",
        )
        .fetch_all(&mut *connection)
        .await?;
        let search_indexes = rows
            .into_iter()
            .filter_map(|row| {
                row.try_get::<String, _>("config_json")
                    .ok()
                    .and_then(|config| parse_search_index_config(&config))
            })
            .collect::<Vec<_>>();
        attach_search_indexes(&mut tables, search_indexes);
    }

    Ok(OwnedSchemaModel {
        extensions: Vec::new(),
        tables,
        limits: Default::default(),
    })
}

#[cfg(feature = "sqlite")]
impl IntrospectionBackend for super::SqliteBackend {
    async fn introspect_schema(pool: &Self::Pool) -> crate::Result<SchemaModel> {
        introspect_sqlite_schema(pool).await
    }
}

#[cfg(feature = "sqlite")]
impl RlsIntrospectionBackend for super::SqliteBackend {
    async fn probe_row_security(
        _pool: &Self::Pool,
        paths: &[String],
    ) -> crate::Result<Vec<Option<bool>>> {
        Ok(vec![Some(false); paths.len()])
    }
}

#[cfg(any(feature = "postgres", feature = "mssql"))]
fn classify_postgres_unique_constraints(
    mut members: Vec<(String, String, i64)>,
) -> (std::collections::HashSet<String>, Vec<Vec<String>>) {
    members.sort_by(|left, right| (&left.0, left.2).cmp(&(&right.0, right.2)));
    let mut grouped = std::collections::BTreeMap::<String, Vec<String>>::new();
    for (constraint, column, _) in members {
        grouped.entry(constraint).or_default().push(column);
    }
    let mut single_columns = std::collections::HashSet::new();
    let mut composite = Vec::new();
    for columns in grouped.into_values() {
        if let [column] = columns.as_slice() {
            single_columns.insert(column.clone());
        } else if columns.len() > 1 {
            composite.push(columns);
        }
    }
    (single_columns, composite)
}

#[cfg(feature = "postgres")]
fn parse_postgres_geometry_type(sql_type: &str) -> Option<SpatialColumnDef> {
    let trimmed = sql_type.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower == "geometry" {
        return Some(SpatialColumnDef::geometry(SpatialGeometryType::Geometry, 0));
    }
    if !lower.starts_with("geometry(") || !lower.ends_with(')') {
        return None;
    }

    let inner = &trimmed["geometry(".len()..trimmed.len() - 1];
    let mut parts = inner.split(',').map(str::trim);
    let geometry_type = parts
        .next()
        .and_then(SpatialGeometryType::from_sql)
        .unwrap_or(SpatialGeometryType::Geometry);
    let srid = parts
        .next()
        .and_then(|value| value.parse::<i32>().ok())
        .unwrap_or(0);
    Some(SpatialColumnDef::geometry(geometry_type, srid))
}

#[cfg(all(test, feature = "postgres"))]
mod postgres_unique_constraint_tests {
    use super::classify_postgres_unique_constraints;

    #[test]
    fn groups_unique_constraints_without_flattening_composite_members() {
        let (single, composite) = classify_postgres_unique_constraints(vec![
            ("uq_pair".into(), "second".into(), 2),
            ("uq_one".into(), "email".into(), 1),
            ("uq_pair".into(), "first".into(), 1),
        ]);

        assert_eq!(single.into_iter().collect::<Vec<_>>(), vec!["email"]);
        assert_eq!(composite, vec![vec!["first", "second"]]);
    }
}

#[cfg(feature = "postgres")]
pub async fn introspect_postgres_schema(
    provider: &impl PoolProvider<super::PostgresBackend>,
) -> crate::Result<SchemaModel> {
    introspect_owned_postgres_schema(provider)
        .await
        .map(OwnedSchemaModel::into_legacy)
}
#[cfg(feature = "postgres")]
pub(super) async fn introspect_owned_postgres_schema(
    provider: &impl PoolProvider<super::PostgresBackend>,
) -> crate::Result<OwnedSchemaModel> {
    #[cfg(all(test, feature = "owned-planning-replay"))]
    super::runtime_migration::REPLAY_OBSERVATIONS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);

    let mut connection = provider.pool().acquire().await?;
    introspect_owned_postgres_connection(&mut connection).await
}
#[cfg(feature = "postgres")]
pub(super) async fn introspect_owned_postgres_connection(
    connection: &mut sqlx::PgConnection,
) -> crate::Result<OwnedSchemaModel> {
    introspect_owned_postgres_connection_with_internal(connection, false).await
}
/// Reads the owned catalog. Default text is deparsed under the session's
/// `standard_conforming_strings`, read in the same round trip as the schema
/// name, and normalized to a setting-independent spelling, so plans do not
/// depend on that setting. Introspection is a pure read: it sets nothing.
#[cfg(feature = "postgres")]
pub(super) async fn introspect_owned_postgres_connection_with_internal(
    connection: &mut sqlx::PgConnection,
    include_internal: bool,
) -> crate::Result<OwnedSchemaModel> {
    introspect_owned_postgres_connection_including(connection, include_internal, &[]).await
}

/// Reads the owned catalog of the session's current schema, and of explicitly
/// qualified tables in `declared_tables` wherever they live.
///
/// A table declared with a schema (`audit.logs`) is not in the current
/// schema, so a read of that schema alone never reports it and a planner
/// would create it again. A bare mixed-case name also differs from the physical
/// folded catalog name. Such bare names are remapped only within current_schema(),
/// never by adopting a table later in search_path. A qualified path resolves as
/// the ORM's own SQL does. Each physical relation keeps its first declared name.
/// Tables of other schemas that no qualified path names are never reported, so
/// a strict plan cannot drop them.
#[cfg(feature = "postgres")]
pub(super) async fn introspect_owned_postgres_connection_including(
    connection: &mut sqlx::PgConnection,
    include_internal: bool,
    declared_tables: &[&str],
) -> crate::Result<OwnedSchemaModel> {
    let session = sqlx::query(
        "SELECT pg_catalog.current_schema() AS schema_name,
                pg_catalog.current_setting('standard_conforming_strings') AS standard_strings",
    )
    .fetch_one(&mut *connection)
    .await?;
    let schema_name = session
        .try_get::<Option<String>, _>("schema_name")?
        .unwrap_or_else(|| "public".to_string());
    let standard_strings = session
        .try_get::<String, _>("standard_strings")?
        .eq_ignore_ascii_case("on");
    let extension_rows =
        sqlx::query("SELECT extname FROM pg_catalog.pg_extension ORDER BY extname")
            .fetch_all(&mut *connection)
            .await?;
    let extensions = extension_rows
        .into_iter()
        .map(|row| row.try_get::<String, _>("extname"))
        .collect::<Result<Vec<_>, _>>()?;

    let table_rows = sqlx::query(
        "SELECT table_name
         FROM information_schema.tables
         WHERE table_schema OPERATOR(pg_catalog.=) $1 AND table_type OPERATOR(pg_catalog.=) 'BASE TABLE'
         ORDER BY table_name",
    )
    .bind(&schema_name)
    .fetch_all(&mut *connection)
    .await?;

    // (reported name, schema, relation name) of each table to read.
    let mut relations = Vec::<(String, String, String)>::new();
    for row in table_rows {
        let table_name: String = row.try_get("table_name")?;
        // A catalog name is already physical: do not render a case-sensitive
        // catalog spelling as a bare name that would reach another table.
        // A name that bare SQL would fold, split at a dot or read as a
        // delimited identifier is reported delimited (#782).
        let reported = super::dialect::postgres_reported_relation_name(&table_name);
        relations.push((reported, schema_name.clone(), table_name));
    }
    let mut reported_relations = std::collections::BTreeSet::new();
    for declared in declared_tables {
        let parts = super::dialect::postgres_resolved_identifier_parts(declared);
        // Unchanged bare spellings are already covered by current_schema().
        // Never follow search_path to adopt another schema's bare table.
        if parts.as_slice() == [*declared] {
            if relations
                .iter()
                .any(|(_, schema, name)| schema == &schema_name && name == declared)
            {
                reported_relations.insert((schema_name.clone(), (*declared).to_owned()));
            }
            continue;
        }
        let resolved = sqlx::query(
            "SELECT n.nspname::pg_catalog.text AS schema_name, c.relname::pg_catalog.text AS table_name
             FROM pg_catalog.pg_class c
             JOIN pg_catalog.pg_namespace n ON n.oid OPERATOR(pg_catalog.=) c.relnamespace
             WHERE c.oid OPERATOR(pg_catalog.=) pg_catalog.to_regclass($1)::pg_catalog.oid
               AND c.relkind OPERATOR(pg_catalog.=) ANY (ARRAY['r', 'p']::pg_catalog.\"char\"[])
               AND ($2::pg_catalog.bool OR n.nspname OPERATOR(pg_catalog.=) pg_catalog.current_schema())",
        )
        .bind(DatabaseBackend::Postgres.render_identifier_path(declared).as_ref())
        .bind(parts.len() > 1)
        .fetch_optional(&mut *connection)
        .await?;
        let Some(resolved) = resolved else {
            continue;
        };
        let relation_schema: String = resolved.try_get("schema_name")?;
        let relation_name: String = resolved.try_get("table_name")?;
        if !reported_relations.insert((relation_schema.clone(), relation_name.clone())) {
            continue;
        }
        if let Some(existing) = relations
            .iter_mut()
            .find(|(_, schema, name)| *schema == relation_schema && *name == relation_name)
        {
            // A path that names a table of the current schema: report that
            // table under the declared path. A second path to one table
            // keeps the first name.
            existing.0 = (*declared).to_string();
        } else {
            relations.push(((*declared).to_string(), relation_schema, relation_name));
        }
    }
    let reported_names = relations
        .iter()
        .map(|(reported, schema, name)| ((schema.clone(), name.clone()), reported.clone()))
        .collect::<std::collections::BTreeMap<_, _>>();

    let mut tables = Vec::new();
    for (table_name, relation_schema, relation_name) in relations {
        if !include_internal && is_internal_graphql_orm_table(&relation_name) {
            continue;
        }
        let column_rows = sqlx::query(
            "SELECT a.attname AS column_name,
                    pg_catalog.format_type(a.atttypid, a.atttypmod) AS data_type,
                    NOT a.attnotnull AS nullable,
                    pg_catalog.pg_get_expr(ad.adbin, ad.adrelid) AS column_default
             FROM pg_catalog.pg_attribute a
             JOIN pg_catalog.pg_class c ON c.oid OPERATOR(pg_catalog.=) a.attrelid
             JOIN pg_catalog.pg_namespace n ON n.oid OPERATOR(pg_catalog.=) c.relnamespace
             LEFT JOIN pg_catalog.pg_attrdef ad
               ON ad.adrelid OPERATOR(pg_catalog.=) a.attrelid
              AND ad.adnum OPERATOR(pg_catalog.=) a.attnum
             WHERE n.nspname OPERATOR(pg_catalog.=) $2
               AND c.relname OPERATOR(pg_catalog.=) $1
               AND a.attnum OPERATOR(pg_catalog.>) 0
               AND NOT a.attisdropped
             ORDER BY a.attnum",
        )
        .bind(&relation_name)
        .bind(&relation_schema)
        .fetch_all(&mut *connection)
        .await?;

        let primary_key_rows = sqlx::query(
            "SELECT kcu.column_name
             FROM information_schema.table_constraints tc
             JOIN information_schema.key_column_usage kcu
               ON tc.constraint_name OPERATOR(pg_catalog.=) kcu.constraint_name
              AND tc.table_schema OPERATOR(pg_catalog.=) kcu.table_schema
             WHERE tc.table_schema OPERATOR(pg_catalog.=) $2
               AND tc.table_name OPERATOR(pg_catalog.=) $1
               AND tc.constraint_type OPERATOR(pg_catalog.=) 'PRIMARY KEY'
             ORDER BY kcu.ordinal_position",
        )
        .bind(&relation_name)
        .bind(&relation_schema)
        .fetch_all(&mut *connection)
        .await?;
        let column_name = |name: String| DatabaseBackend::Postgres.raw_name_in_declared_form(&name);
        let primary_key_columns = primary_key_rows
            .into_iter()
            .map(|row| row.try_get("column_name").map(column_name))
            .collect::<Result<Vec<_>, _>>()?;

        let unique_rows = sqlx::query(
            "SELECT con.conname AS constraint_name,
                    a.attname AS column_name,
                    keys.ordinality::pg_catalog.int8 AS key_ordinal
             FROM pg_catalog.pg_constraint con
             JOIN pg_catalog.pg_class c ON c.oid OPERATOR(pg_catalog.=) con.conrelid
             JOIN pg_catalog.pg_namespace n ON n.oid OPERATOR(pg_catalog.=) c.relnamespace
             CROSS JOIN LATERAL pg_catalog.unnest(con.conkey)
                 WITH ORDINALITY AS keys(attnum, ordinality)
             JOIN pg_catalog.pg_attribute a
               ON a.attrelid OPERATOR(pg_catalog.=) c.oid
              AND a.attnum OPERATOR(pg_catalog.=) keys.attnum
             WHERE n.nspname OPERATOR(pg_catalog.=) $2
               AND c.relname OPERATOR(pg_catalog.=) $1
               AND con.contype OPERATOR(pg_catalog.=) 'u'
             ORDER BY con.conname, keys.ordinality",
        )
        .bind(&relation_name)
        .bind(&relation_schema)
        .fetch_all(&mut *connection)
        .await?;
        let unique_members = unique_rows
            .into_iter()
            .map(|row| {
                Ok((
                    row.try_get::<String, _>("constraint_name")?,
                    column_name(row.try_get("column_name")?),
                    row.try_get::<i64, _>("key_ordinal")?,
                ))
            })
            .collect::<crate::Result<Vec<_>>>()?;
        let (unique_columns, composite_unique_indexes) =
            classify_postgres_unique_constraints(unique_members);

        let columns = column_rows
            .into_iter()
            .map(|row| {
                let name = column_name(row.try_get("column_name")?);
                let sql_type: String = row.try_get("data_type")?;
                let spatial = parse_postgres_geometry_type(&sql_type);
                Ok(ColumnModel {
                    is_primary_key: primary_key_columns.iter().any(|column| column == &name),
                    is_unique: unique_columns.contains(&name),
                    name,
                    sql_type,
                    spatial,
                    nullable: row.try_get::<bool, _>("nullable")?,
                    default: row
                        .try_get::<Option<String>, _>("column_default")?
                        .map(|default| {
                            super::default_equivalence::postgres_session_independent_literals(
                                &default,
                                standard_strings,
                            )
                        }),
                })
            })
            .collect::<crate::Result<Vec<_>>>()?;

        let primary_key = primary_key_columns
            .first()
            .cloned()
            .unwrap_or_else(|| "id".to_string());

        // PK, UNIQUE and EXCLUDE constraints own their backing index, so it is
        // not an ordinary index. An FK's `conindid` names the index it
        // *references*, which stays an ordinary index of this table.
        let index_rows = sqlx::query(&format!(
            "SELECT i.relname AS indexname,
                    ix.indisunique AS is_unique,
                    pg_catalog.pg_get_expr(ix.indpred, ix.indrelid) AS predicate,
                    {POSTGRES_INDEX_USES_ONLY_CATALOG_OBJECTS} AS catalog_only,
                    {POSTGRES_INDEX_HAS_UNMODELED_KEY_OPTIONS} AS unmodeled_key_options,
                    pg_catalog.pg_get_indexdef(ix.indexrelid) AS index_definition,
                    ix.indisprimary AS is_primary,
                    pg_catalog.bool_or(con.oid IS NOT NULL) AS constraint_owned,
                    am.amname AS method,
                    pg_catalog.array_remove(pg_catalog.array_agg(a.attname ORDER BY cols.ordinality)
                        FILTER (WHERE cols.ordinality OPERATOR(pg_catalog.<=) ix.indnkeyatts), NULL) AS columns,
                    COALESCE(pg_catalog.array_agg(a.attname ORDER BY cols.ordinality)
                        FILTER (WHERE cols.ordinality OPERATOR(pg_catalog.>) ix.indnkeyatts),
                        ARRAY[]::pg_catalog.name[]) AS included_columns,
                    pg_catalog.array_agg(COALESCE(((ix.indoption[cols.ordinality OPERATOR(pg_catalog.-) 1] OPERATOR(pg_catalog.&) 1) OPERATOR(pg_catalog.=) 1), false)
                              ORDER BY cols.ordinality)
                        FILTER (WHERE cols.ordinality OPERATOR(pg_catalog.<=) ix.indnkeyatts) AS descending
             FROM pg_catalog.pg_class t
             JOIN pg_catalog.pg_namespace n ON n.oid OPERATOR(pg_catalog.=) t.relnamespace
             JOIN pg_catalog.pg_index ix ON ix.indrelid OPERATOR(pg_catalog.=) t.oid
             JOIN pg_catalog.pg_class i ON i.oid OPERATOR(pg_catalog.=) ix.indexrelid
             JOIN pg_catalog.pg_am am ON am.oid OPERATOR(pg_catalog.=) i.relam
             LEFT JOIN pg_catalog.pg_constraint con
               ON con.conindid OPERATOR(pg_catalog.=) ix.indexrelid
              AND con.conrelid OPERATOR(pg_catalog.=) t.oid
              AND con.contype OPERATOR(pg_catalog.<>) 'f'
             LEFT JOIN LATERAL pg_catalog.unnest(ix.indkey) WITH ORDINALITY AS cols(attnum, ordinality)
               ON true
             LEFT JOIN pg_catalog.pg_attribute a
               ON a.attrelid OPERATOR(pg_catalog.=) t.oid
              AND a.attnum OPERATOR(pg_catalog.=) cols.attnum
             WHERE n.nspname OPERATOR(pg_catalog.=) $2
               AND t.relname OPERATOR(pg_catalog.=) $1
             GROUP BY i.relname, ix.indexrelid, ix.indisunique, ix.indisprimary, am.amname,
                      ix.indpred, ix.indrelid, ix.indnkeyatts
             ORDER BY i.relname"
        ))
        .bind(&relation_name)
        .bind(&relation_schema)
        .fetch_all(&mut *connection)
        .await?;
        // A predicate is accepted as a closed set only when the index binds
        // nothing outside `pg_catalog` (see
        // [`POSTGRES_INDEX_USES_ONLY_CATALOG_OBJECTS`]); only then is its
        // rendering parsed.
        let mut indexes = Vec::new();
        for row in index_rows {
            let index_name: String = row.try_get("indexname")?;
            let is_primary: bool = row.try_get("is_primary")?;
            let constraint_owned: bool = row.try_get("constraint_owned")?;
            if is_primary || constraint_owned {
                continue;
            }
            let unique: bool = row.try_get("is_unique")?;
            let method_name: String = row.try_get("method")?;
            let method = match method_name.to_ascii_lowercase().as_str() {
                "gist" => IndexMethod::Gist,
                _ => IndexMethod::Default,
            };
            let names: Vec<String> = row.try_get("columns")?;
            let column_names: Vec<String> = names.into_iter().map(column_name).collect();
            let descending: Vec<bool> = row.try_get("descending")?;
            if column_names.len() != descending.len() {
                return Err(sqlx::Error::Protocol(format!(
                    "PostgreSQL returned malformed index direction metadata for {index_name}"
                )));
            }
            let is_spatial = method == IndexMethod::Gist
                && column_names.iter().any(|column_name| {
                    columns
                        .iter()
                        .any(|column| column.name == *column_name && column.spatial.is_some())
                });
            let catalog_only: bool = row.try_get("catalog_only")?;
            let unmodeled_key_options: bool = row.try_get("unmodeled_key_options")?;
            let expression: Option<String> = row.try_get("predicate")?;
            let included: Vec<String> = row.try_get("included_columns")?;
            let predicate = if unmodeled_key_options
                || !matches!(method_name.as_str(), "btree" | "gist")
                || (!catalog_only && !is_spatial)
            {
                Some(IndexPredicateModel::opaque_definition(
                    row.try_get("index_definition")?,
                ))
            } else if !included.is_empty() {
                Some(IndexPredicateModel::covering(
                    included,
                    expression.is_some(),
                    expression,
                ))
            } else {
                expression.map(|expression| {
                    if catalog_only
                        && let Some(mut predicate) =
                            parse_closed_set_index_predicate(DatabaseBackend::Postgres, &expression)
                    {
                        predicate.column = column_name(predicate.column);
                        return predicate;
                    }
                    IndexPredicateModel::opaque(Some(expression))
                })
            };
            let column_directions = descending
                .into_iter()
                .map(|desc| {
                    if desc {
                        super::core::IndexDirection::Desc
                    } else {
                        super::core::IndexDirection::Asc
                    }
                })
                .collect();
            indexes.push(IndexModel {
                name: index_name,
                columns: column_names,
                column_directions,
                included_columns: Vec::new(),
                is_unique: unique,
                method,
                is_spatial,
                predicate,
            });
        }

        let foreign_key_rows = sqlx::query(
            "SELECT
                con.conname AS constraint_name,
                target.relname AS target_table,
                target_namespace.nspname AS target_schema,
                CASE WHEN con.confdeltype OPERATOR(pg_catalog.=) 'c'::pg_catalog.\"char\" THEN 'CASCADE'
                    WHEN con.confdeltype OPERATOR(pg_catalog.=) 'n'::pg_catalog.\"char\" THEN 'SET NULL'
                    ELSE 'RESTRICT'
                END AS delete_rule,
                pg_catalog.array_agg(source_attribute.attname ORDER BY source_key.ordinality) AS source_columns,
                pg_catalog.array_agg(target_attribute.attname ORDER BY source_key.ordinality) AS target_columns
             FROM pg_catalog.pg_constraint con
             JOIN pg_catalog.pg_class source ON source.oid OPERATOR(pg_catalog.=) con.conrelid
             JOIN pg_catalog.pg_namespace source_namespace ON source_namespace.oid OPERATOR(pg_catalog.=) source.relnamespace
             JOIN pg_catalog.pg_class target ON target.oid OPERATOR(pg_catalog.=) con.confrelid
             JOIN pg_catalog.pg_namespace target_namespace ON target_namespace.oid OPERATOR(pg_catalog.=) target.relnamespace
             JOIN LATERAL pg_catalog.unnest(con.conkey) WITH ORDINALITY
               AS source_key(attnum, ordinality) ON true
             JOIN LATERAL pg_catalog.unnest(con.confkey) WITH ORDINALITY
               AS target_key(attnum, ordinality)
               ON target_key.ordinality OPERATOR(pg_catalog.=) source_key.ordinality
             JOIN pg_catalog.pg_attribute source_attribute
               ON source_attribute.attrelid OPERATOR(pg_catalog.=) source.oid
              AND source_attribute.attnum OPERATOR(pg_catalog.=) source_key.attnum
             JOIN pg_catalog.pg_attribute target_attribute
               ON target_attribute.attrelid OPERATOR(pg_catalog.=) target.oid
              AND target_attribute.attnum OPERATOR(pg_catalog.=) target_key.attnum
             WHERE source_namespace.nspname OPERATOR(pg_catalog.=) $2
               AND source.relname OPERATOR(pg_catalog.=) $1
               AND con.contype OPERATOR(pg_catalog.=) 'f'
             GROUP BY con.oid, con.conname, target.relname, target_namespace.nspname, con.confdeltype
             ORDER BY con.conname",
        )
        .bind(&relation_name)
        .bind(&relation_schema)
        .fetch_all(&mut *connection)
        .await?;
        let foreign_keys = foreign_key_rows
            .into_iter()
            .map(|row| {
                let source_columns: Vec<String> = row.try_get("source_columns")?;
                let target_columns: Vec<String> = row.try_get("target_columns")?;
                if source_columns.is_empty() || source_columns.len() != target_columns.len() {
                    return Err(sqlx::Error::Protocol(
                        "PostgreSQL returned malformed compound foreign-key metadata".to_string(),
                    ));
                }
                Ok(ForeignKeyModel {
                    constraint_name: Some(row.try_get("constraint_name")?),
                    column_pairs: source_columns
                        .into_iter()
                        .zip(target_columns)
                        .map(|(source_column, target_column)| ForeignKeyColumnPairModel {
                            source_column: column_name(source_column),
                            target_column: column_name(target_column),
                        })
                        .collect(),
                    target_table: {
                        let target_table: String = row.try_get("target_table")?;
                        let target_schema: String = row.try_get("target_schema")?;
                        // The name the referenced table is reported under. A
                        // table of another schema that no declared path names
                        // is qualified, so it cannot be mistaken for a table
                        // of the current schema with the same name.
                        match reported_names.get(&(target_schema.clone(), target_table.clone())) {
                            Some(reported) => reported.clone(),
                            None if target_schema == schema_name => {
                                super::dialect::postgres_reported_relation_name(&target_table)
                            }
                            None => format!(
                                "{}.{}",
                                // The schema is always delimited, so no raw schema
                                // name can move the separator into a component.
                                DatabaseBackend::Postgres.delimit_raw_identifier(&target_schema),
                                super::dialect::postgres_reported_relation_name(&target_table)
                            ),
                        }
                    },
                    is_multiple: false,
                    on_delete: match row.try_get::<String, _>("delete_rule")?.as_str() {
                        "CASCADE" => super::core::DeletePolicy::Cascade,
                        "SET NULL" => super::core::DeletePolicy::SetNull,
                        _ => super::core::DeletePolicy::Restrict,
                    },
                })
            })
            .collect::<crate::Result<Vec<_>>>()?;
        let append_trigger_name = append_only_name(&table_name);
        let append_function_body: Option<String> = sqlx::query_scalar(
            "SELECT p.prosrc FROM pg_catalog.pg_trigger tr
                JOIN pg_catalog.pg_class c ON c.oid OPERATOR(pg_catalog.=) tr.tgrelid
                JOIN pg_catalog.pg_namespace n ON n.oid OPERATOR(pg_catalog.=) c.relnamespace
                JOIN pg_catalog.pg_proc p ON p.oid OPERATOR(pg_catalog.=) tr.tgfoid
                JOIN pg_catalog.pg_namespace pn ON pn.oid OPERATOR(pg_catalog.=) p.pronamespace
                JOIN pg_catalog.pg_language lang ON lang.oid OPERATOR(pg_catalog.=) p.prolang
                WHERE n.nspname OPERATOR(pg_catalog.=) $2 AND c.relname OPERATOR(pg_catalog.=) $1
                  AND tr.tgname OPERATOR(pg_catalog.=) $3 AND NOT tr.tgisinternal
                  AND tr.tgenabled OPERATOR(pg_catalog.=) 'O'
                  AND tr.tgtype OPERATOR(pg_catalog.=) 27::pg_catalog.int2
                  AND tr.tgqual IS NULL
                  AND tr.tgnargs OPERATOR(pg_catalog.=) 0
                  AND tr.tgconstraint OPERATOR(pg_catalog.=) 0::pg_catalog.oid
                  AND NOT tr.tgdeferrable
                  AND p.proname OPERATOR(pg_catalog.=) $3
                  AND pn.nspname OPERATOR(pg_catalog.=) $4
                  AND lang.lanname OPERATOR(pg_catalog.=) 'plpgsql'
                  AND p.prorettype OPERATOR(pg_catalog.=) 'pg_catalog.trigger'::pg_catalog.regtype
                  AND p.pronargs OPERATOR(pg_catalog.=) 0
                  AND p.prokind OPERATOR(pg_catalog.=) 'f'
                  AND p.prosecdef
                  AND p.proowner OPERATOR(pg_catalog.=) c.relowner
                  AND p.proconfig OPERATOR(pg_catalog.=) ARRAY['search_path=pg_catalog']::pg_catalog.text[]
                  AND p.provolatile OPERATOR(pg_catalog.=) 'v'
                  AND p.proparallel OPERATOR(pg_catalog.=) 'u'
                  AND NOT p.proleakproof
                  AND NOT p.proisstrict
                  AND NOT EXISTS (
                      SELECT 1
                      FROM pg_catalog.aclexplode(COALESCE(p.proacl, pg_catalog.acldefault('f', p.proowner))) acl
                      WHERE acl.privilege_type OPERATOR(pg_catalog.=) 'EXECUTE'
                        AND acl.grantee OPERATOR(pg_catalog.<>) p.proowner
                  )",
        )
        .bind(&relation_name)
        .bind(&relation_schema)
        .bind(&append_trigger_name)
        // Plans create the function without a schema, so it lives in the
        // session's schema even when the table does not.
        .bind(&schema_name)
        .fetch_optional(&mut *connection)
        .await?;
        let append_only = append_function_body.as_deref().is_some_and(|body| {
            postgres_append_only_function_body_matches(body)
                || postgres_retention_function_body_matches(body, &table_name)
        });
        let retention_purge = append_function_body
            .as_deref()
            .is_some_and(|body| postgres_retention_function_body_matches(body, &table_name));
        let check_rows = sqlx::query(
            "SELECT con.conname AS name, pg_catalog.pg_get_constraintdef(con.oid, false) AS definition,
                    pg_catalog.obj_description(con.oid, 'pg_constraint') AS comment
             FROM pg_catalog.pg_constraint con
             JOIN pg_catalog.pg_class c ON c.oid OPERATOR(pg_catalog.=) con.conrelid
             JOIN pg_catalog.pg_namespace n ON n.oid OPERATOR(pg_catalog.=) c.relnamespace
             WHERE n.nspname OPERATOR(pg_catalog.=) $2 AND c.relname OPERATOR(pg_catalog.=) $1
               AND con.contype OPERATOR(pg_catalog.=) 'c'
             ORDER BY con.conname",
        )
        .bind(&relation_name)
        .bind(&relation_schema)
        .fetch_all(&mut *connection)
        .await?;
        let check_constraints = check_rows
            .into_iter()
            .map(|row| {
                let definition: String = row.try_get("definition")?;
                let expression = row
                    .try_get::<Option<String>, _>("comment")?
                    .as_deref()
                    .and_then(decode_constraint_comment)
                    .unwrap_or_else(|| {
                        definition
                            .strip_prefix("CHECK (")
                            .and_then(|value| value.strip_suffix(')'))
                            .unwrap_or(&definition)
                            .trim()
                            .to_string()
                    });
                Ok(super::core::CheckConstraintModel {
                    name: row.try_get("name")?,
                    expression,
                })
            })
            .collect::<crate::Result<Vec<_>>>()?;

        tables.push(OwnedTableModel {
            entity_name: table_name.clone(),
            table_name,
            primary_key: primary_key.clone(),
            primary_keys: primary_key_columns.clone(),
            default_sort: primary_key,
            columns,
            indexes,
            composite_unique_indexes,
            foreign_keys,
            search_indexes: Vec::new(),
            append_only,
            retention_purge,
            check_constraints,
        });
    }

    let metadata_exists = sqlx::query(
        "SELECT EXISTS (
            SELECT 1
            FROM pg_catalog.pg_class c
            JOIN pg_catalog.pg_namespace n ON n.oid OPERATOR(pg_catalog.=) c.relnamespace
            WHERE n.nspname OPERATOR(pg_catalog.=) $1
              AND c.relname OPERATOR(pg_catalog.=) $2
        ) AS exists",
    )
    .bind(&schema_name)
    .bind(super::search_metadata_table_name())
    .fetch_one(&mut *connection)
    .await?
    .try_get::<bool, _>("exists")?;
    if metadata_exists {
        // The table the existence check found, not whatever the path
        // resolves the bare name to first.
        let rows = sqlx::query(&format!(
            "SELECT config_json::pg_catalog.text AS config_json FROM {}.{} ORDER BY entity_name",
            DatabaseBackend::Postgres.delimit_raw_identifier(&schema_name),
            DatabaseBackend::Postgres.quote_identifier(super::search_metadata_table_name()),
        ))
        .fetch_all(&mut *connection)
        .await?;
        let search_indexes = rows
            .into_iter()
            .filter_map(|row| {
                row.try_get::<String, _>("config_json")
                    .ok()
                    .and_then(|config| parse_search_index_config(&config))
            })
            .collect::<Vec<_>>();
        attach_search_indexes(&mut tables, search_indexes);
    }

    Ok(OwnedSchemaModel {
        extensions,
        tables,
        limits: Default::default(),
    })
}

#[cfg(feature = "postgres")]
impl IntrospectionBackend for super::PostgresBackend {
    async fn introspect_schema(pool: &Self::Pool) -> crate::Result<SchemaModel> {
        introspect_postgres_schema(pool).await
    }

    async fn introspect_schema_including(
        pool: &Self::Pool,
        declared_tables: &[&str],
    ) -> crate::Result<SchemaModel> {
        let mut connection = pool.acquire().await?;
        introspect_owned_postgres_connection_including(&mut connection, false, declared_tables)
            .await
            .map(OwnedSchemaModel::into_legacy)
    }
}

#[cfg(feature = "postgres")]
impl RlsIntrospectionBackend for super::PostgresBackend {
    async fn probe_row_security(
        pool: &Self::Pool,
        paths: &[String],
    ) -> crate::Result<Vec<Option<bool>>> {
        let rows = sqlx::query_scalar::<_, Option<bool>>(
            "SELECT CASE WHEN c.relkind OPERATOR(pg_catalog.=) ANY (ARRAY['r'::pg_catalog.\"char\", 'p'::pg_catalog.\"char\"]) THEN pg_catalog.row_security_active(c.oid) ELSE NULL END
             FROM pg_catalog.unnest($1::pg_catalog.text[]) WITH ORDINALITY AS input(path, position)
             LEFT JOIN pg_catalog.pg_class c ON c.oid OPERATOR(pg_catalog.=) pg_catalog.to_regclass(input.path)
             ORDER BY input.position USING OPERATOR(pg_catalog.<)",
        ).bind(paths).fetch_all(pool).await?;
        Ok(rows)
    }

    async fn introspect_rls(pool: &Self::Pool) -> crate::Result<Vec<LiveRlsTable>> {
        // Read-only; the transaction only scopes the pinned search_path.
        // The pool hands this call a connection of its own, so no caller
        // transaction can exist on it: this is a top-level transaction, and the
        // pinned search_path ends with its rollback, including when the future
        // is dropped and the pool discards or resets the connection.
        let mut tx = pool.begin().await?;
        let result = postgres_rls_tables(&mut tx).await;
        let rollback = tx.rollback().await;
        let tables = result?;
        rollback?;
        Ok(tables)
    }

    async fn introspect_rls_target(
        pool: &Self::Pool,
        probes: &[RlsTableProbe],
    ) -> crate::Result<LiveRlsTarget> {
        // Rendering creates temporary views; nothing of it may persist.
        // The pool hands this call a connection of its own, so no caller
        // transaction can exist on it: this is a top-level transaction, and the
        // pinned search_path ends with its rollback, including when the future
        // is dropped and the pool discards or resets the connection.
        let mut tx = pool.begin().await?;
        let result = postgres_rls_target(&mut tx, probes).await;
        let rollback = tx.rollback().await;
        let target = result?;
        rollback?;
        Ok(target)
    }

    async fn introspect_rls_enforcement(
        pool: &Self::Pool,
    ) -> crate::Result<Option<LiveRlsEnforcement>> {
        // Read-only; the transaction only scopes the pinned search_path.
        // The pool hands this call a connection of its own, so no caller
        // transaction can exist on it: this is a top-level transaction, and the
        // pinned search_path ends with its rollback, including when the future
        // is dropped and the pool discards or resets the connection.
        let mut tx = pool.begin().await?;
        let result = postgres_rls_enforcement(&mut tx).await;
        let rollback = tx.rollback().await;
        let live = result?;
        rollback?;
        Ok(Some(live))
    }
}

/// Pin `search_path` to the catalog for the rest of the transaction.
///
/// Every catalog read after this resolves relations, functions, operators and
/// types in `pg_catalog`, whatever the session's `search_path` puts first.
/// Use it only in a transaction the caller of this module opened on a
/// connection of its own.
#[cfg(feature = "postgres")]
pub(super) async fn pin_catalog_search_path(conn: &mut sqlx::PgConnection) -> crate::Result<()> {
    sqlx::query("SELECT pg_catalog.set_config('search_path', 'pg_catalog, pg_temp', true)")
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// SQL condition, over `pg_catalog.pg_index ix`, that holds when the index
/// uses only catalog-defined operator classes and records no dependency on an
/// operator, function, type or collation outside `pg_catalog`.
///
/// It checks two things, naming every object and operator with its schema:
///
/// - every operator class in `ix.indclass` is the default class for its type
///   and access method, and both the class and its operator family belong to
///   `pg_catalog` (the runtime migration check also refuses non-default
///   classes, so introspection and that check agree);
/// - every `pg_catalog.pg_depend` row of the index whose referenced object is
///   an operator, function, type or collation names an object in the
///   `pg_catalog` namespace.
///
/// PostgreSQL does not record dependencies on its own pinned built-in
/// objects, so most catalog-only indexes have no such rows at all; the
/// condition checks namespace membership of whatever rows exist. A partial
/// index is accepted as a closed-set predicate only when this holds and its
/// rendering is the closed-set form.
#[cfg(feature = "postgres")]
pub(super) const POSTGRES_INDEX_USES_ONLY_CATALOG_OBJECTS: &str = "(NOT EXISTS (
    SELECT 1 FROM pg_catalog.unnest(ix.indclass::pg_catalog.oid[]) AS cls(oid)
    LEFT JOIN pg_catalog.pg_opclass opc ON opc.oid OPERATOR(pg_catalog.=) cls.oid
    LEFT JOIN pg_catalog.pg_opfamily opf ON opf.oid OPERATOR(pg_catalog.=) opc.opcfamily
    WHERE opc.oid IS NULL OR opf.oid IS NULL OR NOT opc.opcdefault
       OR opc.opcnamespace OPERATOR(pg_catalog.<>) 'pg_catalog'::pg_catalog.regnamespace::pg_catalog.oid
       OR opf.opfnamespace OPERATOR(pg_catalog.<>) 'pg_catalog'::pg_catalog.regnamespace::pg_catalog.oid
) AND NOT EXISTS (
    SELECT 1 FROM pg_catalog.pg_depend d
    LEFT JOIN pg_catalog.pg_operator o
      ON d.refclassid OPERATOR(pg_catalog.=) 'pg_catalog.pg_operator'::pg_catalog.regclass::pg_catalog.oid
     AND o.oid OPERATOR(pg_catalog.=) d.refobjid
    LEFT JOIN pg_catalog.pg_proc f
      ON d.refclassid OPERATOR(pg_catalog.=) 'pg_catalog.pg_proc'::pg_catalog.regclass::pg_catalog.oid
     AND f.oid OPERATOR(pg_catalog.=) d.refobjid
    LEFT JOIN pg_catalog.pg_type ty
      ON d.refclassid OPERATOR(pg_catalog.=) 'pg_catalog.pg_type'::pg_catalog.regclass::pg_catalog.oid
     AND ty.oid OPERATOR(pg_catalog.=) d.refobjid
    LEFT JOIN pg_catalog.pg_collation co
      ON d.refclassid OPERATOR(pg_catalog.=) 'pg_catalog.pg_collation'::pg_catalog.regclass::pg_catalog.oid
     AND co.oid OPERATOR(pg_catalog.=) d.refobjid
    WHERE d.classid OPERATOR(pg_catalog.=) 'pg_catalog.pg_class'::pg_catalog.regclass::pg_catalog.oid
      AND d.objid OPERATOR(pg_catalog.=) ix.indexrelid
      AND d.refclassid OPERATOR(pg_catalog.=) ANY (ARRAY[
          'pg_catalog.pg_operator'::pg_catalog.regclass, 'pg_catalog.pg_proc'::pg_catalog.regclass,
          'pg_catalog.pg_type'::pg_catalog.regclass, 'pg_catalog.pg_collation'::pg_catalog.regclass
      ]::pg_catalog.oid[])
      AND COALESCE(o.oprnamespace, f.pronamespace, ty.typnamespace, co.collnamespace, 0::pg_catalog.oid)
          OPERATOR(pg_catalog.<>) 'pg_catalog'::pg_catalog.regnamespace::pg_catalog.oid
))";

// Shared with the owned-plan catalog guard. Default ordering is ASC NULLS
// LAST or DESC NULLS FIRST, and the ordinary model has no collation override.
#[cfg(feature = "postgres")]
pub(super) const POSTGRES_INDEX_HAS_UNMODELED_KEY_OPTIONS: &str = "(EXISTS (
    SELECT 1 FROM pg_catalog.unnest(ix.indclass::pg_catalog.oid[]) cls
    JOIN pg_catalog.pg_opclass opc ON opc.oid OPERATOR(pg_catalog.=) cls
    WHERE NOT opc.opcdefault
) OR EXISTS (
    SELECT 1 FROM pg_catalog.unnest(ix.indcollation::pg_catalog.oid[]) coll
    WHERE coll OPERATOR(pg_catalog.<>) ALL (ARRAY[0, 100]::pg_catalog.oid[])
) OR EXISTS (
    SELECT 1 FROM pg_catalog.unnest(ix.indoption::pg_catalog.int2[]) opt
    WHERE ((opt OPERATOR(pg_catalog.&) 1::pg_catalog.int2) OPERATOR(pg_catalog.=) 1::pg_catalog.int2)
          OPERATOR(pg_catalog.<>)
          ((opt OPERATOR(pg_catalog.&) 2::pg_catalog.int2) OPERATOR(pg_catalog.=) 2::pg_catalog.int2)
))";

/// The relation `path` resolves to under the session's `search_path`, as the
/// ORM's own SQL resolves it.
///
/// The query names only schema-qualified functions and types and uses no
/// operator, so the session's `search_path` affects nothing but the
/// resolution of `path` itself.
#[cfg(feature = "postgres")]
async fn resolve_postgres_relation(
    conn: &mut sqlx::PgConnection,
    path: &str,
) -> crate::Result<Option<sqlx::postgres::types::Oid>> {
    sqlx::query_scalar("SELECT pg_catalog.to_regclass($1)::pg_catalog.oid")
        .bind(path)
        .fetch_one(&mut *conn)
        .await
}

/// Schema and name of the relation `oid`, when it exists. Call with the
/// catalog search path pinned.
#[cfg(feature = "postgres")]
async fn postgres_relation_name(
    conn: &mut sqlx::PgConnection,
    oid: Option<sqlx::postgres::types::Oid>,
) -> crate::Result<Option<(String, String)>> {
    let Some(oid) = oid else {
        return Ok(None);
    };
    sqlx::query(
        "SELECT n.nspname::pg_catalog.text AS schema_name, c.relname::pg_catalog.text AS table_name
         FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         WHERE c.oid = $1",
    )
    .bind(oid)
    .fetch_optional(&mut *conn)
    .await?
    .map(|row| -> crate::Result<(String, String)> {
        Ok((row.try_get("schema_name")?, row.try_get("table_name")?))
    })
    .transpose()
}

/// Every ordinary and partitioned table with its RLS flags and policies,
/// read with the catalog search path pinned.
#[cfg(feature = "postgres")]
async fn postgres_rls_tables(conn: &mut sqlx::PgConnection) -> crate::Result<Vec<LiveRlsTable>> {
    pin_catalog_search_path(conn).await?;
    let table_rows = sqlx::query(
        "SELECT n.nspname AS schema_name,
                c.relname AS table_name,
                c.relrowsecurity AS enabled,
                c.relforcerowsecurity AS forced
         FROM pg_catalog.pg_class c
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         WHERE c.relkind IN ('r', 'p')
           AND n.nspname NOT IN ('pg_catalog', 'information_schema')
         ORDER BY n.nspname, c.relname",
    )
    .fetch_all(&mut *conn)
    .await?;

    let policy_rows = sqlx::query(
        "SELECT schemaname,
                tablename,
                policyname,
                cmd,
                qual,
                with_check
         FROM pg_catalog.pg_policies
         ORDER BY schemaname, tablename, policyname",
    )
    .fetch_all(&mut *conn)
    .await?;

    let mut policies_by_table: std::collections::BTreeMap<String, Vec<LiveRlsPolicy>> =
        std::collections::BTreeMap::new();
    for row in policy_rows {
        let schema_name: String = row.try_get("schemaname")?;
        let table_name: String = row.try_get("tablename")?;
        let key = if schema_name == "public" {
            table_name.clone()
        } else {
            format!("{schema_name}_{table_name}")
        };
        let cmd: String = row.try_get("cmd")?;
        let operation = match cmd.as_str() {
            "SELECT" => RlsOperation::Select,
            "INSERT" => RlsOperation::Insert,
            "UPDATE" => RlsOperation::Update,
            "DELETE" => RlsOperation::Delete,
            _ => continue,
        };
        policies_by_table
            .entry(key)
            .or_default()
            .push(LiveRlsPolicy {
                policy_name: row.try_get("policyname")?,
                operation,
                using_expression: row.try_get("qual")?,
                check_expression: row.try_get("with_check")?,
            });
    }

    table_rows
        .into_iter()
        .map(|row| {
            let schema_name: String = row.try_get("schema_name")?;
            let table_name: String = row.try_get("table_name")?;
            let key = if schema_name == "public" {
                table_name.clone()
            } else {
                format!("{schema_name}_{table_name}")
            };
            Ok(LiveRlsTable {
                table_name: key.clone(),
                enabled: row.try_get("enabled")?,
                forced: row.try_get("forced")?,
                policies: policies_by_table.remove(&key).unwrap_or_default(),
            })
        })
        .collect()
}

/// Read whether RLS is enforced for the current role, and the state of the
/// ORM's search-document and change-journal objects.
///
/// The change journal and the registry's declared tables are first resolved
/// under the session's `search_path`, as the ORM's own SQL resolves them.
/// Everything else is read by OID with the catalog search path pinned.
#[cfg(feature = "postgres")]
async fn postgres_rls_enforcement(
    conn: &mut sqlx::PgConnection,
) -> crate::Result<LiveRlsEnforcement> {
    use sqlx::postgres::types::Oid;

    // The journal is resolved as the ORM resolves it, through the
    // connection's search_path.
    let journal_regclass = format!("\"{}\"", super::rls::CHANGE_LOG_TABLE);
    let journal = resolve_postgres_relation(conn, &journal_regclass).await?;
    let registry_present = sqlx::query_scalar::<_, bool>(
        "SELECT pg_catalog.to_regclass('graphql_orm.change_journal_tables') IS NOT NULL",
    )
    .fetch_one(&mut *conn)
    .await?;
    let mut registry = Vec::new();
    if registry_present {
        let rows = sqlx::query(
            "SELECT r.journal_schema, r.declared_table, r.entity_name, r.key_column,
                    r.relid::pg_catalog.oid AS relid
             FROM graphql_orm.change_journal_tables r",
        )
        .fetch_all(&mut *conn)
        .await?;
        for row in rows {
            let declared_table: String = row.try_get("declared_table")?;
            // Resolve the declared path exactly as the ORM's writes do.
            let orm_oid = resolve_postgres_relation(
                conn,
                &super::rls::change_journal_orm_path(&declared_table),
            )
            .await?;
            registry.push((
                row.try_get::<String, _>("journal_schema")?,
                declared_table,
                row.try_get::<String, _>("entity_name")?,
                row.try_get::<String, _>("key_column")?,
                row.try_get::<Oid, _>("relid")?,
                orm_oid,
            ));
        }
        registry.sort_by(|left, right| (&left.0, &left.1).cmp(&(&right.0, &right.1)));
    }

    pin_catalog_search_path(conn).await?;
    let role = sqlx::query(
        "SELECT CURRENT_USER::pg_catalog.text AS role, r.rolsuper, r.rolbypassrls
         FROM pg_catalog.pg_roles r WHERE r.rolname = CURRENT_USER",
    )
    .fetch_one(&mut *conn)
    .await?;
    let mut live = LiveRlsEnforcement {
        role: role.try_get("role")?,
        superuser: role.try_get("rolsuper")?,
        bypass_rls: role.try_get("rolbypassrls")?,
        change_journal_registry_present: registry_present,
        ..Default::default()
    };
    let triggers = sqlx::query(
        "SELECT n.nspname::pg_catalog.text AS schema_name, c.relname::pg_catalog.text AS table_name,
                t.tgenabled::pg_catalog.text AS enabled, t.tgtype::pg_catalog.int4 AS trigger_type,
                (pn.nspname = 'graphql_orm' AND p.proname = $2 AND p.pronargs = 0)
                    AS calls_orm_function,
                t.tgnargs::pg_catalog.int4 AS argument_count, t.tgargs AS arguments
         FROM pg_catalog.pg_trigger t
         JOIN pg_catalog.pg_class c ON c.oid = t.tgrelid
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         JOIN pg_catalog.pg_proc p ON p.oid = t.tgfoid
         JOIN pg_catalog.pg_namespace pn ON pn.oid = p.pronamespace
         WHERE NOT t.tgisinternal AND t.tgname = $1",
    )
    .bind(super::rls::SEARCH_DELETE_TRIGGER)
    .bind(super::rls::SEARCH_DELETE_FUNCTION)
    .fetch_all(&mut *conn)
    .await?;
    for row in triggers {
        let argument_count: i32 = row.try_get("argument_count")?;
        let raw: Vec<u8> = row.try_get("arguments")?;
        let arguments = trigger_arguments(&raw, argument_count);
        let target_exists = match arguments.as_slice() {
            [schema, table, ..] => {
                sqlx::query_scalar::<_, bool>(
                    "SELECT pg_catalog.to_regclass(pg_catalog.format('%I.%I', $1::pg_catalog.text, $2::pg_catalog.text)) IS NOT NULL",
                )
                .bind(schema)
                .bind(table)
                .fetch_one(&mut *conn)
                .await?
            }
            _ => false,
        };
        live.search_delete_triggers.insert(
            super::rls::change_journal_table_key(
                &row.try_get::<String, _>("schema_name")?,
                &row.try_get::<String, _>("table_name")?,
            ),
            super::rls::LiveSearchDeleteTrigger {
                enabled: row.try_get("enabled")?,
                trigger_type: row.try_get("trigger_type")?,
                calls_orm_function: row.try_get("calls_orm_function")?,
                arguments,
                target_exists,
            },
        );
    }
    let function = sqlx::query(
        "SELECT p.prosrc AS body, p.prosecdef AS security_definer,
                COALESCE(p.proconfig, ARRAY[]::pg_catalog.text[]) AS config
         FROM pg_catalog.pg_proc p
         JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
         WHERE n.nspname = 'graphql_orm' AND p.proname = $1 AND p.pronargs = 0",
    )
    .bind(super::rls::SEARCH_DELETE_FUNCTION)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(row) = function {
        live.search_delete_function = Some(super::rls::LiveSearchDeleteFunction {
            body: row.try_get("body")?,
            config: row.try_get("config")?,
            security_definer: row.try_get("security_definer")?,
        });
    }
    let journal_triggers = sqlx::query(
        "SELECT n.nspname::pg_catalog.text AS schema_name, c.relname::pg_catalog.text AS table_name,
                t.tgenabled::pg_catalog.text AS enabled, t.tgtype::pg_catalog.int4 AS trigger_type,
                t.tgqual IS NOT NULL AS conditional,
                (pn.nspname = 'graphql_orm' AND p.proname = $2 AND p.pronargs = 0)
                    AS calls_orm_function,
                p.proowner = c.relowner AS function_owns_table,
                p.proowner::pg_catalog.oid::pg_catalog.int8 AS function_owner,
                t.tgnargs::pg_catalog.int4 AS argument_count, t.tgargs AS arguments
         FROM pg_catalog.pg_trigger t
         JOIN pg_catalog.pg_class c ON c.oid = t.tgrelid
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         JOIN pg_catalog.pg_proc p ON p.oid = t.tgfoid
         JOIN pg_catalog.pg_namespace pn ON pn.oid = p.pronamespace
         WHERE NOT t.tgisinternal AND t.tgname = $1",
    )
    .bind(super::rls::CHANGE_JOURNAL_TRIGGER)
    .bind(super::rls::CHANGE_JOURNAL_FUNCTION)
    .fetch_all(&mut *conn)
    .await?;
    for row in journal_triggers {
        let argument_count: i32 = row.try_get("argument_count")?;
        let raw: Vec<u8> = row.try_get("arguments")?;
        let arguments = trigger_arguments(&raw, argument_count);
        let function_owner: i64 = row.try_get("function_owner")?;
        let journal_owned_by_function_owner = match arguments.first() {
            Some(schema) => {
                sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_class j
                     WHERE j.oid = pg_catalog.to_regclass(pg_catalog.format('%I.%I', $1::pg_catalog.text, $2::pg_catalog.text))
                       AND j.relowner::pg_catalog.oid::pg_catalog.int8 = $3)",
                )
                .bind(schema)
                .bind(super::rls::CHANGE_LOG_TABLE)
                .bind(function_owner)
                .fetch_one(&mut *conn)
                .await?
            }
            None => false,
        };
        let relation_schema: String = row.try_get("schema_name")?;
        let relation_name: String = row.try_get("table_name")?;
        live.change_journal_triggers.insert(
            super::rls::change_journal_table_key(&relation_schema, &relation_name),
            super::rls::LiveChangeJournalTrigger {
                relation_schema,
                relation_name,
                enabled: row.try_get("enabled")?,
                trigger_type: row.try_get("trigger_type")?,
                conditional: row.try_get("conditional")?,
                calls_orm_function: row.try_get("calls_orm_function")?,
                function_owns_table: row.try_get("function_owns_table")?,
                arguments,
                journal_owned_by_function_owner,
            },
        );
    }
    let recorder_triggers = sqlx::query(
        "SELECT n.nspname::pg_catalog.text AS schema_name, c.relname::pg_catalog.text AS table_name,
                t.tgname::pg_catalog.text AS trigger_name
         FROM pg_catalog.pg_trigger t
         JOIN pg_catalog.pg_class c ON c.oid = t.tgrelid
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         WHERE t.tgfoid = pg_catalog.to_regprocedure(pg_catalog.format('graphql_orm.%I()', $1::pg_catalog.text))
         ORDER BY 1, 2, 3",
    )
    .bind(super::rls::CHANGE_JOURNAL_FUNCTION)
    .fetch_all(&mut *conn)
    .await?;
    for row in recorder_triggers {
        live.change_journal_recorder_triggers.push((
            super::rls::change_journal_table_key(
                &row.try_get::<String, _>("schema_name")?,
                &row.try_get::<String, _>("table_name")?,
            ),
            row.try_get("trigger_name")?,
        ));
    }
    if let Some(journal) = journal {
        let state = sqlx::query(
            "SELECT n.nspname::pg_catalog.text AS schema_name, c.relrowsecurity AS enabled,
                    pg_catalog.row_security_active(c.oid) AS active,
                    ARRAY(SELECT p.polname::pg_catalog.text FROM pg_catalog.pg_policy p
                          WHERE p.polrelid = c.oid ORDER BY 1) AS policies,
                    pg_catalog.pg_has_role(CURRENT_USER, c.relowner, 'MEMBER') AS owned
             FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
             WHERE c.oid = $1",
        )
        .bind(journal)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(state) = state {
            let schema: String = state.try_get("schema_name")?;
            live.change_journal_schema = Some(schema.clone());
            live.change_journal_owned_by_current_role = state.try_get("owned")?;
            live.change_journal_table = Some(super::rls::LiveChangeJournalTable {
                schema,
                enabled: state.try_get("enabled")?,
                row_security_active: state.try_get("active")?,
                policies: state.try_get("policies")?,
            });
        }
        live.change_journal_table_triggers = sqlx::query_scalar(
            "SELECT name FROM (
                SELECT t.tgname::pg_catalog.text AS name FROM pg_catalog.pg_trigger t
                WHERE t.tgrelid = $1 AND NOT t.tgisinternal
                UNION
                SELECT r.rulename::pg_catalog.text FROM pg_catalog.pg_rewrite r WHERE r.ev_class = $1
             ) objects ORDER BY name",
        )
        .bind(journal)
        .fetch_all(&mut *conn)
        .await?;
        live.change_journal_writers = sqlx::query_scalar(
            "SELECT DISTINCT CASE WHEN a.grantee = 0 THEN 'PUBLIC' ELSE pg_catalog.pg_get_userbyid(a.grantee)::pg_catalog.text END
             FROM pg_catalog.pg_class c
             CROSS JOIN LATERAL (
                 SELECT c.relacl AS acl
                 UNION ALL
                 SELECT att.attacl FROM pg_catalog.pg_attribute att
                 WHERE att.attrelid = c.oid AND att.attnum > 0 AND NOT att.attisdropped
             ) acls
             CROSS JOIN LATERAL pg_catalog.aclexplode(acls.acl) a
             WHERE c.oid = $1 AND a.grantee <> c.relowner AND a.privilege_type <> 'SELECT'
             ORDER BY 1",
        )
        .bind(journal)
        .fetch_all(&mut *conn)
        .await?;
    }
    if registry_present {
        live.change_journal_registry_owned_by_recorder_owner = sqlx::query_scalar(
            "SELECT COALESCE((SELECT g.relowner = p.proowner FROM pg_catalog.pg_class g, pg_catalog.pg_proc p
                              WHERE g.oid = pg_catalog.to_regclass('graphql_orm.change_journal_tables')
                                AND p.oid = pg_catalog.to_regprocedure(pg_catalog.format('graphql_orm.%I()', $1::pg_catalog.text))), false)",
        )
        .bind(super::rls::CHANGE_JOURNAL_FUNCTION)
        .fetch_one(&mut *conn)
        .await?;
        live.change_journal_registry_writers = sqlx::query_scalar(
            "SELECT DISTINCT CASE WHEN a.grantee = 0 THEN 'PUBLIC' ELSE pg_catalog.pg_get_userbyid(a.grantee)::pg_catalog.text END
             FROM pg_catalog.pg_class c
             CROSS JOIN LATERAL (
                 SELECT c.relacl AS acl
                 UNION ALL
                 SELECT att.attacl FROM pg_catalog.pg_attribute att
                 WHERE att.attrelid = c.oid AND att.attnum > 0 AND NOT att.attisdropped
             ) acls
             CROSS JOIN LATERAL pg_catalog.aclexplode(acls.acl) a
             WHERE c.oid = pg_catalog.to_regclass('graphql_orm.change_journal_tables')
               AND a.grantee <> c.relowner AND a.privilege_type <> 'SELECT'
             ORDER BY 1",
        )
        .fetch_all(&mut *conn)
        .await?;
        for (journal_schema, declared_table, entity_name, key_column, relid, orm_oid) in registry {
            let relation = postgres_relation_name(conn, Some(relid)).await?;
            let orm_relation = postgres_relation_name(conn, orm_oid).await?;
            live.change_journal_registry
                .push(super::rls::LiveChangeJournalBinding {
                    journal_schema,
                    declared_table,
                    entity_name,
                    key_column,
                    relation,
                    orm_relation,
                });
        }
    }
    live.change_journal_recorder_executors = sqlx::query_scalar(
        "SELECT DISTINCT CASE WHEN a.grantee = 0 THEN 'PUBLIC' ELSE pg_catalog.pg_get_userbyid(a.grantee)::pg_catalog.text END
         FROM pg_catalog.pg_proc p CROSS JOIN LATERAL pg_catalog.aclexplode(COALESCE(p.proacl, pg_catalog.acldefault('f', p.proowner))) a
         WHERE p.oid = pg_catalog.to_regprocedure(pg_catalog.format('graphql_orm.%I()', $1::pg_catalog.text))
           AND a.grantee <> p.proowner AND a.privilege_type = 'EXECUTE'
         ORDER BY 1",
    )
    .bind(super::rls::CHANGE_JOURNAL_FUNCTION)
    .fetch_all(&mut *conn)
    .await?;
    let journal_function = sqlx::query(
        "SELECT p.prosrc AS body, p.prosecdef AS security_definer,
                COALESCE(p.proconfig, ARRAY[]::pg_catalog.text[]) AS config
         FROM pg_catalog.pg_proc p
         JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
         WHERE n.nspname = 'graphql_orm' AND p.proname = $1 AND p.pronargs = 0",
    )
    .bind(super::rls::CHANGE_JOURNAL_FUNCTION)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(row) = journal_function {
        live.change_journal_function = Some(super::rls::LiveChangeJournalFunction {
            body: row.try_get("body")?,
            config: row.try_get("config")?,
            security_definer: row.try_get("security_definer")?,
        });
    }
    for row in sqlx::query(super::rls::change_journal_cascade_catalog_query())
        .fetch_all(&mut *conn)
        .await?
    {
        live.change_journal_cascade_gaps.push((
            row.try_get("conname")?,
            row.try_get("child")?,
            row.try_get("parent")?,
        ));
    }
    live.change_journal_truncate_function = sqlx::query_scalar(
        "SELECT p.prosrc::pg_catalog.text FROM pg_catalog.pg_proc p
         JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
         WHERE n.nspname = 'graphql_orm' AND p.proname = $1 AND p.pronargs = 0",
    )
    .bind(super::rls::CHANGE_JOURNAL_TRUNCATE_FUNCTION)
    .fetch_optional(&mut *conn)
    .await?;
    let truncate_guards = sqlx::query(
        "SELECT n.nspname::pg_catalog.text AS schema_name, c.relname::pg_catalog.text AS table_name
         FROM pg_catalog.pg_trigger t
         JOIN pg_catalog.pg_class c ON c.oid = t.tgrelid
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         WHERE NOT t.tgisinternal AND t.tgname = $1 AND t.tgenabled = 'O'
           AND t.tgtype::pg_catalog.int4 = $2 AND t.tgqual IS NULL
           AND t.tgfoid = pg_catalog.to_regprocedure(pg_catalog.format('graphql_orm.%I()', $3::pg_catalog.text))",
    )
    .bind(super::rls::CHANGE_JOURNAL_TRUNCATE_TRIGGER)
    .bind(super::rls::CHANGE_JOURNAL_TRUNCATE_TRIGGER_TYPE)
    .bind(super::rls::CHANGE_JOURNAL_TRUNCATE_FUNCTION)
    .fetch_all(&mut *conn)
    .await?;
    for row in truncate_guards {
        live.change_journal_truncate_guards
            .insert(super::rls::change_journal_table_key(
                &row.try_get::<String, _>("schema_name")?,
                &row.try_get::<String, _>("table_name")?,
            ));
    }
    Ok(live)
}

/// Trigger arguments from `pg_trigger.tgargs`, which stores each one
/// NUL-terminated.
#[cfg(feature = "postgres")]
fn trigger_arguments(raw: &[u8], argument_count: i32) -> Vec<String> {
    raw.split(|byte| *byte == 0)
        .take(usize::try_from(argument_count).unwrap_or(0))
        .map(|argument| String::from_utf8_lossy(argument).into_owned())
        .collect()
}

/// Read the live RLS state of `probes` and the RLS helper functions.
#[cfg(feature = "postgres")]
async fn postgres_rls_target(
    conn: &mut sqlx::PgConnection,
    probes: &[RlsTableProbe],
) -> crate::Result<LiveRlsTarget> {
    use super::rls::{
        LiveRlsCommand, LiveRlsHelperFunction, LiveRlsPolicyState, LiveRlsTableState,
    };

    // Resolve each declared path as the ORM's own SQL resolves it, under the
    // session's `search_path`: that is the table the runtime reads and writes.
    // Nothing else is read before the path is pinned.
    let mut tables = Vec::with_capacity(probes.len());
    let mut bases = Vec::with_capacity(probes.len());
    for probe in probes {
        tables.push(resolve_postgres_relation(conn, &probe.table_sql).await?);
        let mut resolved = Vec::new();
        for expression in &probe.expressions {
            resolved.push(match &expression.search_document {
                Some(search) => resolve_postgres_relation(conn, &search.base_table_sql).await?,
                None => None,
            });
        }
        bases.push(resolved);
    }
    // Everything after this reads and renders with only the catalog on the
    // path, so every other object renders schema-qualified and neither the
    // session's `search_path` nor a lookalike in a writable schema can make a
    // live expression and a declared predicate render alike.
    pin_catalog_search_path(conn).await?;
    for table in &mut tables {
        *table = postgres_ordinary_table(conn, *table).await?;
    }
    for resolved in &mut bases {
        for base in resolved {
            *base = postgres_ordinary_table(conn, *base).await?;
        }
    }

    let mut target = LiveRlsTarget::default();
    for ((probe, table), bases) in probes.iter().zip(tables).zip(bases) {
        let mut state = LiveRlsTableState {
            table_sql: probe.table_sql.clone(),
            ..Default::default()
        };
        let Some(oid) = table else {
            target.tables.push(state);
            continue;
        };
        let table = sqlx::query(
            "SELECT n.nspname::text AS schema_name, c.relname::text AS table_name,
                    c.oid::pg_catalog.regclass::text AS relation_sql,
                    c.relrowsecurity AS enabled, c.relforcerowsecurity AS forced,
                    pg_catalog.row_security_active(c.oid) AS active
             FROM pg_catalog.pg_class c
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
             WHERE c.oid = $1",
        )
        .bind(oid)
        .fetch_one(&mut *conn)
        .await?;
        let relation_sql: String = table.try_get("relation_sql")?;
        state.relation = Some((table.try_get("schema_name")?, table.try_get("table_name")?));
        state.enabled = table.try_get("enabled")?;
        state.forced = table.try_get("forced")?;
        state.row_security_active = table.try_get("active")?;
        let policies = sqlx::query(
            "SELECT p.polname::text AS name, p.polcmd::text AS command,
                    p.polpermissive AS permissive,
                    ARRAY(SELECT CASE WHEN r.grantee = 0 THEN 'public' ELSE pg_catalog.pg_get_userbyid(r.grantee)::text END
                          FROM pg_catalog.unnest(p.polroles) AS r(grantee) ORDER BY 1) AS roles,
                    pg_catalog.pg_get_expr(p.polqual, p.polrelid) AS using_expression,
                    pg_catalog.pg_get_expr(p.polwithcheck, p.polrelid) AS check_expression
             FROM pg_catalog.pg_policy p
             WHERE p.polrelid = $1
             ORDER BY p.polname",
        )
        .bind(oid)
        .fetch_all(&mut *conn)
        .await?;
        for policy in policies {
            let command: String = policy.try_get("command")?;
            let command = match command.as_str() {
                "r" => LiveRlsCommand::Select,
                "a" => LiveRlsCommand::Insert,
                "w" => LiveRlsCommand::Update,
                "d" => LiveRlsCommand::Delete,
                _ => LiveRlsCommand::All,
            };
            let using: Option<String> = policy.try_get("using_expression")?;
            let check: Option<String> = policy.try_get("check_expression")?;
            let using = render_policy_clause(conn, &relation_sql, using, probe.render).await?;
            let check = render_policy_clause(conn, &relation_sql, check, probe.render).await?;
            state.policies.push(LiveRlsPolicyState {
                name: policy.try_get("name")?,
                command,
                permissive: policy.try_get("permissive")?,
                roles: policy.try_get("roles")?,
                using,
                check,
            });
        }
        for (expression, base) in probe.expressions.iter().zip(bases) {
            if !probe.render {
                break;
            }
            let rendered = match (&expression.search_document, base) {
                (None, _) => {
                    render_postgres_policy_expression(conn, &relation_sql, &expression.declared)
                        .await?
                }
                (Some(search), Some(base)) => {
                    let base_sql: String =
                        sqlx::query_scalar("SELECT $1::pg_catalog.regclass::text")
                            .bind(base)
                            .fetch_one(&mut *conn)
                            .await?;
                    let predicate =
                        super::rls::render_search_document_predicate_on(&base_sql, search);
                    render_postgres_policy_expression(conn, &relation_sql, &predicate).await?
                }
                (Some(search), None) => Err(format!(
                    "base table {} does not resolve",
                    search.base_table_sql
                )),
            };
            state.expected.push((expression.declared.clone(), rendered));
        }
        target.tables.push(state);
    }

    let names = super::rls::RLS_HELPER_FUNCTIONS
        .iter()
        .map(|helper| helper.name.to_string())
        .collect::<Vec<_>>();
    let helpers = sqlx::query(
        "SELECT p.proname::text AS name,
                pg_catalog.pg_get_function_identity_arguments(p.oid) AS arguments,
                pg_catalog.pg_get_function_result(p.oid) AS returns,
                p.prosrc AS body, l.lanname::text AS language,
                p.provolatile::text AS volatility, p.prokind::text AS kind,
                p.prosecdef AS security_definer, p.proisstrict AS strict,
                p.proretset AS returns_set,
                COALESCE(p.proconfig, ARRAY[]::text[]) AS config
         FROM pg_catalog.pg_proc p
         JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
         JOIN pg_catalog.pg_language l ON l.oid = p.prolang
         WHERE n.nspname = 'graphql_orm' AND p.proname = ANY($1)
         ORDER BY p.proname, 2",
    )
    .bind(&names)
    .fetch_all(&mut *conn)
    .await?;
    for helper in helpers {
        target.helper_functions.push(LiveRlsHelperFunction {
            name: helper.try_get("name")?,
            arguments: helper.try_get("arguments")?,
            returns: helper.try_get("returns")?,
            body: helper.try_get("body")?,
            language: helper.try_get("language")?,
            volatility: helper.try_get("volatility")?,
            kind: helper.try_get("kind")?,
            security_definer: helper.try_get("security_definer")?,
            strict: helper.try_get("strict")?,
            returns_set: helper.try_get("returns_set")?,
            config: helper.try_get("config")?,
        });
    }
    Ok(target)
}

/// `oid` when it is an ordinary or partitioned table. Call with the catalog
/// search path pinned.
#[cfg(feature = "postgres")]
async fn postgres_ordinary_table(
    conn: &mut sqlx::PgConnection,
    oid: Option<sqlx::postgres::types::Oid>,
) -> crate::Result<Option<sqlx::postgres::types::Oid>> {
    let Some(oid) = oid else {
        return Ok(None);
    };
    sqlx::query_scalar(
        "SELECT c.oid FROM pg_catalog.pg_class c
         WHERE c.oid = $1 AND c.relkind IN ('r', 'p')",
    )
    .bind(oid)
    .fetch_optional(&mut *conn)
    .await
}

/// Render one live policy clause, when it exists and `render` is set.
#[cfg(feature = "postgres")]
async fn render_policy_clause(
    conn: &mut sqlx::PgConnection,
    relation_sql: &str,
    expression: Option<String>,
    render: bool,
) -> crate::Result<Option<Result<String, String>>> {
    Ok(match expression {
        Some(expression) if render => {
            Some(render_postgres_policy_expression(conn, relation_sql, &expression).await?)
        }
        Some(_) => Some(Err("not rendered".to_string())),
        None => None,
    })
}

/// PostgreSQL's rendering of `expression` as a policy expression on
/// `relation_sql`, or why it could not render it.
///
/// The expression is parsed as the `WHERE` clause of a temporary view over the
/// table, so its result is coerced to `boolean` as in a policy, and the view's
/// definition is read back. The caller has pinned `search_path` to
/// `pg_catalog, pg_temp`, so names outside the catalog resolve only when
/// schema-qualified, and the rendering qualifies every object outside the
/// catalog. A declared predicate and a live expression therefore render alike
/// only when they name the same tables, columns, functions, operators and
/// types and have the same structure, as far as PostgreSQL's deparser shows
/// them; it never hides a difference in what a name resolves to. The view is
/// created under a
/// savepoint that is always rolled back. The statement is sent through the
/// extended query protocol, which accepts exactly one command, so the text
/// cannot add statements; creating the view executes nothing it names.
#[cfg(feature = "postgres")]
async fn render_postgres_policy_expression(
    conn: &mut sqlx::PgConnection,
    relation_sql: &str,
    expression: &str,
) -> crate::Result<Result<String, String>> {
    sqlx::raw_sql("SAVEPOINT graphql_orm_rls_render")
        .execute(&mut *conn)
        .await?;
    let create = format!(
        "CREATE TEMP VIEW graphql_orm_rls_render AS SELECT FROM {relation_sql} WHERE ({expression})"
    );
    let created = sqlx::query(&create)
        .persistent(false)
        .execute(&mut *conn)
        .await;
    let rendered = match created {
        Ok(_) => sqlx::query_scalar::<_, String>(
            "SELECT pg_catalog.pg_get_viewdef('pg_temp.graphql_orm_rls_render'::pg_catalog.regclass, false)",
        )
        .fetch_one(&mut *conn)
        .await
        .map_err(|error| error.to_string()),
        Err(error) => Err(match error.as_database_error() {
            Some(database) => database.message().to_string(),
            None => error.to_string(),
        }),
    };
    sqlx::raw_sql(
        "ROLLBACK TO SAVEPOINT graphql_orm_rls_render; RELEASE SAVEPOINT graphql_orm_rls_render",
    )
    .execute(&mut *conn)
    .await?;
    Ok(rendered)
}

#[cfg(feature = "mssql")]
pub async fn introspect_mssql_schema(
    provider: &impl PoolProvider<super::MssqlBackend>,
) -> crate::Result<SchemaModel> {
    let pool = provider.pool();
    let table_rows = super::MssqlBackend::fetch_rows(
        pool,
        "SELECT TABLE_SCHEMA AS table_schema, TABLE_NAME AS table_name
         FROM INFORMATION_SCHEMA.TABLES
         WHERE TABLE_TYPE = 'BASE TABLE'
           AND TABLE_SCHEMA NOT IN ('sys', 'INFORMATION_SCHEMA')
         ORDER BY TABLE_SCHEMA, TABLE_NAME",
        &[],
    )
    .await?;

    let mut tables = Vec::new();
    for row in table_rows {
        let schema_name = super::MssqlBackend::try_get_string(&row, "table_schema")?;
        let raw_table_name = super::MssqlBackend::try_get_string(&row, "table_name")?;
        // Quote each raw catalogue part on its own and always literally: a
        // `.` inside a table name is not a schema separator, and a table
        // literally named `[ledger]` must not resolve to `ledger` in the
        // `OBJECT_ID` lookups below or collide with it in the model.
        let table_path = format!(
            "{}.{}",
            DatabaseBackend::Mssql.delimit_raw_identifier(&schema_name),
            DatabaseBackend::Mssql.delimit_raw_identifier(&raw_table_name)
        );
        if is_internal_graphql_orm_table(&raw_table_name) {
            continue;
        }

        let column_rows = super::MssqlBackend::fetch_rows(
            pool,
            "SELECT COLUMN_NAME AS column_name,
                    CASE WHEN DATA_TYPE IN ('nvarchar', 'varchar', 'nchar', 'char', 'varbinary', 'binary') THEN
                        DATA_TYPE + '(' + CASE WHEN CHARACTER_MAXIMUM_LENGTH = -1
                            THEN 'max' ELSE CONVERT(varchar(10), CHARACTER_MAXIMUM_LENGTH) END + ')'
                        WHEN DATA_TYPE IN ('decimal', 'numeric') THEN
                        DATA_TYPE + '(' + CONVERT(varchar(10), NUMERIC_PRECISION) + ','
                            + CONVERT(varchar(10), NUMERIC_SCALE) + ')'
                        ELSE DATA_TYPE END AS data_type,
                    IS_NULLABLE AS is_nullable,
                    COLUMN_DEFAULT AS column_default,
                    COLLATION_NAME AS collation_name
             FROM INFORMATION_SCHEMA.COLUMNS
             WHERE TABLE_SCHEMA = @P1 AND TABLE_NAME = @P2
             ORDER BY ORDINAL_POSITION",
            &[
                SqlValue::String(schema_name.clone()),
                SqlValue::String(raw_table_name.clone()),
            ],
        )
        .await?;

        let primary_key_rows = super::MssqlBackend::fetch_rows(
            pool,
            "SELECT kcu.COLUMN_NAME AS column_name
             FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS tc
             JOIN INFORMATION_SCHEMA.KEY_COLUMN_USAGE kcu
               ON tc.CONSTRAINT_NAME = kcu.CONSTRAINT_NAME
              AND tc.TABLE_SCHEMA = kcu.TABLE_SCHEMA
              AND tc.TABLE_NAME = kcu.TABLE_NAME
             WHERE tc.TABLE_SCHEMA = @P1
               AND tc.TABLE_NAME = @P2
               AND tc.CONSTRAINT_TYPE = 'PRIMARY KEY'
             ORDER BY kcu.ORDINAL_POSITION",
            &[
                SqlValue::String(schema_name.clone()),
                SqlValue::String(raw_table_name.clone()),
            ],
        )
        .await?;
        let primary_keys = primary_key_rows
            .into_iter()
            .map(|row| {
                super::MssqlBackend::try_get_string(&row, "column_name")
                    .map(|column| DatabaseBackend::Mssql.delimit_raw_identifier(&column))
            })
            .collect::<Result<Vec<_>, _>>()?;
        // A table without a primary key reports none, not an invented `[id]`.
        let primary_key = primary_keys.first().cloned().unwrap_or_default();

        let unique_rows = super::MssqlBackend::fetch_rows(
            pool,
            "SELECT kcu.CONSTRAINT_NAME AS constraint_name, kcu.COLUMN_NAME AS column_name,
                    CAST(kcu.ORDINAL_POSITION AS bigint) AS key_ordinal
             FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS tc
             JOIN INFORMATION_SCHEMA.KEY_COLUMN_USAGE kcu
               ON tc.CONSTRAINT_NAME = kcu.CONSTRAINT_NAME
              AND tc.TABLE_SCHEMA = kcu.TABLE_SCHEMA
              AND tc.TABLE_NAME = kcu.TABLE_NAME
             WHERE tc.TABLE_SCHEMA = @P1
               AND tc.TABLE_NAME = @P2
               AND tc.CONSTRAINT_TYPE = 'UNIQUE'
             ORDER BY kcu.CONSTRAINT_NAME, kcu.ORDINAL_POSITION",
            &[
                SqlValue::String(schema_name.clone()),
                SqlValue::String(raw_table_name.clone()),
            ],
        )
        .await?;
        let unique_members = unique_rows
            .into_iter()
            .map(|row| {
                Ok((
                    super::MssqlBackend::try_get_string(&row, "constraint_name")?,
                    DatabaseBackend::Mssql.delimit_raw_identifier(
                        &super::MssqlBackend::try_get_string(&row, "column_name")?,
                    ),
                    row.try_get::<i64, _>("key_ordinal")?,
                ))
            })
            .collect::<crate::Result<Vec<_>>>()?;
        let (unique_columns, composite_unique_indexes) =
            classify_postgres_unique_constraints(unique_members);

        let foreign_key_rows = super::MssqlBackend::fetch_rows(
            pool,
            "SELECT fk.name AS constraint_name,
                    SCHEMA_NAME(target.schema_id) AS target_schema,
                    target.name AS target_table,
                    CAST(fk.delete_referential_action AS bigint) AS delete_action,
                    source_column.name AS source_column,
                    target_column.name AS target_column
             FROM sys.foreign_keys fk
             JOIN sys.foreign_key_columns member ON member.constraint_object_id = fk.object_id
             JOIN sys.tables target ON target.object_id = fk.referenced_object_id
             JOIN sys.columns source_column
               ON source_column.object_id = member.parent_object_id
              AND source_column.column_id = member.parent_column_id
             JOIN sys.columns target_column
               ON target_column.object_id = member.referenced_object_id
              AND target_column.column_id = member.referenced_column_id
             WHERE fk.parent_object_id = OBJECT_ID(@P1)
             ORDER BY fk.name, member.constraint_column_id",
            &[SqlValue::String(table_path.clone())],
        )
        .await?;
        let mut foreign_keys: Vec<super::core::ForeignKeyModel> = Vec::new();
        for row in foreign_key_rows {
            // Names are kept in the declared-name convention the renderers
            // read, so a constraint literally named `[fk]` drops as itself.
            let constraint_name = DatabaseBackend::Mssql.raw_name_in_declared_form(
                &super::MssqlBackend::try_get_string(&row, "constraint_name")?,
            );
            let pair = super::core::ForeignKeyColumnPairModel {
                source_column: DatabaseBackend::Mssql.delimit_raw_identifier(
                    &super::MssqlBackend::try_get_string(&row, "source_column")?,
                ),
                target_column: DatabaseBackend::Mssql.delimit_raw_identifier(
                    &super::MssqlBackend::try_get_string(&row, "target_column")?,
                ),
            };
            match foreign_keys.last_mut() {
                Some(last) if last.constraint_name.as_deref() == Some(&constraint_name) => {
                    last.column_pairs.push(pair);
                }
                _ => foreign_keys.push(super::core::ForeignKeyModel {
                    constraint_name: Some(constraint_name),
                    column_pairs: vec![pair],
                    target_table: format!(
                        "{}.{}",
                        DatabaseBackend::Mssql.delimit_raw_identifier(
                            &super::MssqlBackend::try_get_string(&row, "target_schema")?
                        ),
                        DatabaseBackend::Mssql.delimit_raw_identifier(
                            &super::MssqlBackend::try_get_string(&row, "target_table")?
                        )
                    ),
                    is_multiple: false,
                    // 0 is NO ACTION, SQL Server's spelling of a refused delete.
                    on_delete: match row.try_get::<i64, _>("delete_action")? {
                        1 => super::core::DeletePolicy::Cascade,
                        2 => super::core::DeletePolicy::SetNull,
                        _ => super::core::DeletePolicy::Restrict,
                    },
                }),
            }
        }

        let columns = column_rows
            .into_iter()
            .map(|row| {
                let raw_name = super::MssqlBackend::try_get_string(&row, "column_name")?;
                let name = DatabaseBackend::Mssql.delimit_raw_identifier(&raw_name);
                let mut sql_type = super::MssqlBackend::try_get_string(&row, "data_type")?;
                let collation = row.try_get::<Option<String>, _>("collation_name")?;
                if collation
                    .is_some_and(|name| name.eq_ignore_ascii_case("Latin1_General_100_BIN2"))
                {
                    sql_type.push_str(MSSQL_BIN2_TYPE_SUFFIX);
                }
                Ok(ColumnModel {
                    is_primary_key: primary_keys.iter().any(|column| column == &name),
                    is_unique: unique_columns.contains(&name),
                    name,
                    sql_type,
                    spatial: None,
                    nullable: super::MssqlBackend::try_get_string(&row, "is_nullable")? == "YES",
                    default: row.try_get::<Option<String>, _>("column_default")?,
                })
            })
            .collect::<crate::Result<Vec<_>>>()?;

        let indexes = introspect_mssql_indexes(pool, &table_path).await?;

        let (trigger_name, trigger_table) = mssql_append_only_identifiers(&table_path)
            .expect("catalog tables have a schema and table component");
        let trigger_rows = super::MssqlBackend::fetch_rows(
            pool,
            "SELECT OBJECT_DEFINITION(object_id) AS definition FROM sys.triggers
             WHERE parent_id = OBJECT_ID(@P1) AND name = @P2
               AND is_disabled = 0 AND is_instead_of_trigger = 0
               AND is_not_for_replication = 0",
            &[
                SqlValue::String(table_path.clone()),
                SqlValue::String(DatabaseBackend::Mssql.table_name_part(&trigger_name)),
            ],
        )
        .await?;
        let body = mssql_append_only_body(&trigger_name, &trigger_table);
        let append_only = trigger_rows
            .first()
            .map(|row| row.try_get::<Option<String>, _>("definition"))
            .transpose()?
            .flatten()
            .is_some_and(|actual| {
                // SQL Server strips OR ALTER and retains its whitespace when
                // storing the module. Compare the complete remaining body.
                actual
                    .strip_prefix("CREATE")
                    .or_else(|| actual.strip_prefix("ALTER"))
                    .map(str::trim_start)
                    .is_some_and(|stored| {
                        stored.strip_prefix("OR ALTER ").unwrap_or(stored) == body
                    })
            });

        tables.push(TableModel {
            entity_name: raw_table_name.clone(),
            table_name: table_path,
            default_sort: if primary_key.is_empty() {
                String::new()
            } else {
                format!("{primary_key} ASC")
            },
            primary_key,
            primary_keys,
            columns,
            indexes: indexes
                .into_iter()
                .map(super::owned_schema::IndexModel::into_legacy)
                .collect(),
            composite_unique_indexes,
            foreign_keys,
            search_indexes: Vec::new(),
            append_only,
            retention_purge: false,
            check_constraints: Vec::new(),
        });
    }

    Ok(SchemaModel {
        extensions: Vec::new(),
        tables,
    })
}

/// The ordinary and unique indexes of one table, excluding those that back
/// its primary key and unique constraints (reported as key and unique
/// columns). Row-store indexes retain both key and included columns. Spatial,
/// XML and columnstore indexes are outside this model.
#[cfg(feature = "mssql")]
async fn introspect_mssql_indexes(
    pool: &<super::MssqlBackend as OrmBackend>::Pool,
    table_path: &str,
) -> crate::Result<Vec<super::owned_schema::IndexModel>> {
    let rows = super::MssqlBackend::fetch_rows(
        pool,
        "SELECT i.name AS index_name, CAST(i.is_unique AS bigint) AS is_unique,
                CAST(i.has_filter AS bigint) AS has_filter,
                i.filter_definition AS filter_definition, c.name AS column_name,
                CAST(ic.is_descending_key AS bigint) AS is_descending,
                CAST(ic.is_included_column AS bigint) AS is_included
         FROM sys.indexes AS i
         JOIN sys.index_columns AS ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id
         JOIN sys.columns AS c ON c.object_id = ic.object_id AND c.column_id = ic.column_id
         WHERE i.object_id = OBJECT_ID(@P1)
           AND i.is_primary_key = 0 AND i.is_unique_constraint = 0
           AND i.is_hypothetical = 0 AND i.type IN (1, 2)
           AND (ic.key_ordinal > 0 OR ic.is_included_column = 1)
         ORDER BY i.name, i.index_id, ic.key_ordinal, ic.index_column_id",
        &[SqlValue::String(table_path.to_string())],
    )
    .await?;
    let mut indexes: Vec<(IndexModel, bool, Option<String>)> = Vec::new();
    for row in rows {
        // Declared-name convention, as for constraint names: an index or
        // column literally named `[x]` (or `a.b`) re-renders as itself.
        let name = DatabaseBackend::Mssql
            .raw_name_in_declared_form(&super::MssqlBackend::try_get_string(&row, "index_name")?);
        let column = DatabaseBackend::Mssql
            .raw_name_in_declared_form(&super::MssqlBackend::try_get_string(&row, "column_name")?);
        if indexes.last().is_none_or(|(index, ..)| index.name != name) {
            let mut index = IndexModel::new(name, Vec::new());
            index.is_unique = row.try_get::<i64, _>("is_unique")? != 0;
            let has_filter = row.try_get::<i64, _>("has_filter")? != 0;
            let definition = row.try_get::<Option<String>, _>("filter_definition")?;
            indexes.push((index, has_filter, definition));
        }
        let (index, ..) = indexes.last_mut().expect("pushed above");
        if row.try_get::<i64, _>("is_included")? != 0 {
            index.included_columns.push(column);
        } else {
            index.columns.push(column);
            index
                .column_directions
                .push(if row.try_get::<i64, _>("is_descending")? != 0 {
                    super::core::IndexDirection::Desc
                } else {
                    super::core::IndexDirection::Asc
                });
        }
    }
    Ok(indexes
        .into_iter()
        .map(|(mut index, has_filter, definition)| {
            if !index
                .column_directions
                .contains(&super::core::IndexDirection::Desc)
            {
                index.column_directions.clear();
            }
            index.predicate = mssql_catalog_index_predicate(has_filter, definition);
            index
        })
        .collect())
}

#[cfg(feature = "mssql")]
fn mssql_catalog_index_predicate(
    has_filter: bool,
    definition: Option<String>,
) -> Option<IndexPredicateModel> {
    definition
        .map(mssql_index_predicate)
        .or_else(|| has_filter.then(|| IndexPredicateModel::opaque(None)))
}

/// The closed-set predicate of a filtered index, read from the text SQL Server
/// keeps for `WHERE [column] IN (N'a', N'b')`: `([column] IN (N'a', N'b'))`, or
/// `([column]=N'a' OR [column]=N'b')` as older versions and hand-written
/// filters spell it. The model stores decoded values for comparison with
/// declared predicates. SQL Server rendering always restores the Unicode prefix.
///
/// A filter of any other form cannot be expressed in the model. It is kept as
/// a predicate without a column, holding the filter text, which never equals
/// a declared predicate. Diffing leaves it in place. Explicit SQL Server
/// index rendering reuses the text after validating it.
#[cfg(feature = "mssql")]
fn mssql_index_predicate(filter: impl Into<String>) -> IndexPredicateModel {
    let filter = filter.into();
    parse_mssql_in_filter(&filter)
        .map(|mut predicate| {
            predicate.column = DatabaseBackend::Mssql.raw_name_in_declared_form(&predicate.column);
            predicate
        })
        .unwrap_or_else(|| IndexPredicateModel::opaque(Some(filter)))
}

#[cfg(feature = "mssql")]
fn parse_mssql_in_filter(filter: &str) -> Option<super::owned_schema::IndexPredicateModel> {
    /// Remove parentheses that enclose all of `text`.
    fn unwrap(mut text: &str) -> &str {
        loop {
            text = text.trim();
            let Some(inner) = text.strip_prefix('(').and_then(|t| t.strip_suffix(')')) else {
                return text;
            };
            // `(a) OR (b)` starts and ends with parentheses that are not a pair.
            // Parentheses inside literals and bracketed names do not count.
            let Some(positions) = mssql_filter_positions(inner) else {
                return text;
            };
            let mut depth = 0usize;
            for (index, outside) in positions {
                if !outside {
                    continue;
                }
                match inner[index..].chars().next() {
                    Some('(') => depth += 1,
                    Some(')') => match depth.checked_sub(1) {
                        Some(next) => depth = next,
                        None => return text,
                    },
                    _ => {}
                }
            }
            text = inner;
        }
    }
    /// Decode a quoted string or the catalog form of a converted binary literal.
    fn literal(text: &str) -> Option<String> {
        let text = text.trim();
        if let Some(convert) = text.strip_prefix("CONVERT([nvarchar](") {
            // Catalog spelling of render_mssql_index_literal's binary fallback.
            let (size, hex) = convert.strip_suffix(')')?.split_once("),0x")?;
            let size: usize = size.parse().ok()?;
            if !(1..=4000).contains(&size)
                || hex.len() != size * 4
                || !hex.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return None;
            }
            let units = (0..hex.len())
                .step_by(4)
                .map(|i| {
                    u16::from_str_radix(&hex[i..i + 4], 16)
                        .ok()
                        .map(u16::swap_bytes)
                })
                .collect::<Option<Vec<_>>>()?;
            let value = String::from_utf16(&units).ok()?;
            return mssql_has_line_continuation(&value).then_some(value);
        }
        let text = text.strip_prefix('N').unwrap_or(text);
        let value = text.strip_prefix('\'')?.strip_suffix('\'')?;
        if value.replace("''", "").contains('\'') {
            return None;
        }
        Some(value.replace("''", "'"))
    }
    /// The name inside one bracket-quoted identifier, `[a]]b]` for `a]b`.
    fn bracketed(text: &str) -> Option<String> {
        let inner = text.trim().strip_prefix('[')?.strip_suffix(']')?;
        if inner.replace("]]", "").contains(']') {
            return None;
        }
        Some(inner.replace("]]", "]"))
    }
    let filter = unwrap(filter);
    if let Some(name) = filter.strip_suffix(" IS NOT NULL") {
        return Some(super::owned_schema::IndexPredicateModel {
            column: bracketed(name)?,
            values: Vec::new(),
        });
    }

    // `[column] IN ('a', 'b')`.
    if let [name, list] = split_outside_quotes(filter, " IN ")?.as_slice() {
        let list = list.trim().strip_prefix('(')?.strip_suffix(')')?;
        let values = split_outside_quotes(list, ",")?
            .into_iter()
            .map(literal)
            .collect::<Option<Vec<_>>>()?;
        return Some(super::owned_schema::IndexPredicateModel {
            column: bracketed(name)?,
            values,
        });
    }
    // `[column]='a' OR [column]='b'`.
    let mut column: Option<String> = None;
    let mut values = Vec::new();
    for term in split_outside_quotes(filter, " OR ")? {
        let [name, value] = split_outside_quotes(unwrap(term), "=")?[..] else {
            return None;
        };
        let name = bracketed(name)?;
        match &column {
            Some(existing) if *existing != name => return None,
            Some(_) => {}
            None => column = Some(name),
        }
        values.push(literal(value)?);
    }
    Some(super::owned_schema::IndexPredicateModel {
        column: column?,
        values,
    })
}

/// Split `text` on top-level separators outside quoted tokens.
#[cfg(feature = "mssql")]
fn split_outside_quotes<'a>(text: &'a str, separator: &str) -> Option<Vec<&'a str>> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut skip_to = 0;
    let mut depth = 0usize;
    for (index, outside) in mssql_filter_positions(text)? {
        if index < skip_to || !outside {
            continue;
        }
        match text.as_bytes()[index] {
            b'(' => depth += 1,
            b')' => depth = depth.checked_sub(1)?,
            _ => {}
        }
        if depth == 0 && text[index..].starts_with(separator) {
            parts.push(&text[start..index]);
            skip_to = index + separator.len();
            start = skip_to;
        }
    }
    if depth != 0 {
        return None;
    }
    parts.push(&text[start..]);
    Some(parts)
}

/// Each character's byte offset in a SQL Server filter, and whether it is
/// outside every string literal (`'...'`, `''` doubled) and bracketed
/// identifier (`[...]`, `]]` doubled). The opening quote or bracket counts
/// as outside; everything up to and including its closing one does not.
/// Offsets are always character boundaries, so a filter on a non-ASCII
/// column such as `[列]` never slices inside a character. `None` for an
/// unterminated literal or identifier.
fn mssql_filter_positions(text: &str) -> Option<Vec<(usize, bool)>> {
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

#[cfg(all(test, feature = "mssql"))]
mod mssql_index_predicate_tests {
    use super::super::owned_schema::IndexModel;
    use super::{
        DatabaseBackend, INVALID_MSSQL_FILTER_SQL, InvalidMssqlIndexPredicate, MigrationStep,
        mssql_catalog_index_predicate, mssql_index_predicate, render_migration_step,
        try_render_migration_step,
    };
    use crate::graphql::orm::IndexDef;

    #[test]
    fn unavailable_catalog_filter_definition_retains_the_partial_index() {
        let predicate =
            mssql_catalog_index_predicate(true, None).expect("catalog reports a filter");
        assert!(predicate.column.is_empty());
        assert!(predicate.values.is_empty());
        assert!(mssql_catalog_index_predicate(false, None).is_none());
    }

    #[test]
    fn alter_column_looks_up_the_exact_catalogue_identifier() {
        for (declared, raw) in [
            ("[a]]b]", "a]b"),
            ("[]]]", "]"),
            ("[[]", "["),
            ("[[x]]]", "[x]"),
            ("[x]", "x"),
            ("\"[x]\"", "[x]"),
            ("[a] , [b]", "[a] , [b]"),
        ] {
            let before = graphql_orm_column(declared);
            let sql = super::render_mssql_alter_column("dbo.items", &before, &before);
            assert!(sql.contains(&format!("c.name = N''{raw}''")), "{sql}");
        }

        fn graphql_orm_column(name: &str) -> super::ColumnModel {
            super::ColumnModel {
                name: name.into(),
                sql_type: "varchar(20)".into(),
                spatial: None,
                nullable: true,
                default: None,
                is_primary_key: false,
                is_unique: false,
            }
        }
    }

    #[test]
    fn closed_set_filters_read_back_as_predicates() {
        for (filter, column, values) in [
            ("([State]='new')", "State", vec!["new"]),
            (
                "([State]=N'new' OR [State]=N'it''s open')",
                "State",
                vec!["new", "it's open"],
            ),
            ("(([State]='a') OR ([State]='b'))", "State", vec!["a", "b"]),
            ("([odd]]name]='x OR y')", "odd]name", vec!["x OR y"]),
            (
                "([State] IN ('new', 'it''s open'))",
                "State",
                vec!["new", "it's open"],
            ),
            ("([State] IN (N'a,b',N'c'))", "State", vec!["a,b", "c"]),
            ("([Ref] IS NOT NULL)", "Ref", vec![]),
            // Non-ASCII and punctuation inside a bracketed column name (#782).
            ("([列]=N'新')", "列", vec!["新"]),
            ("([列] IN (N'新', N'旧'))", "列", vec!["新", "旧"]),
            ("([a=b]='x')", "a=b", vec!["x"]),
            (
                "([it's (odd) IN or OR]='y')",
                "it's (odd) IN or OR",
                vec!["y"],
            ),
            ("([雪.b] IN ('z'))", "[雪.b]", vec!["z"]),
            (
                "([State] IN (CONVERT([nvarchar](3),0x5C000A007800),N'y'))",
                "State",
                vec!["\\\nx", "y"],
            ),
        ] {
            let predicate = mssql_index_predicate(filter);
            assert_eq!(predicate.column, column, "{filter}");
            assert_eq!(predicate.values, values, "{filter}");
        }
    }

    #[test]
    fn other_filters_never_read_as_a_declared_predicate() {
        for filter in [
            "([A]='x' OR [B]='y')",
            "([A]='x' AND [A]='y')",
            "([A]>(1))",
            " ([列] <> N'状態''s') ",
            "([A]='unterminated)",
            "([A] IN ('x', [B]))",
            "([A] NOT IN ('x'))",
            // Unterminated identifiers and multi-byte text never panic.
            "([列='x')",
            "([列]] IN ('x'))",
            "(列 IN ('x'))",
        ] {
            let predicate = mssql_index_predicate(filter);
            assert_eq!(predicate.column, "", "{filter}");
            assert_eq!(predicate.values, [filter], "{filter}");
        }
    }

    #[test]
    fn opaque_filter_is_rendered_verbatim() {
        let filter = " ([列;--/*] <> N'状態''s;--/*') ";
        let mut index = IndexModel::new("ix", vec!["列".to_owned()]);
        index.predicate = Some(mssql_index_predicate(filter));

        assert_eq!(
            try_render_migration_step(
                DatabaseBackend::Mssql,
                &MigrationStep::CreateIndex {
                    table_name: "items".to_owned(),
                    index: index.into_legacy(),
                },
            )
            .unwrap(),
            [format!(
                "CREATE INDEX [ix] ON [items] ([列]) WHERE {filter}"
            )],
        );
    }

    #[test]
    fn opaque_filters_must_be_closed_and_contain_no_batch_tokens() {
        for values in [
            &["([A] > (1);)"][..],
            &["([A] > (1) -- note)"][..],
            &["([A] > (1) /* note */)"][..],
            &["([A] > (1)"][..],
            &["([A] > (1)))"][..],
            &["([A] > (1)) ([B] > (2))"][..],
            &["([A] <> N'unclosed)"][..],
            &["([unclosed > (1))"][..],
            &["(\"A\" > (1))"][..],
            &["([A] > \\\n(1))"][..],
            &["([A] > (1))", "([B] > (2))"][..],
        ] {
            let step = MigrationStep::CreateIndex {
                table_name: "items".to_owned(),
                index: IndexDef::new("ix", &["A"]).where_in("", values),
            };
            let result = try_render_migration_step(DatabaseBackend::Mssql, &step);
            assert!(
                matches!(result, Err(sqlx::Error::Configuration(error))
                    if error.downcast_ref() == Some(&InvalidMssqlIndexPredicate::OpaqueFilter)),
                "{values:?}",
            );
            assert_eq!(
                render_migration_step(DatabaseBackend::Mssql, &step),
                [INVALID_MSSQL_FILTER_SQL],
            );
        }
    }

    #[test]
    fn multiline_values_use_a_conversion_without_line_continuations() {
        let step = MigrationStep::CreateIndex {
            table_name: "items".to_owned(),
            index: IndexDef::new("ix", &["A"]).where_in("A", &["\\\nx"]),
        };
        assert_eq!(
            try_render_migration_step(DatabaseBackend::Mssql, &step).unwrap(),
            [
                "CREATE INDEX [ix] ON [items] ([A]) WHERE [A] IN (CONVERT(nvarchar(3), 0x5C000A007800))"
            ],
        );
    }
}

#[cfg(feature = "mssql")]
impl IntrospectionBackend for super::MssqlBackend {
    async fn introspect_schema(pool: &Self::Pool) -> crate::Result<SchemaModel> {
        introspect_mssql_schema(pool).await
    }

    async fn introspect_schema_including(
        pool: &Self::Pool,
        declared_tables: &[&str],
    ) -> crate::Result<SchemaModel> {
        let mut schema = Self::introspect_schema(pool).await?;
        let backend = DatabaseBackend::Mssql;
        let paths = declared_tables
            .iter()
            .copied()
            .filter_map(|path| Some((backend.mssql_schema_and_table(path)?, path)))
            .collect::<std::collections::BTreeMap<_, _>>();
        let declared_path = |catalog: &str| {
            backend
                .mssql_schema_and_table(catalog)
                .and_then(|key| paths.get(&key).copied())
        };
        // Direct catalog inspection keeps its quoted physical names. Planner
        // comparisons use the declaration's table path and ordinary column names.
        let column_name =
            |catalog: &str| backend.raw_name_in_declared_form(&backend.table_name_part(catalog));
        for table in &mut schema.tables {
            let Some(path) = declared_path(&table.table_name) else {
                continue;
            };
            table.table_name = path.to_owned();
            table.primary_key = column_name(&table.primary_key);
            for key in table
                .primary_keys
                .iter_mut()
                .chain(table.composite_unique_indexes.iter_mut().flatten())
            {
                *key = column_name(key);
            }
            for column in &mut table.columns {
                column.name = column_name(&column.name);
            }
            for foreign_key in &mut table.foreign_keys {
                if let Some(path) = declared_path(&foreign_key.target_table) {
                    foreign_key.target_table = path.to_owned();
                }
                for pair in &mut foreign_key.column_pairs {
                    pair.source_column = column_name(&pair.source_column);
                    pair.target_column = column_name(&pair.target_column);
                }
            }
        }
        Ok(schema)
    }
}

#[cfg(feature = "mssql")]
impl RlsIntrospectionBackend for super::MssqlBackend {}

/// The unique-index duplicate preflight on SQL Server. No public apply path
/// reaches it there yet (SQL Server has no `MigrationBackend`), so these
/// tests call it directly, on a disposable SQL Server they own.
#[cfg(all(test, feature = "mssql"))]
mod mssql_unique_preflight_tests {
    use super::super::owned_schema::StepRef;
    use super::{MigrationStep, unique_index_duplicates};
    use crate::db::mssql::owned_mssql::{OwnedSqlServer, execute_batch};
    use crate::graphql::orm::{IndexDef, MssqlBackend};

    /// The probe filters with the predicate exactly as `CREATE INDEX` renders
    /// it. With a plain string literal, a value outside the database code
    /// page compared as `'??'`, the probe saw no covered row, and duplicates
    /// reached `CREATE UNIQUE INDEX`. An opaque catalogue filter is probed
    /// with its validated text, and skipped when it is not valid.
    #[tokio::test]
    #[ignore = "requires Docker; owns a disposable loopback SQL Server container"]
    async fn the_probe_reads_the_rows_the_filtered_index_covers()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut server = OwnedSqlServer::start().await?;
        execute_batch(
            &server.connection_string,
            "CREATE TABLE dbo.preflight_items (id int NOT NULL PRIMARY KEY, \
                 digest nvarchar(40) NOT NULL, state nvarchar(20) NULL); \
             INSERT INTO dbo.preflight_items VALUES \
                 (1, N'same', N'状態'), (2, N'same', N'状態'), (3, N'other', N'状態'), \
                 (4, N'once', N'open'); \
             IF EXISTS (SELECT 1 FROM dbo.preflight_items WHERE [state] IN ('状態')) \
                 THROW 50001, 'the database code page represents the test value', 1;",
        )
        .await?;
        let pool = crate::db::mssql::MssqlPool::connect_ado(&server.connection_string).await?;
        let probe = |index: IndexDef| {
            let pool = pool.clone();
            async move {
                let step = MigrationStep::CreateIndex {
                    table_name: "dbo.preflight_items".to_owned(),
                    index,
                };
                unique_index_duplicates::<MssqlBackend>(&pool, &[StepRef::from(&step)]).await
            }
        };
        let unique = |column, values| {
            IndexDef::new("uq_preflight", &["digest"])
                .unique()
                .where_in(column, values)
        };

        // A closed set with a value outside the code page: the duplicates
        // are found before any DDL, and named by table, index and key only.
        let found = probe(unique("state", &["状態"]))
            .await?
            .expect("duplicates");
        assert_eq!(found.table, "dbo.preflight_items");
        assert_eq!(found.index, "uq_preflight");
        assert_eq!(found.columns, ["digest"]);
        // A closed set that covers no repeated key.
        assert!(probe(unique("state", &["open"])).await?.is_none());
        // An opaque catalogue filter is probed with its own text.
        assert!(
            probe(unique("", &["([state]=N'状態' AND [id]<(3))"]))
                .await?
                .is_some()
        );
        assert!(
            probe(unique("", &["([state]=N'状態' AND [id]>(1))"]))
                .await?
                .is_none()
        );
        // An opaque filter that fails validation is never sent to the
        // server; rendering the plan refuses it.
        assert!(
            probe(unique(
                "",
                &["([id]>(0)); DROP TABLE dbo.preflight_items; --"]
            ))
            .await?
            .is_none()
        );
        execute_batch(
            &server.connection_string,
            "IF OBJECT_ID(N'dbo.preflight_items') IS NULL THROW 50002, 'table was dropped', 1; \
             IF EXISTS (SELECT 1 FROM sys.indexes WHERE name = N'uq_preflight') \
                 THROW 50003, 'the probe created an index', 1;",
        )
        .await?;
        server.cleanup()?;
        Ok(())
    }
}

#[cfg(all(test, feature = "postgres"))]
#[allow(dead_code)]
#[path = "../../../tests/support/owned_postgres.rs"]
pub(super) mod owned_postgres_support;

#[cfg(all(test, feature = "postgres"))]
mod catalog_read_cancellation_tests {
    use super::owned_postgres_support::OwnedPostgres;
    use crate::graphql::orm::runtime_migration::ManagedTableSet;
    use std::future::Future;

    /// Poll `future` at most `polls` times, letting the connection make
    /// progress in between, then drop it if it has not finished. Returns
    /// whether it was dropped after being polled while still pending.
    async fn drop_after<F: Future>(polls: usize, future: F) -> bool {
        let mut future = std::pin::pin!(future);
        for _ in 0..polls {
            if futures::poll!(future.as_mut()).is_ready() {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_micros(250)).await;
        }
        polls > 0
    }

    /// The caller's row count and session path, read on its transaction.
    async fn caller_state(
        tx: &mut sqlx::PgConnection,
    ) -> Result<(i64, String), Box<dyn std::error::Error>> {
        Ok(sqlx::query_as(
            "SELECT (SELECT pg_catalog.count(*) FROM public.cancel_parents), pg_catalog.current_setting('search_path')",
        )
        .fetch_one(&mut *tx)
        .await?)
    }

    /// A schema-introspection read dropped while its statement waits on a
    /// lock held by another session leaves the caller's transaction, its
    /// writes and the session's path as they were.
    #[tokio::test]
    #[ignore = "requires test-owned PostgreSQL container"]
    async fn a_read_dropped_while_its_statement_waits_leaves_the_callers_transaction_intact()
    -> Result<(), Box<dyn std::error::Error>> {
        let pool = OwnedPostgres::pool("catalog-read-blocked", 4).await?;
        sqlx::raw_sql(
            "CREATE TABLE cancel_parents (id text PRIMARY KEY); \
             CREATE TABLE __graphql_orm_search_metadata (entity_name text PRIMARY KEY, config_json text NOT NULL)",
        )
        .execute(&pool)
        .await?;
        let mut tx = pool.begin().await?;
        let caller: i32 = sqlx::query_scalar("SELECT pg_catalog.pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO cancel_parents (id) VALUES ('written-before-the-read')")
            .execute(&mut *tx)
            .await?;
        let before = caller_state(&mut tx).await?;
        // Another session holds the table the read ends with.
        let mut holder = pool.begin().await?;
        sqlx::query("LOCK TABLE public.__graphql_orm_search_metadata IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *holder)
            .await?;
        {
            let read = super::introspect_owned_postgres_connection_with_internal(&mut tx, true);
            let mut read = std::pin::pin!(read);
            let mut waiting = false;
            for _ in 0..1_000 {
                assert!(
                    futures::poll!(read.as_mut()).is_pending(),
                    "the read finished while the lock was held"
                );
                let wait: Option<String> = sqlx::query_scalar(
                    "SELECT a.wait_event_type::pg_catalog.text FROM pg_catalog.pg_stat_activity a
                     WHERE a.pid OPERATOR(pg_catalog.=) $1",
                )
                .bind(caller)
                .fetch_optional(&pool)
                .await?
                .flatten();
                if wait.as_deref() == Some("Lock") {
                    waiting = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            assert!(waiting, "the read's statement never waited on the lock");
            // The read is dropped here, with its statement still waiting.
        }
        holder.rollback().await?;
        assert_eq!(caller_state(&mut tx).await?, before);
        tx.commit().await?;
        let committed: i64 =
            sqlx::query_scalar("SELECT pg_catalog.count(*) FROM public.cancel_parents")
                .fetch_one(&pool)
                .await?;
        assert_eq!(committed, 1);
        Ok(())
    }

    /// Catalog reads that run on a connection the caller may hold a
    /// transaction on leave that transaction and the session's path as they
    /// were, whenever their futures are dropped.
    #[tokio::test]
    #[ignore = "requires test-owned PostgreSQL container"]
    async fn dropped_catalog_reads_leave_the_callers_transaction_intact()
    -> Result<(), Box<dyn std::error::Error>> {
        let pool = OwnedPostgres::pool("catalog-read-cancellation", 2).await?;
        sqlx::raw_sql(
            "CREATE TABLE cancel_parents (id text PRIMARY KEY); \
             CREATE TABLE cancel_children (id text PRIMARY KEY, parent_id text NOT NULL REFERENCES cancel_parents(id) ON DELETE CASCADE, status text NOT NULL); \
             CREATE INDEX cancel_children_open ON cancel_children (parent_id) WHERE status = ANY (ARRAY['open', 'held'])",
        )
        .execute(&pool)
        .await?;
        let ownership =
            ManagedTableSet::new(["cancel_parents", "cancel_children"].map(String::from))
                .map_err(|error| format!("{error:?}"))?;
        let mut tx = pool.begin().await?;
        let (_, path) = caller_state(&mut tx).await?;
        let steps = 40;
        let mut dropped_pending = 0;
        for step in 0..steps {
            sqlx::query("INSERT INTO cancel_parents (id) VALUES ($1)")
                .bind(format!("parent-{step}"))
                .execute(&mut *tx)
                .await?;
            let reads = [
                drop_after(
                    step,
                    super::introspect_owned_postgres_connection_with_internal(&mut tx, true),
                )
                .await,
                drop_after(
                    step,
                    crate::graphql::orm::owned_foreign_keys::validate_postgres(&mut tx, &ownership),
                )
                .await,
                drop_after(
                    step,
                    crate::graphql::orm::static_deletes::postgres_dependency_reads(
                        &mut tx, &ownership,
                    ),
                )
                .await,
            ];
            dropped_pending += reads.iter().filter(|pending| **pending).count();
            let (rows, current) = caller_state(&mut tx).await?;
            assert_eq!(
                rows,
                i64::try_from(step + 1)?,
                "after dropping at poll {step}"
            );
            assert_eq!(current, path, "after dropping at poll {step}");
        }
        assert!(dropped_pending > 0, "no read was dropped while pending");
        tx.commit().await?;
        let committed: i64 =
            sqlx::query_scalar("SELECT pg_catalog.count(*) FROM public.cancel_parents")
                .fetch_one(&pool)
                .await?;
        assert_eq!(committed, i64::try_from(steps)?);
        Ok(())
    }
}

#[cfg(test)]
mod backend_risk_regressions {
    use super::*;
    #[test]
    fn widening_respects_backend_value_domains() {
        for (backend, before, after) in [
            (DatabaseBackend::Mssql, "NVARCHAR(20)", "VARCHAR(50)"),
            (DatabaseBackend::Mssql, "NVARCHAR(MAX)", "VARCHAR(MAX)"),
            // SQL Server `TEXT` and the standard `varchar` spellings are
            // code-page types, not Unicode ones.
            (DatabaseBackend::Mssql, "NVARCHAR(20)", "TEXT"),
            (DatabaseBackend::Mssql, "NVARCHAR(MAX)", "TEXT"),
            (
                DatabaseBackend::Mssql,
                "NVARCHAR(20)",
                "CHARACTER VARYING(50)",
            ),
            (DatabaseBackend::Mssql, "NVARCHAR(20)", "char varying(50)"),
            (DatabaseBackend::Mssql, "nvarchar(20)", "varchar(50)"),
            // A length-less type is one character wide on SQL Server.
            (DatabaseBackend::Mssql, "VARCHAR(20)", "VARCHAR"),
            (DatabaseBackend::Mssql, "VARCHAR(20)", "CHARACTER VARYING"),
            (DatabaseBackend::Mssql, "NVARCHAR(20)", "NVARCHAR"),
            (DatabaseBackend::Mssql, "VARCHAR(20)", "CHAR"),
            (DatabaseBackend::Mssql, "NVARCHAR(20)", "NCHAR"),
            (DatabaseBackend::Mssql, "VARCHAR", "NVARCHAR(MAX)"),
            (DatabaseBackend::Mssql, "DECIMAL(20,4)", "DECIMAL"),
            (DatabaseBackend::Mssql, "BIGINT", "NUMERIC"),
            (DatabaseBackend::Sqlite, "INTEGER", "DOUBLE PRECISION"),
        ] {
            let column = |sql_type: &str| ColumnModel {
                name: "value".into(),
                sql_type: sql_type.into(),
                spatial: None,
                nullable: false,
                is_primary_key: false,
                is_unique: false,
                default: None,
            };
            let step = MigrationStep::AlterColumn {
                table_name: "records".into(),
                before: column(before),
                after: column(after),
            };
            assert_eq!(
                classify_migration_step_context(Some(backend), &StepRef::from(&step), None).0,
                MigrationRisk::Destructive,
                "{backend:?}: {before} -> {after}"
            );
        }
        // Code-page text into Unicode or a longer code-page type keeps every
        // value on SQL Server.
        for (before, after) in [
            ("VARCHAR(20)", "NVARCHAR(20)"),
            ("VARCHAR(20)", "NVARCHAR(MAX)"),
            ("VARCHAR(20)", "TEXT"),
            ("VARCHAR(20)", "CHARACTER VARYING(50)"),
            ("NVARCHAR(20)", "NVARCHAR(MAX)"),
        ] {
            assert!(
                lossless_type_widening(DatabaseBackend::Mssql, before, after),
                "{before} -> {after}"
            );
        }
        // PostgreSQL and SQLite text is Unicode, and a length-less varchar is
        // unlimited.
        for backend in [DatabaseBackend::Postgres, DatabaseBackend::Sqlite] {
            for (before, after) in [
                ("VARCHAR(20)", "VARCHAR"),
                ("VARCHAR(20)", "TEXT"),
                ("CHARACTER VARYING(20)", "VARCHAR(50)"),
            ] {
                assert!(
                    lossless_type_widening(backend, before, after),
                    "{backend:?}: {before} -> {after}"
                );
            }
        }
        assert!(lossless_type_widening(
            DatabaseBackend::Postgres,
            "DECIMAL(20,4)",
            "DECIMAL"
        ));
        assert!(lossless_type_widening(
            DatabaseBackend::Postgres,
            "BIGINT",
            "NUMERIC"
        ));
        assert!(lossless_type_widening(
            DatabaseBackend::Postgres,
            "INTEGER",
            "DOUBLE PRECISION"
        ));
    }

    #[test]
    fn postgres_search_metadata_ddl_escapes_backslashes_and_json_strings() {
        use crate::graphql::orm::{SearchFieldModel, SearchJsonPathModel, SearchWeight};

        let index = SearchIndexModel {
            name: "idx_notes".into(),
            table_name: "notes".into(),
            entity_name: "Note".into(),
            primary_key: "id".into(),
            strategy: SearchIndexStrategy::PostgresTsvector,
            language: "english".into(),
            tokenizer: "unicode61".into(),
            min_token_len: 2,
            fallback_enabled: false,
            readiness_tracked: false,
            fields: vec![SearchFieldModel {
                field_name: "body".into(),
                column_name: "body".into(),
                weight: SearchWeight::A,
                alias: Some(r#"a\b"c'd"#.into()),
                policy: Some(r#"notes\read"#.into()),
            }],
            json_paths: vec![SearchJsonPathModel {
                field_name: "payload".into(),
                column_name: "payload".into(),
                path: r#"$.a\b"#.into(),
                weight: SearchWeight::B,
                policy: None,
            }],
            relations: Vec::new(),
        };
        let config_json = search_index_config_json(&index);
        let parsed: serde_json::Value =
            serde_json::from_str(&config_json).expect("search config JSON must be valid JSON");
        assert_eq!(parsed["fields"][0]["alias"], r#"a\b"c'd"#);
        assert_eq!(parsed["fields"][0]["policy"], r#"notes\read"#);
        assert_eq!(parsed["json_paths"][0]["path"], r#"$.a\b"#);

        let statements = render_search_metadata_upsert(DatabaseBackend::Postgres, &index);
        assert_eq!(statements.len(), 2);
        let insert = &statements[1];
        assert!(
            insert.contains("E'{"),
            "PostgreSQL literal containing backslashes must use E'...' escape syntax: {insert}"
        );
        assert!(
            insert.contains("\\\\"),
            "PostgreSQL escape string must double backslashes: {insert}"
        );
    }

    #[test]
    fn sqlite_drop_search_index_uses_sqlite_string_literal() {
        let statements = render_drop_search_index_statement(
            DatabaseBackend::Sqlite,
            r"audit\notes'1",
            "idx_audit_notes",
        );
        let delete = statements.last().expect("delete metadata statement");
        assert!(
            delete.ends_with(r"WHERE table_name = 'audit\notes''1'"),
            "SQLite drop-search-index must use SQLite literal syntax without E'...' prefix: {delete}"
        );
        assert!(
            !delete.contains("E'"),
            "SQLite DDL must never emit PostgreSQL E'...' literals: {delete}"
        );
    }

    #[test]
    fn postgres_append_only_retention_ddl_escapes_literals_and_dollar_quotes() {
        let plain =
            render_append_only_statements(DatabaseBackend::Postgres, "gold_children", true, true);
        assert!(plain[2].contains("AS $$ BEGIN IF TG_OP = 'DELETE'"));
        assert!(plain[2].contains("= 'gold_children' THEN"));
        assert!(plain[5].starts_with("DO $graphql_orm$ "));
        assert!(plain[5].contains("'gold_children'::pg_catalog.regclass"));

        let tricky_table = r#"audit\logs$$$graphql_orm$'x"#;
        let statements =
            render_append_only_statements(DatabaseBackend::Postgres, tricky_table, true, true);
        let create_fn = &statements[2];
        assert!(
            create_fn.contains("AS $graphql_orm_0$ ") && create_fn.ends_with(" $graphql_orm_0$"),
            "function body containing $$ must switch away from $$ delimiter: {create_fn}"
        );
        assert!(
            create_fn.contains(r"= E'audit\\logs$$$graphql_orm$''x' THEN"),
            "retention entity literal must escape backslashes and single quotes: {create_fn}"
        );
        let owner_do = &statements[5];
        assert!(
            owner_do.starts_with("DO $graphql_orm_0$ ") && owner_do.ends_with(" $graphql_orm_0$"),
            "DO body containing $graphql_orm$ must switch away from $graphql_orm$ delimiter: {owner_do}"
        );
        assert!(
            owner_do.contains(r#"E'"audit\\logs$$$graphql_orm$''x"'::pg_catalog.regclass"#),
            "regclass literal must escape backslashes and single quotes: {owner_do}"
        );

        #[cfg(feature = "postgres")]
        {
            let body = create_fn
                .split_once("AS $graphql_orm_0$")
                .and_then(|(_, rest)| rest.strip_suffix("$graphql_orm_0$"))
                .expect("extract dollar-quoted body");
            assert!(
                postgres_retention_function_body_matches(body, tricky_table),
                "drift matcher must match escaped retention function body: {body}"
            );
        }
    }

    #[test]
    fn opaque_index_replacements_respect_backend_identifier_rules() {
        use super::super::core::OpaqueIndexReplacements;

        let default = OpaqueIndexReplacements::default();
        assert!(default.is_empty());
        assert!(!default.allows(
            DatabaseBackend::Sqlite,
            "requests",
            "idx_requests_pending_expiry"
        ));

        let sqlite_replacements =
            OpaqueIndexReplacements::new().allow("Requests", "[IDX_Requests_Pending_Expiry]");
        assert!(!sqlite_replacements.is_empty());
        assert!(sqlite_replacements.allows(
            DatabaseBackend::Sqlite,
            "requests",
            "idx_requests_pending_expiry"
        ));
        assert!(sqlite_replacements.allows(
            DatabaseBackend::Sqlite,
            "\"requests\"",
            "`idx_requests_pending_expiry`"
        ));
        assert!(!sqlite_replacements.allows(DatabaseBackend::Sqlite, "requests", "idx_other"));

        let pg_replacements = OpaqueIndexReplacements::new()
            .allow("public.Requests", "IDX_Pending")
            .allow("\"MixedTable\"", "\"MixedIdx\"");
        assert!(pg_replacements.allows(
            DatabaseBackend::Postgres,
            "public.requests",
            "idx_pending"
        ));
        assert!(pg_replacements.allows(
            DatabaseBackend::Postgres,
            "\"MixedTable\"",
            "\"MixedIdx\""
        ));
        assert!(!pg_replacements.allows(DatabaseBackend::Postgres, "mixedtable", "mixedidx"));
        assert!(!pg_replacements.allows(DatabaseBackend::Postgres, "requests", "idx_pending"));

        let mssql_replacements = OpaqueIndexReplacements::new()
            .allow("[dbo].[requests]", "[idx_requests_pending_expiry]");
        assert!(mssql_replacements.allows(
            DatabaseBackend::Mssql,
            "requests",
            "idx_requests_pending_expiry"
        ));
        assert!(mssql_replacements.allows(
            DatabaseBackend::Mssql,
            "dbo.requests",
            "idx_requests_pending_expiry"
        ));
        assert!(!mssql_replacements.allows(
            DatabaseBackend::Mssql,
            "Requests",
            "idx_requests_pending_expiry"
        ));
    }
}
