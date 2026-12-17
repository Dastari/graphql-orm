use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BackendKind {
    Sqlite,
    Postgres,
    Mssql,
}

impl BackendKind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Sqlite => "sqlite",
            Self::Postgres => "postgres",
            Self::Mssql => "mssql",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        match name {
            "sqlite" => Some(Self::Sqlite),
            "postgres" | "postgresql" => Some(Self::Postgres),
            "mssql" | "sqlserver" | "sql-server" => Some(Self::Mssql),
            _ => None,
        }
    }

    fn feature_enabled(self) -> bool {
        match self {
            Self::Sqlite => cfg!(feature = "sqlite"),
            Self::Postgres => cfg!(feature = "postgres"),
            Self::Mssql => cfg!(feature = "mssql"),
        }
    }
}

pub(crate) fn enabled_backends() -> Vec<BackendKind> {
    let mut backends = Vec::new();
    if cfg!(feature = "sqlite") {
        backends.push(BackendKind::Sqlite);
    }
    if cfg!(feature = "postgres") {
        backends.push(BackendKind::Postgres);
    }
    if cfg!(feature = "mssql") {
        backends.push(BackendKind::Mssql);
    }
    backends
}

pub(crate) fn resolve_backend(
    requested: Option<&syn::LitStr>,
    fallback_span: proc_macro2::Span,
    context: &str,
) -> syn::Result<BackendKind> {
    if let Some(literal) = requested {
        let requested = literal.value();
        let span = literal.span();
        let backend = BackendKind::from_name(&requested).ok_or_else(|| {
            syn::Error::new(
                span,
                format!(
                    "unsupported graphql-orm backend `{requested}`; expected sqlite, postgres, or mssql"
                ),
            )
        })?;
        if !backend.feature_enabled() {
            return Err(syn::Error::new(
                span,
                format!(
                    "graphql-orm backend `{}` was requested for {context}, but the `{}` feature is not enabled",
                    backend.name(),
                    backend.name()
                ),
            ));
        }
        return Ok(backend);
    }

    let enabled = enabled_backends();
    match enabled.as_slice() {
        [backend] => Ok(*backend),
        [] => Err(syn::Error::new(
            fallback_span,
            "enable at least one graphql-orm backend feature: sqlite, postgres, or mssql",
        )),
        _ => Err(syn::Error::new(
            fallback_span,
            format!(
                "multiple graphql-orm backend features are enabled ({}); specify backend = \"sqlite\", \"postgres\", or \"mssql\" on {context}",
                enabled
                    .iter()
                    .map(|backend| backend.name())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )),
    }
}

pub(crate) fn backend_marker_tokens(backend: BackendKind) -> proc_macro2::TokenStream {
    match backend {
        BackendKind::Sqlite => quote! { ::graphql_orm::SqliteBackend },
        BackendKind::Postgres => quote! { ::graphql_orm::PostgresBackend },
        BackendKind::Mssql => quote! { ::graphql_orm::MssqlBackend },
    }
}

pub(crate) fn backend_row_type_tokens(backend: BackendKind) -> proc_macro2::TokenStream {
    let marker = backend_marker_tokens(backend);
    quote! { <#marker as ::graphql_orm::OrmBackend>::Row }
}

pub(crate) fn backend_pool_type_tokens(backend: BackendKind) -> proc_macro2::TokenStream {
    let marker = backend_marker_tokens(backend);
    quote! { <#marker as ::graphql_orm::OrmBackend>::Pool }
}

pub(crate) fn backend_dialect_expr(backend: BackendKind) -> proc_macro2::TokenStream {
    let marker = backend_marker_tokens(backend);
    quote! { <#marker as ::graphql_orm::OrmBackend>::DIALECT }
}

pub(crate) fn backend_helper_import_tokens(backend: BackendKind) -> proc_macro2::TokenStream {
    match backend {
        BackendKind::Sqlite => quote! {
            use ::graphql_orm::sqlx::Row;
            use ::graphql_orm::db::sqlite_helpers::*;
        },
        BackendKind::Postgres => quote! {
            use ::graphql_orm::sqlx::Row;
            use ::graphql_orm::db::postgres_helpers::*;
        },
        BackendKind::Mssql => quote! {
            use ::graphql_orm::db::mssql_helpers::*;
        },
    }
}

pub(crate) fn backend_current_epoch_expr(backend: BackendKind) -> &'static str {
    // Store defaults without redundant outer parentheses. SQLite DDL rendering
    // re-wraps non-literal defaults as `DEFAULT (expr)`, and PRAGMA table_info
    // returns the unwrapped form (`unixepoch()`). Keeping metadata unwrapped
    // avoids false AlterColumn plans after reopening a file-backed database.
    match backend {
        BackendKind::Postgres => "EXTRACT(EPOCH FROM NOW())::bigint",
        BackendKind::Mssql => "DATEDIFF_BIG(second, '1970-01-01', SYSUTCDATETIME())",
        BackendKind::Sqlite => "unixepoch()",
    }
}

pub(crate) fn backend_current_timestamp_expr(
    backend: BackendKind,
    native_date: bool,
) -> &'static str {
    if native_date {
        match backend {
            BackendKind::Postgres => return "NOW()",
            BackendKind::Mssql => return "SYSUTCDATETIME()",
            BackendKind::Sqlite => {}
        }
    }
    backend_current_text_timestamp_expr(backend)
}

pub(crate) fn backend_current_text_timestamp_expr(backend: BackendKind) -> &'static str {
    match backend {
        BackendKind::Postgres => {
            r#"to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')"#
        }
        BackendKind::Mssql => "(CONVERT(varchar(27), SYSUTCDATETIME(), 126) + 'Z')",
        BackendKind::Sqlite => "strftime('%Y-%m-%dT%H:%M:%f000Z','now')",
    }
}

pub(crate) fn backend_current_offset_datetime_expr(backend: BackendKind) -> &'static str {
    match backend {
        BackendKind::Postgres => "NOW()",
        BackendKind::Mssql => "SYSDATETIMEOFFSET()",
        BackendKind::Sqlite => backend_current_text_timestamp_expr(backend),
    }
}

pub(crate) fn backend_quote_identifier(backend: BackendKind, identifier: &str) -> String {
    if backend != BackendKind::Mssql || backend_is_one_delimited_identifier(backend, identifier) {
        identifier.to_string()
    } else {
        format!("[{}]", identifier.replace(']', "]]"))
    }
}

/// Opening delimiter, closing delimiter, and whether a doubled closing
/// delimiter stands for one inside the name, matching the runtime
/// `DatabaseBackend` dialect.
fn backend_identifier_delimiters(backend: BackendKind) -> &'static [(char, char, bool)] {
    match backend {
        // SQLite reads `[...]` up to the first `]`, with no escape.
        BackendKind::Sqlite => &[('"', '"', true), ('`', '`', true), ('[', ']', false)],
        BackendKind::Postgres => &[('"', '"', true)],
        BackendKind::Mssql => &[('[', ']', true), ('"', '"', true)],
    }
}

/// Whether `identifier` is exactly one well-formed delimited identifier for
/// `backend`, the only input passed through unchanged (#782). It contains no
/// NUL, and its name may be empty only on SQLite. Matches the runtime
/// `DatabaseBackend` rule; the shared `identifier-paths.tsv` cases keep them
/// aligned.
pub(crate) fn backend_is_one_delimited_identifier(backend: BackendKind, identifier: &str) -> bool {
    if identifier.contains('\0') {
        return false;
    }
    let mut characters = identifier.chars();
    let Some(open) = characters.next() else {
        return false;
    };
    let Some(&(_, close, doubled)) = backend_identifier_delimiters(backend)
        .iter()
        .find(|(candidate, _, _)| *candidate == open)
    else {
        return false;
    };
    let mut empty = true;
    while let Some(character) = characters.next() {
        if character != close {
            empty = false;
            continue;
        }
        if doubled && characters.clone().next() == Some(close) {
            characters.next();
            empty = false;
            continue;
        }
        return (!empty || backend == BackendKind::Sqlite) && characters.next().is_none();
    }
    false
}

/// Split a SQL identifier path from the start of `input`. Each part must be
/// a bare token or one well-formed delimited identifier.
pub(crate) fn identifier_path_prefix(backend: BackendKind, input: &str) -> Option<(&str, &str)> {
    let mut rest = input;
    loop {
        let first = rest.chars().next()?;
        let length = if let Some(&(_, close, doubled)) = backend_identifier_delimiters(backend)
            .iter()
            .find(|(open, _, _)| *open == first)
        {
            let mut characters = rest.char_indices().skip(1).peekable();
            let end = loop {
                let (offset, character) = characters.next()?;
                if character == close {
                    if doubled && characters.peek().is_some_and(|&(_, next)| next == close) {
                        characters.next();
                    } else {
                        break offset + close.len_utf8();
                    }
                }
            };
            if !backend_is_one_delimited_identifier(backend, &rest[..end]) {
                return None;
            }
            end
        } else {
            let starts_identifier = |ch: char| {
                ch == '_'
                    || ch.is_ascii_alphabetic()
                    || (!ch.is_ascii() && !ch.is_whitespace())
                    || (backend == BackendKind::Mssql && matches!(ch, '#' | '@'))
            };
            if !starts_identifier(first) {
                return None;
            }
            rest.find(|ch: char| !starts_identifier(ch) && !ch.is_ascii_digit() && ch != '$')
                .unwrap_or(rest.len())
        };
        rest = &rest[length..];
        match rest.strip_prefix('.') {
            Some(next_part) => rest = next_part,
            None => return Some((&input[..input.len() - rest.len()], rest)),
        }
    }
}

/// Refuse a declared identifier path with a part that starts and ends with a
/// matching delimiter pair but is not exactly one well-formed, non-empty
/// delimited identifier for `backend`, such as `"a"b"`, `[a]]` or
/// `[a] , [b]` (#782). Earlier releases wrote such a part into SQL unchanged,
/// where it read as malformed SQL or as more than one token. Every other
/// declared name is accepted and rendered exactly as before.
pub(crate) fn validate_declared_identifier_path(
    backend: BackendKind,
    path: &str,
    span: proc_macro2::Span,
    attribute: &str,
) -> syn::Result<()> {
    if path.contains('\0') {
        return Err(syn::Error::new(
            span,
            format!(
                "{attribute} `{}` contains NUL, which no backend accepts in a name",
                path.escape_debug()
            ),
        ));
    }
    for part in identifier_path_parts(backend, path).filter(|part| !part.is_empty()) {
        let looks_delimited = backend_identifier_delimiters(backend)
            .iter()
            .any(|(open, close, _)| part.starts_with(*open) && part.ends_with(*close));
        if looks_delimited && !backend_is_one_delimited_identifier(backend, part) {
            return Err(syn::Error::new(
                span,
                format!(
                    "{attribute} part `{part}` starts and ends with a delimiter but is not one \
                     well-formed delimited identifier for the {} backend; double every closing \
                     delimiter inside it, or write the name without delimiters",
                    backend.name()
                ),
            ));
        }
    }
    Ok(())
}

/// Require one physical column. An explicit SQL delimiter distinguishes a
/// literal dot from a table qualification.
pub(crate) fn validate_declared_column(
    backend: BackendKind,
    column: &str,
    span: proc_macro2::Span,
) -> syn::Result<()> {
    let (open, delimiters) = if backend == BackendKind::Mssql {
        ('[', "square brackets")
    } else {
        ('"', "double quotes")
    };
    if column.contains('.')
        && !(column.starts_with(open) && backend_is_one_delimited_identifier(backend, column))
    {
        return Err(syn::Error::new(
            span,
            format!(
                "db_column must name one physical column; remove the table qualifier or enclose the entire literal dotted name in {delimiters}"
            ),
        ));
    }
    validate_declared_identifier_path(backend, column, span, "db_column")
}

/// The name one path part denotes: the inside of a well-formed delimited
/// identifier, or the part itself.
pub(crate) fn identifier_part_name(backend: BackendKind, part: &str) -> String {
    if !backend_is_one_delimited_identifier(backend, part) {
        return part.to_owned();
    }
    let mut characters = part.chars();
    let open = characters.next().unwrap_or_default();
    let (_, close, doubled) = backend_identifier_delimiters(backend)
        .iter()
        .copied()
        .find(|(candidate, _, _)| *candidate == open)
        .unwrap_or((open, open, false));
    let inner: String = characters.collect();
    let inner = inner.strip_suffix(close).unwrap_or(&inner);
    if doubled {
        inner.replace(&format!("{close}{close}"), &close.to_string())
    } else {
        inner.to_owned()
    }
}

pub(crate) fn same_identifier_part(backend: BackendKind, left: &str, right: &str) -> bool {
    match backend {
        BackendKind::Postgres => {
            // A bare part PostgreSQL folds; a delimited or quoted part keeps
            // its case, as the runtime's `postgres_resolved_identifier`.
            let resolved = |part: &str| {
                if backend_is_one_delimited_identifier(backend, part) {
                    identifier_part_name(backend, part)
                } else if part.starts_with('"') || backend_render_identifier(backend, part) != part
                {
                    part.to_owned()
                } else {
                    part.to_ascii_lowercase()
                }
            };
            resolved(left) == resolved(right)
        }
        BackendKind::Sqlite => identifier_part_name(backend, left)
            .eq_ignore_ascii_case(&identifier_part_name(backend, right)),
        BackendKind::Mssql => {
            identifier_part_name(backend, left) == identifier_part_name(backend, right)
        }
    }
}

// Keep these in sync with `graphql_orm::graphql::orm::dialect`; the runtime
// crate's `macro_reserved_identifier_lists_match_the_runtime` test compares them.
const SQLITE_RESERVED_IDENTIFIERS: &[&str] = &[
    "add",
    "all",
    "alter",
    "and",
    "as",
    "autoincrement",
    "between",
    "case",
    "cast",
    "check",
    "collate",
    "commit",
    "constraint",
    "create",
    "current_date",
    "current_time",
    "current_timestamp",
    "default",
    "deferrable",
    "delete",
    "distinct",
    "drop",
    "else",
    "escape",
    "except",
    "exists",
    "foreign",
    "from",
    "group",
    "having",
    "if",
    "in",
    "index",
    "insert",
    "intersect",
    "into",
    "is",
    "isnull",
    "join",
    "limit",
    "not",
    "nothing",
    "notnull",
    "null",
    "on",
    "or",
    "order",
    "primary",
    "raise",
    "references",
    "returning",
    "select",
    "set",
    "table",
    "then",
    "to",
    "transaction",
    "union",
    "unique",
    "update",
    "using",
    "values",
    "when",
    "where",
];

const POSTGRES_RESERVED_IDENTIFIERS: &[&str] = &[
    "all",
    "analyse",
    "analyze",
    "and",
    "any",
    "array",
    "as",
    "asc",
    "asymmetric",
    "authorization",
    "binary",
    "both",
    "case",
    "cast",
    "check",
    "collate",
    "collation",
    "column",
    "concurrently",
    "constraint",
    "create",
    "cross",
    "current_catalog",
    "current_date",
    "current_role",
    "current_schema",
    "current_time",
    "current_timestamp",
    "current_user",
    "default",
    "deferrable",
    "desc",
    "distinct",
    "do",
    "else",
    "end",
    "except",
    "false",
    "fetch",
    "for",
    "foreign",
    "freeze",
    "from",
    "full",
    "grant",
    "group",
    "having",
    "ilike",
    "in",
    "initially",
    "inner",
    "intersect",
    "into",
    "is",
    "isnull",
    "join",
    "lateral",
    "leading",
    "left",
    "like",
    "limit",
    "localtime",
    "localtimestamp",
    "natural",
    "not",
    "notnull",
    "null",
    "offset",
    "on",
    "only",
    "or",
    "order",
    "outer",
    "overlaps",
    "placing",
    "primary",
    "references",
    "returning",
    "right",
    "select",
    "session_user",
    "similar",
    "some",
    "symmetric",
    "system_user",
    "table",
    "tablesample",
    "then",
    "to",
    "trailing",
    "true",
    "union",
    "unique",
    "user",
    "using",
    "variadic",
    "verbose",
    "when",
    "where",
    "window",
    "with",
];

// SQL identifier delimiters may contain dots and doubled closing delimiters.
// Slice only at dots outside a delimited part, reading each part with the
// backend's own delimited forms, as the runtime `DatabaseBackend` splitter does.
// Byte offsets are safe because every delimiter is ASCII.
/// Split SQL identifier paths while preserving quoted dots and escapes.
pub(crate) fn identifier_path_parts(
    backend: BackendKind,
    identifier: &str,
) -> impl Iterator<Item = &str> {
    let delimiters = backend_identifier_delimiters(backend);
    let bytes = identifier.as_bytes();
    let mut start = 0;
    let mut offset = 0;
    std::iter::from_fn(move || {
        let mut closing: Option<(u8, bool)> = None;
        while offset < bytes.len() {
            let character = bytes[offset];
            offset += 1;
            match closing {
                Some((close, doubled)) if character == close => {
                    if doubled && bytes.get(offset) == Some(&close) {
                        offset += 1;
                    } else {
                        closing = None;
                    }
                }
                Some(_) => {}
                None => {
                    if offset - 1 == start
                        && let Some(&(_, close, doubled)) = delimiters
                            .iter()
                            .find(|(open, _, _)| u32::from(*open) == u32::from(character))
                    {
                        closing = Some((close as u8, doubled));
                    } else if character == b'.' {
                        let part = &identifier[start..offset - 1];
                        start = offset;
                        return Some(part);
                    }
                }
            }
        }
        if start <= bytes.len() {
            let part = &identifier[start..];
            start = bytes.len() + 1;
            Some(part)
        } else {
            None
        }
    })
}

/// An identifier as generated DML writes it, matching the runtime
/// `DatabaseBackend::render_identifier`: SQLite and PostgreSQL leave plain,
/// non-reserved names bare and delimit everything else; MSSQL brackets every
/// name as [`backend_quote_identifier`] does.
pub(crate) fn backend_render_identifier(backend: BackendKind, identifier: &str) -> String {
    let reserved = match backend {
        BackendKind::Mssql => return backend_quote_identifier(backend, identifier),
        BackendKind::Sqlite => SQLITE_RESERVED_IDENTIFIERS,
        BackendKind::Postgres => POSTGRES_RESERVED_IDENTIFIERS,
    };
    if backend_is_one_delimited_identifier(backend, identifier) {
        return identifier.to_string();
    }
    let mut characters = identifier.chars();
    let plain_start = |character: char| {
        character.is_ascii_alphabetic() || character == '_' || !character.is_ascii()
    };
    // SQLite reads a byte-order mark that starts a token as whitespace.
    let plain = characters.next().is_some_and(|first| {
        plain_start(first) && !(backend == BackendKind::Sqlite && first == '\u{feff}')
    }) && characters
        .all(|character| plain_start(character) || character.is_ascii_digit() || character == '$');
    if plain
        && reserved
            .binary_search(&identifier.to_ascii_lowercase().as_str())
            .is_err()
    {
        identifier.to_string()
    } else {
        format!("\"{}\"", identifier.replace('"', "\"\""))
    }
}

/// [`backend_render_identifier`] for each part, preserving quoted dots and escapes.
pub(crate) fn backend_render_identifier_path(backend: BackendKind, identifier: &str) -> String {
    identifier_path_parts(backend, identifier)
        .filter(|part| !part.is_empty())
        .map(|part| backend_render_identifier(backend, part))
        .collect::<Vec<_>>()
        .join(".")
}

/// Format a string as a T-SQL Unicode string literal (`N'...'`), doubling single quotes.
pub(crate) fn mssql_nstring_literal(value: &str) -> String {
    format!("N'{}'", value.replace('\'', "''"))
}

/// Canonicalize an MSSQL table identifier path to bracket-delimited segments
/// (`[schema].[table]` or `[table]`) for `OBJECT_ID(N'...')`, independent of
/// `QUOTED_IDENTIFIER` and safely escaping embedded `]` characters.
pub(crate) fn mssql_object_id_path(table: &str) -> String {
    identifier_path_parts(BackendKind::Mssql, table)
        .filter(|part| !part.is_empty())
        .map(|part| {
            let raw = identifier_part_name(BackendKind::Mssql, part);
            format!("[{}]", raw.replace(']', "]]"))
        })
        .collect::<Vec<_>>()
        .join(".")
}

/// Whether a declared table path's own name, compared without ASCII case and
/// with or without delimiters, is one that read-policy SQL generates:
/// `__gom_self`, `__gom_row_<n>`, `__gom_visibility_<n>`, `__gom_closure_<n>`
/// or `__gom_closure_<n>_<suffix>`. A table of such a name could take a row
/// alias's place or be shadowed by a closure's expression (#796). Other
/// names starting with `__gom_` are allowed: aliases are allocated around
/// them.
pub(crate) fn backend_table_name_is_reserved(backend: BackendKind, table: &str) -> bool {
    let numbered = |rest: &str| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit());
    identifier_path_parts(backend, table)
        .filter(|part| !part.is_empty())
        .last()
        .is_some_and(|part| {
            let unquoted = identifier_part_name(backend, part);
            let normalized = if backend == BackendKind::Mssql {
                unquoted.trim_end()
            } else {
                unquoted.as_str()
            };
            let name = normalized.to_ascii_lowercase();
            if name == "__gom_self" {
                return true;
            }
            if let Some(rest) = name
                .strip_prefix("__gom_row_")
                .or_else(|| name.strip_prefix("__gom_visibility_"))
            {
                return numbered(rest);
            }
            name.strip_prefix("__gom_closure_").is_some_and(|rest| {
                let (level, suffix) = rest.split_once('_').unwrap_or((rest, "x"));
                numbered(level) && !suffix.is_empty()
            })
        })
}

/// The runtime `DatabaseBackend` value for generated code that renders a
/// name only known at runtime, such as another entity's table.
pub(crate) fn backend_dialect_tokens(backend: BackendKind) -> proc_macro2::TokenStream {
    match backend {
        BackendKind::Sqlite => quote! { ::graphql_orm::graphql::orm::DatabaseBackend::Sqlite },
        BackendKind::Postgres => quote! { ::graphql_orm::graphql::orm::DatabaseBackend::Postgres },
        BackendKind::Mssql => quote! { ::graphql_orm::graphql::orm::DatabaseBackend::Mssql },
    }
}

/// Format a declared table or column path for entity metadata identity
/// constants (`TABLE_NAME`, `PRIMARY_KEY`, `PRIMARY_KEYS`): SQL Server
/// brackets each path segment while SQLite and PostgreSQL keep the declared
/// spelling (SQL-emitting code uses [`backend_render_identifier_path`]).
pub(crate) fn backend_quote_identifier_path(backend: BackendKind, identifier: &str) -> String {
    if backend == BackendKind::Mssql {
        identifier_path_parts(backend, identifier)
            .filter(|part| !part.is_empty())
            .map(|part| backend_quote_identifier(backend, part))
            .collect::<Vec<_>>()
            .join(".")
    } else {
        identifier.to_string()
    }
}

/// Bind placeholder for a 1-based parameter position on `backend`.
pub(crate) fn backend_placeholder(backend: BackendKind, index: usize) -> String {
    match backend {
        BackendKind::Postgres => format!("${index}"),
        BackendKind::Mssql => format!("@P{index}"),
        BackendKind::Sqlite => "?".to_string(),
    }
}

/// Delimit a single identifier for `backend`, matching runtime
/// `SqlDialect::quote_identifier`: `"..."` on SQLite/PostgreSQL, `[...]` on
/// SQL Server, passing through an already well-formed delimited identifier.
pub(crate) fn backend_delimit_identifier(backend: BackendKind, identifier: &str) -> String {
    if backend_is_one_delimited_identifier(backend, identifier) {
        return identifier.to_string();
    }
    match backend {
        BackendKind::Mssql => format!("[{}]", identifier.replace(']', "]]")),
        BackendKind::Sqlite | BackendKind::Postgres => {
            format!("\"{}\"", identifier.replace('"', "\"\""))
        }
    }
}

/// [`backend_delimit_identifier`] for each part of a qualified identifier path,
/// matching runtime `SqlDialect::quote_identifier_path`.
pub(crate) fn backend_delimit_identifier_path(backend: BackendKind, identifier: &str) -> String {
    identifier_path_parts(backend, identifier)
        .filter(|part| !part.is_empty())
        .map(|part| backend_delimit_identifier(backend, part))
        .collect::<Vec<_>>()
        .join(".")
}

/// Delimit a table path while preserving PostgreSQL case-folding of plain,
/// non-reserved components, matching runtime
/// `DatabaseBackend::render_table_identifier_path`.
pub(crate) fn backend_render_table_identifier_path(
    backend: BackendKind,
    identifier: &str,
) -> String {
    if backend != BackendKind::Postgres {
        return backend_delimit_identifier_path(backend, identifier);
    }
    identifier_path_parts(backend, identifier)
        .filter(|part| !part.is_empty())
        .map(|part| {
            if !part.starts_with('"')
                && !backend_is_one_delimited_identifier(backend, part)
                && backend_render_identifier(backend, part) == part
            {
                backend_delimit_identifier(backend, &part.to_ascii_lowercase())
            } else {
                backend_delimit_identifier(backend, part)
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

/// Render one persisted field's `SELECT` projection expression, matching
/// `DatabaseEntity::column_names()`.
pub(crate) fn backend_select_column_sql(
    backend: BackendKind,
    db_col: &str,
    is_spatial: bool,
    mssql_money: bool,
) -> String {
    let db_col_sql = backend_render_identifier_path(backend, db_col);
    if is_spatial && backend == BackendKind::Postgres {
        format!("ST_AsGeoJSON({db_col_sql}, 9, 8)::text AS {db_col_sql}")
    } else if mssql_money {
        format!("CAST({db_col_sql} AS DECIMAL(19,4)) AS {db_col_sql}")
    } else {
        db_col_sql
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StaticRowLockMode {
    None,
    CreatedRowReadback,
    ForUpdate,
}

/// Table-level hint and trailing suffix for a static point `SELECT`, matching
/// `graphql_orm::__private::repository_write::RowLockMode`.
pub(crate) fn backend_row_lock_clauses(
    backend: BackendKind,
    lock_mode: StaticRowLockMode,
) -> (&'static str, &'static str) {
    let table_hint = match (lock_mode, backend) {
        (
            StaticRowLockMode::CreatedRowReadback | StaticRowLockMode::ForUpdate,
            BackendKind::Mssql,
        ) => " WITH (UPDLOCK, HOLDLOCK)",
        _ => "",
    };
    let suffix = match (lock_mode, backend) {
        (StaticRowLockMode::ForUpdate, BackendKind::Postgres) => " FOR UPDATE",
        _ => "",
    };
    (table_hint, suffix)
}

/// Render an ordered `col1 = p1 AND col2 = p2` predicate with delimited column
/// paths and 1-based backend placeholders.
pub(crate) fn backend_render_key_where_clause(backend: BackendKind, columns: &[&str]) -> String {
    columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            format!(
                "{} = {}",
                backend_delimit_identifier_path(backend, column),
                backend_placeholder(backend, index + 1),
            )
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// Render an ordered `col1 = ? AND col2 = ?` predicate with delimited column
/// paths for dynamic-prefix statements (e.g. composite `UPDATE`) normalized at
/// runtime after the `SET` clause.
pub(crate) fn backend_render_key_where_qmarks(backend: BackendKind, columns: &[&str]) -> String {
    columns
        .iter()
        .map(|column| format!("{} = ?", backend_delimit_identifier_path(backend, column)))
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// Render a static `INSERT ... ON CONFLICT DO NOTHING` (or SQL Server
/// `WHERE NOT EXISTS`) statement with backend-native placeholders, matching
/// `normalize_sql(&render_insert_if_absent_sql(...), 1)`.
pub(crate) fn backend_render_insert_if_absent_sql(
    backend: BackendKind,
    table_name: &str,
    insert_columns: &[String],
    numbered_insert_values: &[String],
    conflict_columns: &[String],
) -> String {
    let table = backend_render_table_identifier_path(backend, table_name);
    let columns = insert_columns
        .iter()
        .map(|column| backend_delimit_identifier_path(backend, column))
        .collect::<Vec<_>>()
        .join(", ");
    let conflicts = conflict_columns
        .iter()
        .map(|column| backend_delimit_identifier_path(backend, column))
        .collect::<Vec<_>>()
        .join(", ");
    if backend == BackendKind::Mssql {
        let predicates = conflict_columns
            .iter()
            .map(|column| {
                let quoted = backend_delimit_identifier_path(backend, column);
                format!("target.{quoted} = source.{quoted}")
            })
            .collect::<Vec<_>>()
            .join(" AND ");
        let source_projection = numbered_insert_values.join(", ");
        let source_columns = insert_columns
            .iter()
            .map(|column| {
                format!(
                    "source.{}",
                    backend_delimit_identifier_path(backend, column)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        return format!(
            "INSERT INTO {table} ({columns}) SELECT {source_columns} \
             FROM (VALUES ({source_projection})) AS source ({columns}) \
             WHERE NOT EXISTS (SELECT 1 FROM {table} AS target WITH (UPDLOCK, HOLDLOCK) \
             WHERE {predicates})"
        );
    }
    format!(
        "INSERT INTO {table} ({columns}) VALUES ({}) ON CONFLICT ({conflicts}) DO NOTHING",
        numbered_insert_values.join(", ")
    )
}

/// Render a static upsert statement with backend-native placeholders, matching
/// `render_numbered_upsert_sql(...)`. The SQL Server
/// batch compares `bound_columns` of the conflict key with their insert values:
/// a bind takes the stored column's collation, while the copied source row has
/// the database's default one and SQL Server refuses to compare the two.
#[allow(clippy::too_many_arguments)]
pub(crate) fn backend_render_upsert_sql(
    backend: BackendKind,
    table_name: &str,
    insert_columns: &[String],
    numbered_insert_values: &[String],
    conflict_columns: &[String],
    bound_columns: &[String],
    update_columns: &[String],
    updated_at_expr: Option<&str>,
    managed_version: Option<&str>,
) -> String {
    let quoted_table = backend_render_table_identifier_path(backend, table_name);
    let quoted_insert_columns = insert_columns
        .iter()
        .map(|column| backend_delimit_identifier_path(backend, column))
        .collect::<Vec<_>>();
    let quoted_conflict_columns = conflict_columns
        .iter()
        .map(|column| backend_delimit_identifier_path(backend, column))
        .collect::<Vec<_>>();
    if backend == BackendKind::Mssql {
        let mut assignments = update_columns
            .iter()
            .map(|column| {
                let quoted = backend_delimit_identifier_path(backend, column);
                format!("target.{quoted} = source.{quoted}")
            })
            .collect::<Vec<_>>();
        if let Some(clock) = updated_at_expr {
            assignments.push(format!(
                "target.{} = {}",
                backend_delimit_identifier(backend, "updated_at"),
                clock
            ));
        }
        let mut predicates = conflict_columns
            .iter()
            .map(|column| {
                let quoted = backend_delimit_identifier_path(backend, column);
                let bound = bound_columns
                    .contains(column)
                    .then(|| insert_columns.iter().position(|name| name == column))
                    .flatten();
                match bound {
                    Some(index) => {
                        format!("target.{quoted} = {}", numbered_insert_values[index])
                    }
                    None => format!("target.{quoted} = source.{quoted}"),
                }
            })
            .collect::<Vec<_>>();
        if let Some(column) = managed_version {
            let quoted = backend_delimit_identifier_path(backend, column);
            assignments.push(format!("target.{quoted} = target.{quoted} + 1"));
            predicates.push(format!("target.{quoted} < {}", i64::MAX));
        }
        if assignments.is_empty()
            && let Some(column) = conflict_columns.first()
        {
            let quoted = backend_delimit_identifier_path(backend, column);
            assignments.push(format!("target.{quoted} = target.{quoted}"));
        }
        let predicates = predicates.join(" AND ");
        let source_projection = numbered_insert_values
            .iter()
            .zip(&quoted_insert_columns)
            .map(|(value, column)| format!("{value} AS {column}"))
            .collect::<Vec<_>>()
            .join(", ");
        let outer = "(SELECT TOP (1) [__graphql_orm_upsert_outer] FROM #graphql_orm_upsert_source)";
        return format!(
            "SELECT {source_projection}, @@TRANCOUNT AS [__graphql_orm_upsert_outer] \
             INTO #graphql_orm_upsert_source; \
             BEGIN TRY \
             IF {outer} = 0 BEGIN TRANSACTION; \
             UPDATE target WITH (UPDLOCK, HOLDLOCK) SET {} \
             FROM {quoted_table} AS target CROSS JOIN #graphql_orm_upsert_source AS source \
             WHERE {predicates}; \
             IF @@ROWCOUNT = 0 BEGIN \
             INSERT INTO {quoted_table} ({}) SELECT {} FROM #graphql_orm_upsert_source; END; \
             IF {outer} = 0 COMMIT TRANSACTION; \
             END TRY \
             BEGIN CATCH \
             IF OBJECT_ID(N'tempdb..#graphql_orm_upsert_source') IS NOT NULL BEGIN \
             IF {outer} = 0 AND @@TRANCOUNT > 0 ROLLBACK TRANSACTION; \
             IF XACT_STATE() <> -1 DROP TABLE #graphql_orm_upsert_source; \
             END; \
             THROW; \
             END CATCH; \
             DROP TABLE #graphql_orm_upsert_source",
            assignments.join(", "),
            quoted_insert_columns.join(", "),
            quoted_insert_columns.join(", "),
        );
    }
    let mut set_clauses = update_columns
        .iter()
        .map(|column| {
            let quoted = backend_delimit_identifier_path(backend, column);
            format!("{quoted} = EXCLUDED.{quoted}")
        })
        .collect::<Vec<_>>();
    if let Some(clock) = updated_at_expr {
        set_clauses.push(format!(
            "{} = {}",
            backend_delimit_identifier(backend, "updated_at"),
            clock
        ));
    }
    let mut version_guard = String::new();
    if let Some(column) = managed_version {
        let quoted = backend_delimit_identifier_path(backend, column);
        set_clauses.push(format!("{quoted} = {quoted_table}.{quoted} + 1"));
        version_guard = format!(" WHERE {quoted_table}.{quoted} < {}", i64::MAX);
    }
    if set_clauses.is_empty()
        && let Some(column) = conflict_columns.first()
    {
        let quoted = backend_delimit_identifier_path(backend, column);
        set_clauses.push(format!("{quoted} = {quoted_table}.{quoted}"));
    }

    format!(
        "INSERT INTO {} ({}) VALUES ({}) ON CONFLICT ({}) DO UPDATE SET {}{}",
        quoted_table,
        quoted_insert_columns.join(", "),
        numbered_insert_values.join(", "),
        quoted_conflict_columns.join(", "),
        set_clauses.join(", "),
        version_guard
    )
}

#[cfg(test)]
mod identifier_path_tests {
    use super::*;

    #[test]
    fn malformed_delimited_declared_names_are_refused() {
        let span = proc_macro2::Span::call_site();
        for (backend, path) in [
            (BackendKind::Sqlite, "\"a\"b\""),
            (BackendKind::Sqlite, "\"\"\""),
            (BackendKind::Sqlite, "app.[a]b]"),
            (BackendKind::Postgres, "\""),
            (BackendKind::Postgres, "\"\""),
            (BackendKind::Postgres, "\"a\" , \"b\""),
            (BackendKind::Mssql, "[a]]"),
            (BackendKind::Mssql, "[a] , [b]"),
            (BackendKind::Mssql, "[app].[]"),
            (BackendKind::Sqlite, "a\0b"),
            (BackendKind::Postgres, "\"a\0b\""),
            (BackendKind::Mssql, "[a\0b]"),
            // SQLite closes `[...]` at the first `]`.
            (BackendKind::Sqlite, "[a]]b]"),
        ] {
            let error = validate_declared_identifier_path(backend, path, span, "table")
                .expect_err(path)
                .to_string();
            assert!(
                error.contains("well-formed delimited identifier") || error.contains("NUL"),
                "{error}"
            );
        }
        for (backend, path) in [
            (BackendKind::Sqlite, "users"),
            (BackendKind::Sqlite, "\"a\"\"b\""),
            (BackendKind::Sqlite, "[a b]"),
            (BackendKind::Sqlite, "\"a"),
            (BackendKind::Postgres, "app.\"Mixed Case\""),
            (BackendKind::Postgres, "[a]"),
            (BackendKind::Mssql, "[app].[a]].b]"),
            (BackendKind::Mssql, "\"a\"\".b\""),
            (BackendKind::Mssql, "a]"),
            (BackendKind::Sqlite, "\"\""),
            (BackendKind::Sqlite, "app.[]"),
            // Not delimited forms on these backends.
            (BackendKind::Postgres, "[s.t"),
            (BackendKind::Mssql, "`a.b`"),
        ] {
            validate_declared_identifier_path(backend, path, span, "table").expect(path);
        }
    }

    #[test]
    fn dotted_columns_need_a_single_canonical_delimiter() {
        let span = proc_macro2::Span::call_site();
        for backend in [
            BackendKind::Sqlite,
            BackendKind::Postgres,
            BackendKind::Mssql,
        ] {
            for column in ["a.b", r#""a"."b""#, "[a].[b]", "a.", ".b", r#""a.b"#] {
                assert!(
                    validate_declared_column(backend, column, span).is_err(),
                    "{backend:?}: {column}"
                );
            }
            let literal = if backend == BackendKind::Mssql {
                "[a.b]]c]"
            } else {
                r#""a.b""c""#
            };
            validate_declared_column(backend, literal, span).unwrap();
        }
    }

    #[test]
    fn only_one_well_formed_delimited_identifier_passes_through() {
        assert_eq!(
            backend_render_identifier(BackendKind::Sqlite, "\"join\""),
            "\"join\""
        );
        assert_eq!(
            backend_render_identifier(BackendKind::Sqlite, "\"a\"b\""),
            "\"\"\"a\"\"b\"\"\""
        );
        assert_eq!(
            backend_render_identifier(BackendKind::Postgres, "\""),
            "\"\"\"\""
        );
        assert_eq!(
            backend_quote_identifier(BackendKind::Mssql, "[key]"),
            "[key]"
        );
        assert_eq!(
            backend_quote_identifier(BackendKind::Mssql, "[a]]"),
            "[[a]]]]]"
        );
        assert_eq!(
            backend_render_identifier(BackendKind::Mssql, "[a] , [b]"),
            "[[a]] , [b]]]"
        );
    }

    #[test]
    fn quoted_identifier_paths_match_the_runtime_cases() {
        for line in include_str!("../fixtures/identifier-paths.tsv").lines() {
            if line.starts_with('#') || line.is_empty() {
                continue;
            }
            let mut columns = line.split('\t');
            let backend = match columns.next().expect("backend") {
                "sqlite" => BackendKind::Sqlite,
                "postgres" => BackendKind::Postgres,
                "mssql" => BackendKind::Mssql,
                other => panic!("unknown backend {other}"),
            };
            let input = columns.next().expect("input");
            let expected = columns.next().expect("expected");
            assert_eq!(
                backend_render_identifier_path(backend, input),
                expected,
                "{line}"
            );
            if backend == BackendKind::Mssql {
                assert_eq!(
                    backend_quote_identifier_path(backend, input),
                    expected,
                    "{line}"
                );
            }
        }
    }

    #[test]
    fn reserved_table_name_check_respects_backend_delimiters_and_escapes() {
        // Real reserved names in each backend's delimiters are refused.
        assert!(backend_table_name_is_reserved(
            BackendKind::Postgres,
            "public.\"__GOM_SELF\""
        ));
        assert!(backend_table_name_is_reserved(
            BackendKind::Mssql,
            "[dbo].[__gom_self]"
        ));
        assert!(backend_table_name_is_reserved(
            BackendKind::Mssql,
            "[__gom_self ]"
        ));
        assert!(backend_table_name_is_reserved(
            BackendKind::Sqlite,
            "`__gom_row_0`"
        ));

        // Non-delimiters for Postgres and escaped quotes/brackets are literal
        // characters in the table name, not reserved aliases.
        assert!(!backend_table_name_is_reserved(
            BackendKind::Postgres,
            "[__gom_self]"
        ));
        assert!(!backend_table_name_is_reserved(
            BackendKind::Postgres,
            "\"\"\"__gom_self\"\"\""
        ));
        assert!(!backend_table_name_is_reserved(
            BackendKind::Mssql,
            "[__gom_self]]]"
        ));
    }

    #[test]
    fn static_sql_helpers_cover_sqlite_postgres_and_mssql() {
        // Placeholders
        assert_eq!(backend_placeholder(BackendKind::Sqlite, 1), "?");
        assert_eq!(backend_placeholder(BackendKind::Sqlite, 3), "?");
        assert_eq!(backend_placeholder(BackendKind::Postgres, 1), "$1");
        assert_eq!(backend_placeholder(BackendKind::Postgres, 3), "$3");
        assert_eq!(backend_placeholder(BackendKind::Mssql, 1), "@P1");
        assert_eq!(backend_placeholder(BackendKind::Mssql, 3), "@P3");

        // Delimited identifier paths & table paths (including schema-qualified and mixed-case)
        assert_eq!(
            backend_delimit_identifier_path(BackendKind::Sqlite, "app.order"),
            "\"app\".\"order\""
        );
        assert_eq!(
            backend_delimit_identifier_path(BackendKind::Postgres, "app.order"),
            "\"app\".\"order\""
        );
        assert_eq!(
            backend_delimit_identifier_path(BackendKind::Mssql, "dbo.order"),
            "[dbo].[order]"
        );
        assert_eq!(
            backend_render_table_identifier_path(BackendKind::Postgres, "App.\"MixedCase\""),
            "\"app\".\"MixedCase\""
        );
        assert_eq!(
            backend_render_table_identifier_path(BackendKind::Sqlite, "App.Items"),
            "\"App\".\"Items\""
        );
        assert_eq!(
            backend_render_table_identifier_path(BackendKind::Mssql, "dbo.Items"),
            "[dbo].[Items]"
        );

        // Select projections including spatial & MSSQL money casts
        assert_eq!(
            backend_select_column_sql(BackendKind::Postgres, "geom", true, false),
            "ST_AsGeoJSON(geom, 9, 8)::text AS geom"
        );
        assert_eq!(
            backend_select_column_sql(BackendKind::Sqlite, "geom", true, false),
            "geom"
        );
        assert_eq!(
            backend_select_column_sql(BackendKind::Mssql, "amount", false, true),
            "CAST([amount] AS DECIMAL(19,4)) AS [amount]"
        );

        // Key WHERE clauses (single & composite)
        assert_eq!(
            backend_render_key_where_clause(BackendKind::Sqlite, &["tenant_id", "code"]),
            "\"tenant_id\" = ? AND \"code\" = ?"
        );
        assert_eq!(
            backend_render_key_where_clause(BackendKind::Postgres, &["tenant_id", "code"]),
            "\"tenant_id\" = $1 AND \"code\" = $2"
        );
        assert_eq!(
            backend_render_key_where_clause(BackendKind::Mssql, &["tenant_id", "code"]),
            "[tenant_id] = @P1 AND [code] = @P2"
        );

        // Static INSERT IF ABSENT across all 3 dialects
        let cols = vec![
            "tenant_id".to_string(),
            "code".to_string(),
            "label".to_string(),
        ];
        let conflicts = vec!["tenant_id".to_string(), "code".to_string()];
        assert_eq!(
            backend_render_insert_if_absent_sql(
                BackendKind::Sqlite,
                "app.items",
                &cols,
                &["?".to_string(), "?".to_string(), "?".to_string()],
                &conflicts,
            ),
            "INSERT INTO \"app\".\"items\" (\"tenant_id\", \"code\", \"label\") VALUES (?, ?, ?) ON CONFLICT (\"tenant_id\", \"code\") DO NOTHING"
        );
        assert_eq!(
            backend_render_insert_if_absent_sql(
                BackendKind::Postgres,
                "app.items",
                &cols,
                &["$1".to_string(), "$2".to_string(), "$3".to_string()],
                &conflicts,
            ),
            "INSERT INTO \"app\".\"items\" (\"tenant_id\", \"code\", \"label\") VALUES ($1, $2, $3) ON CONFLICT (\"tenant_id\", \"code\") DO NOTHING"
        );
        assert_eq!(
            backend_render_insert_if_absent_sql(
                BackendKind::Mssql,
                "dbo.items",
                &cols,
                &["@P1".to_string(), "@P2".to_string(), "@P3".to_string()],
                &conflicts,
            ),
            "INSERT INTO [dbo].[items] ([tenant_id], [code], [label]) SELECT source.[tenant_id], source.[code], source.[label] FROM (VALUES (@P1, @P2, @P3)) AS source ([tenant_id], [code], [label]) WHERE NOT EXISTS (SELECT 1 FROM [dbo].[items] AS target WITH (UPDLOCK, HOLDLOCK) WHERE target.[tenant_id] = source.[tenant_id] AND target.[code] = source.[code])"
        );

        // Static UPSERT across all 3 dialects (with updated_at + managed version)
        let update_cols = vec!["label".to_string()];
        let pg_upsert = backend_render_upsert_sql(
            BackendKind::Postgres,
            "app.items",
            &cols,
            &["$1".to_string(), "$2".to_string(), "$3".to_string()],
            &conflicts,
            &[],
            &update_cols,
            Some("EXTRACT(EPOCH FROM NOW())::bigint"),
            Some("version"),
        );
        assert_eq!(
            pg_upsert,
            format!(
                "INSERT INTO \"app\".\"items\" (\"tenant_id\", \"code\", \"label\") VALUES ($1, $2, $3) ON CONFLICT (\"tenant_id\", \"code\") DO UPDATE SET \"label\" = EXCLUDED.\"label\", \"updated_at\" = EXTRACT(EPOCH FROM NOW())::bigint, \"version\" = \"app\".\"items\".\"version\" + 1 WHERE \"app\".\"items\".\"version\" < {}",
                i64::MAX
            )
        );
        let mssql_upsert = backend_render_upsert_sql(
            BackendKind::Mssql,
            "dbo.items",
            &cols,
            &["@P1".to_string(), "@P2".to_string(), "@P3".to_string()],
            &conflicts,
            &[],
            &update_cols,
            Some("DATEDIFF_BIG(second, '1970-01-01', SYSUTCDATETIME())"),
            Some("version"),
        );
        assert!(mssql_upsert.starts_with(
            "SELECT @P1 AS [tenant_id], @P2 AS [code], @P3 AS [label], @@TRANCOUNT AS [__graphql_orm_upsert_outer] INTO #graphql_orm_upsert_source;"
        ));
        assert!(mssql_upsert.contains(
            "SET target.[label] = source.[label], target.[updated_at] = DATEDIFF_BIG(second, '1970-01-01', SYSUTCDATETIME()), target.[version] = target.[version] + 1 FROM [dbo].[items] AS target"
        ));
        assert!(mssql_upsert.contains(&format!(
            "WHERE target.[tenant_id] = source.[tenant_id] AND target.[code] = source.[code] AND target.[version] < {};",
            i64::MAX
        )));
    }
}
