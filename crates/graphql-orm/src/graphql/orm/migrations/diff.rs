#[cfg(doc)]
use super::plan::try_build_migration_plan;
use super::preflight::{
    mssql_column_types_match, postgres_binary_compatible_widening, postgres_type_changed,
    postgres_types_equivalent,
};
use super::render::index_predicates_match;
#[cfg(doc)]
use crate::graphql::orm::core::MigrationStep;
use crate::graphql::orm::core::{ColumnModel, SchemaDiff, SchemaModel};
use crate::graphql::orm::default_equivalence::DefaultEquivalence;
use crate::graphql::orm::dialect::DatabaseBackend;
use crate::graphql::orm::owned_schema::{OwnedMigrationStep, SchemaRef, TableRef};

// Comparison-only catalog equivalences: never feed these spellings into persisted hashes.
pub(super) fn timestamp_default_for_comparison(backend: DatabaseBackend, default: &str) -> String {
    let value = crate::graphql::orm::dialect::canonicalize_column_default_expression(default);
    // Catalog deparsing of these exact ORM expressions only. Quoted format
    // literals remain case-sensitive; no arbitrary SQL is interpreted.
    let postgres_text =
        r#"to_char((now() AT TIME ZONE 'UTC'::text), 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'::text)"#;
    if backend == DatabaseBackend::Postgres && value == postgres_text {
        return crate::graphql::orm::dialect::implicit_timestamp_defaults(
            DatabaseBackend::Postgres,
        )
        .unwrap()
        .1
        .into();
    }
    if backend == DatabaseBackend::Mssql
        && (value == "datediff_big(second,'1970-01-01',sysutcdatetime())"
            || value == "datediff_big([second],'1970-01-01',sysutcdatetime())")
    {
        return crate::graphql::orm::dialect::implicit_timestamp_defaults(DatabaseBackend::Mssql)
            .unwrap()
            .0
            .into();
    }
    if backend == DatabaseBackend::Mssql
        && (value == "CONVERT([varchar](27),sysutcdatetime(),(126))+'Z'"
            || value == "CONVERT([varchar](27),sysutcdatetime(),126)+'Z'")
    {
        return crate::graphql::orm::dialect::implicit_timestamp_defaults(DatabaseBackend::Mssql)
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
pub(super) fn postgres_text_default_literal(default: &str) -> Option<String> {
    let expression = crate::graphql::orm::dialect::canonicalize_column_default_expression(default);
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

pub(super) fn check_constraints_equivalent(
    current: &[crate::graphql::orm::core::CheckConstraintModel],
    target: &[crate::graphql::orm::core::CheckConstraintModel],
) -> bool {
    let canonical = |constraints: &[crate::graphql::orm::core::CheckConstraintModel]| {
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

pub(in crate::graphql::orm) fn column_changed_for_backend(
    backend: DatabaseBackend,
    before: &ColumnModel,
    after: &ColumnModel,
) -> bool {
    column_changed_with(backend, before, after, DefaultEquivalence::Pinned8e1)
}

pub(in crate::graphql::orm) fn column_changed_with(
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
        && let Some((epoch, text)) =
            crate::graphql::orm::dialect::implicit_timestamp_defaults(backend)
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
        && let Some(equal) = crate::graphql::orm::default_equivalence::postgres_typed_defaults_equal(
            &after.sql_type,
            live,
            target,
        )
    {
        return !equal;
    }
    true
}

pub(super) fn order_tables_by_foreign_keys<'a>(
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

pub(super) fn unique_identifier(name: &str) -> (String, bool) {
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

pub(super) fn canonical_unique_key(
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
/// [`SchemaManager::plan_owned_migration`](crate::graphql::orm::SchemaManager::plan_owned_migration)
/// followed by the separate, guarded
/// [`SchemaManager::apply_owned_migration`](crate::graphql::orm::SchemaManager::apply_owned_migration)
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
            crate::graphql::orm::core::PlanSettings::default_settings(),
        )
        .expect("a structural diff only lists proposed steps")
        .into_iter()
        .map(|step| step.into_legacy(current, target))
        .collect(),
    }
}
/// Reject a declared index that conflicts with a live index we cannot replace.
#[cfg(any(feature = "sqlite", feature = "owned-planning-replay"))]
pub(in crate::graphql::orm) fn diff_schema_views_with(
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
        crate::graphql::orm::core::PlanSettings::default_settings(),
    )
}

pub(in crate::graphql::orm) fn diff_schema_views_with_settings(
    backend: DatabaseBackend,
    current: &SchemaRef<'_>,
    target: &SchemaRef<'_>,
    equivalence: DefaultEquivalence,
    settings: crate::graphql::orm::core::PlanSettings<'_>,
) -> crate::Result<Vec<OwnedMigrationStep>> {
    diff_schema_steps(backend, current, target, equivalence, true, settings)
}

pub(in crate::graphql::orm) fn opaque_index_mismatch_message(table: &str, name: &str) -> String {
    format!("Index {table}.{name} has opaque catalog metadata and differs from the declaration")
}

/// Project a successfully planned stage, keeping opaque indexes on retained tables.
pub(in crate::graphql::orm) fn schema_after_stage(
    current: &SchemaModel,
    target: &SchemaModel,
) -> SchemaModel {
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
    settings: crate::graphql::orm::core::PlanSettings<'_>,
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
