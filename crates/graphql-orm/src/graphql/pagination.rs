//! Connection types, cursors and page inputs shared by generated resolvers.
//!
//! # Documentation of the GraphQL types
//!
//! `PageInfo` and `KeysetPageInput` derive `async_graphql::SimpleObject` and `InputObject`,
//! which copies doc comments into the exported schema. Their undocumented fields carry a narrow
//! `#[allow(missing_docs)]` and no doc comments, so the SDL stays unchanged. They are described
//! here instead.
//!
//! - `PageInfo` fields:
//!   - `has_next_page`: another page follows the last edge.
//!   - `has_previous_page`: a page precedes the first edge. Offset connections set it when the
//!     offset is above zero; keyset connections look for a row before the first edge when the
//!     read has a cursor. Without one, a forward page starts the order and this is `false`, as
//!     `has_next_page` is for a backward page.
//!   - `start_cursor`, `end_cursor`: the cursors of the first and last edge, absent for an empty
//!     page.
//!   - `total_count`: the exact number of matching rows, absent when the read did not count them.
//! - `KeysetPageInput` fields:
//!   - `after`: the `end_cursor` of the previous page, or absent for the first page. A cursor
//!     issued for another order, entity or filter, or an offset cursor, is refused.
//!   - `limit`: the number of rows wanted. It must be positive (otherwise `INVALID_INPUT`). A
//!     limit above the maximum page limit is reduced for a GraphQL client, or refused when the
//!     host opted into refusal, and is an error for a trusted Rust caller. Omitted, the default
//!     page size applies.
//!   - `include_total_count` (default `false`): ask for the exact total. Counting can be costly,
//!     so it is opt-in.

/// Connection page metadata shared by every generated connection type.
///
/// Every `graphql-orm` subgraph exports an identical `PageInfo` object. Without
/// `@shareable`, Federation v2 composition rejects a supergraph that contains
/// two ORM subgraphs because a non-entity object field may otherwise be
/// resolved by only one subgraph. The type carries no owned data, so declaring
/// it shareable is the accurate description rather than a composition
/// workaround.
#[derive(async_graphql::SimpleObject, Clone, Debug, Default)]
#[graphql(shareable)]
#[cfg_attr(
    graphql_orm_field_case = "pascal",
    graphql(rename_fields = "PascalCase")
)]
#[cfg_attr(
    graphql_orm_field_case = "snake",
    graphql(rename_fields = "snake_case")
)]
#[cfg_attr(
    graphql_orm_field_case = "screaming_snake",
    graphql(rename_fields = "SCREAMING_SNAKE_CASE")
)]
#[cfg_attr(graphql_orm_field_case = "lower", graphql(rename_fields = "lowercase"))]
#[cfg_attr(graphql_orm_field_case = "upper", graphql(rename_fields = "UPPERCASE"))]
#[allow(
    missing_docs,
    reason = "async-graphql turns doc comments on this object type's fields into SDL descriptions, which would change reviewed schema output; the module documentation describes them instead"
)]
pub struct PageInfo {
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "hasnextpage"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "HASNEXTPAGE"))]
    pub has_next_page: bool,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "haspreviouspage"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "HASPREVIOUSPAGE"))]
    pub has_previous_page: bool,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "startcursor"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "STARTCURSOR"))]
    pub start_cursor: Option<String>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "endcursor"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "ENDCURSOR"))]
    pub end_cursor: Option<String>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "totalcount"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "TOTALCOUNT"))]
    pub total_count: Option<i64>,
}

/// One node of a connection with its cursor.
#[derive(Clone, Debug)]
pub struct Edge<T> {
    /// The node.
    pub node: T,
    /// Cursor of this edge. Offset connections use [`encode_cursor`], keyset connections
    /// an opaque `gomk1.` cursor.
    pub cursor: String,
}

/// One page of nodes with its paging information.
#[derive(Clone, Debug)]
pub struct Connection<T> {
    /// The page's edges, in the read's order.
    pub edges: Vec<Edge<T>>,
    /// Paging information for the page.
    pub page_info: PageInfo,
}

/// Offset cursor of position `offset`: its decimal text. It is a plain position, not
/// an opaque or signed token; keyset reads refuse it as legacy.
pub fn encode_cursor(offset: i64) -> String {
    offset.to_string()
}

/// Portable scalar stored in a keyset cursor.
///
/// A cursor carries a value as the database stores it. Where the stored form is not
/// the canonical one, such as an upper-case UUID in SQLite, the variant is that of
/// the stored form.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "t", content = "v")]
pub enum KeysetValue {
    /// SQL `NULL`.
    Null,
    /// Text.
    String(String),
    /// Signed 64-bit integer.
    Int(i64),
    /// Double-precision float.
    Float(#[serde(with = "exact_float")] f64),
    /// Boolean.
    Bool(bool),
    /// UUID in its canonical text form.
    Uuid(String),
    /// Raw bytes.
    Bytes(Vec<u8>),
}

/// A float in a cursor is a JSON number when JSON returns exactly the same value, and
/// otherwise text: JSON has no infinity or NaN, and `serde_json` may round the last
/// digit.
pub(crate) mod exact_float {
    use serde_json::{Number, Value};

    /// The text that stands for `value` where a JSON number would not.
    pub(crate) fn text(value: f64) -> Option<String> {
        let exact = serde_json::to_string(&value)
            .ok()
            .and_then(|json| serde_json::from_str::<f64>(&json).ok())
            .is_some_and(|read| read.to_bits() == value.to_bits());
        (!exact).then(|| value.to_string())
    }

    /// A number of either form.
    pub(crate) fn read(value: &Value) -> Option<f64> {
        match value {
            Value::Number(number) => Number::as_f64(number),
            Value::String(text) => text.parse().ok(),
            _ => None,
        }
    }

    pub(crate) fn serialize<S: serde::Serializer>(
        value: &f64,
        output: S,
    ) -> Result<S::Ok, S::Error> {
        match text(*value) {
            Some(text) => output.serialize_str(&text),
            None => output.serialize_f64(*value),
        }
    }

    pub(crate) fn deserialize<'de, D: serde::Deserializer<'de>>(input: D) -> Result<f64, D::Error> {
        let value = <Value as serde::Deserialize>::deserialize(input)?;
        read(&value).ok_or_else(|| serde::de::Error::custom("expected a number"))
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct KeysetCursorEnvelope {
    version: u8,
    order: String,
    values: Vec<KeysetValue>,
    checksum: String,
}

fn cursor_checksum(version: u8, order: &str, values: &[KeysetValue]) -> String {
    let payload = serde_json::to_vec(&(version, order, values)).unwrap_or_default();
    let mut hash = 0xcbf29ce484222325u64;
    for byte in payload {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

fn hex_encode(bytes: &[u8]) -> String {
    crate::graphql::orm::encode_hex_lower(bytes)
}

fn hex_decode(value: &str) -> Option<Vec<u8>> {
    if !value.len().is_multiple_of(2) || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    (0..value.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&value[index..index + 2], 16).ok())
        .collect()
}

/// Encode a versioned opaque cursor bound to one deterministic order.
pub fn encode_keyset_cursor(order: &str, values: Vec<KeysetValue>) -> String {
    let envelope = KeysetCursorEnvelope {
        version: 1,
        checksum: cursor_checksum(1, order, &values),
        order: order.to_string(),
        values,
    };
    let json = serde_json::to_vec(&envelope).expect("keyset cursor serialization is infallible");
    format!("gomk1.{}", hex_encode(&json))
}

/// Strictly decode a keyset cursor and reject legacy offsets, corruption,
/// unknown versions, order changes, and malformed scalar payloads.
///
/// The checksum uses no secret, so this is an integrity check, not
/// authentication: a caller can rewrite the values and recompute it. That
/// only moves the resume position. Authorization is never derived from a
/// cursor; every page is read under the caller's policies.
pub fn decode_keyset_cursor(
    cursor: &str,
    expected_order: &str,
    expected_values: usize,
) -> Result<Vec<KeysetValue>, crate::graphql::errors::OrmPublicError> {
    use crate::graphql::errors::{OrmErrorCode, OrmPublicError};
    let payload = cursor
        .strip_prefix("gomk1.")
        .and_then(hex_decode)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::CursorInvalid))?;
    let envelope: KeysetCursorEnvelope = serde_json::from_slice(&payload)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::CursorInvalid))?;
    if envelope.version != 1
        || envelope.order != expected_order
        || envelope.values.len() != expected_values
        || envelope.checksum != cursor_checksum(envelope.version, &envelope.order, &envelope.values)
    {
        return Err(OrmPublicError::new(OrmErrorCode::CursorInvalid));
    }
    Ok(envelope.values)
}

/// Bounded forward keyset request. Legacy offset cursors are never decoded.
#[derive(async_graphql::InputObject, Clone, Debug, Default)]
#[allow(
    missing_docs,
    reason = "async-graphql turns doc comments on this input type's fields into SDL descriptions, which would change reviewed schema output; the module documentation describes them instead"
)]
pub struct KeysetPageInput {
    pub after: Option<String>,
    pub limit: Option<i64>,
    #[graphql(default)]
    pub include_total_count: bool,
}

/// Relay-style bounded bidirectional keyset request.
#[derive(async_graphql::InputObject, Clone, Debug, Default, PartialEq, Eq)]
pub struct KeysetConnectionInput {
    /// Read forward after this opaque cursor.
    pub after: Option<String>,
    /// Read backward before this opaque cursor.
    pub before: Option<String>,
    /// Forward page size.
    pub first: Option<i64>,
    /// Backward page size.
    pub last: Option<i64>,
    /// Opt-in count; disabled by default to avoid unbounded count work.
    #[graphql(default)]
    pub include_total_count: bool,
}

/// Validated query direction for a keyset connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeysetWindowDirection {
    /// Canonical forward read.
    Forward,
    /// Reverse database read whose edges are restored to canonical order.
    Backward,
}

/// Parsed bounded keyset request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedKeysetConnection {
    /// Direction.
    pub direction: KeysetWindowDirection,
    /// Exclusive cursor in the selected direction.
    pub cursor: Option<String>,
    /// Bounded requested edge count.
    pub limit: i64,
    /// Whether total count was explicitly requested.
    pub include_total_count: bool,
}

impl KeysetConnectionInput {
    /// Validates direction/cursor combinations and clamps the requested page to
    /// the supplied maximum.
    ///
    /// An omitted `first`/`last` becomes a forward page using `default_limit`.
    /// `after` may use the default forward limit, while `before` requires an
    /// explicit `last`. Mixed directions and dual cursors fail closed.
    ///
    /// # Errors
    ///
    /// Returns an invalid-input error for ambiguous directions, a non-positive
    /// requested page, or `before` without `last`. Returns an authorization
    /// configuration error when either supplied limit bound is non-positive.
    pub fn validate(
        &self,
        default_limit: i64,
        maximum_limit: i64,
    ) -> Result<ValidatedKeysetConnection, crate::graphql::errors::OrmPublicError> {
        use crate::graphql::errors::{OrmErrorCode, OrmPublicError};

        if default_limit <= 0 || maximum_limit <= 0 {
            return Err(OrmPublicError::new(
                OrmErrorCode::AuthorizationMisconfigured,
            ));
        }
        if self.first.is_some() && self.last.is_some()
            || self.after.is_some() && self.before.is_some()
            || self.last.is_some() && self.after.is_some()
            || self.first.is_some() && self.before.is_some()
            || self.before.is_some() && self.last.is_none()
        {
            return Err(OrmPublicError::new(OrmErrorCode::InvalidInput));
        }

        let (direction, cursor, requested) = if let Some(last) = self.last {
            (KeysetWindowDirection::Backward, self.before.clone(), last)
        } else {
            (
                KeysetWindowDirection::Forward,
                self.after.clone(),
                self.first.unwrap_or(default_limit),
            )
        };
        if requested <= 0 {
            return Err(OrmPublicError::new(OrmErrorCode::InvalidInput));
        }

        Ok(ValidatedKeysetConnection {
            direction,
            cursor,
            limit: requested.min(maximum_limit),
            include_total_count: self.include_total_count,
        })
    }
}

/// SQL requirements for the fields selected on an offset connection.
/// Unselected fields in the returned connection are placeholders.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ConnectionSelection {
    /// Fetch nodes (also needed to compute selected boundary cursors).
    pub rows: bool,
    /// Fetch the exact total count.
    pub count: bool,
    /// Determine whether another page exists.
    pub has_next_page: bool,
}

impl ConnectionSelection {
    /// Preserve the complete connection contract for direct callers.
    pub const ALL: Self = Self {
        rows: true,
        count: true,
        has_next_page: true,
    };

    /// Inspect schema field names, including aliases and fragment selections.
    pub fn from_context(ctx: &async_graphql::Context<'_>) -> Self {
        let fields = crate::graphql::loaders::relation_selected_fields(
            ctx,
            &ctx.item.node.selection_set.node,
        );
        let mut selected = Self {
            rows: false,
            count: false,
            has_next_page: false,
        };
        for field in fields {
            let name = field
                .node
                .name
                .node
                .as_str()
                .replace('_', "")
                .to_ascii_lowercase();
            if name == "edges" {
                selected.rows = true;
            }
            if name == "pageinfo" {
                for child in crate::graphql::loaders::relation_selected_fields(
                    ctx,
                    &field.node.selection_set.node,
                ) {
                    match child
                        .node
                        .name
                        .node
                        .as_str()
                        .replace('_', "")
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "totalcount" => selected.count = true,
                        "hasnextpage" => selected.has_next_page = true,
                        "startcursor" | "endcursor" => selected.rows = true,
                        _ => {}
                    }
                }
            }
        }
        selected
    }
}
