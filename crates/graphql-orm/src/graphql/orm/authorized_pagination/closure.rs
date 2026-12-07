use super::super::dialect::{SqlToken, SqlTokenKind};
use super::super::*;
use super::budget::ReadPredicateQuantifier;
use super::invalid;
use super::policy_sql::{ROW_ALIASES, Scope, delimited_name, sql_tokens};
use super::row_sql::{Policy, READ_PREDICATE_ROW, RowBoundSql};

/// The three-valued structure of a predicate whose admitting SQL does not
/// carry it. A relation's `EXISTS` answers FALSE where the relation is
/// UNKNOWN, so its FALSE rows have a rendering of their own (see
/// [`Negation`]). A closure needs the target's truth for every row it
/// reaches. From this structure it renders that truth as one number per
/// row, so the target, and every walk inside it, is written once.
#[derive(Clone, Debug)]
pub(super) enum Logic {
    /// SQL that is three-valued as written.
    Sql(Policy),
    /// TRUE and FALSE exchanged; UNKNOWN stays UNKNOWN.
    Not(Box<Logic>),
    And(Vec<Logic>),
    Or(Vec<Logic>),
    /// [`ReadPredicate::related`].
    Relation(Box<RelationLogic>),
}

/// A relation as [`Logic`]: UNKNOWN when a source key is NULL, otherwise the
/// greatest truth of `target` among the related rows, and FALSE when there
/// is none.
#[derive(Clone, Debug)]
pub(super) struct RelationLogic {
    /// The rendered target table.
    pub(super) table: String,
    /// `(target key, source key)` pairs, each one quoted column.
    pub(super) keys: Vec<(String, String)>,
    /// `<source key> IS NOT NULL` for every key column.
    pub(super) present_keys: RowBoundSql,
    pub(super) target: Logic,
    /// The declared source and target tables, whose names no alias reuses.
    pub(super) tables: [&'static str; 2],
}

impl Logic {
    pub(super) fn not(self) -> Self {
        match self {
            Self::Not(inner) => *inner,
            logic => Self::Not(Box::new(logic)),
        }
    }

    /// `and`/`or` of two structures, a child of the same kind flattened.
    pub(super) fn join(left: Self, right: Self, and: bool) -> Self {
        let mut children = Vec::new();
        for logic in [left, right] {
            match logic {
                Self::And(nested) if and => children.extend(nested),
                Self::Or(nested) if !and => children.extend(nested),
                logic => children.push(logic),
            }
        }
        if and {
            Self::And(children)
        } else {
            Self::Or(children)
        }
    }

    /// This structure's truth for the governed row as a number: 0 = FALSE,
    /// 1 = UNKNOWN, 2 = TRUE. Each leaf and each relation is written once,
    /// except that SQL Server, which has no boolean values, tests a SQL leaf
    /// for TRUE and for FALSE. `and` is the least truth, `or` the greatest
    /// and `not` exchanges 0 and 2.
    ///
    /// `prefix` is the name of the closure that consumes the truth.
    /// `boolean` says that every SQL leaf evaluates to exactly 0, 1 or NULL.
    /// `budget` is the rendered size left: a truth over it is refused
    /// before it is assembled.
    pub(super) fn truth(
        &self,
        dialect: DatabaseBackend,
        prefix: &str,
        boolean: bool,
        budget: &mut usize,
        binds: &mut Vec<SqlValue>,
    ) -> async_graphql::Result<RowBoundSql> {
        fn spend(budget: &mut usize, bytes: usize) -> async_graphql::Result<()> {
            *budget = budget.checked_sub(bytes).ok_or_else(invalid)?;
            Ok(())
        }
        match self {
            Self::Sql(policy) => {
                let sql = sql_truth(dialect, policy, prefix, boolean, binds);
                spend(budget, sql.bind(READ_PREDICATE_ROW).len())?;
                Ok(sql)
            }
            Self::Not(inner) => {
                spend(budget, 8)?;
                Ok(inner
                    .truth(dialect, prefix, boolean, budget, binds)?
                    .wrapped("2 - (", ")"))
            }
            Self::And(children) | Self::Or(children) => {
                let and = matches!(self, Self::And(_));
                spend(budget, 64 + 32 * children.len())?;
                let truths = children
                    .iter()
                    .map(|child| child.truth(dialect, prefix, boolean, budget, binds))
                    .collect::<async_graphql::Result<Vec<_>>>()?;
                Ok(extreme_truth(dialect, prefix, &truths, and))
            }
            Self::Relation(relation) => {
                spend(
                    budget,
                    256 + relation.present_keys.bind(READ_PREDICATE_ROW).len(),
                )?;
                let target = relation
                    .target
                    .truth(dialect, prefix, boolean, budget, binds)?;
                // The aliases enclose the target's truth: avoid its names
                // and both tables, as the relation's `EXISTS` does.
                let level = relation.tables.iter().fold(
                    Scope::of(dialect, &target.bind(READ_PREDICATE_ROW))?,
                    |scope, table| scope.table(dialect, table),
                );
                let level = level.level(ROW_ALIASES);
                let row = format!("{}{level}", ROW_ALIASES[0]);
                let related = format!("{}{level}", ROW_ALIASES[1]);
                // ISNULL keeps SQL Server from rewriting COALESCE into a
                // repeated subquery.
                let coalesce = if dialect == DatabaseBackend::Mssql {
                    "ISNULL"
                } else {
                    "COALESCE"
                };
                let mut sql = RowBoundSql::sql(format!(
                    "{coalesce}((SELECT MAX({related}.__gom_truth) FROM (SELECT {} AS __gom_truth \
                     FROM {} AS {row} WHERE ",
                    target.bind(&row),
                    relation.table,
                ));
                for (index, (destination, source)) in relation.keys.iter().enumerate() {
                    if index > 0 {
                        sql.push_str(" AND ");
                    }
                    spend(budget, 64 + destination.len() + source.len())?;
                    sql.push_str(&format!("{row}.{destination} = "));
                    sql.push_row();
                    sql.push_str(&format!(".{source}"));
                }
                // No related row: FALSE with every key present, UNKNOWN
                // with a NULL key, which matches no row.
                sql.push_str(&format!(") AS {related}), CASE WHEN "));
                sql.push(&relation.present_keys);
                sql.push_str(" THEN 0 ELSE 1 END)");
                Ok(sql)
            }
        }
    }
}

/// The least (`and`) or greatest (`or`) of numeric truths. SQL Server has no
/// scalar minimum before 2022, so it aggregates a row constructor; the
/// others nest their scalar functions as balanced pairs, so the depth grows
/// with the logarithm of the list.
fn extreme_truth(
    dialect: DatabaseBackend,
    prefix: &str,
    truths: &[RowBoundSql],
    least: bool,
) -> RowBoundSql {
    if let [only] = truths {
        return only.clone();
    }
    if dialect == DatabaseBackend::Mssql {
        let aggregate = if least { "MIN" } else { "MAX" };
        let mut sql = RowBoundSql::sql(format!("(SELECT {aggregate}(__gom_truth) FROM (VALUES "));
        for (index, truth) in truths.iter().enumerate() {
            if index != 0 {
                sql.push_str(", ");
            }
            sql.push(&truth.wrapped("(", ")"));
        }
        sql.push_str(&format!(") AS {prefix}_b (__gom_truth))"));
        return sql;
    }
    let function = match (dialect, least) {
        (DatabaseBackend::Postgres, true) => "LEAST",
        (DatabaseBackend::Postgres, false) => "GREATEST",
        (_, true) => "MIN",
        (_, false) => "MAX",
    };
    let (left, right) = truths.split_at(truths.len() / 2);
    let mut sql =
        extreme_truth(dialect, prefix, left, least).wrapped(&format!("{function}("), ", ");
    sql.push(&extreme_truth(dialect, prefix, right, least));
    sql.push_str(")");
    sql
}

/// The truth, as a number, of a policy that is three-valued SQL as written:
/// see [`Logic::truth`]. The policy is written once on SQLite and
/// PostgreSQL, which convert a boolean to a number. SQL Server cannot, so
/// [`mssql_column_truth`] combines the truths of the policy's parts.
pub(super) fn sql_truth(
    dialect: DatabaseBackend,
    policy: &Policy,
    prefix: &str,
    boolean: bool,
    binds: &mut Vec<SqlValue>,
) -> RowBoundSql {
    match (dialect, policy) {
        (DatabaseBackend::Mssql, _) => mssql_column_truth(policy, prefix, binds),
        (DatabaseBackend::Postgres, Policy::Closure { scalar, .. }) => {
            let (sql, values) = scalar.as_ref();
            binds.extend(values.iter().cloned());
            sql.wrapped("COALESCE(2 * ", ", 1)")
        }
        (DatabaseBackend::Postgres, _) => {
            let (sql, values) = policy.flatten();
            binds.extend(values);
            if boolean {
                sql.wrapped("COALESCE(2 * ((", ")::integer), 1)")
            } else {
                // Resolve untyped literals and parameters in Boolean context
                // before converting the verdict to an integer.
                sql.wrapped("COALESCE(2 * (NOT NOT (", "))::integer, 1)")
            }
        }
        _ => {
            let (sql, values) = policy.flatten();
            binds.extend(values);
            // A singleton AND or OR flattens to its operand in parentheses.
            // SQLite treats a value such as `flags & 4` as a condition, so
            // normalize it to 0, 1 or NULL before encoding the verdict.
            if boolean {
                sql.wrapped("COALESCE(2 * (", "), 1)")
            } else {
                sql.wrapped("COALESCE(2 * (NOT NOT (", ")), 1)")
            }
        }
    }
}

/// Columns of the governed row read by the target SQL. The lexer is
/// also used for scope allocation. The SQL itself keeps its structural row
/// references; the projection only gives those references a common row
/// source for the anchor and the reached rows.
pub(super) fn closure_columns(
    dialect: DatabaseBackend,
    truth: &RowBoundSql,
) -> Option<Vec<String>> {
    let sql = truth.bind(READ_PREDICATE_ROW);
    let tokens = sql_tokens(dialect, &sql).ok()?;
    let text = |token: &SqlToken| &sql[token.start..token.end];
    let mut columns = std::collections::BTreeMap::new();
    for (index, token) in tokens.iter().enumerate() {
        if token.kind != SqlTokenKind::Word || text(token) != READ_PREDICATE_ROW {
            continue;
        }
        let [dot, column] = tokens.get(index + 1..index + 3)? else {
            return None;
        };
        if text(dot) != "."
            || !matches!(
                column.kind,
                SqlTokenKind::Word | SqlTokenKind::QuotedIdentifier
            )
        {
            return None;
        }
        let name = text(column);
        let column = if dialect == DatabaseBackend::Postgres && column.kind == SqlTokenKind::Word {
            // After a qualifier, even a keyword can be a bare column
            // name. PostgreSQL folds it before looking up the column.
            dialect.delimited_column_identifier(&name.to_ascii_lowercase())
        } else {
            dialect.delimited_column_identifier(name)
        };
        if dialect == DatabaseBackend::Mssql && !column.is_ascii() {
            return None;
        }
        let key = if dialect == DatabaseBackend::Postgres {
            column.clone()
        } else {
            delimited_name(&column)
        };
        if let Some(previous) = columns.insert(key, column.clone())
            && previous != column
            && dialect == DatabaseBackend::Mssql
        {
            // SQL Server may use a case-sensitive column collation.
            return None;
        }
    }
    Some(columns.into_values().collect())
}

fn closure_column_projection(columns: &[String], row: &str) -> String {
    columns
        .iter()
        .map(|column| format!(", {row}.{column} AS {column}"))
        .collect()
}

fn closure_anchor_projection(columns: &[String], origin: Option<&str>) -> RowBoundSql {
    let mut sql = RowBoundSql::sql("SELECT ");
    if let Some(origin) = origin {
        sql.push_str(&format!("1 AS {origin}"));
    }
    for (index, column) in columns.iter().enumerate() {
        if origin.is_some() || index != 0 {
            sql.push_str(", ");
        }
        sql.push_row();
        sql.push_str(&format!(".{column} AS {column}"));
    }
    sql
}

/// The SQL Server closure. SQL Server does not allow a common table
/// expression inside a subquery, so the bounded walk is unrolled into a
/// breadth-first search of nested derived tables, one per hop:
///
/// 1. Level 0 holds the authorized row's pointer at depth 0. Level `k` holds
///    every pointer reached within `k` hops with the hop it was first reached
///    at: level `k - 1`, plus the distinct pointers of the rows named by its
///    frontier (the pointers first reached at hop `k - 1`), grouped by pointer
///    keeping the minimum depth. Each level is deduplicated, so its size is
///    the number of distinct pointers reached, whatever the fan-out. Only
///    pointer columns are carried; the target is not evaluated in the walk.
/// 2. Each pointer below the bound is followed once more to evaluate the
///    target over the rows it names, which are the rows the recursive CTE's
///    step reaches, giving their MAX/MIN truth and whether any exist.
/// 3. A pointer makes the walk incomplete when it is partially NULL, when it
///    is not NULL and names no row, or when it is first reached at the bound
///    (the CTE's "at the bound and not seen before"). An all-NULL pointer
///    names no row and is complete: a root.
/// 4. The governed row's projected columns are included with the matches
///    for the depth-zero pointer. The projection marks that row so it
///    contributes to the truth aggregate without counting as a key match.
///    If the target cannot be projected, its own truth uses a separate
///    correlated expression instead.
///
/// Every row of `table` the walk reads has its own alias: `{prefix}_hK` in
/// hop `K` and `{prefix}_t` for target matches. Each projected column comes
/// from that physical alias or the governed row. A missing pointer, key or
/// target column therefore fails the statement (#796).
///
/// The CTE form expands a pointer each time it is reached, but a later
/// expansion only reaches pointers already reached earlier, so both forms see
/// the same pointers, first depths and reached rows, and the verdict below is
/// the CTE's. Each hop's `OUTER APPLY` carries `TOP (2147483647)`, which is
/// no limit but keeps the hop a correlated lookup so the plan does not grow
/// with join reordering.
#[expect(
    clippy::too_many_arguments,
    reason = "keep the SQL inputs explicit in both backend renderers"
)]
pub(super) fn render_mssql_closure(
    dialect: DatabaseBackend,
    table: &str,
    prefix: &str,
    keys: &[(&str, &str)],
    quantifier: ReadPredicateQuantifier,
    truth: &RowBoundSql,
    columns_for_truth: Option<&[String]>,
    max_depth: u32,
) -> RowBoundSql {
    let columns = |render: &dyn Fn(usize, &str, &str) -> String, separator: &str| {
        keys.iter()
            .enumerate()
            .map(|(index, &(pointer, key))| render(index, pointer, key))
            .collect::<Vec<_>>()
            .join(separator)
    };
    let of = |alias: &str| columns(&|index, _, _| format!("{alias}.__gom_p{index}"), ", ");
    let names = columns(&|index, _, _| format!("__gom_p{index}"), ", ");
    // The pointer columns of the row `row`.
    let pointers = |row: &str| {
        columns(
            &|index, pointer, _| {
                format!(
                    "{row}.{} AS __gom_p{index}",
                    dialect.delimited_column_identifier(pointer)
                )
            },
            ", ",
        )
    };
    // The row `row` of `table` is one whose key equals the pointer carried
    // by `alias`.
    let named_by = |row: &str, alias: &str| {
        columns(
            &|index, _, key| {
                format!(
                    "{row}.{} = {alias}.__gom_p{index}",
                    dialect.delimited_column_identifier(key)
                )
            },
            " AND ",
        )
    };
    let group = format!("{prefix}_g");
    let level = |depth: u32| {
        if depth == max_depth {
            group.clone()
        } else {
            format!("{prefix}_l{depth}")
        }
    };
    // Level 0 reads the governed row's own pointers.
    let mut walk = RowBoundSql::sql("(SELECT ");
    for (index, (pointer, _)) in keys.iter().enumerate() {
        if index > 0 {
            walk.push_str(", ");
        }
        walk.push_row();
        walk.push_str(&format!(
            ".{} AS __gom_p{index}",
            dialect.delimited_column_identifier(pointer)
        ));
    }
    walk.push_str(&format!(", 0 AS __gom_depth) AS {}", level(0)));
    for depth in 1..=max_depth {
        let previous = level(depth - 1);
        let child = format!("{prefix}_c{depth}");
        let merged = format!("{prefix}_v{depth}");
        let hop = format!("{prefix}_h{depth}");
        let opening = format!(
            "(SELECT {merged_names}, MIN({merged}.__gom_depth) AS __gom_depth FROM ",
            merged_names = of(&merged),
        );
        let rest = format!(
            " \
             OUTER APPLY (SELECT DISTINCT TOP (2147483647) 1 AS __gom_r, {hop_pointers} \
             FROM {table} AS {hop} \
             WHERE {previous}.__gom_depth = {frontier} AND {step}) AS {child} \
             CROSS APPLY (VALUES ({previous_names}, {previous}.__gom_depth), \
             ({child_names}, CASE WHEN {child}.__gom_r IS NOT NULL THEN {depth} END)) \
             AS {merged} ({names}, __gom_depth) WHERE {merged}.__gom_depth IS NOT NULL \
             GROUP BY {merged_names}) AS {current}",
            merged_names = of(&merged),
            hop_pointers = pointers(&hop),
            frontier = depth - 1,
            step = named_by(&hop, &previous),
            previous_names = of(&previous),
            child_names = of(&child),
            current = level(depth),
        );
        walk = walk.wrapped(&opening, &rest);
    }
    let followed = columns(
        &|index, _, _| format!("{group}.__gom_p{index} IS NOT NULL"),
        " AND ",
    );
    let ambiguous = if keys.len() > 1 {
        format!(
            "(NOT ({followed}) AND ({})) OR ",
            columns(
                &|index, _, _| format!("{group}.__gom_p{index} IS NOT NULL"),
                " OR "
            )
        )
    } else {
        String::new()
    };
    let reached = format!("{prefix}_r");
    let truths = format!("{prefix}_x");
    let summary = format!("{prefix}_s");
    let own = format!("{prefix}_a");
    let target = format!("{prefix}_t");
    let verdict = match quantifier {
        ReadPredicateQuantifier::Any => format!(
            "CASE WHEN {own}.__gom_truth = 2 OR {summary}.__gom_max = 2 THEN 1 \
             WHEN {own}.__gom_truth = 1 OR {summary}.__gom_max = 1 OR {summary}.__gom_incomplete = 1 \
             THEN NULL ELSE 0 END"
        ),
        ReadPredicateQuantifier::All => format!(
            "CASE WHEN {own}.__gom_truth = 0 OR {summary}.__gom_min = 0 THEN 0 \
             WHEN {own}.__gom_truth = 1 OR {summary}.__gom_min = 1 OR {summary}.__gom_incomplete = 1 \
             THEN NULL ELSE 1 END"
        ),
    };
    if let Some(columns) = columns_for_truth {
        let input = format!("{prefix}_i");
        let origin = format!("{prefix}_origin");
        let verdict = match quantifier {
            ReadPredicateQuantifier::Any => format!(
                "CASE WHEN MAX({reached}.__gom_max) = 2 THEN 1 WHEN MAX({reached}.__gom_max) = 1 OR "
            ),
            ReadPredicateQuantifier::All => format!(
                "CASE WHEN MIN({reached}.__gom_min) = 0 THEN 0 WHEN MIN({reached}.__gom_min) = 1 OR "
            ),
        };
        let fallback = u8::from(quantifier == ReadPredicateQuantifier::All);
        let mut clause = RowBoundSql::sql(format!(
            "(SELECT {verdict}MAX(CASE WHEN {ambiguous}({followed} AND (\
             {group}.__gom_depth = {max_depth} OR {reached}.__gom_rows = 0)) THEN 1 ELSE 0 END) = 1 \
             THEN NULL ELSE {fallback} END FROM "
        ));
        clause.push(&walk);
        clause.push_str(&format!(
            " OUTER APPLY (SELECT MAX({truths}.__gom_truth) AS __gom_max, \
             MIN({truths}.__gom_truth) AS __gom_min, \
             COUNT(CASE WHEN {truths}.{origin} = 0 THEN 1 END) AS __gom_rows \
             FROM (SELECT {target_truth} AS __gom_truth, {input}.{origin} FROM (",
            target_truth = truth.bind(&input),
        ));
        clause.push(&closure_anchor_projection(columns, Some(&origin)));
        clause.push_str(&format!(
            " WHERE {group}.__gom_depth = 0 UNION ALL SELECT 0{reached_columns} \
             FROM {table} AS {target} WHERE {step} AND {group}.__gom_depth < {max_depth}\
             ) AS {input}) AS {truths}) AS {reached})",
            reached_columns = closure_column_projection(columns, &target),
            step = named_by(&target, &group),
        ));
        return clause;
    }
    // In `truths` the target is the reached row `target`. `own` has no FROM
    // and comes first, so it sees no `__gom_` column of this subquery: its
    // target is the authorized row, as the enclosing context binds it.
    let mut clause = RowBoundSql::sql(format!("(SELECT {verdict} FROM (SELECT "));
    clause.push(truth);
    clause.push_str(&format!(
        " AS __gom_truth) AS {own} CROSS APPLY (\
         SELECT MAX({reached}.__gom_max) AS __gom_max, MIN({reached}.__gom_min) AS __gom_min, \
         MAX(CASE WHEN {ambiguous}({followed} AND ({group}.__gom_depth = {max_depth} \
         OR {reached}.__gom_rows = 0)) THEN 1 ELSE 0 END) AS __gom_incomplete FROM "
    ));
    clause.push(&walk);
    clause.push_str(&format!(
        " \
         OUTER APPLY (SELECT MAX({truths}.__gom_truth) AS __gom_max, \
         MIN({truths}.__gom_truth) AS __gom_min, COUNT(*) AS __gom_rows \
         FROM (SELECT {target_truth} AS __gom_truth FROM {table} AS {target} \
         WHERE {step} AND {group}.__gom_depth < {max_depth}) AS {truths}) AS {reached}) AS {summary})",
        target_truth = truth.bind(&target),
        step = named_by(&target, &group),
    ));
    clause
}

/// SQLite and PostgreSQL walk the same pointers with a recursive CTE. Each
/// row of the CTE carries the target's truth, so `UNION` keeps two reached
/// rows whose pointers compare equal under the pointer column's collation
/// when their truths differ, and the walk follows both.
#[expect(
    clippy::too_many_arguments,
    reason = "keep the SQL inputs explicit in both backend renderers"
)]
pub(super) fn render_recursive_closure(
    dialect: DatabaseBackend,
    table: &str,
    cte: &str,
    keys: &[(&str, &str)],
    quantifier: ReadPredicateQuantifier,
    truth: &RowBoundSql,
    columns_for_truth: Option<&[String]>,
    max_depth: u32,
) -> RowBoundSql {
    let join = |items: Vec<String>, separator: &str| items.join(separator);
    let indexed = |render: &dyn Fn(usize, &str, &str) -> String| {
        keys.iter()
            .enumerate()
            .map(|(index, &(pointer, key))| render(index, pointer, key))
            .collect::<Vec<_>>()
    };
    let columns = join(indexed(&|index, _, _| format!("__gom_p{index}")), ", ");
    // The anchor has no FROM: its row is the one being authorized, the
    // governed row, which the enclosing context binds. The step joins the
    // reached row as `reached` and evaluates the target on it, so a column
    // it lacks fails the statement (#796).
    let reached = format!("{cte}_t");
    let step = join(
        indexed(&|index, _, key| {
            format!(
                "{reached}.{} = {cte}.__gom_p{index}",
                dialect.delimited_column_identifier(key)
            )
        }),
        " AND ",
    );
    let named = format!("{cte}_k");
    let node = format!("{cte}_n");
    let seen_row = format!("{cte}_e");
    let followed = join(
        indexed(&|index, _, _| format!("{node}.__gom_p{index} IS NOT NULL")),
        " AND ",
    );
    let ambiguous = if keys.len() > 1 {
        format!(
            "(NOT ({followed}) AND ({})) OR ",
            join(
                indexed(&|index, _, _| format!("{node}.__gom_p{index} IS NOT NULL")),
                " OR ",
            )
        )
    } else {
        String::new()
    };
    let resolves = join(
        indexed(&|index, _, key| {
            format!(
                "{named}.{} = {node}.__gom_p{index}",
                dialect.delimited_column_identifier(key)
            )
        }),
        " AND ",
    );
    let seen = join(
        indexed(&|index, _, _| format!("{seen_row}.__gom_p{index} = {node}.__gom_p{index}")),
        " AND ",
    );
    let incomplete_row = format!(
        "{ambiguous}({followed} AND (\
         NOT EXISTS (SELECT 1 FROM {table} AS {named} WHERE {resolves}) \
         OR ({node}.__gom_depth = {max_depth} AND NOT EXISTS (SELECT 1 FROM {cte} AS {seen_row} \
         WHERE {seen} AND {seen_row}.__gom_depth < {max_depth}))))"
    );
    // The optional seed has no verdict and is not part of the walk.
    let incomplete_row = if columns_for_truth.is_some() {
        format!("{node}.__gom_depth IS NOT NULL AND ({incomplete_row})")
    } else {
        incomplete_row
    };
    let incomplete = format!("EXISTS (SELECT 1 FROM {cte} AS {node} WHERE {incomplete_row})");
    let verdict = match quantifier {
        ReadPredicateQuantifier::Any => format!(
            "CASE WHEN MAX(__gom_truth) = 2 THEN 1 WHEN MAX(__gom_truth) = 1 OR {incomplete} THEN NULL ELSE 0 END"
        ),
        ReadPredicateQuantifier::All => format!(
            "CASE WHEN MIN(__gom_truth) = 0 THEN 0 WHEN MIN(__gom_truth) = 1 OR {incomplete} THEN NULL ELSE 1 END"
        ),
    };
    let reached_pointers = join(
        indexed(&|_, pointer, _| {
            format!("{reached}.{}", dialect.delimited_column_identifier(pointer))
        }),
        ", ",
    );
    let mut clause = RowBoundSql::sql(format!(
        "(WITH RECURSIVE {cte} ({columns}, __gom_depth, __gom_truth) AS (SELECT "
    ));
    for (index, (pointer, _)) in keys.iter().enumerate() {
        if index > 0 {
            clause.push_str(", ");
        }
        clause.push_row();
        clause.push_str(&format!(
            ".{}",
            dialect.delimited_column_identifier(pointer)
        ));
    }
    if let Some(columns) = columns_for_truth {
        // Start with a seed outside the walk, then emit the governed row
        // at depth zero and the reached rows at subsequent depths from the
        // same SELECT. Each iteration still performs an indexed lookup on
        // the physical key when one is available.
        let input = format!("{cte}_i");
        let depth = format!("{cte}.__gom_depth");
        if dialect == DatabaseBackend::Postgres {
            // A lateral projection supplies both the pointers and the
            // target's columns, retaining their types and collations.
            let mut columns = columns.to_vec();
            let pointers = join(
                indexed(&|_, pointer, _| {
                    format!("{input}.{}", dialect.delimited_column_identifier(pointer))
                }),
                ", ",
            );
            for (pointer, _) in keys {
                let pointer = dialect.delimited_column_identifier(pointer);
                if !columns.contains(&pointer) {
                    columns.push(pointer);
                }
            }
            let reached_columns = closure_column_projection(&columns, &reached);
            clause.push_str(&format!(
                ", NULL::integer, NULL::integer UNION SELECT {pointers}, COALESCE({depth} + 1, 0), \
                 {target_truth} FROM {cte} CROSS JOIN LATERAL (SELECT {reached_columns} \
                 FROM {table} AS {reached} WHERE {depth} < {max_depth} AND {step} UNION ALL ",
                target_truth = truth.bind(&input),
                reached_columns = reached_columns.trim_start_matches(", "),
            ));
            clause.push(&closure_anchor_projection(&columns, None));
            clause.push_str(&format!(
                " WHERE {depth} IS NULL) AS {input}) SELECT {verdict} FROM {cte})"
            ));
            return clause;
        }
        // Keep the pointer's affinity and collation in both SELECTs.
        // SQLite CASE expressions over the pointers would lose them.
        clause.push_str(", NULL, NULL UNION SELECT ");
        for (index, (pointer, _)) in keys.iter().enumerate() {
            if index > 0 {
                clause.push_str(", ");
            }
            let pointer = dialect.delimited_column_identifier(pointer);
            clause.push_str(&format!(
                "(SELECT {reached}.{pointer} WHERE {cte}.__gom_depth IS NOT NULL \
                 UNION ALL SELECT "
            ));
            clause.push_row();
            clause.push_str(&format!(".{pointer} WHERE {cte}.__gom_depth IS NULL)"));
        }
        let reached_columns = closure_column_projection(columns, &reached);
        clause.push_str(&format!(
            ", COALESCE({cte}.__gom_depth + 1, 0), (SELECT {target_truth} \
             FROM (SELECT {reached_columns} WHERE {cte}.__gom_depth IS NOT NULL \
             UNION ALL ",
            target_truth = truth.bind(&input),
            reached_columns = reached_columns.trim_start_matches(", "),
        ));
        clause.push(&closure_anchor_projection(columns, None));
        // A successful equality match always has a non-NULL key.
        let key = dialect.delimited_column_identifier(keys[0].1);
        clause.push_str(&format!(
            " WHERE {cte}.__gom_depth IS NULL) AS {input}) \
             FROM {cte} LEFT JOIN {table} AS {reached} ON {cte}.__gom_depth < {max_depth} AND {step} \
             WHERE {cte}.__gom_depth IS NULL OR {reached}.{key} IS NOT NULL) \
             SELECT {verdict} FROM {cte})"
        ));
        return clause;
    }
    clause.push_str(", 0, ");
    clause.push(truth);
    clause.push_str(&format!(
        " UNION SELECT {reached_pointers}, {cte}.__gom_depth + 1, {} \
         FROM {cte} JOIN {table} AS {reached} ON {step} \
         WHERE {cte}.__gom_depth < {max_depth}) SELECT {verdict} FROM {cte})",
        truth.bind(&reached),
    ));
    clause
}

/// `predicate`'s truth for the governed row: 2 = TRUE, 1 = UNKNOWN,
/// 0 = FALSE. `false_rows` is TRUE exactly where the predicate is FALSE.
pub(super) fn truth(predicate: &RowBoundSql, false_rows: &RowBoundSql) -> RowBoundSql {
    let mut sql = predicate.wrapped("CASE WHEN (", ") THEN 2 WHEN ");
    sql.push(false_rows);
    sql.push_str(" THEN 0 ELSE 1 END");
    sql
}

/// Render 0 = FALSE, 1 = UNKNOWN and 2 = TRUE for a policy that is
/// three-valued SQL as written. SQL Server cannot cast a boolean predicate
/// to an integer, so combine numeric verdicts: AND is MIN, OR is MAX and NOT
/// swaps 0 and 2. A SQL leaf is tested for TRUE and for FALSE; each closure
/// that kept its scalar verdict appears once.
fn mssql_column_truth(policy: &Policy, prefix: &str, binds: &mut Vec<SqlValue>) -> RowBoundSql {
    match policy {
        Policy::Sql { sql, values } => {
            binds.extend(values.iter().cloned());
            binds.extend(values.iter().cloned());
            truth(sql, &sql.wrapped("NOT (", ")"))
        }
        Policy::Closure { scalar, .. } => {
            let (sql, values) = scalar.as_ref();
            binds.extend(values.iter().cloned());
            sql.wrapped("ISNULL(2 * ", ", 1)")
        }
        Policy::Not(child) => mssql_column_truth(child, prefix, binds).wrapped("2 - (", ")"),
        Policy::And(children) | Policy::Or(children) => {
            let aggregate = if matches!(policy, Policy::And(_)) {
                "MIN"
            } else {
                "MAX"
            };
            let mut sql =
                RowBoundSql::sql(format!("(SELECT {aggregate}(__gom_truth) FROM (VALUES "));
            for (index, child) in children.iter().enumerate() {
                if index != 0 {
                    sql.push_str(", ");
                }
                sql.push(&mssql_column_truth(child, prefix, binds).wrapped("(", ")"));
            }
            sql.push_str(&format!(") AS {prefix}_b (__gom_truth))"));
            sql
        }
    }
}
