use super::super::*;
use super::budget::{Cost, reserve};
use super::policy_sql::{
    PolicySqlRefusal, ROW_ALIASES, Scope, ensure_table_name, filter_policy, filter_policy_at_clock,
};
use super::predicate::ReadPredicate;
use super::row_sql::{Policy, READ_PREDICATE_ROW, ReadVisibilityFilter, RowBoundSql};
use super::{input_error, invalid, query_error};
use std::any::TypeId;

/// The most rendered policy SQL, in bytes, that the generated relation
/// filters and relation-count orderings of one statement may add together.
/// Each fragment is also checked like a [`ReadPredicate`]; this caps their
/// sum, so a request with many where-input nodes cannot multiply a large
/// policy into one oversized statement. Exceeding it is refused with
/// `AUTHORIZATION_MISCONFIGURED` before the statement is rendered.
pub const READ_PREDICATE_MAX_STATEMENT_RELATION_BYTES: usize = 1 << 20;

/// The most relations (`EXISTS (SELECT ...)` subqueries, closures at
/// [`READ_PREDICATE_CLOSURE_RELATION_WEIGHT`], and one per relation-count
/// ordering) that the generated relation filters and count orderings of one
/// statement may add together on SQLite and PostgreSQL. With the entity's
/// own policy (at most [`READ_PREDICATE_MAX_RELATIONS`]), a statement holds
/// at most 192. On a PostgreSQL server capped at 4 GB, every shape probed at
/// these limits ran, peaking at about 470 MB of server memory; the slowest
/// took about 8 s on 60 rows, so set `statement_timeout` as well.
pub const READ_PREDICATE_MAX_STATEMENT_RELATIONS: u32 = MAX_STATEMENT_RELATIONS;
const MAX_STATEMENT_RELATIONS: u32 = 64;

/// As [`READ_PREDICATE_MAX_STATEMENT_RELATIONS`], on SQL Server. With the
/// entity's own policy (at most [`READ_PREDICATE_MSSQL_MAX_RELATIONS`]), a
/// statement holds at most 14. With these limits lifted, statements on the
/// owned server failed with error 8623 from 29 relations (deep relation
/// chains on both sides) and 32 (relations to many children combined with
/// `and`), and closure-heavy statements from 28; the limit leaves twice that
/// margin. Plan-resource errors on untested shapes remain
/// possible: they fail the read.
pub const READ_PREDICATE_MSSQL_MAX_STATEMENT_RELATIONS: u32 = MSSQL_MAX_STATEMENT_RELATIONS;
const MSSQL_MAX_STATEMENT_RELATIONS: u32 = 5;

/// The most terms a generated `orderBy` list may hold. Each relation-count
/// term adds a correlated `COUNT(*)` subquery; a longer list is refused as
/// invalid input.
pub const MAX_ORDER_BY_TERMS: usize = 16;

/// Per-statement budget threaded through generated where-input and ordering
/// preparation: where-input nodes left, and relation policy SQL added so far.
#[doc(hidden)]
#[derive(Debug)]
pub struct RelationFilterBudget {
    nodes: usize,
    bytes: usize,
    relations: u32,
}
impl Default for RelationFilterBudget {
    fn default() -> Self {
        Self::new()
    }
}
impl RelationFilterBudget {
    /// The budget for one statement: 128 where-input nodes.
    pub fn new() -> Self {
        Self {
            nodes: 128,
            bytes: 0,
            relations: 0,
        }
    }
    /// Spend one where-input node; false once none are left.
    pub fn take_node(&mut self) -> bool {
        if self.nodes == 0 {
            return false;
        }
        self.nodes -= 1;
        true
    }
    /// Check a rendered relation fragment and add it to this statement.
    pub(super) fn charge<B: OrmBackend>(&mut self, fragment: &str) -> async_graphql::Result<()> {
        self.charge_with::<B>(fragment, 0)
    }
    /// As [`Self::charge`], adding `extra` relations: a count ordering's own
    /// correlated `COUNT(*)` subquery counts as one.
    pub(super) fn charge_with<B: OrmBackend>(
        &mut self,
        fragment: &str,
        extra: u32,
    ) -> async_graphql::Result<()> {
        let cost = Cost::of(B::DIALECT, fragment)?.check(B::DIALECT)?;
        self.bytes = self.bytes.saturating_add(cost.bytes);
        self.relations = self
            .relations
            .saturating_add(cost.relation_weight(B::DIALECT))
            .saturating_add(extra);
        let relations = if B::DIALECT == DatabaseBackend::Mssql {
            MSSQL_MAX_STATEMENT_RELATIONS
        } else {
            MAX_STATEMENT_RELATIONS
        };
        if self.bytes > READ_PREDICATE_MAX_STATEMENT_RELATION_BYTES || self.relations > relations {
            return Err(invalid());
        }
        Ok(())
    }
}

type ClockRelationRenderer =
    std::sync::Arc<dyn Fn(PolicyClock) -> (Vec<RowBoundSql>, Vec<SqlValue>) + Send + Sync>;

/// Clock-rebindable renderer paired with a prepared relation filter entry in
/// `__gom_related`, stored separately so `__gom_related` keeps its original
/// `(Vec<RowBoundSql>, Vec<SqlValue>)` map type.
#[doc(hidden)]
#[derive(Clone)]
pub struct PreparedRelationClock {
    render_at_clock: ClockRelationRenderer,
}

impl std::fmt::Debug for PreparedRelationClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedRelationClock")
            .finish_non_exhaustive()
    }
}

impl PreparedRelationClock {
    /// Render the prepared relation clauses and bind values at `clock`.
    pub fn render(&self, clock: PolicyClock) -> (Vec<RowBoundSql>, Vec<SqlValue>) {
        (self.render_at_clock)(clock)
    }
}

/// Request-authorized nested relation predicate stored on a generated
/// `WhereInput`. When any nested alternative references a clock-dependent
/// derived scalar, carries a clock-rebindable renderer so cursor-pinned
/// authorized pages evaluate the nested `EXISTS` subquery at the verified
/// pinned clock instead of the current request clock.
#[doc(hidden)]
#[derive(Clone)]
pub struct PreparedRelationFilter {
    default: (Vec<RowBoundSql>, Vec<SqlValue>),
    render_at_clock: Option<ClockRelationRenderer>,
}

impl std::fmt::Debug for PreparedRelationFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedRelationFilter")
            .field("default", &self.default)
            .field("clock_rebindable", &self.render_at_clock.is_some())
            .finish()
    }
}

impl PreparedRelationFilter {
    /// Whether every clause is stable for recursive read-predicate closures.
    pub fn is_stable_for_closure(&self) -> bool {
        !self.default.0.is_empty()
            && self
                .default
                .0
                .iter()
                .all(RowBoundSql::is_stable_relation_clause)
    }

    /// Render the prepared relation clauses and bind values, re-evaluating any
    /// clock-dependent nested filters at `clock` when supplied.
    pub fn render(&self, clock: Option<PolicyClock>) -> (Vec<RowBoundSql>, Vec<SqlValue>) {
        if let (Some(clock), Some(render)) = (clock, &self.render_at_clock) {
            return render(clock);
        }
        self.default.clone()
    }

    /// Split into the default `(Vec<RowBoundSql>, Vec<SqlValue>)` tuple and
    /// optional clock-rebindable renderer.
    pub fn into_parts(
        self,
    ) -> (
        (Vec<RowBoundSql>, Vec<SqlValue>),
        Option<PreparedRelationClock>,
    ) {
        (
            self.default,
            self.render_at_clock
                .map(|render_at_clock| PreparedRelationClock { render_at_clock }),
        )
    }
}

impl From<(Vec<RowBoundSql>, Vec<SqlValue>)> for PreparedRelationFilter {
    fn from(default: (Vec<RowBoundSql>, Vec<SqlValue>)) -> Self {
        Self {
            default,
            render_at_clock: None,
        }
    }
}

/// Internal authorization bridge for generated static collection filters.
/// Only complete SQL visibility is accepted; callback policies fail closed.
///
/// The returned clauses refer to the source row as a value: the generated
/// filter binds each one with [`RowBoundSql::bind`] to the row it is
/// rendered for.
#[doc(hidden)]
pub async fn prepare_static_relation_filter<B, S, T, F>(
    ctx: &async_graphql::Context<'_>,
    relation_name: &'static str,
    relation_rust_name: &'static str,
    keys: &[(&str, &str)],
    alternatives: &[F],
    budget: &mut RelationFilterBudget,
) -> async_graphql::Result<PreparedRelationFilter>
where
    B: OrmBackend,
    S: Entity + 'static,
    T: Entity + super::super::RelationTraversalAuthorization + 'static,
    F: ReadVisibilityFilter + Clone + Send + Sync + 'static,
{
    if F::entity_type_id() != TypeId::of::<T>() || F::backend() != B::DIALECT {
        return Err(invalid());
    }
    // Related-row predicates and counts traverse the relation: the target's
    // own auth mode and `list` operation scopes apply.
    super::super::authorize_relation_target::<T>(ctx, true)?;
    // The predicate runs in the source entity's query, so the target must be
    // served by the same handle: a relation never reaches another source.
    let db = crate::db::request_entity_database::<T, B>(ctx)?;
    if crate::db::request_entity_database::<S, B>(ctx)?.handle_identity() != db.handle_identity() {
        return Err(invalid());
    }
    let surface = EntityAccessSurface::GraphqlRelation;
    db.ensure_entity_access(
        Some(ctx),
        T::entity_name(),
        T::metadata().read_policy,
        EntityAccessKind::Read,
        surface,
    )
    .await
    .map_err(crate::graphql::errors::graphql_error_from_callback)?;
    let relation_scope = RelationReadScope::__for_target::<T>(
        S::entity_name(),
        S::metadata().read_policy,
        relation_name,
        relation_rust_name,
        None,
        true,
        surface,
    );
    let visibility = db
        .relation_read_visibility::<T>(Some(ctx), relation_scope)
        .await
        .map_err(crate::graphql::errors::graphql_error_from_callback)?;
    if visibility.requires_residual_checks() {
        return Err(invalid());
    }
    let mut policies = Vec::new();
    let mut stable = true;
    let mut requires_clock = false;
    for filter in alternatives {
        filter.validate().map_err(query_error)?;
        if filter.requires_in_memory_filtering(B::DIALECT) {
            return Err(input_error());
        }
        requires_clock |= filter.requires_policy_clock();
        super::super::authorize_read_fields::<T, B>(db, ctx, filter.referenced_fields()).await?;
        let (policy, bound) = filter_policy(B::DIALECT, filter)?;
        if !bound {
            return Err(PolicySqlRefusal::UnboundColumn.into());
        }
        stable &= filter.is_stable_for_closure();
        policies.push(policy.unwrap_or_else(|| Policy::sql("1 = 1")));
    }
    let mut policy = if policies.is_empty() {
        Policy::sql("1 = 0")
    } else {
        Policy::Or(policies)
    };
    // The alternatives are generated filters, whose nested relation clauses
    // are rendered text: their closure depth is read from it. The target's
    // own policy carries its depth from how it was built.
    let mut closures = Cost::of(B::DIALECT, &policy.flatten().0.bind(READ_PREDICATE_ROW))?.closures;
    if let Some(target) = visibility.row_predicate() {
        // The target's own policy is evaluated in the relation's subquery.
        if target.unbound {
            return Err(PolicySqlRefusal::UnboundColumn.into());
        }
        closures = closures.max(target.cost.closures);
        stable &= !target.original_sites;
        policy = Policy::And(vec![policy, target.policy.clone()]);
    }
    let predicate = ReadPredicate::related::<B, S, T>(
        keys,
        ReadPredicate::measured(
            TypeId::of::<T>(),
            B::DIALECT,
            Some(T::TABLE_NAME),
            policy,
            Some(closures),
        )?,
    )?;
    // Keep anonymous placeholders in this composable fragment. EntityQuery
    // rebases them after preceding scalar/policy binds using B::DIALECT.
    // Identifiers inside the EXISTS are already quoted by ReadPredicate::related.
    // The source keys refer to the governed row: the generated filter binds
    // them to the source table at the root of a statement, or to the row an
    // enclosing read predicate renders it for (#796).
    let (mut clause, values) = predicate.policy.flatten();
    // A generated filter can embed this clause under any Boolean operator.
    // Preserve the provenance of every request-authorized SQL fragment.
    clause.stable_relation_clause = stable;
    if values.len() > 512 {
        return Err(input_error());
    }
    budget.charge::<B>(&clause.bind(&B::DIALECT.render_table_identifier_path(S::TABLE_NAME)))?;
    let render_at_clock = if requires_clock {
        let owned_keys: Vec<(String, String)> = keys
            .iter()
            .map(|(src, dst)| ((*src).to_owned(), (*dst).to_owned()))
            .collect();
        let owned_alternatives = alternatives.to_vec();
        let target_policy = visibility
            .row_predicate()
            .map(|target| target.policy.clone());
        Some(std::sync::Arc::new(move |clock: PolicyClock| {
            let mut rendered_policies = Vec::with_capacity(owned_alternatives.len());
            for filter in &owned_alternatives {
                match filter_policy_at_clock(B::DIALECT, filter, clock) {
                    Ok((policy, true)) => {
                        rendered_policies.push(policy.unwrap_or_else(|| Policy::sql("1 = 1")));
                    }
                    _ => return (vec![RowBoundSql::sql("1 = 0")], Vec::new()),
                }
            }
            let mut combined = if rendered_policies.is_empty() {
                Policy::sql("1 = 0")
            } else {
                Policy::Or(rendered_policies)
            };
            if let Some(target_policy) = &target_policy {
                combined = Policy::And(vec![combined, target_policy.clone()]);
            }
            let key_refs: Vec<(&str, &str)> = owned_keys
                .iter()
                .map(|(src, dst)| (src.as_str(), dst.as_str()))
                .collect();
            let Ok(measured) = ReadPredicate::measured(
                TypeId::of::<T>(),
                B::DIALECT,
                Some(T::TABLE_NAME),
                combined,
                Some(closures),
            ) else {
                return (vec![RowBoundSql::sql("1 = 0")], Vec::new());
            };
            let Ok(related) = ReadPredicate::related::<B, S, T>(&key_refs, measured) else {
                return (vec![RowBoundSql::sql("1 = 0")], Vec::new());
            };
            let (mut rendered_clause, rendered_values) = related.policy.flatten();
            rendered_clause.stable_relation_clause = stable;
            if rendered_values.len() > 512 {
                return (vec![RowBoundSql::sql("1 = 0")], Vec::new());
            }
            (vec![rendered_clause], rendered_values)
        }) as ClockRelationRenderer)
    } else {
        None
    };
    Ok(PreparedRelationFilter {
        default: (vec![clause], values),
        render_at_clock,
    })
}

/// Internal authorization bridge for generated `order_aggregate` count terms.
///
/// Returns the correlated `COUNT(*)` expression (without a direction) over the
/// target rows the request may read, plus its anonymous bind values. The
/// target's entity access is checked first, and its complete SQL row
/// visibility is ANDed into the counted rows. Callback-only and prefilter
/// (residual) policies cannot be expressed in one SQL count and fail closed
/// with the sanitized authorization error, as relation filters do.
///
/// `source` is the source entity's declared table, which the statement
/// reads unaliased. `keys` are `(target column, source column)` pairs as
/// generated SQL renders them; the counted rows are joined to the source row
/// through an alias allocated here, which differs from every table and
/// alias in scope.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub async fn prepare_relation_count_order<B, S, T>(
    ctx: &async_graphql::Context<'_>,
    relation_name: &'static str,
    relation_rust_name: &'static str,
    is_multiple: bool,
    source: &str,
    keys: &[(&str, &str)],
    budget: &mut RelationFilterBudget,
) -> async_graphql::Result<(String, Vec<SqlValue>)>
where
    B: OrmBackend,
    S: Entity + 'static,
    T: Entity + super::super::RelationTraversalAuthorization + 'static,
{
    // Related-row predicates and counts traverse the relation: the target's
    // own auth mode and `list` operation scopes apply.
    super::super::authorize_relation_target::<T>(ctx, true)?;
    let db = crate::db::request_entity_database::<T, B>(ctx)?;
    let surface = EntityAccessSurface::GraphqlRelation;
    db.ensure_entity_access(
        Some(ctx),
        T::entity_name(),
        T::metadata().read_policy,
        EntityAccessKind::Read,
        surface,
    )
    .await
    .map_err(crate::graphql::errors::graphql_error_from_callback)?;
    let relation_scope = RelationReadScope::__for_target::<T>(
        S::entity_name(),
        S::metadata().read_policy,
        relation_name,
        relation_rust_name,
        None,
        is_multiple,
        surface,
    );
    let visibility = db
        .relation_read_visibility::<T>(Some(ctx), relation_scope)
        .await
        .map_err(crate::graphql::errors::graphql_error_from_callback)?;
    if visibility.requires_residual_checks() {
        return Err(invalid());
    }
    let (count, values) = relation_count_sql(
        B::DIALECT,
        source,
        T::TABLE_NAME,
        keys,
        visibility.row_predicate(),
    )?;
    budget.charge_with::<B>(&count, 1)?;
    Ok((count, values))
}

/// The correlated `COUNT(*)` over the rows of `target` that `policy` admits,
/// for a statement that reads `source` unaliased. `keys` are
/// `(target column, source column)` pairs as generated SQL renders them.
pub(super) fn relation_count_sql(
    backend: DatabaseBackend,
    source: &str,
    target: &str,
    keys: &[(&str, &str)],
    policy: Option<&ReadPredicate>,
) -> async_graphql::Result<(String, Vec<SqlValue>)> {
    ensure_table_name(backend, source)?;
    ensure_table_name(backend, target)?;
    if keys.is_empty() {
        return Err(invalid());
    }
    let table = backend.render_identifier_path(target);
    let source_row = backend.render_identifier_path(source);
    // The counted rows and, under a policy, the row the policy governs
    // each get an alias that no table or alias in scope has: not the
    // source table the statement reads, the counted table, or any name
    // inside the policy. A key or policy column the counted table lacks
    // then fails the statement (#796).
    let count = |scope: Scope, from: &dyn Fn(&str) -> String| {
        let level = scope
            .table(backend, source)
            .table(backend, target)
            .level(ROW_ALIASES);
        let counted = format!("{}{level}", ROW_ALIASES[1]);
        let join = keys
            .iter()
            .map(|(target_key, source_key)| {
                format!("{counted}.{target_key} = {source_row}.{source_key}")
            })
            .collect::<Vec<_>>()
            .join(" AND ");
        format!(
            "(SELECT COUNT(*) FROM {} AS {counted} WHERE {join})",
            from(&format!("{}{level}", ROW_ALIASES[0]))
        )
    };
    let Some(policy) = policy else {
        // Unrestricted target: the count subquery still costs a relation.
        return Ok((
            count(Scope::of(backend, "")?, &|_| table.to_string()),
            Vec::new(),
        ));
    };
    // The policy is evaluated in the count's subquery, correlated with the
    // source row.
    if policy.unbound {
        return Err(PolicySqlRefusal::UnboundColumn.into());
    }
    // Anonymous placeholders: the sort renderer renumbers them per dialect
    // after the WHERE binds, as for contextual order expressions.
    let (predicate, values) = policy.policy.flatten();
    let rendered = predicate.bind(READ_PREDICATE_ROW);
    if rendered.trim().is_empty() {
        return Err(invalid());
    }
    if values.len() > 512 {
        return Err(input_error());
    }
    // The count wraps the policy in two more subquery levels: check the
    // wrapped expression, as for a relation filter.
    reserve(rendered.len(), 1, 1024)?;
    Ok((
        count(Scope::of(backend, &rendered)?, &|row| {
            format!(
                "(SELECT * FROM {table} AS {row} WHERE {})",
                predicate.bind(row)
            )
        }),
        values,
    ))
}
