use super::super::OrmBackend;
use super::super::core::SqlValue;
use super::super::dialect::{DatabaseBackend, SqlDialect, current_backend};
use super::expressions::FilterExpression;
use super::traits::DatabaseFilter;

/// Small deterministic substring scorer used by fallback query paths.
pub struct FuzzyMatcher {
    query: String,
    threshold: f64,
}

/// One item kept by a [`FuzzyMatcher`] with its score.
#[derive(Clone, Debug)]
pub struct MatchResult<T> {
    /// The matched item.
    pub entity: T,
    /// `1.0` when the candidate text contains the query, otherwise `0.0`.
    pub score: f64,
}

impl FuzzyMatcher {
    /// A matcher for `query`, compared case-insensitively. The threshold starts at
    /// `0.0`, which keeps every item; see [`Self::with_threshold`].
    pub fn new(query: &str) -> Self {
        Self {
            query: query.to_lowercase(),
            threshold: 0.0,
        }
    }

    /// Keep only items whose score is at least `threshold`. Scores are `0.0` or `1.0`,
    /// so any threshold above `0.0` keeps matches only, while the default `0.0` keeps
    /// every item.
    pub fn with_threshold(mut self, threshold: f64) -> Self {
        self.threshold = threshold;
        self
    }

    /// Score each item by the text `extract` returns and keep those at or above the
    /// threshold, in input order. An item scores `1.0` when its text, lowercased,
    /// contains the lowercased query and `0.0` otherwise, including when `extract`
    /// returns `None`. This is a substring test, not a similarity measure.
    pub fn filter_and_score<T, F>(&self, items: Vec<T>, extract: F) -> Vec<MatchResult<T>>
    where
        F: Fn(&T) -> Option<&str>,
    {
        let mut out = Vec::new();
        for item in items {
            let score = extract(&item)
                .map(|candidate| {
                    if candidate.to_lowercase().contains(&self.query) {
                        1.0
                    } else {
                        0.0
                    }
                })
                .unwrap_or(0.0);

            if score >= self.threshold {
                out.push(MatchResult {
                    entity: item,
                    score,
                });
            }
        }
        out
    }
}

/// Escape `%`, `_`, `[`, and `\` in a user string before binding it to a SQL
/// `LIKE`/`ILIKE` predicate that uses `ESCAPE '\'`.
///
/// `[` opens a character class in SQL Server's `LIKE`, so an unescaped
/// `[draft]` would match any one of those letters. SQLite and PostgreSQL treat
/// an escaped `[` as the literal character, so one pattern serves every backend.
pub fn escape_like_pattern(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' | '%' | '_' | '[' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            _ => escaped.push(ch),
        }
    }
    escaped
}

/// Build an escaped contains pattern for SQL `LIKE`/`ILIKE`.
pub fn contains_like_pattern(value: &str) -> String {
    format!("%{}%", escape_like_pattern(value))
}

/// Build an escaped starts-with pattern for SQL `LIKE`/`ILIKE`.
pub fn starts_with_like_pattern(value: &str) -> String {
    format!("{}%", escape_like_pattern(value))
}

/// Build an escaped ends-with pattern for SQL `LIKE`/`ILIKE`.
pub fn ends_with_like_pattern(value: &str) -> String {
    format!("%{}", escape_like_pattern(value))
}

/// The `LIKE` pattern used to find candidate rows for a value: the same as
/// [`contains_like_pattern`], so `value` is matched as an escaped substring.
pub fn generate_candidate_pattern(value: &str) -> String {
    contains_like_pattern(value)
}

/// The refusal of SQL whose placeholders and bind values differ in number.
pub(super) fn bind_count_mismatch() -> sqlx::Error {
    crate::graphql::errors::sqlx_error_from_public(
        crate::graphql::errors::OrmPublicError::new(
            crate::graphql::errors::OrmErrorCode::AuthorizationMisconfigured,
        )
        .with_internal("a filter's SQL placeholders and bind values differ in number"),
    )
}

/// Whether `conditions`, read with the shared lexer, hold exactly `binds`
/// placeholders in total.
pub(super) fn binds_pair_up(dialect: DatabaseBackend, conditions: &[String], binds: usize) -> bool {
    conditions
        .iter()
        .map(|clause| count_placeholders_for(dialect, clause))
        .sum::<usize>()
        == binds
}

/// Each condition with as many of `values` as it has placeholders, in order.
fn divide_binds(
    dialect: DatabaseBackend,
    conditions: &[String],
    values: &[SqlValue],
) -> Option<FilterExpression> {
    if conditions.is_empty() {
        return None;
    }

    let mut value_iter = values.iter().cloned();
    let filters = conditions
        .iter()
        .map(|clause| {
            let placeholder_count = count_placeholders_for(dialect, clause);
            let clause_values = value_iter
                .by_ref()
                .take(placeholder_count)
                .collect::<Vec<_>>();
            FilterExpression::Raw {
                clause: clause.clone(),
                values: clause_values,
            }
        })
        .collect::<Vec<_>>();

    if filters.len() == 1 {
        filters.into_iter().next()
    } else {
        Some(FilterExpression::And(filters))
    }
}

/// The checked splitter: the one place a flat list of bind values is
/// divided among SQL conditions that are composed with a read policy. Each
/// condition takes as many values as it has placeholders, counted with the
/// shared lexer of `dialect`. It fails closed: unless the placeholders in
/// total equal the values, nothing is divided and the mismatch is refused
/// with `AUTHORIZATION_MISCONFIGURED`. No value is ever dropped or handed
/// to another condition.
pub(crate) fn split_filter_binds(
    dialect: DatabaseBackend,
    conditions: &[String],
    values: &[SqlValue],
) -> crate::Result<Option<FilterExpression>> {
    if !binds_pair_up(dialect, conditions, values.len()) {
        return Err(bind_count_mismatch());
    }
    Ok(divide_binds(dialect, conditions, values))
}

/// Caller SQL that no read policy is composed with, passed through as
/// written: its values are handed out by placeholder count with no check.
/// A statement of the caller's own may reuse a numbered placeholder
/// (`?1 OR ?1` on SQLite), which a count would refuse. Any mismatch is the
/// caller's own and reaches the database.
pub(crate) fn filter_expression_from_raw_parts(
    dialect: DatabaseBackend,
    conditions: &[String],
    values: &[SqlValue],
) -> Option<FilterExpression> {
    divide_binds(dialect, conditions, values)
}

/// The refusal of caller SQL whose placeholders cannot be composed with a
/// read policy.
fn uncomposable_placeholder() -> sqlx::Error {
    crate::graphql::errors::sqlx_error_from_public(
        crate::graphql::errors::OrmPublicError::new(
            crate::graphql::errors::OrmErrorCode::AuthorizationMisconfigured,
        )
        .with_internal(
            "SQL composed with a read policy holds a numbered or named placeholder; use the anonymous ?",
        ),
    )
}

/// `Err` when `clause`, SQL that is composed with a read policy, holds a
/// placeholder the statement does not number itself.
///
/// On PostgreSQL and SQL Server every `?`, `$N` and `@pN` is renumbered in
/// order when the statement is rendered, so none can name another clause's
/// argument; the ORM's own generated filters and keyset predicates use
/// those forms. SQLite statements are sent as written: `?NNN`, `:name`,
/// `@name` and `$name` name an argument by position or name, and SQLite
/// does not advance its anonymous counter past them, so a policy's `?`
/// after one would read the caller's argument. Those are refused, as are
/// SQL Server `@name` variables and PostgreSQL `$name`.
pub(crate) fn ensure_composable_sql(dialect: DatabaseBackend, clause: &str) -> crate::Result<()> {
    let mut composable = true;
    let _ = super::super::dialect::scan_sql(dialect, clause, |token| {
        let text = &clause[token.start..token.end];
        composable &= match token.kind {
            super::super::dialect::SqlTokenKind::Placeholder => {
                dialect != DatabaseBackend::Sqlite || text == "?"
            }
            super::super::dialect::SqlTokenKind::Word => {
                !matches!(text.as_bytes()[0], b'@' | b':' | b'$')
                    // A SQL Server `@@name` is a system function, never a
                    // parameter.
                    || (dialect == DatabaseBackend::Mssql && text.starts_with("@@"))
            }
            _ => true,
        };
    });
    if composable {
        Ok(())
    } else {
        Err(uncomposable_placeholder())
    }
}

/// [`ensure_composable_sql`] for every clause of `expression`, and each
/// clause paired with exactly the bind values its placeholders take.
pub(crate) fn ensure_composable_expression(
    dialect: DatabaseBackend,
    expression: &FilterExpression,
) -> crate::Result<()> {
    match expression {
        FilterExpression::Raw { clause, values }
        | FilterExpression::TrustedFragment { clause, values } => {
            // A filter may return an expression of its own: each leaf must
            // still hold exactly the bind values its placeholders take.
            if count_placeholders_for(dialect, clause) != values.len() {
                return Err(bind_count_mismatch());
            }
            ensure_composable_sql(dialect, clause)
        }
        FilterExpression::And(children) | FilterExpression::Or(children) => children
            .iter()
            .try_for_each(|child| ensure_composable_expression(dialect, child)),
    }
}

/// `filter`'s expression for a statement of backend `B`. Where a read
/// policy is composed with it (`policed`), the filter's bind list is
/// divided by the checked splitter for `B`'s dialect and its SQL must hold
/// only placeholders the statement numbers itself; otherwise it is passed
/// through as written.
pub(crate) fn composed_filter_expression<F: DatabaseFilter, B: OrmBackend>(
    filter: &F,
    policed: bool,
) -> crate::Result<Option<FilterExpression>> {
    if !policed {
        return Ok(filter.to_filter_expression());
    }
    let expression = checked_filter_expression(B::DIALECT, || filter.to_filter_expression())?;
    if let Some(expression) = &expression {
        ensure_composable_expression(B::DIALECT, expression)?;
    }
    Ok(expression)
}

/// `Err` unless an ordering term that is composed with a read policy holds
/// exactly the bind values its placeholders take, and only placeholders the
/// statement numbers itself. A relation-count ordering carries its target's
/// read policy in the term.
pub(crate) fn ensure_composable_sort(
    dialect: DatabaseBackend,
    clause: &str,
    binds: usize,
) -> crate::Result<()> {
    if count_placeholders_for(dialect, clause) != binds {
        return Err(bind_count_mismatch());
    }
    ensure_composable_sql(dialect, clause)
}

/// How many bind values `expression` renders.
pub(super) fn expression_bind_count(expression: &FilterExpression) -> usize {
    match expression {
        FilterExpression::Raw { values, .. } | FilterExpression::TrustedFragment { values, .. } => {
            values.len()
        }
        FilterExpression::And(children) | FilterExpression::Or(children) => {
            children.iter().map(expression_bind_count).sum()
        }
    }
}

thread_local! {
    /// The dialect a checked call into [`DatabaseFilter::to_filter_expression`]
    /// runs for, and whether its bind list failed to pair up.
    static CHECKED_ADAPTER: std::cell::Cell<Option<(DatabaseBackend, bool)>> =
        const { std::cell::Cell::new(None) };
}

/// Run `adapt`, one call into a filter's expression adapter, as a checked
/// call for `dialect`: the default [`DatabaseFilter::to_filter_expression`]
/// then counts placeholders with that dialect's lexer, rather than the
/// build's default backend, and divides the filter's flat bind list with
/// the checked splitter. A list that does not pair up is refused with
/// `AUTHORIZATION_MISCONFIGURED`. A filter that overrides the adapter with
/// an expression of its own is returned as it is.
pub(crate) fn checked_filter_expression(
    dialect: DatabaseBackend,
    adapt: impl FnOnce() -> Option<FilterExpression>,
) -> crate::Result<Option<FilterExpression>> {
    /// Restores the enclosing call's state when this one ends, also when
    /// the filter panics: a worker thread never keeps a stale dialect.
    struct Restore(Option<(DatabaseBackend, bool)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CHECKED_ADAPTER.set(self.0);
        }
    }
    let restore = Restore(CHECKED_ADAPTER.replace(Some((dialect, false))));
    let expression = adapt();
    let mismatch = CHECKED_ADAPTER.get().is_some_and(|(_, mismatch)| mismatch);
    drop(restore);
    if mismatch {
        return Err(bind_count_mismatch());
    }
    Ok(expression)
}

/// Whether no checked adapter call is in progress on this thread.
#[cfg(test)]
pub(crate) fn checked_adapter_is_idle() -> bool {
    CHECKED_ADAPTER.get().is_none()
}

/// The default [`DatabaseFilter::to_filter_expression`]: inside a checked
/// call, the checked splitter for that call's dialect; otherwise the
/// conditions as written, for the build's default backend.
pub(super) fn default_filter_expression(
    conditions: &[String],
    values: &[SqlValue],
) -> Option<FilterExpression> {
    match CHECKED_ADAPTER.get() {
        Some((dialect, _)) => match split_filter_binds(dialect, conditions, values) {
            Ok(expression) => expression,
            Err(_) => {
                CHECKED_ADAPTER.set(Some((dialect, true)));
                None
            }
        },
        None => filter_expression_from_raw_parts(current_backend(), conditions, values),
    }
}

/// Count the bind placeholders of a SQL fragment for the default backend.
///
/// See [`count_placeholders_for`] when the fragment belongs to another
/// backend's entity.
pub fn count_placeholders(clause: &str) -> usize {
    count_placeholders_for(current_backend(), clause)
}

/// Count the bind placeholders of a SQL fragment written for `backend`.
///
/// It reads the fragment exactly as [`SqlDialect::normalize_sql`] does when it
/// rebases those placeholders, so the two always agree: `?`, `$<digits>` and
/// `@p<digits>` count, and nothing inside a string literal, a quoted
/// identifier, a comment or a PostgreSQL dollar-quoted string does.
pub fn count_placeholders_for(backend: DatabaseBackend, clause: &str) -> usize {
    super::super::dialect::placeholder_spans(backend, clause).len()
}

/// Render `filter` to a SQL condition, appending its bind values to `bind_values`
/// and advancing `next_index` (the next 1-based placeholder number) by the number
/// consumed. Raw and trusted fragments have their placeholders rebased; children of
/// `And` and `Or` are parenthesized and joined in a balanced tree, so long lists
/// stay shallow. An empty `And` renders empty, a child rendering nothing is dropped
/// from an `And` and counts as true in an `Or`, and an empty `Or` renders `1 = 0`.
/// The result is empty when nothing restricts the rows.
pub fn render_filter_expression(
    dialect: DatabaseBackend,
    filter: &FilterExpression,
    next_index: &mut usize,
    bind_values: &mut Vec<SqlValue>,
) -> String {
    match filter {
        FilterExpression::Raw { clause, values }
        | FilterExpression::TrustedFragment { clause, values } => {
            let rendered = dialect.normalize_sql(clause, *next_index);
            *next_index += values.len();
            bind_values.extend(values.iter().cloned());
            rendered
        }
        FilterExpression::And(filters) => join_balanced(
            filters
                .iter()
                .map(|filter| render_filter_expression(dialect, filter, next_index, bind_values))
                .filter(|sql| !sql.is_empty())
                .map(|sql| format!("({sql})"))
                .collect(),
            " AND ",
        ),
        FilterExpression::Or(filters) => {
            if filters.is_empty() {
                return "1 = 0".to_owned();
            }
            join_balanced(
                filters
                    .iter()
                    .map(|filter| {
                        let sql =
                            render_filter_expression(dialect, filter, next_index, bind_values);
                        if sql.is_empty() {
                            "(1 = 1)".to_owned()
                        } else {
                            format!("({sql})")
                        }
                    })
                    .collect(),
                " OR ",
            )
        }
    }
}

/// Grouping levels [`join_balanced`] adds above each operand's own
/// parentheses when it joins `operands` terms: none for one or two, and one
/// more each time the larger half needs its own pair.
pub(crate) fn filter_chain_levels(operands: usize) -> u32 {
    if operands <= 2 {
        0
    } else {
        1 + filter_chain_levels(operands.div_ceil(2))
    }
}

/// Join already-parenthesised `parts` with `separator` (` AND ` or ` OR `) as
/// a balanced binary tree: `(a) OR ((b) OR (c))`. SQL parsers build a chain
/// `a OR b OR c` left-deep, as deep as it is long (SQLite refuses
/// expressions over 1,000 deep), so a long list is split in halves instead.
/// Its parse depth is then about `log2` of its length, and every level is a
/// counted parenthesis. Operand order, and therefore bind order, is
/// unchanged.
fn join_balanced(parts: Vec<String>, separator: &str) -> String {
    fn join(parts: &[String], separator: &str, out: &mut String) {
        match parts {
            [] => {}
            [only] => out.push_str(only),
            [left, right] => {
                out.push_str(left);
                out.push_str(separator);
                out.push_str(right);
            }
            _ => {
                let (left, right) = parts.split_at(parts.len() / 2);
                for (index, half) in [left, right].into_iter().enumerate() {
                    if index == 1 {
                        out.push_str(separator);
                    }
                    if half.len() == 1 {
                        out.push_str(&half[0]);
                    } else {
                        out.push('(');
                        join(half, separator, out);
                        out.push(')');
                    }
                }
            }
        }
    }
    let mut out = String::with_capacity(
        parts.iter().map(String::len).sum::<usize>() + parts.len() * (separator.len() + 2),
    );
    join(&parts, separator, &mut out);
    out
}

/// Join SQL `conditions` with `separator` (` AND ` or ` OR `) as
/// [`render_filter_expression`] does: each condition in parentheses, in a
/// balanced binary tree, in order. Generated filters use this for their
/// nested `and`, `or` and `not` lists, so a long list stays shallow.
#[doc(hidden)]
pub fn join_conditions_balanced(conditions: &[String], separator: &str) -> String {
    join_balanced(
        conditions
            .iter()
            .map(|condition| format!("({condition})"))
            .collect(),
        separator,
    )
}
