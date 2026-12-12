use super::super::*;
use std::any::TypeId;

/// Associates a typed generated filter with its entity. Implementors must render
/// parameterized expressions for that entity and accurately report residual work.
pub trait ReadVisibilityFilter: DatabaseFilter {
    /// [`TypeId`] of the entity this filter applies to.
    fn entity_type_id() -> TypeId;
    /// Backend whose SQL dialect the filter renders for.
    fn backend() -> DatabaseBackend;

    /// A hand-written filter's expression for a read predicate.
    /// [`ReadPredicate::from_filter`], generated related-row filters and
    /// relation-count orderings use it for every filter that is not
    /// generated. Generated filters do not use this method: they render
    /// each column for the row they are given, with no row name in their
    /// SQL text (#796).
    ///
    /// **Threat model.** Hand-written policy SQL is trusted host code. The
    /// ORM guarantees that every clause it accepts is evaluated against
    /// exactly the row it governs and cannot change how it composes with
    /// other policies. It refuses, with `AUTHORIZATION_MISCONFIGURED`, any
    /// construct its validator cannot classify with certainty. SQL that is
    /// deliberately obfuscated to defeat that classification is outside the
    /// guarantee. Known residuals:
    ///
    /// - SQLite reads the bare words `true` and `false` as a column of
    ///   that name when one is visible: in the governed table or, inside a
    ///   subquery, in an enclosing one. Do not write the bare literals in a
    ///   policy that such a table can reach; compare with `1` and `0`.
    /// - SQL Server compares identifiers with the catalog's collation. The
    ///   reserved-name check folds ASCII case only, so a table whose name
    ///   equals a generated alias only under a wider collation equivalence
    ///   (accent-insensitive, as `__góm_visibility_1`, or
    ///   width-insensitive) is not recognised as reserved. Do not name a
    ///   table that way.
    /// - A filter that overrides the macro-only `__gom_row_bound_filter`
    ///   hook is rendered as generated code and is not validated.
    ///
    /// **What a hand-written filter may hold.** Each clause must be a
    /// single-row boolean expression over the entity's own columns and
    /// bound parameters. Each clause is validated on its own, before it is
    /// combined with anything. A filter is refused with
    /// `AUTHORIZATION_MISCONFIGURED` when a clause holds, outside string
    /// constants:
    ///
    /// - `SELECT`, `FROM`, `JOIN`, `WITH`, `UNION`, `INTERSECT`, `EXCEPT`,
    ///   `VALUES` or `TABLE`. A policy that reads another table is built
    ///   with [`ReadPredicate::related`], [`ReadPredicate::not_related`] or
    ///   the closure constructors, which bind every row structurally;
    /// - an unmatched parenthesis or bracket, or a semicolon, so a clause
    ///   can close neither its own group nor the one it is composed into;
    /// - a comment, a PostgreSQL `U&'...'` string or `U&"..."` identifier,
    ///   two string constants separated only by whitespace, or a string
    ///   constant beside a dot;
    /// - a delimited identifier that names the row qualifier or a
    ///   generated alias (`"__gom_self"`, `"__gom_row_1"`, ...);
    /// - a byte-order mark or other non-ASCII whitespace;
    /// - on SQL Server, a `#` name;
    /// - on SQLite, `rowid`, `_rowid_` or `oid`, and `IN` over anything but
    ///   a parenthesised list (a table, or a function SQLite could read as
    ///   table-valued). This is conservative: a call that opens the list is
    ///   accepted only for common scalar functions, so a valid one such as
    ///   `x IN (json_extract(...), 2)` is refused. Put a constant or
    ///   parameter first, or wrap the call in parentheses:
    ///   `x IN ((json_extract(...)), 2)`;
    /// - a numbered or named placeholder (`?1`, `$1`, `@p1`, `:name`,
    ///   `@name`, `$name`), or a clause whose anonymous `?` placeholders
    ///   and bind values differ in number. Only `?` composes: the statement
    ///   numbers placeholders in order across every predicate in it. The
    ///   conditions of [`DatabaseFilter::to_sql_conditions`] share one flat
    ///   list of values, so their placeholders in total must equal its
    ///   length: none is dropped and none is missing;
    /// - the bare word `__gom_self` with no dot after it, or an unclosed
    ///   string, identifier or dollar quote.
    ///
    /// **Binding its columns.** Write each column as `__gom_self.<column>`
    /// ([`READ_PREDICATE_ROW`], a bare word followed by a dot) and return
    /// the entity's table from [`Self::table_name`]. The qualifier is then
    /// bound to the row the predicate governs wherever it is rendered: the
    /// entity's table at the root of a statement, and a row alias that no
    /// table or alias in scope has inside a relation, `not_related`,
    /// closure or count subquery. The qualifier without a table is refused.
    ///
    /// The default returns [`DatabaseFilter::to_filter_expression`], whose
    /// columns are unqualified. Such a filter, and any filter that names a
    /// column other than through the qualifier, is accepted only for the
    /// root of a statement, where no enclosing row exists. It is refused
    /// with `AUTHORIZATION_MISCONFIGURED` wherever its predicate would be
    /// evaluated in a correlated subquery: as a relation, `not_related` or
    /// closure target, and as the policy of an entity that a generated
    /// related-row filter or relation-count ordering targets. There a
    /// column the table lacks would resolve against an outer row. A word is
    /// read as a keyword only where its dialect reads it as one: `LIKE`,
    /// `IN`, `BETWEEN`, `ESCAPE`, `COLLATE` and `END` after an operand,
    /// `ILIKE`, `SIMILAR TO` and `IS [NOT] UNKNOWN` on PostgreSQL, `GLOB`
    /// and `REGEXP` on SQLite. Anywhere else such a word counts as a column
    /// (`unknown = 0` names a column on SQLite). Numbers,
    /// bound parameters, function calls, `NULL`, and the dialect's own
    /// constants (`TRUE`/`FALSE` except on SQL Server, `CURRENT_TIMESTAMP`,
    /// and `CURRENT_DATE`, `CURRENT_TIME`, `CURRENT_USER`, `LOCALTIMESTAMP`
    /// where the dialect has them) are not columns.
    ///
    /// The SQL is read with the backend's own lexical rules. An ordinary
    /// PostgreSQL string is read with `standard_conforming_strings` on, as
    /// generated SQL requires.
    fn to_row_bound_filter_expression(&self) -> Option<FilterExpression> {
        self.to_filter_expression()
    }

    /// The entity's declared table, which binds the governed row at the
    /// root of a statement. Generated filters return it; the default is
    /// `None`.
    fn table_name() -> Option<&'static str> {
        None
    }

    /// Whether the filter's SQL can share its evaluation sites in a closure.
    ///
    /// Return true only when repeated evaluations for the same row and binds
    /// produce the same TRUE, FALSE or UNKNOWN result and have no side effects.
    /// This guarantee includes every SQL fragment the filter incorporates.
    fn is_stable_for_closure(&self) -> bool {
        false
    }

    /// Macro-only. The entity derive implements this for generated where
    /// inputs, whose SQL is trusted generated code: it is rendered for the
    /// row it is given and is not read by the hand-written validator. A
    /// hand-written filter must keep the default (`None`), so that its SQL
    /// is validated wherever a predicate is built from it; overriding this
    /// is outside the guarantee described on
    /// [`Self::to_row_bound_filter_expression`].
    #[doc(hidden)]
    fn __gom_row_bound_filter(&self) -> Option<RowBoundFilter> {
        None
    }

    /// Macro-only. Variant of [`Self::__gom_row_bound_filter`] that evaluates
    /// clock-dependent derived scalars at an explicit verified [`PolicyClock`]
    /// so cursor-pinned authorized pages rebind nested relation filters to the
    /// pinned clock.
    #[doc(hidden)]
    fn __gom_row_bound_filter_at_clock(&self, _clock: PolicyClock) -> Option<RowBoundFilter> {
        self.__gom_row_bound_filter()
    }
}

/// The qualifier a hand-written [`ReadVisibilityFilter`] writes for "the row
/// this predicate describes": `__gom_self.<column>`. It is never sent to the
/// database. [`ReadPredicate::from_filter`] reads the filter's SQL once and
/// turns each qualifier into a row reference, which every rendering binds to
/// the row's own name. Predicates the ORM builds, and generated filters,
/// never hold this word in their SQL (#796).
pub const READ_PREDICATE_ROW: &str = "__gom_self";

pub(super) type RowRenderer = std::sync::Arc<dyn Fn(&str) -> String + Send + Sync>;

#[derive(Clone)]
pub(super) enum RowPiece {
    /// SQL text that names no governed row.
    Sql(String),
    /// The governed row.
    Row,
    /// A generated filter, which renders its own SQL for the governed row.
    Rendered(RowRenderer),
}

/// Policy SQL in which "the row this predicate governs" is a value of its
/// own rather than text: a sequence of SQL text, row references and
/// generated filters. [`Self::bind`] writes the row's name at each
/// reference; nothing is searched for or replaced (#796).
#[doc(hidden)]
#[derive(Clone, Default)]
pub struct RowBoundSql {
    pub(super) pieces: Vec<RowPiece>,
    // Set on a prepared relation clause when all incorporated policies
    // and filters can share their closure evaluation sites.
    pub(super) stable_relation_clause: bool,
}

impl std::fmt::Debug for RowBoundSql {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.bind("<row>"))
    }
}

/// SQL text that refers to no governed row.
impl From<&str> for RowBoundSql {
    fn from(text: &str) -> Self {
        Self::sql(text)
    }
}

impl From<String> for RowBoundSql {
    fn from(text: String) -> Self {
        Self::sql(text)
    }
}

impl RowBoundSql {
    pub(super) fn sql(text: impl Into<String>) -> Self {
        let mut sql = Self::default();
        sql.push_str(&text.into());
        sql
    }

    pub(super) fn push_str(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(RowPiece::Sql(last)) = self.pieces.last_mut() {
            last.push_str(text);
        } else {
            self.pieces.push(RowPiece::Sql(text.to_owned()));
        }
    }

    pub(super) fn push_row(&mut self) {
        self.pieces.push(RowPiece::Row);
    }

    pub(super) fn push(&mut self, other: &Self) {
        for piece in &other.pieces {
            match piece {
                RowPiece::Sql(text) => self.push_str(text),
                piece => self.pieces.push(piece.clone()),
            }
        }
    }

    /// `prefix`, this SQL, then `suffix`.
    pub(super) fn wrapped(&self, prefix: &str, suffix: &str) -> Self {
        let mut sql = Self::sql(prefix);
        sql.push(self);
        sql.push_str(suffix);
        sql
    }

    /// Whether any piece refers to the governed row.
    pub(super) fn holds_row(&self) -> bool {
        self.pieces
            .iter()
            .any(|piece| !matches!(piece, RowPiece::Sql(_)))
    }

    /// Macro support: whether this prepared relation clause can share
    /// its evaluation sites in a closure.
    #[doc(hidden)]
    pub fn is_stable_relation_clause(&self) -> bool {
        self.stable_relation_clause
    }

    /// This SQL with `row`, a rendered table path or alias, written at each
    /// reference to the governed row.
    pub fn bind(&self, row: &str) -> String {
        let mut bound = String::new();
        for piece in &self.pieces {
            match piece {
                RowPiece::Sql(text) => bound.push_str(text),
                RowPiece::Row => bound.push_str(row),
                RowPiece::Rendered(render) => bound.push_str(&render(row)),
            }
        }
        bound
    }
}

/// Generated filter support: a generated where input as a function from the
/// governed row's name to its SQL conditions and bind values. The filter
/// writes `row.<delimited column>` for every column it tests, so no row name
/// is ever substituted into its SQL (#796).
#[doc(hidden)]
#[derive(Clone)]
pub struct RowBoundFilter {
    #[expect(
        clippy::type_complexity,
        reason = "the private callback keeps the clauses and their bind values together"
    )]
    render: std::sync::Arc<dyn Fn(&str) -> (Vec<String>, Vec<SqlValue>) + Send + Sync>,
}

impl RowBoundFilter {
    pub fn new(
        render: impl Fn(&str) -> (Vec<String>, Vec<SqlValue>) + Send + Sync + 'static,
    ) -> Self {
        Self {
            render: std::sync::Arc::new(render),
        }
    }

    /// The filter's conditions and bind values for the row `row`, a
    /// rendered table path or alias.
    pub fn conditions(&self, row: &str) -> (Vec<String>, Vec<SqlValue>) {
        (self.render)(row)
    }

    /// The filter's conditions for `row`, joined as
    /// [`DatabaseFilter::to_filter_expression`] joins them, with anonymous
    /// placeholders, and its bind values. `None` for an empty filter.
    fn render(&self, backend: DatabaseBackend, row: &str) -> Option<(String, Vec<SqlValue>)> {
        let (conditions, values) = self.conditions(row);
        let expression =
            super::super::query::filter_expression_from_raw_parts(backend, &conditions, &values)?;
        let mut bound = Vec::new();
        let clause =
            render_filter_expression(DatabaseBackend::Sqlite, &expression, &mut 1, &mut bound);
        Some((clause, bound))
    }

    /// The filter as one policy leaf, or `None` when it is empty. The bind
    /// values do not depend on the row.
    pub(super) fn policy(self, backend: DatabaseBackend) -> Option<Policy> {
        let (_, values) = self.render(backend, READ_PREDICATE_ROW)?;
        let renderer: RowRenderer = std::sync::Arc::new(move |row| {
            self.render(backend, row)
                .map(|(clause, _)| clause)
                .unwrap_or_default()
        });
        Some(Policy::Sql {
            sql: RowBoundSql {
                pieces: vec![RowPiece::Rendered(renderer)],
                stable_relation_clause: false,
            },
            values: values.into_iter().map(SqlValue::into_policy_bind).collect(),
        })
    }
}

/// A read predicate's SQL: leaves over the governed row, and the `and`/`or`
/// lists that combine them.
#[derive(Clone, Debug)]
pub(super) enum Policy {
    Sql {
        sql: RowBoundSql,
        values: Vec<SqlValue>,
    },
    /// The scalar verdict is NULL, 0 or 1. It can be compared to 1 at
    /// the root or used directly as a nested target. If the composition
    /// SQL differs, it keeps the original evaluation sites.
    Closure {
        sql: RowBoundSql,
        values: Vec<SqlValue>,
        scalar: std::sync::Arc<(RowBoundSql, Vec<SqlValue>)>,
    },
    And(Vec<Policy>),
    Or(Vec<Policy>),
    Not(Box<Policy>),
}

impl Policy {
    pub(super) fn sql(text: &str) -> Self {
        Self::Sql {
            sql: RowBoundSql::sql(text),
            values: Vec::new(),
        }
    }

    /// Whether any leaf refers to the governed row.
    pub(super) fn holds_row(&self) -> bool {
        match self {
            Self::Sql { sql, .. } | Self::Closure { sql, .. } => sql.holds_row(),
            Self::And(children) | Self::Or(children) => children.iter().any(Self::holds_row),
            Self::Not(child) => child.holds_row(),
        }
    }

    /// This policy with the governed row bound to `row`.
    pub(super) fn expression(&self, row: &str) -> FilterExpression {
        match self {
            Self::Sql { sql, values } | Self::Closure { sql, values, .. } => {
                FilterExpression::trusted_fragment(sql.bind(row), values.clone())
            }
            Self::Not(_) => {
                let (sql, values) = self.flatten();
                FilterExpression::trusted_fragment(sql.bind(row), values)
            }
            Self::And(children) => {
                FilterExpression::And(children.iter().map(|child| child.expression(row)).collect())
            }
            Self::Or(children) => {
                FilterExpression::Or(children.iter().map(|child| child.expression(row)).collect())
            }
        }
    }

    /// One SQL fragment over the governed row with its bind values in
    /// order, joined exactly as [`render_filter_expression`] joins a
    /// [`FilterExpression`]: anonymous placeholders, each child of a list in
    /// parentheses, long lists as balanced pairs.
    pub(super) fn flatten(&self) -> (RowBoundSql, Vec<SqlValue>) {
        let mut values = Vec::new();
        let sql = self.flatten_into(&mut values);
        (sql, values)
    }

    fn flatten_into(&self, values: &mut Vec<SqlValue>) -> RowBoundSql {
        fn join(parts: &[RowBoundSql], separator: &str, out: &mut RowBoundSql) {
            match parts {
                [] => {}
                [only] => out.push(only),
                [left, right] => {
                    out.push(left);
                    out.push_str(separator);
                    out.push(right);
                }
                _ => {
                    let (left, right) = parts.split_at(parts.len() / 2);
                    for (index, half) in [left, right].into_iter().enumerate() {
                        if index == 1 {
                            out.push_str(separator);
                        }
                        if half.len() == 1 {
                            out.push(&half[0]);
                        } else {
                            out.push_str("(");
                            join(half, separator, out);
                            out.push_str(")");
                        }
                    }
                }
            }
        }
        let empty = |sql: &RowBoundSql| !sql.holds_row() && sql.bind("").is_empty();
        match self {
            Self::Sql { sql, values: own }
            | Self::Closure {
                sql, values: own, ..
            } => {
                values.extend(own.iter().cloned());
                sql.clone()
            }
            Self::Not(child) => child.flatten_into(values).wrapped("NOT (", ")"),
            Self::And(children) => {
                let parts = children
                    .iter()
                    .map(|child| child.flatten_into(values))
                    .filter(|sql| !empty(sql))
                    .map(|sql| sql.wrapped("(", ")"))
                    .collect::<Vec<_>>();
                let mut out = RowBoundSql::default();
                join(&parts, " AND ", &mut out);
                out
            }
            Self::Or(children) => {
                if children.is_empty() {
                    return RowBoundSql::sql("1 = 0");
                }
                let parts = children
                    .iter()
                    .map(|child| {
                        let sql = child.flatten_into(values);
                        if empty(&sql) {
                            RowBoundSql::sql("(1 = 1)")
                        } else {
                            sql.wrapped("(", ")")
                        }
                    })
                    .collect::<Vec<_>>();
                let mut out = RowBoundSql::default();
                join(&parts, " OR ", &mut out);
                out
            }
        }
    }

    /// Every fragment is non-empty and every conjunction has a child. An
    /// empty disjunction is accepted here and refused as a match-nothing
    /// term.
    pub(super) fn negatable(&self) -> bool {
        match self {
            Self::Sql { sql, .. } => sql.holds_row() || !sql.bind("").trim().is_empty(),
            Self::Closure { .. } => true,
            Self::Not(child) => child.negatable(),
            Self::And(children) => !children.is_empty() && children.iter().all(Self::negatable),
            Self::Or(children) => children.iter().all(Self::negatable),
        }
    }
}

/// The name the governed row has at the root of a statement over `table`.
pub(super) fn root_row(backend: DatabaseBackend, table: Option<&str>) -> String {
    match table {
        Some(table) => backend.render_table_identifier_path(table),
        None => READ_PREDICATE_ROW.to_owned(),
    }
}

/// `column`, a validated declared column of the governed row.
pub(super) fn row_bound_column(backend: DatabaseBackend, column: &str) -> RowBoundSql {
    let mut sql = RowBoundSql::default();
    sql.push_row();
    sql.push_str(&format!(".{}", backend.delimited_column_identifier(column)));
    sql
}
