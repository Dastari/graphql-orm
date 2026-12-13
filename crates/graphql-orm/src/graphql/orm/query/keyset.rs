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
                let is_plain_text_col = col_meta.is_some_and(|field| {
                    field.logical_type == BackupValueKind::String && !field.is_date_time
                });
                bound = if is_plain_text_col {
                    SqlValue::PgKeysetString(text)
                } else {
                    SqlValue::String(text)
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

/// Validate that every keyset order column in `row` compares equal to the value
/// that will be bound back from `cursor_values`.
pub(in crate::graphql::orm) fn validate_entity_keyset_row<T, B>(
    row: &B::Row,
    order: &[KeysetOrderColumn],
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
    for (column, bound) in order.iter().zip(&binds) {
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
        }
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
            let placeholder = backend.placeholder(start_index);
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
                    let placeholder = backend.placeholder(start_index + values.len());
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
                    let placeholder = backend.placeholder(start_index + values.len());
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
                    let placeholder = backend.placeholder(start_index + values.len());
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
                    let placeholder = backend.placeholder(start_index + values.len());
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
