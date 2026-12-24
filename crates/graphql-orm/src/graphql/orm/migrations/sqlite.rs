use crate::graphql::orm::core::{
    ColumnModel, ForeignKeyColumnPairModel, ForeignKeyModel, IndexMethod, SchemaModel,
};
use crate::graphql::orm::dialect::DatabaseBackend;
use crate::graphql::orm::owned_schema::{
    IndexModel, IndexPredicateModel, OwnedSchemaModel, OwnedTableModel,
};
use crate::graphql::orm::query::PoolProvider;
use crate::graphql::orm::{IntrospectionBackend, RlsIntrospectionBackend};
use sqlx::Row;

use super::catalog_shared::{
    StructuralSqlToken, attach_search_indexes, parse_closed_set_index_predicate,
    parse_search_index_config, structural_ident, tokenize_structural_sql,
};
use super::is_internal_graphql_orm_table;
use super::render::{append_only_name, sql_string_literal};
use super::sqlite_unique_rebuild;

fn parse_sqlite_check_constraints(
    create_sql: &str,
) -> crate::Result<Vec<crate::graphql::orm::core::CheckConstraintModel>> {
    let ts = sqlite_unique_rebuild::tokens(create_sql).map_err(|_| {
        sqlx::Error::Protocol("SQLite CREATE TABLE DDL could not be tokenized".to_string())
    })?;
    let Some(open_table) = ts
        .iter()
        .position(|t| sqlite_unique_rebuild::punctuation(create_sql, t, "("))
    else {
        return Ok(Vec::new());
    };
    let mut constraints = Vec::new();
    let mut depth = 1usize;
    let mut clause_start = open_table + 1;
    let mut i = open_table + 1;
    while i < ts.len() {
        if sqlite_unique_rebuild::punctuation(create_sql, &ts[i], "(") {
            depth += 1;
            i += 1;
            continue;
        }
        if sqlite_unique_rebuild::punctuation(create_sql, &ts[i], ")") {
            depth = depth.checked_sub(1).ok_or_else(|| {
                sqlx::Error::Protocol(
                    "SQLite CHECK constraint has unbalanced parentheses".to_string(),
                )
            })?;
            if depth == 0 {
                break;
            }
            i += 1;
            continue;
        }
        if depth == 1 && sqlite_unique_rebuild::punctuation(create_sql, &ts[i], ",") {
            clause_start = i + 1;
            i += 1;
            continue;
        }
        if depth == 1 && ts[i].keyword("check") {
            let Some(open_expr) = ts.get(i + 1) else {
                return Err(sqlx::Error::Protocol(
                    "SQLite CHECK constraint is missing its expression".to_string(),
                ));
            };
            if !sqlite_unique_rebuild::punctuation(create_sql, open_expr, "(") {
                return Err(sqlx::Error::Protocol(
                    "SQLite CHECK constraint is missing its expression".to_string(),
                ));
            }
            let mut expr_depth = 1usize;
            let mut j = i + 2;
            let mut close_expr = None;
            while j < ts.len() {
                if sqlite_unique_rebuild::punctuation(create_sql, &ts[j], "(") {
                    expr_depth += 1;
                } else if sqlite_unique_rebuild::punctuation(create_sql, &ts[j], ")") {
                    expr_depth -= 1;
                    if expr_depth == 0 {
                        close_expr = Some(j);
                        break;
                    }
                }
                j += 1;
            }
            let close_expr = close_expr.ok_or_else(|| {
                sqlx::Error::Protocol(
                    "SQLite CHECK constraint has an unterminated expression".to_string(),
                )
            })?;
            let name = if i >= clause_start + 2
                && ts[i - 2].keyword("constraint")
                && let Some(ident) = ts[i - 1].ident.as_ref()
            {
                ident.clone()
            } else {
                format!("__sqlite_unnamed_check_{}", constraints.len())
            };
            let raw_expr = &create_sql[open_expr.span.end..ts[close_expr].span.start];
            let last_inner_end = if close_expr > i + 2 {
                ts[close_expr - 1].span.end
            } else {
                open_expr.span.end
            };
            let trailing = &create_sql[last_inner_end..ts[close_expr].span.start];
            let mut expression = raw_expr.trim().to_string();
            if ends_with_sqlite_line_comment(trailing.trim_end()) {
                expression.push('\n');
            }
            constraints.push(crate::graphql::orm::core::CheckConstraintModel { name, expression });
            i = close_expr + 1;
            continue;
        }
        i += 1;
    }
    constraints.sort();
    Ok(constraints)
}

fn ends_with_sqlite_line_comment(tail: &str) -> bool {
    let b = tail.as_bytes();
    let mut i = 0usize;
    let mut in_line_comment = false;
    while i < b.len() {
        if in_line_comment {
            if b[i] == b'\n' {
                in_line_comment = false;
            }
            i += 1;
            continue;
        }
        if b[i..].starts_with(b"--") {
            in_line_comment = true;
            i += 2;
            continue;
        }
        if b[i..].starts_with(b"/*") {
            i += 2;
            while i + 1 < b.len() && &b[i..i + 2] != b"*/" {
                i += 1;
            }
            i = (i + 2).min(b.len());
            continue;
        }
        i += 1;
    }
    in_line_comment
}

pub(in crate::graphql::orm) fn sqlite_append_only_trigger_matches(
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

pub(in crate::graphql::orm) fn sqlite_retention_delete_trigger_matches(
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

/// Whether the shared retention context is the ORM's own: a table with its one
/// column, no committed marker, and no trigger or index attached.
///
/// Reads `main` only. A TEMP object with the name is private to this connection,
/// and the enforcement triggers never read it.
pub(in crate::graphql::orm) async fn sqlite_retention_context_is_valid(
    connection: &mut sqlx::SqliteConnection,
) -> crate::Result<bool> {
    let ddl: Option<String> = sqlx::query_scalar(
        "SELECT sql FROM main.sqlite_master WHERE type = 'table' AND name = '__graphql_orm_retention_context'",
    )
    .fetch_optional(&mut *connection)
    .await?;
    let Some(ddl) = ddl else { return Ok(false) };
    // table_info does not report constraints that could reject a purge marker.
    let Ok(tokens) = sqlite_unique_rebuild::tokens(&ddl) else {
        return Ok(false);
    };
    if tokens
        .iter()
        .any(|t| t.keyword("check") || t.keyword("references"))
    {
        return Ok(false);
    }
    // The index of the primary key itself has no SQL.
    let attached: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM main.sqlite_master WHERE type IN ('trigger', 'index') AND sql IS NOT NULL AND tbl_name = '__graphql_orm_retention_context' COLLATE NOCASE)",
    )
    .fetch_one(&mut *connection)
    .await?;
    if attached {
        return Ok(false);
    }
    let columns = sqlx::query("PRAGMA main.table_info(__graphql_orm_retention_context)")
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
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM main.__graphql_orm_retention_context")
        .fetch_one(&mut *connection)
        .await?;
    Ok(valid_column && rows == 0)
}

/// Handle the ORM directive inside the migration's writer transaction. Check
/// the actual owner immediately before dropping each trigger, including when
/// a preceding step in this same migration created it. Never touch temp.
pub(in crate::graphql::orm) async fn apply_sqlite_append_only_drop(
    connection: &mut sqlx::SqliteConnection,
    statement: &str,
) -> crate::Result<bool> {
    let Some(body) = statement.strip_prefix(super::render::SQLITE_DROP_APPEND_ONLY_PREFIX) else {
        return Ok(false);
    };
    let invalid = || sqlx::Error::Protocol("invalid SQLite append-only trigger directive".into());
    let literal = body
        .trim_end_matches(';')
        .strip_suffix(')')
        .ok_or_else(invalid)?;
    let table = literal
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .ok_or_else(invalid)?
        .replace("''", "'");
    if sql_string_literal(&table) != literal || table.is_empty() {
        return Err(invalid());
    }
    let base = append_only_name(&table);
    for event in ["update", "delete"] {
        let name = format!("{base}_{event}");
        let owner: Option<String> = sqlx::query_scalar(
            "SELECT tbl_name FROM main.sqlite_master WHERE type='trigger' AND name=? COLLATE NOCASE"
        ).bind(&name).fetch_optional(&mut *connection).await?;
        if let Some(owner) = owner {
            if !owner.eq_ignore_ascii_case(&table) {
                return Err(sqlx::Error::Protocol(format!(
                    "trigger {name} belongs to another table; nothing was changed"
                )));
            }
            // The name consists only of the fixed prefix, ASCII alphanumerics and underscores.
            sqlx::query(&format!("DROP TRIGGER main.{name}"))
                .execute(&mut *connection)
                .await?;
        }
    }
    Ok(true)
}

/// Check, before a migration commits, that the append-only triggers its
/// `statements` create really protect their tables. Catches what SQLite accepts
/// without an error.
pub(in crate::graphql::orm) async fn check_sqlite_append_only_outcome<S: AsRef<str>>(
    connection: &mut sqlx::SqliteConnection,
    statements: &[S],
) -> crate::Result<()> {
    let any = |text: &str| statements.iter().any(|sql| sql.as_ref().contains(text));
    if any("FROM __graphql_orm_retention_context WHERE table_name = ")
        && !sqlite_retention_context_is_valid(&mut *connection).await?
    {
        return Err(sqlx::Error::Protocol(
            "__graphql_orm_retention_context is not the empty table the ORM creates, so tables with retention_purge would not be protected; nothing was changed".into(),
        ));
    }
    if any("TRIGGER graphql_orm_append_only_") {
        // A TEMP table hides the real one, and SQLite then attaches the trigger
        // to the TEMP table.
        // TEMP triggers have their own namespace. A same-named trigger there
        // is harmless only when main received the intended definition. Merely
        // finding that name in main could instead be a different table's trigger.
        let temporary: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT t.name, m.sql FROM temp.sqlite_master t
             LEFT JOIN main.sqlite_master m ON m.type='trigger' AND m.name=t.name COLLATE NOCASE
             WHERE t.type='trigger' ORDER BY t.rowid",
        )
        .fetch_all(&mut *connection)
        .await?;
        for (name, main_sql) in temporary {
            let prefix = format!("CREATE TRIGGER {name} ");
            if !statements.iter().any(|sql| {
                let sql = sql.as_ref().trim().trim_end_matches(';');
                sql.starts_with(&prefix) && main_sql.as_deref() != Some(sql)
            }) {
                continue;
            }
            return Err(sqlx::Error::Protocol(format!(
                "trigger {name} was created on a TEMP table of this connection, so the real table would not be protected; nothing was changed"
            )));
        }
    }
    Ok(())
}

/// Read the live SQLite schema behind `provider` into a legacy [`SchemaModel`].
/// SQLite's own `sqlite_*` tables, the ORM's internal `__graphql_orm_*` tables and
/// `spatial_ref_sys` are left out. Propagates the database error if reading the
/// catalog fails.
pub async fn introspect_sqlite_schema(
    provider: &impl PoolProvider<crate::graphql::orm::SqliteBackend>,
) -> crate::Result<SchemaModel> {
    introspect_owned_sqlite_schema(provider)
        .await
        .map(OwnedSchemaModel::into_legacy)
}
pub(in crate::graphql::orm) async fn introspect_owned_sqlite_schema(
    provider: &impl PoolProvider<crate::graphql::orm::SqliteBackend>,
) -> crate::Result<OwnedSchemaModel> {
    #[cfg(all(test, feature = "owned-planning-replay"))]
    crate::graphql::orm::runtime_migration::REPLAY_OBSERVATIONS
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);

    crate::graphql::orm::sqlite_write_lease::with_connection(
        provider.pool(),
        introspect_owned_sqlite_connection,
    )
    .await
}
pub(in crate::graphql::orm) async fn introspect_owned_sqlite_connection(
    connection: &mut sqlx::SqliteConnection,
) -> crate::Result<OwnedSchemaModel> {
    introspect_owned_sqlite_connection_with_internal(connection, false).await
}
pub(in crate::graphql::orm) async fn introspect_owned_sqlite_connection_with_internal(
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
                    .map(|value| {
                        crate::graphql::orm::dialect::canonicalize_column_default_expression(&value)
                    });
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
                    crate::graphql::orm::core::IndexDirection::Desc
                } else {
                    crate::graphql::orm::core::IndexDirection::Asc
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
                    "CASCADE" => crate::graphql::orm::core::DeletePolicy::Cascade,
                    "SET NULL" => crate::graphql::orm::core::DeletePolicy::SetNull,
                    _ => crate::graphql::orm::core::DeletePolicy::Restrict,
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

impl IntrospectionBackend for crate::graphql::orm::SqliteBackend {
    async fn introspect_schema(pool: &Self::Pool) -> crate::Result<SchemaModel> {
        introspect_sqlite_schema(pool).await
    }
}

impl RlsIntrospectionBackend for crate::graphql::orm::SqliteBackend {
    async fn probe_row_security(
        _pool: &Self::Pool,
        paths: &[String],
    ) -> crate::Result<Vec<Option<bool>>> {
        Ok(vec![Some(false); paths.len()])
    }
}

#[cfg(test)]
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

    #[test]
    fn inline_named_multi_and_commented_checks_parse_accurately() {
        let checks = super::parse_sqlite_check_constraints(
            r#"CREATE TABLE items (
                id TEXT PRIMARY KEY NOT NULL,
                a INTEGER CONSTRAINT nn_a NOT NULL CHECK (a >= 0),
                b INTEGER CONSTRAINT ck_b_min CHECK (b >= 0) CHECK (b <= 100),
                c TEXT CONSTRAINT "my ""check""" CHECK (c <> 'a, b' /* ) */ AND [c)] IS NOT NULL -- )
                )
            )"#,
        )
        .unwrap();
        assert_eq!(checks.len(), 4);
        assert!(
            checks
                .iter()
                .any(|c| c.name.starts_with("__sqlite_unnamed_check_") && c.expression == "a >= 0"),
            "NOT NULL constraint name must not leak onto subsequent unnamed CHECK: {checks:?}"
        );
        assert!(
            checks
                .iter()
                .any(|c| c.name == "ck_b_min" && c.expression == "b >= 0"),
            "{checks:?}"
        );
        assert!(
            checks.iter().any(
                |c| c.name.starts_with("__sqlite_unnamed_check_") && c.expression == "b <= 100"
            ),
            "earlier named inline CHECK must not leak onto subsequent unnamed CHECK: {checks:?}"
        );
        assert!(
            checks
                .iter()
                .any(|c| { c.name == "my \"check\"" && c.expression.contains("[c)] IS NOT NULL") }),
            "quoted constraint name and commented/bracketed CHECK expression must parse intact: {checks:?}"
        );
    }
}
