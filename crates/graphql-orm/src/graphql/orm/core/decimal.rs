#![deny(missing_docs)]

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
