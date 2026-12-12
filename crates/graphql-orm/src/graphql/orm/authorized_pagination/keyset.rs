use super::super::*;
use super::input_error;
use crate::graphql::pagination::*;

/// A generated stable keyset order, including its unique final primary key.
/// The values must match the order columns and preserve their scalar types.
pub trait AuthorizedKeysetEntity: Entity {
    /// Stable total order used for keyset pagination: the configured ordering columns
    /// followed by a unique final primary-key column. Position in this slice defines
    /// the order of cursor values and the lexicographic comparison.
    const KEYSET_ORDER: &'static [KeysetOrderColumn];
    /// Identity of [`Self::KEYSET_ORDER`]. It is bound, together with the entity and
    /// the caller-visible filter, into every cursor, so a cursor issued for one order,
    /// entity or filter is refused for another. Generated code derives it from the
    /// order; a handwritten implementation must change it whenever the order changes.
    const KEYSET_FINGERPRINT: &'static str;
    /// Field authority for every configured ordering value carried by a cursor.
    /// Missing metadata fails closed for pagination; generated derives supply it.
    const KEYSET_CURSOR_FIELDS: &'static [KeysetCursorField] = &[];
    /// Cursor values of this row: exactly one per [`Self::KEYSET_ORDER`] column, in
    /// order, with the column's scalar type. A cursor decodes only when its value count
    /// equals the order length.
    fn keyset_values(&self) -> Vec<KeysetValue>;

    /// Persisted scalar fields accepted by generated runtime keyset ordering.
    /// Handwritten implementations retain the configured order only.
    const KEYSET_FIELDS: &'static [KeysetField] = &[];

    /// All primary-key components, in declaration order, for a unique suffix.
    const KEYSET_PRIMARY_COLUMNS: &'static [&'static str] = &[];

    /// String-valued columns whose configured values are temporal SQL values.
    #[doc(hidden)]
    const KEYSET_TEMPORAL_COLUMNS: &'static [&'static str] = &[];

    /// Columns of [`Self::KEYSET_FIELDS`] that the column metadata declares
    /// `NOT NULL`. A runtime order takes its null handling from this list only.
    #[doc(hidden)]
    const KEYSET_NOT_NULL_COLUMNS: &'static [&'static str] = &[];

    /// Value of `column` for this row, found by position of `column` in
    /// [`Self::KEYSET_ORDER`] and read from [`Self::keyset_values`]. `None` when the
    /// column is not part of the order (or `keyset_values` is shorter than the order).
    fn keyset_value_for_column(&self, column: &str) -> Option<KeysetValue> {
        Self::KEYSET_ORDER
            .iter()
            .position(|part| part.column == column)
            .and_then(|index| self.keyset_values().get(index).cloned())
    }

    /// Whether a configured or runtime keyset ordering column depends on the
    /// server-supplied [`PolicyClock`].
    fn keyset_column_uses_clock(_column: &str) -> bool {
        false
    }

    /// Additional source field API names whose read policies must be authorized
    /// whenever `column` participates in keyset ordering or cursor issuance.
    fn keyset_column_source_fields(_column: &str) -> &'static [&'static str] {
        &[]
    }

    /// Render a derived keyset column as `(sql_expression, binds, nullable)` at
    /// `clock`. Returns `None` for ordinary physical columns.
    fn render_derived_keyset_column(
        _backend: DatabaseBackend,
        _column: &str,
        _clock: Option<PolicyClock>,
    ) -> async_graphql::Result<Option<(String, Vec<SqlValue>, bool)>> {
        Ok(None)
    }

    /// Extract the cursor value for `column` evaluated at `clock`.
    fn keyset_value_for_column_at(
        &self,
        column: &str,
        _clock: Option<PolicyClock>,
    ) -> async_graphql::Result<Option<KeysetValue>> {
        Ok(self.keyset_value_for_column(column))
    }

    /// Extract all configured `KEYSET_ORDER` values evaluated at `clock`.
    fn keyset_values_at(
        &self,
        _clock: Option<PolicyClock>,
    ) -> async_graphql::Result<Vec<KeysetValue>> {
        Ok(self.keyset_values())
    }
}

/// A generated, identifier-quoted scalar column and its policy identity.
#[derive(Clone, Copy, Debug)]
pub struct KeysetField {
    /// Identifier-quoted SQL column.
    pub column: &'static str,
    /// Field name the API and policy checks know this column by.
    pub api_name: &'static str,
    /// Field read-policy key handed to the host's field-read check, or `None` when the
    /// field declares no read policy.
    pub read_policy: Option<&'static str>,
}

/// Configured ordering metadata, independent of GraphQL payload selection.
#[derive(Clone, Copy, Debug)]
pub struct KeysetCursorField {
    /// Identifier-quoted SQL column.
    pub column: &'static str,
    /// Field name the API and policy checks know this column by.
    pub api_name: &'static str,
    /// Field read-policy key handed to the host's field-read check, or `None` when the
    /// field declares no read policy.
    pub read_policy: Option<&'static str>,
    /// Raw cursor values may be public only for readable, untransformed scalars.
    pub graphql_readable: bool,
}

/// Binds a keyset order fingerprint to what the cursor may be resumed on.
///
/// `entity` is supplied for a configured (compile-time) order, whose
/// fingerprint names columns only, so two entities with the same key columns
/// would otherwise accept one another's cursors. A runtime order already names
/// its entity and passes `None`. A non-empty `filter_identities` appends a
/// SHA-256 of the caller-visible filter; the filter itself is never placed in
/// the cursor. Unfiltered reads keep the unfiltered fingerprint.
///
/// Every generated keyset path uses this one function, so a cursor issued by
/// one path is accepted by another only for the same entity, order and filter.
#[doc(hidden)]
pub fn bind_keyset_fingerprint(
    entity: Option<&str>,
    fingerprint: &str,
    filter_identities: &[String],
) -> String {
    bind_keyset_fingerprint_with_clock(entity, fingerprint, filter_identities, None)
}

/// Bind a keyset fingerprint to entity, filter, and optional server clock.
#[doc(hidden)]
pub fn bind_keyset_fingerprint_with_clock(
    entity: Option<&str>,
    fingerprint: &str,
    filter_identities: &[String],
    clock: Option<PolicyClock>,
) -> String {
    use sha2::{Digest, Sha256};
    let mut bound = match entity {
        Some(entity) => format!("entity-v1:{entity}:{fingerprint}"),
        None => fingerprint.to_string(),
    };
    if !filter_identities.is_empty() {
        bound = format!(
            "{bound}:filter-v1:{:x}",
            Sha256::digest(format!("{filter_identities:?}").as_bytes())
        );
    }
    if let Some(clock) = clock {
        bound = format!("{bound}:clock-v1:{}", clock.fingerprint_component());
    }
    bound
}

pub(super) fn runtime_keyset_order<T: AuthorizedKeysetEntity>(
    mut order: Vec<KeysetOrderColumn>,
) -> async_graphql::Result<(Vec<KeysetOrderColumn>, String)> {
    if order.is_empty() || order.len() > T::KEYSET_FIELDS.len() {
        return Err(input_error());
    }
    let mut seen = std::collections::HashSet::new();
    for part in &order {
        if !T::KEYSET_FIELDS
            .iter()
            .any(|field| field.column == part.column)
            || !seen.insert(part.column)
        {
            return Err(input_error());
        }
    }
    if T::KEYSET_PRIMARY_COLUMNS.is_empty() {
        return Err(input_error());
    }
    for column in T::KEYSET_PRIMARY_COLUMNS {
        if !T::KEYSET_FIELDS.iter().any(|field| field.column == *column) {
            return Err(input_error());
        }
        if seen.insert(column) {
            order.push(KeysetOrderColumn::asc(column));
        }
    }
    for part in &mut order {
        if T::KEYSET_TEMPORAL_COLUMNS.contains(&part.column) {
            *part = part.temporal_text();
        }
        // Entity metadata decides, not the caller: a wrong claim would place
        // NULL values differently and fail the reads that reach them.
        part.not_null = T::KEYSET_NOT_NULL_COLUMNS.contains(&part.column);
    }
    // Generated identifiers cannot contain separators unescaped: serialize the
    // complete structural order rather than concatenating ambiguous names.
    let fingerprint = serde_json::to_string(
        &order
            .iter()
            .map(|part| {
                (
                    part.column,
                    matches!(part.direction, KeysetDirection::Asc),
                    matches!(part.nulls, KeysetNulls::First),
                )
            })
            .collect::<Vec<_>>(),
    )
    .map_err(|_| input_error())?;
    Ok((
        order,
        format!("runtime-keyset-v1:{}:{fingerprint}", T::entity_name()),
    ))
}

/// Diagnostics for actual fetched database rows, before entity decoding.
/// SQL contains placeholders; parameter values are deliberately omitted.
pub trait ReadQueryObserver: Send + Sync {
    /// Called with the SQL text of one observed read and the number of rows the
    /// database returned for it, before entity decoding and before row-level
    /// authorization removes any. The SQL carries placeholders, never bind values. It
    /// runs inline on the query path, so keep it cheap and non-blocking.
    fn on_read(&self, sql: &str, fetched_rows: usize);
}
