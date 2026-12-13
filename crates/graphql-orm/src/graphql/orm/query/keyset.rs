use super::super::core::SqlValue;
use super::super::dialect::{DatabaseBackend, SqlDialect};
use super::expressions::SortExpression;

/// Sort direction of one keyset order column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeysetDirection {
    /// Ascending (`ASC`).
    Asc,
    /// Descending (`DESC`).
    Desc,
}

/// Where NULL values of a keyset order column sort relative to non-NULL values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeysetNulls {
    /// NULL values come before every non-NULL value in the requested order.
    First,
    /// NULL values come after every non-NULL value in the requested order.
    Last,
}

/// One column of a stable keyset order: the column, its direction, and where NULLs go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeysetOrderColumn {
    /// SQL column reference placed into the rendered `ORDER BY` and cursor predicate
    /// verbatim. It is not quoted or escaped here, so it must be a trusted,
    /// already-quoted identifier (generated code supplies it).
    pub column: &'static str,
    /// Direction applied to non-NULL values.
    pub direction: KeysetDirection,
    /// Placement of NULL values; the constructors default to [`KeysetNulls::Last`].
    pub nulls: KeysetNulls,
    temporal_text: bool,
    pub(in crate::graphql::orm) not_null: bool,
}

impl KeysetOrderColumn {
    /// Ascending column with NULL values last.
    pub const fn asc(column: &'static str) -> Self {
        Self {
            column,
            direction: KeysetDirection::Asc,
            nulls: KeysetNulls::Last,
            temporal_text: false,
            not_null: false,
        }
    }

    /// Descending column with NULL values last.
    pub const fn desc(column: &'static str) -> Self {
        Self {
            column,
            direction: KeysetDirection::Desc,
            nulls: KeysetNulls::Last,
            temporal_text: false,
            not_null: false,
        }
    }

    /// Place NULL values first instead of last.
    pub const fn nulls_first(mut self) -> Self {
        self.nulls = KeysetNulls::First;
        self
    }

    /// Mark a String-valued temporal column for SQL Server keyset validation.
    pub const fn temporal_text(mut self) -> Self {
        self.temporal_text = true;
        self
    }

    /// Declare that the database column is `NOT NULL`, so no null rank or null
    /// check is rendered and an index on the order columns can supply the order.
    ///
    /// Generated orders set this from the column metadata. The constructors leave
    /// it unset, which renders explicit null handling. Set it only for a column
    /// whose `NOT NULL` constraint the database enforces. If the column holds
    /// `NULL` anyway, its rows take the backend's native null position. The reads
    /// this crate executes then fail or return the row. A statement built by hand
    /// from [`Self::order_sql`] and [`render_keyset_after`] has no such check on
    /// PostgreSQL and SQLite when this is its first column, and can omit the row.
    pub const fn not_null(mut self) -> Self {
        self.not_null = true;
        self
    }

    #[cfg(feature = "_mssql")]
    pub(crate) const fn is_temporal_text(self) -> bool {
        self.temporal_text
    }

    /// Reverses direction and null placement for a backward database read.
    pub const fn reversed(mut self) -> Self {
        self.direction = match self.direction {
            KeysetDirection::Asc => KeysetDirection::Desc,
            KeysetDirection::Desc => KeysetDirection::Asc,
        };
        self.nulls = match self.nulls {
            KeysetNulls::First => KeysetNulls::Last,
            KeysetNulls::Last => KeysetNulls::First,
        };
        self
    }

    /// Render the `ORDER BY` fragment for this column.
    /// Renders `CASE WHEN <column> IS NULL THEN <n> ELSE <m> END ASC, <column> <ASC|DESC>`
    /// so NULL placement is explicit and identical on every backend, or only
    /// `<column> <ASC|DESC>` for a column declared [`Self::not_null`]. The column is
    /// spliced in unquoted.
    pub fn order_sql(self) -> String {
        ResolvedKeysetTerm::physical(self)
            .to_sort_expression()
            .clause
    }
}

pub(crate) fn keyset_sql_value(
    value: &crate::graphql::pagination::KeysetValue,
) -> Option<SqlValue> {
    use crate::graphql::pagination::KeysetValue;
    match value {
        KeysetValue::Null => None,
        KeysetValue::String(value) => Some(SqlValue::String(value.clone())),
        KeysetValue::Int(value) => Some(SqlValue::Int(*value)),
        KeysetValue::Float(value) => value.is_finite().then_some(SqlValue::Float(*value)),
        KeysetValue::Bool(value) => Some(SqlValue::Bool(*value)),
        KeysetValue::Uuid(value) => uuid::Uuid::parse_str(value).ok().map(SqlValue::Uuid),
        KeysetValue::Bytes(value) => Some(SqlValue::Bytes(value.clone())),
    }
}

/// Convert decoded keyset cursor values into exact backend bind parameters for
/// `T` and `order`.
pub(in crate::graphql::orm) fn bind_entity_keyset_cursor<T, B>(
    order: &[KeysetOrderColumn],
    values: &[crate::graphql::pagination::KeysetValue],
) -> Result<Vec<Option<SqlValue>>, crate::graphql::errors::OrmPublicError>
where
    B: super::super::OrmBackend,
    T: super::traits::Entity,
{
    use super::super::core::BackupValueKind;
    use super::super::runtime_decimal::{canonical_runtime_decimal, parse_runtime_decimal};
    use crate::graphql::errors::{OrmErrorCode, OrmPublicError};
    use crate::graphql::pagination::KeysetValue;

    let invalid_cursor = || OrmPublicError::new(OrmErrorCode::CursorInvalid);
    if order.len() != values.len() {
        return Err(invalid_cursor());
    }
    let dialect = B::DIALECT;
    order
        .iter()
        .zip(values)
        .map(|(column, value)| {
            let col_meta = T::columns().iter().find(|field| {
                dialect.quote_identifier_path(field.name)
                    == dialect.quote_identifier_path(column.column)
            });
            if let Some(field) = col_meta
                && let Some(definition) = field.decimal.filter(|def| !def.is_mssql_money())
            {
                return match value {
                    KeysetValue::Null if field.nullable => Ok(None),
                    KeysetValue::String(text) => parse_runtime_decimal(definition, text)
                        .ok()
                        .filter(|value| canonical_runtime_decimal(*value) == *text)
                        .map(|value| Some(SqlValue::Decimal(value)))
                        .ok_or_else(invalid_cursor),
                    _ => Err(invalid_cursor()),
                };
            }
            if matches!(value, KeysetValue::Null) {
                return Ok(None);
            }
            let mut bound = keyset_sql_value(value).ok_or_else(invalid_cursor)?;
            if dialect == DatabaseBackend::Postgres
                && let SqlValue::String(text) = bound
            {
                let is_native_non_text =
                    col_meta.is_some_and(|field| field.logical_type != BackupValueKind::String);
                bound = if is_native_non_text {
                    SqlValue::String(text)
                } else {
                    SqlValue::PgKeysetString(text)
                };
            } else if dialect == DatabaseBackend::Mssql {
                bound = bound.with_mssql_type(
                    super::traits::mssql_parameter_type::<T>(column.column).unwrap_or(""),
                );
            }
            Ok(Some(bound))
        })
        .collect()
}

/// Declared non-Unicode SQL Server character type (`VARCHAR(n|MAX)` or `CHAR(n)`)
/// for a keyset column, if the entity declared `#[graphql_orm(mssql_type = "...")]`.
pub(in crate::graphql::orm) fn mssql_non_unicode_keyset_cast<T: super::traits::DatabaseEntity>(
    column: &str,
) -> Option<&'static str> {
    let sql_type = super::traits::mssql_parameter_type::<T>(column)?;
    (sql_type.starts_with("VARCHAR(") || sql_type.starts_with("CHAR(")).then_some(sql_type)
}

fn mssql_non_unicode_length_and_check_type(sql_type: &str) -> (Option<usize>, String) {
    if let Some(len_str) = sql_type
        .strip_prefix("CHAR(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let max_len = len_str.parse::<usize>().ok();
        return (max_len, format!("VARCHAR({len_str})"));
    }
    if let Some(len_str) = sql_type
        .strip_prefix("VARCHAR(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let max_len = len_str.parse::<usize>().ok();
        return (max_len, sql_type.to_string());
    }
    (None, "VARCHAR(MAX)".to_string())
}

pub(in crate::graphql::orm) struct MssqlRoundtripCheck {
    pub(in crate::graphql::orm) sql: String,
    pub(in crate::graphql::orm) binds: Vec<SqlValue>,
    pub(in crate::graphql::orm) columns: Vec<String>,
}

/// Build the single SQL Server round-trip check statement (if any non-ASCII
/// cursor values need server code-page verification) for declared `VARCHAR`/`CHAR`
/// keyset columns. Pure ASCII values within declared width require no query;
/// pure ASCII values exceeding declared width fail immediately.
pub(in crate::graphql::orm) fn build_mssql_non_unicode_roundtrip_check(
    dialect: DatabaseBackend,
    terms: &[ResolvedKeysetTerm],
    value_sets: &[&[crate::graphql::pagination::KeysetValue]],
) -> crate::Result<Option<MssqlRoundtripCheck>> {
    use crate::graphql::pagination::KeysetValue;

    if dialect != DatabaseBackend::Mssql {
        return Ok(None);
    }
    let mut projections = Vec::new();
    let mut binds = Vec::new();
    let mut checked_columns = Vec::new();
    for values in value_sets {
        for (term, value) in terms.iter().zip(*values) {
            let Some(sql_type) = term.mssql_keyset_cast else {
                continue;
            };
            let KeysetValue::String(text) = value else {
                continue;
            };
            let (max_len, check_type) = mssql_non_unicode_length_and_check_type(sql_type);
            if text.is_ascii() {
                if let Some(limit) = max_len
                    && text.len() > limit
                {
                    return Err(sqlx::Error::ColumnDecode {
                        index: super::super::unquote_keyset_column(dialect, &term.expr)
                            .into_owned(),
                        source: "keyset cursor value exceeds declared SQL Server column width"
                            .into(),
                    });
                }
                continue;
            }
            let p1 = dialect.placeholder(binds.len() + 1);
            binds.push(SqlValue::String(text.clone()));
            let p2 = dialect.placeholder(binds.len() + 1);
            binds.push(SqlValue::String(text.clone()));
            let idx = checked_columns.len();
            projections.push(format!(
                "CASE WHEN CAST(CAST({p1} AS {check_type}) AS NVARCHAR(MAX)) + N'.' COLLATE Latin1_General_100_BIN2 = CONVERT(NVARCHAR(MAX), {p2}) + N'.' COLLATE Latin1_General_100_BIN2 THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS [c{idx}]"
            ));
            checked_columns
                .push(super::super::unquote_keyset_column(dialect, &term.expr).into_owned());
        }
    }
    if projections.is_empty() {
        return Ok(None);
    }
    Ok(Some(MssqlRoundtripCheck {
        sql: format!("SELECT {}", projections.join(", ")),
        binds,
        columns: checked_columns,
    }))
}

pub(in crate::graphql::orm) async fn verify_mssql_non_unicode_roundtrip_on_pool<B, P>(
    provider: &P,
    auth: Option<&super::super::core::DbAuthContext>,
    terms: &[ResolvedKeysetTerm],
    value_sets: &[&[crate::graphql::pagination::KeysetValue]],
) -> crate::Result<()>
where
    B: super::super::OrmBackend,
    P: super::super::PoolProvider<B> + ?Sized,
{
    let Some(check) = build_mssql_non_unicode_roundtrip_check(B::DIALECT, terms, value_sets)?
    else {
        return Ok(());
    };
    let rows = B::fetch_rows_with_auth(provider.pool(), &check.sql, &check.binds, auth).await?;
    verify_mssql_roundtrip_rows::<B>(&rows, &check.columns)
}

pub(in crate::graphql::orm) fn verify_mssql_roundtrip_rows<B: super::super::OrmBackend>(
    rows: &[B::Row],
    columns: &[String],
) -> crate::Result<()> {
    let Some(row) = rows.first() else {
        return Err(sqlx::Error::Protocol(
            "SQL Server non-Unicode keyset round-trip check returned no row".into(),
        ));
    };
    for (idx, col) in columns.iter().enumerate() {
        let ok = B::try_get_i64(row, &format!("c{idx}"))?;
        if ok != 1 {
            return Err(sqlx::Error::ColumnDecode {
                index: col.clone(),
                source: "keyset cursor value cannot round-trip through declared SQL Server column code page or width".into(),
            });
        }
    }
    Ok(())
}

/// Whether `selected` in `T::column_names()` is a bare column reference (optionally
/// table-qualified) rather than a projected expression or `AS` alias.
fn is_bare_column_reference(dialect: DatabaseBackend, selected: &str) -> bool {
    let bytes = selected.trim().as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let mut i = 0;
    let mut expect_segment = true;
    while i < bytes.len() {
        if !expect_segment {
            if bytes[i] == b'.' {
                i += 1;
                expect_segment = true;
                continue;
            }
            return false;
        }
        if dialect == DatabaseBackend::Mssql && bytes[i] == b'[' {
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b']' {
                    if i + 1 < bytes.len() && bytes[i + 1] == b']' {
                        i += 2;
                    } else {
                        i += 1;
                        closed = true;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            if !closed {
                return false;
            }
            expect_segment = false;
        } else if dialect != DatabaseBackend::Mssql && bytes[i] == b'"' {
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'"' {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                        i += 2;
                    } else {
                        i += 1;
                        closed = true;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            if !closed {
                return false;
            }
            expect_segment = false;
        } else {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric()
                    || matches!(bytes[i], b'_' | b'$' | b'@' | b'#'))
            {
                i += 1;
            }
            if i == start {
                return false;
            }
            expect_segment = false;
        }
    }
    !expect_segment
}

fn is_directly_selected_column<T: super::traits::DatabaseEntity>(
    dialect: DatabaseBackend,
    column: &str,
) -> bool {
    let target = super::super::unquote_keyset_column(dialect, column);
    T::column_names().iter().any(|selected| {
        if !is_bare_column_reference(dialect, selected) {
            return false;
        }
        let selected_name = super::super::unquote_keyset_column(dialect, selected);
        if dialect == DatabaseBackend::Mssql {
            selected_name.eq_ignore_ascii_case(target.as_ref())
        } else {
            selected_name == target
        }
    })
}

/// Validate that every physical, directly selected keyset order column in `row`
/// compares equal to the value that will be bound back from `cursor_values`.
pub(in crate::graphql::orm) fn validate_entity_keyset_row<T, B>(
    row: &B::Row,
    order: &[KeysetOrderColumn],
    terms: &[ResolvedKeysetTerm],
    cursor_values: &[crate::graphql::pagination::KeysetValue],
) -> crate::Result<()>
where
    B: super::super::OrmBackend,
    T: super::traits::Entity,
{
    let binds = bind_entity_keyset_cursor::<T, B>(order, cursor_values).map_err(|_| {
        sqlx::Error::Decode(
            "decoded keyset row value cannot be encoded into a valid keyset cursor".into(),
        )
    })?;
    for ((column, term), bound) in order.iter().zip(terms).zip(&binds) {
        if term.is_derived || !is_directly_selected_column::<T>(B::DIALECT, column.column) {
            continue;
        }
        B::validate_keyset_row_value(row, column.column, bound.as_ref())?;
    }
    Ok(())
}

/// Render the lexicographic `after` predicate with explicit nullable ordering,
/// matching [`KeysetOrderColumn::order_sql`] for each column.
pub fn render_keyset_after(
    backend: DatabaseBackend,
    columns: &[KeysetOrderColumn],
    cursor: &[crate::graphql::pagination::KeysetValue],
    start_index: usize,
) -> Result<(String, Vec<SqlValue>), crate::graphql::errors::OrmPublicError> {
    render_keyset_bound(
        backend,
        columns,
        &keyset_scalar_binds(cursor)?,
        start_index,
        false,
    )
}

/// Render the lexicographic `before` predicate with explicit nullable ordering,
/// matching [`KeysetOrderColumn::order_sql`] for each column.
pub fn render_keyset_before(
    backend: DatabaseBackend,
    columns: &[KeysetOrderColumn],
    cursor: &[crate::graphql::pagination::KeysetValue],
    start_index: usize,
) -> Result<(String, Vec<SqlValue>), crate::graphql::errors::OrmPublicError> {
    render_keyset_bound(
        backend,
        columns,
        &keyset_scalar_binds(cursor)?,
        start_index,
        true,
    )
}

fn keyset_scalar_binds(
    cursor: &[crate::graphql::pagination::KeysetValue],
) -> Result<Vec<Option<SqlValue>>, crate::graphql::errors::OrmPublicError> {
    use crate::graphql::errors::{OrmErrorCode, OrmPublicError};
    use crate::graphql::pagination::KeysetValue;
    cursor
        .iter()
        .map(|value| match value {
            KeysetValue::Null => Ok(None),
            value => keyset_sql_value(value)
                .map(Some)
                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::CursorInvalid)),
        })
        .collect()
}

/// Whether a keyset term can be `NULL`, and who says so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::graphql::orm) enum KeysetTermNulls {
    /// `NULL` is an ordinary value, placed by an explicit null rank.
    Nullable,
    /// The metadata declares the column `NOT NULL`. The live column can differ,
    /// so a read must not pass over a `NULL` without reporting it.
    DeclaredNotNull,
    /// A derived expression that yields no `NULL`.
    NeverNull,
}

impl KeysetTermNulls {
    pub(in crate::graphql::orm) const fn derived(nullable: bool) -> Self {
        if nullable {
            Self::Nullable
        } else {
            Self::NeverNull
        }
    }
}

/// Whether `ORDER BY column <direction>` places `NULL` after every value.
pub(in crate::graphql::orm) fn native_nulls_last(
    backend: DatabaseBackend,
    ascending: bool,
) -> bool {
    ascending == (backend == DatabaseBackend::Postgres)
}

/// Whether the bound on the first order column can accept `NULL` at no cost.
///
/// SQL Server removes `IS NULL` on an enforced `NOT NULL` column and still
/// seeks. PostgreSQL and SQLite keep it inside an `OR` and then read every
/// earlier row, so they look for such a row once a traversal ends instead.
fn leading_bound_accepts_null(backend: DatabaseBackend) -> bool {
    backend == DatabaseBackend::Mssql
}

/// The predicate for rows that a bounded read running to the end of `terms` has
/// not reached: their first column is declared `NOT NULL`, holds `NULL`, and
/// natively sorts last. `None` when the read reaches or reports such rows itself.
pub(in crate::graphql::orm) fn unreached_null_predicate(
    backend: DatabaseBackend,
    terms: &[ResolvedKeysetTerm],
    before: bool,
) -> Option<String> {
    let first = terms.first()?;
    let ascending = matches!(first.direction, KeysetDirection::Asc) != before;
    (first.nulls_kind == KeysetTermNulls::DeclaredNotNull
        && native_nulls_last(backend, ascending)
        && !leading_bound_accepts_null(backend))
    .then(|| format!("{} IS NULL", first.expr))
}

/// The error the PostgreSQL and SQL Server decoders report for such a row.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(in crate::graphql::orm) fn null_in_not_null_column() -> sqlx::Error {
    sqlx::Error::Decode(Box::new(sqlx::error::UnexpectedNullError))
}

pub(in crate::graphql::orm) struct ResolvedKeysetTerm {
    pub(in crate::graphql::orm) expr: String,
    pub(in crate::graphql::orm) binds: Vec<SqlValue>,
    pub(in crate::graphql::orm) nulls_kind: KeysetTermNulls,
    pub(in crate::graphql::orm) direction: KeysetDirection,
    pub(in crate::graphql::orm) nulls: KeysetNulls,
    pub(in crate::graphql::orm) is_derived: bool,
    pub(in crate::graphql::orm) mssql_keyset_cast: Option<&'static str>,
}

impl ResolvedKeysetTerm {
    pub(in crate::graphql::orm) fn physical(column: KeysetOrderColumn) -> Self {
        Self {
            expr: column.column.to_string(),
            binds: Vec::new(),
            nulls_kind: if column.not_null {
                KeysetTermNulls::DeclaredNotNull
            } else {
                KeysetTermNulls::Nullable
            },
            direction: column.direction,
            nulls: column.nulls,
            is_derived: false,
            mssql_keyset_cast: None,
        }
    }

    pub(in crate::graphql::orm) fn physical_for<T: super::traits::DatabaseEntity>(
        column: KeysetOrderColumn,
    ) -> Self {
        let mut term = Self::physical(column);
        term.mssql_keyset_cast = mssql_non_unicode_keyset_cast::<T>(column.column);
        term
    }

    pub(in crate::graphql::orm) fn reversed(&self) -> Self {
        Self {
            expr: self.expr.clone(),
            binds: self.binds.clone(),
            nulls_kind: self.nulls_kind,
            direction: match self.direction {
                KeysetDirection::Asc => KeysetDirection::Desc,
                KeysetDirection::Desc => KeysetDirection::Asc,
            },
            nulls: match self.nulls {
                KeysetNulls::First => KeysetNulls::Last,
                KeysetNulls::Last => KeysetNulls::First,
            },
            is_derived: self.is_derived,
            mssql_keyset_cast: self.mssql_keyset_cast,
        }
    }

    pub(in crate::graphql::orm) fn to_sort_expression(&self) -> SortExpression {
        let direction = match self.direction {
            KeysetDirection::Asc => "ASC",
            KeysetDirection::Desc => "DESC",
        };
        if self.nulls_kind != KeysetTermNulls::Nullable {
            return SortExpression {
                clause: format!("{} {}", self.expr, direction),
                values: self.binds.clone(),
            };
        }
        let null_rank = match self.nulls {
            KeysetNulls::First => 0,
            KeysetNulls::Last => 1,
        };
        let nonnull_rank = 1 - null_rank;
        let mut values = Vec::with_capacity(self.binds.len() * 2);
        values.extend(self.binds.iter().cloned());
        values.extend(self.binds.iter().cloned());
        SortExpression {
            clause: format!(
                "CASE WHEN {} IS NULL THEN {} ELSE {} END ASC, {} {}",
                self.expr, null_rank, nonnull_rank, self.expr, direction
            ),
            values,
        }
    }
}

fn render_keyset_bound(
    backend: DatabaseBackend,
    columns: &[KeysetOrderColumn],
    cursor: &[Option<SqlValue>],
    start_index: usize,
    before: bool,
) -> Result<(String, Vec<SqlValue>), crate::graphql::errors::OrmPublicError> {
    let terms = columns
        .iter()
        .copied()
        .map(ResolvedKeysetTerm::physical)
        .collect::<Vec<_>>();
    render_keyset_bound_terms(backend, &terms, cursor, start_index, before, false)
}

/// Render the rows after (or `before`) a cursor position, with the position
/// itself when `inclusive`.
///
/// When the first column is declared `NOT NULL`, the predicate starts with a
/// bound on that column alone. The lexicographic part implies it, so it selects
/// the same rows, and it is the part an index can seek to.
pub(in crate::graphql::orm) fn render_keyset_bound_terms(
    backend: DatabaseBackend,
    terms: &[ResolvedKeysetTerm],
    cursor: &[Option<SqlValue>],
    start_index: usize,
    before: bool,
    inclusive: bool,
) -> Result<(String, Vec<SqlValue>), crate::graphql::errors::OrmPublicError> {
    use crate::graphql::errors::{OrmErrorCode, OrmPublicError};
    if terms.len() != cursor.len() || terms.is_empty() {
        return Err(OrmPublicError::new(OrmErrorCode::CursorInvalid));
    }
    let emit_expr = |term: &ResolvedKeysetTerm, values: &mut Vec<SqlValue>| -> String {
        if term.binds.is_empty() {
            term.expr.clone()
        } else {
            let rendered = backend.normalize_sql(&term.expr, start_index + values.len());
            values.extend(term.binds.iter().cloned());
            rendered
        }
    };
    let format_bound = |term: &ResolvedKeysetTerm, placeholder: String| -> String {
        match (backend, term.mssql_keyset_cast) {
            (DatabaseBackend::Mssql, Some(sql_type)) => {
                format!("CAST({placeholder} AS {sql_type})")
            }
            _ => placeholder,
        }
    };
    let mut branches = Vec::new();
    let mut values = Vec::new();
    // Whether the rendered order puts a drifted NULL of this term last, where
    // the comparison has to name it.
    let nulls_follow = |term: &ResolvedKeysetTerm| {
        let ascending = matches!(term.direction, KeysetDirection::Asc) != before;
        term.nulls_kind == KeysetTermNulls::DeclaredNotNull && native_nulls_last(backend, ascending)
    };
    let leading = match (&terms[0], &cursor[0]) {
        // A single strict comparison already is that bound.
        (first, Some(value))
            if first.nulls_kind == KeysetTermNulls::DeclaredNotNull
                && (terms.len() > 1 || inclusive) =>
        {
            let operator = if matches!(first.direction, KeysetDirection::Asc) != before {
                ">="
            } else {
                "<="
            };
            let placeholder = format_bound(first, backend.placeholder(start_index));
            values.push(value.clone());
            let bound = format!("{} {operator} {placeholder}", first.expr);
            Some(
                if nulls_follow(first) && leading_bound_accepts_null(backend) {
                    format!("({} IS NULL OR {bound})", first.expr)
                } else {
                    bound
                },
            )
        }
        _ => None,
    };
    for index in 0..terms.len() {
        let mut branch_terms = Vec::new();
        for prior in 0..index {
            let term = &terms[prior];
            match &cursor[prior] {
                None => {
                    let expr = emit_expr(term, &mut values);
                    branch_terms.push(format!("{expr} IS NULL"));
                }
                Some(value) => {
                    let expr = emit_expr(term, &mut values);
                    let placeholder =
                        format_bound(term, backend.placeholder(start_index + values.len()));
                    values.push(value.clone());
                    branch_terms.push(format!("{expr} = {placeholder}"));
                }
            }
        }
        // Before the position in the requested order is after it in the
        // reversed order, including the placement of null values.
        let term = if before {
            terms[index].reversed()
        } else {
            ResolvedKeysetTerm {
                expr: terms[index].expr.clone(),
                binds: terms[index].binds.clone(),
                nulls_kind: terms[index].nulls_kind,
                direction: terms[index].direction,
                nulls: terms[index].nulls,
                is_derived: terms[index].is_derived,
                mssql_keyset_cast: terms[index].mssql_keyset_cast,
            }
        };
        let comparison = match &cursor[index] {
            None => match term.nulls {
                KeysetNulls::First => {
                    let expr = emit_expr(&term, &mut values);
                    format!("{expr} IS NOT NULL")
                }
                KeysetNulls::Last => "1 = 0".to_string(),
            },
            Some(value) => {
                let operator = match term.direction {
                    KeysetDirection::Asc => ">",
                    KeysetDirection::Desc => "<",
                };
                if term.nulls_kind != KeysetTermNulls::Nullable {
                    let expr = emit_expr(&term, &mut values);
                    let placeholder =
                        format_bound(&term, backend.placeholder(start_index + values.len()));
                    values.push(value.clone());
                    let scalar = format!("{expr} {operator} {placeholder}");
                    if nulls_follow(&terms[index])
                        && (index > 0 || leading_bound_accepts_null(backend))
                    {
                        format!("({expr} IS NULL OR {scalar})")
                    } else {
                        scalar
                    }
                } else {
                    let null_expr = emit_expr(&term, &mut values);
                    let cmp_expr = emit_expr(&term, &mut values);
                    let placeholder =
                        format_bound(&term, backend.placeholder(start_index + values.len()));
                    values.push(value.clone());
                    let scalar = format!("{cmp_expr} {operator} {placeholder}");
                    match term.nulls {
                        KeysetNulls::First => format!("({null_expr} IS NOT NULL AND {scalar})"),
                        KeysetNulls::Last => format!("({null_expr} IS NULL OR {scalar})"),
                    }
                }
            }
        };
        branch_terms.push(comparison);
        branches.push(format!("({})", branch_terms.join(" AND ")));
    }

    if inclusive {
        let mut equal = Vec::with_capacity(terms.len());
        for (term, value) in terms.iter().zip(cursor) {
            let expr = emit_expr(term, &mut values);
            equal.push(match value {
                Some(value) => {
                    let placeholder =
                        format_bound(term, backend.placeholder(start_index + values.len()));
                    values.push(value.clone());
                    format!("{expr} = {placeholder}")
                }
                None => format!("{expr} IS NULL"),
            });
        }
        branches.push(format!("({})", equal.join(" AND ")));
    }
    let position = format!("({})", branches.join(" OR "));
    Ok((
        match leading {
            Some(bound) => format!("({bound} AND {position})"),
            None => position,
        },
        values,
    ))
}
