use crate::graphql::orm::core::{
    ColumnModel, ForeignKeyColumnPairModel, ForeignKeyModel, IndexMethod, RlsOperation,
    SchemaModel, SpatialColumnDef, SpatialGeometryType,
};
use crate::graphql::orm::dialect::{DatabaseBackend, SqlDialect};
use crate::graphql::orm::owned_schema::{
    IndexModel, IndexPredicateModel, OwnedSchemaModel, OwnedTableModel,
};
use crate::graphql::orm::query::PoolProvider;
use crate::graphql::orm::rls::{
    LiveRlsEnforcement, LiveRlsPolicy, LiveRlsTable, LiveRlsTarget, RlsTableProbe,
};
use crate::graphql::orm::{IntrospectionBackend, RlsIntrospectionBackend};
use sqlx::Row;

use super::catalog_shared::{
    StructuralSqlToken, attach_search_indexes, parse_closed_set_index_predicate,
    parse_search_index_config, structural_ident, tokenize_structural_sql,
};
use super::classify_postgres_unique_constraints;
use super::is_internal_graphql_orm_table;
use super::render::{append_only_name, postgres_sql_string_literal};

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

pub(super) fn postgres_retention_function_body_matches(body: &str, expected_table: &str) -> bool {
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

/// Read the live PostgreSQL schema behind `provider` into a legacy
/// [`SchemaModel`]. The ORM's internal `__graphql_orm_*` tables are left out.
/// Acquires one pool connection and only reads the catalog; propagates the
/// database error if the connection or any catalog query fails.
pub async fn introspect_postgres_schema(
    provider: &impl PoolProvider<crate::graphql::orm::PostgresBackend>,
) -> crate::Result<SchemaModel> {
    introspect_owned_postgres_schema(provider)
        .await
        .map(OwnedSchemaModel::into_legacy)
}
pub(in crate::graphql::orm) async fn introspect_owned_postgres_schema(
    provider: &impl PoolProvider<crate::graphql::orm::PostgresBackend>,
) -> crate::Result<OwnedSchemaModel> {
    #[cfg(all(test, feature = "owned-planning-replay"))]
    crate::graphql::orm::runtime_migration::REPLAY_OBSERVATIONS
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);

    let mut connection = provider.pool().acquire().await?;
    introspect_owned_postgres_connection(&mut connection).await
}
pub(in crate::graphql::orm) async fn introspect_owned_postgres_connection(
    connection: &mut sqlx::PgConnection,
) -> crate::Result<OwnedSchemaModel> {
    introspect_owned_postgres_connection_with_internal(connection, false).await
}
/// Reads the owned catalog. Default text is deparsed under the session's
/// `standard_conforming_strings`, read in the same round trip as the schema
/// name, and normalized to a setting-independent spelling, so plans do not
/// depend on that setting. Introspection is a pure read: it sets nothing.
pub(in crate::graphql::orm) async fn introspect_owned_postgres_connection_with_internal(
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
pub(in crate::graphql::orm) async fn introspect_owned_postgres_connection_including(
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
        let reported = crate::graphql::orm::dialect::postgres_reported_relation_name(&table_name);
        relations.push((reported, schema_name.clone(), table_name));
    }
    let mut reported_relations = std::collections::BTreeSet::new();
    for declared in declared_tables {
        let parts = crate::graphql::orm::dialect::postgres_resolved_identifier_parts(declared);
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
                            crate::graphql::orm::default_equivalence::postgres_session_independent_literals(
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
                        crate::graphql::orm::core::IndexDirection::Desc
                    } else {
                        crate::graphql::orm::core::IndexDirection::Asc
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
                                crate::graphql::orm::dialect::postgres_reported_relation_name(
                                    &target_table,
                                )
                            }
                            None => format!(
                                "{}.{}",
                                // The schema is always delimited, so no raw schema
                                // name can move the separator into a component.
                                DatabaseBackend::Postgres.delimit_raw_identifier(&target_schema),
                                crate::graphql::orm::dialect::postgres_reported_relation_name(
                                    &target_table
                                )
                            ),
                        }
                    },
                    is_multiple: false,
                    on_delete: match row.try_get::<String, _>("delete_rule")?.as_str() {
                        "CASCADE" => crate::graphql::orm::core::DeletePolicy::Cascade,
                        "SET NULL" => crate::graphql::orm::core::DeletePolicy::SetNull,
                        _ => crate::graphql::orm::core::DeletePolicy::Restrict,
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
                Ok(crate::graphql::orm::core::CheckConstraintModel {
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
    .bind(crate::graphql::orm::search_metadata_table_name())
    .fetch_one(&mut *connection)
    .await?
    .try_get::<bool, _>("exists")?;
    if metadata_exists {
        // The table the existence check found, not whatever the path
        // resolves the bare name to first.
        let rows = sqlx::query(&format!(
            "SELECT config_json::pg_catalog.text AS config_json FROM {}.{} ORDER BY entity_name",
            DatabaseBackend::Postgres.delimit_raw_identifier(&schema_name),
            DatabaseBackend::Postgres
                .quote_identifier(crate::graphql::orm::search_metadata_table_name()),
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

impl IntrospectionBackend for crate::graphql::orm::PostgresBackend {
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

impl RlsIntrospectionBackend for crate::graphql::orm::PostgresBackend {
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
pub(in crate::graphql::orm) async fn pin_catalog_search_path(
    conn: &mut sqlx::PgConnection,
) -> crate::Result<()> {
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
pub(in crate::graphql::orm) const POSTGRES_INDEX_USES_ONLY_CATALOG_OBJECTS: &str = "(NOT EXISTS (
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
pub(in crate::graphql::orm) const POSTGRES_INDEX_HAS_UNMODELED_KEY_OPTIONS: &str = "(EXISTS (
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
async fn postgres_rls_enforcement(
    conn: &mut sqlx::PgConnection,
) -> crate::Result<LiveRlsEnforcement> {
    use sqlx::postgres::types::Oid;

    // The journal is resolved as the ORM resolves it, through the
    // connection's search_path.
    let journal_regclass = format!("\"{}\"", crate::graphql::orm::rls::CHANGE_LOG_TABLE);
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
                &crate::graphql::orm::rls::change_journal_orm_path(&declared_table),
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
    .bind(crate::graphql::orm::rls::SEARCH_DELETE_TRIGGER)
    .bind(crate::graphql::orm::rls::SEARCH_DELETE_FUNCTION)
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
            crate::graphql::orm::rls::change_journal_table_key(
                &row.try_get::<String, _>("schema_name")?,
                &row.try_get::<String, _>("table_name")?,
            ),
            crate::graphql::orm::rls::LiveSearchDeleteTrigger {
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
    .bind(crate::graphql::orm::rls::SEARCH_DELETE_FUNCTION)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(row) = function {
        live.search_delete_function = Some(crate::graphql::orm::rls::LiveSearchDeleteFunction {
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
    .bind(crate::graphql::orm::rls::CHANGE_JOURNAL_TRIGGER)
    .bind(crate::graphql::orm::rls::CHANGE_JOURNAL_FUNCTION)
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
                .bind(crate::graphql::orm::rls::CHANGE_LOG_TABLE)
                .bind(function_owner)
                .fetch_one(&mut *conn)
                .await?
            }
            None => false,
        };
        let relation_schema: String = row.try_get("schema_name")?;
        let relation_name: String = row.try_get("table_name")?;
        live.change_journal_triggers.insert(
            crate::graphql::orm::rls::change_journal_table_key(&relation_schema, &relation_name),
            crate::graphql::orm::rls::LiveChangeJournalTrigger {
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
    .bind(crate::graphql::orm::rls::CHANGE_JOURNAL_FUNCTION)
    .fetch_all(&mut *conn)
    .await?;
    for row in recorder_triggers {
        live.change_journal_recorder_triggers.push((
            crate::graphql::orm::rls::change_journal_table_key(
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
            live.change_journal_table = Some(crate::graphql::orm::rls::LiveChangeJournalTable {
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
        .bind(crate::graphql::orm::rls::CHANGE_JOURNAL_FUNCTION)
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
                .push(crate::graphql::orm::rls::LiveChangeJournalBinding {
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
    .bind(crate::graphql::orm::rls::CHANGE_JOURNAL_FUNCTION)
    .fetch_all(&mut *conn)
    .await?;
    let journal_function = sqlx::query(
        "SELECT p.prosrc AS body, p.prosecdef AS security_definer,
                COALESCE(p.proconfig, ARRAY[]::pg_catalog.text[]) AS config
         FROM pg_catalog.pg_proc p
         JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
         WHERE n.nspname = 'graphql_orm' AND p.proname = $1 AND p.pronargs = 0",
    )
    .bind(crate::graphql::orm::rls::CHANGE_JOURNAL_FUNCTION)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(row) = journal_function {
        live.change_journal_function = Some(crate::graphql::orm::rls::LiveChangeJournalFunction {
            body: row.try_get("body")?,
            config: row.try_get("config")?,
            security_definer: row.try_get("security_definer")?,
        });
    }
    for row in sqlx::query(crate::graphql::orm::rls::change_journal_cascade_catalog_query())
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
    .bind(crate::graphql::orm::rls::CHANGE_JOURNAL_TRUNCATE_FUNCTION)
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
    .bind(crate::graphql::orm::rls::CHANGE_JOURNAL_TRUNCATE_TRIGGER)
    .bind(crate::graphql::orm::rls::CHANGE_JOURNAL_TRUNCATE_TRIGGER_TYPE)
    .bind(crate::graphql::orm::rls::CHANGE_JOURNAL_TRUNCATE_FUNCTION)
    .fetch_all(&mut *conn)
    .await?;
    for row in truncate_guards {
        live.change_journal_truncate_guards.insert(
            crate::graphql::orm::rls::change_journal_table_key(
                &row.try_get::<String, _>("schema_name")?,
                &row.try_get::<String, _>("table_name")?,
            ),
        );
    }
    Ok(live)
}

/// Trigger arguments from `pg_trigger.tgargs`, which stores each one
/// NUL-terminated.
fn trigger_arguments(raw: &[u8], argument_count: i32) -> Vec<String> {
    raw.split(|byte| *byte == 0)
        .take(usize::try_from(argument_count).unwrap_or(0))
        .map(|argument| String::from_utf8_lossy(argument).into_owned())
        .collect()
}

/// Read the live RLS state of `probes` and the RLS helper functions.
async fn postgres_rls_target(
    conn: &mut sqlx::PgConnection,
    probes: &[RlsTableProbe],
) -> crate::Result<LiveRlsTarget> {
    use crate::graphql::orm::rls::{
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
                    let predicate = crate::graphql::orm::rls::render_search_document_predicate_on(
                        &base_sql, search,
                    );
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

    let names = crate::graphql::orm::rls::RLS_HELPER_FUNCTIONS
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

#[cfg(test)]
mod postgres_unique_constraint_tests {
    use super::super::classify_postgres_unique_constraints;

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

#[cfg(test)]
mod catalog_read_cancellation_tests {
    use super::super::owned_postgres_support::OwnedPostgres;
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
