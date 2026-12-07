use super::super::dialect::{SqlToken, SqlTokenKind, scan_sql};
use super::super::*;
use super::invalid;
use super::row_sql::{Policy, READ_PREDICATE_ROW, ReadVisibilityFilter, RowBoundSql};
use crate::graphql::errors::{OrmErrorCode, OrmPublicError};

/// `Err` when `table`'s own name, compared without ASCII case, is one read
/// predicates generate: `__gom_self`, `__gom_row_<n>`,
/// `__gom_visibility_<n>`, `__gom_closure_<n>` or a name derived from it
/// (`__gom_closure_<n>_<suffix>`). A table of such a name could take a row
/// alias's place for a column the aliased table lacks, or be shadowed by a
/// closure's common table expression. The entity derive refuses it at
/// compile time; for a hand-built entity every read-predicate constructor,
/// related-row filter and count ordering refuses it, as does attaching a
/// predicate to a statement over the entity. Other names starting with
/// `__gom_` are allowed: aliases are allocated around them.
pub(super) fn ensure_table_name(
    backend: DatabaseBackend,
    table: &str,
) -> async_graphql::Result<()> {
    if generated_name(&backend.table_name_part(table).to_ascii_lowercase()) {
        return Err(invalid());
    }
    Ok(())
}

/// The significant tokens of `sql` (comments left out), read with the
/// backend's lexical rules. SQL that cannot be read with certainty is
/// refused rather than guessed at.
pub(super) fn sql_tokens(
    backend: DatabaseBackend,
    sql: &str,
) -> async_graphql::Result<Vec<SqlToken>> {
    let mut tokens = Vec::new();
    scan_sql(backend, sql, |token| {
        if token.kind != SqlTokenKind::Comment {
            tokens.push(token);
        }
    })
    .map_err(|_| invalid())?;
    Ok(tokens)
}

/// Why hand-written policy SQL was refused. The reason is reported with the
/// `AUTHORIZATION_MISCONFIGURED` error as its server-side diagnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PolicySqlRefusal {
    /// A string, identifier or dollar quote is not closed.
    Unreadable,
    /// `SELECT`, `FROM`, `JOIN`, `WITH`, `UNION`, `INTERSECT`, `EXCEPT`,
    /// `VALUES` or `TABLE`.
    Keyword,
    /// A comment.
    Comment,
    /// A PostgreSQL `U&'...'` string or `U&"..."` identifier.
    UnicodeEscape,
    /// Two string constants separated only by whitespace.
    StringContinuation,
    /// A delimited identifier that names a generated alias or the row
    /// qualifier.
    ReservedName,
    /// The bare word `__gom_self` with no dot after it.
    AmbiguousRow,
    /// SQLite's implicit `rowid`, `_rowid_` or `oid`.
    ImplicitRowid,
    /// The row qualifier in a filter that names no table.
    MissingTable,
    /// A column that is not written through the row qualifier, where the
    /// predicate is evaluated in a correlated subquery.
    UnboundColumn,
    /// A closing delimiter with no opening one, an opening one left open,
    /// or a statement separator.
    Unbalanced,
    /// A string constant where an identifier stands: beside a dot.
    StringIdentifier,
    /// A SQL Server `#` name.
    TemporaryName,
    /// On SQLite, `IN` over a table or a table-valued function.
    TableOperand,
    /// A byte-order mark or other non-ASCII whitespace outside a string.
    HiddenWhitespace,
    /// A numbered or named placeholder: only the anonymous `?` composes.
    NamedPlaceholder,
    /// A clause whose anonymous placeholders and bind values differ in
    /// number.
    PlaceholderCount,
}

impl PolicySqlRefusal {
    fn reason(self) -> &'static str {
        match self {
            Self::Unreadable => {
                "hand-written policy SQL holds an unclosed string, identifier or dollar quote"
            }
            Self::Keyword => {
                "hand-written policy SQL holds SELECT, FROM, JOIN, WITH, UNION, INTERSECT, EXCEPT, VALUES or TABLE; use the related, not_related or closure builders to read another table"
            }
            Self::Unbalanced => {
                "hand-written policy SQL holds an unmatched parenthesis or bracket, or a semicolon"
            }
            Self::StringIdentifier => {
                "hand-written policy SQL writes a string constant beside a dot, where an identifier stands"
            }
            Self::TemporaryName => "hand-written policy SQL holds a # name",
            Self::TableOperand => {
                "hand-written policy SQL uses IN over a table or table-valued function"
            }
            Self::NamedPlaceholder => {
                "hand-written policy SQL holds a numbered or named placeholder; write the anonymous ?"
            }
            Self::PlaceholderCount => {
                "a hand-written policy clause has a different number of ? placeholders and bind values"
            }
            Self::HiddenWhitespace => {
                "hand-written policy SQL holds a byte-order mark or non-ASCII whitespace outside a string"
            }
            Self::Comment => "hand-written policy SQL holds a comment",
            Self::UnicodeEscape => "hand-written policy SQL holds a U& string or identifier",
            Self::StringContinuation => "hand-written policy SQL holds adjacent string constants",
            Self::ReservedName => {
                "hand-written policy SQL holds a delimited identifier reserved for generated names"
            }
            Self::AmbiguousRow => {
                "hand-written policy SQL writes __gom_self without a column after it"
            }
            Self::ImplicitRowid => {
                "hand-written policy SQL names SQLite's implicit rowid, _rowid_ or oid"
            }
            Self::MissingTable => {
                "a hand-written filter writes the __gom_self qualifier but returns no table_name"
            }
            Self::UnboundColumn => {
                "a hand-written filter evaluated in a correlated subquery must write every column as __gom_self.<column>"
            }
        }
    }
}

impl From<PolicySqlRefusal> for async_graphql::Error {
    fn from(refusal: PolicySqlRefusal) -> Self {
        OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured)
            .with_internal(refusal.reason())
            .into_graphql_error()
    }
}

/// The name inside a delimited identifier token, a doubled closing
/// delimiter read as one, in lower case.
pub(super) fn delimited_name(text: &str) -> String {
    let close = match text.as_bytes().first() {
        Some(b'[') => ']',
        Some(open) => *open as char,
        None => return String::new(),
    };
    text.get(1..text.len().saturating_sub(1))
        .unwrap_or("")
        .replace(&format!("{close}{close}"), &close.to_string())
        .to_ascii_lowercase()
}

/// Whether `name`, in lower case, is a name read predicates generate: the
/// row qualifier `__gom_self`, a row alias `__gom_row_<n>` or
/// `__gom_visibility_<n>`, a closure name `__gom_closure_<n>`, or a name
/// derived from one, `__gom_closure_<n>_<suffix>`.
pub(super) fn generated_name(name: &str) -> bool {
    let numbered = |rest: &str| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit());
    if name == READ_PREDICATE_ROW {
        return true;
    }
    if let Some(rest) = ROW_ALIASES
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix))
    {
        return numbered(rest);
    }
    name.strip_prefix(CLOSURE_ALIASES[0]).is_some_and(|rest| {
        let (level, suffix) = rest.split_once('_').unwrap_or((rest, "x"));
        numbered(level) && !suffix.is_empty()
    })
}

/// Words that are reserved in every supported dialect wherever they stand
/// in an expression, so they never name a column.
const POLICY_SQL_RESERVED: &[&str] = &[
    "and", "as", "case", "else", "is", "not", "null", "or", "then", "when",
];

/// Words that are operators only after an operand. Elsewhere, or in a
/// dialect that does not have them, a dialect may read them as a column
/// name, so they are classified as one. The dialects that have each:
/// every one for the first row, then PostgreSQL, then SQLite (and
/// PostgreSQL for the postfix null tests).
fn policy_sql_operator(backend: DatabaseBackend, word: &str) -> bool {
    match word {
        "between" | "collate" | "end" | "escape" | "in" | "like" => true,
        "ilike" | "similar" => backend == DatabaseBackend::Postgres,
        "glob" => backend == DatabaseBackend::Sqlite,
        "regexp" => matches!(backend, DatabaseBackend::Sqlite | DatabaseBackend::Mysql),
        "isnull" | "notnull" => {
            matches!(backend, DatabaseBackend::Sqlite | DatabaseBackend::Postgres)
        }
        _ => false,
    }
}

/// Whether `word`, in lower case, could be a keyword that expects an operand
/// after it: after such a word an operator cannot stand, and a number may
/// start with its dot.
fn policy_sql_expects_operand(word: &str) -> bool {
    matches!(
        word,
        "and"
            | "as"
            | "between"
            | "case"
            | "collate"
            | "else"
            | "escape"
            | "glob"
            | "ilike"
            | "in"
            | "is"
            | "like"
            | "not"
            | "or"
            | "regexp"
            | "similar"
            | "then"
            | "to"
            | "when"
    )
}

/// Whether `word`, in lower case, is a constant of `backend` that needs no
/// row: a boolean literal where the dialect has one, or a scalar constant
/// such as `CURRENT_TIMESTAMP`. SQL Server has no `TRUE` or `FALSE`, so
/// there they would be column names.
///
/// Residual: SQLite reads `true` and `false` as a column of that name when
/// the table in scope has one, so a policy over such a table must not write
/// the bare literal.
fn policy_sql_constant(backend: DatabaseBackend, word: &str) -> bool {
    match word {
        "true" | "false" => backend != DatabaseBackend::Mssql,
        "current_timestamp" => true,
        "current_date" | "current_time" => backend != DatabaseBackend::Mssql,
        "localtimestamp" | "localtime" | "session_user" => backend == DatabaseBackend::Postgres,
        "current_user" => matches!(backend, DatabaseBackend::Postgres | DatabaseBackend::Mssql),
        _ => false,
    }
}

/// SQLite scalar functions a policy may call directly inside `IN (...)`,
/// where any other call could be a table-valued function.
const SQLITE_SCALAR_FUNCTIONS: &[&str] = &[
    "abs",
    "cast",
    "char",
    "coalesce",
    "date",
    "datetime",
    "format",
    "hex",
    "ifnull",
    "iif",
    "instr",
    "julianday",
    "length",
    "lower",
    "ltrim",
    "max",
    "min",
    "nullif",
    "printf",
    "quote",
    "replace",
    "round",
    "rtrim",
    "sign",
    "strftime",
    "substr",
    "substring",
    "time",
    "trim",
    "typeof",
    "unicode",
    "unixepoch",
    "upper",
];

/// One clause of a hand-written filter as SQL over the governed row, and
/// whether every column it tests is written through the row qualifier.
///
/// A hand-written clause may only be a single-row boolean expression over
/// the governed row's own columns and bound parameters. It is refused when,
/// outside string constants, it holds:
///
/// - `SELECT`, `FROM`, `JOIN`, `WITH`, `UNION`, `INTERSECT` or `EXCEPT`: no
///   subquery and no alias of its own, so no name in it can capture a
///   generated alias or the root table. Policies over another table use the
///   structured builders;
/// - a comment, a PostgreSQL `U&` string or identifier, or two string
///   constants separated only by whitespace;
/// - a delimited identifier that names a generated alias or the qualifier;
/// - on SQLite, `rowid`, `_rowid_` or `oid`, which every table has
///   implicitly;
/// - the bare word `__gom_self` with no dot after it, or SQL with an
///   unclosed string, identifier or dollar quote.
///
/// Each [`READ_PREDICATE_ROW`] qualifier (the bare word, without ASCII
/// case, followed by a dot and not itself after a dot) becomes a row
/// reference. A column is bound when it follows the qualifier. Any other
/// name the clause could resolve as a column makes it unbound: a bare or
/// delimited identifier that is not a keyword of a boolean expression, a
/// number, a parameter, a function call, a type after `AS` or `::`, a
/// collation after `COLLATE` or a string prefix, and any name qualified by
/// something other than the row.
pub(super) fn handwritten_sql(
    backend: DatabaseBackend,
    clause: &str,
    binds: usize,
) -> Result<(RowBoundSql, bool), PolicySqlRefusal> {
    let mut tokens = Vec::new();
    let readable = scan_sql(backend, clause, |token| tokens.push(token));
    if tokens
        .iter()
        .any(|token| token.kind == SqlTokenKind::Comment)
    {
        return Err(PolicySqlRefusal::Comment);
    }
    readable.map_err(|_| PolicySqlRefusal::Unreadable)?;
    let text = |token: &SqlToken| &clause[token.start..token.end];
    let at = |index: Option<usize>| index.and_then(|index| tokens.get(index));
    let symbol = |token: Option<&SqlToken>, symbol: &str| {
        token.is_some_and(|token| token.kind == SqlTokenKind::Symbol && text(token) == symbol)
    };
    let word = |token: Option<&SqlToken>, word: &str| {
        token.is_some_and(|token| {
            token.kind == SqlTokenKind::Word && text(token).eq_ignore_ascii_case(word)
        })
    };
    // The qualifier: the bare word, not after a dot.
    let qualifier = |index: Option<usize>| {
        word(at(index), READ_PREDICATE_ROW)
            && !symbol(at(index.and_then(|i| i.checked_sub(1))), ".")
    };
    let implicit_rowid = |name: &str| {
        backend == DatabaseBackend::Sqlite && matches!(name, "rowid" | "_rowid_" | "oid")
    };
    // Whether an operand ends at `token`, so that an operator may follow.
    // Whether the token at `index` is a word that reads as a keyword
    // expecting an operand. A word directly after a dot is the last part of
    // a qualified name: always an identifier, whatever it spells.
    let expects_operand = |index: Option<usize>| {
        at(index).is_some_and(|token| {
            token.kind == SqlTokenKind::Word
                && !symbol(at(index.and_then(|index| index.checked_sub(1))), ".")
                && policy_sql_expects_operand(&text(token).to_ascii_lowercase())
        })
    };
    // Whether an operand ends at the token at `index`, so that an operator
    // may follow.
    let ends_operand = |index: Option<usize>| {
        at(index).is_some_and(|token| match token.kind {
            SqlTokenKind::StringLiteral
            | SqlTokenKind::QuotedIdentifier
            | SqlTokenKind::Placeholder => true,
            SqlTokenKind::Symbol => matches!(text(token), ")" | "]"),
            SqlTokenKind::Word => !expects_operand(index),
            SqlTokenKind::Comment => false,
        })
    };
    // Only anonymous placeholders compose: the statement numbers them in
    // order after the binds before them. Each clause carries exactly its
    // own values.
    let mut placeholders = 0;
    for token in &tokens {
        match token.kind {
            SqlTokenKind::Placeholder if text(token) == "?" => placeholders += 1,
            SqlTokenKind::Placeholder => return Err(PolicySqlRefusal::NamedPlaceholder),
            SqlTokenKind::Word if matches!(text(token).as_bytes()[0], b'@' | b':' | b'$') => {
                return Err(PolicySqlRefusal::NamedPlaceholder);
            }
            _ => {}
        }
    }
    if placeholders != binds {
        return Err(PolicySqlRefusal::PlaceholderCount);
    }
    let mut sql = RowBoundSql::default();
    let mut copied = 0;
    let mut bound = true;
    // Open parentheses and brackets, so the clause can close neither its
    // own group nor the group it is composed into.
    let mut open: Vec<&str> = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let before = at(index.checked_sub(1));
        let after = at(Some(index + 1));
        // Whitespace the lexer does not skip would be read as part of a
        // word here and as a separator by the database.
        if !matches!(
            token.kind,
            SqlTokenKind::StringLiteral | SqlTokenKind::QuotedIdentifier
        ) && text(token)
            .chars()
            .any(|character| character == '\u{feff}' || character.is_whitespace())
        {
            return Err(PolicySqlRefusal::HiddenWhitespace);
        }
        let after_dot = symbol(before, ".");
        // Whether this name is a column of the governed row.
        let of_row = after_dot && qualifier(index.checked_sub(2));
        match token.kind {
            SqlTokenKind::Word => {
                let lower = text(token).to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "select"
                        | "from"
                        | "join"
                        | "with"
                        | "union"
                        | "intersect"
                        | "except"
                        | "values"
                        | "table"
                ) {
                    return Err(PolicySqlRefusal::Keyword);
                }
                if backend == DatabaseBackend::Mssql && lower.starts_with('#') {
                    return Err(PolicySqlRefusal::TemporaryName);
                }
                // SQLite reads `x IN t` and `x IN f(...)` as a table or
                // table-valued function, and so `x IN (f(...))` for a
                // function it does not know as scalar.
                if backend == DatabaseBackend::Sqlite && lower == "in" && !after_dot {
                    if !symbol(after, "(") {
                        return Err(PolicySqlRefusal::TableOperand);
                    }
                    let operand = at(Some(index + 2));
                    if operand.is_some_and(|operand| operand.kind == SqlTokenKind::Word)
                        && symbol(at(Some(index + 3)), "(")
                        && !operand.is_some_and(|operand| {
                            SQLITE_SCALAR_FUNCTIONS
                                .binary_search(&text(operand).to_ascii_lowercase().as_str())
                                .is_ok()
                        })
                    {
                        return Err(PolicySqlRefusal::TableOperand);
                    }
                }
                if implicit_rowid(&lower) {
                    return Err(PolicySqlRefusal::ImplicitRowid);
                }
                let adjacent = |left: &SqlToken, right: Option<&SqlToken>| {
                    right.is_some_and(|right| right.start == left.end)
                };
                let quoted = |token: Option<&SqlToken>| {
                    token.is_some_and(|token| {
                        matches!(
                            token.kind,
                            SqlTokenKind::StringLiteral | SqlTokenKind::QuotedIdentifier
                        )
                    })
                };
                if backend == DatabaseBackend::Postgres
                    && lower == "u"
                    && symbol(after, "&")
                    && adjacent(token, after)
                    && quoted(at(Some(index + 2)))
                    && after.is_some_and(|ampersand| adjacent(ampersand, at(Some(index + 2))))
                {
                    return Err(PolicySqlRefusal::UnicodeEscape);
                }
                if qualifier(Some(index)) {
                    if !symbol(after, ".") {
                        return Err(PolicySqlRefusal::AmbiguousRow);
                    }
                    sql.push_str(&clause[copied..token.start]);
                    sql.push_row();
                    copied = token.end;
                    continue;
                }
                let number = lower.as_bytes()[0].is_ascii_digit();
                let allowed = if after_dot {
                    // A column of the row, or the fraction of a number:
                    // after its whole part, or with none (`.5`). A dot
                    // directly before a digit starts a number unless a
                    // name, a quote or a closing bracket precedes it.
                    of_row
                        || (number
                            && before.is_some_and(|dot| dot.end == token.start)
                            && at(index.checked_sub(2)).is_none_or(|whole| match whole.kind {
                                SqlTokenKind::Word => {
                                    text(whole).as_bytes()[0].is_ascii_digit()
                                        || expects_operand(index.checked_sub(2))
                                }
                                SqlTokenKind::Symbol => !matches!(text(whole), ")" | "]"),
                                SqlTokenKind::Placeholder => true,
                                _ => false,
                            }))
                } else {
                    number
                        || symbol(after, "(")
                        || POLICY_SQL_RESERVED.binary_search(&lower.as_str()).is_ok()
                        // An operator, after an operand or after the `NOT`
                        // that negates it.
                        || (policy_sql_operator(backend, &lower)
                            && (ends_operand(index.checked_sub(1))
                                || (word(before, "not")
                                    && ends_operand(index.checked_sub(2))
                                    && matches!(
                                        lower.as_str(),
                                        "between"
                                            | "glob"
                                            | "ilike"
                                            | "in"
                                            | "like"
                                            | "regexp"
                                            | "similar"
                                    ))))
                        // PostgreSQL `SIMILAR TO` and `IS [NOT] UNKNOWN`.
                        || (backend == DatabaseBackend::Postgres
                            && ((lower == "to" && word(before, "similar"))
                                || (lower == "unknown"
                                    && (word(before, "is")
                                        || (word(before, "not")
                                            && word(at(index.checked_sub(2)), "is"))))))
                        || policy_sql_constant(backend, &lower)
                        || word(before, "as")
                        || word(before, "collate")
                        || (symbol(before, ":") && symbol(at(index.checked_sub(2)), ":"))
                        || (after.is_some_and(|next| next.kind == SqlTokenKind::StringLiteral)
                            && adjacent(token, after))
                };
                bound &= allowed;
            }
            SqlTokenKind::QuotedIdentifier => {
                let name = delimited_name(text(token));
                if generated_name(&name) {
                    return Err(PolicySqlRefusal::ReservedName);
                }
                if implicit_rowid(&name) {
                    return Err(PolicySqlRefusal::ImplicitRowid);
                }
                bound &= of_row;
            }
            SqlTokenKind::StringLiteral => {
                if after.is_some_and(|next| next.kind == SqlTokenKind::StringLiteral) {
                    return Err(PolicySqlRefusal::StringContinuation);
                }
                // A string beside a dot stands where an identifier does:
                // some dialects read it as a name.
                if after_dot || symbol(after, ".") {
                    return Err(PolicySqlRefusal::StringIdentifier);
                }
            }
            SqlTokenKind::Symbol => match text(token) {
                // MySQL reads `#` to the end of the line as a comment.
                "#" if backend == DatabaseBackend::Mysql => {
                    return Err(PolicySqlRefusal::Comment);
                }
                ";" => return Err(PolicySqlRefusal::Unbalanced),
                opening @ ("(" | "[") => open.push(opening),
                closing @ (")" | "]") => {
                    let opening = if closing == ")" { "(" } else { "[" };
                    if open.pop() != Some(opening) {
                        return Err(PolicySqlRefusal::Unbalanced);
                    }
                }
                _ => {}
            },
            SqlTokenKind::Comment | SqlTokenKind::Placeholder => {}
        }
    }
    if !open.is_empty() {
        return Err(PolicySqlRefusal::Unbalanced);
    }
    sql.push_str(&clause[copied..]);
    Ok((sql, bound))
}

/// A hand-written filter expression as a policy, and whether every column
/// it tests is written through the row qualifier: see [`handwritten_sql`].
pub(super) fn handwritten_policy(
    backend: DatabaseBackend,
    expression: &FilterExpression,
    bound: &mut bool,
) -> Result<Policy, PolicySqlRefusal> {
    Ok(match expression {
        FilterExpression::Raw { clause, values }
        | FilterExpression::TrustedFragment { clause, values } => {
            let (sql, clause_bound) = handwritten_sql(backend, clause, values.len())?;
            *bound &= clause_bound;
            Policy::Sql {
                sql,
                values: values
                    .iter()
                    .cloned()
                    .map(SqlValue::into_policy_bind)
                    .collect(),
            }
        }
        FilterExpression::And(children) => Policy::And(
            children
                .iter()
                .map(|child| handwritten_policy(backend, child, bound))
                .collect::<Result<_, _>>()?,
        ),
        FilterExpression::Or(children) => Policy::Or(
            children
                .iter()
                .map(|child| handwritten_policy(backend, child, bound))
                .collect::<Result<_, _>>()?,
        ),
    })
}

/// `Err` unless `conditions`, read with the backend's lexer so that text in
/// strings, delimited names and comments is not counted, hold exactly
/// `binds` placeholders in total. A filter's conditions share one flat list
/// of bind values, which is divided among them by their placeholder counts:
/// a surplus value would be dropped silently and a missing one would shift
/// the values of the conditions after it.
pub(super) fn ensure_bind_count(
    backend: DatabaseBackend,
    conditions: &[String],
    binds: usize,
) -> Result<(), PolicySqlRefusal> {
    let mut placeholders = 0;
    for condition in conditions {
        scan_sql(backend, condition, |token| {
            placeholders += usize::from(token.kind == SqlTokenKind::Placeholder);
        })
        .map_err(|_| PolicySqlRefusal::Unreadable)?;
    }
    if placeholders != binds {
        return Err(PolicySqlRefusal::PlaceholderCount);
    }
    Ok(())
}

/// `filter` as a policy over the governed row, or `None` when it is empty,
/// and whether every column it tests is bound to the row. A generated
/// filter renders itself for the row; any other filter's SQL is read by
/// [`handwritten_policy`].
pub(super) fn filter_policy<F: ReadVisibilityFilter>(
    backend: DatabaseBackend,
    filter: &F,
) -> async_graphql::Result<(Option<Policy>, bool)> {
    if let Some(generated) = filter.__gom_row_bound_filter() {
        let (conditions, values) = generated.conditions(READ_PREDICATE_ROW);
        ensure_bind_count(backend, &conditions, values.len())?;
        return Ok((generated.policy(backend), true));
    }
    // One call into the filter: everything below reads this one result.
    // It is a checked call for this dialect, so the default adapter counts
    // placeholders as `backend` reads them, whatever the build's default
    // backend is, and refuses a flat bind list that does not pair up. A
    // filter that returns an expression of its own is validated leaf by
    // leaf below.
    let expression = super::super::query::checked_filter_expression(backend, || {
        filter.to_row_bound_filter_expression()
    })
    .map_err(|_| PolicySqlRefusal::PlaceholderCount)?;
    let mut bound = true;
    let policy = expression
        .map(|expression| handwritten_policy(backend, &expression, &mut bound))
        .transpose()?;
    Ok((policy, bound))
}

pub(super) fn filter_policy_at_clock<F: ReadVisibilityFilter>(
    backend: DatabaseBackend,
    filter: &F,
    clock: PolicyClock,
) -> async_graphql::Result<(Option<Policy>, bool)> {
    if let Some(generated) = filter.__gom_row_bound_filter_at_clock(clock) {
        let (conditions, values) = generated.conditions(READ_PREDICATE_ROW);
        ensure_bind_count(backend, &conditions, values.len())?;
        return Ok((generated.policy(backend), true));
    }
    filter_policy(backend, filter)
}

/// The names a new subquery scope must not reuse: every reserved name
/// (`__gom_...`, lower-cased) that the SQL inside the scope mentions, bare
/// or delimited, as a table, an alias or a common table expression, plus
/// each table and alias the caller knows to be visible around it.
///
/// A row alias exists so that a column its table lacks fails the statement.
/// SQLite keeps searching enclosing scopes for a table exposing the same
/// name, and a common table expression shadows a table of its name, so an
/// alias or expression name must differ from every table and alias in
/// scope. All of them come from [`Self::level`] (#796).
pub(super) struct Scope {
    names: std::collections::BTreeSet<String>,
}

impl Scope {
    /// The reserved names `sql` mentions.
    pub(super) fn of(backend: DatabaseBackend, sql: &str) -> async_graphql::Result<Self> {
        let mut names = std::collections::BTreeSet::new();
        for token in sql_tokens(backend, sql)? {
            let text = &sql[token.start..token.end];
            let name = match token.kind {
                SqlTokenKind::Word => text.to_ascii_lowercase(),
                SqlTokenKind::QuotedIdentifier => delimited_name(text),
                _ => continue,
            };
            if name.starts_with("__gom_") {
                names.insert(name);
            }
        }
        Ok(Self { names })
    }

    /// Also avoid `table`'s own name, the qualifier it is visible by.
    pub(super) fn table(mut self, backend: DatabaseBackend, table: &str) -> Self {
        self.names
            .insert(backend.table_name_part(table).to_ascii_lowercase());
        self
    }

    /// The lowest level `N` (from 1) for which no name in scope is
    /// `<prefix>N` or starts with `<prefix>N_`, for every prefix given. The
    /// names `<prefix>N` and `<prefix>N_<suffix>` are then free to use.
    pub(super) fn level(&self, prefixes: &[&str]) -> usize {
        (1..)
            .find(|level| {
                !prefixes.iter().any(|prefix| {
                    let taken = format!("{prefix}{level}");
                    let derived = format!("{taken}_");
                    self.names
                        .iter()
                        .any(|name| *name == taken || name.starts_with(&derived))
                })
            })
            .unwrap_or(usize::MAX)
    }
}

/// The prefixes of a relation's row alias and derived-table alias.
pub(super) const ROW_ALIASES: &[&str] = &["__gom_row_", "__gom_visibility_"];
/// The prefix of a closure's common table expression, and of the aliases
/// derived from it.
pub(super) const CLOSURE_ALIASES: &[&str] = &["__gom_closure_"];

/// A persisted physical column of `T`. A table-qualified column is accepted
/// only when its qualifier names `T`'s own table: the predicate binds the
/// column to `T`'s row, so any other qualifier is refused rather than
/// stripped (#782).
pub(super) fn validate_column<B: OrmBackend, T: Entity>(column: &str) -> async_graphql::Result<()> {
    // Every SQLite table has an implicit row id under these names. If a
    // declared column of that name were missing from the table, SQLite
    // would read the row id instead of failing the statement.
    if B::DIALECT == DatabaseBackend::Sqlite
        && matches!(
            B::DIALECT
                .delimited_column_identifier(column)
                .trim_matches('"')
                .to_ascii_lowercase()
                .as_str(),
            "rowid" | "_rowid_" | "oid"
        )
    {
        return Err(PolicySqlRefusal::ImplicitRowid.into());
    }
    if T::columns()
        .iter()
        .any(|definition| definition.name == column)
        && B::DIALECT.column_qualifier_names_table(column, T::TABLE_NAME)
    {
        Ok(())
    } else {
        Err(invalid())
    }
}

/// Whether rendered policy SQL contains the ORM's never-true term `1 = 0`
/// (an empty `in_list` or `or` list, or another generated match-nothing
/// fallback) as a standalone comparison. Bound values are placeholders, so a
/// clause never contains caller text.
pub(super) fn contains_match_nothing(clause: &str) -> bool {
    fn word(c: char) -> bool {
        c.is_alphanumeric()
            || matches!(
                c,
                '_' | '"' | '\'' | '`' | '[' | ']' | '.' | '$' | '@' | '?'
            )
    }
    let chars = clause.chars().collect::<Vec<_>>();
    let skip = |mut index: usize| {
        while chars.get(index).is_some_and(|c| c.is_whitespace()) {
            index += 1;
        }
        index
    };
    (0..chars.len()).any(|start| {
        if chars[start] != '1' || (start > 0 && word(chars[start - 1])) {
            return false;
        }
        let equals = skip(start + 1);
        if chars.get(equals) != Some(&'=') {
            return false;
        }
        let zero = skip(equals + 1);
        chars.get(zero) == Some(&'0') && !chars.get(zero + 1).is_some_and(|c| word(*c))
    })
}
