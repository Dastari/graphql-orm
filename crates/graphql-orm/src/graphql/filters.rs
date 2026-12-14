//! Static GraphQL filter input types shared by generated entity filters and resolvers.
//!
//! Generated entity filters embed these types for scalar columns: [`StringFilter`],
//! [`IntFilter`], [`Int64Filter`], [`DecimalFilter`], [`BoolFilter`], [`UuidFilter`],
//! [`BytesFilter`], [`EnumFilter`], [`DateFilter`] and [`SpatialFilter`]. [`SearchInput`] and
//! [`SearchMode`] carry full-text search arguments. Every operator that is set on one
//! filter is combined with `AND`; an operator left as `None` adds no predicate.
//!
//! Text, numeric and UUID operands reach SQL as bound parameters. Column names and SQL
//! fragments come from generated metadata, never from a client. Validated calendar-day
//! offsets are integers rendered into the backend's date expression.
//!
//! # Where the documentation lives
//!
//! `async-graphql` turns the doc comments on an `InputObject` or `Enum` type, its fields
//! and its variants into schema descriptions. Adding a doc comment to a type that
//! currently has none therefore changes every host's exported SDL and its reviewed schema
//! fingerprint. The types below keep their schema unchanged, so they carry a narrow
//! `#[allow(missing_docs)]` and are described here instead. Types that already had doc
//! comments keep them, because those comments are already part of the schema.
//!
//! ## Operator semantics
//!
//! | Type | Operators |
//! | --- | --- |
//! | [`SimilarityInput`] | `value`: the operand of [`StringFilter::similar`]. Despite the name, the current implementation is a case-insensitive substring match, not a similarity score. |
//! | [`StringFilter`] | `eq` / `ne`: SQL `=` / `!=` on the column; case sensitivity follows the column collation. `contains` / `starts_with` / `ends_with`: case-insensitive `LIKE` (`ILIKE` on PostgreSQL) with `%`, `_`, `[` and `\` in the operand escaped, so they match literally. `similar`: as [`SimilarityInput`]. `in_list`: an empty list matches no rows. `not_in`: an empty list adds no predicate. `is_null`: `true` selects `NULL`, `false` selects `NOT NULL`. Lists are limited to [`MAX_FILTER_LIST_OPERANDS`] operands and pattern operands to [`MAX_FILTER_PATTERN_LENGTH`] UTF-16 code units; see [`StringFilter::validate`]. |
//! | [`UuidFilter`] | `eq`, `ne`, `in_list`, `not_in`, `is_null` on a UUID column, with the list limit [`MAX_FILTER_LIST_OPERANDS`]. |
//! | [`BytesFilter`] | The same operators on raw bytes (each byte a GraphQL `Int` from 0 to 255). There are no ordering or pattern operators. |
//! | [`EnumFilter`] | The same operators on the values of one GraphQL enum, for `#[graphql_orm(enum_text)]` fields. |
//! | [`IntFilter`] | `eq`, `ne`, `lt`, `lte`, `gt`, `gte`, `in_list`, `not_in`, `is_null` with 32-bit signed operands. |
//! | [`BoolFilter`] | `eq`, `ne` and `is_null`. |
//! | [`DateRangeInput`] | Inclusive ISO-8601 `start` and `end` bounds for [`DateFilter::between`]. |
//! | [`RelativeDateInput`] | A signed calendar-day offset `days` from the start of today, between -[`MAX_RELATIVE_DAY_OFFSET`] and [`MAX_RELATIVE_DAY_OFFSET`]. |
//! | [`DateFilter`] | `eq`, `ne`, `lt`, `lte`, `gt`, `gte`: comparison with an ISO-8601 date or timestamp operand. `between`: inclusive, and `start` must not be after `end`. `is_null`. `in_past`, `in_future` and `is_today` apply only when `true` and compare with the database's current date. `recent_days` selects the given number of calendar dates ending with today and `within_days` the given number beginning with today, both from 1 to [`MAX_CALENDAR_DAY_SPAN`]. `gte_relative` selects values on or after the start of the day `days` away from today, and `lte_relative` values up to the end of that day. |
//!
//! Date filters that use the current date read the database clock when the query runs.
//! [`DateFilter::validate`] enforces the bounds above for filters built in Rust as well as
//! for GraphQL input.
//!
//! [`BoolFilter`]: crate::graphql::filters::BoolFilter
//! [`BytesFilter`]: crate::graphql::filters::BytesFilter
//! [`DateFilter::between`]: crate::graphql::filters::DateFilter::between
//! [`DateFilter::validate`]: crate::graphql::filters::DateFilter::validate
//! [`DateFilter`]: crate::graphql::filters::DateFilter
//! [`DateRangeInput`]: crate::graphql::filters::DateRangeInput
//! [`DecimalFilter`]: crate::graphql::filters::DecimalFilter
//! [`EnumFilter`]: crate::graphql::filters::EnumFilter
//! [`Int64Filter`]: crate::graphql::filters::Int64Filter
//! [`IntFilter`]: crate::graphql::filters::IntFilter
//! [`MAX_CALENDAR_DAY_SPAN`]: crate::graphql::filters::MAX_CALENDAR_DAY_SPAN
//! [`MAX_FILTER_LIST_OPERANDS`]: crate::graphql::filters::MAX_FILTER_LIST_OPERANDS
//! [`MAX_FILTER_PATTERN_LENGTH`]: crate::graphql::filters::MAX_FILTER_PATTERN_LENGTH
//! [`MAX_RELATIVE_DAY_OFFSET`]: crate::graphql::filters::MAX_RELATIVE_DAY_OFFSET
//! [`RelativeDateInput`]: crate::graphql::filters::RelativeDateInput
//! [`SearchInput`]: crate::graphql::filters::SearchInput
//! [`SearchMode`]: crate::graphql::filters::SearchMode
//! [`SimilarityInput`]: crate::graphql::filters::SimilarityInput
//! [`SpatialFilter`]: crate::graphql::filters::SpatialFilter
//! [`StringFilter::similar`]: crate::graphql::filters::StringFilter::similar
//! [`StringFilter::validate`]: crate::graphql::filters::StringFilter::validate
//! [`StringFilter`]: crate::graphql::filters::StringFilter
//! [`UuidFilter`]: crate::graphql::filters::UuidFilter

mod enum_filter;
pub use enum_filter::EnumFilter;

#[derive(async_graphql::InputObject, Clone, Debug, Default)]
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
    reason = "async-graphql turns doc comments on this input type and its fields into SDL descriptions, which would change reviewed schema output; the module documentation describes it instead"
)]
pub struct SimilarityInput {
    pub value: String,
}

#[derive(
    async_graphql::Enum,
    serde::Serialize,
    serde::Deserialize,
    Copy,
    Clone,
    Debug,
    Default,
    Eq,
    PartialEq,
)]
/// Full-text search query interpretation used by generated search resolvers.
pub enum SearchMode {
    /// Tokenize the query as plain words and require backend-default term matching.
    #[default]
    Plain,
    /// Treat the query as a phrase where the backend supports phrase search.
    Phrase,
    /// Use web-search style syntax where the backend supports it.
    Web,
    /// Match sanitized query tokens as prefixes.
    Prefix,
}

#[derive(async_graphql::InputObject, Clone, Debug)]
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
/// Input accepted by generated per-entity full-text search resolvers.
pub struct SearchInput {
    /// User-provided search text.
    pub query: String,
    /// Optional query mode. Defaults to [`SearchMode::Plain`].
    pub mode: Option<SearchMode>,
    /// Optional minimum relevance score applied before results are returned.
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "minscore"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "MINSCORE"))]
    pub min_score: Option<f64>,
}

#[derive(async_graphql::InputObject, Clone, Debug, Default)]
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
    reason = "async-graphql turns doc comments on this input type and its fields into SDL descriptions, which would change reviewed schema output; the module documentation describes it instead"
)]
pub struct UuidFilter {
    pub eq: Option<uuid::Uuid>,
    pub ne: Option<uuid::Uuid>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "inlist"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "INLIST"))]
    pub in_list: Option<Vec<uuid::Uuid>>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "notin"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "NOTIN"))]
    pub not_in: Option<Vec<uuid::Uuid>>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "isnull"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "ISNULL"))]
    pub is_null: Option<bool>,
}

/// Exact-match predicates for binary columns. Values remain raw bytes.
#[derive(async_graphql::InputObject, Clone, Debug, Default)]
#[allow(
    missing_docs,
    reason = "async-graphql turns doc comments on this input type and its fields into SDL descriptions, which would change reviewed schema output; the module documentation describes it instead"
)]
pub struct BytesFilter {
    pub eq: Option<Vec<u8>>,
    pub ne: Option<Vec<u8>>,
    pub in_list: Option<Vec<Vec<u8>>>,
    pub not_in: Option<Vec<Vec<u8>>>,
    pub is_null: Option<bool>,
}

#[derive(async_graphql::InputObject, Clone, Debug, Default)]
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
    reason = "async-graphql turns doc comments on this input type and its fields into SDL descriptions, which would change reviewed schema output; the module documentation describes it instead"
)]
pub struct StringFilter {
    pub eq: Option<String>,
    pub ne: Option<String>,
    pub contains: Option<String>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "startswith"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "STARTSWITH"))]
    pub starts_with: Option<String>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "endswith"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "ENDSWITH"))]
    pub ends_with: Option<String>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "inlist"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "INLIST"))]
    pub in_list: Option<Vec<String>>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "notin"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "NOTIN"))]
    pub not_in: Option<Vec<String>>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "isnull"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "ISNULL"))]
    pub is_null: Option<bool>,
    pub similar: Option<SimilarityInput>,
}

#[derive(async_graphql::InputObject, Clone, Debug, Default)]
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
/// Spatial predicate filter for GeoJSON geometry fields.
pub struct SpatialFilter {
    /// Topological equality predicate.
    pub equals: Option<async_graphql::Json<serde_json::Value>>,
    /// Topological disjoint predicate.
    pub disjoint: Option<async_graphql::Json<serde_json::Value>>,
    /// Topological intersection predicate.
    pub intersects: Option<async_graphql::Json<serde_json::Value>>,
    /// Topological touches predicate.
    pub touches: Option<async_graphql::Json<serde_json::Value>>,
    /// Topological crosses predicate.
    pub crosses: Option<async_graphql::Json<serde_json::Value>>,
    /// Topological within predicate.
    pub within: Option<async_graphql::Json<serde_json::Value>>,
    /// Topological contains predicate.
    pub contains: Option<async_graphql::Json<serde_json::Value>>,
    /// Topological overlaps predicate.
    pub overlaps: Option<async_graphql::Json<serde_json::Value>>,
    /// Null check. When set, no geometry value is bound for this predicate.
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "isnull"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "ISNULL"))]
    pub is_null: Option<bool>,
}

#[derive(async_graphql::InputObject, Clone, Debug, Default)]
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
    reason = "async-graphql turns doc comments on this input type and its fields into SDL descriptions, which would change reviewed schema output; the module documentation describes it instead"
)]
pub struct IntFilter {
    pub eq: Option<i32>,
    pub ne: Option<i32>,
    pub lt: Option<i32>,
    pub lte: Option<i32>,
    pub gt: Option<i32>,
    pub gte: Option<i32>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "inlist"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "INLIST"))]
    pub in_list: Option<Vec<i32>>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "notin"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "NOTIN"))]
    pub not_in: Option<Vec<i32>>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "isnull"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "ISNULL"))]
    pub is_null: Option<bool>,
}

/// Exact static signed-64 predicates. Rust operands stay `i64`; the GraphQL
/// `Signed64` scalar emits canonical decimal strings and accepts exact integer
/// literals or canonical decimal strings. Never pass a JavaScript Number through
/// a floating point conversion; SDKs should map this scalar to bigint/string.
#[derive(Clone, Debug, Default)]
pub struct Int64Filter {
    /// Equals.
    pub eq: Option<i64>,
    /// Does not equal.
    pub ne: Option<i64>,
    /// Less than.
    pub lt: Option<i64>,
    /// Less than or equal.
    pub lte: Option<i64>,
    /// Greater than.
    pub gt: Option<i64>,
    /// Greater than or equal.
    pub gte: Option<i64>,
    /// Matches any listed value. At most 256 operands; see [`Int64Filter::validate`].
    pub in_list: Option<Vec<i64>>,
    /// Matches none of the listed values. At most 256 operands; see [`Int64Filter::validate`].
    pub not_in: Option<Vec<i64>>,
    /// `true` selects `NULL` values and `false` selects non-`NULL` values.
    pub is_null: Option<bool>,
}

/// Exact wire representation for signed-64 static filter operands.
#[derive(Clone, Copy, Debug)]
pub struct Signed64(pub i64);

#[async_graphql::Scalar(name = "Signed64")]
impl async_graphql::ScalarType for Signed64 {
    fn parse(value: async_graphql::Value) -> async_graphql::InputValueResult<Self> {
        match value {
            async_graphql::Value::Number(number) => number.as_i64().map(Self).ok_or_else(|| {
                async_graphql::InputValueError::custom("signed64 integer out of range")
            }),
            async_graphql::Value::String(text) => text
                .parse::<i64>()
                .ok()
                .filter(|value| value.to_string() == text)
                .map(Self)
                .ok_or_else(|| {
                    async_graphql::InputValueError::custom("expected canonical signed64 integer")
                }),
            other => Err(async_graphql::InputValueError::expected_type(other)),
        }
    }

    fn to_value(&self) -> async_graphql::Value {
        async_graphql::Value::String(self.0.to_string())
    }
}

#[derive(async_graphql::InputObject, Clone, Debug, Default)]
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
#[graphql(name = "Int64Filter")]
struct Int64FilterWire {
    pub eq: Option<Signed64>,
    pub ne: Option<Signed64>,
    pub lt: Option<Signed64>,
    pub lte: Option<Signed64>,
    pub gt: Option<Signed64>,
    pub gte: Option<Signed64>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "inlist"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "INLIST"))]
    pub in_list: Option<Vec<Signed64>>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "notin"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "NOTIN"))]
    pub not_in: Option<Vec<Signed64>>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "isnull"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "ISNULL"))]
    pub is_null: Option<bool>,
}

impl async_graphql::InputType for Int64Filter {
    type RawValueType = Self;
    fn type_name() -> std::borrow::Cow<'static, str> {
        <Int64FilterWire as async_graphql::InputType>::type_name()
    }
    fn create_type_info(registry: &mut async_graphql::registry::Registry) -> String {
        <Int64FilterWire as async_graphql::InputType>::create_type_info(registry)
    }
    fn parse(value: Option<async_graphql::Value>) -> async_graphql::InputValueResult<Self> {
        // Inspect borrowed raw fields before derive clones fields or Vec decodes
        // elements. Non-list values retain GraphQL singleton-list coercion.
        if let Some(async_graphql::Value::Object(object)) = value.as_ref() {
            for operator in ["in_list", "not_in"] {
                let name = semantic_filter_name(operator, true);
                if let Some(async_graphql::Value::List(list)) = object.get(name.as_str())
                    && list.len() > 256
                {
                    return Err(async_graphql::InputValueError::custom(
                        "signed64 filter list exceeds 256 operands",
                    ));
                }
            }
        }
        let wire = <Int64FilterWire as async_graphql::InputType>::parse(value)
            .map_err(|error| error.propagate::<Self>())?;
        let filter = Self {
            eq: wire.eq.map(|value| value.0),
            ne: wire.ne.map(|value| value.0),
            lt: wire.lt.map(|value| value.0),
            lte: wire.lte.map(|value| value.0),
            gt: wire.gt.map(|value| value.0),
            gte: wire.gte.map(|value| value.0),
            in_list: wire
                .in_list
                .map(|values| values.into_iter().map(|value| value.0).collect()),
            not_in: wire
                .not_in
                .map(|values| values.into_iter().map(|value| value.0).collect()),
            is_null: wire.is_null,
        };
        filter
            .validate()
            .map_err(async_graphql::InputValueError::custom)?;
        Ok(filter)
    }
    fn to_value(&self) -> async_graphql::Value {
        let wire = Int64FilterWire {
            eq: self.eq.map(Signed64),
            ne: self.ne.map(Signed64),
            lt: self.lt.map(Signed64),
            lte: self.lte.map(Signed64),
            gt: self.gt.map(Signed64),
            gte: self.gte.map(Signed64),
            in_list: self
                .in_list
                .as_ref()
                .map(|values| values.iter().copied().map(Signed64).collect()),
            not_in: self
                .not_in
                .as_ref()
                .map(|values| values.iter().copied().map(Signed64).collect()),
            is_null: self.is_null,
        };
        async_graphql::InputType::to_value(&wire)
    }
    fn as_raw_value(&self) -> Option<&Self> {
        Some(self)
    }
}

impl Int64Filter {
    /// Bound each list before generated SQL or matching; applies to Rust callers too.
    pub fn validate(&self) -> crate::Result<()> {
        if self.in_list.as_ref().is_some_and(|v| v.len() > 256)
            || self.not_in.as_ref().is_some_and(|v| v.len() > 256)
        {
            return Err(crate::Error::Protocol(
                "signed64 filter list exceeds 256 operands".into(),
            ));
        }
        Ok(())
    }
}

/// Exact comparison predicates for a fixed-precision decimal column.
#[derive(async_graphql::InputObject, Clone, Debug, Default)]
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
pub struct DecimalFilter {
    /// Equals.
    pub eq: Option<rust_decimal::Decimal>,
    /// Does not equal.
    pub ne: Option<rust_decimal::Decimal>,
    /// Less than.
    pub lt: Option<rust_decimal::Decimal>,
    /// Less than or equal.
    pub lte: Option<rust_decimal::Decimal>,
    /// Greater than.
    pub gt: Option<rust_decimal::Decimal>,
    /// Greater than or equal.
    pub gte: Option<rust_decimal::Decimal>,
    /// Null predicate.
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "isnull"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "ISNULL"))]
    pub is_null: Option<bool>,
}

#[derive(async_graphql::InputObject, Clone, Debug, Default)]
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
    reason = "async-graphql turns doc comments on this input type and its fields into SDL descriptions, which would change reviewed schema output; the module documentation describes it instead"
)]
pub struct BoolFilter {
    pub eq: Option<bool>,
    pub ne: Option<bool>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "isnull"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "ISNULL"))]
    pub is_null: Option<bool>,
}

#[derive(async_graphql::InputObject, Clone, Debug, Default)]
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
    reason = "async-graphql turns doc comments on this input type and its fields into SDL descriptions, which would change reviewed schema output; the module documentation describes it instead"
)]
pub struct DateRangeInput {
    /// Inclusive ISO-8601 lower bound.
    pub start: String,
    /// Inclusive ISO-8601 upper bound.
    pub end: String,
}

/// Maximum positive calendar span accepted by `recentDays` and `withinDays`.
///
/// The 100-year ceiling is backend-neutral and remains within the supported
/// date range of SQLite, PostgreSQL, and SQL Server for contemporary clocks.
pub const MAX_CALENDAR_DAY_SPAN: i32 = 36_600;

/// Maximum absolute calendar offset accepted by relative-date predicates.
pub const MAX_RELATIVE_DAY_OFFSET: i32 = 36_600;

#[derive(async_graphql::InputObject, Clone, Debug, Default)]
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
    reason = "async-graphql turns doc comments on this input type and its fields into SDL descriptions, which would change reviewed schema output; the module documentation describes it instead"
)]
pub struct RelativeDateInput {
    /// Signed calendar-day offset from the start of today. The accepted range
    /// is -36,600 through 36,600 days.
    pub days: i32,
}

impl RelativeDateInput {
    /// Render this offset as a backend date expression.
    ///
    /// A negative `days` renders `days.abs()` calendar days before the current date and a
    /// non-negative `days` renders that many days after it. The current date is the
    /// backend's own: `date('now')` (UTC) on SQLite, `CURRENT_DATE` (session time zone)
    /// on PostgreSQL and `GETDATE()` (server local time) on SQL Server. The offset is an
    /// `i32` formatted as an integer, so no client text enters the SQL. This method does
    /// not apply [`MAX_RELATIVE_DAY_OFFSET`]; [`DateFilter::validate`] does.
    pub fn to_sql_expr(&self, backend: crate::graphql::orm::DatabaseBackend) -> String {
        let days = i64::from(self.days);
        if days < 0 {
            crate::graphql::orm::SqlDialect::days_ago_expr(&backend, days.abs())
        } else {
            crate::graphql::orm::SqlDialect::days_ahead_expr(&backend, days)
        }
    }
}

#[derive(async_graphql::InputObject, Clone, Debug, Default)]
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
    reason = "async-graphql turns doc comments on this input type and its fields into SDL descriptions, which would change reviewed schema output; the module documentation describes it instead"
)]
pub struct DateFilter {
    pub eq: Option<String>,
    pub ne: Option<String>,
    pub lt: Option<String>,
    pub lte: Option<String>,
    pub gt: Option<String>,
    pub gte: Option<String>,
    pub between: Option<DateRangeInput>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "isnull"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "ISNULL"))]
    pub is_null: Option<bool>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "inpast"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "INPAST"))]
    pub in_past: Option<bool>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "infuture"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "INFUTURE"))]
    pub in_future: Option<bool>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "istoday"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "ISTODAY"))]
    pub is_today: Option<bool>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "recentdays"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "RECENTDAYS"))]
    /// Positive number of calendar dates ending with today (maximum 36,600).
    #[graphql(validator(minimum = 1, maximum = 36600))]
    pub recent_days: Option<i32>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "withindays"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "WITHINDAYS"))]
    /// Positive number of calendar dates beginning with today (maximum 36,600).
    #[graphql(validator(minimum = 1, maximum = 36600))]
    pub within_days: Option<i32>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "gterelative"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "GTERELATIVE"))]
    pub gte_relative: Option<RelativeDateInput>,
    #[cfg_attr(graphql_orm_field_case = "lower", graphql(name = "lterelative"))]
    #[cfg_attr(graphql_orm_field_case = "upper", graphql(name = "LTERELATIVE"))]
    pub lte_relative: Option<RelativeDateInput>,
}

impl DateFilter {
    /// Whether this filter uses the database clock.
    #[doc(hidden)]
    pub fn has_calendar_predicate(&self) -> bool {
        self.in_past == Some(true)
            || self.in_future == Some(true)
            || self.is_today == Some(true)
            || self.recent_days.is_some()
            || self.within_days.is_some()
            || self.gte_relative.is_some()
            || self.lte_relative.is_some()
    }

    /// Validate bounds shared by GraphQL-decoded and programmatically built filters.
    pub fn validate(&self) -> crate::Result<()> {
        self.validate_inner(false)
    }

    /// Validate a generated PostgreSQL offset timestamp filter.
    #[cfg(all(feature = "postgres", feature = "time"))]
    #[doc(hidden)]
    pub fn validate_postgres_offset_datetime(&self) -> crate::Result<()> {
        self.validate_inner(true)
    }

    fn validate_inner(&self, use_session_time_zone: bool) -> crate::Result<()> {
        if let Some(days) = self.recent_days {
            validate_positive_calendar_span("recentDays", days)?;
        }
        if let Some(days) = self.within_days {
            validate_positive_calendar_span("withinDays", days)?;
        }
        if let Some(relative) = &self.gte_relative {
            validate_relative_offset("gteRelative", relative.days)?;
        }
        if let Some(relative) = &self.lte_relative {
            validate_relative_offset("lteRelative", relative.days)?;
        }
        if let Some(range) = &self.between {
            let (start, start_has_offset) = crate::temporal::parse_calendar(&range.start)
                .ok_or_else(|| {
                    invalid_date_filter("between.start must be an ISO-8601 date or timestamp")
                })?;
            let (end, end_has_offset) =
                crate::temporal::parse_calendar(&range.end).ok_or_else(|| {
                    invalid_date_filter("between.end must be an ISO-8601 date or timestamp")
                })?;
            // PostgreSQL resolves local bounds in the executing session's time zone,
            // including DST transitions. BETWEEN compares the resolved instants.
            if (!use_session_time_zone || (start_has_offset && end_has_offset))
                && start.ordering_key() > end.ordering_key()
            {
                return Err(invalid_date_filter(
                    "between.start must not be after between.end",
                ));
            }
        }
        Ok(())
    }

    /// Render this filter for macro-generated SQL.
    ///
    /// This method is public only because procedural-macro expansion occurs in
    /// the consuming crate. The column expression is fixed generated metadata;
    /// GraphQL clients cannot supply SQL or identifiers.
    #[doc(hidden)]
    pub fn render_sql(
        &self,
        backend: crate::graphql::orm::DatabaseBackend,
        column: &str,
        start_index: usize,
    ) -> crate::Result<(Vec<String>, Vec<crate::graphql::orm::SqlValue>)> {
        self.render_sql_inner(backend, column, start_index, true, false)
    }

    /// Render only clock-independent predicates for a residual in-memory path.
    #[doc(hidden)]
    pub fn render_sql_prefilter(
        &self,
        backend: crate::graphql::orm::DatabaseBackend,
        column: &str,
        start_index: usize,
    ) -> crate::Result<(Vec<String>, Vec<crate::graphql::orm::SqlValue>)> {
        self.render_sql_inner(backend, column, start_index, false, false)
    }

    /// Render for a generated PostgreSQL offset timestamp column.
    #[cfg(all(feature = "postgres", feature = "time"))]
    #[doc(hidden)]
    pub fn render_postgres_offset_datetime_sql(
        &self,
        column: &str,
        start_index: usize,
        include_calendar: bool,
    ) -> crate::Result<(Vec<String>, Vec<crate::graphql::orm::SqlValue>)> {
        self.render_sql_inner(
            crate::graphql::orm::DatabaseBackend::Postgres,
            column,
            start_index,
            include_calendar,
            true,
        )
    }

    fn render_sql_inner(
        &self,
        backend: crate::graphql::orm::DatabaseBackend,
        column: &str,
        start_index: usize,
        include_calendar: bool,
        cast_timestamptz: bool,
    ) -> crate::Result<(Vec<String>, Vec<crate::graphql::orm::SqlValue>)> {
        use crate::graphql::orm::{SqlDialect, SqlValue};

        self.validate_inner(cast_timestamptz)?;
        let mut conditions = Vec::new();
        let mut values = Vec::new();
        let operand = |index| {
            let placeholder = backend.placeholder(index);
            if cast_timestamptz {
                format!("CAST({placeholder} AS TIMESTAMPTZ)")
            } else {
                placeholder
            }
        };
        for (value, operator) in [
            (&self.eq, "="),
            (&self.ne, "!="),
            (&self.lt, "<"),
            (&self.lte, "<="),
            (&self.gt, ">"),
            (&self.gte, ">="),
        ] {
            if let Some(value) = value {
                let placeholder = operand(start_index + values.len());
                conditions.push(format!("{column} {operator} {placeholder}"));
                values.push(SqlValue::temporal_text(value.clone()));
            }
        }
        if let Some(range) = &self.between {
            let start_placeholder = operand(start_index + values.len());
            let end_placeholder = operand(start_index + values.len() + 1);
            conditions.push(format!(
                "{column} BETWEEN {start_placeholder} AND {end_placeholder}"
            ));
            values.push(SqlValue::temporal_text(range.start.clone()));
            values.push(SqlValue::temporal_text(range.end.clone()));
        }
        if let Some(is_null) = self.is_null {
            conditions.push(format!(
                "{column} IS {}NULL",
                if is_null { "" } else { "NOT " }
            ));
        }

        if include_calendar {
            let today = backend.current_date_expr();
            let tomorrow = backend.days_ahead_expr(1);
            if self.in_past == Some(true) {
                conditions.push(format!("{column} < {today}"));
            }
            if self.in_future == Some(true) {
                conditions.push(format!("{column} >= {tomorrow}"));
            }
            if self.is_today == Some(true) {
                conditions.push(format!("{column} >= {today} AND {column} < {tomorrow}"));
            }
            if let Some(days) = self.recent_days {
                let lower = backend.days_ago_expr(i64::from(days - 1));
                conditions.push(format!("{column} >= {lower} AND {column} < {tomorrow}"));
            }
            if let Some(days) = self.within_days {
                let upper = backend.days_ahead_expr(i64::from(days));
                conditions.push(format!("{column} >= {today} AND {column} < {upper}"));
            }
            if let Some(relative) = &self.gte_relative {
                conditions.push(format!("{column} >= {}", relative.to_sql_expr(backend)));
            }
            if let Some(relative) = &self.lte_relative {
                let exclusive_offset = i64::from(relative.days) + 1;
                conditions.push(format!(
                    "{column} < {}",
                    relative_day_expr(backend, exclusive_offset)
                ));
            }
        }

        Ok((conditions, values))
    }
}

/// The most operands one `inList` or `notIn` list of a static `String`, `Int`,
/// `UUID` or `Bytes` filter accepts.
///
/// Every operand is one bound parameter, and SQL Server accepts 2,100
/// parameters in a statement, so a list of this size leaves room for the rest
/// of the statement on every backend. [`Int64Filter`] keeps its own limit of
/// 256.
pub const MAX_FILTER_LIST_OPERANDS: usize = 1_000;

/// The most UTF-16 code units a `contains`, `startsWith`, `endsWith` or
/// `similar` operand of a [`StringFilter`] accepts.
///
/// These operands become `LIKE` patterns. SQL Server limits a pattern to
/// 8,000 bytes (4,000 characters), and escaping can double an operand's
/// length, so this limit keeps every escaped pattern valid on every backend.
pub const MAX_FILTER_PATTERN_LENGTH: usize = 1_000;

fn invalid_filter_operands(message: String) -> sqlx::Error {
    crate::graphql::errors::sqlx_error_from_public(
        crate::graphql::errors::OrmPublicError::new(
            crate::graphql::errors::OrmErrorCode::InvalidInput,
        )
        .with_internal(message),
    )
}

/// Refuse an `inList` or `notIn` list above [`MAX_FILTER_LIST_OPERANDS`].
fn validate_filter_lists<A, B>(
    in_list: Option<&Vec<A>>,
    not_in: Option<&Vec<B>>,
) -> crate::Result<()> {
    let longest = in_list.map_or(0, Vec::len).max(not_in.map_or(0, Vec::len));
    if longest > MAX_FILTER_LIST_OPERANDS {
        return Err(invalid_filter_operands(format!(
            "filter list has {longest} operands; the maximum is {MAX_FILTER_LIST_OPERANDS}"
        )));
    }
    Ok(())
}

impl StringFilter {
    /// Bound the lists and pattern operands before SQL is generated; applies
    /// to GraphQL input and to filters built in Rust.
    ///
    /// # Errors
    ///
    /// `INVALID_INPUT` when `in_list` or `not_in` holds more than
    /// [`MAX_FILTER_LIST_OPERANDS`] operands, or a pattern operand is longer
    /// than [`MAX_FILTER_PATTERN_LENGTH`].
    pub fn validate(&self) -> crate::Result<()> {
        validate_filter_lists(self.in_list.as_ref(), self.not_in.as_ref())?;
        let patterns = [
            self.contains.as_deref(),
            self.starts_with.as_deref(),
            self.ends_with.as_deref(),
            self.similar.as_ref().map(|similar| similar.value.as_str()),
        ];
        for pattern in patterns.into_iter().flatten() {
            // Byte length bounds the UTF-16 length, so a short operand is
            // admitted without being counted.
            if pattern.len() > MAX_FILTER_PATTERN_LENGTH
                && pattern.encode_utf16().count() > MAX_FILTER_PATTERN_LENGTH
            {
                return Err(invalid_filter_operands(format!(
                    "filter pattern operand is longer than {MAX_FILTER_PATTERN_LENGTH} UTF-16 code units"
                )));
            }
        }
        Ok(())
    }
}

impl IntFilter {
    /// Bound each list before SQL is generated; applies to GraphQL input and
    /// to filters built in Rust.
    ///
    /// # Errors
    ///
    /// `INVALID_INPUT` when `in_list` or `not_in` holds more than
    /// [`MAX_FILTER_LIST_OPERANDS`] operands.
    pub fn validate(&self) -> crate::Result<()> {
        validate_filter_lists(self.in_list.as_ref(), self.not_in.as_ref())
    }
}

impl UuidFilter {
    /// Bound each list before SQL is generated; applies to GraphQL input and
    /// to filters built in Rust.
    ///
    /// # Errors
    ///
    /// `INVALID_INPUT` when `in_list` or `not_in` holds more than
    /// [`MAX_FILTER_LIST_OPERANDS`] operands.
    pub fn validate(&self) -> crate::Result<()> {
        validate_filter_lists(self.in_list.as_ref(), self.not_in.as_ref())
    }
}

impl BytesFilter {
    /// Bound each list before SQL is generated; applies to GraphQL input and
    /// to filters built in Rust.
    ///
    /// # Errors
    ///
    /// `INVALID_INPUT` when `in_list` or `not_in` holds more than
    /// [`MAX_FILTER_LIST_OPERANDS`] operands.
    pub fn validate(&self) -> crate::Result<()> {
        validate_filter_lists(self.in_list.as_ref(), self.not_in.as_ref())
    }
}

fn validate_positive_calendar_span(name: &str, days: i32) -> crate::Result<()> {
    if !(1..=MAX_CALENDAR_DAY_SPAN).contains(&days) {
        return Err(invalid_date_filter(format!(
            "{name} must be between 1 and {MAX_CALENDAR_DAY_SPAN} days"
        )));
    }
    Ok(())
}

fn validate_relative_offset(name: &str, days: i32) -> crate::Result<()> {
    if !(-MAX_RELATIVE_DAY_OFFSET..=MAX_RELATIVE_DAY_OFFSET).contains(&days) {
        return Err(invalid_date_filter(format!(
            "{name}.days must be between -{MAX_RELATIVE_DAY_OFFSET} and {MAX_RELATIVE_DAY_OFFSET}"
        )));
    }
    Ok(())
}

fn invalid_date_filter(message: impl Into<String>) -> sqlx::Error {
    crate::graphql::errors::sqlx_error_from_public(
        crate::graphql::errors::OrmPublicError::new(
            crate::graphql::errors::OrmErrorCode::InvalidInput,
        )
        .with_internal(message.into()),
    )
}

fn relative_day_expr(backend: crate::graphql::orm::DatabaseBackend, days: i64) -> String {
    use crate::graphql::orm::SqlDialect;

    if days < 0 {
        backend.days_ago_expr(days.unsigned_abs() as i64)
    } else {
        backend.days_ahead_expr(days)
    }
}

// These declarations belong to the existing filter implementations. SDL only
// checks them; it never supplies operator authority or untyped record inputs.
fn semantic_filter_name(snake: &str, renamed: bool) -> String {
    use convert_case::{Case, Casing};
    if renamed {
        if cfg!(graphql_orm_field_case = "pascal") {
            return snake.to_case(Case::Pascal);
        }
        if cfg!(graphql_orm_field_case = "snake") {
            return snake.to_owned();
        }
        if cfg!(graphql_orm_field_case = "screaming_snake") {
            return snake.to_ascii_uppercase();
        }
        if cfg!(graphql_orm_field_case = "lower") {
            return snake.replace('_', "");
        }
        if cfg!(graphql_orm_field_case = "upper") {
            return snake.replace('_', "").to_ascii_uppercase();
        }
    }
    snake.to_case(Case::Camel)
}

fn semantic_filter_optional(
    mut ty: crate::graphql::orm::GraphqlSemanticTypeRef,
) -> crate::graphql::orm::GraphqlSemanticTypeRef {
    use crate::graphql::orm::GraphqlSemanticTypeRef;
    match &mut ty {
        GraphqlSemanticTypeRef::Named { nullable, .. }
        | GraphqlSemanticTypeRef::List { nullable, .. } => *nullable = true,
    }
    ty
}

fn semantic_filter_scalar(
    name: &str,
    nullable: bool,
) -> crate::graphql::orm::GraphqlSemanticTypeRef {
    crate::graphql::orm::GraphqlSemanticTypeRef::named(
        name,
        crate::graphql::orm::GraphqlSemanticTypeKind::Scalar,
        nullable,
    )
}

fn semantic_filter_object<T: async_graphql::InputType>(
    fields: &[(&str, &str)],
) -> crate::graphql::orm::GraphqlSemanticFilterOperandObject {
    use crate::graphql::orm::*;
    GraphqlSemanticFilterOperandObject {
        graphql_name: T::type_name().into_owned(),
        fields: fields
            .iter()
            .map(|(name, ty)| GraphqlSemanticArgumentDescriptor {
                graphql_name: semantic_filter_name(name, true),
                description: "Typed filter operand.".to_owned(),
                type_ref: parse_graphql_type(ty).expect("built-in operand type"),
            })
            .collect(),
    }
}

fn semantic_filter_contract<T: async_graphql::InputType>(
    value_type: crate::graphql::orm::GraphqlSemanticTypeRef,
    members: Vec<(
        crate::graphql::orm::GraphqlSemanticFilterOperator,
        &str,
        crate::graphql::orm::GraphqlSemanticTypeRef,
    )>,
    objects: Vec<crate::graphql::orm::GraphqlSemanticFilterOperandObject>,
    renamed: bool,
) -> crate::graphql::orm::GraphqlSemanticFilterInputMetadata {
    use crate::graphql::orm::*;
    GraphqlSemanticFilterInputMetadata::new(
        GraphqlSemanticTypeRef::named(
            T::type_name().into_owned(),
            GraphqlSemanticTypeKind::Object,
            true,
        ),
        value_type,
        members
            .into_iter()
            .map(
                |(operator, name, operand_type)| GraphqlSemanticFilterInputOperator {
                    graphql_name: semantic_filter_name(name, renamed),
                    operator,
                    operand_type,
                },
            )
            .collect(),
        objects,
    )
    .expect("built-in canonical filter contract")
}

impl StringFilter {
    /// Declares this implementation's exact canonical operator input contract.
    ///
    /// Generated metadata uses this declaration; it grants no resolver authority.
    pub fn graphql_semantic_filter_input() -> crate::graphql::orm::GraphqlSemanticFilterInputMetadata
    {
        use crate::graphql::orm::{
            GraphqlSemanticFilterOperator::*, GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
        };
        let value = semantic_filter_scalar("String", false);
        semantic_filter_contract::<Self>(
            value.clone(),
            vec![
                (Equal, "eq", semantic_filter_optional(value.clone())),
                (NotEqual, "ne", semantic_filter_optional(value.clone())),
                (
                    Contains,
                    "contains",
                    semantic_filter_optional(value.clone()),
                ),
                (
                    StartsWith,
                    "starts_with",
                    semantic_filter_optional(value.clone()),
                ),
                (
                    EndsWith,
                    "ends_with",
                    semantic_filter_optional(value.clone()),
                ),
                (
                    In,
                    "in_list",
                    GraphqlSemanticTypeRef::list(true, None, value.clone()),
                ),
                (
                    NotIn,
                    "not_in",
                    GraphqlSemanticTypeRef::list(true, None, value.clone()),
                ),
                (IsNull, "is_null", semantic_filter_scalar("Boolean", true)),
                (
                    Similar,
                    "similar",
                    GraphqlSemanticTypeRef::named(
                        <SimilarityInput as async_graphql::InputType>::type_name().into_owned(),
                        GraphqlSemanticTypeKind::Object,
                        true,
                    ),
                ),
            ],
            vec![semantic_filter_object::<SimilarityInput>(&[(
                "value", "String!",
            )])],
            true,
        )
    }
}

impl UuidFilter {
    /// Declares this implementation's exact canonical operator input contract.
    ///
    /// Generated metadata uses this declaration; it grants no resolver authority.
    pub fn graphql_semantic_filter_input() -> crate::graphql::orm::GraphqlSemanticFilterInputMetadata
    {
        use crate::graphql::orm::{GraphqlSemanticFilterOperator::*, GraphqlSemanticTypeRef};
        let value = semantic_filter_scalar("UUID", false);
        semantic_filter_contract::<Self>(
            value.clone(),
            vec![
                (Equal, "eq", semantic_filter_optional(value.clone())),
                (NotEqual, "ne", semantic_filter_optional(value.clone())),
                (
                    In,
                    "in_list",
                    GraphqlSemanticTypeRef::list(true, None, value.clone()),
                ),
                (
                    NotIn,
                    "not_in",
                    GraphqlSemanticTypeRef::list(true, None, value.clone()),
                ),
                (IsNull, "is_null", semantic_filter_scalar("Boolean", true)),
            ],
            vec![],
            true,
        )
    }
}

impl IntFilter {
    /// Declares this implementation's exact canonical operator input contract.
    ///
    /// Generated metadata uses this declaration; it grants no resolver authority.
    pub fn graphql_semantic_filter_input() -> crate::graphql::orm::GraphqlSemanticFilterInputMetadata
    {
        use crate::graphql::orm::{GraphqlSemanticFilterOperator::*, GraphqlSemanticTypeRef};
        let value = semantic_filter_scalar("Int", false);
        semantic_filter_contract::<Self>(
            value.clone(),
            vec![
                (Equal, "eq", semantic_filter_optional(value.clone())),
                (NotEqual, "ne", semantic_filter_optional(value.clone())),
                (LessThan, "lt", semantic_filter_optional(value.clone())),
                (
                    LessThanOrEqual,
                    "lte",
                    semantic_filter_optional(value.clone()),
                ),
                (GreaterThan, "gt", semantic_filter_optional(value.clone())),
                (
                    GreaterThanOrEqual,
                    "gte",
                    semantic_filter_optional(value.clone()),
                ),
                (
                    In,
                    "in_list",
                    GraphqlSemanticTypeRef::list(true, None, value.clone()),
                ),
                (
                    NotIn,
                    "not_in",
                    GraphqlSemanticTypeRef::list(true, None, value.clone()),
                ),
                (IsNull, "is_null", semantic_filter_scalar("Boolean", true)),
            ],
            vec![],
            true,
        )
    }
}

impl Int64Filter {
    /// Declares this implementation's exact canonical operator input contract.
    ///
    /// Generated metadata uses this declaration; it grants no resolver authority.
    pub fn graphql_semantic_filter_input() -> crate::graphql::orm::GraphqlSemanticFilterInputMetadata
    {
        use crate::graphql::orm::{GraphqlSemanticFilterOperator::*, GraphqlSemanticTypeRef};
        let value = semantic_filter_scalar("Signed64", false);
        semantic_filter_contract::<Self>(
            value.clone(),
            vec![
                (Equal, "eq", semantic_filter_optional(value.clone())),
                (NotEqual, "ne", semantic_filter_optional(value.clone())),
                (LessThan, "lt", semantic_filter_optional(value.clone())),
                (
                    LessThanOrEqual,
                    "lte",
                    semantic_filter_optional(value.clone()),
                ),
                (GreaterThan, "gt", semantic_filter_optional(value.clone())),
                (
                    GreaterThanOrEqual,
                    "gte",
                    semantic_filter_optional(value.clone()),
                ),
                (
                    In,
                    "in_list",
                    GraphqlSemanticTypeRef::list(true, None, value.clone()),
                ),
                (
                    NotIn,
                    "not_in",
                    GraphqlSemanticTypeRef::list(true, None, value.clone()),
                ),
                (IsNull, "is_null", semantic_filter_scalar("Boolean", true)),
            ],
            vec![],
            true,
        )
    }
}

impl DecimalFilter {
    /// Declares this implementation's exact canonical operator input contract.
    ///
    /// Generated metadata uses this declaration; it grants no resolver authority.
    pub fn graphql_semantic_filter_input() -> crate::graphql::orm::GraphqlSemanticFilterInputMetadata
    {
        use crate::graphql::orm::GraphqlSemanticFilterOperator::*;
        let value = semantic_filter_scalar("Decimal", false);
        semantic_filter_contract::<Self>(
            value.clone(),
            vec![
                (Equal, "eq", semantic_filter_optional(value.clone())),
                (NotEqual, "ne", semantic_filter_optional(value.clone())),
                (LessThan, "lt", semantic_filter_optional(value.clone())),
                (
                    LessThanOrEqual,
                    "lte",
                    semantic_filter_optional(value.clone()),
                ),
                (GreaterThan, "gt", semantic_filter_optional(value.clone())),
                (
                    GreaterThanOrEqual,
                    "gte",
                    semantic_filter_optional(value.clone()),
                ),
                (IsNull, "is_null", semantic_filter_scalar("Boolean", true)),
            ],
            vec![],
            true,
        )
    }
}

impl BoolFilter {
    /// Declares this implementation's exact canonical operator input contract.
    ///
    /// Generated metadata uses this declaration; it grants no resolver authority.
    pub fn graphql_semantic_filter_input() -> crate::graphql::orm::GraphqlSemanticFilterInputMetadata
    {
        use crate::graphql::orm::GraphqlSemanticFilterOperator::*;
        let value = semantic_filter_scalar("Boolean", false);
        semantic_filter_contract::<Self>(
            value.clone(),
            vec![
                (Equal, "eq", semantic_filter_optional(value.clone())),
                (NotEqual, "ne", semantic_filter_optional(value.clone())),
                (IsNull, "is_null", semantic_filter_scalar("Boolean", true)),
            ],
            vec![],
            true,
        )
    }
}

impl BytesFilter {
    /// Declares this implementation's exact canonical operator input contract.
    ///
    /// Generated metadata uses this declaration; it grants no resolver authority.
    pub fn graphql_semantic_filter_input() -> crate::graphql::orm::GraphqlSemanticFilterInputMetadata
    {
        use crate::graphql::orm::{GraphqlSemanticFilterOperator::*, GraphqlSemanticTypeRef};
        let value = crate::graphql::orm::parse_graphql_type("[Int!]!").expect("byte-list type");
        semantic_filter_contract::<Self>(
            value.clone(),
            vec![
                (Equal, "eq", semantic_filter_optional(value.clone())),
                (NotEqual, "ne", semantic_filter_optional(value.clone())),
                (
                    In,
                    "in_list",
                    GraphqlSemanticTypeRef::list(true, None, value.clone()),
                ),
                (
                    NotIn,
                    "not_in",
                    GraphqlSemanticTypeRef::list(true, None, value.clone()),
                ),
                (IsNull, "is_null", semantic_filter_scalar("Boolean", true)),
            ],
            vec![],
            false,
        )
    }
}

impl DateFilter {
    /// Declares this implementation's exact canonical operator input contract.
    ///
    /// Generated metadata uses this declaration; it grants no resolver authority.
    pub fn graphql_semantic_filter_input() -> crate::graphql::orm::GraphqlSemanticFilterInputMetadata
    {
        use crate::graphql::orm::{
            GraphqlSemanticFilterOperator::*, GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
        };
        let value = semantic_filter_scalar("String", false);
        semantic_filter_contract::<Self>(
            value.clone(),
            vec![
                (Equal, "eq", semantic_filter_optional(value.clone())),
                (NotEqual, "ne", semantic_filter_optional(value.clone())),
                (LessThan, "lt", semantic_filter_optional(value.clone())),
                (
                    LessThanOrEqual,
                    "lte",
                    semantic_filter_optional(value.clone()),
                ),
                (GreaterThan, "gt", semantic_filter_optional(value.clone())),
                (
                    GreaterThanOrEqual,
                    "gte",
                    semantic_filter_optional(value.clone()),
                ),
                (
                    Between,
                    "between",
                    GraphqlSemanticTypeRef::named(
                        <DateRangeInput as async_graphql::InputType>::type_name().into_owned(),
                        GraphqlSemanticTypeKind::Object,
                        true,
                    ),
                ),
                (IsNull, "is_null", semantic_filter_scalar("Boolean", true)),
                (InPast, "in_past", semantic_filter_scalar("Boolean", true)),
                (
                    InFuture,
                    "in_future",
                    semantic_filter_scalar("Boolean", true),
                ),
                (IsToday, "is_today", semantic_filter_scalar("Boolean", true)),
                (
                    RecentDays,
                    "recent_days",
                    semantic_filter_scalar("Int", true),
                ),
                (
                    WithinDays,
                    "within_days",
                    semantic_filter_scalar("Int", true),
                ),
                (
                    GteRelative,
                    "gte_relative",
                    GraphqlSemanticTypeRef::named(
                        <RelativeDateInput as async_graphql::InputType>::type_name().into_owned(),
                        GraphqlSemanticTypeKind::Object,
                        true,
                    ),
                ),
                (
                    LteRelative,
                    "lte_relative",
                    GraphqlSemanticTypeRef::named(
                        <RelativeDateInput as async_graphql::InputType>::type_name().into_owned(),
                        GraphqlSemanticTypeKind::Object,
                        true,
                    ),
                ),
            ],
            vec![
                semantic_filter_object::<DateRangeInput>(&[
                    ("start", "String!"),
                    ("end", "String!"),
                ]),
                semantic_filter_object::<RelativeDateInput>(&[("days", "Int!")]),
            ],
            true,
        )
    }
}

impl SpatialFilter {
    /// Declares this implementation's exact canonical operator input contract.
    ///
    /// Generated metadata uses this declaration; it grants no resolver authority.
    pub fn graphql_semantic_filter_input() -> crate::graphql::orm::GraphqlSemanticFilterInputMetadata
    {
        use crate::graphql::orm::GraphqlSemanticFilterOperator::*;
        let value = semantic_filter_scalar("JSON", false);
        semantic_filter_contract::<Self>(
            value.clone(),
            vec![
                (
                    SpatialEquals,
                    "equals",
                    semantic_filter_optional(value.clone()),
                ),
                (
                    SpatialDisjoint,
                    "disjoint",
                    semantic_filter_optional(value.clone()),
                ),
                (
                    SpatialIntersects,
                    "intersects",
                    semantic_filter_optional(value.clone()),
                ),
                (
                    SpatialTouches,
                    "touches",
                    semantic_filter_optional(value.clone()),
                ),
                (
                    SpatialCrosses,
                    "crosses",
                    semantic_filter_optional(value.clone()),
                ),
                (
                    SpatialWithin,
                    "within",
                    semantic_filter_optional(value.clone()),
                ),
                (
                    SpatialContains,
                    "contains",
                    semantic_filter_optional(value.clone()),
                ),
                (
                    SpatialOverlaps,
                    "overlaps",
                    semantic_filter_optional(value.clone()),
                ),
                (IsNull, "is_null", semantic_filter_scalar("Boolean", true)),
            ],
            vec![],
            true,
        )
    }
}
