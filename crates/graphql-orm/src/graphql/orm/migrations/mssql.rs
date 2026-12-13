use crate::graphql::orm::core::{ColumnModel, SchemaModel, SqlValue};
use crate::graphql::orm::dialect::DatabaseBackend;
use crate::graphql::orm::owned_schema::{IndexModel, IndexPredicateModel};
use crate::graphql::orm::query::PoolProvider;
use crate::graphql::orm::{IntrospectionBackend, OrmBackend, RlsIntrospectionBackend, TableModel};

use super::classify_postgres_unique_constraints;
use super::is_internal_graphql_orm_table;
use super::preflight::MSSQL_BIN2_TYPE_SUFFIX;
use super::render::{
    mssql_append_only_body, mssql_append_only_identifiers, mssql_filter_positions,
    mssql_has_line_continuation,
};

/// Read the live SQL Server schema behind `provider` into a legacy
/// [`SchemaModel`]. Covers base tables outside the `sys` and
/// `INFORMATION_SCHEMA` schemas; the ORM's internal `__graphql_orm_*` tables are
/// left out. Only reads the catalog; propagates the database error if any
/// catalog query fails.
pub async fn introspect_mssql_schema(
    provider: &impl PoolProvider<crate::graphql::orm::MssqlBackend>,
) -> crate::Result<SchemaModel> {
    let pool = provider.pool();
    let table_rows = crate::graphql::orm::MssqlBackend::fetch_rows(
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
        let schema_name = crate::graphql::orm::MssqlBackend::try_get_string(&row, "table_schema")?;
        let raw_table_name = crate::graphql::orm::MssqlBackend::try_get_string(&row, "table_name")?;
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

        let column_rows = crate::graphql::orm::MssqlBackend::fetch_rows(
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

        let primary_key_rows = crate::graphql::orm::MssqlBackend::fetch_rows(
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
                crate::graphql::orm::MssqlBackend::try_get_string(&row, "column_name")
                    .map(|column| DatabaseBackend::Mssql.delimit_raw_identifier(&column))
            })
            .collect::<Result<Vec<_>, _>>()?;
        // A table without a primary key reports none, not an invented `[id]`.
        let primary_key = primary_keys.first().cloned().unwrap_or_default();

        let unique_rows = crate::graphql::orm::MssqlBackend::fetch_rows(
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
                    crate::graphql::orm::MssqlBackend::try_get_string(&row, "constraint_name")?,
                    DatabaseBackend::Mssql.delimit_raw_identifier(
                        &crate::graphql::orm::MssqlBackend::try_get_string(&row, "column_name")?,
                    ),
                    row.try_get::<i64, _>("key_ordinal")?,
                ))
            })
            .collect::<crate::Result<Vec<_>>>()?;
        let (unique_columns, composite_unique_indexes) =
            classify_postgres_unique_constraints(unique_members);

        let foreign_key_rows = crate::graphql::orm::MssqlBackend::fetch_rows(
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
        let mut foreign_keys: Vec<crate::graphql::orm::core::ForeignKeyModel> = Vec::new();
        for row in foreign_key_rows {
            // Names are kept in the declared-name convention the renderers
            // read, so a constraint literally named `[fk]` drops as itself.
            let constraint_name = DatabaseBackend::Mssql.raw_name_in_declared_form(
                &crate::graphql::orm::MssqlBackend::try_get_string(&row, "constraint_name")?,
            );
            let pair = crate::graphql::orm::core::ForeignKeyColumnPairModel {
                source_column: DatabaseBackend::Mssql.delimit_raw_identifier(
                    &crate::graphql::orm::MssqlBackend::try_get_string(&row, "source_column")?,
                ),
                target_column: DatabaseBackend::Mssql.delimit_raw_identifier(
                    &crate::graphql::orm::MssqlBackend::try_get_string(&row, "target_column")?,
                ),
            };
            match foreign_keys.last_mut() {
                Some(last) if last.constraint_name.as_deref() == Some(&constraint_name) => {
                    last.column_pairs.push(pair);
                }
                _ => foreign_keys.push(crate::graphql::orm::core::ForeignKeyModel {
                    constraint_name: Some(constraint_name),
                    column_pairs: vec![pair],
                    target_table: format!(
                        "{}.{}",
                        DatabaseBackend::Mssql.delimit_raw_identifier(
                            &crate::graphql::orm::MssqlBackend::try_get_string(
                                &row,
                                "target_schema"
                            )?
                        ),
                        DatabaseBackend::Mssql.delimit_raw_identifier(
                            &crate::graphql::orm::MssqlBackend::try_get_string(
                                &row,
                                "target_table"
                            )?
                        )
                    ),
                    is_multiple: false,
                    // 0 is NO ACTION, SQL Server's spelling of a refused delete.
                    on_delete: match row.try_get::<i64, _>("delete_action")? {
                        1 => crate::graphql::orm::core::DeletePolicy::Cascade,
                        2 => crate::graphql::orm::core::DeletePolicy::SetNull,
                        _ => crate::graphql::orm::core::DeletePolicy::Restrict,
                    },
                }),
            }
        }

        let columns = column_rows
            .into_iter()
            .map(|row| {
                let raw_name =
                    crate::graphql::orm::MssqlBackend::try_get_string(&row, "column_name")?;
                let name = DatabaseBackend::Mssql.delimit_raw_identifier(&raw_name);
                let mut sql_type =
                    crate::graphql::orm::MssqlBackend::try_get_string(&row, "data_type")?;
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
                    nullable: crate::graphql::orm::MssqlBackend::try_get_string(
                        &row,
                        "is_nullable",
                    )? == "YES",
                    default: row.try_get::<Option<String>, _>("column_default")?,
                })
            })
            .collect::<crate::Result<Vec<_>>>()?;

        let indexes = introspect_mssql_indexes(pool, &table_path).await?;

        let (trigger_name, trigger_table) = mssql_append_only_identifiers(&table_path)
            .expect("catalog tables have a schema and table component");
        let trigger_rows = crate::graphql::orm::MssqlBackend::fetch_rows(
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
                .map(crate::graphql::orm::owned_schema::IndexModel::into_legacy)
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
async fn introspect_mssql_indexes(
    pool: &<crate::graphql::orm::MssqlBackend as OrmBackend>::Pool,
    table_path: &str,
) -> crate::Result<Vec<crate::graphql::orm::owned_schema::IndexModel>> {
    let rows = crate::graphql::orm::MssqlBackend::fetch_rows(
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
        let name = DatabaseBackend::Mssql.raw_name_in_declared_form(
            &crate::graphql::orm::MssqlBackend::try_get_string(&row, "index_name")?,
        );
        let column = DatabaseBackend::Mssql.raw_name_in_declared_form(
            &crate::graphql::orm::MssqlBackend::try_get_string(&row, "column_name")?,
        );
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
                    crate::graphql::orm::core::IndexDirection::Desc
                } else {
                    crate::graphql::orm::core::IndexDirection::Asc
                });
        }
    }
    Ok(indexes
        .into_iter()
        .map(|(mut index, has_filter, definition)| {
            if !index
                .column_directions
                .contains(&crate::graphql::orm::core::IndexDirection::Desc)
            {
                index.column_directions.clear();
            }
            index.predicate = mssql_catalog_index_predicate(has_filter, definition);
            index
        })
        .collect())
}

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
fn mssql_index_predicate(filter: impl Into<String>) -> IndexPredicateModel {
    let filter = filter.into();
    parse_mssql_in_filter(&filter)
        .map(|mut predicate| {
            predicate.column = DatabaseBackend::Mssql.raw_name_in_declared_form(&predicate.column);
            predicate
        })
        .unwrap_or_else(|| IndexPredicateModel::opaque(Some(filter)))
}

fn parse_mssql_in_filter(
    filter: &str,
) -> Option<crate::graphql::orm::owned_schema::IndexPredicateModel> {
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
        return Some(crate::graphql::orm::owned_schema::IndexPredicateModel {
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
        return Some(crate::graphql::orm::owned_schema::IndexPredicateModel {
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
    Some(crate::graphql::orm::owned_schema::IndexPredicateModel {
        column: column?,
        values,
    })
}

/// Split `text` on top-level separators outside quoted tokens.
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

impl IntrospectionBackend for crate::graphql::orm::MssqlBackend {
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

impl RlsIntrospectionBackend for crate::graphql::orm::MssqlBackend {}

#[cfg(test)]
mod mssql_index_predicate_tests {
    use super::super::render::{
        INVALID_MSSQL_FILTER_SQL, InvalidMssqlIndexPredicate, render_migration_step,
        render_mssql_alter_column, try_render_migration_step,
    };
    use super::{mssql_catalog_index_predicate, mssql_index_predicate};
    use crate::graphql::orm::IndexDef;
    use crate::graphql::orm::core::{ColumnModel, MigrationStep};
    use crate::graphql::orm::dialect::DatabaseBackend;
    use crate::graphql::orm::owned_schema::IndexModel;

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
            let sql = render_mssql_alter_column("dbo.items", &before, &before);
            assert!(sql.contains(&format!("c.name = N''{raw}''")), "{sql}");
        }

        fn graphql_orm_column(name: &str) -> ColumnModel {
            ColumnModel {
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

/// The unique-index duplicate preflight on SQL Server. No public apply path
/// reaches it there yet (SQL Server has no `MigrationBackend`), so these
/// tests call it directly, on a disposable SQL Server they own.
#[cfg(test)]
mod mssql_unique_preflight_tests {
    use super::super::preflight::unique_index_duplicates;
    use crate::db::mssql::owned_mssql::{OwnedSqlServer, execute_batch};
    use crate::graphql::orm::core::MigrationStep;
    use crate::graphql::orm::owned_schema::StepRef;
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
