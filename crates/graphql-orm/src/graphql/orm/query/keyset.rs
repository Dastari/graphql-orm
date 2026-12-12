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
    /// whose `NOT NULL` constraint the database enforces: if the column holds
    /// `NULL`, its rows take the backend's native null position and a cursor
    /// predicate never matches them, so a traversal can omit them.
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
        KeysetValue::Float(value) => Some(SqlValue::Float(*value)),
        KeysetValue::Bool(value) => Some(SqlValue::Bool(*value)),
        KeysetValue::Uuid(value) => uuid::Uuid::parse_str(value).ok().map(SqlValue::Uuid),
        KeysetValue::Bytes(value) => Some(SqlValue::Bytes(value.clone())),
    }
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

pub(in crate::graphql::orm) struct ResolvedKeysetTerm {
    pub(in crate::graphql::orm) expr: String,
    pub(in crate::graphql::orm) binds: Vec<SqlValue>,
    pub(in crate::graphql::orm) nullable: bool,
    pub(in crate::graphql::orm) direction: KeysetDirection,
    pub(in crate::graphql::orm) nulls: KeysetNulls,
}

impl ResolvedKeysetTerm {
    pub(in crate::graphql::orm) fn physical(column: KeysetOrderColumn) -> Self {
        Self {
            expr: column.column.to_string(),
            binds: Vec::new(),
            nullable: !column.not_null,
            direction: column.direction,
            nulls: column.nulls,
        }
    }

    pub(in crate::graphql::orm) fn reversed(&self) -> Self {
        Self {
            expr: self.expr.clone(),
            binds: self.binds.clone(),
            nullable: self.nullable,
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
        if !self.nullable {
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
    render_keyset_bound_terms(backend, &terms, cursor, start_index, before)
}

pub(in crate::graphql::orm) fn render_keyset_bound_terms(
    backend: DatabaseBackend,
    terms: &[ResolvedKeysetTerm],
    cursor: &[Option<SqlValue>],
    start_index: usize,
    before: bool,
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
                nullable: terms[index].nullable,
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
                if !term.nullable {
                    let expr = emit_expr(&term, &mut values);
                    let placeholder = backend.placeholder(start_index + values.len());
                    values.push(value.clone());
                    format!("{expr} {operator} {placeholder}")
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

    Ok((format!("({})", branches.join(" OR ")), values))
}
