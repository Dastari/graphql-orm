use super::super::OrmBackend;
use super::super::core::{BackupValueKind, ColumnDef, SqlValue};
use super::super::dialect::{DatabaseBackend, SqlDialect};
use super::expressions::SortExpression;
use crate::graphql::errors::{OrmErrorCode, OrmPublicError};
use crate::graphql::pagination::KeysetValue;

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

fn keyset_sql_value(backend: DatabaseBackend, value: &KeysetValue) -> Option<SqlValue> {
    match value {
        KeysetValue::Null => None,
        KeysetValue::String(value) => Some(SqlValue::String(value.clone())),
        KeysetValue::Int(value) => Some(SqlValue::Int(*value)),
        // PostgreSQL orders NaN and the infinities, SQLite stores only the infinities,
        // and SQL Server has neither.
        KeysetValue::Float(value) => (value.is_finite()
            || backend == DatabaseBackend::Postgres
            || (backend == DatabaseBackend::Sqlite && !value.is_nan()))
        .then_some(SqlValue::Float(*value)),
        KeysetValue::Bool(value) => Some(SqlValue::Bool(*value)),
        KeysetValue::Uuid(value) => uuid::Uuid::parse_str(value).ok().map(SqlValue::Uuid),
        KeysetValue::Bytes(value) => Some(SqlValue::Bytes(value.clone())),
    }
}

/// The cursor value of a column that no page can continue from. Every version
/// refuses it with `CURSOR_INVALID`, because it is not a UUID.
pub(in crate::graphql::orm) const UNUSABLE_KEYSET_VALUE: KeysetValue =
    KeysetValue::Uuid(String::new());

/// Convert decoded keyset cursor values into exact backend bind parameters for
/// `T` and `order`.
pub(in crate::graphql::orm) fn bind_entity_keyset_cursor<T, B>(
    order: &[KeysetOrderColumn],
    values: &[KeysetValue],
) -> Result<Vec<Option<SqlValue>>, OrmPublicError>
where
    B: OrmBackend,
    T: super::traits::Entity,
{
    use super::super::runtime_decimal::{canonical_runtime_decimal, parse_runtime_decimal};

    let invalid_cursor = || OrmPublicError::new(OrmErrorCode::CursorInvalid);
    if order.len() != values.len() {
        return Err(invalid_cursor());
    }
    let dialect = B::DIALECT;
    order
        .iter()
        .zip(values)
        .map(|(column, value)| {
            if *value == UNUSABLE_KEYSET_VALUE {
                return Err(OrmPublicError::with_message(
                    OrmErrorCode::CursorInvalid,
                    "no page can continue from this row: the cursor cannot hold its stored order value",
                ));
            }
            let field = column_def::<T>(dialect, column.column);
            if let Some(field) = field
                && let Some(definition) = field.decimal.filter(|def| !def.is_mssql_money())
            {
                // Decimal cursor values are canonical text. The column's
                // definition supplies the scale and selects the exact bind.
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
            let bound = keyset_sql_value(dialect, value).ok_or_else(invalid_cursor)?;
            Ok(Some(match bound {
                SqlValue::String(text)
                    if dialect == DatabaseBackend::Postgres && !is_native_non_text(field) =>
                {
                    SqlValue::PgKeysetString(text)
                }
                bound if dialect == DatabaseBackend::Mssql => bound.with_mssql_type(
                    super::traits::mssql_parameter_type::<T>(column.column).unwrap_or(""),
                ),
                bound => bound,
            }))
        })
        .collect()
}

fn column_def<T: super::traits::DatabaseSchema>(
    dialect: DatabaseBackend,
    column: &str,
) -> Option<&'static ColumnDef> {
    let column = dialect.quote_identifier_path(column);
    T::columns()
        .iter()
        .find(|field| dialect.quote_identifier_path(field.name) == column)
}

/// Whether the metadata declares a type other than text, such as a date that the
/// entity reads as a `String`.
fn is_native_non_text(field: Option<&ColumnDef>) -> bool {
    field.is_some_and(|field| field.logical_type != BackupValueKind::String)
}

/// Reads keyset positions from database rows.
pub(in crate::graphql::orm) struct KeysetRowReader {
    /// For each order term, the result column that holds its stored value and
    /// whether the order places `NULL`. `None` keeps the decoded value.
    stored: Vec<Option<(String, bool)>>,
}

impl KeysetRowReader {
    pub(in crate::graphql::orm) fn new<T, B>(
        order: &[KeysetOrderColumn],
        terms: &[ResolvedKeysetTerm],
    ) -> Self
    where
        B: OrmBackend,
        T: super::traits::Entity,
    {
        let dialect = B::DIALECT;
        let stored = order
            .iter()
            .zip(terms)
            .map(|(column, term)| {
                // Only a column that the read selects by itself: a projected
                // expression can have the column's name and another value.
                let name = dialect.quote_identifier_path(column.column);
                let selected = T::column_names()
                    .iter()
                    .any(|selected| dialect.quote_identifier_path(selected) == name);
                let field = column_def::<T>(dialect, column.column);
                (selected
                    && !term.is_derived
                    // A decimal's cursor text has a bind of its own.
                    && field.is_none_or(|field| field.decimal.is_none())
                    && !(dialect == DatabaseBackend::Postgres && is_native_non_text(field)))
                .then(|| {
                    (
                        dialect.result_column_name(column.column),
                        term.nulls_kind == KeysetTermNulls::Nullable,
                    )
                })
            })
            .collect();
        Self { stored }
    }

    /// The exact position of `row`, whose decoded order values are `decoded`.
    pub(in crate::graphql::orm) fn position<B: OrmBackend>(
        &self,
        row: &B::Row,
        mut decoded: Vec<KeysetValue>,
    ) -> Vec<KeysetValue> {
        for (value, stored) in decoded.iter_mut().zip(&self.stored) {
            if let Some((column, nullable)) = stored
                && let Some(stored) = B::stored_keyset_value(row, column, value)
                && (*nullable || stored != KeysetValue::Null)
            {
                *value = stored;
            }
        }
        decoded
    }
}

/// The values that a cursor for the row at `position` carries.
///
/// Such a cursor is readable by its holder. A decoded value that is more than another
/// form of the stored one went through a read transform, for example one that masks
/// it, so the stored value must not appear there.
pub(in crate::graphql::orm) fn readable_cursor_values(
    decoded: &[KeysetValue],
    position: Vec<KeysetValue>,
) -> Vec<KeysetValue> {
    position
        .into_iter()
        .zip(decoded)
        .map(|(stored, decoded)| {
            if is_other_form(&stored, decoded) {
                stored
            } else {
                UNUSABLE_KEYSET_VALUE
            }
        })
        .collect()
}

/// Whether `stored` tells no more than `decoded`: the same value in another type,
/// spelling or precision, or text with other case or surrounding space.
fn is_other_form(stored: &KeysetValue, decoded: &KeysetValue) -> bool {
    use KeysetValue::{Bool, Bytes, Float, Int, Null, String, Uuid};
    let uuid = |text: &str| uuid::Uuid::parse_str(text).ok();
    match (stored, decoded) {
        (Null, _) => true,
        (String(stored), String(decoded)) => {
            stored == decoded || stored.trim().to_lowercase() == decoded.trim().to_lowercase()
        }
        (String(stored), Uuid(decoded)) => {
            uuid(stored).is_some_and(|stored| Some(stored) == uuid(decoded))
        }
        (String(stored), Int(decoded)) => stored.parse() == Ok(*decoded),
        (String(stored), Float(decoded)) => stored.parse() == Ok(*decoded),
        (Int(stored), Bool(decoded)) => (*stored != 0) == *decoded,
        (Int(stored), Float(decoded)) => {
            *stored as f64 == *decoded || f64::from(*stored as f32) == *decoded
        }
        (Int(stored), String(decoded)) => decoded.parse() == Ok(*stored),
        (Float(stored), Float(decoded)) => {
            stored == decoded
                || (stored.is_nan() && decoded.is_nan())
                || f64::from(*stored as f32) == *decoded
        }
        (Float(stored), Int(decoded)) => *stored == *decoded as f64,
        (Float(stored), String(decoded)) => decoded.parse() == Ok(*stored),
        (Bytes(stored), String(decoded)) => stored == decoded.as_bytes(),
        (Bytes(stored), Uuid(decoded)) => {
            uuid::Uuid::from_slice(stored).is_ok_and(|stored| Some(stored) == uuid(decoded))
        }
        _ => stored == decoded,
    }
}

/// How SQL Server receives the cursor text of a column.
///
/// A parameter is `NVARCHAR`. Under an `SQL_` or a binary collation `VARCHAR` and
/// `NVARCHAR` sort differently, so a `VARCHAR` or `CHAR` column needs a `VARCHAR`
/// bound, converted in the code page of the column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::graphql::orm) enum MssqlCursorText {
    /// Not declared as `VARCHAR` or `CHAR`, or a Unicode column after all.
    Unicode,
    /// Declared as `VARCHAR` or `CHAR`. Enough for ASCII, which is the same in
    /// every code page.
    NonUnicode,
    /// The collation of the live `VARCHAR` or `CHAR` column.
    Collation(String),
}

impl MssqlCursorText {
    fn declared<T: super::traits::DatabaseEntity>(column: &str) -> Self {
        match super::traits::mssql_parameter_type::<T>(column) {
            Some(sql_type) if sql_type.starts_with("VARCHAR(") || sql_type.starts_with("CHAR(") => {
                Self::NonUnicode
            }
            _ => Self::Unicode,
        }
    }

    fn bound(&self, placeholder: String, value: &SqlValue) -> String {
        let SqlValue::String(text) = value.without_mssql_type() else {
            return placeholder;
        };
        // The live column can be wider than declared, and must not truncate. No
        // code page needs more than twice the bytes of UTF-8.
        let length = if text.len() <= 4000 { "8000" } else { "MAX" };
        match self {
            Self::Collation(collation) => {
                format!("CAST({placeholder} COLLATE {collation} AS VARCHAR({length}))")
            }
            Self::NonUnicode if text.is_ascii() => {
                format!("CAST({placeholder} AS VARCHAR({length}))")
            }
            _ => placeholder,
        }
    }
}

/// The statement that reads the live collation of every declared `VARCHAR` or `CHAR`
/// term, and the terms it describes. `None` while all their values are ASCII, and once
/// the collations are known: one read needs the statement at most once.
pub(in crate::graphql::orm) fn mssql_collation_lookup<T: super::traits::DatabaseEntity>(
    terms: &[ResolvedKeysetTerm],
    values: &[KeysetValue],
) -> Option<(String, Vec<SqlValue>, Vec<usize>)> {
    let declared = |term: &ResolvedKeysetTerm| term.mssql_text == MssqlCursorText::NonUnicode;
    if !terms.iter().zip(values).any(|(term, value)| {
        declared(term) && matches!(value, KeysetValue::String(text) if !text.is_ascii())
    }) {
        return None;
    }
    let wanted = (0..terms.len())
        .filter(|index| declared(&terms[*index]))
        .collect::<Vec<_>>();
    Some(mssql_describe_columns::<T>(terms, wanted))
}

fn mssql_describe_columns<T: super::traits::DatabaseEntity>(
    terms: &[ResolvedKeysetTerm],
    wanted: Vec<usize>,
) -> (String, Vec<SqlValue>, Vec<usize>) {
    let columns = wanted
        .iter()
        .map(|index| terms[*index].expr.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let described = format!(
        "SELECT {columns} FROM {}",
        DatabaseBackend::Mssql.render_identifier_path(T::TABLE_NAME)
    );
    // 167 is VARCHAR and 175 is CHAR. A failure gives rows with an error number.
    (
        "SELECT CAST(COALESCE(column_ordinal, 0) AS BIGINT) AS ordinal, \
         CAST(collation_name AS NVARCHAR(128)) AS collation \
         FROM sys.dm_exec_describe_first_result_set(@P1, NULL, 0) \
         WHERE system_type_id IN (167, 175) OR error_number IS NOT NULL"
            .to_string(),
        vec![SqlValue::String(described)],
        wanted,
    )
}

/// Validated primary-key cursor bound for `MutationQuery::after_primary_key`,
/// reusing keyset value binding, PostgreSQL `PgKeysetString`, and SQL Server
/// `VARCHAR`/`CHAR` collation lookup so comparison and `ORDER BY` agree.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(in crate::graphql::orm) struct PrimaryKeyCursor {
    pub(in crate::graphql::orm) terms: Vec<ResolvedKeysetTerm>,
    binds: Vec<Option<SqlValue>>,
    mssql_lookup_indices: Vec<usize>,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl PrimaryKeyCursor {
    pub(in crate::graphql::orm) fn build<T, B>(values: &[SqlValue]) -> Result<Self, OrmPublicError>
    where
        B: OrmBackend,
        T: super::traits::Entity,
    {
        let invalid = |message: &'static str| {
            OrmPublicError::with_message(OrmErrorCode::InvalidInput, message)
        };
        if values.len() != T::PRIMARY_KEYS.len() || T::PRIMARY_KEYS.is_empty() {
            return Err(invalid(
                "primary-key paging requires a non-null value for every primary-key column in key order",
            ));
        }
        let dialect = B::DIALECT;
        let mut terms = Vec::with_capacity(T::PRIMARY_KEYS.len());
        let mut binds = Vec::with_capacity(T::PRIMARY_KEYS.len());
        let mut mssql_lookup_indices = Vec::new();
        for (index, (pk_col, raw_value)) in T::PRIMARY_KEYS.iter().zip(values).enumerate() {
            let field = column_def::<T>(dialect, pk_col).ok_or_else(|| {
                invalid("primary-key paging requires column metadata for every primary-key column")
            })?;
            let (bound, mssql_text, needs_mssql_lookup) = match (field.logical_type, raw_value) {
                (BackupValueKind::Integer, SqlValue::Int(value)) if field.decimal.is_none() => {
                    let bound = if dialect == DatabaseBackend::Mssql {
                        SqlValue::Int(*value).with_mssql_type(
                            super::traits::mssql_parameter_type::<T>(pk_col).unwrap_or(""),
                        )
                    } else {
                        SqlValue::Int(*value)
                    };
                    (bound, MssqlCursorText::Unicode, false)
                }
                (BackupValueKind::Integer, SqlValue::MssqlTyped(typed))
                    if field.decimal.is_none() && matches!(typed.value(), SqlValue::Int(_)) =>
                {
                    let bound = if dialect == DatabaseBackend::Mssql {
                        typed.value().clone().with_mssql_type(
                            super::traits::mssql_parameter_type::<T>(pk_col).unwrap_or(""),
                        )
                    } else {
                        typed.value().clone()
                    };
                    (bound, MssqlCursorText::Unicode, false)
                }
                (BackupValueKind::Uuid, SqlValue::Uuid(value)) => {
                    (SqlValue::Uuid(*value), MssqlCursorText::Unicode, false)
                }
                (
                    BackupValueKind::String,
                    SqlValue::String(text) | SqlValue::PgKeysetString(text),
                ) if !field.is_date_time && field.decimal.is_none() => match dialect {
                    DatabaseBackend::Postgres => (
                        SqlValue::PgKeysetString(text.clone()),
                        MssqlCursorText::Unicode,
                        false,
                    ),
                    DatabaseBackend::Mssql => {
                        let declared = MssqlCursorText::declared::<T>(pk_col);
                        let needs_lookup =
                            declared != MssqlCursorText::NonUnicode || !text.is_ascii();
                        (SqlValue::String(text.clone()), declared, needs_lookup)
                    }
                    _ => (
                        SqlValue::String(text.clone()),
                        MssqlCursorText::Unicode,
                        false,
                    ),
                },
                _ => {
                    return Err(invalid(
                        "primary-key paging supports only non-null integer, UUID, and non-temporal text primary-key columns with matching value types",
                    ));
                }
            };
            if needs_mssql_lookup {
                mssql_lookup_indices.push(index);
            }
            terms.push(ResolvedKeysetTerm {
                expr: dialect.render_identifier_path(pk_col).into_owned(),
                binds: Vec::new(),
                nulls_kind: KeysetTermNulls::DeclaredNotNull,
                direction: KeysetDirection::Asc,
                nulls: KeysetNulls::Last,
                is_derived: false,
                mssql_text,
            });
            binds.push(Some(bound));
        }
        Ok(Self {
            terms,
            binds,
            mssql_lookup_indices,
        })
    }

    pub(in crate::graphql::orm) fn mssql_collation_lookup<T: super::traits::DatabaseEntity>(
        &self,
    ) -> Option<(String, Vec<SqlValue>, Vec<usize>)> {
        if self.mssql_lookup_indices.is_empty() {
            return None;
        }
        Some(mssql_describe_columns::<T>(
            &self.terms,
            self.mssql_lookup_indices.clone(),
        ))
    }

    pub(in crate::graphql::orm) fn render<B: OrmBackend>(
        &self,
        start_index: usize,
    ) -> Result<(String, Vec<SqlValue>), OrmPublicError> {
        render_keyset_bound_terms(
            B::DIALECT,
            &self.terms,
            &self.binds,
            start_index,
            false,
            false,
        )
    }
}

/// Record the result of [`mssql_collation_lookup`]. A column without a row in it is
/// not `VARCHAR` or `CHAR` and takes a Unicode bound. A row that names no collation is
/// an error: such a bound could silently skip rows.
pub(in crate::graphql::orm) fn apply_mssql_collations<B: OrmBackend>(
    terms: &mut [ResolvedKeysetTerm],
    wanted: &[usize],
    rows: &[B::Row],
) -> crate::Result<()> {
    let described = rows
        .iter()
        .map(|row| {
            Ok((
                B::try_get_i64(row, "ordinal")?,
                B::try_get_optional_string(row, "collation")?,
            ))
        })
        .collect::<crate::Result<Vec<_>>>()?;
    record_collations(terms, wanted, described)
}

fn record_collations(
    terms: &mut [ResolvedKeysetTerm],
    wanted: &[usize],
    described: Vec<(i64, Option<String>)>,
) -> crate::Result<()> {
    for index in wanted {
        terms[*index].mssql_text = MssqlCursorText::Unicode;
    }
    for (ordinal, collation) in described {
        let index = usize::try_from(ordinal)
            .ok()
            .and_then(|ordinal| wanted.get(ordinal.checked_sub(1)?));
        // The name becomes part of the statement.
        let collation = collation.filter(|name| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        });
        let (Some(index), Some(collation)) = (index, collation) else {
            return Err(sqlx::Error::Protocol(
                "SQL Server did not describe the collation of a keyset order column".to_string(),
            ));
        };
        terms[*index].mssql_text = MssqlCursorText::Collation(collation);
    }
    Ok(())
}

/// Render the lexicographic `after` predicate with explicit nullable ordering,
/// matching [`KeysetOrderColumn::order_sql`] for each column.
pub fn render_keyset_after(
    backend: DatabaseBackend,
    columns: &[KeysetOrderColumn],
    cursor: &[KeysetValue],
    start_index: usize,
) -> Result<(String, Vec<SqlValue>), OrmPublicError> {
    render_keyset_bound(
        backend,
        columns,
        &keyset_scalar_binds(backend, cursor)?,
        start_index,
        false,
    )
}

/// Render the lexicographic `before` predicate with explicit nullable ordering,
/// matching [`KeysetOrderColumn::order_sql`] for each column.
pub fn render_keyset_before(
    backend: DatabaseBackend,
    columns: &[KeysetOrderColumn],
    cursor: &[KeysetValue],
    start_index: usize,
) -> Result<(String, Vec<SqlValue>), OrmPublicError> {
    render_keyset_bound(
        backend,
        columns,
        &keyset_scalar_binds(backend, cursor)?,
        start_index,
        true,
    )
}

fn keyset_scalar_binds(
    backend: DatabaseBackend,
    cursor: &[KeysetValue],
) -> Result<Vec<Option<SqlValue>>, OrmPublicError> {
    cursor
        .iter()
        .map(|value| match value {
            KeysetValue::Null => Ok(None),
            value => keyset_sql_value(backend, value)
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

#[derive(Clone)]
pub(in crate::graphql::orm) struct ResolvedKeysetTerm {
    pub(in crate::graphql::orm) expr: String,
    pub(in crate::graphql::orm) binds: Vec<SqlValue>,
    pub(in crate::graphql::orm) nulls_kind: KeysetTermNulls,
    pub(in crate::graphql::orm) direction: KeysetDirection,
    pub(in crate::graphql::orm) nulls: KeysetNulls,
    pub(in crate::graphql::orm) is_derived: bool,
    pub(in crate::graphql::orm) mssql_text: MssqlCursorText,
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
            mssql_text: MssqlCursorText::Unicode,
        }
    }

    /// The term of one order column of `T` at `clock`.
    pub(in crate::graphql::orm) fn resolve<T: super::super::AuthorizedKeysetEntity>(
        backend: DatabaseBackend,
        column: KeysetOrderColumn,
        clock: Option<super::super::PolicyClock>,
    ) -> async_graphql::Result<Self> {
        let mut term = Self::physical(column);
        if let Some((expr, binds, nullable)) =
            T::render_derived_keyset_column(backend, column.column, clock)?
        {
            term.expr = expr;
            term.binds = binds;
            term.nulls_kind = KeysetTermNulls::derived(nullable);
            term.is_derived = true;
        } else if backend == DatabaseBackend::Mssql {
            term.mssql_text = MssqlCursorText::declared::<T>(column.column);
        }
        Ok(term)
    }

    pub(in crate::graphql::orm) fn reversed(&self) -> Self {
        Self {
            direction: match self.direction {
                KeysetDirection::Asc => KeysetDirection::Desc,
                KeysetDirection::Desc => KeysetDirection::Asc,
            },
            nulls: match self.nulls {
                KeysetNulls::First => KeysetNulls::Last,
                KeysetNulls::Last => KeysetNulls::First,
            },
            ..self.clone()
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
) -> Result<(String, Vec<SqlValue>), OrmPublicError> {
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
) -> Result<(String, Vec<SqlValue>), OrmPublicError> {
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
            let placeholder = first
                .mssql_text
                .bound(backend.placeholder(start_index), value);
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
                    let placeholder = term
                        .mssql_text
                        .bound(backend.placeholder(start_index + values.len()), value);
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
            terms[index].clone()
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
                    let placeholder = term
                        .mssql_text
                        .bound(backend.placeholder(start_index + values.len()), value);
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
                    let placeholder = term
                        .mssql_text
                        .bound(backend.placeholder(start_index + values.len()), value);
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
                    let placeholder = term
                        .mssql_text
                        .bound(backend.placeholder(start_index + values.len()), value);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_readable_cursor_tells_no_more_than_the_decoded_value() {
        use KeysetValue::{Bool, Bytes, Float, Int, Null, String, Uuid};
        let text = |value: &str| String(value.to_string());
        let id = "0aabcdef-0000-4000-8000-00000000abcd";
        for (stored, decoded, shown) in [
            (text("x"), text("x"), true),
            (text("Alpha  "), text("alpha"), true),
            (text("secret"), text("s..."), false),
            (text(&id.to_uppercase()), Uuid(id.to_string()), true),
            (text("another"), Uuid(id.to_string()), false),
            (text("5"), Int(5), true),
            (text("5"), Int(0), false),
            (text("1.50"), Float(1.5), true),
            (Int(-1), Bool(true), true),
            (Int(2), Bool(false), false),
            (
                Int(9_007_199_254_740_993),
                Float(9_007_199_254_740_992.0),
                true,
            ),
            (Int(16_777_217), Float(16_777_216.0), true),
            (Int(1234), Float(0.0), false),
            (Int(1234), Int(0), false),
            (Int(1234), text("1234"), true),
            (Int(1234), text("***"), false),
            (Float(0.1), Float(f64::from(0.1_f32)), true),
            (Float(12.5), Float(0.0), false),
            (Float(2.0), Int(2), true),
            (Float(2.5), Int(2), false),
            (Float(2.5), text("2.5"), true),
            (Bytes(b"key".to_vec()), text("key"), true),
            (Bytes(b"key".to_vec()), text("***"), false),
            (Bytes(vec![1; 16]), Uuid(id.to_string()), false),
            (Null, Int(0), true),
        ] {
            let cursor =
                readable_cursor_values(std::slice::from_ref(&decoded), vec![stored.clone()]);
            let expected = if shown { stored } else { UNUSABLE_KEYSET_VALUE };
            assert_eq!(cursor, [expected], "{decoded:?}");
        }
        let other_nan = f64::from_bits(f64::NAN.to_bits() | 1);
        let nan = readable_cursor_values(&[Float(f64::NAN)], vec![Float(other_nan)]);
        assert!(matches!(nan[..], [Float(value)] if value.is_nan()));
    }

    #[test]
    fn a_column_whose_collation_is_not_described_is_an_error() {
        let term = |mssql_text| ResolvedKeysetTerm {
            mssql_text,
            ..ResolvedKeysetTerm::physical(KeysetOrderColumn::asc("label"))
        };
        let declared = || {
            vec![
                term(MssqlCursorText::Unicode),
                term(MssqlCursorText::NonUnicode),
            ]
        };
        let name = |name: &str| Some(name.to_string());

        let mut terms = declared();
        record_collations(&mut terms, &[1], vec![(1, name("Polish_CI_AS"))]).unwrap();
        let polish = MssqlCursorText::Collation("Polish_CI_AS".to_string());
        assert_eq!(terms[1].mssql_text, polish);
        // Not VARCHAR or CHAR after all.
        let mut terms = declared();
        record_collations(&mut terms, &[1], Vec::new()).unwrap();
        assert_eq!(terms[1].mssql_text, MssqlCursorText::Unicode);

        for row in [
            (0, None),
            (1, None),
            (1, name("")),
            (1, name("a b")),
            (2, name("a")),
        ] {
            record_collations(&mut declared(), &[1], vec![row]).unwrap_err();
        }
    }
}
