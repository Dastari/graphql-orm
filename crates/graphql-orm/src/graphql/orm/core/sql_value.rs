use super::decimal::{DecimalDef, DecimalValue};
use crate::temporal::{CalendarDate, CivilDateTime};

/// Runtime SQL bind value used by generated queries and mutation helpers.
///
/// The typed `*Null` variants let generated code preserve the intended
/// database type for nullable fields when a backend requires typed null binds.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum SqlValue {
    /// Text value.
    String(String),
    /// Keyset text bound whose PostgreSQL wire type is inferred from the column,
    /// so `CHAR(n)` (`bpchar`), `citext` and `name` compare with their own rules
    /// while `TEXT` and `VARCHAR` keep exact text semantics and index seeks.
    #[doc(hidden)]
    PgKeysetString(String),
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
    #[cfg(feature = "_mssql")]
    Temporal(MssqlTemporalType),
    #[cfg(feature = "_mssql")]
    TemporalText,
}

#[cfg(feature = "_mssql")]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MssqlTemporalType {
    Date,
    DateTime(Option<u8>),
    DateTimeOffset(Option<u8>),
    Time(Option<u8>),
    LegacyDateTime,
    SmallDateTime,
}

#[cfg(feature = "_mssql")]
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

    #[cfg(feature = "_mssql")]
    pub(crate) fn parameter_type(&self) -> MssqlParameterType {
        self.parameter_type
    }
}

impl SqlValue {
    /// Check generated temporal inputs before a statement or mutation hook runs.
    #[cfg(feature = "_mssql")]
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
    #[cfg(feature = "_mssql")]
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

    #[cfg(feature = "_mssql")]
    pub(crate) fn is_typed(&self) -> bool {
        !matches!(self.text, TemporalText::Input(_))
    }

    #[cfg(feature = "_mssql")]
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
    pub(in crate::graphql::orm) fn native_timestamp(
        text: String,
        value: crate::temporal::Timestamp,
    ) -> Self {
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

/// Encode `bytes` as lowercase ASCII hexadecimal in one pre-sized `String`.
pub(crate) fn encode_hex_lower(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(bytes.len() * 2);
    push_hex_lower(&mut encoded, bytes);
    encoded
}

/// Append lowercase ASCII hexadecimal for `bytes` to `encoded`.
pub(crate) fn push_hex_lower(encoded: &mut String, bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    encoded.reserve(bytes.len() * 2);
    for &byte in bytes {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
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
    push_hex_lower(&mut encoded, value);
    encoded
}

/// Produce an unambiguous textual event identifier for an ordered composite key.
#[doc(hidden)]
pub fn composite_key_id(values: &[SqlValue]) -> String {
    fn component(value: &SqlValue) -> String {
        match value {
            SqlValue::String(value) | SqlValue::PgKeysetString(value) => {
                format!("s{}:{value}", value.len())
            }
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
