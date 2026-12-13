use super::super::core::SqlValue;
use super::super::dialect::DatabaseBackend;
use super::filter_sql::count_placeholders_for;
use super::pagination::PaginationRequest;

/// SQL filter expression tree used by generated and host-authored queries.
///
/// Prefer typed filter inputs and [`FilterExpression::trusted_fragment`] for
/// host-owned predicates. [`FilterExpression::Raw`] remains for generated
/// compatibility but is a deliberate trusted-SQL surface: never pass
/// unvalidated user input as the clause text.
#[derive(Clone, Debug, PartialEq)]
pub enum FilterExpression {
    /// Legacy trusted raw fragment.
    ///
    /// Prefer [`Self::TrustedFragment`]. The clause must be host- or
    /// macro-generated SQL with placeholders only; values are bound parameters.
    Raw {
        /// Trusted SQL clause. Bind values appear only as placeholders; never put user
        /// input in the text.
        clause: String,
        /// Values bound to the clause's placeholders, in order.
        values: Vec<SqlValue>,
    },
    /// Explicit trusted SQL fragment constructed by host or ORM internals.
    ///
    /// Construction is deliberate: callers must not interpolate user input into
    /// `clause`. Bind all values through `values`.
    TrustedFragment {
        /// Trusted SQL clause. Bind values appear only as placeholders; never put user
        /// input in the text.
        clause: String,
        /// Values bound to the clause's placeholders, in order.
        values: Vec<SqlValue>,
    },
    /// Logical conjunction of child filters.
    And(Vec<FilterExpression>),
    /// Logical disjunction of child filters. An empty list is false; a child
    /// rendering no restriction is true.
    Or(Vec<FilterExpression>),
}

impl FilterExpression {
    /// Construct an explicitly trusted parameterized SQL fragment.
    ///
    /// # Safety contract
    ///
    /// `clause` must not contain unvalidated user input. Identifiers must be
    /// validated/quoted by the caller or dialect helpers before construction.
    pub fn trusted_fragment(clause: impl Into<String>, values: Vec<SqlValue>) -> Self {
        Self::TrustedFragment {
            clause: clause.into(),
            values,
        }
    }

    /// Compatibility constructor for generated raw fragments.
    #[doc(hidden)]
    pub fn raw(clause: impl Into<String>, values: Vec<SqlValue>) -> Self {
        Self::Raw {
            clause: clause.into(),
            values,
        }
    }
}

/// One `ORDER BY` term and the values its placeholders bind.
#[derive(Clone, Debug, PartialEq)]
pub struct SortExpression {
    /// SQL ordering text, spliced into `ORDER BY` as given with its placeholders
    /// rebased to the statement. A clause may hold several comma-separated terms.
    pub clause: String,
    /// Values bound to the clause's placeholders, in order.
    pub values: Vec<SqlValue>,
}

impl SortExpression {
    /// A sort clause that binds no values.
    pub fn unbound(clause: impl Into<String>) -> Self {
        Self {
            clause: clause.into(),
            values: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SortColumn {
    name: String,
    quoted: bool,
}

impl SortColumn {
    fn postgres_name(&self) -> std::borrow::Cow<'_, str> {
        if self.quoted {
            std::borrow::Cow::Borrowed(self.name.as_str())
        } else {
            std::borrow::Cow::Owned(self.name.to_ascii_lowercase())
        }
    }

    fn matches(&self, other: &Self, dialect: DatabaseBackend) -> bool {
        match dialect {
            DatabaseBackend::Postgres => {
                // PostgreSQL folds unquoted identifiers to ASCII lowercase and
                // preserves exact case inside double-quoted identifiers.
                self.postgres_name() == other.postgres_name()
            }
            DatabaseBackend::Sqlite | DatabaseBackend::Mssql | DatabaseBackend::Mysql => {
                // SQLite, MySQL, and standard case-insensitive SQL Server
                // collations resolve column names ASCII case-insensitively
                // regardless of quoting (and SQL Server rejects duplicate
                // ORDER BY columns under CI collations with error 169).
                self.name.eq_ignore_ascii_case(&other.name)
            }
        }
    }
}

/// Whether one term of `clause` orders directly by `column` on `dialect`.
///
/// A term counts only when its expression is exactly the column, optionally
/// qualified and quoted, followed by an optional direction and `NULLS` clause.
/// An expression that merely mentions the column, such as
/// `CASE WHEN id > 0 THEN 0 ELSE 1 END`, does not order by it, so callers that
/// append a primary-key tiebreak still append one.
pub(crate) fn sort_clause_orders_by_column(
    dialect: DatabaseBackend,
    clause: &str,
    column: &str,
) -> bool {
    let expected = parse_column_identifier(dialect, column);
    sort_clause_orders_by_parsed_column(dialect, clause, &expected)
}

/// Prefer the declared columns when an order came from a generated default.
pub(crate) fn entity_sort_orders_by_column<T: super::traits::DatabaseEntity>(
    dialect: DatabaseBackend,
    clause: &str,
    column: &str,
) -> bool {
    if clause == T::DEFAULT_SORT && !T::DEFAULT_SORT_TERMS.is_empty() {
        T::DEFAULT_SORT_TERMS
            .iter()
            .any(|term| dialect.same_identifier_part(term.column, column))
    } else {
        sort_clause_orders_by_column(dialect, clause, column)
    }
}

pub(crate) fn postgres_default_sort_uses_projected_columns<T: super::traits::DatabaseEntity>(
    columns: &[&str],
) -> bool {
    use super::super::dialect::{postgres_resolved_identifier, postgres_resolved_identifier_parts};

    if T::DEFAULT_SORT_TERMS.is_empty() {
        return postgres_sort_uses_projected_columns(T::DEFAULT_SORT, columns);
    }
    T::DEFAULT_SORT_TERMS.iter().all(|term| {
        let parts = postgres_resolved_identifier_parts(term.expression);
        let [name] = parts.as_slice() else {
            return false;
        };
        columns
            .iter()
            .any(|column| postgres_resolved_identifier(column) == *name)
    })
}

/// The default terms left after removing columns already used for grouping.
pub(crate) fn default_sort_terms_not_ordered_by<T: super::traits::DatabaseEntity>(
    dialect: DatabaseBackend,
    grouped_columns: &[&str],
) -> Vec<SortExpression> {
    if !T::DEFAULT_SORT_TERMS.is_empty() {
        return T::DEFAULT_SORT_TERMS
            .iter()
            .filter(|term| {
                !grouped_columns
                    .iter()
                    .any(|column| dialect.same_identifier_part(term.column, column))
            })
            .map(|term| {
                let direction = if term.descending { " DESC" } else { "" };
                SortExpression::unbound(format!("{}{direction}", term.expression))
            })
            .collect();
    }

    split_sort_terms(T::DEFAULT_SORT)
        .into_iter()
        .map(str::trim)
        .filter(|term| {
            !term.is_empty()
                && !grouped_columns
                    .iter()
                    .any(|column| sort_clause_orders_by_column(dialect, term, column))
        })
        .map(SortExpression::unbound)
        .collect()
}

fn sort_clause_orders_by_parsed_column(
    dialect: DatabaseBackend,
    clause: &str,
    expected: &SortColumn,
) -> bool {
    split_sort_terms(clause)
        .into_iter()
        .any(|term| sort_term_column(term).is_some_and(|name| name.matches(expected, dialect)))
}

/// Whether a default sort can be evaluated against a projection of these
/// physical columns. Keep arbitrary SQL on the original table scope.
pub(crate) fn postgres_sort_uses_projected_columns(clause: &str, columns: &[&str]) -> bool {
    use super::super::dialect::{SqlTokenKind, postgres_resolved_identifier, scan_sql};

    clause.trim().is_empty()
        || split_sort_terms(clause).into_iter().all(|term| {
            let mut first = None;
            let mut qualified = false;
            let scanned = scan_sql(DatabaseBackend::Postgres, term, |token| {
                if token.kind != SqlTokenKind::Comment {
                    first.get_or_insert(&term[token.start..token.end]);
                    qualified |= &term[token.start..token.end] == ".";
                }
            });
            scanned.is_ok()
                && !qualified
                && sort_term_column(term).is_some()
                && first.is_some_and(|first| {
                    let name = postgres_resolved_identifier(first);
                    columns
                        .iter()
                        .any(|col| postgres_resolved_identifier(col) == name)
                })
        })
}

/// The terms of `clause` that do not order directly by a column one of
/// `ordered` already orders by, or `None` when no term is left.
///
/// SQL Server refuses an `ORDER BY` list that names a column twice, so a
/// default order is appended to existing terms through this.
pub(crate) fn sort_terms_not_ordered_by(
    dialect: DatabaseBackend,
    clause: &str,
    ordered: &[SortExpression],
) -> Option<String> {
    let mut terms = Vec::new();
    let mut seen_columns: Vec<SortColumn> = Vec::new();
    for term in split_sort_terms(clause)
        .into_iter()
        .map(str::trim)
        .filter(|term| !term.is_empty())
    {
        if let Some(column) = sort_term_column(term) {
            if ordered
                .iter()
                .any(|sort| sort_clause_orders_by_parsed_column(dialect, &sort.clause, &column))
                || seen_columns
                    .iter()
                    .any(|seen| seen.matches(&column, dialect))
            {
                continue;
            }
            seen_columns.push(column);
        }
        terms.push(term);
    }
    let rebuilt = (!terms.is_empty()).then(|| terms.join(", "));
    debug_assert_eq!(
        rebuilt
            .as_deref()
            .map_or(0, |text| count_placeholders_for(dialect, text)),
        count_placeholders_for(dialect, clause),
        "dropped sort terms must not carry bind placeholders"
    );
    rebuilt
}

fn parse_column_identifier(dialect: DatabaseBackend, identifier: &str) -> SortColumn {
    match identifier_path_column(identifier) {
        Some(mut column) => {
            if dialect == DatabaseBackend::Postgres
                && !column.quoted
                && dialect.render_identifier(&column.name).starts_with('"')
            {
                column.quoted = true;
            }
            column
        }
        None => SortColumn {
            name: identifier.to_owned(),
            quoted: true,
        },
    }
}

/// Parse a bare or dot-qualified identifier path and return its final unquoted
/// segment name and whether that segment was delimited. Returns `None` when
/// `identifier` is not a well-formed identifier path (for example a raw
/// unquoted column name containing spaces or delimiter characters).
fn identifier_path_column(identifier: &str) -> Option<SortColumn> {
    let mut rest = identifier;
    if rest.is_empty() {
        return None;
    }
    loop {
        let (segment, after) = identifier_segment(rest)?;
        if after.is_empty() {
            return Some(segment);
        }
        rest = after.trim_start().strip_prefix('.')?.trim_start();
    }
}

/// Split an `ORDER BY` list on top-level commas, outside parentheses and
/// quoted text (including doubled closing delimiters such as `""` and `]]`).
pub(crate) fn split_sort_terms(clause: &str) -> Vec<&str> {
    let mut terms = Vec::new();
    let mut depth = 0_usize;
    let mut quote: Option<char> = None;
    let mut start = 0;
    let mut chars = clause.char_indices().peekable();
    while let Some((index, character)) = chars.next() {
        match quote {
            Some(open) => {
                let close = if open == '[' { ']' } else { open };
                if character == close {
                    if chars.peek().is_some_and(|(_, next)| *next == close) {
                        chars.next();
                    } else {
                        quote = None;
                    }
                }
            }
            None => match character {
                '\'' | '"' | '`' | '[' => quote = Some(character),
                '(' => depth += 1,
                ')' => depth = depth.saturating_sub(1),
                ',' if depth == 0 => {
                    terms.push(&clause[start..index]);
                    start = index + 1;
                }
                _ => {}
            },
        }
    }
    terms.push(&clause[start..]);
    terms
}

/// The unquoted column name of a sort term that is a plain column reference.
///
/// The reference may be qualified, with whitespace around each `.`, and each
/// segment may be bare (`id`), double-quoted (`"id"`, with `""` escapes),
/// bracketed (`[id]`, with `]]` escapes and trailing spaces ignored, as SQL
/// Server does) or backticked. Anything else is an expression.
fn sort_term_column(term: &str) -> Option<SortColumn> {
    fn strip_trailing_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
        let prefix_len = text.len().checked_sub(word.len())?;
        if !text.is_char_boundary(prefix_len) || !text[prefix_len..].eq_ignore_ascii_case(word) {
            return None;
        }
        let prefix = &text[..prefix_len];
        prefix
            .chars()
            .next_back()
            .is_some_and(char::is_whitespace)
            .then(|| prefix.trim_end())
    }

    let mut expression = term.trim();
    if let Some(before_placement) =
        strip_trailing_word(expression, "FIRST").or_else(|| strip_trailing_word(expression, "LAST"))
        && let Some(before_nulls) = strip_trailing_word(before_placement, "NULLS")
    {
        expression = before_nulls;
    }
    if let Some(before_dir) =
        strip_trailing_word(expression, "ASC").or_else(|| strip_trailing_word(expression, "DESC"))
    {
        expression = before_dir;
    }
    identifier_path_column(expression)
}

/// Parse one identifier segment from the start of `text`, returning its
/// unquoted name, whether it was delimited, and the remaining text.
fn identifier_segment(text: &str) -> Option<(SortColumn, &str)> {
    let quoted = |open: char, close: char| -> Option<(String, &str)> {
        let body = text.strip_prefix(open)?;
        let mut name = String::new();
        let mut characters = body.char_indices().peekable();
        while let Some((index, character)) = characters.next() {
            if character == close {
                if characters.peek().is_some_and(|(_, next)| *next == close) {
                    characters.next();
                    name.push(close);
                    continue;
                }
                return Some((name, &body[index + close.len_utf8()..]));
            }
            name.push(character);
        }
        None
    };
    let (name, quoted, rest) = match text.chars().next()? {
        '"' => {
            let (name, rest) = quoted('"', '"')?;
            (name, true, rest)
        }
        '`' => {
            let (name, rest) = quoted('`', '`')?;
            (name, true, rest)
        }
        '[' => {
            let (name, rest) = quoted('[', ']')?;
            (name.trim_end().to_owned(), true, rest)
        }
        _ => {
            let end = text
                .find(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
                .unwrap_or(text.len());
            (text[..end].to_owned(), false, &text[end..])
        }
    };
    (!name.is_empty()).then_some((SortColumn { name, quoted }, rest))
}

/// Named bind values returned by an entity-owned computed-order provider.
///
/// GraphQL clients never construct this map. Generated resolvers call the
/// configured server function with the request context, then bind only names
/// declared in the compile-time SQL expression.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OrderExpressionParameters {
    values: std::collections::BTreeMap<String, SqlValue>,
}

impl OrderExpressionParameters {
    /// An empty parameter map.
    pub fn new() -> Self {
        Self::default()
    }

    /// Bind `value` under `name`, replacing any value already bound under it.
    pub fn bind(mut self, name: impl Into<String>, value: SqlValue) -> Self {
        self.values.insert(name.into(), value);
        self
    }

    #[doc(hidden)]
    pub fn require(&self, name: &str) -> async_graphql::Result<SqlValue> {
        self.values.get(name).cloned().ok_or_else(|| {
            async_graphql::Error::new(format!(
                "computed order parameter provider did not supply `{name}`"
            ))
        })
    }
}

/// A rendered statement and its bind values.
#[derive(Clone, Debug, PartialEq)]
pub struct RenderedQuery {
    /// SQL text with the backend's placeholders.
    pub sql: String,
    /// Values for the placeholders, in placeholder order.
    pub values: Vec<SqlValue>,
}

/// A `SELECT` over one table, rendered by
/// [`render_select_query`](super::render::render_select_query).
#[derive(Clone, Debug, PartialEq)]
pub struct SelectQuery {
    /// Table name, rendered as a quoted identifier path.
    pub table: &'static str,
    /// Select-list entries, spliced into the SQL as given and not quoted. Ignored when
    /// `count_only` is set.
    pub columns: Vec<String>,
    /// Optional `WHERE` filter.
    pub filter: Option<FilterExpression>,
    /// Ordering terms, in order. Ignored when `count_only` is set.
    pub sorts: Vec<SortExpression>,
    /// Offset and limit; `None` adds no limit. Ignored when `count_only` is set.
    pub pagination: Option<PaginationRequest>,
    /// Select the dialect's row count instead of `columns`.
    pub count_only: bool,
}

/// A `DELETE` over one table, rendered by
/// [`render_delete_query`](super::render::render_delete_query).
#[derive(Clone, Debug, PartialEq)]
pub struct DeleteQuery {
    /// Table name, rendered as a quoted identifier path.
    pub table: &'static str,
    /// Optional `WHERE` filter. With none, every row is deleted.
    pub filter: Option<FilterExpression>,
}
