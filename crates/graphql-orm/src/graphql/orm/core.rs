use super::dialect::DatabaseBackend;
use super::query::{
    ChangeAction, DatabaseEntity, DatabaseSchema, DatabaseSearchSchema, EntityRelations,
};
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
use super::query::{DatabaseFilter, DatabaseOrderBy, Entity, EntityQuery, FromSqlRow};
use super::{DefaultBackend, OrmBackend};
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
use super::{DefaultWriteBackend, WriteBackend};
use crate::graphql::auth::{AuthExt, AuthSubject};
use crate::temporal::{CalendarDate, CivilDateTime};
use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

static QUERY_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Runtime SQL bind value used by generated queries and mutation helpers.
///
/// The typed `*Null` variants let generated code preserve the intended
/// database type for nullable fields when a backend requires typed null binds.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum SqlValue {
    /// Text value.
    String(String),
    /// Typed null for text-like values.
    StringNull,
    /// Date or timestamp with a legacy text representation.
    Temporal(TemporalValue),
    /// Typed null for an opted-in offset timestamp field.
    #[cfg(feature = "time")]
    #[doc(hidden)]
    OffsetDateTimeNull,
    /// Binary value.
    Bytes(Vec<u8>),
    /// Typed null for binary values.
    BytesNull,
    /// JSON value.
    Json(serde_json::Value),
    /// Typed null for JSON values.
    JsonNull,
    /// UUID value.
    Uuid(uuid::Uuid),
    /// Typed null for UUID values.
    UuidNull,
    /// Integer value represented as `i64`.
    Int(i64),
    /// Typed null for integer values.
    IntNull,
    /// Floating point value represented as `f64`.
    Float(f64),
    /// Typed null for floating point values.
    FloatNull,
    /// Exact fixed-precision decimal value with its validated storage definition.
    Decimal(DecimalValue),
    /// Typed null for an exact fixed-precision decimal column.
    DecimalNull(DecimalDef),
    /// Boolean value.
    Bool(bool),
    /// Typed null for boolean values.
    BoolNull,
    /// Scalar with an explicitly declared SQL Server parameter type.
    #[doc(hidden)]
    MssqlTyped(MssqlTypedValue),
    /// Compatibility null that binds as text, including on PostgreSQL and SQL Server.
    ///
    /// Use the variant that matches the destination type when it is known, such
    /// as [`Self::UuidNull`] for a UUID or [`Self::BytesNull`] for binary data.
    Null,
}

/// A scalar together with its declared SQL Server type.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq)]
pub struct MssqlTypedValue {
    value: Box<SqlValue>,
    parameter_type: MssqlParameterType,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MssqlParameterType {
    Int,
    SmallInt,
    TinyInt,
    UnsignedOverflow,
    #[cfg(feature = "mssql")]
    Temporal(MssqlTemporalType),
    #[cfg(feature = "mssql")]
    TemporalText,
}

#[cfg(feature = "mssql")]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MssqlTemporalType {
    Date,
    DateTime(Option<u8>),
    DateTimeOffset(Option<u8>),
    Time(Option<u8>),
    LegacyDateTime,
    SmallDateTime,
}

#[cfg(feature = "mssql")]
impl MssqlTemporalType {
    pub(crate) fn from_column_type(sql_type: &str) -> Option<Self> {
        let (base, scale) = sql_type
            .split_once('(')
            .map_or((sql_type, None), |(base, scale)| {
                (
                    base,
                    scale
                        .strip_suffix(')')
                        .and_then(|scale| scale.parse::<u8>().ok())
                        .filter(|scale| *scale <= 7),
                )
            });
        match base {
            "DATE" => Some(Self::Date),
            "DATETIME" => Some(Self::LegacyDateTime),
            "SMALLDATETIME" => Some(Self::SmallDateTime),
            "DATETIME2" => Some(Self::DateTime(scale)),
            "DATETIMEOFFSET" => Some(Self::DateTimeOffset(scale)),
            "TIME" => Some(Self::Time(scale)),
            _ => None,
        }
    }
}

impl MssqlTypedValue {
    pub(crate) fn value(&self) -> &SqlValue {
        &self.value
    }

    #[cfg(feature = "mssql")]
    pub(crate) fn parameter_type(&self) -> MssqlParameterType {
        self.parameter_type
    }
}

impl SqlValue {
    /// Check generated temporal inputs before a statement or mutation hook runs.
    #[cfg(feature = "mssql")]
    #[doc(hidden)]
    pub fn validate_mssql_temporal(text: &str, sql_type: &str, field: &str) -> crate::Result<()> {
        crate::db::mssql::validate_temporal_write(text, sql_type, field)
    }

    /// Carry a canonical SQL Server integer declaration into the driver binder.
    #[doc(hidden)]
    pub fn with_mssql_type(self, sql_type: &str) -> Self {
        let parameter_type = match &self {
            Self::Int(_) | Self::IntNull => match sql_type {
                "INT" => Some(MssqlParameterType::Int),
                "SMALLINT" => Some(MssqlParameterType::SmallInt),
                "TINYINT" => Some(MssqlParameterType::TinyInt),
                _ => None,
            },
            _ => None,
        };
        match parameter_type {
            Some(parameter_type) => Self::MssqlTyped(MssqlTypedValue {
                value: Box::new(self),
                parameter_type,
            }),
            None => self,
        }
    }

    /// Apply a physical SQL Server column declaration to a write or row identity.
    #[cfg(feature = "mssql")]
    #[doc(hidden)]
    pub fn with_mssql_write_type(self, sql_type: &str) -> Self {
        use MssqlParameterType::{Temporal, TemporalText};

        let parameter_type = match MssqlTemporalType::from_column_type(sql_type) {
            Some(kind) => Temporal(kind),
            None if matches!(&self, Self::Temporal(_))
                && matches!(
                    sql_type.split('(').next().unwrap_or_default(),
                    "CHAR" | "NCHAR" | "VARCHAR" | "NVARCHAR" | "TEXT" | "NTEXT"
                ) =>
            {
                TemporalText
            }
            None => return self.with_mssql_type(sql_type),
        };
        Self::MssqlTyped(MssqlTypedValue {
            value: Box::new(self),
            parameter_type,
        })
    }

    /// Convert an unsigned SQL Server operand without wrapping through BIGINT.
    ///
    /// Preserve an out-of-range value until the fallible SQL bind boundary, so
    /// infallible generated key builders can carry the refusal to the caller.
    #[doc(hidden)]
    pub fn mssql_unsigned(value: u64, sql_type: &str) -> Self {
        if value <= Self::mssql_unsigned_max(sql_type) {
            Self::Int(value as i64)
        } else {
            Self::MssqlTyped(MssqlTypedValue {
                value: Box::new(Self::String(value.to_string())),
                parameter_type: MssqlParameterType::UnsignedOverflow,
            })
        }
    }

    /// Validate a generated SQL Server unsigned input before selecting write targets.
    #[doc(hidden)]
    pub fn validate_mssql_unsigned(value: u64, sql_type: &str) -> crate::Result<()> {
        if value <= Self::mssql_unsigned_max(sql_type) {
            return Ok(());
        }
        Err(Self::mssql_unsigned_overflow())
    }

    fn mssql_unsigned_max(sql_type: &str) -> u64 {
        match sql_type {
            "TINYINT" => u64::from(u8::MAX),
            "SMALLINT" => i16::MAX as u64,
            "INT" => i32::MAX as u64,
            _ => i64::MAX as u64,
        }
    }

    pub(crate) fn mssql_unsigned_overflow() -> sqlx::Error {
        use crate::graphql::errors::{OrmErrorCode, OrmPublicError, sqlx_error_from_public};

        sqlx_error_from_public(OrmPublicError::with_message(
            OrmErrorCode::InvalidInput,
            "integer exceeds the declared SQL Server range",
        ))
    }

    pub(crate) fn into_policy_bind(self) -> Self {
        match self {
            Self::MssqlTyped(typed)
                if typed.parameter_type != MssqlParameterType::UnsignedOverflow =>
            {
                *typed.value
            }
            value => value,
        }
    }

    pub(crate) fn without_mssql_type(&self) -> &Self {
        match self {
            Self::MssqlTyped(typed) => typed.value(),
            _ => self,
        }
    }
}

/// A temporal parameter with the text spelling used by compatibility binds.
///
/// Construct one with `SqlValue::from` for an enabled `chrono` or `time` value
/// or [`SqlValue::temporal_text`] for an explicitly temporal text field.
#[derive(Clone, Debug, PartialEq)]
pub struct TemporalValue {
    parameter: TemporalParameter,
    text: TemporalText,
}

#[derive(Clone, Debug, PartialEq)]
enum TemporalText {
    Input(String),
    #[cfg(any(feature = "chrono", feature = "time"))]
    Typed(String),
    NativeTimestamp(String),
    #[cfg(feature = "time")]
    TimeOffset {
        text: String,
        value: time::OffsetDateTime,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TemporalParameter {
    Date(CalendarDate),
    DateTime(CivilDateTime, bool),
    DateTimeOffset(crate::temporal::Timestamp),
    Unparsed,
}

/// Parsed type of a temporal parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TemporalKind {
    /// Calendar date.
    Date,
    /// Timestamp without an offset.
    DateTime,
    /// Timestamp with a fixed offset.
    DateTimeOffset,
    /// Text accepted by compatibility binds that has no supported native representation.
    Unparsed,
}

impl TemporalValue {
    /// Return the parsed temporal type.
    pub fn kind(&self) -> &TemporalKind {
        match self.parameter {
            TemporalParameter::Date(_) => &TemporalKind::Date,
            TemporalParameter::DateTime(..) => &TemporalKind::DateTime,
            TemporalParameter::DateTimeOffset(_) => &TemporalKind::DateTimeOffset,
            TemporalParameter::Unparsed => &TemporalKind::Unparsed,
        }
    }

    /// Return the spelling used by text-compatible binders.
    pub fn as_text(&self) -> &str {
        self.text()
    }

    fn text(&self) -> &String {
        match &self.text {
            TemporalText::Input(text) | TemporalText::NativeTimestamp(text) => text,
            #[cfg(any(feature = "chrono", feature = "time"))]
            TemporalText::Typed(text) => text,
            #[cfg(feature = "time")]
            TemporalText::TimeOffset { text, .. } => text,
        }
    }

    #[cfg(feature = "postgres")]
    pub(crate) fn native_timestamp(&self) -> Option<crate::temporal::PgTimestamp> {
        match (&self.text, self.parameter) {
            (TemporalText::NativeTimestamp(_), TemporalParameter::DateTimeOffset(value)) => {
                Some(crate::temporal::PgTimestamp(value))
            }
            _ => None,
        }
    }

    pub(crate) fn text_capacity(&self) -> usize {
        self.text().capacity()
    }

    #[cfg(feature = "mssql")]
    pub(crate) fn is_typed(&self) -> bool {
        !matches!(self.text, TemporalText::Input(_))
    }

    #[cfg(feature = "mssql")]
    pub(crate) fn parameter(&self) -> TemporalParameter {
        self.parameter
    }

    #[cfg(all(feature = "time", any(feature = "sqlite", feature = "postgres")))]
    pub(crate) fn time_offset(&self) -> Option<time::OffsetDateTime> {
        match self.text {
            TemporalText::TimeOffset { value, .. } => Some(value),
            _ => None,
        }
    }
}

impl SqlValue {
    pub(super) fn native_timestamp(text: String, value: crate::temporal::Timestamp) -> Self {
        Self::Temporal(TemporalValue {
            parameter: TemporalParameter::DateTimeOffset(value),
            text: TemporalText::NativeTimestamp(text),
        })
    }

    #[cfg(any(feature = "chrono", feature = "time"))]
    fn typed_temporal(parameter: TemporalParameter, text: String) -> Self {
        Self::Temporal(TemporalValue {
            parameter,
            text: TemporalText::Typed(text),
        })
    }

    /// Construct a parameter from an explicitly temporal text field or filter.
    ///
    /// The original text is retained. SQL Server native binding requires an
    /// ISO date or an ISO timestamp with seconds and an optional offset.
    pub fn temporal_text(text: String) -> Self {
        Self::Temporal(TemporalValue {
            parameter: TemporalParameter::from_text(&text),
            text: TemporalText::Input(text),
        })
    }
}

impl TemporalParameter {
    pub(crate) fn from_text(text: &str) -> Self {
        use crate::temporal;

        let value = text.trim();
        let naive = value.strip_suffix(" UTC").unwrap_or(value);
        if let Some(date) = temporal::parse_legacy_date(value, true) {
            Self::Date(date)
        } else if let Ok(stamp) = temporal::parse_relaxed_timestamp(value) {
            Self::DateTimeOffset(stamp)
        } else if let Some((stamp, leap)) = temporal::parse_naive(naive, 'T', true)
            .or_else(|| temporal::parse_naive(naive, ' ', false))
        {
            Self::DateTime(stamp, leap)
        } else {
            Self::Unparsed
        }
    }
}

#[cfg(feature = "chrono")]
impl From<chrono::NaiveDate> for SqlValue {
    fn from(date: chrono::NaiveDate) -> Self {
        Self::typed_temporal(
            TemporalParameter::Date(crate::temporal::chrono_date(date)),
            date.to_string(),
        )
    }
}

#[cfg(feature = "chrono")]
impl From<chrono::NaiveDateTime> for SqlValue {
    fn from(date_time: chrono::NaiveDateTime) -> Self {
        let (stamp, leap) = crate::temporal::chrono_naive(date_time);
        Self::typed_temporal(
            TemporalParameter::DateTime(stamp, leap),
            date_time.to_string(),
        )
    }
}

#[cfg(feature = "chrono")]
impl From<chrono::DateTime<chrono::Utc>> for SqlValue {
    fn from(date_time: chrono::DateTime<chrono::Utc>) -> Self {
        let (stamp, leap) = crate::temporal::chrono_naive(date_time.naive_utc());
        Self::typed_temporal(
            TemporalParameter::DateTime(stamp, leap),
            date_time.to_string(),
        )
    }
}

#[cfg(feature = "chrono")]
impl From<chrono::DateTime<chrono::FixedOffset>> for SqlValue {
    fn from(date_time: chrono::DateTime<chrono::FixedOffset>) -> Self {
        Self::typed_temporal(
            TemporalParameter::DateTimeOffset(crate::temporal::Timestamp::from_chrono(date_time)),
            date_time.to_string(),
        )
    }
}

#[cfg(feature = "time")]
impl From<time::Date> for SqlValue {
    fn from(date: time::Date) -> Self {
        let text = crate::temporal::display_date(date);
        if crate::temporal::legacy_year(date.year()) {
            Self::typed_temporal(TemporalParameter::Date(CalendarDate::from_time(date)), text)
        } else {
            Self::temporal_text(text)
        }
    }
}

#[cfg(feature = "time")]
impl From<time::PrimitiveDateTime> for SqlValue {
    fn from(value: time::PrimitiveDateTime) -> Self {
        if crate::temporal::legacy_year(value.year()) {
            Self::typed_temporal(
                TemporalParameter::DateTime(CivilDateTime::from_time(value), false),
                crate::temporal::time_datetime_text(value),
            )
        } else {
            Self::temporal_text(value.to_string())
        }
    }
}

#[cfg(feature = "time")]
impl From<time::OffsetDateTime> for SqlValue {
    fn from(value: time::OffsetDateTime) -> Self {
        use crate::temporal;

        let stamp = temporal::Timestamp::from_offset_datetime(value);
        let text = if stamp.is_some() && temporal::legacy_year(value.year()) {
            temporal::time_offset_text(value)
        } else {
            value.to_string()
        };
        let parameter = stamp.map_or(
            TemporalParameter::Unparsed,
            TemporalParameter::DateTimeOffset,
        );
        Self::Temporal(TemporalValue {
            parameter,
            text: TemporalText::TimeOffset { text, value },
        })
    }
}

/// Produce a stable internal event/search identifier for a binary entity key.
///
/// SQL bindings always retain the original bytes; this encoding is used only
/// where existing hook/event contracts require a textual identifier.
#[doc(hidden)]
pub fn binary_key_id(value: &[u8]) -> String {
    let mut encoded = String::with_capacity(4 + value.len() * 2);
    encoded.push_str("bin:");
    for byte in value {
        use std::fmt::Write as _;
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

/// Produce an unambiguous textual event identifier for an ordered composite key.
#[doc(hidden)]
pub fn composite_key_id(values: &[SqlValue]) -> String {
    fn component(value: &SqlValue) -> String {
        match value {
            SqlValue::String(value) => format!("s{}:{value}", value.len()),
            SqlValue::Temporal(value) => {
                let value = value.as_text();
                format!("s{}:{value}", value.len())
            }
            SqlValue::Bytes(value) => binary_key_id(value),
            SqlValue::Uuid(value) => format!("u:{value}"),
            SqlValue::Int(value) => format!("i:{value}"),
            SqlValue::Float(value) => format!("f:{:016x}", value.to_bits()),
            SqlValue::Decimal(value) => format!(
                "d{}:{}:{}",
                value.definition().precision(),
                value.definition().scale(),
                value.value()
            ),
            SqlValue::Bool(value) => format!("b:{value}"),
            SqlValue::Json(value) => {
                let encoded = serde_json::to_string(value).unwrap_or_default();
                format!("j{}:{encoded}", encoded.len())
            }
            #[cfg(feature = "time")]
            SqlValue::OffsetDateTimeNull => "n".to_string(),
            SqlValue::StringNull
            | SqlValue::BytesNull
            | SqlValue::JsonNull
            | SqlValue::UuidNull
            | SqlValue::IntNull
            | SqlValue::FloatNull
            | SqlValue::DecimalNull(_)
            | SqlValue::BoolNull
            | SqlValue::Null => "n".to_string(),
            SqlValue::MssqlTyped(typed) => component(typed.value()),
        }
    }

    let mut id = String::from("key:");
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            id.push('|');
        }
        id.push_str(&component(value));
    }
    id
}

/// Validated portable fixed-precision decimal storage definition.
///
/// The precision ceiling of 18 is deliberate: it permits the same value to be
/// represented losslessly as a scaled `i64` on SQLite and as `NUMERIC` or
/// `DECIMAL` on PostgreSQL and SQL Server.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, serde::Serialize)]
#[serde(into = "DecimalDefWire")]
pub struct DecimalDef {
    precision: u8,
    scale: u8,
    mssql_money: bool,
}

#[derive(Clone, Copy, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct DecimalDefWire {
    precision: u8,
    scale: u8,
    #[serde(default, skip_serializing_if = "is_false")]
    mssql_money: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl From<DecimalDef> for DecimalDefWire {
    fn from(value: DecimalDef) -> Self {
        Self {
            precision: value.precision,
            scale: value.scale,
            mssql_money: value.mssql_money,
        }
    }
}

impl<'de> serde::Deserialize<'de> for DecimalDef {
    fn deserialize<Deserializer>(deserializer: Deserializer) -> Result<Self, Deserializer::Error>
    where
        Deserializer: serde::Deserializer<'de>,
    {
        let wire = DecimalDefWire::deserialize(deserializer)?;
        if wire.mssql_money {
            if (wire.precision, wire.scale) != (19, 4) {
                return Err(serde::de::Error::custom(
                    "invalid SQL Server MONEY definition",
                ));
            }
            Ok(Self::mssql_money())
        } else {
            Self::new(wire.precision, wire.scale).map_err(serde::de::Error::custom)
        }
    }
}

impl DecimalDef {
    /// Maximum portable precision supported by every ORM backend.
    pub const MAXIMUM_PORTABLE_PRECISION: u8 = 18;

    /// Creates a validated decimal definition.
    pub const fn new(precision: u8, scale: u8) -> Result<Self, DecimalConfigurationError> {
        if precision == 0 || precision > Self::MAXIMUM_PORTABLE_PRECISION || scale > precision {
            return Err(DecimalConfigurationError);
        }
        Ok(Self {
            precision,
            scale,
            mssql_money: false,
        })
    }

    /// Exact SQL Server MONEY domain: scale four and a signed 64-bit mantissa.
    /// This definition is not portable to an ordinary DECIMAL(19,4) column.
    /// Generated entities use it only with the SQL Server backend. Hand-built
    /// entities must supply their own exact MONEY cast and row decoder and must
    /// not attach this definition to SQLite or PostgreSQL columns.
    pub const fn mssql_money() -> Self {
        Self {
            precision: 19,
            scale: 4,
            mssql_money: true,
        }
    }

    /// Whether this definition represents SQL Server MONEY.
    pub const fn is_mssql_money(self) -> bool {
        self.mssql_money
    }

    /// Creates a definition already validated by a trusted macro.
    #[doc(hidden)]
    pub const fn macro_validated(precision: u8, scale: u8) -> Self {
        match Self::new(precision, scale) {
            Ok(value) => value,
            Err(_) => panic!("macro emitted an invalid decimal definition"),
        }
    }

    /// Total number of decimal digits retained by this definition.
    pub const fn precision(self) -> u8 {
        self.precision
    }

    /// Number of digits retained after the decimal point.
    pub const fn scale(self) -> u8 {
        self.scale
    }

    /// Validates and normalizes a decimal value without rounding.
    pub fn normalize(
        self,
        value: rust_decimal::Decimal,
    ) -> Result<rust_decimal::Decimal, DecimalValueError> {
        let mut normalized = value;
        normalized.rescale(u32::from(self.scale));
        if normalized != value {
            return Err(DecimalValueError::Scale);
        }
        let digits = normalized.mantissa().unsigned_abs().to_string().len();
        if digits > usize::from(self.precision) {
            return Err(DecimalValueError::Precision);
        }
        if self.mssql_money && i64::try_from(normalized.mantissa()).is_err() {
            return Err(DecimalValueError::Precision);
        }
        Ok(normalized)
    }

    /// Converts a validated decimal to SQLite's canonical scaled integer.
    pub fn to_scaled_i64(self, value: rust_decimal::Decimal) -> Result<i64, DecimalValueError> {
        let normalized = self.normalize(value)?;
        i64::try_from(normalized.mantissa()).map_err(|_| DecimalValueError::Precision)
    }

    /// Decodes SQLite's canonical scaled integer representation.
    pub fn from_scaled_i64(self, value: i64) -> rust_decimal::Decimal {
        rust_decimal::Decimal::from_i128_with_scale(i128::from(value), u32::from(self.scale))
    }
}

/// Invalid portable decimal precision or scale.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecimalConfigurationError;

impl std::fmt::Display for DecimalConfigurationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("invalid portable decimal definition")
    }
}

impl std::error::Error for DecimalConfigurationError {}

/// Stable category for a decimal value that cannot be represented exactly.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecimalValueError {
    /// The value would require rounding to fit the declared scale.
    Scale,
    /// The value exceeds the declared precision.
    Precision,
}

impl std::fmt::Display for DecimalValueError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Scale => "decimal value exceeds declared scale",
            Self::Precision => "decimal value exceeds declared precision",
        })
    }
}

impl std::error::Error for DecimalValueError {}

/// Exact decimal bind value paired with its validated storage definition.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(into = "DecimalValueWire")]
pub struct DecimalValue {
    value: rust_decimal::Decimal,
    definition: DecimalDef,
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct DecimalValueWire {
    value: String,
    definition: DecimalDef,
}

impl From<DecimalValue> for DecimalValueWire {
    fn from(value: DecimalValue) -> Self {
        Self {
            value: value.value.to_string(),
            definition: value.definition,
        }
    }
}

impl<'de> serde::Deserialize<'de> for DecimalValue {
    fn deserialize<Deserializer>(deserializer: Deserializer) -> Result<Self, Deserializer::Error>
    where
        Deserializer: serde::Deserializer<'de>,
    {
        let wire = DecimalValueWire::deserialize(deserializer)?;
        let value = wire
            .value
            .parse::<rust_decimal::Decimal>()
            .map_err(serde::de::Error::custom)?;
        Self::new(value, wire.definition).map_err(serde::de::Error::custom)
    }
}

impl DecimalValue {
    /// Creates a decimal bind value, rejecting precision or scale loss.
    pub fn new(
        value: rust_decimal::Decimal,
        definition: DecimalDef,
    ) -> Result<Self, DecimalValueError> {
        Ok(Self {
            value: definition.normalize(value)?,
            definition,
        })
    }

    /// Returns the normalized exact value.
    pub const fn value(self) -> rust_decimal::Decimal {
        self.value
    }

    /// Returns the validated storage definition.
    pub const fn definition(self) -> DecimalDef {
        self.definition
    }

    /// Returns SQLite's canonical scaled-integer representation.
    pub fn scaled_i64(self) -> i64 {
        i64::try_from(self.value.mantissa())
            .expect("validated portable decimal mantissa always fits i64")
    }
}

/// Request-local database authorization context for PostgreSQL RLS and
/// structural multi-tenant predicates.
///
/// Attach this value to an `async-graphql` request with `request.data(...)`.
/// Generated PostgreSQL resolvers read it from the GraphQL context and apply it
/// as transaction-local `app.*` settings before executing database work.
///
/// Under [`crate::graphql::auth::AuthorizationMode::DeclaredPoliciesRequired`]
/// (and stricter modes), a generated GraphQL resolver that reaches a PostgreSQL
/// entity with `#[graphql_rls]` metadata fails closed with
/// `AUTHORIZATION_MISCONFIGURED` when the request carries neither this context
/// nor an explicit [`SystemAccess`](crate::graphql::auth::SystemAccess); see
/// [`ensure_rls_request_context`](crate::graphql::orm::ensure_rls_request_context).
/// [`crate::graphql::auth::AuthorizationMode::LegacyPermissive`] keeps the
/// earlier behaviour of running such queries without `app.*` settings.
///
/// Repository and lower-level APIs that take `Option<&DbAuthContext>` (for
/// example [`fetch_rows_with_auth`](crate::graphql::orm::fetch_rows_with_auth))
/// are trusted host paths: with `None` they run without settings, and the
/// database policies then see no tenant or user. That is fail-closed only
/// when PostgreSQL actually enforces RLS for the pool's role, which
/// [`SchemaManager::validate_rls_enforcement`](crate::graphql::orm::SchemaManager::validate_rls_enforcement)
/// checks.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct DbAuthContext {
    /// Application user identifier exposed as `app.user_id`.
    pub user_id: Option<String>,
    /// Auth subject exposed as `app.subject`.
    pub subject: Option<String>,
    /// Tenant identifier exposed as `app.tenant_id`.
    pub tenant_id: Option<String>,
    /// Application roles serialized to `app.roles`.
    pub roles: Vec<String>,
    /// Application scopes serialized to `app.scopes`.
    pub scopes: Vec<String>,
    /// Optional JSON claims serialized to `app.claims`.
    ///
    /// Never store raw tokens here. Claim bodies are redacted in [`Debug`] and
    /// participate structurally in loader partitions; external keys use SHA-256.
    pub claims_json: Option<serde_json::Value>,
    /// Optional token reference (`jti` / token id), never a raw secret.
    pub token_id: Option<String>,
    /// Optional session reference.
    pub session_id: Option<String>,
    /// Optional actor/on-behalf-of identity.
    pub actor_id: Option<String>,
    /// Optional organization identifier when distinct from tenant.
    pub organization_id: Option<String>,
    /// Optional authorization/audit correlation identifier.
    pub correlation_id: Option<String>,
    /// Optional host-accepted, session-bound authentication assurance.
    pub assurance: Option<crate::graphql::auth::AuthAssurance>,
    /// Optional policy-version stamp for cache invalidation.
    pub policy_version: Option<String>,
}

impl std::fmt::Debug for DbAuthContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbAuthContext")
            .field("user_id", &self.user_id)
            .field("subject", &self.subject)
            .field("tenant_id", &self.tenant_id)
            .field("roles_len", &self.roles.len())
            .field("scopes_len", &self.scopes.len())
            .field(
                "claims_json",
                &self.claims_json.as_ref().map(|_| "[redacted]"),
            )
            .field("token_id", &self.token_id)
            .field("session_id", &self.session_id)
            .field("actor_id", &self.actor_id)
            .field("organization_id", &self.organization_id)
            .field("correlation_id", &self.correlation_id)
            .field("assurance", &self.assurance)
            .field("policy_version", &self.policy_version)
            .finish()
    }
}

impl DbAuthContext {
    /// Build a database auth context from a request auth subject.
    ///
    /// The subject id is exposed as both `app.user_id` and `app.subject` for
    /// PostgreSQL RLS compatibility. Roles, scopes, and tenant id are copied
    /// directly.
    pub fn from_subject(subject: &AuthSubject) -> Self {
        Self {
            user_id: subject.user_id.clone().or_else(|| Some(subject.id.clone())),
            subject: Some(subject.id.clone()),
            tenant_id: subject.tenant_id.clone(),
            roles: subject.roles.clone(),
            scopes: subject.scopes.clone(),
            claims_json: subject.claims.clone(),
            token_id: subject.token_id.clone(),
            session_id: subject.session_id.clone(),
            actor_id: subject.actor_id.clone(),
            organization_id: subject.organization_id.clone(),
            correlation_id: subject.correlation_id.clone(),
            assurance: subject.assurance.clone(),
            policy_version: None,
        }
    }

    /// Build a database auth context from explicit parts.
    pub fn from_parts(
        user_id: impl Into<String>,
        roles: Vec<String>,
        scopes: Vec<String>,
        tenant_id: Option<String>,
    ) -> Self {
        let user_id = user_id.into();
        Self {
            user_id: Some(user_id.clone()),
            subject: Some(user_id),
            tenant_id,
            roles,
            scopes,
            claims_json: None,
            token_id: None,
            session_id: None,
            actor_id: None,
            organization_id: None,
            correlation_id: None,
            assurance: None,
            policy_version: None,
        }
    }

    /// Build a database auth context from explicit parts including a distinct
    /// SQL subject and optional claims JSON.
    pub fn from_context_parts(
        user_id: Option<String>,
        subject: Option<String>,
        tenant_id: Option<String>,
        roles: Vec<String>,
        scopes: Vec<String>,
        claims_json: Option<serde_json::Value>,
    ) -> Self {
        Self {
            user_id,
            subject,
            tenant_id,
            roles,
            scopes,
            claims_json,
            token_id: None,
            session_id: None,
            actor_id: None,
            organization_id: None,
            correlation_id: None,
            assurance: None,
            policy_version: None,
        }
    }

    /// Attach a policy-version stamp used for DataLoader cache partitioning.
    pub fn with_policy_version(mut self, policy_version: impl Into<String>) -> Self {
        self.policy_version = Some(policy_version.into());
        self
    }

    /// Complete structural identity for authorization-aware batching and caching.
    pub fn partition_key(&self) -> crate::graphql::auth::AuthPartitionKey {
        let mut roles = self.roles.clone();
        roles.sort();
        roles.dedup();
        let mut scopes = self.scopes.clone();
        scopes.sort();
        scopes.dedup();
        crate::graphql::auth::AuthPartitionKey(serde_json::json!([
            "database-v2",
            self.user_id,
            self.subject,
            self.tenant_id,
            self.organization_id,
            roles,
            scopes,
            self.token_id,
            self.session_id,
            self.actor_id,
            self.correlation_id,
            self.assurance,
            self.policy_version,
            [self.claims_json.is_some(), self.claims_json]
        ]))
    }

    /// Versioned SHA-256 digest of the complete structural authorization key.
    ///
    /// Invalidate older external cache keys on upgrade. Raw claims are never
    /// embedded in this external representation.
    pub fn canonical_key(&self) -> String {
        self.partition_key().canonical_key()
    }

    /// Render PostgreSQL setting names and values for transaction-local auth.
    ///
    /// The returned values are intended for `set_config(name, value, true)`.
    pub fn postgres_settings(&self) -> crate::Result<Vec<(&'static str, String)>> {
        let roles = serde_json::to_string(&self.roles)
            .map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
        let scopes = serde_json::to_string(&self.scopes)
            .map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
        let claims = self
            .claims_json
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| sqlx::Error::Encode(Box::new(error)))?
            .unwrap_or_default();
        let assurance = self
            .assurance
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| sqlx::Error::Encode(Box::new(error)))?
            .unwrap_or_default();

        Ok(vec![
            ("app.user_id", self.user_id.clone().unwrap_or_default()),
            ("app.subject", self.subject.clone().unwrap_or_default()),
            ("app.tenant_id", self.tenant_id.clone().unwrap_or_default()),
            ("app.roles", roles),
            ("app.scopes", scopes),
            ("app.claims", claims),
            (
                "app.organization_id",
                self.organization_id.clone().unwrap_or_default(),
            ),
            (
                "app.correlation_id",
                self.correlation_id.clone().unwrap_or_default(),
            ),
            ("app.assurance", assurance),
            (
                "app.policy_version",
                self.policy_version.clone().unwrap_or_default(),
            ),
        ])
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum MutationPhase {
    Before,
    After,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteOrigin {
    GraphqlMutation,
    Repository,
    /// A generated write executed while a mutation hook is running.
    InternalMutationHook,
}

/// Isolation intent for an ORM-managed transaction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum TransactionMode {
    /// Backend default isolation, suitable when decisions do not race writers.
    #[default]
    Default,
    /// Serialize state-machine decisions against concurrent writers.
    ///
    /// This uses serializable isolation on PostgreSQL and SQL Server and
    /// eagerly acquires the SQLite write lock before the callback can perform
    /// its first read.
    StateMachine,
    /// Run policy-aware reads against a pinned, read-only snapshot.
    ReadSnapshot,
}

impl TransactionMode {
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
    pub(crate) fn require_write(self) -> crate::Result<()> {
        super::ensure_sql_write_allowed()?;
        if self == Self::ReadSnapshot {
            return Err(crate::graphql::errors::sqlx_error_from_public(
                super::read_snapshot::write_refusal(),
            ));
        }
        Ok(())
    }
}

/// Safe classification of an ORM-managed transaction failure.
#[derive(Clone, Debug)]
pub enum TransactionError {
    /// The callback rejected the operation. The transaction was rolled back.
    Rejected(crate::graphql::errors::OrmPublicError),
    /// The whole callback may be retried from the beginning.
    Retryable(crate::graphql::errors::OrmPublicError),
    /// A non-retryable database or commit failure.
    Failed(crate::graphql::errors::OrmPublicError),
}

/// A read snapshot could not start or complete.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum ReadSnapshotError {
    /// The backend has no implementation of read snapshot transactions.
    UnsupportedBackend,
    /// SQLite needs WAL to let other connections commit while the reader runs.
    SqliteWalRequired,
    /// SQLite requires normal locking to let other connections write.
    SqliteNormalLockingRequired,
    /// SQL Server must have `ALLOW_SNAPSHOT_ISOLATION` fully enabled.
    MssqlSnapshotIsolationRequired,
    /// The current task already has a managed transaction.
    NestedTransaction,
    /// The callback attempted an ORM write, even if it caught the refusal.
    WriteRefused,
    /// A callback, driver, transaction-local authorization, or transaction close failure.
    Transaction(TransactionError),
}

impl ReadSnapshotError {
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
    pub(crate) fn into_transaction_error(self) -> TransactionError {
        use crate::graphql::errors::{OrmErrorCode, OrmPublicError};
        if let Self::Transaction(error) = self {
            return error;
        }
        let code = if matches!(self, Self::WriteRefused) {
            OrmErrorCode::Forbidden
        } else {
            OrmErrorCode::Conflict
        };
        TransactionError::Rejected(
            OrmPublicError::with_message(code, self.to_string()).with_read_snapshot_error(self),
        )
    }
}

impl std::fmt::Display for ReadSnapshotError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::UnsupportedBackend => {
                "read snapshot transactions are unsupported by this backend"
            }
            Self::SqliteWalRequired => "SQLite read snapshot transactions require WAL journal mode",
            Self::SqliteNormalLockingRequired => {
                "SQLite read snapshot transactions require normal locking mode"
            }
            Self::MssqlSnapshotIsolationRequired => {
                "SQL Server read snapshot transactions require ALLOW_SNAPSHOT_ISOLATION ON"
            }
            Self::NestedTransaction => "nested ORM transactions are not supported",
            Self::WriteRefused => "writes are forbidden inside a read snapshot transaction",
            Self::Transaction(error) => return error.fmt(formatter),
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for ReadSnapshotError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transaction(error) => Some(error),
            _ => None,
        }
    }
}

/// Result of a single-statement typed conditional update.
#[derive(Clone, Debug, PartialEq)]
pub enum ConditionalUpdateOutcome<T> {
    /// No row with the supplied primary key exists (or is visible).
    NotFound,
    /// The row exists but one or more expected predicates did not match.
    Conflict,
    /// Exactly one row was updated and returned.
    Updated(T),
}

/// Result of an atomic key-plus-typed-predicate update.
#[derive(Clone, Debug, PartialEq)]
pub enum PredicateUpdateOutcome<T> {
    /// No row with the complete key exists or is visible.
    NotFound,
    /// The key exists, but the additional typed predicate did not match.
    PredicateConflict,
    /// Exactly one row was updated and returned.
    Updated(T),
}

/// Result of an insert that uses a declared primary/unique conflict target.
#[derive(Clone, Debug, PartialEq)]
pub enum InsertIfAbsentOutcome<T> {
    /// The row was inserted by this operation.
    Inserted(T),
    /// A row with the declared conflict target was already present.
    AlreadyPresent(T),
}

/// Explicit upper bound for one typed bulk mutation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MutationLimit(u32);

impl MutationLimit {
    /// Construct a non-zero affected-row ceiling.
    pub fn new(maximum: u32) -> Result<Self, crate::graphql::errors::OrmPublicError> {
        if maximum == 0 {
            return Err(crate::graphql::errors::OrmPublicError::new(
                crate::graphql::errors::OrmErrorCode::InvalidInput,
            )
            .with_internal("bulk mutation maximum must be greater than zero"));
        }
        Ok(Self(maximum))
    }

    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Outcome of a bounded typed bulk mutation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoundedMutationOutcome {
    /// The mutation completed without crossing its explicit ceiling.
    Applied { affected: u32 },
    /// More rows matched than the caller authorized; no rows were changed.
    LimitExceeded { maximum: u32 },
}

/// Outcome of one bounded append-only retention purge.
///
/// A limit overflow is detected before any row is deleted. The surrounding
/// retention transaction remains usable so the host may record or report the
/// rejected maintenance attempt explicitly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RetentionPurgeOutcome {
    /// Every matching row was deleted and `affected` is exact.
    Purged { affected: u32 },
    /// More rows matched than the caller-authorized ceiling; nothing changed.
    LimitExceeded { maximum: u32 },
}

/// Redacted post-commit notification for one successful bounded purge.
///
/// Row contents and predicate values are intentionally absent. Hosts that
/// require durable audit evidence should append their own managed audit entity
/// inside the same retention transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetentionPurgeEvent {
    /// Rust entity type name from managed metadata.
    pub entity_name: &'static str,
    /// Managed physical table name from generated metadata.
    pub table_name: &'static str,
    /// Exact number of rows deleted by the committed purge.
    pub affected: u32,
}

/// Conservative commit outcome; unknown outcomes must not be blindly retried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransactionCommitOutcome {
    /// The runner confirmed rollback or rejected before transaction entry.
    RolledBack,
    /// Commit or rollback completion is not established by this error variant.
    Unknown,
}

impl TransactionError {
    /// Whether rollback is established; preserves the existing error variants.
    pub const fn commit_outcome(&self) -> TransactionCommitOutcome {
        match self {
            Self::Rejected(_) => TransactionCommitOutcome::RolledBack,
            Self::Retryable(_) | Self::Failed(_) => TransactionCommitOutcome::Unknown,
        }
    }

    /// The specific prerequisite or write refusal from a read snapshot, if any.
    pub fn read_snapshot_error(&self) -> Option<&ReadSnapshotError> {
        self.public_error().read_snapshot_error()
    }

    pub fn public_error(&self) -> &crate::graphql::errors::OrmPublicError {
        match self {
            Self::Rejected(error) | Self::Retryable(error) | Self::Failed(error) => error,
        }
    }

    pub const fn is_retryable(&self) -> bool {
        matches!(self, Self::Retryable(_))
    }
}

impl std::fmt::Display for TransactionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.public_error().fmt(formatter)
    }
}

impl std::error::Error for TransactionError {}

#[derive(Clone, Debug, PartialEq)]
pub struct MutationFieldValue {
    pub field: String,
    pub value: SqlValue,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UpsertOutcome<T> {
    pub action: ChangeAction,
    pub entity: T,
}

#[derive(Clone)]
pub struct EntityState {
    value: Arc<dyn Any + Send + Sync>,
    json: serde_json::Value,
}

impl EntityState {
    pub fn downcast_ref<T: 'static>(&self) -> Option<&T> {
        self.value.downcast_ref::<T>()
    }

    pub fn as_json(&self) -> &serde_json::Value {
        &self.json
    }
}

#[derive(Clone)]
pub struct MutationEvent {
    pub phase: MutationPhase,
    pub action: ChangeAction,
    pub entity_name: &'static str,
    pub table_name: &'static str,
    pub metadata: &'static EntityMetadata,
    pub id: String,
    pub changes: Vec<MutationFieldValue>,
    pub before_state: Option<EntityState>,
    pub after_state: Option<EntityState>,
}

impl MutationEvent {
    pub fn before<T: 'static>(&self) -> async_graphql::Result<Option<&T>> {
        self.before_state
            .as_ref()
            .map(|state| {
                state.downcast_ref::<T>().ok_or_else(|| {
                    async_graphql::Error::new(format!(
                        "Mutation before_state for {} is not {}",
                        self.entity_name,
                        std::any::type_name::<T>()
                    ))
                })
            })
            .transpose()
    }

    pub fn after<T: 'static>(&self) -> async_graphql::Result<Option<&T>> {
        self.after_state
            .as_ref()
            .map(|state| {
                state.downcast_ref::<T>().ok_or_else(|| {
                    async_graphql::Error::new(format!(
                        "Mutation after_state for {} is not {}",
                        self.entity_name,
                        std::any::type_name::<T>()
                    ))
                })
            })
            .transpose()
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
trait DeferredEventEmitter<B: OrmBackend>: Send {
    fn requires_commit(&self) -> bool;
    fn emit(self: Box<Self>, db: &crate::db::Database<B>);
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
trait PostCommitActionRunner<B: OrmBackend>: Send {
    fn run(
        self: Box<Self>,
        db: crate::db::Database<B>,
    ) -> futures::future::BoxFuture<'static, Result<(), String>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
struct DeferredEvent<T, B: OrmBackend, const COMMIT_ONLY: bool>
where
    T: Clone + Send + Sync + 'static,
{
    event: T,
    publish: fn(&crate::db::Database<B>, T),
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
impl<T, B, const COMMIT_ONLY: bool> DeferredEventEmitter<B> for DeferredEvent<T, B, COMMIT_ONLY>
where
    B: OrmBackend,
    T: Clone + Send + Sync + 'static,
{
    fn requires_commit(&self) -> bool {
        COMMIT_ONLY
    }

    fn emit(self: Box<Self>, db: &crate::db::Database<B>) {
        (self.publish)(db, self.event);
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
struct DeferredAction<F> {
    action: Option<F>,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
impl<F, Fut, E, B> PostCommitActionRunner<B> for DeferredAction<F>
where
    B: OrmBackend,
    F: FnOnce(crate::db::Database<B>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<(), E>> + Send + 'static,
    E: std::fmt::Display + Send + 'static,
{
    fn run(
        mut self: Box<Self>,
        db: crate::db::Database<B>,
    ) -> futures::future::BoxFuture<'static, Result<(), String>> {
        let action = self
            .action
            .take()
            .expect("deferred post-commit action was already taken");
        Box::pin(async move { action(db).await.map_err(|error| error.to_string()) })
    }
}

/// Typed values scoped to one transaction; see
/// [`MutationContext::insert_extension`]. Allocates nothing until a value is
/// attached.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
#[derive(Default)]
struct TransactionExtensions(
    // One pointer wide: a `MutationContext` is stored in every generated
    // write's future.
    #[allow(clippy::box_collection)]
    Option<Box<std::collections::HashMap<std::any::TypeId, Box<dyn std::any::Any + Send + Sync>>>>,
);

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
impl TransactionExtensions {
    fn get_or_insert_default<T: Default + Send + Sync + 'static>(&mut self) -> &mut T {
        self.0
            .get_or_insert_with(Default::default)
            .entry(std::any::TypeId::of::<T>())
            .or_insert_with(|| Box::new(T::default()))
            .downcast_mut::<T>()
            .expect("transaction extensions are stored under their own type IDs")
    }

    fn insert<T: Send + Sync + 'static>(&mut self, value: T) -> Option<T> {
        self.0
            .get_or_insert_with(Default::default)
            .insert(std::any::TypeId::of::<T>(), Box::new(value))
            .and_then(|previous| previous.downcast::<T>().ok())
            .map(|previous| *previous)
    }

    fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.0
            .as_ref()?
            .get(&std::any::TypeId::of::<T>())?
            .downcast_ref::<T>()
    }

    fn remove<T: Send + Sync + 'static>(&mut self) -> Option<T> {
        self.0
            .as_mut()?
            .remove(&std::any::TypeId::of::<T>())
            .and_then(|value| value.downcast::<T>().ok())
            .map(|value| *value)
    }
}

/// A mutation's typed transient input, stored apart from host-set
/// transaction extensions so request data never reads as one.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
struct TransientMutationInput<T>(T);

/// Whether the running generated write may be, or was, acknowledged without
/// writing; see [`MutationContext::acknowledge_without_write`].
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
#[derive(Clone, Copy)]
enum WriteAcknowledgement {
    /// The `Before` hook running at this hook depth may acknowledge.
    Armed(usize),
    Acknowledged,
}

/// The acknowledgement state an enclosing generated write restores.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
#[doc(hidden)]
pub struct __WriteAcknowledgementScope(Option<WriteAcknowledgement>);

/// The server-side source of a principal-bound upsert conflict key.
///
/// An entity that declares
/// `upsert_bound_key(field = "...", binding = "path::Type")` gets a generated
/// GraphQL upsert whose key column is absent from the input. The resolver
/// calls [`Self::bind`] with the request context after resolver
/// authentication, scopes and operation assurance, and before the entity
/// policy, the transaction, the conflict lookup and any other read or write.
/// The value it returns is the key on both the insert and the update branch,
/// and is written again after the input transform, so no request input and no
/// transform can replace it.
///
/// Derive the key only from verified request data, such as the authenticated
/// subject or a value the host's own middleware attached. Return an error when
/// there is no such value: the mutation is then refused and nothing is read
/// or written. Every binding error reaches the client as the same fixed
/// `FORBIDDEN` refusal. The error's own code, message and extensions are
/// discarded, so a binding cannot leak a diagnostic.
///
/// Two principals must never share a key. Scope the key yourself: when
/// subject IDs are unique only within a tenant or an issuer, encode that
/// tenant or issuer into the key. Store the column with a binary or otherwise
/// identity-preserving comparison. Under a case- or accent-insensitive
/// collation the database treats distinct keys as one; the generated upsert
/// then refuses the second principal instead of sharing the row.
pub trait PrincipalKeyBinding: Send + Sync + 'static {
    /// The key column's Rust type. Stored keys are compared with the bound
    /// value by this type's exact equality, whatever the database collation.
    type Key: Clone + PartialEq + Send + Sync + 'static;

    /// The key for this request's principal.
    fn bind(ctx: &async_graphql::Context<'_>) -> async_graphql::Result<Self::Key>;
}

/// Resolve a principal-bound key for a generated resolver, failing closed.
#[doc(hidden)]
pub fn __bind_principal_key<K: PrincipalKeyBinding>(
    ctx: &async_graphql::Context<'_>,
) -> async_graphql::Result<K::Key> {
    // The host's error is dropped whole: no message, code or extension of it
    // reaches the client or a diagnostic under any compatibility setting.
    K::bind(ctx).map_err(|_| {
        crate::graphql::errors::OrmPublicError::with_message(
            crate::graphql::errors::OrmErrorCode::Forbidden,
            PRINCIPAL_KEY_BINDING_REFUSAL,
        )
        .into_graphql_error()
    })
}

/// The fixed message of a refused principal-key binding.
pub const PRINCIPAL_KEY_BINDING_REFUSAL: &str = "the request principal could not be bound";

pub(crate) const TRANSIENT_INPUT_INVALID: &str = "transient input is not a valid value";

/// Marks a generated argument as a transient mutation input in the schema:
/// `@transientInput`. Tool-profile compilers refuse to map such an argument.
#[async_graphql::TypeDirective(name = "transientInput", location = "ArgumentDefinition")]
#[doc(hidden)]
pub fn transient_input_argument() {}

/// Refuse an operation that gives a default value to a variable used in a
/// transient argument: a default is part of the query text, which hosts log
/// and persist more freely than variables.
#[doc(hidden)]
pub fn __refuse_transient_variable_defaults(
    ctx: &async_graphql::Context<'_>,
    argument: &str,
) -> async_graphql::Result<()> {
    let definitions = &ctx.query_env.operation.node.variable_definitions;
    if definitions
        .iter()
        .all(|definition| definition.node.default_value.is_none())
    {
        return Ok(());
    }
    // The resolver runs after the argument passed its size bound, so its
    // literal is small enough to walk by resolving a copy.
    let mut refused = false;
    for (_, value) in ctx
        .item
        .node
        .arguments
        .iter()
        .filter(|(name, _)| name.node.as_str() == argument)
    {
        let _ = value.node.clone().into_const_with(|name| {
            refused |= definitions.iter().any(|definition| {
                definition.node.name.node == name && definition.node.default_value.is_some()
            });
            Ok::<_, std::convert::Infallible>(async_graphql::Value::Null)
        });
    }
    if refused {
        return Err(crate::graphql::errors::OrmPublicError::with_message(
            crate::graphql::errors::OrmErrorCode::InvalidInput,
            "a variable used in a transient argument must not declare a default value",
        )
        .into_graphql_error());
    }
    Ok(())
}

/// A generated transient argument: `T`, refused before coercion when its
/// request value is larger than `MAX_BYTES` or has more than `MAX_NODES`
/// values. It has `T`'s GraphQL type.
#[doc(hidden)]
pub struct BoundedTransientInput<T, const MAX_BYTES: usize, const MAX_NODES: usize>(pub T);

/// Whether a request value stays within a byte and node budget. Bytes count
/// string, enum and binary contents and object keys, and eight per number;
/// nodes count every value, list item and object member. Stops at the first
/// excess.
fn transient_value_within(
    value: &async_graphql::Value,
    bytes: &mut usize,
    nodes: &mut usize,
) -> bool {
    fn take(budget: &mut usize, amount: usize) -> bool {
        match budget.checked_sub(amount) {
            Some(rest) => {
                *budget = rest;
                true
            }
            None => false,
        }
    }
    if !take(nodes, 1) {
        return false;
    }
    match value {
        async_graphql::Value::Null => true,
        async_graphql::Value::Boolean(_) => take(bytes, 1),
        async_graphql::Value::Number(_) => take(bytes, 8),
        async_graphql::Value::String(text) => take(bytes, text.len()),
        async_graphql::Value::Enum(name) => take(bytes, name.len()),
        async_graphql::Value::Binary(data) => take(bytes, data.len()),
        async_graphql::Value::List(items) => items
            .iter()
            .all(|item| transient_value_within(item, bytes, nodes)),
        async_graphql::Value::Object(members) => members.iter().all(|(key, member)| {
            take(bytes, key.len()) && transient_value_within(member, bytes, nodes)
        }),
    }
}

impl<T, const MAX_BYTES: usize, const MAX_NODES: usize> async_graphql::InputType
    for BoundedTransientInput<T, MAX_BYTES, MAX_NODES>
where
    T: async_graphql::InputType,
{
    type RawValueType = T::RawValueType;

    fn type_name() -> std::borrow::Cow<'static, str> {
        T::type_name()
    }

    fn qualified_type_name() -> String {
        T::qualified_type_name()
    }

    fn create_type_info(registry: &mut async_graphql::registry::Registry) -> String {
        T::create_type_info(registry)
    }

    fn parse(value: Option<async_graphql::Value>) -> async_graphql::InputValueResult<Self> {
        // Measured on the request value, before `T` clones or coerces it.
        if let Some(value) = &value {
            let (mut bytes, mut nodes) = (MAX_BYTES, MAX_NODES);
            if !transient_value_within(value, &mut bytes, &mut nodes) {
                return Err(async_graphql::InputValueError::custom(
                    "transient input exceeds its size limit",
                ));
            }
        }
        // `T`'s own coercion error can quote the value it rejected, and a
        // response error is something hosts log. Report the failure only.
        T::parse(value)
            .map(Self)
            .map_err(|_| async_graphql::InputValueError::custom(TRANSIENT_INPUT_INVALID))
    }

    fn to_value(&self) -> async_graphql::Value {
        self.0.to_value()
    }

    fn as_raw_value(&self) -> Option<&Self::RawValueType> {
        self.0.as_raw_value()
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
#[derive(Default)]
struct CommitOnlyEventKeys(
    std::collections::HashSet<(std::any::TypeId, crate::graphql::loaders::RelationKey)>,
);

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
#[derive(Default)]
struct HoldEventsUntilCommit;

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub(super) enum WriteTransaction<'tx, B: WriteBackend> {
    Borrowed(B::Transaction<'tx>),
    Owned(B::Transaction<'static>),
}

/// Whether an owned commit's driver has left its caller, and the bound its
/// deferred actions then share with the database's other detached writes.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
struct DetachGate {
    detached: std::sync::atomic::AtomicBool,
    writes: std::sync::Arc<crate::db::DetachedWrites>,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
impl DetachGate {
    fn is_detached(&self) -> bool {
        self.detached.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Drive an owned commit on the caller's task while it is waiting. If the
/// caller drops an in-flight commit, keep polling the same driver future and
/// its dispatch work on the runtime that was polling it, counted by the
/// database's detached writes. Outside a Tokio runtime nothing can take the
/// work over, so it is driven inline and ends with its caller.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
async fn finish_on_cancellation<F>(gate: std::sync::Arc<DetachGate>, future: F) -> crate::Result<()>
where
    F: std::future::Future<Output = crate::Result<()>> + Send + 'static,
{
    struct InFlight<F: std::future::Future<Output = crate::Result<()>> + Send + 'static> {
        future: Option<std::pin::Pin<Box<F>>>,
        runtime: tokio::runtime::Handle,
        gate: std::sync::Arc<DetachGate>,
    }

    impl<F: std::future::Future<Output = crate::Result<()>> + Send + 'static> Drop for InFlight<F> {
        fn drop(&mut self) {
            if let Some(future) = self.future.take() {
                use tracing::Instrument as _;
                self.gate
                    .detached
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                let tracked = self.gate.writes.track();
                let task = async move {
                    let _tracked = tracked;
                    // Only the commit itself returns an error here: dispatch
                    // failures are reported as they happen. Nobody is left to
                    // receive it, so record it.
                    if let Err(error) = future.await {
                        tracing::error!(
                            target: "graphql_orm::post_commit",
                            error = %error,
                            "graphql-orm detached write did not commit; its queued events and deferred actions were not dispatched"
                        );
                    }
                };
                drop(self.runtime.spawn(task.in_current_span()));
            }
        }
    }

    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return future.await;
    };
    let mut in_flight = InFlight {
        future: Some(Box::pin(future)),
        runtime,
        gate,
    };
    std::future::poll_fn(|cx| {
        // Leave the guard empty during poll so an unwinding callback is
        // never restarted on another task. Restore it only when pending.
        let mut future = in_flight
            .future
            .take()
            .expect("commit polled after completion");
        let result = future.as_mut().poll(cx);
        if result.is_pending() {
            in_flight.future = Some(future);
        }
        result
    })
    .await
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub struct MutationContext<'tx, B: WriteBackend = DefaultWriteBackend> {
    /// Identifies this transaction; never reused.
    identity: u64,
    /// The generated write invocation whose root admission began this
    /// transaction, if one did.
    write_invocation: Option<std::sync::Arc<super::write_pipeline::Invocation>>,
    db: &'tx crate::db::Database<B>,
    pub(super) tx: WriteTransaction<'tx, B>,
    mode: TransactionMode,
    pub(crate) runtime_state: std::sync::Arc<super::runtime_transaction::RuntimeTransactionState>,
    deferred_events: Vec<Box<dyn DeferredEventEmitter<B>>>,
    deferred_actions: Vec<Box<dyn PostCommitActionRunner<B>>>,
    hook_depth: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// The handle policies see while a [`Self::with_system_access`] scope is open.
    scoped_db: Option<Box<crate::db::Database<B>>>,
    /// The originating request of the mutation hook that is running, when a
    /// generated GraphQL mutation invoked it on a database that propagates
    /// request authority. It lives on the transaction, never on a `Database`.
    hook_request: Option<std::sync::Arc<crate::graphql::auth::HookRequestAuthority>>,
    /// Typed values attached by the code that began this transaction.
    extensions: TransactionExtensions,
    /// Tables whose PostgreSQL change journal recorder this transaction has verified.
    #[cfg_attr(
        not(all(feature = "postgres", not(any(feature = "sqlite", feature = "mssql")))),
        allow(dead_code)
    )]
    pub(crate) change_journal_verified_tables: Vec<&'static str>,
}

/// An explicit authority and the handle its policy decisions run on.
///
/// Internal to the ORM: a transaction's own checks build one from the
/// transaction, and pool-level repository paths from their `Database`.
pub(crate) struct PolicyView<'a, B: OrmBackend> {
    pub(crate) db: &'a crate::db::Database<B>,
    pub(crate) authority: crate::graphql::auth::PolicyAuthority<'a>,
}

impl<B: OrmBackend> Clone for PolicyView<'_, B> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<B: OrmBackend> Copy for PolicyView<'_, B> {}

impl<'a, B: OrmBackend> PolicyView<'a, B> {
    /// A handle's own authority: its named system access, if any.
    pub(crate) fn of(db: &'a crate::db::Database<B>) -> Self {
        Self {
            db,
            authority: db.policy_authority(),
        }
    }
}

/// The policy checks of one transaction's own operations; see
/// [`MutationContext::__policy`].
///
/// Entity and row decisions made through its methods run under the
/// transaction's authority. Everything else, including repository field
/// decisions and anything that takes a `&Database`, goes through `Deref` to
/// the transaction's plain handle and presents no originating request.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
#[doc(hidden)]
pub struct TransactionPolicyHandle<'tx, B: WriteBackend = DefaultWriteBackend> {
    db: crate::db::Database<B>,
    hook_request: Option<std::sync::Arc<crate::graphql::auth::HookRequestAuthority>>,
    /// Ties the handle to the transaction's lifetime, so it is not `'static`.
    _transaction: std::marker::PhantomData<&'tx ()>,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
impl<B: WriteBackend> std::ops::Deref for TransactionPolicyHandle<'_, B> {
    type Target = crate::db::Database<B>;

    fn deref(&self) -> &Self::Target {
        &self.db
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
impl<B: WriteBackend> TransactionPolicyHandle<'_, B> {
    pub(crate) fn view(&self) -> PolicyView<'_, B> {
        PolicyView {
            db: &self.db,
            authority: crate::graphql::auth::PolicyAuthority::new(
                self.db.system_access(),
                self.hook_request.as_deref(),
            ),
        }
    }

    pub async fn can_access_entity(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> async_graphql::Result<bool> {
        let view = self.view();
        view.db
            .can_access_entity_as(view.authority, ctx, entity_name, policy_key, kind, surface)
            .await
    }

    pub async fn ensure_entity_access(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> async_graphql::Result<()> {
        let view = self.view();
        view.db
            .ensure_entity_access_as(view.authority, ctx, entity_name, policy_key, kind, surface)
            .await
    }

    pub async fn can_read_row(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &(dyn std::any::Any + Send + Sync),
    ) -> async_graphql::Result<bool> {
        let view = self.view();
        view.db
            .can_read_row_as(view.authority, ctx, entity_name, policy_key, surface, row)
            .await
    }

    pub async fn can_write_row(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &(dyn std::any::Any + Send + Sync),
    ) -> async_graphql::Result<bool> {
        let view = self.view();
        view.db
            .can_write_row_as(view.authority, ctx, entity_name, policy_key, surface, row)
            .await
    }

    pub async fn ensure_writable_row(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &(dyn std::any::Any + Send + Sync),
    ) -> async_graphql::Result<()> {
        let view = self.view();
        view.db
            .ensure_writable_row_as(view.authority, ctx, entity_name, policy_key, surface, row)
            .await
    }

    pub async fn read_visibility<T: Entity + 'static>(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        surface: EntityAccessSurface,
    ) -> async_graphql::Result<super::ReadVisibility> {
        let view = self.view();
        view.db
            .read_visibility_as::<T>(view.authority, ctx, surface)
            .await
    }

    pub async fn authorize_write_target(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        read_policy: Option<&'static str>,
        write_policy: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &(dyn std::any::Any + Send + Sync),
    ) -> async_graphql::Result<bool> {
        let view = self.view();
        view.db
            .authorize_write_target_as(
                view.authority,
                ctx,
                entity_name,
                read_policy,
                write_policy,
                surface,
                row,
            )
            .await
    }
}

/// Compiles only while [`TransactionPolicyHandle`] is not `Clone`: a second
/// impl would make the trait selection below ambiguous.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
#[allow(dead_code)]
mod transaction_policy_handle_is_not_clone {
    trait AmbiguousIfClone<A> {
        fn check() {}
    }
    impl<T> AmbiguousIfClone<()> for T {}
    impl<T: Clone> AmbiguousIfClone<u8> for T {}
    fn assert<B: super::WriteBackend>() {
        <super::TransactionPolicyHandle<'static, B> as AmbiguousIfClone<_>>::check();
    }
}

/// Whether a statement run through [`MutationContext::execute`] changed rows.
///
/// Savepoint and session statements change no rows. A data-modifying
/// statement changed rows when its affected-row count is nonzero, which every
/// backend reports exactly for its own `INSERT`, `UPDATE`, `DELETE` and
/// `MERGE`. SQLite reports a stale count for any other statement, so those
/// (for example a SQL Server `SELECT ... INTO` batch, or host SQL) count as
/// writes.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
fn statement_changed_rows(sql: &str, rows_affected: u64) -> bool {
    let keyword = sql
        .trim_start()
        .split(|c: char| c.is_whitespace())
        .next()
        .unwrap_or("");
    let is = |keywords: &[&str]| {
        keywords
            .iter()
            .any(|candidate| keyword.eq_ignore_ascii_case(candidate))
    };
    if is(&[
        "SAVEPOINT",
        "RELEASE",
        "ROLLBACK",
        "SAVE",
        "BEGIN",
        "COMMIT",
        "SET",
    ]) {
        false
    } else if is(&["INSERT", "UPDATE", "DELETE", "MERGE", "REPLACE"]) {
        rows_affected > 0
    } else {
        true
    }
}

/// Tracks one generated write operation on a [`MutationContext`].
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
#[doc(hidden)]
pub struct WriteTracker {
    state: std::sync::Arc<super::runtime_transaction::RuntimeTransactionState>,
    start: usize,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
impl WriteTracker {
    /// Poison the transaction when the operation failed after changing rows.
    pub fn finish<T, E>(self, result: &Result<T, E>) {
        if result.is_err() && self.state.writes() != self.start {
            self.state.poison();
        }
    }
}

/// Narrow transaction-bound capability for regulated retention maintenance.
///
/// Values of this type can only be created by
/// [`Database::retention_transaction`](crate::db::Database::retention_transaction)
/// or its auth-aware counterpart. It intentionally exposes append/query
/// operations and generated bounded purge, but no raw executor or ordinary
/// update/delete surface.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub struct RetentionContext<'tx, B: WriteBackend = DefaultWriteBackend> {
    mutation: MutationContext<'tx, B>,
    poisoned: bool,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
/// Policy-aware read inside a [`MutationContext`] transaction.
///
/// It follows the [`RepositoryQuery`](super::query::RepositoryQuery) row-bound
/// contract: an explicit [`Self::limit`] is exact or refused with
/// `PAGE_LIMIT_EXCEEDED`, and an unlimited [`Self::fetch_all`] fails closed
/// when more rows than the database's maximum page limit match. When the row
/// policy decides rows in Rust, [`Self::limit`] and [`Self::offset`] count
/// visible rows, as on `RepositoryQuery`.
pub struct MutationQuery<'ctx, 'tx, T, B: WriteBackend = DefaultWriteBackend>
where
    T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    hook_ctx: &'ctx mut MutationContext<'tx, B>,
    scope: ReadScope<'ctx>,
    query: EntityQuery<T, B>,
    limit: Option<i64>,
    offset: i64,
    max_limit: Option<i64>,
    max_scanned_rows: Option<i64>,
}

/// The request a transaction-bound read is decided for. Ordinary
/// [`MutationQuery`] reads use the repository surface with no request; a
/// [`PostImageReader`] read uses the request and surface of the write it checks.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
#[derive(Clone, Copy)]
struct ReadScope<'a> {
    ctx: Option<&'a async_graphql::Context<'a>>,
    surface: EntityAccessSurface,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
impl ReadScope<'_> {
    fn repository() -> Self {
        Self {
            ctx: None,
            surface: EntityAccessSurface::Repository,
        }
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
impl<'ctx, 'tx, T, B> MutationQuery<'ctx, 'tx, T, B>
where
    B: WriteBackend,
    T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    fn new(hook_ctx: &'ctx mut MutationContext<'tx, B>) -> Self {
        Self::with_scope(hook_ctx, ReadScope::repository())
    }

    fn with_scope(hook_ctx: &'ctx mut MutationContext<'tx, B>, scope: ReadScope<'ctx>) -> Self {
        Self {
            hook_ctx,
            scope,
            query: EntityQuery::new(),
            limit: None,
            offset: 0,
            max_limit: None,
            max_scanned_rows: None,
        }
    }

    pub(super) fn matching_primary_key(mut self, values: &[SqlValue]) -> crate::Result<Self> {
        if values.len() != T::PRIMARY_KEYS.len() || values.is_empty() {
            return Err(crate::graphql::errors::sqlx_error_from_public(
                crate::graphql::errors::OrmPublicError::with_message(
                    crate::graphql::errors::OrmErrorCode::InvalidInput,
                    "a point read requires every primary-key value in key order",
                ),
            ));
        }
        for (column, value) in T::PRIMARY_KEYS.iter().zip(values) {
            let column = B::DIALECT.render_identifier_path(column);
            self.query = self
                .query
                .where_clause(&format!("{column} = ?"), value.clone());
        }
        Ok(self)
    }

    pub fn filter<F>(mut self, filter: F) -> Self
    where
        F: DatabaseFilter,
    {
        self.query = self.query.filter(&filter);
        self
    }

    pub fn order_by<O>(mut self, order: O) -> Self
    where
        O: DatabaseOrderBy,
    {
        self.query = self.query.order_by(&order);
        self
    }

    /// Add ordering terms in the order given: the first pair is the primary
    /// sort key. Each pair is one generated orderable field and a direction,
    /// and is applied exactly as one [`Self::order_by`] call, so the same
    /// orderable-field and read-policy checks apply and it composes with
    /// other ordering calls in call order.
    ///
    /// Use this, or chained `order_by` calls, when precedence matters: one
    /// generated `OrderByInput` value with several fields set always sorts in
    /// the entity's field declaration order.
    pub fn order_by_fields<K>(
        mut self,
        fields: impl IntoIterator<Item = (K, super::OrderDirection)>,
    ) -> Self
    where
        K: super::DatabaseOrderField,
    {
        for (field, direction) in fields {
            self = self.order_by(field.order(direction));
        }
        self
    }

    pub fn default_order(mut self) -> Self {
        self.query = self.query.default_order();
        self
    }

    /// Read at most `limit` rows, exactly. A limit above the database's
    /// maximum page limit fails with `PAGE_LIMIT_EXCEEDED` instead of being
    /// reduced; see [`PaginationConfig::checked_explicit_limit`](super::query::PaginationConfig::checked_explicit_limit).
    pub fn limit(mut self, limit: i64) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Override the database's maximum page limit for this read only.
    ///
    /// Trusted internal reads that carry their own bound use this instead of
    /// raising the maximum for every caller of the database. The read stays
    /// bounded: a [`Self::limit`] above `maximum` still fails with
    /// `PAGE_LIMIT_EXCEEDED`, and an unlimited `fetch_all` fails closed when
    /// more than `maximum` rows match. Never pass a value a client chose
    /// without validating it first. A negative `maximum` is treated as `0`.
    pub fn with_max_limit(mut self, maximum: i64) -> Self {
        self.max_limit = Some(maximum.max(0));
        self
    }

    /// Override the row scan budget for this read only; see
    /// [`PaginationConfig::max_scanned_rows`](super::query::PaginationConfig::max_scanned_rows).
    /// A negative `budget` is treated as `0`.
    pub fn with_max_scanned_rows(mut self, budget: i64) -> Self {
        self.max_scanned_rows = Some(budget.max(0));
        self
    }

    /// Skip `offset` matching rows, counted over visible rows when the row
    /// policy decides rows in Rust. A negative offset is treated as `0`.
    pub fn offset(mut self, offset: i64) -> Self {
        self.offset = offset.max(0);
        self
    }

    /// Apply `page.limit` with [`Self::limit`] and `page.offset` with
    /// [`Self::offset`].
    ///
    /// The page limit is not clamped. To apply GraphQL page semantics to a
    /// client-supplied page, resolve it first with
    /// [`PaginationConfig::resolve_page`](super::query::PaginationConfig::resolve_page).
    pub fn paginate(mut self, page: super::query::PageInput) -> Self {
        self.offset = page.offset();
        if let Some(limit) = page.limit {
            self.limit = Some(limit);
        }
        self
    }

    async fn ensure_read_access(
        view: PolicyView<'_, B>,
        scope: ReadScope<'_>,
    ) -> crate::Result<()> {
        let metadata = T::metadata();
        view.db
            .ensure_entity_access_as(
                view.authority,
                scope.ctx,
                metadata.entity_name,
                metadata.read_policy,
                EntityAccessKind::Read,
                scope.surface,
            )
            .await
            // Keep a refusal's public code (#617).
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)
    }

    fn bounded(
        query: EntityQuery<T, B>,
        bound: super::query::RepositoryBound,
        offset: i64,
    ) -> EntityQuery<T, B> {
        query.paginate(&super::query::PageInput {
            limit: bound.sql_limit(),
            offset: Some(offset),
        })
    }

    /// Read one SQL window and keep its readable rows. Also reports whether
    /// the row check refused any row of the window, and how many rows the
    /// window read.
    async fn fetch_window(
        &mut self,
        bound: super::query::RepositoryBound,
        offset: i64,
        byte_budget: Option<&mut usize>,
    ) -> crate::Result<(Vec<T>, bool, usize)> {
        let (rows, read) = if let Some(byte_budget) = byte_budget {
            let rows = self
                .query
                .fetch_candidates_in_transaction(
                    self.hook_ctx,
                    offset,
                    bound.sql_limit(),
                    Some(byte_budget),
                )
                .await?;
            let read = rows.len();
            (rows.into_iter().map(|(row, _)| row).collect(), read)
        } else if self.query.requires_in_memory_filtering() {
            // As on the plain path, every candidate is read and the residual
            // in-memory predicates filter them before the page is sliced; the
            // candidate count is kept for a later rescan's budget.
            let candidates = self
                .query
                .fetch_candidates_in_transaction(self.hook_ctx, 0, None, None)
                .await?;
            let read = candidates.len();
            (
                super::query::slice_matching_candidates(candidates, bound.sql_limit(), offset),
                read,
            )
        } else {
            let rows = Self::bounded(self.query.clone(), bound, offset)
                .fetch_read_query_in_transaction(self.hook_ctx)
                .await?;
            let read = rows.len();
            (rows, read)
        };
        bound.check_overflow(rows.len())?;
        let policy = self.hook_ctx.__policy();
        let database = &policy;
        let mut visible = Vec::with_capacity(rows.len());
        let mut refused = false;
        for row in rows {
            if repository_row_readable::<T, B>(database.view(), self.scope, &row).await? {
                ensure_repository_row_fields::<T, B>(database, self.scope, &row).await?;
                visible.push(row);
            } else {
                refused = true;
            }
        }
        Ok((visible, refused, read))
    }

    /// Serve one read. `take` is how many visible rows a bounded read returns.
    async fn fetch_visible(
        mut self,
        bound: super::query::RepositoryBound,
        take: Option<i64>,
        mut byte_budget: Option<&mut usize>,
    ) -> crate::Result<Vec<T>> {
        use super::query::{RowCheckMode, VisibleRowScan};
        // Resolve the read decision once. Its predicate narrows the base query,
        // so the initial SQL window and the scan both carry it.
        let policy = self.hook_ctx.__policy();
        let mode = super::query::repository_read_plan_as::<T, B>(
            policy.view(),
            self.scope.ctx,
            self.scope.surface,
            Some(&mut self.query),
        )
        .await?;
        // An empty page needs no read. Authorization, the read decision and
        // the limit are already checked, so a refused read is still refused.
        if take == Some(0) {
            return Ok(Vec::new());
        }
        // Without a residual check, the read is one window, as it always was.
        // The scan budget applies only once a scan is needed.
        let mut budget = self
            .hook_ctx
            .policy_database()
            .pagination_config()
            .with_read_scan_budget(self.max_scanned_rows)
            .max_scanned_rows;
        // A byte-bounded callback may refuse any row, even after a complete
        // SQL decision. Preflight its entire candidate range before decoding
        // or calling row policy. Fixed SQL reads keep the exact window.
        let preflight_scan = byte_budget.is_some()
            && (mode != RowCheckMode::Fixed || self.query.requires_in_memory_filtering());
        if mode != RowCheckMode::Residual && !preflight_scan {
            let (rows, refused, read) = self
                .fetch_window(bound, self.offset, byte_budget.as_deref_mut())
                .await?;
            if !(mode == RowCheckMode::Authoritative && refused && take.is_some()) {
                return Ok(rows);
            }
            // The rescan shares one budget with the window already read.
            budget =
                budget.map(|budget| budget.saturating_sub(i64::try_from(read).unwrap_or(i64::MAX)));
        }

        // One budget covers the whole scan. An unlimited read also keeps its
        // fail-closed maximum, counted before row policy; whichever bound is
        // reached first refuses the read.
        if let Some(remaining) = byte_budget {
            self.query
                .preflight_candidate_scan(self.hook_ctx, budget, remaining)
                .await?;
        }
        let overflow = match (take, bound) {
            (None, super::query::RepositoryBound::FailClosed(maximum)) => Some(maximum),
            _ => None,
        };
        let mut scan =
            VisibleRowScan::new(self.offset, take, budget).with_overflow_after_skip(overflow);
        let mut visible = Vec::new();
        while let Some(batch) = if preflight_scan {
            scan.next_size_checked_batch()?
        } else {
            scan.next_batch()?
        } {
            let rows = self
                .query
                .fetch_candidates_in_transaction(
                    self.hook_ctx,
                    batch.offset,
                    Some(batch.fetch),
                    None,
                )
                .await?;
            let fetched = rows.len();
            let mut examined = 0;
            let policy = self.hook_ctx.__policy();
            let database = &policy;
            for (row, matches) in rows.into_iter().take(batch.examine) {
                if !scan.wants_more() {
                    break;
                }
                examined += 1;
                scan.count_candidate(matches)?;
                let readable = matches
                    && repository_row_readable::<T, B>(database.view(), self.scope, &row).await?;
                if scan.record(readable) {
                    ensure_repository_row_fields::<T, B>(database, self.scope, &row).await?;
                    visible.push(row);
                }
            }
            scan.finish_batch(batch, fetched, examined);
        }
        Ok(visible)
    }

    /// Fetch every visible matching row, never a silently truncated subset.
    ///
    /// # Errors
    ///
    /// Returns `PAGE_LIMIT_EXCEEDED` for an explicit limit above the maximum,
    /// when no limit is set and more rows than the maximum match, or when the
    /// row scan budget runs out before the page is complete, plus the usual
    /// safe authorization and backend errors.
    pub async fn fetch_all(self) -> crate::Result<Vec<T>> {
        Self::ensure_read_access(self.hook_ctx.__policy().view(), self.scope).await?;
        let bound = self
            .hook_ctx
            .policy_database()
            .pagination_config()
            .with_read_maximum(self.max_limit)
            .repository_bound(self.limit)?;
        let take = match bound {
            super::query::RepositoryBound::Exact(limit) => Some(limit),
            _ => None,
        };
        self.fetch_visible(bound, take, None).await
    }

    /// Fetch a repository page after checking its candidate payload sizes.
    ///
    /// For reads requiring row callbacks or in-memory predicates, preflight all
    /// candidates through the scan ceiling and its look-ahead row, or until
    /// exhaustion. No payload is decoded and no per-row or per-field callback runs if
    /// that range exceeds the byte budget. A row callback can deny any row,
    /// so the preflight can include candidates beyond the returned page.
    ///
    /// The size probes and payload reads share the state-machine snapshot.
    /// The byte limit charges column representations and inline Rust row size.
    ///
    /// # Errors
    ///
    /// Fails closed when the byte budget is exceeded or when the read lacks an
    /// exact row limit, a state-machine transaction, or a supported backend.
    #[doc(hidden)]
    pub async fn fetch_sql_page_with_byte_limit(self, mut maximum: usize) -> crate::Result<Vec<T>> {
        use super::query::RepositoryBound;
        use crate::graphql::errors::{OrmErrorCode, OrmPublicError, sqlx_error_from_public};

        let policy = self.hook_ctx.__policy();
        let database = &policy;
        Self::ensure_read_access(database.view(), self.scope).await?;
        let bound = database
            .pagination_config()
            .with_read_maximum(self.max_limit)
            .repository_bound(self.limit)?;
        let RepositoryBound::Exact(limit) = bound else {
            return Err(sqlx_error_from_public(OrmPublicError::new(
                OrmErrorCode::InvalidInput,
            )));
        };
        if self.hook_ctx.transaction_mode() != TransactionMode::StateMachine {
            return Err(sqlx_error_from_public(OrmPublicError::new(
                OrmErrorCode::InvalidInput,
            )));
        }
        self.fetch_visible(bound, Some(limit), Some(&mut maximum))
            .await
    }

    /// Fetch the first visible row after [`Self::offset`].
    pub async fn fetch_one(self) -> crate::Result<Option<T>> {
        Self::ensure_read_access(self.hook_ctx.__policy().view(), self.scope).await?;
        let bound = self
            .hook_ctx
            .policy_database()
            .pagination_config()
            .with_read_maximum(self.max_limit)
            .repository_bound(self.limit)?
            .capped(1);
        let take = match bound {
            super::query::RepositoryBound::Exact(limit) => Some(limit.min(1)),
            _ => Some(1),
        };
        Ok(self
            .fetch_visible(bound, take, None)
            .await?
            .into_iter()
            .next())
    }

    pub async fn count(self) -> crate::Result<i64> {
        let metadata = T::metadata();
        self.hook_ctx
            .__policy()
            .ensure_entity_access(
                self.scope.ctx,
                metadata.entity_name,
                metadata.read_policy,
                EntityAccessKind::Read,
                self.scope.surface,
            )
            .await
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        let policy = self.hook_ctx.__policy();
        let database = &policy;
        let visibility = database
            .read_visibility::<T>(self.scope.ctx, self.scope.surface)
            .await
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        if visibility.requires_residual_checks()
            || (database.row_policy().is_some() && self.query.requires_in_memory_filtering())
        {
            return Err(super::query::residual_visibility_refused(
                "repository count reads require database-visible row-policy predicates",
            ));
        }
        let query = self.query;
        query
            .count_with_visibility_in_transaction(
                self.hook_ctx,
                visibility.predicate_expression().as_ref(),
            )
            .await
    }

    pub async fn exists(self) -> crate::Result<bool> {
        Ok(self.count().await? > 0)
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub struct WriteInputContext<'ctx, 'tx, B: WriteBackend = DefaultWriteBackend> {
    graphql_ctx: Option<&'ctx async_graphql::Context<'ctx>>,
    entity_name: &'static str,
    origin: WriteOrigin,
    database: Option<&'ctx crate::db::Database<B>>,
    mutation_ctx: Option<&'ctx mut MutationContext<'tx, B>>,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub struct WriteQuery<'ctx, 'write, 'tx, T, B: WriteBackend = DefaultWriteBackend>
where
    T: DatabaseEntity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    write_ctx: &'ctx mut WriteInputContext<'write, 'tx, B>,
    query: EntityQuery<T, B>,
    limit: Option<i64>,
    offset: i64,
    max_limit: Option<i64>,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
impl<'ctx, 'write, B> WriteInputContext<'ctx, 'write, B>
where
    B: WriteBackend,
{
    pub fn graphql(
        db: &'ctx crate::db::Database<B>,
        ctx: &'ctx async_graphql::Context<'ctx>,
        entity_name: &'static str,
    ) -> Self {
        Self {
            graphql_ctx: Some(ctx),
            entity_name,
            origin: WriteOrigin::GraphqlMutation,
            database: Some(db),
            mutation_ctx: None,
        }
    }

    pub fn repository(db: &'ctx crate::db::Database<B>, entity_name: &'static str) -> Self {
        Self {
            graphql_ctx: None,
            entity_name,
            origin: WriteOrigin::Repository,
            database: Some(db),
            mutation_ctx: None,
        }
    }

    pub fn internal(
        entity_name: &'static str,
        hook_ctx: &'ctx mut MutationContext<'write, B>,
    ) -> Self {
        Self {
            graphql_ctx: None,
            entity_name,
            origin: if hook_ctx
                .hook_depth
                .load(std::sync::atomic::Ordering::Relaxed)
                > 0
            {
                WriteOrigin::InternalMutationHook
            } else {
                WriteOrigin::Repository
            },
            database: None,
            mutation_ctx: Some(hook_ctx),
        }
    }

    /// Construct a GraphQL-origin write-input context on an already pinned
    /// mutation transaction.
    #[doc(hidden)]
    pub fn graphql_in_transaction(
        ctx: &'ctx async_graphql::Context<'ctx>,
        entity_name: &'static str,
        hook_ctx: &'ctx mut MutationContext<'write, B>,
    ) -> Self {
        Self {
            graphql_ctx: Some(ctx),
            entity_name,
            origin: WriteOrigin::GraphqlMutation,
            database: None,
            mutation_ctx: Some(hook_ctx),
        }
    }

    /// Construct a repository-origin write-input context on an already pinned
    /// mutation transaction.
    #[doc(hidden)]
    pub fn repository_in_transaction(
        entity_name: &'static str,
        hook_ctx: &'ctx mut MutationContext<'write, B>,
    ) -> Self {
        Self {
            graphql_ctx: None,
            entity_name,
            origin: WriteOrigin::Repository,
            database: None,
            mutation_ctx: Some(hook_ctx),
        }
    }

    pub fn graphql_ctx(&self) -> Option<&async_graphql::Context<'ctx>> {
        self.graphql_ctx
    }

    pub fn entity_name(&self) -> &'static str {
        self.entity_name
    }

    pub fn origin(&self) -> WriteOrigin {
        self.origin
    }

    /// Access the database for this write. A read snapshot refuses access.
    pub fn database(&self) -> crate::Result<&crate::db::Database<B>> {
        if let Some(db) = self.database {
            Ok(db)
        } else {
            self.mutation_ctx
                .as_deref()
                .expect("write input context missing database and mutation context")
                .database()
        }
    }

    pub fn actor<T>(&self) -> Option<T>
    where
        T: Clone + Send + Sync + 'static,
    {
        self.graphql_ctx
            .and_then(|ctx| ctx.data_opt::<T>())
            .cloned()
    }

    /// The typed transient input of the mutation being shaped; see
    /// [`MutationContext::transient_input`]. `None` outside a transaction.
    pub fn transient_input<T>(&self) -> Option<&T>
    where
        T: Send + Sync + 'static,
    {
        self.mutation_ctx.as_deref()?.transient_input::<T>()
    }

    pub fn auth_user(&self) -> async_graphql::Result<String> {
        self.graphql_ctx
            .ok_or_else(|| async_graphql::Error::new("missing GraphQL context for auth user"))?
            .auth_user_id()
    }

    pub fn auth_subject(&self) -> async_graphql::Result<AuthSubject> {
        self.graphql_ctx
            .ok_or_else(|| async_graphql::Error::new("missing GraphQL context for auth subject"))?
            .auth_subject()
    }

    pub fn query<'a, T>(&'a mut self) -> WriteQuery<'a, 'ctx, 'write, T, B>
    where
        T: DatabaseEntity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    {
        WriteQuery {
            write_ctx: self,
            query: EntityQuery::new(),
            limit: None,
            offset: 0,
            max_limit: None,
        }
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
impl<'ctx, 'write, 'tx, T, B> WriteQuery<'ctx, 'write, 'tx, T, B>
where
    B: WriteBackend,
    T: DatabaseEntity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    pub fn filter<F>(mut self, filter: F) -> Self
    where
        F: DatabaseFilter,
    {
        self.query = self.query.filter(&filter);
        self
    }

    pub fn order_by<O>(mut self, order: O) -> Self
    where
        O: DatabaseOrderBy,
    {
        self.query = self.query.order_by(&order);
        self
    }

    /// Add ordering terms in the order given: the first pair is the primary
    /// sort key. Each pair is one generated orderable field and a direction,
    /// and is applied exactly as one [`Self::order_by`] call, so the same
    /// orderable-field and read-policy checks apply and it composes with
    /// other ordering calls in call order.
    ///
    /// Use this, or chained `order_by` calls, when precedence matters: one
    /// generated `OrderByInput` value with several fields set always sorts in
    /// the entity's field declaration order.
    pub fn order_by_fields<K>(
        mut self,
        fields: impl IntoIterator<Item = (K, super::OrderDirection)>,
    ) -> Self
    where
        K: super::DatabaseOrderField,
    {
        for (field, direction) in fields {
            self = self.order_by(field.order(direction));
        }
        self
    }

    pub fn default_order(mut self) -> Self {
        self.query = self.query.default_order();
        self
    }

    /// Read at most `limit` rows, exactly. A limit above the database's
    /// maximum page limit fails with `PAGE_LIMIT_EXCEEDED` instead of being
    /// reduced; see [`PaginationConfig::checked_explicit_limit`](super::query::PaginationConfig::checked_explicit_limit).
    /// Without a limit the read is unbounded.
    pub fn limit(mut self, limit: i64) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Override the database's maximum page limit for this read only.
    ///
    /// Trusted internal reads that carry their own bound use this instead of
    /// raising the maximum for every caller of the database. The read stays
    /// bounded: a [`Self::limit`] above `maximum` still fails with
    /// `PAGE_LIMIT_EXCEEDED`, and an unlimited `fetch_all` fails closed when
    /// more than `maximum` rows match. Never pass a value a client chose
    /// without validating it first. A negative `maximum` is treated as `0`.
    pub fn with_max_limit(mut self, maximum: i64) -> Self {
        self.max_limit = Some(maximum.max(0));
        self
    }

    /// Skip `offset` matching rows. A negative offset is treated as `0`.
    pub fn offset(mut self, offset: i64) -> Self {
        self.offset = offset.max(0);
        self
    }

    /// Apply `page.limit` with [`Self::limit`] and `page.offset` with
    /// [`Self::offset`]. The page limit is not clamped.
    pub fn paginate(mut self, page: super::query::PageInput) -> Self {
        self.offset = page.offset();
        if let Some(limit) = page.limit {
            self.limit = Some(limit);
        }
        self
    }

    fn bounded_query(&self, cap: Option<i64>) -> crate::Result<EntityQuery<T, B>> {
        let limit = match self.limit {
            Some(limit) => Some(
                self.write_ctx
                    .database()?
                    .pagination_config()
                    .with_read_maximum(self.max_limit)
                    .checked_explicit_limit(limit)
                    .map_err(crate::graphql::errors::sqlx_error_from_public)?,
            ),
            None => None,
        };
        let limit = match (limit, cap) {
            (Some(limit), Some(cap)) => Some(limit.min(cap)),
            (limit, cap) => limit.or(cap),
        };
        // The limit is checked above, so both read paths apply it exactly.
        Ok(self.query.clone().paginate(&super::query::PageInput {
            limit,
            offset: Some(self.offset),
        }))
    }

    pub async fn fetch_all(self) -> crate::Result<Vec<T>> {
        let query = self.bounded_query(None)?;
        if let Some(hook_ctx) = self.write_ctx.mutation_ctx.as_deref_mut() {
            query.fetch_all_in_transaction(hook_ctx).await
        } else {
            query
                .fetch_all_with_auth_and_pagination(
                    self.write_ctx.database()?,
                    None,
                    super::query::PaginationConfig::unbounded(),
                )
                .await
        }
    }

    pub async fn fetch_one(self) -> crate::Result<Option<T>> {
        let query = self.bounded_query(Some(1))?;
        if let Some(hook_ctx) = self.write_ctx.mutation_ctx.as_deref_mut() {
            query.fetch_one_in_transaction(hook_ctx).await
        } else {
            Ok(query
                .fetch_all_with_auth_and_pagination(
                    self.write_ctx.database()?,
                    None,
                    super::query::PaginationConfig::unbounded(),
                )
                .await?
                .into_iter()
                .next())
        }
    }

    pub async fn count(self) -> crate::Result<i64> {
        let query = self.query;
        if let Some(hook_ctx) = self.write_ctx.mutation_ctx.as_deref_mut() {
            query.count_in_transaction(hook_ctx).await
        } else {
            query.count(self.write_ctx.database()?).await
        }
    }

    pub async fn exists(self) -> crate::Result<bool> {
        Ok(self.count().await? > 0)
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
impl<'tx, B> MutationContext<'tx, B>
where
    B: WriteBackend,
{
    /// Construct a context from a backend-owned transaction.
    #[doc(hidden)]
    pub fn new(db: &'tx crate::db::Database<B>, tx: B::Transaction<'tx>) -> Self {
        Self::new_with_mode(db, tx, TransactionMode::Default)
    }

    /// Construct a context with the backend-owned transaction's isolation
    /// intent.
    #[doc(hidden)]
    pub fn new_with_mode(
        db: &'tx crate::db::Database<B>,
        tx: B::Transaction<'tx>,
        mode: TransactionMode,
    ) -> Self {
        Self::with_write_transaction(db, WriteTransaction::Borrowed(tx), mode)
    }

    fn with_write_transaction(
        db: &'tx crate::db::Database<B>,
        tx: WriteTransaction<'tx, B>,
        mode: TransactionMode,
    ) -> Self {
        Self {
            identity: crate::db::fresh_identity(),
            write_invocation: None,
            db,
            tx,
            mode,
            runtime_state: Default::default(),
            deferred_events: Vec::new(),
            deferred_actions: Vec::new(),
            hook_depth: Default::default(),
            scoped_db: (mode == TransactionMode::ReadSnapshot)
                .then(|| Box::new(db.snapshot_policy_view())),
            hook_request: None,
            extensions: TransactionExtensions::default(),
            change_journal_verified_tables: Vec::new(),
        }
    }

    /// Begin a driver-neutral transaction for generated repository code.
    #[doc(hidden)]
    pub async fn begin(
        db: &'tx crate::db::Database<B>,
        mode: TransactionMode,
    ) -> crate::Result<Self> {
        Self::begin_inner(db, mode, None, false).await
    }

    /// Begin a driver-neutral transaction and install its database-visible
    /// authorization context before any statement is executed.
    #[doc(hidden)]
    pub async fn begin_with_auth(
        db: &'tx crate::db::Database<B>,
        mode: TransactionMode,
        auth: Option<&DbAuthContext>,
    ) -> crate::Result<Self> {
        Self::begin_inner(db, mode, auth, true).await
    }

    async fn begin_inner(
        db: &'tx crate::db::Database<B>,
        mode: TransactionMode,
        auth: Option<&DbAuthContext>,
        apply_auth: bool,
    ) -> crate::Result<Self> {
        async fn prepare<B: WriteBackend>(
            db: &crate::db::Database<B>,
            tx: &mut B::Transaction<'_>,
            auth: Option<&DbAuthContext>,
            apply_auth: bool,
        ) -> crate::Result<()> {
            if apply_auth {
                B::apply_auth_context_to_write_transaction(tx, auth).await?;
            }
            super::begin_change_journal_transaction(db, tx).await
        }

        mode.require_write()?;
        super::ensure_sql_write_allowed()?;
        let tx = if let Some(begin) = B::begin_owned_write_transaction(db.pool(), mode) {
            let mut tx = begin.await?;
            prepare::<B>(db, &mut tx, auth, apply_auth).await?;
            WriteTransaction::Owned(tx)
        } else {
            let mut tx = B::begin_write_transaction(db.pool(), mode).await?;
            prepare::<B>(db, &mut tx, auth, apply_auth).await?;
            WriteTransaction::Borrowed(tx)
        };
        Ok(Self::with_write_transaction(db, tx, mode))
    }

    /// Return the isolation intent used to create this pinned transaction.
    #[doc(hidden)]
    pub fn transaction_mode(&self) -> TransactionMode {
        self.mode
    }

    /// Reject an absent-key write decision unless the caller selected the
    /// portable state-machine isolation contract.
    #[doc(hidden)]
    pub fn require_state_machine(&self, operation: &'static str) -> crate::Result<()> {
        self.mode.require_write()?;
        if self.mode == TransactionMode::StateMachine {
            return Ok(());
        }
        Err(crate::graphql::errors::sqlx_error_from_public(
            crate::graphql::errors::OrmPublicError::new(
                crate::graphql::errors::OrmErrorCode::Conflict,
            )
            .with_internal(format!(
                "{operation} requires TransactionMode::StateMachine to fence an absent-key write decision"
            )),
        ))
    }

    /// Access the database handle in a write-capable transaction. Inside a
    /// [`Self::with_system_access`] scope it carries the scope's access label.
    ///
    /// A read snapshot refuses access because the pool could run SQL outside
    /// the pinned transaction. The refusal also causes the snapshot to fail.
    /// The originating mutation hook request is available through this
    /// context's operations.
    pub fn database(&self) -> crate::Result<&crate::db::Database<B>> {
        self.mode.require_write()?;
        Ok(self.policy_database())
    }

    pub(crate) fn policy_database(&self) -> &crate::db::Database<B> {
        match &self.scoped_db {
            Some(scoped) => scoped,
            None => self.db,
        }
    }

    pub(crate) fn validate_keyset_order(
        &self,
        order: &[super::KeysetOrderColumn],
    ) -> Result<(), crate::graphql::errors::OrmPublicError> {
        B::validate_keyset_order(self.db.pool(), order)
    }

    #[doc(hidden)]
    pub fn __keyset_pagination_config(&self) -> super::query::PaginationConfig {
        self.policy_database().pagination_config()
    }

    /// The policy checks of this transaction's own operations.
    ///
    /// The handle evaluates entity and row policies under this transaction's
    /// authority: the named access of [`Self::database`] and, while a
    /// mutation hook that a generated GraphQL mutation invoked is running on
    /// a database that propagates request authority, that request (outside a
    /// [`Self::with_system_access`] scope). It is not a `Database`: nothing
    /// can be written through it, it cannot be cloned, it borrows the
    /// transaction's lifetime so it cannot move into a spawned task, and it
    /// dereferences to a plain handle without the request or access to the
    /// pool in a read snapshot. For
    /// generated code only.
    #[doc(hidden)]
    pub fn __policy(&self) -> TransactionPolicyHandle<'tx, B> {
        TransactionPolicyHandle {
            db: self.policy_database().clone(),
            // A named scope replaces the originating request.
            hook_request: match self.scoped_db {
                Some(_) => None,
                None => self.hook_request.clone(),
            },
            _transaction: std::marker::PhantomData,
        }
    }

    /// Run `scope` with this transaction's writes and reads presenting a named
    /// [`SystemAccess`](crate::graphql::auth::SystemAccess) to policies.
    ///
    /// A mutation hook's nested writes reach entity, row and field policies
    /// without the originating request (`ctx = None`, the `Repository`
    /// surface), so a policy cannot tell them from any other in-process
    /// caller. Inside the scope, the handle those policies receive carries
    /// `access`: they read it with
    /// [`Database::system_access`](crate::db::Database::system_access), and
    /// repository field decisions receive it as
    /// `AccessContext::System`. The hook decides from the request it was given
    /// whether to open the scope, and the policy decides whether the named
    /// access may do the write. Nothing is granted by the label itself.
    ///
    /// The previous access is restored when `scope` completes. If the returned
    /// future is dropped before that, the transaction can no longer commit.
    pub async fn with_system_access<T, F>(
        &mut self,
        access: crate::graphql::auth::SystemAccess,
        scope: F,
    ) -> T
    where
        F: for<'a> FnOnce(&'a mut Self) -> futures::future::BoxFuture<'a, T>,
    {
        /// Poisons the transaction unless the scope ran to completion.
        struct Abandoned(
            std::sync::Arc<super::runtime_transaction::RuntimeTransactionState>,
            bool,
        );
        impl Drop for Abandoned {
            fn drop(&mut self) {
                if self.1 {
                    self.0.poison();
                }
            }
        }
        let scoped = Box::new(self.policy_database().clone().with_system_access(access));
        let previous = self.scoped_db.replace(scoped);
        let mut abandoned = Abandoned(self.runtime_state.clone(), true);
        let value = scope(self).await;
        abandoned.1 = false;
        self.scoped_db = previous;
        value
    }

    /// Attach a typed value to this transaction for its mutation hooks to
    /// read with [`Self::extension`], returning the value it replaces.
    ///
    /// The value belongs to this transaction only: it is dropped before the
    /// commit or rollback, and is never visible to deferred post-commit
    /// actions, queued events, other transactions, other handles or generated
    /// GraphQL resolvers. Only the code that began the transaction sets it,
    /// typically the callback of
    /// [`Database::transaction`](crate::db::Database::transaction).
    ///
    /// # Errors
    ///
    /// Refused with `CONFLICT` while a mutation hook is running: a hook reads
    /// extensions and cannot grant itself one.
    pub fn insert_extension<T>(
        &mut self,
        value: T,
    ) -> Result<Option<T>, crate::graphql::errors::OrmPublicError>
    where
        T: Send + Sync + 'static,
    {
        self.require_transaction_owner()?;
        Ok(self.extensions.insert(value))
    }

    /// The value of type `T` attached to this transaction, if any.
    pub fn extension<T>(&self) -> Option<&T>
    where
        T: Send + Sync + 'static,
    {
        self.extensions.get::<T>()
    }

    /// Remove and return the value of type `T` attached to this transaction.
    ///
    /// # Errors
    ///
    /// Refused with `CONFLICT` while a mutation hook is running.
    pub fn remove_extension<T>(
        &mut self,
    ) -> Result<Option<T>, crate::graphql::errors::OrmPublicError>
    where
        T: Send + Sync + 'static,
    {
        self.require_transaction_owner()?;
        Ok(self.extensions.remove::<T>())
    }

    /// The typed transient input of the mutation this transaction is running.
    ///
    /// A generated GraphQL mutation that declares
    /// `transient_input(type = "...")` stores its argument here before the
    /// input transform runs. Trusted code that owns the transaction can set
    /// one with [`Self::set_transient_input`], so the same hooks serve
    /// repository writes. The value is request data: it is never persisted,
    /// never part of a `Changed` event or the change journal, and is dropped
    /// with the transaction before the commit or rollback, so no deferred
    /// post-commit action or queued event sees it. It is kept apart from
    /// [`Self::extension`], which no request input can set.
    pub fn transient_input<T>(&self) -> Option<&T>
    where
        T: Send + Sync + 'static,
    {
        self.extensions
            .get::<TransientMutationInput<T>>()
            .map(|slot| &slot.0)
    }

    /// Attach a typed transient mutation input for this transaction's hooks
    /// and input transforms, returning the value it replaces.
    ///
    /// # Errors
    ///
    /// Refused with `CONFLICT` while a mutation hook is running.
    pub fn set_transient_input<T>(
        &mut self,
        value: T,
    ) -> Result<Option<T>, crate::graphql::errors::OrmPublicError>
    where
        T: Send + Sync + 'static,
    {
        self.require_transaction_owner()?;
        Ok(self
            .extensions
            .insert(TransientMutationInput(value))
            .map(|slot| slot.0))
    }

    /// Remove and return this transaction's transient input of type `T`.
    ///
    /// # Errors
    ///
    /// Refused with `CONFLICT` while a mutation hook is running.
    pub fn take_transient_input<T>(
        &mut self,
    ) -> Result<Option<T>, crate::graphql::errors::OrmPublicError>
    where
        T: Send + Sync + 'static,
    {
        self.require_transaction_owner()?;
        Ok(self
            .extensions
            .remove::<TransientMutationInput<T>>()
            .map(|slot| slot.0))
    }

    /// Whether the running `Before` hook may call
    /// [`Self::acknowledge_without_write`].
    pub fn can_acknowledge_without_write(&self) -> bool {
        matches!(
            self.extensions.get::<WriteAcknowledgement>(),
            Some(WriteAcknowledgement::Armed(depth))
                if *depth == self.hook_depth.load(std::sync::atomic::Ordering::Relaxed)
        )
    }

    /// Acknowledge the current request without writing: the generated
    /// mutation skips its statement, its `After` hook and its `Changed`
    /// event, commits whatever the hook itself wrote, and returns the locked
    /// existing row with no action.
    ///
    /// Only the `Before` hook of a generated GraphQL upsert whose entity
    /// declares `upsert_acknowledge = true` may call this, and only on the
    /// update branch, where a locked existing row is the answer. Use it to
    /// acknowledge an idempotent retry.
    ///
    /// # Errors
    ///
    /// Refused with `CONFLICT` everywhere else, including the insert branch,
    /// repository and transaction writes, other mutations, the `After` phase
    /// and the nested writes a hook makes. The refusal also marks the
    /// transaction refused: a hook that swallows the error cannot let the
    /// write through, because the commit then rolls back with `FORBIDDEN`. An
    /// acknowledgement is never silently replaced by a write.
    pub fn acknowledge_without_write(
        &mut self,
    ) -> Result<(), crate::graphql::errors::OrmPublicError> {
        if !self.can_acknowledge_without_write() {
            // A hook that ignores this error still cannot let the write
            // through: the transaction no longer commits.
            self.runtime_state.refuse_write();
            return Err(crate::graphql::errors::OrmPublicError::with_message(
                crate::graphql::errors::OrmErrorCode::Conflict,
                "this write cannot be acknowledged without writing",
            ));
        }
        self.extensions.insert(WriteAcknowledgement::Acknowledged);
        Ok(())
    }

    /// Let the next `Before` hook acknowledge this generated write.
    #[doc(hidden)]
    pub fn __arm_write_acknowledgement(&mut self) -> __WriteAcknowledgementScope {
        let depth = self.hook_depth.load(std::sync::atomic::Ordering::Relaxed) + 1;
        __WriteAcknowledgementScope(self.extensions.insert(WriteAcknowledgement::Armed(depth)))
    }

    /// Close an acknowledgement scope, reporting whether the hook used it.
    #[doc(hidden)]
    pub fn __finish_write_acknowledgement(&mut self, scope: __WriteAcknowledgementScope) -> bool {
        let state = match scope.0 {
            Some(previous) => self.extensions.insert(previous),
            None => self.extensions.remove::<WriteAcknowledgement>(),
        };
        matches!(state, Some(WriteAcknowledgement::Acknowledged))
    }

    /// Store a generated mutation's transient argument. Like
    /// [`Self::set_transient_input`], refused inside a mutation hook.
    #[doc(hidden)]
    pub fn __set_transient_input<T>(&mut self, value: T) -> async_graphql::Result<()>
    where
        T: Send + Sync + 'static,
    {
        self.require_transaction_owner()
            .map_err(crate::graphql::errors::OrmPublicError::into_graphql_error)?;
        self.extensions.insert(TransientMutationInput(value));
        Ok(())
    }

    /// Refuse a principal-bound upsert whose conflict lookup or write reached
    /// a row that does not hold exactly the bound key, or whose written row
    /// cannot be read back by that key. The refusal is the generic row-write
    /// denial, so it does not reveal that another principal's row exists, and
    /// it blocks the commit. Every such refusal is one identical response,
    /// reported as `refused` whether or not a statement had run: the
    /// transaction can no longer commit, so nothing was written either way.
    #[doc(hidden)]
    pub fn __refuse_principal_key_mismatch(
        &mut self,
        outcome: &crate::graphql::errors::MutationOutcomeTracker,
    ) -> async_graphql::Error {
        self.runtime_state.refuse_write();
        outcome.__ownership_refused();
        crate::graphql::errors::OrmPublicError::forbidden().into_graphql_error()
    }

    fn require_transaction_owner(&self) -> Result<(), crate::graphql::errors::OrmPublicError> {
        if self.hook_depth.load(std::sync::atomic::Ordering::Relaxed) > 0 {
            return Err(crate::graphql::errors::OrmPublicError::with_message(
                crate::graphql::errors::OrmErrorCode::Conflict,
                "transaction extensions are set by the code that began the transaction, not by a mutation hook",
            ));
        }
        Ok(())
    }

    pub fn actor<T>(&self, ctx: Option<&async_graphql::Context<'_>>) -> Option<T>
    where
        T: Clone + Send + Sync + 'static,
    {
        ctx.and_then(|ctx| ctx.data_opt::<T>()).cloned()
    }

    pub fn auth_user(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
    ) -> async_graphql::Result<String> {
        ctx.ok_or_else(|| async_graphql::Error::new("missing GraphQL context for auth user"))?
            .auth_user_id()
    }

    pub fn auth_subject(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
    ) -> async_graphql::Result<AuthSubject> {
        ctx.ok_or_else(|| async_graphql::Error::new("missing GraphQL context for auth subject"))?
            .auth_subject()
    }

    /// Run parameterized SQL on the pinned write transaction.
    ///
    /// Raw SQL is refused in read snapshots. Use the typed query and projection APIs there.
    #[doc(hidden)]
    pub async fn fetch_rows(
        &mut self,
        sql: &str,
        values: &[SqlValue],
    ) -> crate::Result<Vec<B::Row>> {
        self.mode.require_write()?;
        self.fetch_read_rows(sql, values).await
    }

    pub(crate) async fn fetch_read_rows(
        &mut self,
        sql: &str,
        values: &[SqlValue],
    ) -> crate::Result<Vec<B::Row>> {
        match &mut self.tx {
            WriteTransaction::Borrowed(tx) => B::fetch_rows_in_transaction(tx, sql, values).await,
            WriteTransaction::Owned(tx) => B::fetch_rows_in_transaction(tx, sql, values).await,
        }
    }

    /// Execute a bound statement on this context's pinned transaction.
    #[doc(hidden)]
    pub async fn execute(
        &mut self,
        sql: &str,
        values: &[SqlValue],
    ) -> crate::Result<B::WriteResult> {
        self.mode.require_write()?;
        super::ensure_sql_write_allowed()?;
        let result = match &mut self.tx {
            WriteTransaction::Borrowed(tx) => B::execute_in_transaction(tx, sql, values).await?,
            WriteTransaction::Owned(tx) => B::execute_in_transaction(tx, sql, values).await?,
        };
        if statement_changed_rows(sql, B::rows_affected(&result)) {
            self.runtime_state.note_write();
        }
        Ok(result)
    }

    /// Record a write that changed rows through [`Self::fetch_rows`], such as
    /// `UPDATE ... RETURNING`.
    #[doc(hidden)]
    pub fn __note_write(&self) {
        self.runtime_state.note_write();
    }

    /// Start tracking one generated write operation. If it then fails after
    /// changing rows, [`WriteTracker::finish`] makes this transaction
    /// uncommittable, so a caller cannot commit its partial effects.
    #[doc(hidden)]
    pub fn __track_writes(&self) -> WriteTracker {
        WriteTracker {
            state: self.runtime_state.clone(),
            start: self.runtime_state.writes(),
        }
    }

    /// Exact affected-row count for a backend write result.
    #[doc(hidden)]
    pub fn rows_affected(result: &B::WriteResult) -> u64 {
        B::rows_affected(result)
    }

    /// Execute the exact one-row-look-ahead selection used only by generated
    /// bounded mutations and retention maintenance.
    ///
    /// This is a macro/runtime implementation detail, not a repository read
    /// surface. It deliberately accepts [`MutationLimit`] instead of public
    /// pagination input, orders by the complete primary key, and rejects
    /// residual filters before execution.
    #[doc(hidden)]
    pub async fn __fetch_bounded_mutation_sentinel<T>(
        &mut self,
        query: EntityQuery<T, B>,
        limit: MutationLimit,
    ) -> crate::Result<Vec<T>>
    where
        T: DatabaseEntity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    {
        query
            .fetch_bounded_mutation_sentinel_in_transaction(self, limit)
            .await
    }

    /// Queue a typed event to be emitted on the [`Database`](crate::db::Database)'s event channel after
    /// this transaction commits. A rollback drops it.
    pub fn queue_event<T>(&mut self, event: T)
    where
        T: Clone + Send + Sync + 'static,
    {
        if super::ensure_write_allowed().is_ok() {
            self.deferred_events
                .push(Box::new(DeferredEvent::<T, B, false> {
                    event,
                    publish: crate::db::Database::emit_event,
                }));
        }
    }

    /// Queue an opted-in Changed witness for publication only after commit.
    #[doc(hidden)]
    pub fn queue_changed_replay<T>(&mut self, event: T, publish: fn(&crate::db::Database<B>, T))
    where
        T: Clone + Send + Sync + 'static,
    {
        if super::ensure_write_allowed().is_ok() {
            self.deferred_events
                .push(Box::new(DeferredEvent::<T, B, true> { event, publish }));
        }
    }

    /// Queue one event per type and key that an explicit drain holds until commit.
    pub(crate) fn queue_commit_only_event<T>(
        &mut self,
        event: T,
        key: crate::graphql::loaders::RelationKey,
    ) where
        T: Clone + Send + Sync + 'static,
    {
        if super::ensure_write_allowed().is_ok()
            && self
                .extensions
                .get_or_insert_default::<CommitOnlyEventKeys>()
                .0
                .insert((std::any::TypeId::of::<T>(), key))
        {
            self.deferred_events
                .push(Box::new(DeferredEvent::<T, B, true> {
                    event,
                    publish: crate::db::Database::emit_event,
                }));
        }
    }

    /// Register an action to run once, after this transaction commits.
    ///
    /// This is the after-commit callback for mutation hooks and for
    /// [`Database::transaction`](crate::db::Database::transaction) callbacks. Use it for work a rollback
    /// cannot undo or that must not hold the transaction open, such as waking a worker or calling a
    /// service. It is available on every write path that commits through a `MutationContext`: generated
    /// GraphQL creates, updates, deletes, upserts and bulk writes, repository helpers, and explicit
    /// transactions.
    ///
    /// - It never runs when the transaction rolls back, whether because a hook or the callback returned
    ///   an error, the database refused a write, or the commit failed. A bulk write is one transaction,
    ///   so a later row's failure discards the actions registered for earlier rows.
    /// - After a successful commit, queued `Changed` events are emitted first, then actions run one at a
    ///   time in registration order, and the write returns only after they finish. Generated GraphQL
    ///   resolvers call `notify_with` after that, so a handler runs after the actions.
    /// - The action receives a [`Database`](crate::db::Database), so reads through it see the committed
    ///   data. Copy anything it needs from the event before registering it, since it outlives the hook.
    /// - It runs at most once and is not persisted: a crash after commit loses it. Put work that must
    ///   happen in a durable job row written in the same transaction, and use the action only to wake
    ///   whatever processes that row.
    /// - A returned error does not change the committed result and does not stop the remaining
    ///   actions. Its text goes to [`PostCommitErrorHandler`] through
    ///   [`Database::report_post_commit_error`](crate::db::Database::report_post_commit_error), or to
    ///   a `tracing` error event on the `graphql_orm::post_commit` target if no handler is installed.
    pub fn defer<F, Fut, E>(&mut self, action: F)
    where
        F: FnOnce(crate::db::Database<B>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(), E>> + Send + 'static,
        E: std::fmt::Display + Send + 'static,
    {
        if super::ensure_write_allowed().is_err() {
            return;
        }
        self.deferred_actions.push(Box::new(DeferredAction {
            action: Some(action),
        }));
    }

    /// The `Database` handle this transaction was begun on, whatever scope
    /// is active.
    pub(super) fn __base_database(&self) -> &crate::db::Database<B> {
        self.db
    }

    /// This transaction's identity.
    pub(super) fn __identity(&self) -> u64 {
        self.identity
    }

    /// Mark this transaction as the one `invocation`'s root admission began.
    pub(super) fn __carry_write_invocation(
        &mut self,
        invocation: std::sync::Arc<super::write_pipeline::Invocation>,
    ) {
        self.write_invocation = Some(invocation);
    }

    /// Keep every queued event in the transaction until commit, including
    /// events queued by a hook that explicitly drains the queue.
    #[doc(hidden)]
    pub fn __hold_events_until_commit(&mut self) {
        self.extensions
            .get_or_insert_default::<HoldEventsUntilCommit>();
    }

    pub fn emit_queued_events(&mut self) {
        if self.extensions.get::<HoldEventsUntilCommit>().is_some() {
            return;
        }
        for event in self
            .deferred_events
            .extract_if(.., |event| !event.requires_commit())
        {
            event.emit(self.db);
        }
    }

    /// Whether a row this transaction wrote failed the row write policy.
    pub(crate) fn write_refused(&self) -> bool {
        self.runtime_state.write_refused()
    }

    pub(crate) fn runtime_cannot_commit(&self) -> bool {
        self.runtime_state.cannot_commit()
    }

    /// Check a row this transaction has just written against the row write
    /// policy. A refusal also blocks [`Self::commit_and_emit`], so a caller that
    /// ignores the error cannot commit the refused row.
    #[doc(hidden)]
    pub async fn __ensure_written_row(
        &mut self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        write_policy: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &(dyn std::any::Any + Send + Sync),
    ) -> async_graphql::Result<()> {
        // The written row and its reader use the transaction's current authority.
        self.mode
            .require_write()
            .map_err(crate::graphql::errors::graphql_error_from_sqlx)?;
        let policy_handle = self.__policy();
        let view = policy_handle.view();
        let result = if let Some(policy) = view
            .db
            .row_policy()
            .filter(|_| view.db.schema_policy().allows_entity_writes())
        {
            let reader = PostImageReader {
                transaction: self,
                scope: ReadScope { ctx, surface },
            };
            match policy
                .can_write_post_image(
                    view.authority,
                    ctx,
                    view.db,
                    entity_name,
                    write_policy,
                    surface,
                    row,
                    reader,
                )
                .await
            {
                Ok(true) => Ok(()),
                Ok(false) => {
                    Err(crate::graphql::errors::OrmPublicError::forbidden().into_graphql_error())
                }
                Err(error) => Err(error),
            }
        } else {
            policy_handle
                .ensure_writable_row(ctx, entity_name, write_policy, surface, row)
                .await
        };
        if result.is_err() {
            self.runtime_state.refuse_write();
        }
        result
    }

    /// Commit, emit queued events, and await deferred actions.
    ///
    /// A standalone generated write on a built-in backend keeps running
    /// this work once commit starts, even if the caller drops its future.
    /// That detached work is bounded and counted; see
    /// [`Database::drain_detached_writes`](crate::db::Database::drain_detached_writes).
    pub async fn commit_and_emit(self) -> crate::Result<()> {
        self.commit_and_emit_tracked(None).await
    }

    /// [`Self::commit_and_emit`], recording on `outcome` when the commit is
    /// sent and when it succeeded. A refusal that rolls back first leaves it
    /// where it was, since nothing was committed.
    #[doc(hidden)]
    pub async fn commit_and_emit_tracked(
        self,
        outcome: Option<&crate::graphql::errors::MutationOutcomeTracker>,
    ) -> crate::Result<()> {
        self.mode.require_write()?;
        if self.runtime_state.write_refused() {
            self.rollback().await?;
            return Err(crate::graphql::errors::sqlx_error_from_public(
                crate::graphql::errors::OrmPublicError::forbidden(),
            ));
        }
        if self.runtime_cannot_commit() {
            self.rollback().await?;
            return Err(crate::graphql::errors::sqlx_error_from_public(
                crate::graphql::errors::OrmPublicError::with_message(
                    crate::graphql::errors::OrmErrorCode::Conflict,
                    "unfinished or failed runtime work requires rollback",
                ),
            ));
        }
        let Self {
            identity: _,
            write_invocation: _,
            db,
            tx,
            mode: _,
            runtime_state: _,
            deferred_events,
            deferred_actions,
            hook_depth: _,
            scoped_db: _,
            hook_request: _,
            extensions,
            change_journal_verified_tables: _,
        } = self;
        // Transaction extensions end before the commit: nothing that runs
        // afterwards, including a deferred action, can observe one.
        drop(extensions);
        match tx {
            WriteTransaction::Borrowed(tx) => {
                Self::finish_commit(db, tx, outcome, deferred_events, deferred_actions, None).await
            }
            WriteTransaction::Owned(tx) => {
                let db = db.clone();
                let outcome = outcome.cloned();
                let gate = std::sync::Arc::new(DetachGate {
                    detached: std::sync::atomic::AtomicBool::new(false),
                    writes: db.detached_writes().clone(),
                });
                let driver_gate = gate.clone();
                finish_on_cancellation(gate, async move {
                    Self::finish_commit(
                        &db,
                        tx,
                        outcome.as_ref(),
                        deferred_events,
                        deferred_actions,
                        Some(&driver_gate),
                    )
                    .await
                })
                .await
            }
        }
    }

    async fn finish_commit(
        db: &crate::db::Database<B>,
        tx: B::Transaction<'_>,
        outcome: Option<&crate::graphql::errors::MutationOutcomeTracker>,
        events: Vec<Box<dyn DeferredEventEmitter<B>>>,
        actions: Vec<Box<dyn PostCommitActionRunner<B>>>,
        gate: Option<&DetachGate>,
    ) -> crate::Result<()> {
        if let Some(outcome) = outcome {
            outcome.commit_started();
        }
        tracing::trace!(
            target: "graphql_orm::write",
            "graphql-orm write transaction commit started"
        );
        B::commit_write_transaction(tx).await?;
        if let Some(outcome) = outcome {
            outcome.committed();
        }
        for event in events {
            event.emit(db);
        }
        // Once its caller is gone, a write takes one of the database's
        // detached turns before its next action and keeps it to the end.
        let mut turn = None;
        for action in actions {
            if turn.is_none()
                && let Some(gate) = gate.filter(|gate| gate.is_detached())
            {
                turn = Some(gate.writes.permit().await);
            }
            if let Err(error) = action.run(db.clone()).await {
                db.report_post_commit_error(error).await;
            }
        }
        Ok(())
    }

    /// Roll back and consume this transaction without emitting side effects.
    #[doc(hidden)]
    pub async fn rollback(mut self) -> crate::Result<()> {
        // Transaction extensions end with the transaction.
        self.extensions = TransactionExtensions::default();
        match self.tx {
            WriteTransaction::Borrowed(tx) => B::rollback_write_transaction(tx).await,
            WriteTransaction::Owned(tx) => B::rollback_write_transaction(tx).await,
        }
    }

    /// Run the installed mutation hook for `event`.
    ///
    /// The hook's nested operations present no originating request, whatever
    /// `ctx` is: only a generated GraphQL mutation attaches one, after its
    /// own admission.
    pub async fn run_mutation_hook<'a>(
        &'a mut self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        event: &'a MutationEvent,
    ) -> async_graphql::Result<()> {
        self.dispatch_mutation_hook(ctx, event, None, None).await
    }

    /// [`Self::run_mutation_hook`] for an entity-scoped generated or repository
    /// write.
    ///
    /// **Macro-internal.** Redacts `event.id` (for sensitive primary keys) and
    /// `event.changes` (for sensitive fields) only on the copy passed to the
    /// user hook, keeping the real row key intact for internal consumers such
    /// as the change journal.
    #[doc(hidden)]
    pub async fn __run_entity_mutation_hook<'a, T: Entity>(
        &'a mut self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        event: &'a MutationEvent,
    ) -> async_graphql::Result<()> {
        self.dispatch_mutation_hook(ctx, event, Some(T::repository_field_policies()), None)
            .await
    }

    /// [`Self::run_mutation_hook`] for a generated write: the hook dispatch
    /// step of the write pipeline (`write_pipeline`).
    ///
    /// **Macro-internal.** Host code uses [`Self::run_mutation_hook`].
    ///
    /// `request` is the originating GraphQL request and the authority its
    /// admission issued; a repository write passes `None`.
    ///
    /// A request is refused, before the hook runs, unless its authority was
    /// earned for `entity` under this request and field, on this
    /// transaction's `Database`, and is issued in this transaction for the
    /// row `id` and an event that reports `action`; a create must be
    /// dispatched in the transaction its invocation's root admission began.
    /// Each row dispatches each phase once.
    ///
    /// On a database that propagates request authority to hooks, the hook's
    /// operations on this transaction then present that request when it is
    /// still admitted to write the entity on the `GraphqlMutation` surface:
    /// the entity decision is asked again here. A nested invocation keeps the
    /// authority already presented.
    ///
    /// A [`GeneratedWriteAuthority`](super::GeneratedWriteAuthority) has no
    /// public constructor. Only the pipeline's admission issues one, so a
    /// caller that did not run it has no request to present.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub async fn __run_generated_write_hook(
        &mut self,
        entity: &super::GeneratedWriteEntity,
        request: Option<super::__GeneratedWriteRequestAuthority<'_, '_>>,
        phase: MutationPhase,
        action: ChangeAction,
        id: String,
        changes: Vec<MutationFieldValue>,
        before_state: Option<EntityState>,
        after_state: Option<EntityState>,
    ) -> async_graphql::Result<()> {
        if let Some((ctx, admitted)) = request {
            admitted.__require_dispatch(
                entity,
                ctx,
                self.db,
                self.identity,
                self.write_invocation.as_ref(),
                &phase,
                action,
                &id,
                &changes,
            )?;
        }
        let metadata = entity.metadata();
        let policies = entity.field_policies();
        let event = MutationEvent {
            phase,
            action,
            entity_name: entity.entity_name(),
            table_name: entity.table_name(),
            metadata,
            id,
            changes,
            before_state,
            after_state,
        };
        let ctx = request.map(|(ctx, _)| ctx);
        let presented = self
            .hook_request
            .as_ref()
            .is_some_and(|request| request.is_live());
        let authority = match request {
            Some((ctx, _))
                if self.db.propagates_request_authority_to_hooks()
                    && !presented
                    && self.db.mutation_hook().is_some()
                    && matches!(
                        self.db
                            .can_access_entity(
                                Some(ctx),
                                event.entity_name,
                                event.metadata.write_policy,
                                EntityAccessKind::Write,
                                EntityAccessSurface::GraphqlMutation,
                            )
                            .await,
                        Ok(true)
                    ) =>
            {
                Some(std::sync::Arc::new(
                    crate::graphql::auth::HookRequestAuthority::capture(ctx),
                ))
            }
            _ => None,
        };
        self.dispatch_mutation_hook(ctx, &event, Some(policies), authority)
            .await
    }

    async fn dispatch_mutation_hook<'a>(
        &'a mut self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        event: &'a MutationEvent,
        policies: Option<&'static [super::RepositoryFieldPolicyDef]>,
        authority: Option<std::sync::Arc<crate::graphql::auth::HookRequestAuthority>>,
    ) -> async_graphql::Result<()> {
        super::ensure_write_allowed()
            .map_err(crate::graphql::errors::OrmPublicError::into_graphql_error)?;
        if let Some(hook) = self.db.mutation_hook() {
            let redacted_event = policies
                .filter(|policies| entity_has_sensitive_fields(policies))
                .map(|policies| {
                    let mut copy = event.clone();
                    if entity_has_sensitive_primary_key(event.metadata, policies) {
                        copy.id = REDACTED_EVENT_VALUE.to_string();
                    }
                    copy.changes = redact_mutation_changes(event.metadata, policies, copy.changes);
                    copy
                });
            let hook_event = redacted_event.as_ref().unwrap_or(event);
            // Restore the origin even on refusal or cancellation, including nested hooks.
            struct HookDepth(std::sync::Arc<std::sync::atomic::AtomicUsize>);
            impl Drop for HookDepth {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
            self.hook_depth
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let _depth = HookDepth(self.hook_depth.clone());
            /// Revokes the authority when the invocation ends, however it ends.
            struct Revoke(Option<std::sync::Arc<crate::graphql::auth::HookRequestAuthority>>);
            impl Drop for Revoke {
                fn drop(&mut self) {
                    if let Some(authority) = &self.0 {
                        authority.revoke();
                    }
                }
            }
            let revoke = Revoke(authority);
            if let Some(authority) = &revoke.0 {
                self.hook_request = Some(authority.clone());
            }
            let result = hook.on_mutation(ctx, self, hook_event).await;
            if revoke.0.is_some() {
                self.hook_request = None;
            }
            drop(revoke);
            result?;
        }
        #[cfg(any(
            all(feature = "sqlite", not(any(feature = "postgres", feature = "mssql"))),
            all(feature = "postgres", not(any(feature = "sqlite", feature = "mssql")))
        ))]
        {
            // Internal change journal always receives the unredacted row key so
            // rows with sensitive primary keys stay distinct for incremental backups.
            super::backup::record_change_journal_event(self, event)
                .await
                .map_err(crate::graphql::errors::graphql_error_from_sqlx)?;
        }

        Ok(())
    }

    pub async fn insert<T>(
        &mut self,
        input: <T as MutationContextInsert<B>>::CreateInput,
    ) -> crate::Result<T>
    where
        T: MutationContextInsert<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::insert_in_mutation_context(self, input).await
    }

    pub async fn upsert<T>(
        &mut self,
        input: <T as MutationContextUpsert<B>>::UpsertInput,
    ) -> crate::Result<UpsertOutcome<T>>
    where
        T: MutationContextUpsert<B> + Entity,
    {
        self.require_state_machine("upsert")?;
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::upsert_in_mutation_context(self, input).await
    }

    pub async fn update_by_id<'a, T>(
        &'a mut self,
        id: &'a <T as MutationContextUpdateById<B>>::Id,
        input: <T as MutationContextUpdateById<B>>::UpdateInput,
    ) -> crate::Result<Option<T>>
    where
        T: MutationContextUpdateById<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::update_by_id_in_mutation_context(self, id, input).await
    }

    pub async fn update_where<T>(
        &mut self,
        where_input: <T as MutationContextUpdateWhere<B>>::WhereInput,
        input: <T as MutationContextUpdateWhere<B>>::UpdateInput,
    ) -> crate::Result<i64>
    where
        T: MutationContextUpdateWhere<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::update_where_in_mutation_context(self, where_input, input).await
    }

    /// Atomically update one versioned entity when its version and typed
    /// expected predicates match.
    pub async fn compare_and_swap<'a, T>(
        &'a mut self,
        id: &'a <T as MutationContextCompareAndSwap<B>>::Id,
        expected_version: i64,
        expected: <T as MutationContextCompareAndSwap<B>>::Expected,
        input: <T as MutationContextCompareAndSwap<B>>::UpdateInput,
    ) -> crate::Result<ConditionalUpdateOutcome<T>>
    where
        T: MutationContextCompareAndSwap<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::compare_and_swap_in_mutation_context(self, id, expected_version, expected, input).await
    }

    pub async fn delete_by_id<'a, T>(
        &'a mut self,
        id: &'a <T as MutationContextDeleteById<B>>::Id,
    ) -> crate::Result<bool>
    where
        T: MutationContextDeleteById<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::delete_by_id_in_mutation_context(self, id).await
    }

    pub async fn delete_where<T>(
        &mut self,
        where_input: <T as MutationContextDeleteWhere<B>>::WhereInput,
    ) -> crate::Result<i64>
    where
        T: MutationContextDeleteWhere<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::delete_where_in_mutation_context(self, where_input).await
    }

    pub fn query<'a, T>(&'a mut self) -> MutationQuery<'a, 'tx, T, B>
    where
        T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    {
        MutationQuery::new(self)
    }

    /// Start a transaction-bound read of a macro-generated typed projection.
    /// Only the projection's declared columns are selected and decoded.
    pub fn project<'a, P>(&'a mut self) -> super::query::TransactionProjectionQuery<'a, 'tx, P, B>
    where
        P: super::query::ReadProjection<B>,
    {
        super::query::TransactionProjectionQuery::new(self)
    }

    pub async fn find_by_id<'a, T>(
        &'a mut self,
        id: &'a <T as MutationContextFindById<B>>::Id,
    ) -> crate::Result<Option<T>>
    where
        T: MutationContextFindById<B> + Entity,
    {
        let metadata = T::metadata();
        self.__policy()
            .ensure_entity_access(
                None,
                metadata.entity_name,
                metadata.read_policy,
                EntityAccessKind::Read,
                EntityAccessSurface::Repository,
            )
            .await
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        let row = T::find_by_id_in_mutation_context(self, id).await?;
        let Some(row) = row else {
            return Ok(None);
        };
        if authorize_repository_row::<T, B>(self.__policy().view(), &row).await? {
            Ok(Some(row))
        } else {
            Ok(None)
        }
    }

    /// Read a complete key through the normal policy-aware query pipeline.
    #[doc(hidden)]
    pub async fn __gom_read_snapshot_key<T>(
        &mut self,
        values: &[SqlValue],
    ) -> crate::Result<Option<T>>
    where
        T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    {
        self.query::<T>()
            .matching_primary_key(values)?
            .fetch_one()
            .await
    }

    /// Find one entity by its complete generated primary-key value.
    pub async fn find_by_key<'a, T>(
        &'a mut self,
        key: &'a <T as MutationContextFindByKey<B>>::Key,
    ) -> crate::Result<Option<T>>
    where
        T: MutationContextFindByKey<B> + Entity,
    {
        let metadata = T::metadata();
        self.__policy()
            .ensure_entity_access(
                None,
                metadata.entity_name,
                metadata.read_policy,
                EntityAccessKind::Read,
                EntityAccessSurface::Repository,
            )
            .await
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        let row = T::find_by_key_in_mutation_context(self, key).await?;
        let Some(row) = row else {
            return Ok(None);
        };
        if authorize_repository_row::<T, B>(self.__policy().view(), &row).await? {
            Ok(Some(row))
        } else {
            Ok(None)
        }
    }

    /// Update one entity selected by its complete generated key.
    pub async fn update_by_key<'a, T>(
        &'a mut self,
        key: &'a <T as MutationContextUpdateByKey<B>>::Key,
        input: <T as MutationContextUpdateByKey<B>>::UpdateInput,
    ) -> crate::Result<Option<T>>
    where
        T: MutationContextUpdateByKey<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::update_by_key_in_mutation_context(self, key, input).await
    }

    /// Delete one entity selected by its complete generated key.
    pub async fn delete_by_key<'a, T>(
        &'a mut self,
        key: &'a <T as MutationContextDeleteByKey<B>>::Key,
    ) -> crate::Result<bool>
    where
        T: MutationContextDeleteByKey<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::delete_by_key_in_mutation_context(self, key).await
    }

    /// Insert unless the declared primary/unique target is already present.
    pub async fn insert_if_absent<T>(
        &mut self,
        input: <T as MutationContextInsertIfAbsent<B>>::CreateInput,
    ) -> crate::Result<InsertIfAbsentOutcome<T>>
    where
        T: MutationContextInsertIfAbsent<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::insert_if_absent_in_mutation_context(self, input).await
    }

    /// Update a typed match set only when it fits within an explicit ceiling.
    pub async fn update_where_bounded<T>(
        &mut self,
        where_input: <T as MutationContextBoundedUpdateWhere<B>>::WhereInput,
        input: <T as MutationContextBoundedUpdateWhere<B>>::UpdateInput,
        limit: MutationLimit,
    ) -> crate::Result<BoundedMutationOutcome>
    where
        T: MutationContextBoundedUpdateWhere<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::update_where_bounded_in_mutation_context(self, where_input, input, limit).await
    }

    /// Delete a typed match set only when it fits within an explicit ceiling.
    pub async fn delete_where_bounded<T>(
        &mut self,
        where_input: <T as MutationContextBoundedDeleteWhere<B>>::WhereInput,
        limit: MutationLimit,
    ) -> crate::Result<BoundedMutationOutcome>
    where
        T: MutationContextBoundedDeleteWhere<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::delete_where_bounded_in_mutation_context(self, where_input, limit).await
    }

    /// Atomically update a complete key plus an additional typed predicate.
    pub async fn update_if<T>(
        &mut self,
        key: &<T as MutationContextPredicateUpdate<B>>::Key,
        expected: <T as MutationContextPredicateUpdate<B>>::Expected,
        input: <T as MutationContextPredicateUpdate<B>>::UpdateInput,
    ) -> crate::Result<PredicateUpdateOutcome<T>>
    where
        T: MutationContextPredicateUpdate<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::update_if_in_mutation_context(self, key, expected, input).await
    }

    pub async fn keyset_page<T>(
        &mut self,
        filter: <T as MutationContextKeysetPage<B>>::Filter,
        page: crate::graphql::pagination::KeysetPageInput,
    ) -> Result<crate::graphql::pagination::Connection<T>, crate::graphql::errors::OrmPublicError>
    where
        T: MutationContextKeysetPage<B> + Entity,
    {
        let metadata = T::metadata();
        self.__policy()
            .ensure_entity_access(
                None,
                metadata.entity_name,
                metadata.read_policy,
                EntityAccessKind::Read,
                EntityAccessSurface::Repository,
            )
            .await
            .map_err(|error| {
                crate::graphql::errors::OrmPublicError::from(
                    crate::graphql::errors::sqlx_error_from_graphql(error),
                )
            })?;
        if page.include_total_count && self.policy_database().row_policy().is_some() {
            return Err(crate::graphql::errors::OrmPublicError::new(
                crate::graphql::errors::OrmErrorCode::AuthorizationMisconfigured,
            )
            .with_internal(
                "repository keyset total counts require a database-visible row policy",
            ));
        }
        let connection = T::keyset_page_in_mutation_context(self, filter, page).await?;
        for edge in &connection.edges {
            if !authorize_repository_row::<T, B>(self.__policy().view(), &edge.node)
                .await
                .map_err(crate::graphql::errors::OrmPublicError::from)?
            {
                return Err(crate::graphql::errors::OrmPublicError::forbidden());
            }
        }
        Ok(connection)
    }

    /// Reads a bounded forward or backward keyset connection inside the
    /// current transaction.
    pub async fn keyset_connection_page<T>(
        &mut self,
        filter: <T as MutationContextKeysetConnectionPage<B>>::Filter,
        page: crate::graphql::pagination::KeysetConnectionInput,
    ) -> Result<crate::graphql::pagination::Connection<T>, crate::graphql::errors::OrmPublicError>
    where
        T: MutationContextKeysetConnectionPage<B> + Entity,
    {
        let metadata = T::metadata();
        self.__policy()
            .ensure_entity_access(
                None,
                metadata.entity_name,
                metadata.read_policy,
                EntityAccessKind::Read,
                EntityAccessSurface::Repository,
            )
            .await
            .map_err(|error| {
                crate::graphql::errors::OrmPublicError::from(
                    crate::graphql::errors::sqlx_error_from_graphql(error),
                )
            })?;
        if page.include_total_count && self.policy_database().row_policy().is_some() {
            return Err(crate::graphql::errors::OrmPublicError::new(
                crate::graphql::errors::OrmErrorCode::AuthorizationMisconfigured,
            )
            .with_internal(
                "repository keyset total counts require a database-visible row policy",
            ));
        }
        let connection = T::keyset_connection_page_in_mutation_context(self, filter, page).await?;
        for edge in &connection.edges {
            if !authorize_repository_row::<T, B>(self.__policy().view(), &edge.node)
                .await
                .map_err(crate::graphql::errors::OrmPublicError::from)?
            {
                return Err(crate::graphql::errors::OrmPublicError::forbidden());
            }
        }
        Ok(connection)
    }
}

// Compatibility access for existing SQLx-backed generated write paths. New
// backend-neutral code uses `fetch_rows` and `execute`; MSSQL deliberately has
// no SQLx executor.
#[cfg(any(feature = "sqlite", feature = "postgres"))]
impl<'tx, B> MutationContext<'tx, B>
where
    B: super::SqlxBackend
        + WriteBackend<Transaction<'tx> = sqlx::Transaction<'tx, <B as super::SqlxBackend>::Database>>,
{
    #[doc(hidden)]
    pub fn executor(
        &mut self,
    ) -> crate::Result<&mut <<B as super::SqlxBackend>::Database as sqlx::Database>::Connection>
    {
        fn connection<'a, 'tx, B>(
            tx: &'a mut WriteTransaction<'tx, B>,
            borrowed: impl FnOnce(
                &'a mut B::Transaction<'tx>,
            ) -> &'a mut <B::Database as sqlx::Database>::Connection,
        ) -> &'a mut <B::Database as sqlx::Database>::Connection
        where
            B: super::SqlxBackend + WriteBackend,
        {
            match tx {
                WriteTransaction::Borrowed(tx) => borrowed(tx),
                // The bound for Transaction<'tx> cannot express the separate
                // 'static instantiation without restricting the method.
                WriteTransaction::Owned(tx) => (tx as &mut dyn Any)
                    .downcast_mut::<sqlx::Transaction<'static, B::Database>>()
                    .expect("an owned SQLx write transaction must use the SQLx driver type")
                    .as_mut(),
            }
        }

        self.mode.require_write()?;
        Ok(connection::<B>(&mut self.tx, sqlx::Transaction::as_mut))
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
impl<'tx, B> RetentionContext<'tx, B>
where
    B: super::TransactionBackend,
{
    pub(crate) fn new(mutation: MutationContext<'tx, B>) -> Self {
        Self {
            mutation,
            poisoned: false,
        }
    }

    async fn clear_context(&mut self) -> crate::Result<()> {
        match &mut self.mutation.tx {
            WriteTransaction::Borrowed(tx) => B::clear_retention_context(tx).await,
            WriteTransaction::Owned(tx) => B::clear_retention_context(tx).await,
        }
    }

    pub(crate) async fn commit_and_emit(mut self) -> crate::Result<()> {
        if self.poisoned {
            return Err(sqlx::Error::Protocol(
                "retention transaction cannot commit after a failed maintenance operation"
                    .to_string(),
            ));
        }
        self.clear_context().await?;
        self.mutation.commit_and_emit().await
    }

    pub(crate) async fn rollback(self) -> crate::Result<()> {
        self.mutation.rollback().await
    }

    pub(crate) fn write_refused(&self) -> bool {
        self.mutation.write_refused()
    }

    /// Append a row through the entity's normal generated insert path.
    ///
    /// This enables a host schema to record a separate redacted purge fact in
    /// the same atomic transaction without assigning application-specific
    /// audit semantics to the ORM.
    ///
    /// # Errors
    ///
    /// Returns an ORM error when authorization, transforms, hooks, generated
    /// SQL execution, or row decoding fails. The surrounding retention
    /// transaction is then rolled back when that error is returned.
    pub async fn insert<T>(
        &mut self,
        input: <T as MutationContextInsert<B>>::CreateInput,
    ) -> crate::Result<T>
    where
        T: MutationContextInsert<B> + Entity,
    {
        self.mutation.insert::<T>(input).await
    }

    /// Start a transaction-bound typed entity read.
    pub fn query<T>(&mut self) -> MutationQuery<'_, 'tx, T, B>
    where
        T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    {
        self.mutation.query::<T>()
    }

    /// Start a transaction-bound least-privilege projection read.
    pub fn project<P>(&mut self) -> super::query::TransactionProjectionQuery<'_, 'tx, P, B>
    where
        P: super::query::ReadProjection<B>,
    {
        self.mutation.project::<P>()
    }

    /// Purge a nonempty typed match set from an explicitly retention-enabled
    /// append-only entity, subject to an explicit nonzero maximum.
    ///
    /// # Errors
    ///
    /// Returns an ORM error if the entity or row policy denies access, the
    /// predicate is empty or cannot be rendered entirely by the database,
    /// trigger context or hooks fail, or selected and affected cardinality do
    /// not match exactly. Any error poisons the context so it cannot be caught
    /// and followed by a successful commit.
    pub async fn purge<T>(
        &mut self,
        filter: <T as RetentionPurge<B>>::Filter,
        limit: MutationLimit,
    ) -> crate::Result<RetentionPurgeOutcome>
    where
        T: RetentionPurge<B>,
    {
        let result = self.purge_inner::<T>(filter, limit).await;
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    async fn purge_inner<T>(
        &mut self,
        filter: <T as RetentionPurge<B>>::Filter,
        limit: MutationLimit,
    ) -> crate::Result<RetentionPurgeOutcome>
    where
        T: RetentionPurge<B>,
    {
        let metadata = T::metadata();
        let Some(policy) = metadata.retention_policy else {
            return Err(sqlx::Error::Protocol(
                "entity is not enabled for retention purge".to_string(),
            ));
        };
        self.mutation
            .database()?
            .ensure_entity_access(
                None,
                metadata.entity_name,
                Some(policy),
                EntityAccessKind::Write,
                EntityAccessSurface::RetentionMaintenance,
            )
            .await
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        // A declared write policy needs its row provider here too, before selection.
        self.mutation
            .database()?
            .ensure_row_write_provider(metadata.entity_name, metadata.write_policy)
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        if filter.is_empty() {
            return Err(sqlx::Error::Protocol(
                "retention purge requires a non-empty typed filter".to_string(),
            ));
        }
        let query = EntityQuery::<T, B>::new().filter_with_entity_matching(&filter);
        let rows = query
            .fetch_retention_sentinel_in_transaction(&mut self.mutation, limit)
            .await?;
        let maximum = usize::try_from(limit.get()).map_err(|_| {
            sqlx::Error::Protocol("retention purge limit conversion overflow".to_string())
        })?;
        if rows.len() > maximum {
            return Ok(RetentionPurgeOutcome::LimitExceeded {
                maximum: limit.get(),
            });
        }

        let mut states = Vec::with_capacity(rows.len());
        for entity in &rows {
            self.mutation
                .database()?
                .ensure_writable_row(
                    None,
                    metadata.entity_name,
                    metadata.write_policy,
                    EntityAccessSurface::RetentionMaintenance,
                    entity as &(dyn Any + Send + Sync),
                )
                .await
                .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
            let state = entity_state_for_entity(entity)?;
            self.mutation
                .__run_entity_mutation_hook::<T>(
                    None,
                    &MutationEvent {
                        phase: MutationPhase::Before,
                        action: ChangeAction::Deleted,
                        entity_name: metadata.entity_name,
                        table_name: metadata.table_name,
                        metadata,
                        id: entity.retention_event_id(),
                        changes: Vec::new(),
                        before_state: Some(state.clone()),
                        after_state: None,
                    },
                )
                .await
                .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
            states.push(state);
        }

        match &mut self.mutation.tx {
            WriteTransaction::Borrowed(tx) => B::set_retention_context(tx, T::TABLE_NAME).await?,
            WriteTransaction::Owned(tx) => B::set_retention_context(tx, T::TABLE_NAME).await?,
        }
        let (sql, values) = EntityQuery::<T, B>::new()
            .filter(&filter)
            .try_build_delete_sql()?;
        let execution = self.mutation.execute(&sql, &values).await;
        let cleared = self.clear_context().await;
        let result = execution?;
        cleared?;
        let affected = B::rows_affected(&result);
        let selected = u64::try_from(rows.len()).map_err(|_| {
            sqlx::Error::Protocol("retention purge selected-row count overflow".to_string())
        })?;
        if affected != selected {
            return Err(sqlx::Error::Protocol(format!(
                "retention purge cardinality changed: selected {}, deleted {affected}",
                rows.len(),
            )));
        }

        for (entity, state) in rows.iter().zip(states) {
            self.mutation
                .__run_entity_mutation_hook::<T>(
                    None,
                    &MutationEvent {
                        phase: MutationPhase::After,
                        action: ChangeAction::Deleted,
                        entity_name: metadata.entity_name,
                        table_name: metadata.table_name,
                        metadata,
                        id: entity.retention_event_id(),
                        changes: Vec::new(),
                        before_state: Some(state),
                        after_state: None,
                    },
                )
                .await
                .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
            T::retention_queue_changed_event(&mut self.mutation, entity).await?;
        }

        let affected = u32::try_from(affected).map_err(|_| {
            sqlx::Error::Protocol("retention purge affected-row count overflow".to_string())
        })?;
        self.mutation.queue_event(RetentionPurgeEvent {
            entity_name: metadata.entity_name,
            table_name: metadata.table_name,
            affected,
        });
        Ok(RetentionPurgeOutcome::Purged { affected })
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
async fn authorize_repository_row<T, B>(view: PolicyView<'_, B>, row: &T) -> crate::Result<bool>
where
    T: Entity,
    B: WriteBackend,
{
    if !repository_row_readable::<T, B>(view, ReadScope::repository(), row).await? {
        return Ok(false);
    }
    ensure_repository_row_fields::<T, B>(view.db, ReadScope::repository(), row).await?;
    Ok(true)
}

/// The row half of [`authorize_repository_row`]: whether the row policy lets
/// `scope` read `row`.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
async fn repository_row_readable<T, B>(
    view: PolicyView<'_, B>,
    scope: ReadScope<'_>,
    row: &T,
) -> crate::Result<bool>
where
    T: Entity,
    B: WriteBackend,
{
    let metadata = T::metadata();
    let record = row.repository_policy_record();
    let db = view.db;
    if db.row_policy().is_some() {
        let record = record.ok_or_else(|| {
            crate::graphql::errors::sqlx_error_from_public(
                crate::graphql::errors::OrmPublicError::new(
                    crate::graphql::errors::OrmErrorCode::AuthorizationMisconfigured,
                )
                .with_internal(
                    "entity does not expose the generated repository policy-record capability",
                ),
            )
        })?;
        if !db
            .can_read_row_as(
                view.authority,
                scope.ctx,
                metadata.entity_name,
                metadata.read_policy,
                scope.surface,
                record,
            )
            .await
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The field half of [`authorize_repository_row`], for a row already readable.
/// A read made for a GraphQL request asks the field policy's GraphQL read
/// decision with that request; otherwise the repository field decision.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
async fn ensure_repository_row_fields<T, B>(
    db: &crate::db::Database<B>,
    scope: ReadScope<'_>,
    row: &T,
) -> crate::Result<()>
where
    T: Entity,
    B: WriteBackend,
{
    let metadata = T::metadata();
    let record = row.repository_policy_record();
    if let Some(ctx) = scope.ctx {
        for field in T::repository_field_policies() {
            db.ensure_readable_field(
                ctx,
                metadata.entity_name,
                field.api_name,
                field.read_policy,
                record,
            )
            .await
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        }
        return Ok(());
    }
    for field in T::repository_field_policies() {
        db.ensure_repository_readable_field(
            None,
            metadata.entity_name,
            field.api_name,
            field.read_policy,
            record,
        )
        .await
        .map_err(crate::graphql::errors::sqlx_error_from_public)?;
    }
    Ok(())
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub(super) async fn ensure_transaction_entity_write_access<T: Entity, B: WriteBackend>(
    view: PolicyView<'_, B>,
) -> crate::Result<()> {
    super::ensure_sql_write_allowed()?;
    let metadata = T::metadata();
    view.db
        .ensure_entity_access_as(
            view.authority,
            None,
            metadata.entity_name,
            metadata.write_policy,
            EntityAccessKind::Write,
            EntityAccessSurface::Repository,
        )
        .await
        .map_err(crate::graphql::errors::sqlx_error_from_graphql)
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub trait MutationHook<B: WriteBackend = DefaultWriteBackend>: Send + Sync {
    fn on_mutation<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        hook_ctx: &'a mut MutationContext<'_, B>,
        event: &'a MutationEvent,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<()>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub trait MutationContextInsert<B: WriteBackend = DefaultWriteBackend>: Sized {
    type CreateInput;

    fn insert_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        input: Self::CreateInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<Self>>;
}

/// Macro-generated capability implemented only for append-only entities that
/// explicitly declare a dedicated retention policy.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub trait RetentionPurge<B: super::TransactionBackend = DefaultWriteBackend>:
    Entity + FromSqlRow<B> + serde::Serialize + Clone + Send + Sync + 'static
{
    /// Generated typed filter belonging to this exact entity.
    type Filter: DatabaseFilter + Clone + Send + Sync + 'static;

    #[doc(hidden)]
    fn retention_event_id(&self) -> String;

    #[doc(hidden)]
    fn retention_queue_changed_event<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        entity: &'a Self,
    ) -> futures::future::BoxFuture<'a, crate::Result<()>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub trait MutationContextUpsert<B: WriteBackend = DefaultWriteBackend>: Sized {
    type UpsertInput;

    fn upsert_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        input: Self::UpsertInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<UpsertOutcome<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub trait MutationContextUpdateById<B: WriteBackend = DefaultWriteBackend>: Sized {
    type Id;
    type UpdateInput;

    fn update_by_id_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        id: &'a Self::Id,
        input: Self::UpdateInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<Option<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub trait MutationContextUpdateWhere<B: WriteBackend = DefaultWriteBackend>: Sized {
    type WhereInput;
    type UpdateInput;

    fn update_where_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        where_input: Self::WhereInput,
        input: Self::UpdateInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<i64>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub trait MutationContextCompareAndSwap<B: WriteBackend = DefaultWriteBackend>: Sized {
    type Id;
    type Expected;
    type UpdateInput;

    fn compare_and_swap_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        id: &'a Self::Id,
        expected_version: i64,
        expected: Self::Expected,
        input: Self::UpdateInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<ConditionalUpdateOutcome<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub trait MutationContextDeleteById<B: WriteBackend = DefaultWriteBackend>: Sized {
    type Id;

    fn delete_by_id_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        id: &'a Self::Id,
    ) -> futures::future::BoxFuture<'a, crate::Result<bool>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub trait MutationContextDeleteWhere<B: WriteBackend = DefaultWriteBackend>: Sized {
    type WhereInput;

    fn delete_where_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        where_input: Self::WhereInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<i64>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub trait MutationContextFindById<B: WriteBackend = DefaultWriteBackend>: Sized {
    type Id;

    fn find_by_id_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        id: &'a Self::Id,
    ) -> futures::future::BoxFuture<'a, crate::Result<Option<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub trait MutationContextFindByKey<B: WriteBackend = DefaultWriteBackend>: Sized {
    type Key;

    fn find_by_key_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        key: &'a Self::Key,
    ) -> futures::future::BoxFuture<'a, crate::Result<Option<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub trait MutationContextUpdateByKey<B: WriteBackend = DefaultWriteBackend>: Sized {
    type Key;
    type UpdateInput;

    fn update_by_key_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        key: &'a Self::Key,
        input: Self::UpdateInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<Option<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub trait MutationContextDeleteByKey<B: WriteBackend = DefaultWriteBackend>: Sized {
    type Key;

    fn delete_by_key_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        key: &'a Self::Key,
    ) -> futures::future::BoxFuture<'a, crate::Result<bool>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub trait MutationContextInsertIfAbsent<B: WriteBackend = DefaultWriteBackend>: Sized {
    type CreateInput;

    fn insert_if_absent_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        input: Self::CreateInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<InsertIfAbsentOutcome<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub trait MutationContextBoundedUpdateWhere<B: WriteBackend = DefaultWriteBackend>: Sized {
    type WhereInput;
    type UpdateInput;

    fn update_where_bounded_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        where_input: Self::WhereInput,
        input: Self::UpdateInput,
        limit: MutationLimit,
    ) -> futures::future::BoxFuture<'a, crate::Result<BoundedMutationOutcome>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub trait MutationContextBoundedDeleteWhere<B: WriteBackend = DefaultWriteBackend>: Sized {
    type WhereInput;

    fn delete_where_bounded_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        where_input: Self::WhereInput,
        limit: MutationLimit,
    ) -> futures::future::BoxFuture<'a, crate::Result<BoundedMutationOutcome>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub trait MutationContextPredicateUpdate<B: WriteBackend = DefaultWriteBackend>: Sized {
    type Key;
    type Expected;
    type UpdateInput;

    fn update_if_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        key: &'a Self::Key,
        expected: Self::Expected,
        input: Self::UpdateInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<PredicateUpdateOutcome<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub trait MutationContextKeysetPage<B: WriteBackend = DefaultWriteBackend>: Sized {
    type Filter;

    fn keyset_page_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        filter: Self::Filter,
        page: crate::graphql::pagination::KeysetPageInput,
    ) -> futures::future::BoxFuture<
        'a,
        Result<
            crate::graphql::pagination::Connection<Self>,
            crate::graphql::errors::OrmPublicError,
        >,
    >;
}

/// Generated repository contract for bounded bidirectional keyset reads.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub trait MutationContextKeysetConnectionPage<B: WriteBackend = DefaultWriteBackend>:
    Sized
{
    /// Generated typed filter.
    type Filter;

    /// Reads one bounded keyset connection in an existing transaction.
    fn keyset_connection_page_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        filter: Self::Filter,
        page: crate::graphql::pagination::KeysetConnectionInput,
    ) -> futures::future::BoxFuture<
        'a,
        Result<
            crate::graphql::pagination::Connection<Self>,
            crate::graphql::errors::OrmPublicError,
        >,
    >;
}

/// Safe client-visible failure of one post-commit notification.
/// A notification failure never changes the committed bulk row count.
#[derive(Debug, Clone, async_graphql::SimpleObject)]
#[graphql(shareable)]
pub struct NotificationError {
    /// Authored message, or a masked internal error category.
    pub message: String,
    /// Optional authored code, or a safe internal error code.
    pub code: Option<String>,
}

impl NotificationError {
    /// Convert an already-sanitized GraphQL error to the additive bulk payload.
    pub fn from_graphql_error(error: async_graphql::Error) -> Self {
        let code = error
            .extensions
            .as_ref()
            .and_then(|ext| ext.get("code"))
            .and_then(|value| match value {
                async_graphql::Value::String(code) => Some(code.clone()),
                _ => None,
            });
        Self {
            message: error.message,
            code,
        }
    }
}

/// Receives errors from work performed after a successful database commit.
pub trait PostCommitErrorHandler<B: OrmBackend = DefaultBackend>: Send + Sync {
    fn on_post_commit_error<'a>(
        &'a self,
        db: &'a crate::db::Database<B>,
        error: &'a str,
    ) -> futures::future::BoxFuture<'a, ()>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntityAccessKind {
    Read,
    Write,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntityAccessSurface {
    GraphqlQuery,
    GraphqlMutation,
    GraphqlSubscription,
    GraphqlRelation,
    Repository,
    /// Host-only bounded retention maintenance. This surface is never used by
    /// generated GraphQL roots or ordinary repository transactions.
    RetentionMaintenance,
}

/// Which authenticated subjects a [`ScopeEntityPolicy`] admits for one access kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeRequirement {
    /// Admit any authenticated subject, whatever scopes it holds.
    AnyAuthenticated,
    /// Admit a subject holding at least one of these exact scopes. An empty
    /// list admits no subject.
    AnyOf(&'static [&'static str]),
}

impl ScopeRequirement {
    fn admits(self, subject: &crate::graphql::auth::AuthSubject) -> bool {
        match self {
            Self::AnyAuthenticated => true,
            Self::AnyOf(scopes) => scopes.iter().any(|scope| subject.has_scope(scope)),
        }
    }
}

/// Entity policy helper that gates generated access by exact scope strings.
///
/// `ScopeEntityPolicy` is intentionally backend- and auth-crate agnostic. It
/// reads [`AuthSubject`](crate::graphql::auth::AuthSubject) from the
/// `async-graphql` context through [`AuthExt`](crate::graphql::auth::AuthExt)
/// and matches scopes exactly; wildcard or hierarchical semantics belong in an
/// optional application/auth integration layer, not in database RLS.
///
/// An empty scope list denies that access kind. Admitting any authenticated
/// subject is explicit: [`ScopeEntityPolicy::authenticated`], or
/// [`ScopeRequirement::AnyAuthenticated`] through
/// [`ScopeEntityPolicy::with_read`] and [`ScopeEntityPolicy::with_write`]. A
/// request without a subject is never admitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScopeEntityPolicy {
    /// Subjects admitted for read access.
    pub read: ScopeRequirement,
    /// Subjects admitted for write access.
    pub write: ScopeRequirement,
    /// Return an unauthenticated error when no subject is present. Otherwise
    /// the policy denies the request and host policies decide the response.
    pub require_auth: bool,
}

impl ScopeEntityPolicy {
    /// Create a policy that requires auth and exact scope matches. An empty
    /// list denies that access kind.
    pub const fn new(
        read_scopes: &'static [&'static str],
        write_scopes: &'static [&'static str],
    ) -> Self {
        Self {
            read: ScopeRequirement::AnyOf(read_scopes),
            write: ScopeRequirement::AnyOf(write_scopes),
            require_auth: true,
        }
    }

    /// Create a policy that admits any authenticated subject for reads and
    /// writes, whatever scopes it holds.
    pub const fn authenticated() -> Self {
        Self {
            read: ScopeRequirement::AnyAuthenticated,
            write: ScopeRequirement::AnyAuthenticated,
            require_auth: true,
        }
    }

    /// Create a policy that denies, rather than fails, when auth is absent,
    /// so host policies decide the response. An empty list denies that access
    /// kind.
    pub const fn optional(
        read_scopes: &'static [&'static str],
        write_scopes: &'static [&'static str],
    ) -> Self {
        Self {
            read: ScopeRequirement::AnyOf(read_scopes),
            write: ScopeRequirement::AnyOf(write_scopes),
            require_auth: false,
        }
    }

    /// Replace the read requirement.
    pub const fn with_read(mut self, read: ScopeRequirement) -> Self {
        self.read = read;
        self
    }

    /// Replace the write requirement.
    pub const fn with_write(mut self, write: ScopeRequirement) -> Self {
        self.write = write;
        self
    }

    fn decide(
        &self,
        subject: Option<&crate::graphql::auth::AuthSubject>,
        kind: EntityAccessKind,
    ) -> async_graphql::Result<bool> {
        let requirement = match kind {
            EntityAccessKind::Read => self.read,
            EntityAccessKind::Write => self.write,
        };
        let Some(subject) = subject else {
            if self.require_auth {
                return Err(
                    crate::graphql::errors::OrmPublicError::unauthenticated().into_graphql_error()
                );
            }
            return Ok(false);
        };
        Ok(requirement.admits(subject))
    }
}

impl<B: OrmBackend> EntityPolicy<B> for ScopeEntityPolicy {
    fn can_access_entity<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a crate::db::Database<B>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        kind: EntityAccessKind,
        _surface: EntityAccessSurface,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move { self.decide(ctx.and_then(AuthExt::auth_subject_opt).as_ref(), kind) })
    }

    /// With a GraphQL request the decision is the one above. A mutation
    /// hook's nested operation has no request; when the host opted in to
    /// propagating the originating request, its subject is held to the same
    /// requirement. Nothing else is read from `authority`: a named system
    /// access is not a subject.
    fn can_access_entity_with_authority<'a>(
        &'a self,
        authority: crate::graphql::auth::PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a crate::db::Database<B>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        kind: EntityAccessKind,
        _surface: EntityAccessSurface,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            match ctx {
                Some(ctx) => self.decide(ctx.auth_subject_opt().as_ref(), kind),
                None => self.decide(
                    authority
                        .hook_request()
                        .and_then(crate::graphql::auth::HookRequestAuthority::subject),
                    kind,
                ),
            }
        })
    }
}

pub trait EntityPolicy<B: OrmBackend = DefaultBackend>: Send + Sync {
    fn can_access_entity<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>>;

    /// [`Self::can_access_entity`] with the explicit authority the call is
    /// made under. The ORM always calls this method.
    ///
    /// The default ignores `authority` and calls [`Self::can_access_entity`]
    /// with the same arguments, so a policy that does not override it decides
    /// exactly as before. Override it to decide on a named
    /// [`SystemAccess`](crate::graphql::auth::SystemAccess), to honour a
    /// mutation hook's originating request
    /// ([`PolicyAuthority::hook_request`](crate::graphql::auth::PolicyAuthority::hook_request)),
    /// or to refuse a call that presents no authority at all (`ctx` is `None`
    /// and [`PolicyAuthority::is_none`](crate::graphql::auth::PolicyAuthority::is_none)).
    /// A policy that wraps another forwards `authority` to the inner policy's
    /// `*_with_authority` method.
    #[allow(clippy::too_many_arguments)]
    fn can_access_entity_with_authority<'a>(
        &'a self,
        authority: crate::graphql::auth::PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        let _ = authority;
        self.can_access_entity(ctx, db, entity_name, policy_key, kind, surface)
    }
}

pub trait FieldPolicy<B: OrmBackend = DefaultBackend>: Send + Sync {
    /// Restore legacy omission of policy-denied generated mutation inputs.
    ///
    /// Return `true` for selected GraphQL entity/field names, or unconditionally
    /// for a global opt-out. Defaults to `false`: denial fails the mutation.
    /// Applies to optional create/upsert fields and supplied update fields;
    /// required create/upsert fields and repository checks remain strict.
    /// A denied conflict field on the insert branch of an upsert returns
    /// `FORBIDDEN` even if the field is optional and this method returns `true`.
    /// Policy errors always propagate, regardless of this setting.
    fn ignore_denied_field_write(
        &self,
        _entity_name: &'static str,
        _field_name: &'static str,
    ) -> bool {
        false
    }

    /// Declare that read decisions for this field depend only on request or
    /// authority context and never inspect `record`.
    ///
    /// Defaults to `false`: generated full-text searches re-check each
    /// matching hit against every indexed source field policy so row-dependent
    /// read policies cannot surface hidden hits or totals. For entities with
    /// `search_relation` sources, any copied target field that returns `false`
    /// causes an observed batched target-table lookup (`WHERE key IN (…)`) per
    /// relation per candidate batch — falling back to per-key `WHERE key = ?`
    /// rechecks only for chunks that contain a denied target row so the
    /// database's own equality decides attribution (reusing chunk-local
    /// field-policy results cached by target primary key, with one transaction
    /// per query on PostgreSQL when a `DbAuthContext` is active) — to evaluate
    /// the field policy against each matching target row; target rows hidden
    /// from the caller by database RLS are not returned to that check. Returning
    /// `true` for every local and relation search source of an entity avoids
    /// those target lookups and allows generated GraphQL search to use the
    /// single-query native connection fast path after the upfront source
    /// preflight check.
    fn is_read_field_row_independent(
        &self,
        _entity_name: &'static str,
        _field_name: &'static str,
        _policy_key: Option<&'static str>,
    ) -> bool {
        false
    }

    fn can_read_field<'a>(
        &'a self,
        ctx: &'a async_graphql::Context<'_>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
        record: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>>;

    #[expect(
        clippy::too_many_arguments,
        reason = "maintain the implemented field policy trait signature"
    )]
    fn can_write_field<'a>(
        &'a self,
        ctx: &'a async_graphql::Context<'_>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
        record: Option<&'a (dyn std::any::Any + Send + Sync)>,
        value: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>>;

    /// Authorize one field selected through a repository-only/full-entity read.
    ///
    /// Existing GraphQL-only policy implementations remain source compatible,
    /// but declared repository field policies fail closed until this method is
    /// implemented deliberately.
    fn can_read_repository_field<'a>(
        &'a self,
        _access: Option<crate::graphql::auth::AccessContext<'a>>,
        _db: &'a crate::db::Database<B>,
        _entity_name: &'static str,
        _field_name: &'static str,
        policy_key: Option<&'static str>,
        _record: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move { Ok(policy_key.is_none()) })
    }

    /// Authorize one field supplied through an ordinary Rust repository input.
    ///
    /// The default denies fields with declared policy keys, preventing the
    /// absence of a GraphQL request context from becoming implicit authority.
    #[expect(
        clippy::too_many_arguments,
        reason = "maintain the implemented field policy trait signature"
    )]
    fn can_write_repository_field<'a>(
        &'a self,
        _access: Option<crate::graphql::auth::AccessContext<'a>>,
        _db: &'a crate::db::Database<B>,
        _entity_name: &'static str,
        _field_name: &'static str,
        policy_key: Option<&'static str>,
        _record: Option<&'a (dyn std::any::Any + Send + Sync)>,
        _value: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move { Ok(policy_key.is_none()) })
    }

    /// [`Self::can_read_repository_field`] with the explicit authority the
    /// call is made under. The ORM always calls this method; the default
    /// ignores `authority` and calls [`Self::can_read_repository_field`].
    ///
    /// `access` keeps its meaning: a named system access arrives there as
    /// `AccessContext::System` and also as
    /// [`PolicyAuthority::system`](crate::graphql::auth::PolicyAuthority::system).
    /// A mutation hook's originating request is not presented to repository
    /// field decisions: `hook_request()` is always `None` here.
    #[allow(clippy::too_many_arguments)]
    fn can_read_repository_field_with_authority<'a>(
        &'a self,
        authority: crate::graphql::auth::PolicyAuthority<'a>,
        access: Option<crate::graphql::auth::AccessContext<'a>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
        record: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        let _ = authority;
        self.can_read_repository_field(access, db, entity_name, field_name, policy_key, record)
    }

    /// [`Self::can_write_repository_field`] with the explicit authority the
    /// call is made under. The ORM always calls this method; the default
    /// ignores `authority` and calls [`Self::can_write_repository_field`].
    #[allow(clippy::too_many_arguments)]
    fn can_write_repository_field_with_authority<'a>(
        &'a self,
        authority: crate::graphql::auth::PolicyAuthority<'a>,
        access: Option<crate::graphql::auth::AccessContext<'a>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
        record: Option<&'a (dyn std::any::Any + Send + Sync)>,
        value: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        let _ = authority;
        self.can_write_repository_field(
            access,
            db,
            entity_name,
            field_name,
            policy_key,
            record,
            value,
        )
    }
}

/// Reads issued on the connection that wrote the post-image.
///
/// The reader borrows that transaction and decides every read for the write
/// being checked: entity, row and field policies receive the same request
/// context, surface and authority as [`RowPolicy::can_write_post_image`]. A
/// generated GraphQL write's reads are decided for its GraphQL caller (field
/// decisions use [`FieldPolicy::can_read_field`]); a repository write's reads
/// use the repository surface under the transaction's own authority.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
pub struct PostImageReader<'a, 'tx, B: WriteBackend = DefaultWriteBackend> {
    transaction: &'a mut MutationContext<'tx, B>,
    scope: ReadScope<'a>,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
impl<'tx, B: WriteBackend> PostImageReader<'_, 'tx, B> {
    /// Start a policy-aware query on the active write transaction, decided
    /// for the write's caller.
    pub fn query<T>(&mut self) -> MutationQuery<'_, 'tx, T, B>
    where
        T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    {
        MutationQuery::with_scope(self.transaction, self.scope)
    }
}

pub trait RowPolicy<B: OrmBackend = DefaultBackend>: Send + Sync {
    /// Declare what `read_visibility` can return for this entity and policy key.
    ///
    /// Keyset pagination serves a GraphQL request only with `Complete` or
    /// `Unrestricted` visibility. Generated schema builders refuse an exposed
    /// Keyset root for an entity declared
    /// [`super::ReadVisibilityCapability::ResidualOnly`], a contradiction the
    /// host wrote. The default, `Unknown`, keeps the root registered;
    /// `Database::keyset_read_policy_diagnostics` reports it. Return `Complete`
    /// when `read_visibility` returns `Complete` or `Unrestricted` for this
    /// entity on at least some GraphQL requests. The declaration never grants
    /// access or bypasses runtime checks: a GraphQL Keyset request that still
    /// gets residual visibility is refused with `AUTHORIZATION_MISCONFIGURED`.
    fn read_visibility_capability(
        &self,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
    ) -> super::ReadVisibilityCapability {
        super::ReadVisibilityCapability::Unknown
    }

    /// Describe read visibility for this request, entity, and access surface.
    /// The default preserves callback-only authorization. A complete predicate
    /// (or `Unrestricted`) replaces row callbacks only on read paths that
    /// explicitly support this contract (including typed projections and group pages). Errors fail the request closed.
    ///
    /// With [`DatabaseBuilder::narrow_bulk_writes_to_read_visibility`](crate::db::DatabaseBuilder::narrow_bulk_writes_to_read_visibility)
    /// on, which is the default since the breaking release (pass `false` to
    /// opt out), generated GraphQL `updateMany` and
    /// `deleteMany` also ask, on the `GraphqlMutation` surface, when
    /// [`Self::write_target_prefilter`] returns `None`. A `Prefilter` or
    /// `Complete` predicate then narrows their locking read: rows outside it
    /// are never passed to a row callback, and are never locked on PostgreSQL.
    /// An error returned here on that surface then refuses the bulk write, so
    /// return `CallbackOnly` for callers whose bulk writes must keep working.
    /// On SQL Server they are not locked only with the separate opt-in
    /// [`DatabaseBuilder::mssql_snapshot_bulk_write_targets`](crate::db::DatabaseBuilder::mssql_snapshot_bulk_write_targets),
    /// which gives up a serializable bulk-write transaction for it.
    /// Every selected row is still classified by the row callbacks. A row outside the predicate is left out even if
    /// [`Self::can_write_row`] would allow it; return a write-target
    /// prefilter that selects such rows if callers may bulk-write rows they
    /// cannot read. An error then refuses the bulk write.
    fn read_visibility<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a crate::db::Database<B>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<super::ReadVisibility>> {
        Box::pin(async { Ok(super::ReadVisibility::CallbackOnly) })
    }

    fn can_read_row<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>>;

    /// Explicitly authorize release of a trusted generated deleted preimage.
    ///
    /// The default denies. Ordinary `can_read_row` or `Unrestricted` visibility
    /// does not prove visibility under database RLS after a row disappears.
    /// Implementations must independently enforce every applicable tenant/owner
    /// and database-session condition using the current request context. Entity
    /// and selected-field checks remain independent. Generated subscriptions
    /// suppress preimages under Complete/Prefilter SQL visibility regardless.
    fn can_read_deleted_preimage<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a crate::db::Database<B>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
        _row: &'a (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }

    fn can_write_row<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>>;

    /// [`Self::read_visibility`] with the explicit authority the call is made
    /// under. The ORM always calls this method; the default ignores
    /// `authority` and calls [`Self::read_visibility`]. See
    /// [`EntityPolicy::can_access_entity_with_authority`].
    fn read_visibility_with_authority<'a>(
        &'a self,
        authority: crate::graphql::auth::PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<super::ReadVisibility>> {
        let _ = authority;
        self.read_visibility(ctx, db, entity_name, policy_key, surface)
    }

    /// [`Self::can_read_row`] with the explicit authority the call is made
    /// under. The ORM always calls this method; the default ignores
    /// `authority` and calls [`Self::can_read_row`].
    #[allow(clippy::too_many_arguments)]
    fn can_read_row_with_authority<'a>(
        &'a self,
        authority: crate::graphql::auth::PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        let _ = authority;
        self.can_read_row(ctx, db, entity_name, policy_key, surface, row)
    }

    /// [`Self::can_write_row`] with the explicit authority the call is made
    /// under. The default ignores `authority` and calls [`Self::can_write_row`].
    /// The default post-image check also calls this method.
    ///
    /// [`Self::can_read_deleted_preimage`] and
    /// [`Self::write_target_prefilter`] have no such form: they are asked
    /// only for a GraphQL request or subscription, which presents its `ctx`.
    #[allow(clippy::too_many_arguments)]
    fn can_write_row_with_authority<'a>(
        &'a self,
        authority: crate::graphql::auth::PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        let _ = authority;
        self.can_write_row(ctx, db, entity_name, policy_key, surface, row)
    }

    /// Authorize a persisted row before commit, using `reader` for any reads
    /// that need the write transaction's state. The default delegates to
    /// [`Self::can_write_row_with_authority`], preserving existing policies.
    ///
    /// A read through `db.pool()` uses a separate connection. It can see stale
    /// data, miss the uncommitted row, or wait on the write's own locks.
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
    #[allow(clippy::too_many_arguments)]
    fn can_write_post_image<'a>(
        &'a self,
        authority: crate::graphql::auth::PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
        _reader: PostImageReader<'a, '_, B>,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>>
    where
        B: WriteBackend,
    {
        self.can_write_row_with_authority(authority, ctx, db, entity_name, policy_key, surface, row)
    }

    /// Optionally narrow, in SQL, the rows a generated GraphQL write selects
    /// as its targets.
    ///
    /// Generated GraphQL `update`, `delete`, `updateMany` and `deleteMany`
    /// lock the rows their key or filter selects and then classify each with
    /// [`Self::can_write_row`] and [`Self::can_read_row`]; a row the caller
    /// can neither write nor read is treated as missing. Return a predicate
    /// that selects the rows this caller can read **or** write, and rows
    /// outside it are never selected or passed to a callback, and on
    /// PostgreSQL never locked, which removes the timing and lock-contention
    /// difference between a hidden row and a missing one. On SQL Server a
    /// scan of the single `UPDLOCK, HOLDLOCK` read can still lock rows outside
    /// it, unless a bulk write uses
    /// [`mssql_snapshot_bulk_write_targets`](crate::db::DatabaseBuilder::mssql_snapshot_bulk_write_targets).
    /// It also keeps hidden rows out of
    /// [`PaginationConfig::max_bulk_write_rows`](super::PaginationConfig::max_bulk_write_rows).
    ///
    /// The predicate only narrows. Every selected row still goes through the
    /// row callbacks, so it can never grant a write. A row it leaves out is
    /// treated exactly like a missing row, including a row the callbacks
    /// would have allowed, so it must not exclude rows the caller can write.
    /// The default, `None`, declares no prefilter. A bulk write then narrows
    /// by the SQL predicate of [`Self::read_visibility`], when it has one,
    /// unless the database opted out with
    /// [`narrow_bulk_writes_to_read_visibility(false)`](crate::db::DatabaseBuilder::narrow_bulk_writes_to_read_visibility),
    /// which keeps the callback-only behaviour. A returned predicate takes precedence over read visibility in
    /// both modes. `policy_key` is the
    /// entity's write policy key. Errors fail the write closed. Repository
    /// writes do not ask.
    fn write_target_prefilter<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a crate::db::Database<B>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<Option<super::ReadPredicate>>> {
        Box::pin(async { Ok(None) })
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
/// Shapes or validates generated write inputs once per row, before mutation hooks.
/// Bulk updates receive each locked existing row and an independent copy of the
/// original input; different rows may produce different values. A refusal aborts
/// the transaction. External side effects must be deferred until after commit.
pub trait WriteInputTransform<B: WriteBackend = DefaultWriteBackend>: Send + Sync {
    fn before_create_with_context<'a>(
        &'a self,
        write_ctx: &'a mut WriteInputContext<'_, '_, B>,
        input: &'a mut (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            let db = write_ctx
                .database()
                .map_err(crate::graphql::errors::graphql_error_from_sqlx)?;
            self.before_create(write_ctx.graphql_ctx(), db, write_ctx.entity_name(), input)
                .await
        })
    }

    fn before_update_with_context<'a>(
        &'a self,
        write_ctx: &'a mut WriteInputContext<'_, '_, B>,
        existing_row: Option<&'a (dyn std::any::Any + Send + Sync)>,
        input: &'a mut (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            let db = write_ctx
                .database()
                .map_err(crate::graphql::errors::graphql_error_from_sqlx)?;
            self.before_update(
                write_ctx.graphql_ctx(),
                db,
                write_ctx.entity_name(),
                existing_row,
                input,
            )
            .await
        })
    }

    fn before_upsert_with_context<'a>(
        &'a self,
        write_ctx: &'a mut WriteInputContext<'_, '_, B>,
        input: &'a mut (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            let db = write_ctx
                .database()
                .map_err(crate::graphql::errors::graphql_error_from_sqlx)?;
            self.before_upsert(write_ctx.graphql_ctx(), db, write_ctx.entity_name(), input)
                .await
        })
    }

    fn before_create<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        input: &'a mut (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<()>> {
        let _ = (ctx, db, entity_name, input);
        Box::pin(async { Ok(()) })
    }

    fn before_update<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        existing_row: Option<&'a (dyn std::any::Any + Send + Sync)>,
        input: &'a mut (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<()>> {
        let _ = (ctx, db, entity_name, existing_row, input);
        Box::pin(async { Ok(()) })
    }

    fn before_upsert<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        input: &'a mut (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<()>> {
        self.before_create(ctx, db, entity_name, input)
    }
}

pub(crate) const REDACTED_EVENT_VALUE: &str = "[redacted]";

pub(crate) fn entity_has_sensitive_fields(policies: &[super::RepositoryFieldPolicyDef]) -> bool {
    policies.iter().any(|policy| policy.sensitive)
}

pub(crate) fn entity_has_sensitive_primary_key(
    metadata: &EntityMetadata,
    policies: &[super::RepositoryFieldPolicyDef],
) -> bool {
    policies
        .iter()
        .filter(|policy| policy.sensitive)
        .any(|policy| {
            metadata
                .fields
                .iter()
                .any(|column| column.rust_name == policy.rust_name && column.is_primary_key)
        })
}

pub(crate) fn is_sensitive_change_field(
    metadata: &EntityMetadata,
    policies: &[super::RepositoryFieldPolicyDef],
    field: &str,
) -> bool {
    policies
        .iter()
        .filter(|policy| policy.sensitive)
        .any(|policy| {
            policy.rust_name == field
                || policy.api_name == field
                || metadata
                    .fields
                    .iter()
                    .any(|column| column.rust_name == policy.rust_name && column.name == field)
        })
}

pub(crate) fn redact_mutation_changes(
    metadata: &EntityMetadata,
    policies: &[super::RepositoryFieldPolicyDef],
    mut changes: Vec<MutationFieldValue>,
) -> Vec<MutationFieldValue> {
    if !entity_has_sensitive_fields(policies) {
        return changes;
    }
    for change in &mut changes {
        if is_sensitive_change_field(metadata, policies, &change.field) {
            change.value = SqlValue::String(REDACTED_EVENT_VALUE.to_string());
        }
    }
    changes
}

pub fn mutation_changes(fields: &[&str], values: &[SqlValue]) -> Vec<MutationFieldValue> {
    fields
        .iter()
        .zip(values.iter())
        .map(|(field, value)| {
            // Assignment hints affect transport only, not the logical value
            // reported to mutation hooks.
            #[cfg(feature = "mssql")]
            let value = match value {
                SqlValue::MssqlTyped(typed)
                    if matches!(
                        typed.parameter_type(),
                        MssqlParameterType::Temporal(_) | MssqlParameterType::TemporalText
                    ) =>
                {
                    typed.value()
                }
                value => value,
            };
            MutationFieldValue {
                field: (*field).to_string(),
                value: value.clone(),
            }
        })
        .collect()
}

/// Build mutation-hook change entries for `T`, redacting every sensitive field
/// value (key or non-key) with `"[redacted]"`.
#[doc(hidden)]
pub fn mutation_changes_for_entity<T: Entity>(
    fields: &[&str],
    values: &[SqlValue],
) -> Vec<MutationFieldValue> {
    redact_mutation_changes(
        T::metadata(),
        T::repository_field_policies(),
        mutation_changes(fields, values),
    )
}

fn collect_entity_sensitive_fields<T: Entity>() -> Vec<&'static str> {
    let policies = T::repository_field_policies();
    let metadata = T::metadata();
    let mut sensitive_fields: Vec<&'static str> = Vec::new();
    for policy in policies.iter().filter(|policy| policy.sensitive) {
        sensitive_fields.push(policy.rust_name);
        sensitive_fields.push(policy.api_name);
        for column in metadata
            .fields
            .iter()
            .filter(|column| column.rust_name == policy.rust_name)
        {
            sensitive_fields.push(column.name);
        }
    }
    sensitive_fields.extend_from_slice(T::__gom_sensitive_json_keys());
    sensitive_fields
}

fn redact_json_object_fields(json: &mut serde_json::Value, sensitive_fields: &[&str]) {
    if let serde_json::Value::Object(fields) = json {
        for field in sensitive_fields {
            if fields.contains_key(*field) {
                fields.insert(
                    (*field).to_string(),
                    serde_json::Value::String(REDACTED_EVENT_VALUE.to_string()),
                );
            }
        }
    }
}

/// Capture mutation-hook entity state for `T`, preserving the typed row for
/// `event.before::<T>()` / `event.after::<T>()` while redacting sensitive
/// fields in the JSON view (`EntityState::as_json()`).
#[doc(hidden)]
pub fn entity_state_for_entity<T>(value: &T) -> crate::Result<EntityState>
where
    T: Entity + serde::Serialize + Clone + Send + Sync + 'static,
{
    let policies = T::repository_field_policies();
    if !entity_has_sensitive_fields(policies) {
        return entity_state(value);
    }
    let sensitive_fields = collect_entity_sensitive_fields::<T>();
    let mut json =
        serde_json::to_value(value).map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
    redact_json_object_fields(&mut json, &sensitive_fields);
    Ok(EntityState {
        value: Arc::new(value.clone()),
        json,
    })
}

/// Capture mutation-hook state for repository-only entities with sensitive
/// fields: redacts the JSON view and replaces the type-erased value with the
/// redacted JSON object, matching repository-only entity redaction on `main`.
#[doc(hidden)]
pub fn entity_state_redacted_for_entity<T>(value: &T) -> crate::Result<EntityState>
where
    T: Entity + serde::Serialize,
{
    let sensitive_fields = collect_entity_sensitive_fields::<T>();
    entity_state_redacted(value, &sensitive_fields)
}

pub trait OrmResultError {
    fn from_sqlx_error(error: sqlx::Error) -> Self;
}

impl OrmResultError for sqlx::Error {
    fn from_sqlx_error(error: sqlx::Error) -> Self {
        error
    }
}

impl OrmResultError for async_graphql::Error {
    fn from_sqlx_error(error: sqlx::Error) -> Self {
        crate::graphql::errors::graphql_error_from_sqlx(error)
    }
}

pub fn json_sql_value<T, E>(value: &T) -> Result<SqlValue, E>
where
    T: serde::Serialize,
    E: OrmResultError,
{
    let json = serde_json::to_value(value)
        .map_err(|error| E::from_sqlx_error(sqlx::Error::Encode(Box::new(error))))?;
    Ok(SqlValue::Json(json))
}

/// Converts a Decimal to an exact backend-neutral bind value.
pub fn decimal_sql_value<E>(
    value: rust_decimal::Decimal,
    definition: DecimalDef,
) -> Result<SqlValue, E>
where
    E: OrmResultError,
{
    DecimalValue::new(value, definition)
        .map(SqlValue::Decimal)
        .map_err(|error| E::from_sqlx_error(sqlx::Error::Encode(Box::new(error))))
}

pub fn entity_state<T>(value: &T) -> crate::Result<EntityState>
where
    T: serde::Serialize + Clone + Send + Sync + 'static,
{
    let json = serde_json::to_value(value).map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
    Ok(EntityState {
        value: Arc::new(value.clone()),
        json,
    })
}

/// Capture mutation-hook state while replacing selected top-level fields.
///
/// The retained type-erased value is the redacted JSON object rather than the
/// original entity, so a mutation hook cannot recover protected fields by
/// downcasting the state back to the entity type.
#[doc(hidden)]
pub fn entity_state_redacted<T>(value: &T, sensitive_fields: &[&str]) -> crate::Result<EntityState>
where
    T: serde::Serialize,
{
    let mut json =
        serde_json::to_value(value).map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
    redact_json_object_fields(&mut json, sensitive_fields);
    Ok(EntityState {
        value: Arc::new(json.clone()),
        json,
    })
}

pub fn reset_query_count() {
    QUERY_COUNT.store(0, Ordering::SeqCst);
}

pub fn query_count() -> usize {
    QUERY_COUNT.load(Ordering::SeqCst)
}

fn record_query() {
    QUERY_COUNT.fetch_add(1, Ordering::SeqCst);
}

pub(crate) fn record_executed_query() {
    record_query();
}

#[derive(Clone, Debug, PartialEq)]
pub struct ColumnDef {
    pub name: &'static str,
    pub rust_name: &'static str,
    /// Public GraphQL field name after rename attributes and case features are
    /// applied. Defaults to `name` for hand-built definitions.
    pub api_name: &'static str,
    pub sql_type: &'static str,
    /// Exact portable decimal definition when the column stores a decimal.
    pub decimal: Option<DecimalDef>,
    pub spatial: Option<SpatialColumnDef>,
    pub search: Option<SearchFieldDef>,
    pub logical_type: BackupValueKind,
    pub nullable: bool,
    pub is_primary_key: bool,
    pub is_unique: bool,
    pub is_generated: bool,
    /// Scalar output eligibility under the static object owner, independent of
    /// host authorization. False also marks output restrictions the runtime IR
    /// cannot preserve (such as delegated visibility or field policy hooks).
    pub is_readable: bool,
    pub is_filterable: bool,
    /// The derive generated an order-input term for this column.
    pub is_sortable: bool,
    /// The column stores a date-time value rendered per backend; its
    /// `logical_type` remains [`BackupValueKind::String`] for backup and
    /// schema-hash compatibility.
    pub is_date_time: bool,
    pub backup_policy: ColumnBackupPolicy,
    pub default: Option<&'static str>,
    pub references: Option<&'static str>,
}

impl ColumnDef {
    pub const fn text(name: &'static str) -> Self {
        Self::new(name, "TEXT")
    }

    pub const fn integer(name: &'static str) -> Self {
        Self::new(name, "INTEGER")
    }

    pub const fn blob(name: &'static str) -> Self {
        Self::new(name, "BLOB")
    }

    pub const fn new(name: &'static str, sql_type: &'static str) -> Self {
        Self {
            name,
            rust_name: name,
            api_name: name,
            sql_type,
            decimal: None,
            spatial: None,
            search: None,
            logical_type: BackupValueKind::String,
            nullable: true,
            is_primary_key: false,
            is_unique: false,
            is_generated: false,
            is_readable: true,
            is_filterable: false,
            is_sortable: false,
            is_date_time: false,
            backup_policy: ColumnBackupPolicy::Include,
            default: None,
            references: None,
        }
    }

    pub const fn not_null(mut self) -> Self {
        self.nullable = false;
        self
    }

    pub const fn primary_key(mut self) -> Self {
        self.is_primary_key = true;
        self.nullable = false;
        self
    }

    pub const fn unique(mut self) -> Self {
        self.is_unique = true;
        self
    }

    pub const fn generated(mut self) -> Self {
        self.is_generated = true;
        self
    }

    /// Sets structural GraphQL output eligibility for hand-built metadata.
    pub const fn readable(mut self, readable: bool) -> Self {
        self.is_readable = readable;
        self
    }

    pub const fn filterable(mut self) -> Self {
        self.is_filterable = true;
        self
    }

    pub const fn sortable(mut self) -> Self {
        self.is_sortable = true;
        self
    }

    pub const fn date_time(mut self) -> Self {
        self.is_date_time = true;
        self
    }

    pub const fn rust_name(mut self, rust_name: &'static str) -> Self {
        self.rust_name = rust_name;
        self
    }

    pub const fn api_name(mut self, api_name: &'static str) -> Self {
        self.api_name = api_name;
        self
    }

    pub const fn logical_type(mut self, logical_type: BackupValueKind) -> Self {
        self.logical_type = logical_type;
        self
    }

    /// Marks this column as an exact fixed-precision decimal.
    pub const fn decimal(mut self, definition: DecimalDef) -> Self {
        self.decimal = Some(definition);
        self
    }

    pub const fn backup_policy(mut self, policy: ColumnBackupPolicy) -> Self {
        self.backup_policy = policy;
        self
    }

    pub const fn default(mut self, default: &'static str) -> Self {
        self.default = Some(default);
        self
    }

    pub const fn references(mut self, references: &'static str) -> Self {
        self.references = Some(references);
        self
    }

    pub const fn spatial(mut self, spatial: SpatialColumnDef) -> Self {
        self.spatial = Some(spatial);
        self
    }

    pub const fn search(mut self, search: SearchFieldDef) -> Self {
        self.search = Some(search);
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FieldMetadata {
    pub name: &'static str,
    pub rust_name: &'static str,
    /// Public GraphQL field name after rename attributes and case features are
    /// applied. Defaults to `name` for hand-built definitions.
    pub api_name: &'static str,
    pub sql_type: &'static str,
    /// Exact portable decimal definition when the field stores a decimal.
    pub decimal: Option<DecimalDef>,
    pub spatial: Option<SpatialColumnDef>,
    pub search: Option<SearchFieldDef>,
    pub logical_type: BackupValueKind,
    pub nullable: bool,
    pub is_primary_key: bool,
    pub is_unique: bool,
    pub is_generated: bool,
    /// Scalar output eligibility under the static object owner, independent of
    /// host authorization. False also marks output restrictions the runtime IR
    /// cannot preserve (such as delegated visibility or field policy hooks).
    pub is_readable: bool,
    pub is_filterable: bool,
    /// The derive generated an order-input term for this column.
    pub is_sortable: bool,
    /// The column stores a date-time value rendered per backend; its
    /// `logical_type` remains [`BackupValueKind::String`] for backup and
    /// schema-hash compatibility.
    pub is_date_time: bool,
    pub backup_policy: ColumnBackupPolicy,
    pub default: Option<&'static str>,
    pub references: Option<&'static str>,
}

impl From<&ColumnDef> for FieldMetadata {
    fn from(value: &ColumnDef) -> Self {
        Self {
            name: value.name,
            rust_name: value.rust_name,
            api_name: value.api_name,
            sql_type: value.sql_type,
            decimal: value.decimal,
            spatial: value.spatial,
            search: value.search,
            logical_type: value.logical_type,
            nullable: value.nullable,
            is_primary_key: value.is_primary_key,
            is_unique: value.is_unique,
            is_generated: value.is_generated,
            is_readable: value.is_readable,
            is_filterable: value.is_filterable,
            is_sortable: value.is_sortable,
            is_date_time: value.is_date_time,
            backup_policy: value.backup_policy,
            default: value.default,
            references: value.references,
        }
    }
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, async_graphql::Enum,
)]
pub enum ColumnBackupPolicy {
    Include,
    Exclude,
    Redact,
}

/// Logical type of a backed-up column: how the backup codec reads, encodes, validates and
/// binds its values.
///
/// Non-exhaustive: later releases may add kinds, so matches outside this crate need a wildcard
/// arm.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, async_graphql::Enum,
)]
#[non_exhaustive]
pub enum BackupValueKind {
    Null,
    Bool,
    Integer,
    Float,
    Decimal,
    String,
    Uuid,
    Json,
    Bytes,
    /// A runtime `DateTime` column (`TEXT` on SQLite, `TIMESTAMPTZ` on PostgreSQL). Values are
    /// `BackupValue::String` in supported SQLite/PostgreSQL backup codecs, holding the canonical
    /// [`RuntimeDateTime`](super::RuntimeDateTime) text, `YYYY-MM-DDTHH:MM:SS.ffffffZ`, on every
    /// backend. Static derived date fields keep [`BackupValueKind::String`].
    DateTime,
}

/// Relative importance for a field inside a denormalized search document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SearchWeight {
    /// Highest importance.
    A,
    /// High importance.
    B,
    /// Medium importance.
    C,
    /// Lowest importance.
    D,
}

impl SearchWeight {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
            Self::C => "C",
            Self::D => "D",
        }
    }

    pub const fn score_multiplier(self) -> f64 {
        match self {
            Self::A => 1.0,
            Self::B => 0.7,
            Self::C => 0.4,
            Self::D => 0.1,
        }
    }

    pub const fn fallback_weight(self) -> i64 {
        match self {
            Self::A => 10,
            Self::B => 7,
            Self::C => 4,
            Self::D => 1,
        }
    }
}

/// Whether a search index should use a backend-native implementation or fallback matching.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SearchBackendStrategy {
    Native,
    Fallback,
}

/// Physical search storage strategy selected for a generated entity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SearchIndexStrategy {
    /// PostgreSQL shadow table with `tsvector` and a GIN index.
    PostgresTsvector,
    /// SQLite FTS5 virtual table.
    SqliteFts5,
    /// Portable token/document table fallback.
    FallbackTable,
    /// Reserved for future MySQL `FULLTEXT` support.
    MysqlFullText,
    /// Reserved for future SQL Server full-text catalog support.
    MssqlFullText,
}

impl SearchIndexStrategy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PostgresTsvector => "postgres_tsvector",
            Self::SqliteFts5 => "sqlite_fts5",
            Self::FallbackTable => "fallback_table",
            Self::MysqlFullText => "mysql_fulltext",
            Self::MssqlFullText => "mssql_fulltext",
        }
    }
}

/// Search metadata for one local persisted text field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchFieldDef {
    /// Rust field name on the entity.
    pub field_name: &'static str,
    /// Database column name used for writes and schema metadata.
    pub column_name: &'static str,
    /// Field weight inside the search document.
    pub weight: SearchWeight,
    /// Optional logical label for diagnostics.
    pub alias: Option<&'static str>,
    /// Optional policy key required for read-policy-protected source fields.
    pub policy: Option<&'static str>,
}

/// Search metadata for one JSON path extracted from a local persisted JSON field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchJsonPathDef {
    /// Rust field name on the entity.
    pub field_name: &'static str,
    /// Database column name used for writes and schema metadata.
    pub column_name: &'static str,
    /// Portable JSON path, such as `$.description.summary` or `$.tags[*].label`.
    pub path: &'static str,
    /// Field weight inside the search document.
    pub weight: SearchWeight,
    /// Optional policy key required for read-policy-protected source fields.
    pub policy: Option<&'static str>,
}

/// Search metadata for related fields copied into a parent entity search document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchRelationFieldDef {
    /// Rust relation field on the source entity.
    pub relation_field: &'static str,
    /// Target entity type name.
    pub target_type: &'static str,
    /// Target Rust field names included in the document.
    pub fields: &'static [&'static str],
    /// Weight assigned to all copied target fields.
    pub weight: SearchWeight,
    /// Maximum related rows included for multi-value relations.
    pub max_items: usize,
    /// Optional policy key required for protected related fields.
    pub policy: Option<&'static str>,
}

/// Entity-level full-text search definition emitted by generated code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchIndexDef {
    /// Rust entity type name.
    pub entity_name: &'static str,
    /// Database table name for the searched entity.
    pub table_name: &'static str,
    /// Primary-key column used to join search rows back to entities.
    pub primary_key: &'static str,
    /// Generated physical search index or table name.
    pub index_name: &'static str,
    /// Backend strategy for physical search storage.
    pub strategy: SearchIndexStrategy,
    /// Whether search storage should be created and queried.
    pub enabled: bool,
    /// Backend search language/config, such as PostgreSQL `english`.
    pub language: &'static str,
    /// SQLite FTS tokenizer, such as `unicode61`.
    pub tokenizer: &'static str,
    /// Minimum token length used by fallback tokenization.
    pub min_token_len: usize,
    /// Whether runtime fallback scoring may be used when native search fails.
    pub fallback_enabled: bool,
    /// Local searchable fields.
    pub fields: &'static [SearchFieldDef],
    /// Local persisted JSON paths copied into denormalized documents.
    pub json_paths: &'static [SearchJsonPathDef],
    /// Related fields copied into denormalized documents.
    pub relations: &'static [SearchRelationFieldDef],
}

/// Logical spatial storage kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SpatialKind {
    /// OGC/PostGIS geometry semantics.
    Geometry,
}

impl SpatialKind {
    pub const fn as_sql(self) -> &'static str {
        match self {
            Self::Geometry => "geometry",
        }
    }
}

/// Supported GeoJSON/PostGIS geometry type declarations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SpatialGeometryType {
    Geometry,
    Point,
    LineString,
    Polygon,
    MultiPoint,
    MultiLineString,
    MultiPolygon,
    GeometryCollection,
}

impl SpatialGeometryType {
    pub const fn as_sql(self) -> &'static str {
        match self {
            Self::Geometry => "Geometry",
            Self::Point => "Point",
            Self::LineString => "LineString",
            Self::Polygon => "Polygon",
            Self::MultiPoint => "MultiPoint",
            Self::MultiLineString => "MultiLineString",
            Self::MultiPolygon => "MultiPolygon",
            Self::GeometryCollection => "GeometryCollection",
        }
    }

    pub fn from_sql(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "geometry" => Some(Self::Geometry),
            "point" => Some(Self::Point),
            "linestring" => Some(Self::LineString),
            "polygon" => Some(Self::Polygon),
            "multipoint" => Some(Self::MultiPoint),
            "multilinestring" => Some(Self::MultiLineString),
            "multipolygon" => Some(Self::MultiPolygon),
            "geometrycollection" => Some(Self::GeometryCollection),
            _ => None,
        }
    }
}

/// Spatial column metadata used by schema planning and generated SQL.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SpatialColumnDef {
    /// Spatial kind. Only geometry is currently supported.
    pub kind: SpatialKind,
    /// Declared geometry type.
    pub geometry_type: SpatialGeometryType,
    /// Spatial reference identifier. Defaults to 4326 in generated metadata.
    pub srid: i32,
}

impl SpatialColumnDef {
    pub const fn geometry(geometry_type: SpatialGeometryType, srid: i32) -> Self {
        Self {
            kind: SpatialKind::Geometry,
            geometry_type,
            srid,
        }
    }

    pub fn sql_type(self) -> String {
        format!(
            "{}({},{})",
            self.kind.as_sql(),
            self.geometry_type.as_sql(),
            self.srid
        )
    }
}

/// Optional physical index method for generated index metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum IndexMethod {
    /// Backend default index method.
    Default,
    /// PostgreSQL GiST index method, used for PostGIS spatial indexes.
    Gist,
}

impl IndexMethod {
    pub const fn as_sql(self) -> Option<&'static str> {
        match self {
            Self::Default => None,
            Self::Gist => Some("GIST"),
        }
    }
}

/// Physical order for one ordinary-index column.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum IndexDirection {
    /// Ascending index order.
    #[default]
    Asc,
    /// Descending index order.
    Desc,
}

impl IndexDirection {
    /// SQL keyword for this index direction.
    pub const fn as_sql(self) -> &'static str {
        match self {
            Self::Asc => "ASC",
            Self::Desc => "DESC",
        }
    }
}

#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct IndexDef {
    pub name: &'static str,
    pub columns: &'static [&'static str],
    /// Per-column order aligned with [`Self::columns`].
    ///
    /// An empty slice is the compatibility representation for all-ascending
    /// columns. Non-empty metadata must contain exactly one direction per
    /// column.
    pub column_directions: &'static [IndexDirection],
    /// SQL Server covering columns, stored separately from the ordered key.
    pub included_columns: &'static [&'static str],
    pub is_unique: bool,
    pub method: IndexMethod,
    pub is_spatial: bool,
    /// Optional partial-index predicate or opaque catalog index metadata.
    /// Declarations use the portable closed-set form.
    pub predicate: Option<IndexPredicateDef>,
}

impl PartialEq for IndexDef {
    fn eq(&self, other: &Self) -> bool {
        super::owned_schema::IndexRef::from(self) == super::owned_schema::IndexRef::from(other)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexPredicateDef {
    /// Physical column, or empty for opaque catalog index metadata.
    pub column: &'static str,
    /// Closed-set literals. An empty list represents `IS NOT NULL` when a
    /// column is present. For an opaque filter this holds the catalog
    /// expression or definition, if available. For a covering index the
    /// values are `"INCLUDE"` and a JSON object with `columns` (in catalog
    /// order), `has_filter`, and `filter` (null when absent or unavailable).
    /// Other unsupported index properties use `"INDEX DEFINITION"` followed
    /// by the catalog's index SQL.
    pub values: &'static [&'static str],
}

impl IndexDef {
    pub const fn new(name: &'static str, columns: &'static [&'static str]) -> Self {
        Self {
            name,
            columns,
            column_directions: &[],
            included_columns: &[],
            is_unique: false,
            method: IndexMethod::Default,
            is_spatial: false,
            predicate: None,
        }
    }

    pub const fn unique(mut self) -> Self {
        self.is_unique = true;
        self
    }

    /// Set explicit per-column index directions.
    ///
    /// Schema validation rejects a non-empty slice whose arity differs from
    /// [`Self::columns`].
    pub const fn with_directions(mut self, column_directions: &'static [IndexDirection]) -> Self {
        self.column_directions = column_directions;
        self
    }

    /// Add SQL Server covering columns to an ordinary index.
    pub const fn with_included_columns(
        mut self,
        included_columns: &'static [&'static str],
    ) -> Self {
        self.included_columns = included_columns;
        self
    }

    /// Return one column's effective order. Missing compatibility metadata is
    /// ascending.
    pub fn direction_at(&self, index: usize) -> IndexDirection {
        self.column_directions
            .get(index)
            .copied()
            .unwrap_or(IndexDirection::Asc)
    }

    /// Restrict the index to rows whose column is not null.
    pub const fn where_not_null(mut self, column: &'static str) -> Self {
        self.predicate = Some(IndexPredicateDef {
            column,
            values: &[],
        });
        self
    }

    pub const fn where_in(mut self, column: &'static str, values: &'static [&'static str]) -> Self {
        self.predicate = Some(IndexPredicateDef { column, values });
        self
    }

    pub const fn spatial_gist(name: &'static str, columns: &'static [&'static str]) -> Self {
        Self {
            name,
            columns,
            column_directions: &[],
            included_columns: &[],
            is_unique: false,
            method: IndexMethod::Gist,
            is_spatial: true,
            predicate: None,
        }
    }
}

pub type IndexMetadata = IndexDef;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum DeletePolicy {
    Restrict,
    Cascade,
    SetNull,
}

impl DeletePolicy {
    pub fn as_sql(&self) -> &'static str {
        match self {
            DeletePolicy::Restrict => "RESTRICT",
            DeletePolicy::Cascade => "CASCADE",
            DeletePolicy::SetNull => "SET NULL",
        }
    }

    /// The `ON DELETE` action as `backend` spells it.
    ///
    /// SQL Server has no `RESTRICT` keyword; its `NO ACTION` refuses the
    /// delete in the same way. [`Self::as_sql`] stays the backend-neutral
    /// spelling used for schema hashes.
    pub fn as_sql_for(&self, backend: DatabaseBackend) -> &'static str {
        match (self, backend) {
            (DeletePolicy::Restrict, DatabaseBackend::Mssql) => "NO ACTION",
            _ => self.as_sql(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelationChangePropagation {
    None,
    Up,
}

/// Static disclosure visibility of one `(from, to)` key pair in a relation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelationKeyVisibility {
    /// Both source and target key columns are GraphQL-readable.
    Public,
    /// Key pair declared with `server_only_key`.
    ServerOnly,
    /// Key pair declared with `internal_key`.
    Internal,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RelationMetadata {
    /// Whether the static resolver requires a source guard/discriminator.
    /// Presence only: the predicate itself is not represented by runtime relations.
    pub has_source_condition: bool,
    /// Whether the static resolver applies an additional target filter.
    /// Presence only: both runtime conversion entry points must refuse this relation.
    pub has_target_condition: bool,
    /// Static disclosure visibility of each `(from, to)` key pair in
    /// `source_columns` / `target_columns`, in the same order.
    ///
    /// This slice must contain exactly one entry (`Public`, `ServerOnly`, or
    /// `Internal`) for every `(from, to)` pair in `source_columns` /
    /// `target_columns` (with non-empty, equal-length column slices). Generated
    /// derives populate one entry per key pair automatically. Static-to-runtime
    /// conversion (`RuntimeSchema::from_static_entities*`,
    /// `RuntimeSchema::from_static_entities_for_repository*`),
    /// `OwnedSchemaModel::with_static_entities`, and entity-driven
    /// `SchemaManager` validation/planning (`validate_against_entities`,
    /// `plan_migration_to_entities*`) fail closed when `key_visibility` is
    /// empty or does not match the relation's key-pair count, and refuse
    /// relations that combine any non-public key pair (`ServerOnly` or
    /// `Internal`) with `emit_foreign_key = true`.
    ///
    /// Infallible direct constructors (`SchemaModel::from_entities`,
    /// `TableModel::from`, `SchemaTarget::from_entities`,
    /// `SchemaStage::from_entities`, `backup_descriptors_from_entities`) read
    /// `emit_foreign_key` directly and do not validate this slice; callers
    /// constructing `RelationMetadata` by hand must populate `key_visibility`
    /// with one entry per key pair and set `emit_foreign_key = false` whenever
    /// any pair is non-public.
    pub key_visibility: &'static [RelationKeyVisibility],
    /// Effective static output eligibility. Host authority cannot reopen hidden relations.
    pub is_readable: bool,
    pub field_name: &'static str,
    pub target_type: &'static str,
    pub source_column: &'static str,
    pub target_column: &'static str,
    pub source_columns: &'static [&'static str],
    pub target_columns: &'static [&'static str],
    pub is_multiple: bool,
    pub emit_foreign_key: bool,
    pub on_delete: DeletePolicy,
    pub propagate_change: RelationChangePropagation,
    pub search_fields: Option<SearchRelationFieldDef>,
}

impl RelationMetadata {
    /// Whether any key pair is declared with `server_only_key` or `internal_key`.
    pub fn has_non_public_keys(&self) -> bool {
        self.key_visibility
            .iter()
            .any(|visibility| !matches!(visibility, RelationKeyVisibility::Public))
    }

    /// Whether any key pair is declared with `server_only_key`.
    pub fn has_server_only_keys(&self) -> bool {
        self.key_visibility
            .contains(&RelationKeyVisibility::ServerOnly)
    }

    /// Whether any key pair is declared with `internal_key`.
    pub fn has_internal_keys(&self) -> bool {
        self.key_visibility
            .contains(&RelationKeyVisibility::Internal)
    }

    /// Diagnostic wording `(declared_option, key_phrase)` for any non-public key pairs.
    pub(super) fn non_public_key_diagnostic_labels(&self) -> Option<(&'static str, &'static str)> {
        match (self.has_server_only_keys(), self.has_internal_keys()) {
            (false, false) => None,
            (true, false) => Some(("server_only_key", "a server-only key")),
            (false, true) => Some(("internal_key", "an internal key")),
            (true, true) => Some(("server_only_key and internal_key", "non-public keys")),
        }
    }

    /// Validation error when `key_visibility` does not match the relation's
    /// `(source_columns, target_columns)` key pairs.
    pub(super) fn key_visibility_length_error(&self) -> Option<String> {
        if self.source_columns.is_empty() || self.source_columns.len() != self.target_columns.len()
        {
            return Some(format!(
                "relation `{}` declares {} source and {} target columns with {} key_visibility entries; source_columns, target_columns, and key_visibility must be non-empty and have matching lengths",
                self.field_name,
                self.source_columns.len(),
                self.target_columns.len(),
                self.key_visibility.len(),
            ));
        }
        if self.key_visibility.len() != self.source_columns.len() {
            return Some(format!(
                "relation `{}` declares {} key_visibility entries for {} key pair(s); populate one RelationKeyVisibility per (from, to) pair in source_columns/target_columns",
                self.field_name,
                self.key_visibility.len(),
                self.source_columns.len(),
            ));
        }
        None
    }
}

/// Static declarations for a persisted entity, including its table mapping and policies.
#[derive(Clone, Debug)]
pub struct EntityMetadata {
    /// Declared entity name.
    pub entity_name: &'static str,
    /// Database table name from the entity mapping.
    pub table_name: &'static str,
    /// Declared plural name used by generated APIs.
    pub plural_name: &'static str,
    /// Compatibility accessor for the first primary-key column.
    pub primary_key: &'static str,
    /// All primary-key columns in declaration order.
    pub primary_keys: Box<[&'static str]>,
    /// Optional schema ownership policy declared for this entity.
    pub schema_policy: Option<SchemaPolicy>,
    /// Default ordering clause declared by the entity.
    pub default_sort: &'static str,
    /// Structured terms for runtime schema conversion.
    pub default_sort_terms: &'static [super::DefaultSortTerm],
    /// Whether the entity participates in ORM backup.
    pub backup_enabled: bool,
    /// Optional sort priority for exporting this entity.
    pub backup_export_order: Option<i32>,
    /// Optional sort priority for restoring this entity.
    pub backup_restore_order: Option<i32>,
    /// Optional key for the entity's read policy.
    pub read_policy: Option<&'static str>,
    /// Optional key for the entity's write policy.
    pub write_policy: Option<&'static str>,
    /// Whether ordinary generated mutations are restricted to appends.
    pub append_only: bool,
    /// Dedicated policy key required by host-only retention maintenance.
    /// `None` means the append-only entity cannot be purged.
    pub retention_policy: Option<&'static str>,
    /// Declared table check constraints.
    pub check_constraints: Box<[CheckConstraintDef]>,
    /// Metadata derived from the entity's persisted columns.
    pub fields: Box<[FieldMetadata]>,
    /// Declared index definitions.
    pub indexes: Box<[IndexMetadata]>,
    /// Ordered column lists for declared composite unique indexes.
    pub composite_unique_indexes: Box<[Box<[&'static str]>]>,
    /// Declared relations to other entities.
    pub relations: Box<[RelationMetadata]>,
    /// Optional full-text search index definition.
    pub search: Option<&'static SearchIndexDef>,
}

impl EntityMetadata {
    /// Build metadata for an entity without append-only retention maintenance.
    ///
    /// This compatibility constructor preserves the pre-0.9 signature.
    pub fn from_schema<T>(
        entity_name: &'static str,
        backup_enabled: bool,
        backup_export_order: Option<i32>,
        backup_restore_order: Option<i32>,
        read_policy: Option<&'static str>,
        write_policy: Option<&'static str>,
        append_only: bool,
    ) -> Self
    where
        T: DatabaseEntity + DatabaseSchema + EntityRelations + DatabaseSearchSchema,
    {
        Self::from_schema_with_retention::<T>(
            entity_name,
            backup_enabled,
            backup_export_order,
            backup_restore_order,
            read_policy,
            write_policy,
            append_only,
            None,
        )
    }

    /// Build metadata with an optional dedicated append-only retention policy.
    #[expect(
        clippy::too_many_arguments,
        reason = "maintain the constructor used by generated code"
    )]
    pub fn from_schema_with_retention<T>(
        entity_name: &'static str,
        backup_enabled: bool,
        backup_export_order: Option<i32>,
        backup_restore_order: Option<i32>,
        read_policy: Option<&'static str>,
        write_policy: Option<&'static str>,
        append_only: bool,
        retention_policy: Option<&'static str>,
    ) -> Self
    where
        T: DatabaseEntity + DatabaseSchema + EntityRelations + DatabaseSearchSchema,
    {
        // #851: record a guarded table from every typed constructor, so a
        // conversion refuses it whichever path built the metadata first.
        if T::__gom_guarded_update() {
            super::__register_guarded_update_table(T::TABLE_NAME);
        }
        Self {
            entity_name,
            table_name: T::TABLE_NAME,
            plural_name: T::PLURAL_NAME,
            primary_key: T::PRIMARY_KEY,
            primary_keys: T::PRIMARY_KEYS.to_vec().into_boxed_slice(),
            schema_policy: T::SCHEMA_POLICY,
            default_sort: T::DEFAULT_SORT,
            default_sort_terms: T::DEFAULT_SORT_TERMS,
            backup_enabled,
            backup_export_order,
            backup_restore_order,
            read_policy,
            write_policy,
            append_only,
            retention_policy,
            check_constraints: T::check_constraints().to_vec().into_boxed_slice(),
            fields: T::columns()
                .iter()
                .map(FieldMetadata::from)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            indexes: T::indexes().to_vec().into_boxed_slice(),
            composite_unique_indexes: T::composite_unique_indexes()
                .iter()
                .map(|columns| columns.to_vec().into_boxed_slice())
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            relations: T::relation_metadata().to_vec().into_boxed_slice(),
            search: T::search_index(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ColumnModel {
    pub name: String,
    pub sql_type: String,
    pub spatial: Option<SpatialColumnDef>,
    pub nullable: bool,
    pub is_primary_key: bool,
    pub is_unique: bool,
    pub default: Option<String>,
}

/// One ordered source/target member of a physical foreign key.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ForeignKeyColumnPairModel {
    /// Source column on the table that owns the constraint.
    pub source_column: String,
    /// Referenced column on [`ForeignKeyModel::target_table`].
    pub target_column: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ForeignKeyModel {
    /// Backend-observed physical constraint name.
    ///
    /// `None` requests the library's stable generated name. Names do not
    /// participate in semantic foreign-key equality: a legacy constraint with
    /// an equivalent ordered key remains adoptable, while its physical name is
    /// retained for any later drop.
    pub constraint_name: Option<String>,
    /// Complete ordered key pairing. The list must be non-empty.
    pub column_pairs: Vec<ForeignKeyColumnPairModel>,
    pub target_table: String,
    pub is_multiple: bool,
    pub on_delete: DeletePolicy,
}

impl ForeignKeyModel {
    /// Construct a single-column physical foreign key.
    pub fn single(
        source_column: impl Into<String>,
        target_table: impl Into<String>,
        target_column: impl Into<String>,
        is_multiple: bool,
        on_delete: DeletePolicy,
    ) -> Self {
        Self {
            constraint_name: None,
            column_pairs: vec![ForeignKeyColumnPairModel {
                source_column: source_column.into(),
                target_column: target_column.into(),
            }],
            target_table: target_table.into(),
            is_multiple,
            on_delete,
        }
    }

    /// Source columns in physical constraint order.
    pub fn source_columns(&self) -> impl Iterator<Item = &str> {
        self.column_pairs
            .iter()
            .map(|pair| pair.source_column.as_str())
    }

    /// Referenced columns in physical constraint order.
    pub fn target_columns(&self) -> impl Iterator<Item = &str> {
        self.column_pairs
            .iter()
            .map(|pair| pair.target_column.as_str())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchFieldModel {
    pub field_name: String,
    pub column_name: String,
    pub weight: SearchWeight,
    pub alias: Option<String>,
    pub policy: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchJsonPathModel {
    pub field_name: String,
    pub column_name: String,
    pub path: String,
    pub weight: SearchWeight,
    pub policy: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchRelationFieldModel {
    pub relation_field: String,
    pub target_type: String,
    pub fields: Vec<String>,
    pub weight: SearchWeight,
    pub max_items: usize,
    pub policy: Option<String>,
}

/// Search index representation in a structured schema model.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchIndexModel {
    pub name: String,
    pub table_name: String,
    pub entity_name: String,
    pub primary_key: String,
    pub strategy: SearchIndexStrategy,
    pub language: String,
    pub tokenizer: String,
    pub min_token_len: usize,
    pub fallback_enabled: bool,
    pub fields: Vec<SearchFieldModel>,
    pub json_paths: Vec<SearchJsonPathModel>,
    pub relations: Vec<SearchRelationFieldModel>,
    /// The index records `building`/`ready` readiness in its metadata row and
    /// is searchable only once ready. Runtime collections track readiness;
    /// static entities do not.
    pub readiness_tracked: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TableModel {
    pub entity_name: String,
    pub table_name: String,
    /// Compatibility accessor for the first primary-key column.
    pub primary_key: String,
    /// All primary-key columns in declaration order.
    pub primary_keys: Vec<String>,
    pub default_sort: String,
    pub columns: Vec<ColumnModel>,
    pub indexes: Vec<IndexMetadata>,
    pub composite_unique_indexes: Vec<Vec<String>>,
    pub foreign_keys: Vec<ForeignKeyModel>,
    pub search_indexes: Vec<SearchIndexModel>,
    pub append_only: bool,
    /// Whether generated append-only enforcement admits the exact ORM
    /// transaction-local bounded-retention context.
    pub retention_purge: bool,
    pub check_constraints: Vec<CheckConstraintModel>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CheckConstraintDef {
    pub name: &'static str,
    pub expression: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CheckConstraintModel {
    pub name: String,
    pub expression: String,
}

impl TableModel {
    pub fn primary_keys(&self) -> &[String] {
        if self.primary_keys.is_empty() {
            std::slice::from_ref(&self.primary_key)
        } else {
            &self.primary_keys
        }
    }
}

fn sanitize_generated_index_part(value: &str) -> String {
    let mut sanitized = String::new();
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            sanitized.push(ch.to_ascii_lowercase());
        } else if ch == '_' || !sanitized.ends_with('_') {
            sanitized.push('_');
        }
    }
    let sanitized = sanitized.trim_matches('_');
    if sanitized.is_empty() {
        "column".to_string()
    } else {
        sanitized.to_string()
    }
}

pub(super) fn generated_index_name(table_name: &str, columns: &[&str]) -> String {
    let column_part = columns
        .iter()
        .map(|column| sanitize_generated_index_part(column))
        .collect::<Vec<_>>()
        .join("_");
    let full = format!(
        "idx_{}_{}",
        sanitize_generated_index_part(table_name),
        column_part
    );
    if full.len() <= 63 {
        return full;
    }

    let hash = format!("{:016x}", fnv1a64(full.as_bytes()));
    let mut prefix_len = 63usize.saturating_sub(hash.len() + 1);
    // Sanitized parts are ASCII today; keep the slice on a character boundary
    // regardless, matching the macro's generated-name bounding.
    while !full.is_char_boundary(prefix_len) {
        prefix_len -= 1;
    }
    format!("{}_{}", &full[..prefix_len], hash)
}

#[derive(Clone, Debug, PartialEq)]
pub struct SchemaModel {
    pub extensions: Vec<String>,
    pub tables: Vec<TableModel>,
}

impl SchemaModel {
    pub fn stable_hash(&self) -> String {
        stable_schema_model_hash(self)
    }

    /// Validate backend-neutral physical constraints before migration planning.
    ///
    /// This rejects malformed index direction metadata and foreign keys whose
    /// ordered source/target members are missing, type-incompatible, duplicate,
    /// or not backed by an exact target primary/unique key.
    pub fn validate_physical_contract(&self) -> crate::Result<()> {
        super::owned_schema::SchemaRef::from(self).validate_physical_contract()
    }
}

/// Database operation covered by a generated PostgreSQL RLS policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RlsOperation {
    /// `FOR SELECT USING (...)`.
    Select,
    /// `FOR INSERT WITH CHECK (...)`.
    Insert,
    /// `FOR UPDATE USING (...) WITH CHECK (...)`.
    Update,
    /// `FOR DELETE USING (...)`.
    Delete,
}

impl RlsOperation {
    /// Lowercase operation name used in deterministic generated policy names.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Select => "select",
            Self::Insert => "insert",
            Self::Update => "update",
            Self::Delete => "delete",
        }
    }

    /// Uppercase SQL action name reported by PostgreSQL policy introspection.
    pub const fn sql_action(self) -> &'static str {
        match self {
            Self::Select => "SELECT",
            Self::Insert => "INSERT",
            Self::Update => "UPDATE",
            Self::Delete => "DELETE",
        }
    }
}

/// Row-level security configuration for one operation on one entity.
///
/// Generated metadata uses either a custom predicate or a conservative
/// predicate built from scope, tenant column, and owner column. A policy with no
/// predicate and no generated fields intentionally emits no PostgreSQL policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RlsOperationPolicy {
    /// Operation this policy applies to.
    pub operation: RlsOperation,
    /// Custom SQL predicate used exactly as provided.
    pub predicate: Option<&'static str>,
    /// Exact scope checked with `graphql_orm.has_scope(...)`.
    pub scope: Option<&'static str>,
    /// Database column compared with `graphql_orm.current_tenant_id()`.
    pub tenant_column: Option<&'static str>,
    /// Database column compared with `graphql_orm.current_user_id()`.
    pub owner_column: Option<&'static str>,
}

impl RlsOperationPolicy {
    /// Create a policy backed by an exact custom SQL predicate.
    pub const fn custom(operation: RlsOperation, predicate: &'static str) -> Self {
        Self {
            operation,
            predicate: Some(predicate),
            scope: None,
            tenant_column: None,
            owner_column: None,
        }
    }

    /// Create a policy whose predicate is generated from configured fields.
    pub const fn generated(
        operation: RlsOperation,
        scope: Option<&'static str>,
        tenant_column: Option<&'static str>,
        owner_column: Option<&'static str>,
    ) -> Self {
        Self {
            operation,
            predicate: None,
            scope,
            tenant_column,
            owner_column,
        }
    }
}

/// Generated RLS metadata for one entity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RlsEntityMetadata {
    /// Rust entity name.
    pub entity_name: &'static str,
    /// Quoted database table path used in generated SQL.
    pub table_name: &'static str,
    /// Whether to emit `FORCE ROW LEVEL SECURITY`.
    pub force: bool,
    /// Operation policies for this table.
    pub policies: &'static [RlsOperationPolicy],
}

/// Collection of all generated RLS metadata in a schema root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RlsSchemaModel {
    /// Entity-level RLS metadata.
    pub entities: Vec<RlsEntityMetadata>,
}

impl RlsSchemaModel {
    /// Build an RLS model from generated optional entity metadata.
    pub fn from_entities(entities: &[Option<&'static RlsEntityMetadata>]) -> Self {
        Self {
            entities: entities
                .iter()
                .filter_map(|entity| (*entity).cloned())
                .collect(),
        }
    }

    /// Stable hash of the RLS target for planning and history metadata.
    pub fn stable_hash(&self) -> String {
        stable_rls_schema_hash(self)
    }
}

/// Full desired database target for schema management.
///
/// This extends table schema metadata with optional PostgreSQL RLS metadata.
/// `schema_roots!` generates a `graphql_orm_schema_target()` helper returning
/// this type.
#[derive(Clone, Debug, PartialEq)]
pub struct SchemaTarget {
    /// Desired tables, columns, indexes, constraints, and extensions.
    pub schema: SchemaModel,
    /// Desired PostgreSQL RLS state.
    pub rls: RlsSchemaModel,
}

impl SchemaTarget {
    /// Build a full schema target from generated entity metadata.
    pub fn from_entities(
        entities: &[&EntityMetadata],
        rls_entities: &[Option<&'static RlsEntityMetadata>],
    ) -> Self {
        Self {
            schema: SchemaModel::from_entities(entities),
            rls: RlsSchemaModel::from_entities(rls_entities),
        }
    }

    /// Stable hash covering both table schema and RLS metadata.
    pub fn stable_hash(&self) -> String {
        let canonical = format!(
            "schema:{}\nrls:{}\n",
            self.schema.stable_hash(),
            self.rls.stable_hash()
        );
        format!("{:016x}", fnv1a64(canonical.as_bytes()))
    }
}

/// Planned RLS SQL statements for a full schema target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RlsPolicyPlan {
    /// Backend name used when the plan was produced.
    pub backend: &'static str,
    /// Stable hash of the target RLS model.
    pub target_rls_hash: String,
    /// Deterministic SQL statements for helper functions, RLS flags, and policies.
    pub statements: Vec<String>,
}

/// Planned table migration plus RLS SQL for a [`SchemaTarget`].
#[derive(Clone, Debug, PartialEq)]
pub struct PlannedSchemaTarget {
    /// Migration version identifier.
    pub version: String,
    /// Human-readable migration description.
    pub description: String,
    /// Backend name used when the plan was produced.
    pub backend: &'static str,
    /// Stable hash of the introspected source table schema, when available.
    pub source_schema_hash: Option<String>,
    /// Stable hash of the target table schema.
    pub target_schema_hash: String,
    /// Stable hash of the full target, including RLS.
    pub target_hash: String,
    /// Stable hash of rendered table and RLS statements.
    pub plan_hash: String,
    /// Table migration plan.
    pub migration: PlannedMigration,
    /// RLS policy plan.
    pub rls: RlsPolicyPlan,
    /// Combined table migration and RLS statements in execution order.
    pub statements: Vec<String>,
}

/// Validation report for a full schema target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaTargetValidationReport {
    /// Backend name used for validation.
    pub backend: &'static str,
    /// Runtime schema policy used for validation.
    pub policy: SchemaPolicy,
    /// Table-schema validation report.
    pub schema: SchemaValidationReport,
    /// RLS-specific diagnostics.
    pub rls_diagnostics: Vec<SchemaDiagnostic>,
}

impl SchemaTargetValidationReport {
    /// Return true when table or RLS diagnostics include an error.
    pub fn has_errors(&self) -> bool {
        self.schema.has_errors()
            || self
                .rls_diagnostics
                .iter()
                .any(|diagnostic| diagnostic.severity == SchemaDiagnosticSeverity::Error)
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EntityBackupDescriptor {
    pub entity_name: String,
    pub table_name: String,
    /// The first (or only) primary-key column.
    pub primary_key_column: String,
    /// Every primary-key column in key order when the key has more than one column; empty for a
    /// single-column key. Export orders by the whole key and a row's identity encodes all of it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub primary_key_columns: Vec<String>,
    /// Whether this entity's append-only enforcement supports bounded purge.
    #[serde(default)]
    pub retention_purge: bool,
    pub export_order: i32,
    pub restore_order: i32,
    pub columns: Vec<ColumnBackupDescriptor>,
    pub dependencies: Vec<EntityDependencyDescriptor>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ColumnBackupDescriptor {
    pub column_name: String,
    pub rust_field_name: String,
    pub logical_type: BackupValueKind,
    /// Exact storage definition for [`BackupValueKind::Decimal`].
    #[serde(default)]
    pub decimal: Option<DecimalDef>,
    pub nullable: bool,
    pub is_primary_key: bool,
    pub is_generated: bool,
    pub backup_policy: ColumnBackupPolicy,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EntityDependencyDescriptor {
    pub entity_name: String,
    pub table_name: String,
    pub source_column: String,
    pub target_column: String,
    pub nullable: bool,
    pub on_delete: DeletePolicy,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GraphqlOrmSchemaSnapshot {
    pub backend: String,
    pub migration_version: String,
    pub entities: Vec<EntityBackupDescriptor>,
    pub schema_hash: String,
}

/// A named schema ABI stage.
///
/// Each stage points at a complete target [`SchemaModel`]. The schema manager
/// can compute a forward plan from the currently applied stage to a later
/// stage.
#[derive(Clone, Debug, PartialEq)]
pub struct SchemaStage {
    pub version: String,
    pub description: String,
    pub target_schema: SchemaModel,
    pub target_schema_hash: String,
}

impl SchemaStage {
    pub fn new(
        version: impl Into<String>,
        description: impl Into<String>,
        target_schema: SchemaModel,
    ) -> Self {
        let target_schema_hash = target_schema.stable_hash();
        Self {
            version: version.into(),
            description: description.into(),
            target_schema,
            target_schema_hash,
        }
    }

    pub fn from_schema_model(
        version: impl Into<String>,
        description: impl Into<String>,
        target_schema: SchemaModel,
    ) -> Self {
        Self::new(version, description, target_schema)
    }

    pub fn from_entities(
        version: impl Into<String>,
        description: impl Into<String>,
        entities: &[&EntityMetadata],
    ) -> Self {
        Self::new(version, description, SchemaModel::from_entities(entities))
    }
}

/// Ordered schema ABI used for automatic forward upgrades.
///
/// Stages are interpreted in vector order. Versions must be unique, and a
/// database can be upgraded only along a known forward path.
#[derive(Clone, Debug, PartialEq)]
pub struct SchemaAbi {
    pub stages: Vec<SchemaStage>,
}

impl SchemaAbi {
    pub fn new(stages: Vec<SchemaStage>) -> crate::Result<Self> {
        let mut seen = std::collections::HashSet::new();
        for stage in &stages {
            stage.target_schema.validate_physical_contract()?;
            if stage.version.trim().is_empty() {
                return Err(sqlx::Error::Protocol(
                    "Schema ABI stage version must not be empty".to_string(),
                ));
            }
            if !seen.insert(stage.version.clone()) {
                return Err(sqlx::Error::Protocol(format!(
                    "Duplicate schema ABI stage version: {}",
                    stage.version
                )));
            }
        }
        Ok(Self { stages })
    }

    pub fn latest(&self) -> Option<&SchemaStage> {
        self.stages.last()
    }

    pub fn stage(&self, version: &str) -> Option<&SchemaStage> {
        self.stages.iter().find(|stage| stage.version == version)
    }

    pub fn path(
        &self,
        from_version: Option<&str>,
        to_version: &str,
    ) -> crate::Result<Vec<&SchemaStage>> {
        let to_index = self
            .stages
            .iter()
            .position(|stage| stage.version == to_version)
            .ok_or_else(|| {
                sqlx::Error::Protocol(format!("Unknown target schema ABI version: {to_version}"))
            })?;

        let from_index = match from_version {
            Some(version) => Some(
                self.stages
                    .iter()
                    .position(|stage| stage.version == version)
                    .ok_or_else(|| {
                        sqlx::Error::Protocol(format!(
                            "Current schema ABI version {version} is not present in the ABI"
                        ))
                    })?,
            ),
            None => None,
        };

        if let Some(from_index) = from_index
            && from_index > to_index
        {
            return Err(sqlx::Error::Protocol(format!(
                "Cannot downgrade schema ABI from {} to {}",
                self.stages[from_index].version, to_version
            )));
        }

        let start = from_index.map(|index| index + 1).unwrap_or(0);
        Ok(self.stages[start..=to_index].iter().collect())
    }
}

/// One pending [`SchemaStage`] planned against the live schema or the
/// projected result of the preceding pending stage.
#[derive(Clone, Debug, PartialEq)]
pub struct PlannedSchemaStage {
    pub version: String,
    pub description: String,
    pub target_schema_hash: String,
    pub plan: MigrationPlan,
    /// The live schema restricted to stage-declared tables for the first pending
    /// stage. Later stages use the projected schema, including opaque indexes
    /// preserved by earlier stages.
    pub source_schema: SchemaModel,
}

impl PlannedSchemaStage {
    /// The stage's steps classified for [`MigrationPlan::backend`] against
    /// [`source_schema`](Self::source_schema), as
    /// [`SchemaManager::plan_migration_to_entities`](super::SchemaManager::plan_migration_to_entities)
    /// classifies against the live schema.
    ///
    /// Stage application refuses these steps according to [`ApplyOptions`].
    pub fn steps(&self) -> Vec<PlannedMigrationStep> {
        super::migrations::classify_migration_steps_for_backend(
            self.plan.backend,
            &self.plan.steps,
            &self.source_schema,
        )
    }

    /// The highest step risk in this stage, or `None` when it has no steps.
    pub fn highest_risk(&self) -> Option<MigrationRisk> {
        self.steps().into_iter().map(|step| step.risk).max()
    }
}

impl From<&EntityMetadata> for TableModel {
    fn from(value: &EntityMetadata) -> Self {
        super::owned_schema::OwnedTableModel::from(value).into_legacy()
    }
}

impl SchemaModel {
    pub fn from_entities(entities: &[&EntityMetadata]) -> Self {
        super::owned_schema::OwnedSchemaModel::from_entities(entities).into_legacy()
    }
}

pub(super) fn find_invalid_relation_metadata<'a>(
    entities: &[&'a EntityMetadata],
) -> Option<(&'a EntityMetadata, &'a RelationMetadata, String)> {
    entities.iter().find_map(|entity| {
        entity.relations.iter().find_map(|relation| {
            if let Some(error) = relation.key_visibility_length_error() {
                return Some((*entity, relation, error));
            }
            if relation.emit_foreign_key
                && let Some((option, phrase)) = relation.non_public_key_diagnostic_labels()
            {
                return Some((
                    *entity,
                    relation,
                    format!(
                        "relation `{}` combines {option} with emit_foreign_key; set emit_fk = false because a foreign key over {phrase} can reveal whether a target row exists",
                        relation.field_name
                    ),
                ));
            }
            None
        })
    })
}

pub(super) fn validate_static_entity_relations(entities: &[&EntityMetadata]) -> crate::Result<()> {
    if let Some((entity, _relation, message)) = find_invalid_relation_metadata(entities) {
        return Err(sqlx::Error::Protocol(format!(
            "entity `{}` {message}",
            entity.entity_name
        )));
    }
    Ok(())
}

/// Retain the physical name used by backup descriptors for a literal dotted
/// column. The backup engine quotes raw names itself.
fn backup_column_name(name: &str) -> String {
    if name.contains('.') {
        for backend in [DatabaseBackend::Postgres, DatabaseBackend::Mssql] {
            if let Some(raw) = backend.delimited_column_name(name) {
                return raw;
            }
        }
    }
    name.to_owned()
}

pub fn backup_descriptors_from_entities(
    entities: &[&EntityMetadata],
) -> Vec<EntityBackupDescriptor> {
    let entity_table_names = entities
        .iter()
        .map(|entity| (entity.entity_name, entity.table_name))
        .collect::<std::collections::BTreeMap<_, _>>();
    let entity_metadata_by_table = entities
        .iter()
        .map(|entity| (entity.table_name, *entity))
        .collect::<std::collections::BTreeMap<_, _>>();
    let restore_ranks = restore_ranks_from_entities(entities, &entity_table_names);

    entities
        .iter()
        .filter(|entity| entity.backup_enabled)
        .map(|entity| {
            let restore_order = entity
                .backup_restore_order
                .unwrap_or_else(|| restore_ranks.get(entity.table_name).copied().unwrap_or(0) * 10);
            let export_order = entity.backup_export_order.unwrap_or(restore_order);
            let columns = entity
                .fields
                .iter()
                .map(|field| ColumnBackupDescriptor {
                    column_name: backup_column_name(field.name),
                    rust_field_name: field.rust_name.to_string(),
                    logical_type: field.logical_type,
                    decimal: field.decimal,
                    nullable: field.nullable,
                    is_primary_key: field.is_primary_key,
                    is_generated: field.is_generated,
                    backup_policy: field.backup_policy,
                })
                .collect::<Vec<_>>();
            let dependencies = entity
                .relations
                .iter()
                .filter(|relation| relation.emit_foreign_key)
                .map(|relation| {
                    let target_table = entity_table_names
                        .get(relation.target_type)
                        .copied()
                        .unwrap_or(relation.target_type);
                    let target_entity = entity_metadata_by_table
                        .get(target_table)
                        .map(|metadata| metadata.entity_name)
                        .unwrap_or(relation.target_type);
                    let nullable = entity
                        .fields
                        .iter()
                        .find(|field| field.name == relation.source_column)
                        .map(|field| field.nullable)
                        .unwrap_or(false);
                    EntityDependencyDescriptor {
                        entity_name: target_entity.to_string(),
                        table_name: target_table.to_string(),
                        source_column: backup_column_name(relation.source_column),
                        target_column: backup_column_name(relation.target_column),
                        nullable,
                        on_delete: relation.on_delete.clone(),
                    }
                })
                .collect::<Vec<_>>();

            EntityBackupDescriptor {
                entity_name: entity.entity_name.to_string(),
                table_name: entity.table_name.to_string(),
                primary_key_column: backup_column_name(entity.primary_key),
                primary_key_columns: if entity.primary_keys.len() > 1 {
                    entity
                        .primary_keys
                        .iter()
                        .map(|name| backup_column_name(name))
                        .collect()
                } else {
                    Vec::new()
                },
                retention_purge: entity.retention_policy.is_some(),
                export_order,
                restore_order,
                columns,
                dependencies,
            }
        })
        .collect()
}

impl EntityBackupDescriptor {
    /// The primary-key columns in key order: `primary_key_columns`, or the single
    /// `primary_key_column`.
    pub fn key_columns(&self) -> Vec<&str> {
        if self.primary_key_columns.is_empty() {
            vec![self.primary_key_column.as_str()]
        } else {
            self.primary_key_columns
                .iter()
                .map(String::as_str)
                .collect()
        }
    }
}

pub fn schema_snapshot_from_entities(
    backend: DatabaseBackend,
    migration_version: impl Into<String>,
    entities: &[&EntityMetadata],
) -> GraphqlOrmSchemaSnapshot {
    let entities = backup_descriptors_from_entities(entities);
    let schema_hash = stable_schema_hash(&entities);
    GraphqlOrmSchemaSnapshot {
        backend: format!("{backend:?}"),
        migration_version: migration_version.into(),
        entities,
        schema_hash,
    }
}

pub fn stable_schema_hash(entities: &[EntityBackupDescriptor]) -> String {
    let mut canonical = String::new();
    let mut entities = entities.iter().collect::<Vec<_>>();
    entities.sort_by(|left, right| left.table_name.cmp(&right.table_name));

    for entity in entities {
        canonical.push_str("entity:");
        canonical.push_str(&entity.entity_name);
        canonical.push('|');
        canonical.push_str(&entity.table_name);
        canonical.push('|');
        canonical.push_str(&entity.primary_key_column);
        // Omitted for single-column keys, so their schema hashes are unchanged.
        if !entity.primary_key_columns.is_empty() {
            canonical.push_str("|key:");
            canonical.push_str(&entity.primary_key_columns.join(","));
        }
        if entity.retention_purge {
            canonical.push_str("|retention_purge");
        }
        canonical.push('\n');

        let mut columns = entity.columns.iter().collect::<Vec<_>>();
        columns.sort_by(|left, right| left.column_name.cmp(&right.column_name));
        for column in columns {
            canonical.push_str("column:");
            canonical.push_str(&column.column_name);
            canonical.push('|');
            canonical.push_str(&column.rust_field_name);
            canonical.push('|');
            canonical.push_str(column.logical_type.as_schema_str());
            if let Some(decimal) = column.decimal {
                canonical.push('|');
                canonical.push_str(&decimal.precision().to_string());
                canonical.push(':');
                canonical.push_str(&decimal.scale().to_string());
            }
            canonical.push('|');
            canonical.push_str(if column.nullable {
                "nullable"
            } else {
                "not_null"
            });
            canonical.push('|');
            canonical.push_str(if column.is_primary_key {
                "pk"
            } else {
                "not_pk"
            });
            canonical.push('|');
            canonical.push_str(if column.is_generated {
                "generated"
            } else {
                "not_generated"
            });
            canonical.push('|');
            canonical.push_str(match column.backup_policy {
                ColumnBackupPolicy::Include => "include",
                ColumnBackupPolicy::Exclude => "exclude",
                ColumnBackupPolicy::Redact => "redact",
            });
            canonical.push('\n');
        }

        let mut dependencies = entity.dependencies.iter().collect::<Vec<_>>();
        dependencies.sort_by(|left, right| {
            (
                &left.table_name,
                &left.source_column,
                &left.target_column,
                &left.on_delete,
            )
                .cmp(&(
                    &right.table_name,
                    &right.source_column,
                    &right.target_column,
                    &right.on_delete,
                ))
        });
        for dependency in dependencies {
            canonical.push_str("dependency:");
            canonical.push_str(&dependency.table_name);
            canonical.push('|');
            canonical.push_str(&dependency.source_column);
            canonical.push('|');
            canonical.push_str(&dependency.target_column);
            canonical.push('|');
            canonical.push_str(if dependency.nullable {
                "nullable"
            } else {
                "not_null"
            });
            canonical.push('|');
            canonical.push_str(dependency.on_delete.as_sql());
            canonical.push('\n');
        }
    }

    format!("{:016x}", fnv1a64(canonical.as_bytes()))
}

pub fn stable_schema_model_hash(schema: &SchemaModel) -> String {
    super::owned_schema::stable_schema_view_hash(&super::owned_schema::SchemaRef::from(schema))
}

/// Compute the stable hash used for generated RLS schema models.
///
/// The hash is order-independent for entities and operation policies, making it
/// suitable for plan metadata and drift checks.
pub fn stable_rls_schema_hash(schema: &RlsSchemaModel) -> String {
    let mut canonical = String::new();
    let mut entities = schema.entities.iter().collect::<Vec<_>>();
    entities.sort_by(|left, right| left.table_name.cmp(right.table_name));

    for entity in entities {
        canonical.push_str("rls_table:");
        canonical.push_str(entity.entity_name);
        canonical.push('|');
        canonical.push_str(entity.table_name);
        canonical.push('|');
        canonical.push_str(if entity.force { "force" } else { "enable" });
        canonical.push('\n');

        let mut policies = entity.policies.iter().collect::<Vec<_>>();
        policies.sort_by_key(|left| left.operation);
        for policy in policies {
            canonical.push_str("policy:");
            canonical.push_str(policy.operation.as_str());
            canonical.push('|');
            canonical.push_str(policy.predicate.unwrap_or(""));
            canonical.push('|');
            canonical.push_str(policy.scope.unwrap_or(""));
            canonical.push('|');
            canonical.push_str(policy.tenant_column.unwrap_or(""));
            canonical.push('|');
            canonical.push_str(policy.owner_column.unwrap_or(""));
            canonical.push('\n');
        }
    }

    format!("{:016x}", fnv1a64(canonical.as_bytes()))
}

impl BackupValueKind {
    pub fn as_schema_str(self) -> &'static str {
        match self {
            BackupValueKind::Null => "null",
            BackupValueKind::Bool => "bool",
            BackupValueKind::Integer => "integer",
            BackupValueKind::Float => "float",
            BackupValueKind::Decimal => "decimal",
            BackupValueKind::String => "string",
            BackupValueKind::Uuid => "uuid",
            BackupValueKind::Json => "json",
            BackupValueKind::Bytes => "bytes",
            BackupValueKind::DateTime => "date_time",
        }
    }
}

fn restore_ranks_from_entities(
    entities: &[&EntityMetadata],
    entity_table_names: &std::collections::BTreeMap<&'static str, &'static str>,
) -> std::collections::BTreeMap<&'static str, i32> {
    fn visit(
        table_name: &'static str,
        tables: &std::collections::BTreeMap<&'static str, &EntityMetadata>,
        entity_table_names: &std::collections::BTreeMap<&'static str, &'static str>,
        visiting: &mut std::collections::BTreeSet<&'static str>,
        visited: &mut std::collections::BTreeSet<&'static str>,
        ordered: &mut Vec<&'static str>,
    ) {
        if visited.contains(table_name) || visiting.contains(table_name) {
            return;
        }
        let Some(entity) = tables.get(table_name) else {
            return;
        };

        visiting.insert(table_name);
        for relation in entity
            .relations
            .iter()
            .filter(|relation| relation.emit_foreign_key)
        {
            let target_table = entity_table_names
                .get(relation.target_type)
                .copied()
                .unwrap_or(relation.target_type);
            if tables.contains_key(target_table) {
                visit(
                    target_table,
                    tables,
                    entity_table_names,
                    visiting,
                    visited,
                    ordered,
                );
            }
        }
        visiting.remove(table_name);
        visited.insert(table_name);
        ordered.push(table_name);
    }

    let tables = entities
        .iter()
        .filter(|entity| entity.backup_enabled)
        .map(|entity| (entity.table_name, *entity))
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut ordered = Vec::new();
    let mut visiting = std::collections::BTreeSet::new();
    let mut visited = std::collections::BTreeSet::new();
    for table_name in tables.keys() {
        visit(
            table_name,
            &tables,
            entity_table_names,
            &mut visiting,
            &mut visited,
            &mut ordered,
        );
    }

    ordered
        .into_iter()
        .enumerate()
        .map(|(index, table_name)| (table_name, index as i32))
        .collect()
}

pub(crate) fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[derive(Clone, Debug, PartialEq)]
#[allow(
    clippy::large_enum_variant,
    reason = "maintain the public migration step variant payloads"
)]
pub enum MigrationStep {
    EnableExtension {
        name: String,
    },
    CreateTable(TableModel),
    DropTable {
        table_name: String,
    },
    AddColumn {
        table_name: String,
        column: ColumnModel,
    },
    DropColumn {
        table_name: String,
        column_name: String,
    },
    AlterColumn {
        table_name: String,
        before: ColumnModel,
        after: ColumnModel,
    },
    CreateIndex {
        table_name: String,
        index: IndexMetadata,
    },
    DropIndex {
        table_name: String,
        index_name: String,
    },
    CreateSearchIndex {
        table_name: String,
        index: SearchIndexModel,
    },
    DropSearchIndex {
        table_name: String,
        index_name: String,
    },
    AlterSearchIndex {
        table_name: String,
        before: SearchIndexModel,
        after: SearchIndexModel,
    },
    AddForeignKey {
        table_name: String,
        foreign_key: ForeignKeyModel,
    },
    DropForeignKey {
        table_name: String,
        foreign_key: ForeignKeyModel,
    },
    SetAppendOnly {
        /// Managed physical table whose enforcement contract changes.
        table_name: String,
        /// Whether append-only enforcement is enabled after this step.
        enabled: bool,
        /// Whether enforcement admits exact ORM bounded-retention context.
        retention_purge: bool,
    },
    SetCompositeUniques {
        table_name: String,
        before: Vec<Vec<String>>,
        after: Vec<Vec<String>>,
    },
    SetCheckConstraints {
        table_name: String,
        before: Vec<CheckConstraintModel>,
        after: Vec<CheckConstraintModel>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct SchemaDiff {
    pub steps: Vec<MigrationStep>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MigrationPlan {
    pub backend: DatabaseBackend,
    pub steps: Vec<MigrationStep>,
    pub statements: Vec<String>,
}

/// Runtime schema ownership and safety policy.
///
/// Backend features compile database support. `SchemaPolicy` decides which
/// schema-management operations and generated write paths are allowed for a
/// concrete [`crate::db::Database`] value.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SchemaPolicy {
    /// Existing database is the source of truth; query and validation only.
    ExternalReadOnly,
    /// Existing database is the source of truth; entity writes may run, schema application may not.
    ExternalWritable,
    /// Compare metadata to the live schema without planning or applying changes.
    ValidateOnly,
    /// Validate and build migration plans without applying them.
    PlanOnly,
    /// Rust entity metadata is the source of truth; explicit application is allowed.
    Managed,
}

impl SchemaPolicy {
    pub const fn allows_entity_writes(self) -> bool {
        !matches!(self, Self::ExternalReadOnly)
    }

    pub const fn allows_validation(self) -> bool {
        true
    }

    pub const fn allows_planning(self) -> bool {
        matches!(
            self,
            Self::ExternalWritable | Self::PlanOnly | Self::Managed
        )
    }

    pub const fn allows_application(self) -> bool {
        matches!(self, Self::Managed)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExternalReadOnly => "external_read_only",
            Self::ExternalWritable => "external_writable",
            Self::ValidateOnly => "validate_only",
            Self::PlanOnly => "plan_only",
            Self::Managed => "managed",
        }
    }
}

impl std::fmt::Display for SchemaPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for SchemaPolicy {
    type Err = sqlx::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "external_read_only" => Ok(Self::ExternalReadOnly),
            "external_writable" => Ok(Self::ExternalWritable),
            "validate_only" => Ok(Self::ValidateOnly),
            "plan_only" => Ok(Self::PlanOnly),
            "managed" => Ok(Self::Managed),
            other => Err(sqlx::Error::Protocol(format!(
                "Unknown graphql-orm schema policy: {other}"
            ))),
        }
    }
}

/// Safety switches for explicit migration application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyOptions {
    /// Permit steps classified as [`MigrationRisk::Destructive`].
    pub allow_destructive: bool,
    /// Reject any step that is not classified as [`MigrationRisk::Additive`].
    ///
    /// This is useful for service startup paths that may create missing ORM
    /// tables/indexes but must not alter or rebuild existing structures.
    pub additive_only: bool,
    /// Validate the live schema against the expected ABI baseline before upgrades.
    pub require_clean_schema: bool,
    /// Produce an application report without executing migration SQL.
    pub dry_run: bool,
    /// Optional source schema hash that must match the planned baseline.
    pub expected_current_schema_hash: Option<String>,
    /// Record successful application in `__graphql_orm_migrations`.
    pub record_history: bool,
}

impl Default for ApplyOptions {
    fn default() -> Self {
        Self {
            allow_destructive: false,
            additive_only: false,
            require_clean_schema: true,
            dry_run: false,
            expected_current_schema_hash: None,
            record_history: true,
        }
    }
}

/// Options that affect how migration plans are built.
///
/// The default is [`PlanOptions::managed_tables_only`]: a plan never drops a
/// live table merely because the target schema does not declare it. The ORM
/// keeps no record of which tables it created, so an undeclared table may
/// belong to the host or to another application in a shared database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlanOptions {
    /// Ignore live tables that are not present in the target schema.
    ///
    /// `true` by default. With `false`, every live table the target does not
    /// declare is treated as drift and a `DROP TABLE` is planned for it,
    /// whoever created it.
    pub ignore_unmanaged_tables: bool,
}

impl PlanOptions {
    /// Plan against the full current and target schemas: every live table the
    /// target does not declare gets a destructive `DropTable` step.
    ///
    /// This is an explicit statement that the ORM owns every table the
    /// introspected schema reports. Use it to remove a table whose entity was
    /// deleted, in a database (or PostgreSQL schema) that holds no tables of
    /// the host's own. Applying the drops still needs
    /// [`ApplyOptions::allow_destructive`].
    pub const fn strict() -> Self {
        Self {
            ignore_unmanaged_tables: false,
        }
    }

    /// Plan only tables present in the target schema and ignore unrelated
    /// live tables. This is the default.
    pub const fn managed_tables_only() -> Self {
        Self {
            ignore_unmanaged_tables: true,
        }
    }
}

impl Default for PlanOptions {
    fn default() -> Self {
        Self::managed_tables_only()
    }
}

/// Scoped allowlist of reviewed `(table_name, index_name)` opaque catalog
/// indexes (such as legacy partial indexes sharing a declared ORM index name)
/// that migration planning may replace with `DropIndex` + `CreateIndex`.
///
/// By default the allowlist is empty and every conflicting opaque catalog index
/// fails closed during planning. Pass a populated `OpaqueIndexReplacements` to
/// [`SchemaManager::plan_migration_to_entities_with_replacements`](super::SchemaManager::plan_migration_to_entities_with_replacements),
/// [`SchemaManager::plan_migration_with_options_and_replacements`](super::SchemaManager::plan_migration_with_options_and_replacements),
/// [`SchemaManager::plan_schema_target_with_replacements`](super::SchemaManager::plan_schema_target_with_replacements), or
/// [`SchemaManager::plan_owned_migration_with_replacements`](super::SchemaManager::plan_owned_migration_with_replacements) to opt into
/// replacing specific reviewed indexes.
///
/// Replacement steps remain [`MigrationRisk::Destructive`] and still require
/// [`ApplyOptions::allow_destructive`] at apply time. Any conflicting opaque
/// index not present in this allowlist continues to fail closed.
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpaqueIndexReplacements {
    indexes: std::collections::BTreeSet<(String, String)>,
}

impl OpaqueIndexReplacements {
    /// Create an empty allowlist (every opaque catalog index conflict fails closed).
    pub const fn new() -> Self {
        Self {
            indexes: std::collections::BTreeSet::new(),
        }
    }

    /// Allow planning `DropIndex` + `CreateIndex` to replace one reviewed
    /// opaque catalog index (for example a legacy partial index) on
    /// `table_name` that shares a declared ORM index's name and differs from
    /// the declaration.
    ///
    /// Replacement steps remain [`MigrationRisk::Destructive`] and still
    /// require [`ApplyOptions::allow_destructive`] at apply time. Any opaque
    /// index conflict not present in this allowlist continues to fail closed.
    pub fn allow(mut self, table_name: impl Into<String>, index_name: impl Into<String>) -> Self {
        self.indexes.insert((table_name.into(), index_name.into()));
        self
    }

    /// Allow planning `DropIndex` + `CreateIndex` to replace each reviewed
    /// `(table_name, index_name)` opaque catalog index in `indexes`.
    ///
    /// Replacement steps remain [`MigrationRisk::Destructive`] and still
    /// require [`ApplyOptions::allow_destructive`] at apply time. Any opaque
    /// index conflict not present in this allowlist continues to fail closed.
    pub fn allow_all<T, I>(mut self, indexes: impl IntoIterator<Item = (T, I)>) -> Self
    where
        T: Into<String>,
        I: Into<String>,
    {
        self.indexes.extend(
            indexes
                .into_iter()
                .map(|(table, index)| (table.into(), index.into())),
        );
        self
    }

    /// Returns `true` when no opaque catalog indexes are allowlisted for replacement.
    pub fn is_empty(&self) -> bool {
        self.indexes.is_empty()
    }

    /// Reviewed `(table_name, index_name)` opaque catalog indexes explicitly
    /// allowlisted for `DropIndex` + `CreateIndex` replacement.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.indexes
            .iter()
            .map(|(table, index)| (table.as_str(), index.as_str()))
    }

    pub(super) fn allows(
        &self,
        backend: DatabaseBackend,
        table_name: &str,
        index_name: &str,
    ) -> bool {
        if self.indexes.is_empty() {
            return false;
        }
        let matches_table = |allowed: &str| match backend {
            DatabaseBackend::Sqlite => backend
                .identifier_part_name(allowed)
                .eq_ignore_ascii_case(&backend.identifier_part_name(table_name)),
            DatabaseBackend::Postgres => {
                super::dialect::postgres_resolved_identifier_parts(allowed)
                    == super::dialect::postgres_resolved_identifier_parts(table_name)
            }
            DatabaseBackend::Mssql => {
                match (
                    backend.mssql_schema_and_table(allowed),
                    backend.mssql_schema_and_table(table_name),
                ) {
                    (Some(a), Some(b)) => a == b,
                    _ => allowed == table_name,
                }
            }
            DatabaseBackend::Mysql => allowed == table_name,
        };
        let matches_index = |allowed: &str| match backend {
            DatabaseBackend::Sqlite => backend
                .identifier_part_name(allowed)
                .eq_ignore_ascii_case(&backend.identifier_part_name(index_name)),
            DatabaseBackend::Postgres => {
                super::dialect::postgres_resolved_identifier(allowed)
                    == super::dialect::postgres_resolved_identifier(index_name)
            }
            DatabaseBackend::Mssql => {
                backend.identifier_part_name(allowed) == backend.identifier_part_name(index_name)
            }
            DatabaseBackend::Mysql => allowed == index_name,
        };
        self.indexes.iter().any(|(allowed_table, allowed_index)| {
            matches_table(allowed_table) && matches_index(allowed_index)
        })
    }
}

/// Crate-private planning context pairing [`PlanOptions`] with an optional
/// [`OpaqueIndexReplacements`] allowlist.
#[derive(Clone, Copy, Debug)]
pub(super) struct PlanSettings<'a> {
    pub(super) options: PlanOptions,
    pub(super) opaque_index_replacements: &'a OpaqueIndexReplacements,
}

impl<'a> PlanSettings<'a> {
    pub(super) const fn new(
        options: PlanOptions,
        opaque_index_replacements: &'a OpaqueIndexReplacements,
    ) -> Self {
        Self {
            options,
            opaque_index_replacements,
        }
    }

    pub(super) fn default_replacements() -> &'static OpaqueIndexReplacements {
        static EMPTY: OpaqueIndexReplacements = OpaqueIndexReplacements::new();
        &EMPTY
    }

    pub(super) fn with_options(options: PlanOptions) -> Self {
        Self::new(options, Self::default_replacements())
    }

    pub(super) fn default_settings() -> Self {
        Self::with_options(PlanOptions::default())
    }

    pub(super) fn allows_replacing_opaque_index(
        &self,
        backend: DatabaseBackend,
        table_name: &str,
        index_name: &str,
    ) -> bool {
        self.opaque_index_replacements
            .allows(backend, table_name, index_name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaDiagnosticSeverity {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaDiagnosticKind {
    MissingTable,
    ExtraTable,
    MissingColumn,
    ExtraColumn,
    NullabilityMismatch,
    TypeMismatch,
    PrimaryKeyMismatch,
    IndexMismatch,
    UniqueConstraintMismatch,
    ForeignKeyMismatch,
    UnsupportedBackendCapability,
    WriteFieldOnReadOnlyBackend,
    ReadOnlyFieldWritable,
    RlsMismatch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaDiagnostic {
    pub severity: SchemaDiagnosticSeverity,
    pub kind: SchemaDiagnosticKind,
    pub table: Option<String>,
    pub column: Option<String>,
    pub message: String,
}

/// Structured result of validating a current schema model against a target model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaValidationReport {
    pub backend: &'static str,
    pub policy: SchemaPolicy,
    pub current_schema_hash: Option<String>,
    pub target_schema_hash: String,
    pub diagnostics: Vec<SchemaDiagnostic>,
}

impl SchemaValidationReport {
    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == SchemaDiagnosticSeverity::Error)
    }
}

/// Risk of one migration step, ordered from least to most risky.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MigrationRisk {
    Additive,
    Compatible,
    Risky,
    Destructive,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlannedMigrationStep {
    pub step: MigrationStep,
    pub risk: MigrationRisk,
    pub reason: String,
}

/// A backend-rendered migration plan with stable hashes and risk-classified steps.
#[derive(Clone, Debug, PartialEq)]
pub struct PlannedMigration {
    pub version: String,
    pub description: String,
    pub backend: &'static str,
    pub source_schema_hash: Option<String>,
    pub target_schema_hash: String,
    pub plan_hash: String,
    pub steps: Vec<PlannedMigrationStep>,
    pub statements: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlannedSchemaUpgrade {
    pub stages: Vec<PlannedMigration>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppliedMigrationReport {
    pub version: String,
    pub dry_run: bool,
    pub statements_applied: usize,
    /// True when the version was already present in migration history and no
    /// statements were re-executed. Restart/idempotent apply paths set this.
    pub already_applied: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppliedSchemaUpgrade {
    pub applied: Vec<AppliedMigrationReport>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppliedMigrationRecord {
    pub version: String,
    pub description: String,
    pub applied_at: Option<String>,
    pub backend: Option<String>,
    pub graphql_orm_version: Option<String>,
    pub source_schema_hash: Option<String>,
    pub target_schema_hash: Option<String>,
    pub plan_hash: Option<String>,
    pub policy: Option<String>,
}

impl AppliedMigrationRecord {
    pub fn legacy(version: String) -> Self {
        Self {
            version,
            description: String::new(),
            applied_at: None,
            backend: None,
            graphql_orm_version: None,
            source_schema_hash: None,
            target_schema_hash: None,
            plan_hash: None,
            policy: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrationApplicationMetadata {
    pub backend: &'static str,
    pub graphql_orm_version: &'static str,
    pub source_schema_hash: Option<String>,
    pub target_schema_hash: String,
    pub plan_hash: String,
    pub policy: SchemaPolicy,
}

#[cfg(test)]
mod mssql_money_domain_tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn exact_money_domain_preserves_portable_decimal_limit() {
        let money = DecimalDef::mssql_money();
        for text in [
            "-922337203685477.5808",
            "922337203685477.5807",
            "0",
            "0.0001",
            "-0.0001",
        ] {
            let value = rust_decimal::Decimal::from_str(text).unwrap();
            assert_eq!(money.normalize(value).unwrap(), value);
        }
        for text in ["922337203685477.5808", "-922337203685477.5809", "0.00001"] {
            assert!(
                money
                    .normalize(rust_decimal::Decimal::from_str(text).unwrap())
                    .is_err()
            );
        }
        assert!(DecimalDef::new(19, 4).is_err());
        assert!(DecimalDef::new(18, 4).is_ok());
        assert_eq!(
            serde_json::to_string(&DecimalDef::new(18, 4).unwrap()).unwrap(),
            r#"{"precision":18,"scale":4}"#
        );
        assert_eq!(
            serde_json::from_str::<DecimalDef>(r#"{"precision":19,"scale":4,"mssql_money":true}"#)
                .unwrap(),
            money
        );
        assert!(serde_json::from_str::<DecimalDef>(r#"{"precision":19,"scale":4}"#).is_err());
    }
}

#[cfg(all(test, any(feature = "sqlite", feature = "postgres", feature = "mssql")))]
mod statement_changed_rows_tests {
    use super::statement_changed_rows;

    #[test]
    fn control_statements_never_count() {
        for sql in [
            "SAVEPOINT graphql_orm_cas",
            "release savepoint graphql_orm_cas",
            "ROLLBACK TO SAVEPOINT graphql_orm_cas",
            "SAVE TRANSACTION graphql_orm_cas",
            "SET LOCAL row_security = off",
        ] {
            assert!(!statement_changed_rows(sql, 1), "{sql}");
        }
    }

    #[test]
    fn data_statements_count_only_changed_rows() {
        for sql in [
            "INSERT INTO t (a) VALUES (?) ON CONFLICT (a) DO NOTHING",
            "  update t SET a = ?",
            "DELETE FROM t",
            "MERGE INTO t USING s ON (t.a = s.a)",
        ] {
            assert!(!statement_changed_rows(sql, 0), "{sql}");
            assert!(statement_changed_rows(sql, 2), "{sql}");
        }
    }

    #[test]
    fn other_statements_count_whatever_they_report() {
        // SQLite reports the previous statement's change count for these.
        assert!(statement_changed_rows(
            "SELECT 1 INTO #source; MERGE INTO t USING #source",
            0
        ));
        assert!(statement_changed_rows("EXEC write_rows", 0));
    }
}
