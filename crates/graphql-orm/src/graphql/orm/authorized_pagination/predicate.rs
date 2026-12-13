use super::super::*;
use super::budget::{
    Cost, READ_PREDICATE_CLOSURE_DEFAULT_DEPTH, READ_PREDICATE_CLOSURE_MAX_DEPTH,
    READ_PREDICATE_CLOSURE_MAX_NESTING, READ_PREDICATE_CLOSURE_MSSQL_MAX_DEPTH,
    READ_PREDICATE_MAX_RENDERED_BYTES, ReadPredicateQuantifier, reserve,
};
use super::closure::{
    Logic, RelationLogic, closure_columns, render_mssql_closure, render_recursive_closure,
    sql_truth, truth,
};
use super::invalid;
use super::policy_sql::{
    CLOSURE_ALIASES, PolicySqlRefusal, ROW_ALIASES, Scope, contains_match_nothing,
    ensure_table_name, filter_policy, validate_column,
};
use super::row_sql::{
    Policy, READ_PREDICATE_ROW, ReadVisibilityFilter, RowBoundSql, root_row, row_bound_column,
};
use std::any::TypeId;

/// Closed set of scalar comparisons for trusted read policy columns.
/// Operands use SQL three-valued logic, including when the value is NULL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadPredicateOp {
    /// Equal (`=`).
    Eq,
    /// Not equal (`<>`).
    Ne,
    /// Less than (`<`).
    Lt,
    /// Less than or equal (`<=`).
    Lte,
    /// Greater than (`>`).
    Gt,
    /// Greater than or equal (`>=`).
    Gte,
}

/// Entity- and backend-bound authorization predicate, built from the same typed
/// filters used by ordinary queries (including supported relation predicates).
/// An empty filter is rejected: use `ReadVisibility::Unrestricted` deliberately.
///
/// Composition is budgeted when a predicate is built. A constructor,
/// [`Self::not`], `and` or `or` that would exceed a limit returns
/// `AUTHORIZATION_MISCONFIGURED`. Steps that inline their target (relations,
/// negations, closures) check the size before rendering the larger string;
/// [`Self::from_filter`] renders the filter once to measure it.
///
/// - on every backend, at most [`READ_PREDICATE_MAX_RENDERED_BYTES`] of
///   rendered SQL, [`READ_PREDICATE_MAX_EXPRESSION_DEPTH`] levels of
///   expression nesting, [`READ_PREDICATE_MAX_CASE_NESTING`] nested `CASE`
///   expressions and [`READ_PREDICATE_CLOSURE_MAX_NESTING`] closures nested
///   inside one another;
/// - on SQLite and PostgreSQL, at most [`READ_PREDICATE_MAX_RELATION_NESTING`]
///   nested relations and [`READ_PREDICATE_MAX_RELATIONS`] in total;
/// - on SQL Server, at most [`READ_PREDICATE_MSSQL_MAX_RELATION_NESTING`]
///   nested relations, [`READ_PREDICATE_MSSQL_MAX_RELATIONS`] in total,
///   [`READ_PREDICATE_MSSQL_MAX_NESTING`] nested subqueries and
///   [`READ_PREDICATE_MSSQL_MAX_NESTING_UNITS`] weighted levels.
///
/// The generated relation filters and count orderings of one statement are
/// budgeted together as well: see [`READ_PREDICATE_MAX_STATEMENT_RELATIONS`].
///
/// `and` and `or` flatten a child of the same kind, so a fold of any length
/// is one node, and every list of three or more renders as a balanced binary
/// tree of parenthesised pairs, so its parse depth grows with the logarithm
/// of its length. Within these limits a predicate renders,
/// formats and drops without deep recursion, and every shape probed at the
/// limits ran or was refused, within bounded server memory. They do not
/// bound execution time, cover a statement's bind-parameter count (which
/// each server caps itself, SQL Server at 2,100 for the whole statement), or
/// rule out SQL Server plan-resource errors (8623, 8621) on untested shapes,
/// which fail that read: set a statement timeout on the server as well.
#[derive(Clone, Debug)]
pub struct ReadPredicate {
    pub(super) entity: TypeId,
    pub(super) backend: DatabaseBackend,
    /// The entity's declared table, which names the governed row at the
    /// root of a statement. `None` only for a hand-written filter that
    /// refers to no governed row.
    pub(super) table: Option<&'static str>,
    /// The predicate over the governed row.
    pub(super) policy: Policy,
    /// Whether a hand-written clause names a column other than through the
    /// row qualifier. Such a predicate is refused wherever it would be
    /// evaluated in a correlated subquery.
    pub(super) unbound: bool,
    /// The predicate comes entirely from the built-in column comparisons
    /// and NULL tests, optionally combined or wrapped in a closure, so its
    /// SQL evaluates to exactly 0, 1 or NULL on every backend.
    pub(super) column_tests_only: bool,
    pub(super) cost: Cost,
    /// How [`Self::not`] renders the rows where the predicate is FALSE.
    pub(super) negation: Negation,
    /// The predicate's three-valued structure, kept only where `policy`
    /// alone does not give it. `None` while `negation` is supported means
    /// that `policy` is three-valued SQL as written.
    pub(super) logic: Option<Logic>,
    /// Nested closures over this predicate must keep the original TRUE and
    /// FALSE sites. This is required for handwritten SQL by default,
    /// including when a generated relation filter incorporates it.
    pub(super) original_sites: bool,
}

/// The rendering [`ReadPredicate::not`] uses. Each predicate is TRUE, FALSE or
/// UNKNOWN per row, and only TRUE admits. Its admitting rendering may answer
/// FALSE where the predicate is UNKNOWN (a relation's `EXISTS` does), which is
/// harmless under `and` and `or` but not under SQL `NOT`. So each predicate
/// also knows a rendering that is TRUE exactly where it is FALSE, built by
/// De Morgan through `and`/`or` and swapped by `not`.
#[derive(Clone, Debug)]
pub(super) enum Negation {
    /// `NOT (policy)`: the policy is three-valued SQL.
    Sql,
    /// TRUE exactly where the predicate is FALSE, over the same governed
    /// row, with its checked cost.
    Explicit(Policy, Cost),
    /// Built from a part that cannot be negated, or whose negation is over
    /// the composition budget; `not` refuses it.
    Unsupported,
}

/// The rendering TRUE exactly where a predicate is FALSE, with its checked
/// cost, or `None` when the predicate cannot be negated: an empty fragment or
/// conjunction, the deny fallback `1 = 0` (its negation would be a blanket
/// grant), or a negation over the composition budget. Like the predicate, it
/// is SQL over the governed row, measured as the root of a statement over
/// `table` renders it.
pub(super) fn negated(
    backend: DatabaseBackend,
    table: Option<&str>,
    policy: &Policy,
    cost: Cost,
    negation: Negation,
) -> Option<(Policy, Cost)> {
    match negation {
        Negation::Sql => {
            if !policy.negatable() {
                return None;
            }
            reserve(cost.bytes, 1, 16).ok()?;
            let (clause, values) = policy.flatten();
            if contains_match_nothing(&clause.bind(READ_PREDICATE_ROW)) {
                return None;
            }
            let clause = clause.wrapped("NOT (", ")");
            let negated = Cost {
                // A negation nests closures no deeper than what it negates.
                closures: cost.closures,
                ..Cost::of(backend, &clause.bind(&root_row(backend, table))).ok()?
            }
            .check(backend)
            .ok()?;
            let policy = if backend == DatabaseBackend::Mssql && cost.closures != 0 {
                // Keep the logical operand so a nested closure can reuse
                // its numeric verdict through negation.
                Policy::Not(Box::new(policy.clone()))
            } else {
                Policy::Sql {
                    sql: clause,
                    values,
                }
            };
            Some((policy, negated))
        }
        Negation::Explicit(policy, cost) => Some((policy, cost)),
        Negation::Unsupported => None,
    }
}

/// `and`/`or` of two measured policies. A child of the same kind is
/// flattened into the node, so a fold of any length stays one level deep:
/// `(a) OR (b) OR (c)`. Its rendered depth is its deepest child plus one,
/// plus the grouping levels a long chain is rendered with. The cost is not
/// checked here.
pub(super) fn join(left: (Policy, Cost), right: (Policy, Cost), and: bool) -> (Policy, Cost) {
    let (left_cost, right_cost) = (left.1, right.1);
    let mut children = Vec::new();
    let (mut inner, mut inner_units) = (0, 0);
    for (policy, cost) in [left, right] {
        match policy {
            Policy::And(nested) if and && !nested.is_empty() => {
                inner = inner.max(cost.inner);
                inner_units = inner_units.max(cost.inner_units);
                children.extend(nested);
            }
            Policy::Or(nested) if !and && !nested.is_empty() => {
                inner = inner.max(cost.inner);
                inner_units = inner_units.max(cost.inner_units);
                children.extend(nested);
            }
            policy => {
                inner = inner.max(cost.depth);
                inner_units = inner_units.max(cost.units);
                children.push(policy);
            }
        }
    }
    // Each child is wrapped in plain parentheses, one unit each.
    let levels = 1 + super::super::query::filter_chain_levels(children.len());
    let cost = Cost {
        bytes: left_cost
            .bytes
            .saturating_add(right_cost.bytes)
            // Each operand of a balanced pair tree costs at most its own
            // `(` `)`, one separator and one grouping pair: nine bytes
            // with ` AND `, eight with ` OR `.
            .saturating_add(if and { 9 } else { 8 }),
        depth: inner.saturating_add(levels),
        inner,
        units: inner_units.saturating_add(levels),
        inner_units,
        nesting: left_cost.nesting.max(right_cost.nesting),
        relations: left_cost.relations.max(right_cost.relations),
        exists: left_cost.exists.saturating_add(right_cost.exists),
        instances: left_cost.instances.saturating_add(right_cost.instances),
        cases: left_cost.cases.max(right_cost.cases),
        closures: left_cost.closures.max(right_cost.closures),
    };
    let policy = if and {
        Policy::And(children)
    } else {
        Policy::Or(children)
    };
    (policy, cost)
}

/// A validated key relation from `S` to `T` with its target predicate over
/// the related row (anonymous placeholders) and bind values.
struct Relation {
    table: String,
    /// `(target key, source key)` pairs, each one quoted column.
    keys: Vec<(String, String)>,
    /// `<source key> IS NOT NULL` for every key column, over the governed
    /// (source) row.
    present_keys: RowBoundSql,
    predicate: RowBoundSql,
    values: Vec<SqlValue>,
    /// The names a subquery around `predicate`, or around the target's
    /// negation, must not reuse: those they mention and both tables.
    scope: Scope,
}
impl Relation {
    fn new<B, S, T>(keys: &[(&str, &str)], target: &ReadPredicate) -> async_graphql::Result<Self>
    where
        B: OrmBackend,
        S: Entity + 'static,
        T: Entity + 'static,
    {
        if keys.is_empty() || target.entity != TypeId::of::<T>() || target.backend != B::DIALECT {
            return Err(invalid());
        }
        // The target is evaluated in a correlated subquery: a column it
        // does not write through the row could resolve against an outer row.
        if target.unbound {
            return Err(PolicySqlRefusal::UnboundColumn.into());
        }
        ensure_table_name(B::DIALECT, S::TABLE_NAME)?;
        ensure_table_name(B::DIALECT, T::TABLE_NAME)?;
        let mut pairs = Vec::new();
        let mut present_keys = RowBoundSql::default();
        for (source, destination) in keys {
            if validate_column::<B, S>(source).is_err()
                || validate_column::<B, T>(destination).is_err()
            {
                return Err(invalid());
            }
            pairs.push((
                B::DIALECT.delimited_column_identifier(destination),
                B::DIALECT.delimited_column_identifier(source),
            ));
            if !present_keys.pieces.is_empty() {
                present_keys.push_str(" AND ");
            }
            present_keys.push(&row_bound_column(B::DIALECT, source));
            present_keys.push_str(" IS NOT NULL");
        }
        let (predicate, values) = target.policy.flatten();
        // The aliases of this relation enclose the target and, in the
        // relation's negation, the target's own negation: avoid the names
        // of both.
        let mut inside = predicate.bind(READ_PREDICATE_ROW);
        if let Negation::Explicit(negation, _) = &target.negation {
            inside.push(' ');
            inside.push_str(&negation.flatten().0.bind(READ_PREDICATE_ROW));
        }
        let scope = Scope::of(B::DIALECT, &inside)?
            .table(B::DIALECT, S::TABLE_NAME)
            .table(B::DIALECT, T::TABLE_NAME);
        Ok(Self {
            table: B::DIALECT.render_table_identifier_path(T::TABLE_NAME),
            keys: pairs,
            present_keys,
            predicate,
            values,
            scope,
        })
    }

    /// Correlated EXISTS over the related rows where `predicate` (over the
    /// related row) is TRUE. The related row and the derived table each get
    /// an alias that no table or alias in scope has. The source keys refer
    /// to the governed row, which the enclosing context binds.
    fn exists(&self, predicate: &RowBoundSql) -> RowBoundSql {
        let level = self.scope.level(ROW_ALIASES);
        let row = format!("{}{level}", ROW_ALIASES[0]);
        let related = format!("{}{level}", ROW_ALIASES[1]);
        let mut sql = RowBoundSql::sql(format!(
            "EXISTS (SELECT 1 FROM (SELECT * FROM {} AS {row} WHERE {}) AS {related} WHERE ",
            self.table,
            predicate.bind(&row),
        ));
        for (index, (destination, source)) in self.keys.iter().enumerate() {
            if index > 0 {
                sql.push_str(" AND ");
            }
            sql.push_str(&format!("{related}.{destination} = "));
            sql.push_row();
            sql.push_str(&format!(".{source}"));
        }
        sql.push_str(")");
        sql
    }
}

impl ReadPredicate {
    /// A predicate over `policy`, measured and checked against the
    /// composition budget.
    pub(super) fn measured(
        entity: TypeId,
        backend: DatabaseBackend,
        table: Option<&'static str>,
        policy: Policy,
        closures: Option<u32>,
    ) -> async_graphql::Result<Self> {
        let (sql, _) = policy.flatten();
        let mut cost = Cost::of(backend, &sql.bind(&root_row(backend, table)))?;
        // How deep closures nest, where the caller knows it from how the
        // policy was assembled; otherwise as the rendered text shows it.
        if let Some(closures) = closures {
            cost.closures = closures;
        }
        let cost = cost.check(backend)?;
        Ok(Self {
            entity,
            backend,
            table,
            policy,
            unbound: false,
            column_tests_only: false,
            cost,
            negation: Negation::Sql,
            logic: None,
            original_sites: false,
        })
    }

    /// A predicate over one trusted fragment, measured and checked. It is
    /// measured as the root of a statement renders it, where the governed
    /// row's name, the table path, can be longest; inside a subquery the
    /// enclosing predicate is measured again as rendered.
    pub(super) fn fragment(
        entity: TypeId,
        backend: DatabaseBackend,
        table: Option<&'static str>,
        sql: RowBoundSql,
        values: Vec<SqlValue>,
        closures: u32,
    ) -> async_graphql::Result<Self> {
        let cost = Cost {
            // How deep closures nest is known from how the predicate was
            // built; the rendered text gives the rest.
            closures,
            ..Cost::of(backend, &sql.bind(&root_row(backend, table)))?
        }
        .check(backend)?;
        Ok(Self {
            entity,
            backend,
            table,
            policy: Policy::Sql {
                sql,
                values: values.into_iter().map(SqlValue::into_policy_bind).collect(),
            },
            unbound: false,
            column_tests_only: false,
            cost,
            negation: Negation::Sql,
            logic: None,
            original_sites: false,
        })
    }

    /// This predicate as the root of a statement renders it: the governed
    /// row is the entity's table, which is the row the statement reads.
    pub(super) fn root_expression(&self) -> FilterExpression {
        let row = root_row(self.backend, self.table);
        if let Policy::Closure { scalar, .. } = &self.policy {
            let (sql, values) = scalar.as_ref();
            return FilterExpression::trusted_fragment(
                format!("{} = 1", sql.bind(&row)),
                values.clone(),
            );
        }
        self.policy.expression(&row)
    }

    pub(super) fn with_compact_closure(
        mut self,
        scalar: RowBoundSql,
        binds: Vec<SqlValue>,
    ) -> Self {
        let executable = scalar
            .wrapped("", " = 1")
            .bind(&root_row(self.backend, self.table));
        if Cost::of(self.backend, &executable)
            .and_then(|cost| cost.check(self.backend))
            .is_ok()
            && let Policy::Sql { sql, values } = self.policy
        {
            self.policy = Policy::Closure {
                sql,
                values,
                scalar: std::sync::Arc::new((scalar, binds)),
            };
        }
        self
    }

    /// The rendering TRUE exactly where this predicate is FALSE; see
    /// [`negated`].
    fn negated(&self) -> Option<(Policy, Cost)> {
        negated(
            self.backend,
            self.table,
            &self.policy,
            self.cost,
            self.negation.clone(),
        )
    }

    /// Compare a validated persisted physical column with a bound value.
    /// Private and non-filterable columns are accepted; this does not expose
    /// them in GraphQL inputs or grant any field access. Unknown names fail closed.
    pub fn column<B: OrmBackend, T: Entity + 'static>(
        column: &str,
        op: ReadPredicateOp,
        value: SqlValue,
    ) -> async_graphql::Result<Self> {
        validate_column::<B, T>(column)?;
        ensure_table_name(B::DIALECT, T::TABLE_NAME)?;
        let operator = match op {
            ReadPredicateOp::Eq => "=",
            ReadPredicateOp::Ne => "<>",
            ReadPredicateOp::Lt => "<",
            ReadPredicateOp::Lte => "<=",
            ReadPredicateOp::Gt => ">",
            ReadPredicateOp::Gte => ">=",
        };
        Self::fragment(
            TypeId::of::<T>(),
            B::DIALECT,
            Some(T::TABLE_NAME),
            row_bound_column(B::DIALECT, column).wrapped("", &format!(" {operator} ?")),
            vec![value],
            0,
        )
        .map(|predicate| Self {
            column_tests_only: true,
            ..predicate
        })
    }

    /// `column IS NULL` on a validated persisted physical column.
    ///
    /// This is the explicit way to admit (or, with [`Self::not`], to exclude)
    /// rows whose column is NULL. It is two-valued: never UNKNOWN. Private and
    /// non-filterable columns are accepted; unknown names fail closed.
    pub fn is_null<B: OrmBackend, T: Entity + 'static>(
        column: &str,
    ) -> async_graphql::Result<Self> {
        Self::null_test::<B, T>(column, "IS NULL")
    }

    /// `column IS NOT NULL` on a validated persisted physical column.
    ///
    /// Two-valued, like [`Self::is_null`]. Use it where a negated deny list
    /// would be empty: [`Self::not`] refuses to negate an empty `in_list`, and
    /// `is_not_null` states "every row with a value" explicitly.
    pub fn is_not_null<B: OrmBackend, T: Entity + 'static>(
        column: &str,
    ) -> async_graphql::Result<Self> {
        Self::null_test::<B, T>(column, "IS NOT NULL")
    }

    fn null_test<B: OrmBackend, T: Entity + 'static>(
        column: &str,
        test: &str,
    ) -> async_graphql::Result<Self> {
        validate_column::<B, T>(column)?;
        ensure_table_name(B::DIALECT, T::TABLE_NAME)?;
        Self::fragment(
            TypeId::of::<T>(),
            B::DIALECT,
            Some(T::TABLE_NAME),
            row_bound_column(B::DIALECT, column).wrapped("", &format!(" {test}")),
            Vec::new(),
            0,
        )
        .map(|predicate| Self {
            column_tests_only: true,
            ..predicate
        })
    }

    /// Negation: the rows where this predicate is FALSE.
    ///
    /// Predicates use SQL three-valued logic and only TRUE admits a row.
    /// `not(p)` is TRUE exactly when `p` is FALSE; when `p` is UNKNOWN (for
    /// example `column = ?` on a NULL column) the negation stays UNKNOWN and
    /// does not admit the row. A comparison is FALSE only when it would be
    /// FALSE whatever value a NULL column held, so negation never admits a row
    /// on the strength of a NULL. Double negation is the identity and the rule
    /// holds inside any `and`/`or` tree. Only SQL evaluates policies: reads,
    /// counts, keyset and connection pages, authorized scans, search and
    /// subscription delivery re-reads all render the same clause. To admit
    /// NULL rows, say so explicitly:
    /// `p.not()?.or(ReadPredicate::is_null::<B, T>("column")?)?`.
    ///
    /// A column comparison, NULL test, generated filter or closure renders as
    /// `NOT (...)` with the inner bind values in their original order.
    /// [`Self::related`] is three-valued, so its negation never admits a row
    /// whose relation key is NULL or whose related rows leave the target
    /// UNKNOWN, also inside `and`/`or` under a `not` (De Morgan); see there
    /// for the rendering. To allow absent or matching rows, compose
    /// `exists_any.not()?.or(exists_matching)?`.
    ///
    /// Refused with `AUTHORIZATION_MISCONFIGURED`:
    /// - empty inner fragments or conjunctions;
    /// - a predicate that renders the deny fallback `1 = 0` anywhere,
    ///   including inside a relation: an empty `in_list` or `or` list, a
    ///   generated filter that fails validation (for example a list over
    ///   [`crate::graphql::filters::MAX_FILTER_LIST_OPERANDS`] operands), or
    ///   an invalid filter value. Its negation would be a blanket grant. Omit
    ///   the term, or use [`Self::is_not_null`] or
    ///   [`ReadVisibility::Unrestricted`] deliberately;
    /// - a negation over the composition budget.
    #[allow(clippy::should_implement_trait)] // Fallible policy construction.
    pub fn not(self) -> async_graphql::Result<Self> {
        let Self {
            entity,
            backend,
            table,
            policy,
            unbound,
            column_tests_only,
            cost,
            negation,
            logic,
            original_sites,
        } = self;
        let (negated, negated_cost) =
            negated(backend, table, &policy, cost, negation).ok_or_else(invalid)?;
        Ok(Self {
            entity,
            backend,
            table,
            policy: negated,
            unbound,
            column_tests_only,
            cost: negated_cost,
            negation: Negation::Explicit(policy, cost),
            // The negation of three-valued SQL is three-valued SQL.
            logic: logic.map(Logic::not),
            original_sites,
        })
    }

    /// Test support: disable shared rendering for nested closures over
    /// this predicate or any predicate composed from it. The nested
    /// closures test the target for TRUE and FALSE separately for the
    /// governed and reached rows.
    #[doc(hidden)]
    pub fn __gom_original_closure_rendering(mut self) -> Self {
        self.original_sites = true;
        self
    }

    /// Reject filters requiring residual Rust matching on this backend. A partial
    /// policy must supply a SQL-only prefilter and retain its row callback.
    pub fn from_filter<B: OrmBackend, F: ReadVisibilityFilter>(
        filter: &F,
    ) -> async_graphql::Result<Self> {
        if F::backend() != B::DIALECT || filter.requires_in_memory_filtering(B::DIALECT) {
            return Err(invalid());
        }
        let (policy, bound) = filter_policy(B::DIALECT, filter)?;
        let policy = policy.ok_or_else(invalid)?;
        match F::table_name() {
            Some(table) => ensure_table_name(B::DIALECT, table)?,
            // The governed row is the entity's table at the root; without
            // the table it could not be named.
            None if policy.holds_row() => return Err(PolicySqlRefusal::MissingTable.into()),
            None => {}
        }
        Ok(Self {
            unbound: !bound,
            original_sites: !filter.is_stable_for_closure(),
            ..Self::measured(
                F::entity_type_id(),
                B::DIALECT,
                F::table_name(),
                policy,
                None,
            )?
        })
    }

    /// A parameterized relation test over validated persisted columns: "some
    /// related row matches `target`". `keys` maps source columns to target
    /// columns; composite keys are supported. Target restrictions come from a
    /// typed target predicate. This is an explicit equality relation, not a
    /// named relation resolver: include any discriminator constraints in
    /// source/target predicates yourself. Target entity/row policies are not
    /// implicit grants; the policy owns this join.
    ///
    /// The relation is three-valued, so it composes with [`Self::not`], `and`
    /// and `or` under the same rule as every other predicate. For each source
    /// row it is:
    ///
    /// - UNKNOWN when any source key column is NULL: the relation cannot be
    ///   evaluated;
    /// - TRUE when a related row has `target` TRUE;
    /// - UNKNOWN when no related row has `target` TRUE but one has it UNKNOWN
    ///   (it might match);
    /// - FALSE otherwise, including when there is no related row at all.
    ///
    /// Only TRUE admits a row, so it renders as the plain correlated
    /// `EXISTS (<related rows where target>)`. A negation, including one that
    /// reaches the relation through `and`/`or`, renders the rows where the
    /// relation is FALSE: `<every key IS NOT NULL> AND NOT EXISTS (<related
    /// rows where target is TRUE or UNKNOWN>)`. It never admits a row whose key
    /// is NULL or whose related rows only leave `target` UNKNOWN. To admit rows
    /// with a NULL key, add [`Self::is_null`] on the key with `or`. Both forms
    /// are single correlated subqueries that use an index on the target key
    /// (PostgreSQL plans the negation as an anti-join). Each form binds the
    /// target's values once.
    ///
    /// A target that renders the deny fallback `1 = 0` (such as an empty
    /// `in_list`) is accepted here, because the admitting form only denies
    /// with it; [`Self::not`] refuses to negate such a relation.
    pub fn related<B, S, T>(keys: &[(&str, &str)], target: Self) -> async_graphql::Result<Self>
    where
        B: OrmBackend,
        S: Entity + 'static,
        T: Entity + 'static,
    {
        reserve(target.cost.bytes, 1, 1024)?;
        let closures = target.cost.closures;
        let relation = Relation::new::<B, S, T>(keys, &target)?;
        let source_row = root_row(B::DIALECT, Some(S::TABLE_NAME));
        // How deep closures nest is known from the target; the rendered
        // text, as the root of a statement over the source, gives the rest.
        let measure = |clause: &RowBoundSql| {
            Cost {
                closures,
                ..Cost::of(B::DIALECT, &clause.bind(&source_row))?
            }
            .check(B::DIALECT)
        };
        let clause = relation.exists(&relation.predicate);
        let cost = measure(&clause)?;
        // Related rows where the target is TRUE or UNKNOWN: not FALSE. The
        // target's FALSE rows are SQL over the related row, bound to that
        // row's alias like the target itself.
        let negation = match target.negated() {
            Some((false_rows, false_cost))
                if reserve(
                    false_cost.bytes,
                    1,
                    2048 + relation.present_keys.bind(&source_row).len(),
                )
                .is_ok() =>
            {
                let (false_rows, values) = false_rows.flatten();
                let mut clause = relation.present_keys.clone();
                clause.push_str(" AND NOT ");
                clause.push(
                    &relation.exists(&false_rows.wrapped("CASE WHEN ", " THEN 0 ELSE 1 END = 1")),
                );
                match measure(&clause) {
                    Ok(cost) => Negation::Explicit(
                        Policy::Sql {
                            sql: clause,
                            values,
                        },
                        cost,
                    ),
                    Err(_) => Negation::Unsupported,
                }
            }
            _ => Negation::Unsupported,
        };
        // A relation that can be negated has every truth value defined: keep
        // its structure for a closure that takes it as a target.
        let logic = matches!(negation, Negation::Explicit(..)).then(|| {
            Logic::Relation(Box::new(RelationLogic {
                table: relation.table.clone(),
                keys: relation.keys.clone(),
                present_keys: relation.present_keys.clone(),
                target: target.logic.unwrap_or(Logic::Sql(target.policy)),
                tables: [S::TABLE_NAME, T::TABLE_NAME],
            }))
        });
        Ok(Self {
            entity: TypeId::of::<S>(),
            backend: B::DIALECT,
            table: Some(S::TABLE_NAME),
            policy: Policy::Sql {
                sql: clause,
                values: relation.values,
            },
            unbound: false,
            column_tests_only: false,
            cost,
            negation,
            logic,
            original_sites: target.original_sites,
        })
    }

    /// Fail-closed absence: "no related row can match `target`". Exactly
    /// `ReadPredicate::related::<B, S, T>(keys, target)?.not()`.
    ///
    /// `keys` and `target` are validated as for [`Self::related`], and as
    /// there the policy owns the join: target row policies are not imported,
    /// and a hidden target row counts like any other. The outcome reveals
    /// what `related(keys, target)` reveals plus whether some related row has
    /// `target` UNKNOWN (a hidden one included), and that case fails closed:
    /// it can deny a row, never admit one. For each source row it is:
    ///
    /// - UNKNOWN when any source key column is NULL: the relation cannot be
    ///   evaluated, so the row is not admitted;
    /// - FALSE when a related row has `target` TRUE;
    /// - UNKNOWN when no related row has `target` TRUE but one has it UNKNOWN
    ///   (it might match), so the row is not admitted;
    /// - TRUE otherwise, including when there is no related row at all.
    ///
    /// `not_related(keys, p).not()?` therefore admits the same rows as
    /// `related(keys, p)`. To admit rows with a NULL key, add
    /// `.or(ReadPredicate::is_null::<B, S>("key")?)?` explicitly.
    ///
    /// It renders as `<every key IS NOT NULL> AND NOT EXISTS (<related rows
    /// where target is TRUE or UNKNOWN>)` on SQLite, PostgreSQL and SQL
    /// Server, binding the target's values once. A target that cannot be
    /// negated, such as one that renders the deny fallback `1 = 0` (an empty
    /// `in_list`), is refused with `AUTHORIZATION_MISCONFIGURED`, as for
    /// [`Self::not`].
    pub fn not_related<B, S, T>(keys: &[(&str, &str)], target: Self) -> async_graphql::Result<Self>
    where
        B: OrmBackend,
        S: Entity + 'static,
        T: Entity + 'static,
    {
        Self::related::<B, S, T>(keys, target)?.not()
    }

    /// Existential closure: "some row reachable from this one matches
    /// `target`", following at most [`READ_PREDICATE_CLOSURE_DEFAULT_DEPTH`]
    /// hops.
    ///
    /// The same as [`Self::related_closure_within`] with
    /// [`ReadPredicateQuantifier::Any`] and the default bound. See there for
    /// the walk, the NULL, cycle and depth rules, and visibility.
    pub fn related_closure<B, T>(keys: &[(&str, &str)], target: Self) -> async_graphql::Result<Self>
    where
        B: OrmBackend,
        T: Entity + 'static,
    {
        Self::related_closure_within::<B, T>(
            ReadPredicateQuantifier::Any,
            keys,
            target,
            READ_PREDICATE_CLOSURE_DEFAULT_DEPTH,
        )
    }

    /// Universal closure: "every row reachable from this one matches
    /// `target`", that is "no reachable row fails `target`", following at
    /// most [`READ_PREDICATE_CLOSURE_DEFAULT_DEPTH`] hops.
    ///
    /// The same as [`Self::related_closure_within`] with
    /// [`ReadPredicateQuantifier::All`] and the default bound. It is
    /// fail-closed: an UNKNOWN `target` anywhere in the closure, or a walk
    /// that cannot be completed, never admits the row.
    pub fn related_closure_all<B, T>(
        keys: &[(&str, &str)],
        target: Self,
    ) -> async_graphql::Result<Self>
    where
        B: OrmBackend,
        T: Entity + 'static,
    {
        Self::related_closure_within::<B, T>(
            ReadPredicateQuantifier::All,
            keys,
            target,
            READ_PREDICATE_CLOSURE_DEFAULT_DEPTH,
        )
    }

    /// A transitive-closure relation over one entity `T`, quantified over
    /// the rows it reaches and bounded to `max_depth` hops.
    ///
    /// **The walk.** `keys` maps pointer columns to key columns, in the
    /// `(source, target)` order of [`Self::related`]: one hop goes from a
    /// row to every row whose key columns equal this row's pointer columns.
    /// A parent chain is `&[("parent_id", "id")]`; swapping the pair walks
    /// to descendants instead. Each leaf has an unreachable step because its
    /// non-NULL key matches no child pointer. A walk that reaches a leaf
    /// cannot admit under `related_closure_all` or a negated
    /// `related_closure`. Composite keys are supported, and columns are
    /// validated as for `related`. The closure is reflexive: it holds the
    /// row itself (depth 0) and every row reached in 1 to `max_depth` hops.
    /// A pointer reaches every row with an equal key, so with a non-unique
    /// key the walk fans out exactly as `related` does for one hop. Use a
    /// unique key, normally the primary key, for a parent chain.
    ///
    /// **Three-valued result.** Per row, with "complete" defined below:
    ///
    /// - [`ReadPredicateQuantifier::Any`] is TRUE when some reached row has
    ///   `target` TRUE; FALSE when the walk is complete and every reached row
    ///   has `target` FALSE; UNKNOWN otherwise.
    /// - [`ReadPredicateQuantifier::All`] is FALSE when some reached row has
    ///   `target` FALSE; TRUE when the walk is complete and every reached row
    ///   has `target` TRUE; UNKNOWN otherwise.
    ///
    /// Only TRUE admits a row, so an UNKNOWN `target` anywhere in the
    /// closure, or an incomplete walk, never admits under `All` and never
    /// lets a negation admit. The forms are duals: `All(p)` admits exactly
    /// the rows `Any(p.not()?).not()?` admits. Both compose with
    /// [`Self::not`], `and` and `or` under the same rule as every other
    /// predicate. "No reachable row fails `p`" is `All(p)`; `Any(p).not()?`
    /// admits a row only when the walk is complete and no reached row has
    /// `p` TRUE or UNKNOWN.
    ///
    /// **Complete walk.** The walk is complete when every pointer it found
    /// was followed to an existing row. It is incomplete, and the result is
    /// therefore never FALSE for `Any` or TRUE for `All`, when a reached row
    /// has:
    ///
    /// - a partially NULL composite pointer (an ambiguous step);
    /// - a non-NULL pointer that no row's key matches (an unreachable step);
    /// - a non-NULL pointer at depth `max_depth` that leads outside the rows
    ///   already reached (the depth bound cut the walk short).
    ///
    /// A pointer whose columns are all NULL ends the walk at that row: this
    /// is how a root is represented, and it is complete.
    ///
    /// **Cycles** terminate: the walk is bounded by `max_depth`, and it
    /// discards duplicate rows. A cycle, a self-loop included, is complete
    /// once `max_depth` is at least its length, because every pointer on it
    /// then leads back to a reached row.
    ///
    /// **Depth bound.** `max_depth` must be between 1 and
    /// [`READ_PREDICATE_CLOSURE_MAX_DEPTH`], or
    /// [`READ_PREDICATE_CLOSURE_MSSQL_MAX_DEPTH`] on SQL Server; the shorthand
    /// constructors use [`READ_PREDICATE_CLOSURE_DEFAULT_DEPTH`] on every
    /// backend. A hop bound does not cap how many rows a non-unique pointer
    /// matches. Even when the walk deduplicates pointers at each level, the
    /// join visits all fan-out matches before deduplicating. For example, a
    /// count over N rows sharing a key can process on the order of
    /// N² × `max_depth` matches. Index the key columns and prefer a unique key.
    /// Hitting the bound makes the walk incomplete: `All` is then never TRUE (it fails
    /// closed), and `Any` is TRUE only if a matching row was found within
    /// the bound, otherwise UNKNOWN, so the row is not admitted and a
    /// negation does not admit it either.
    ///
    /// **Visibility.** As with `related`, the policy owns the walk: no row
    /// policy is imported, and a row hidden by its own policy is reached,
    /// tested and followed like any other. Hop by hop the result reveals
    /// what `related` and [`Self::not_related`] reveal: whether a reached row
    /// matches `target`, and whether one might (UNKNOWN). It also reveals
    /// whether the walk was complete. Those extra facts only ever make the
    /// result UNKNOWN, so they can deny a row, never admit one. Neither form
    /// returns columns of reached rows.
    ///
    /// **Rendering.** A correlated scalar subquery, used wherever the policy
    /// clause is applied: reads, counts, aggregates, keyset and connection
    /// pages, search and subscription delivery re-reads. A stable target
    /// that holds another closure can be written once: its verdict is
    /// computed per governed or reached row from one projection of the
    /// columns it reads. This covers built-in column comparisons and NULL
    /// tests, stable filters, relations and their `and`, `or` and `not`.
    /// In nested compositions, handwritten fragments keep separate TRUE and
    /// FALSE evaluation sites unless the host supplies a stability guarantee
    /// via [`ReadVisibilityFilter::is_stable_for_closure`]. This also covers
    /// fragments inside relations and generated relation filters. Nested
    /// targets with unsupported negation or a deny fallback also keep the
    /// original rendering. PostgreSQL standalone closures evaluate a native
    /// Boolean target once at the anchor and once per reached row in the
    /// recursive step. SQL Server tests scalar conditions
    /// for TRUE and FALSE and requires projected column names to be ASCII
    /// and distinct without regard to case. SQLite and PostgreSQL carry
    /// the truth in the recursive tuple so collation-equal pointers with
    /// distinct truths are followed separately.
    /// SQLite and PostgreSQL render a
    /// `WITH RECURSIVE` common table expression. SQL Server does not allow a
    /// common table expression inside a subquery, so there the walk is
    /// unrolled into a breadth-first search with one nested derived table and
    /// one correlated `OUTER APPLY` lookup per hop. Each level keeps only the
    /// distinct pointers reached so far.
    /// No backend evaluates the closure in
    /// memory or for the whole table. Other backends are refused.
    ///
    /// **Composition limits.** A closure inside a closure evaluates the inner
    /// walk for every row the outer walk reaches, so execution cost can
    /// multiply with each level. At most
    /// [`READ_PREDICATE_CLOSURE_MAX_NESTING`] closures may nest, through any
    /// relations, negations, `and` and `or`; the rendered SQL may not exceed
    /// [`READ_PREDICATE_MAX_RENDERED_BYTES`]. On SQL Server, the policy's
    /// subqueries may nest at most [`READ_PREDICATE_MSSQL_MAX_NESTING`]
    /// levels. Each `related` around a closure adds two levels, and the
    /// relation and weighted nesting budgets also apply.
    ///
    /// Refused with `AUTHORIZATION_MISCONFIGURED`: unsupported backends,
    /// `max_depth` outside the range above, a composition over the limits
    /// above, empty or
    /// unknown key columns, a target for another entity or backend, and an
    /// empty target. A target that renders the deny fallback `1 = 0` is
    /// accepted, as for `related`, because the positive forms only deny with
    /// it; [`Self::not`] refuses to negate such a closure.
    pub fn related_closure_within<B, T>(
        quantifier: ReadPredicateQuantifier,
        keys: &[(&str, &str)],
        target: Self,
        max_depth: u32,
    ) -> async_graphql::Result<Self>
    where
        B: OrmBackend,
        T: Entity + 'static,
    {
        let limit = match B::DIALECT {
            DatabaseBackend::Sqlite | DatabaseBackend::Postgres => READ_PREDICATE_CLOSURE_MAX_DEPTH,
            DatabaseBackend::Mssql => READ_PREDICATE_CLOSURE_MSSQL_MAX_DEPTH,
            _ => 0,
        };
        if !(1..=limit).contains(&max_depth) || !target.policy.negatable() {
            return Err(invalid());
        }
        // Nested closures multiply the work of the walk even when the SQL
        // shares the target expression. Keep the independent depth cap.
        if target.cost.closures >= READ_PREDICATE_CLOSURE_MAX_NESTING {
            return Err(invalid());
        }
        let walk = if B::DIALECT == DatabaseBackend::Mssql {
            max_depth as usize * (1024 + 256 * keys.len())
        } else {
            0
        };
        let overhead = 4096 + walk;
        reserve(0, 0, overhead)?;
        let closures = target.cost.closures;
        let relation = Relation::new::<B, T, T>(keys, &target)?;
        let target_sql = relation.predicate.bind(READ_PREDICATE_ROW);
        if target_sql.trim().is_empty() {
            return Err(invalid());
        }
        let negation = match &target.negation {
            Negation::Unsupported => Negation::Unsupported,
            Negation::Sql | Negation::Explicit(..) => Negation::Sql,
        };
        let dialect = B::DIALECT;
        let cte = format!(
            "{}{}",
            CLOSURE_ALIASES[0],
            relation.scope.level(CLOSURE_ALIASES)
        );
        let render = |truth: &RowBoundSql, columns: Option<&[String]>| {
            if dialect == DatabaseBackend::Mssql {
                render_mssql_closure(
                    dialect,
                    &relation.table,
                    &cte,
                    keys,
                    quantifier,
                    truth,
                    columns,
                    max_depth,
                )
            } else {
                render_recursive_closure(
                    dialect,
                    &relation.table,
                    &cte,
                    keys,
                    quantifier,
                    truth,
                    columns,
                    max_depth,
                )
            }
        };

        // Share the nested target's verdict only when its SQL is stable and
        // has defined FALSE rows. Keep match-nothing terms (including empty
        // disjunctions) in the original rendering so negation still refuses
        // them, and SQL Server never aggregates an empty VALUES list.
        if closures != 0
            && !target.original_sites
            && !matches!(target.negation, Negation::Unsupported)
            && reserve(target.cost.bytes, 1, overhead).is_ok()
            && !contains_match_nothing(&target_sql)
        {
            let logic = target
                .logic
                .clone()
                .unwrap_or_else(|| Logic::Sql(target.policy.clone()));
            let mut values = Vec::new();
            let mut budget = READ_PREDICATE_MAX_RENDERED_BYTES - overhead;
            if let Ok(truth) = logic.truth(
                dialect,
                &cte,
                target.column_tests_only,
                &mut budget,
                &mut values,
            ) && let Some(columns) =
                closure_columns(dialect, &truth).filter(|cols| !cols.is_empty())
            {
                let scalar = render(&truth, Some(&columns));
                if let Ok(mut predicate) = Self::fragment(
                    TypeId::of::<T>(),
                    dialect,
                    Some(T::TABLE_NAME),
                    scalar.wrapped("", " = 1"),
                    values.clone(),
                    closures + 1,
                ) {
                    predicate.negation = negation;
                    predicate.column_tests_only = target.column_tests_only;
                    return Ok(predicate.with_compact_closure(scalar, values));
                }
            }
        }

        // The rows where the target is FALSE. `NOT (target)` is exact for a
        // target SQL negates. A three-valued relation target supplies its own
        // FALSE rows. A target that cannot be negated still decides which
        // rows the closure admits, so it keeps `NOT`, and the closure then
        // refuses negation.
        let explicit = match &target.negation {
            Negation::Explicit(policy, cost) => Some((policy.flatten(), cost.bytes)),
            Negation::Sql | Negation::Unsupported => None,
        };
        let false_bytes = explicit
            .as_ref()
            .map_or(target.cost.bytes.saturating_add(8), |(_, bytes)| *bytes);
        reserve(target.cost.bytes.saturating_add(false_bytes), 2, overhead)?;
        let uses_native_truth = explicit.is_none();
        let (false_rows, false_values) = match explicit {
            Some(((sql, values), _)) => (sql.wrapped("(", ")"), values),
            None => (
                relation.predicate.wrapped("NOT (", ")"),
                relation.values.clone(),
            ),
        };
        // The original composition carries separate TRUE and FALSE tests
        // for the governed row and the reached rows.
        let legacy_truth = truth(&relation.predicate, &false_rows);
        let mut legacy_values = relation.values.clone();
        legacy_values.extend(false_values);
        let mut values = legacy_values.clone();
        values.extend_from_within(..);
        let mut predicate = Self::fragment(
            TypeId::of::<T>(),
            dialect,
            Some(T::TABLE_NAME),
            render(&legacy_truth, None).wrapped("", " = 1"),
            values,
            closures + 1,
        )?;
        predicate.negation = negation;
        predicate.column_tests_only = target.column_tests_only;
        predicate.original_sites = target.original_sites;
        // SQLite keeps the original standalone and fallback forms. SQL
        // Server keeps the original sites for an unstable target.
        if dialect == DatabaseBackend::Sqlite
            || (dialect == DatabaseBackend::Mssql && target.original_sites)
        {
            return Ok(predicate);
        }

        let (compact_truth, mut compact_values) = match &target.policy {
            Policy::Closure { scalar, .. }
                if target.column_tests_only && !target.original_sites =>
            {
                // A closure already returns nullable 0/1. Convert that
                // scalar to the aggregate's 0/1/2 encoding without a
                // second walk to find its FALSE rows. ISNULL avoids SQL
                // Server rewriting COALESCE into a repeated subquery.
                let (sql, values) = scalar.as_ref();
                let prefix = if dialect == DatabaseBackend::Mssql {
                    "ISNULL(2 * "
                } else {
                    "COALESCE(2 * "
                };
                (sql.wrapped(prefix, ", 1)"), values.clone())
            }
            _ if closures != 0 => return Ok(predicate),
            _ if dialect == DatabaseBackend::Postgres && uses_native_truth => {
                // The standalone PostgreSQL renderer has always evaluated
                // native Boolean targets once per walk row. Keep the
                // separate TRUE/FALSE SQL above for composition only.
                let mut values = Vec::new();
                let sql = sql_truth(
                    dialect,
                    &target.policy,
                    &cte,
                    target.column_tests_only,
                    &mut values,
                );
                (sql, values)
            }
            _ if dialect == DatabaseBackend::Postgres => return Ok(predicate),
            _ => (legacy_truth, legacy_values),
        };
        let compact_sql = if dialect == DatabaseBackend::Postgres {
            // PostgreSQL evaluates the scalar at the anchor and the
            // recursive step, in SQL order. Its recursive tuple carries the
            // truth, as in the original rendering.
            compact_values.extend_from_within(..);
            render(&compact_truth, None)
        } else {
            // SQL Server: both renderings walk pointers only.
            let Some(columns) = closure_columns(dialect, &compact_truth) else {
                return Ok(predicate);
            };
            render(&compact_truth, Some(&columns))
        };
        Ok(predicate.with_compact_closure(compact_sql, compact_values))
    }

    /// Combine with `other` so a row must satisfy both predicates (SQL `AND`).
    /// Returns `AUTHORIZATION_MISCONFIGURED` when the predicates were built for
    /// different entities or backends, or when the combined predicate exceeds the
    /// rendering budgets (rendered size, expression depth, relation and closure
    /// nesting). Nothing is evaluated against a database here.
    pub fn and(self, other: Self) -> async_graphql::Result<Self> {
        self.combine(other, true)
    }
    /// Combine with `other` so a row may satisfy either predicate (SQL `OR`). Fails
    /// exactly as [`Self::and`] does: `AUTHORIZATION_MISCONFIGURED` for mismatched
    /// entities or backends, or when the combined predicate exceeds the rendering
    /// budgets.
    pub fn or(self, other: Self) -> async_graphql::Result<Self> {
        self.combine(other, false)
    }
    fn combine(self, other: Self, and: bool) -> async_graphql::Result<Self> {
        if self.entity != other.entity || self.backend != other.backend {
            return Err(invalid());
        }
        let backend = self.backend;
        // One entity has one table; a side without it refers to no
        // governed row.
        let table = self.table.or(other.table);
        let unbound = self.unbound || other.unbound;
        // De Morgan: `a AND b` is FALSE where either is FALSE, `a OR b` where
        // both are. Two SQL-negatable operands stay SQL-negatable, so nothing
        // is rendered for an ordinary fold.
        let negation = match (self.negation, other.negation) {
            (Negation::Sql, Negation::Sql) => Negation::Sql,
            (left, right) => match (
                negated(backend, table, &self.policy, self.cost, left),
                negated(backend, table, &other.policy, other.cost, right),
            ) {
                (Some(left), Some(right)) => {
                    let (policy, cost) = join(left, right, !and);
                    match cost.check(backend) {
                        Ok(cost) => Negation::Explicit(policy, cost),
                        Err(_) => Negation::Unsupported,
                    }
                }
                _ => Negation::Unsupported,
            },
        };
        // Two operands that are three-valued SQL combine into three-valued
        // SQL. Otherwise keep the structure of both.
        let logic = match (self.logic, other.logic) {
            (None, None) => None,
            (left, right) => Some(Logic::join(
                left.unwrap_or_else(|| Logic::Sql(self.policy.clone())),
                right.unwrap_or_else(|| Logic::Sql(other.policy.clone())),
                and,
            )),
        };
        let (policy, cost) = join((self.policy, self.cost), (other.policy, other.cost), and);
        Ok(Self {
            entity: self.entity,
            backend,
            table,
            unbound,
            column_tests_only: self.column_tests_only && other.column_tests_only,
            policy,
            cost: cost.check(backend)?,
            negation,
            logic,
            original_sites: self.original_sites || other.original_sites,
        })
    }
}
