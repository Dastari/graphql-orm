use super::{AiGraphqlQueryCapabilityLimits, configuration_error, input_error};
use crate::AiError;
use async_graphql::Value as GraphqlValue;
use async_graphql_parser::types::ConstDirective;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub(super) struct ChangedWhere {
    eq: String,
    inclusion: String,
    fields: BTreeMap<String, Operand>,
    maximum_items: u32,
}

impl ChangedWhere {
    pub(super) fn parse(directive: &ConstDirective) -> Result<Self, AiError> {
        let invalid = || configuration_error("generated Changed Where metadata is invalid");
        let arg = |name: &str| directive.get_argument(name).map(|value| &value.node);
        let operator = |name: &str, expected: &str| match arg(name) {
            Some(GraphqlValue::String(value)) if value.eq_ignore_ascii_case(expected) => {
                Ok(value.clone())
            }
            _ => Err(invalid()),
        };
        let Some(GraphqlValue::Number(maximum_items)) = arg("maxItems") else {
            return Err(invalid());
        };
        let maximum_items = maximum_items
            .as_u64()
            .and_then(|maximum| u32::try_from(maximum).ok())
            .filter(|&maximum| maximum > 0)
            .ok_or_else(invalid)?;
        let Some(GraphqlValue::List(fields)) = arg("fields") else {
            return Err(invalid());
        };
        if fields.is_empty() || directive.arguments.len() != 4 {
            return Err(invalid());
        }
        let mut operands = BTreeMap::new();
        for field in fields {
            let GraphqlValue::String(field) = field else {
                return Err(invalid());
            };
            let (name, scalar) = field.split_once(':').ok_or_else(invalid)?;
            super::validate_graphql_name(name).map_err(|_| invalid())?;
            let scalar = Operand::parse(scalar).ok_or_else(invalid)?;
            if operands.insert(name.to_owned(), scalar).is_some() {
                return Err(invalid());
            }
        }
        Ok(Self {
            eq: operator("eq", "eq")?,
            inclusion: operator("inclusion", "in")?,
            fields: operands,
            maximum_items,
        })
    }

    pub(super) fn schema(
        &self,
        limits: AiGraphqlQueryCapabilityLimits,
        target_maximum_items: Option<u32>,
        exportable: impl Fn(&str) -> bool,
    ) -> Option<Value> {
        let maximum_items = target_maximum_items
            .filter(|&maximum| maximum > 0)
            .map(|maximum| {
                maximum
                    .min(self.maximum_items)
                    .min(limits.maximum_list_items)
                    .min(super::AI_FIXED_BROKER_MAXIMUM_ARGUMENT_LEAVES as u32)
            });
        let properties = self
            .fields
            .iter()
            .filter(|(name, _)| exportable(name))
            .map(|(name, scalar)| {
                let operand = scalar.schema(limits);
                let mut predicates = Map::from_iter([(self.eq.clone(), operand.clone())]);
                if let Some(maximum_items) = maximum_items {
                    predicates.insert(
                        self.inclusion.clone(),
                        json!({
                            "type": "array",
                            "items": operand,
                            "maxItems": maximum_items,
                            "description": format!("At most {maximum_items} operands."),
                        }),
                    );
                }
                let predicate = predicate_object(predicates);
                super::note_input_type_name("ChangedWherePredicate", &predicate);
                (name.clone(), predicate)
            })
            .collect::<Map<_, _>>();
        (!properties.is_empty()).then(|| predicate_object(properties))
    }

    // JSON Schema treats 1.0 as an integer and measures string lengths in
    // characters. The resolver parses integer tokens exactly and the broker
    // bounds UTF-8 bytes. Run this after the projected shape has been checked.
    pub(super) fn validate_operands(
        &self,
        value: &Value,
        limits: AiGraphqlQueryCapabilityLimits,
    ) -> Result<(), AiError> {
        let invalid = || input_error("Changed Where operand does not match its scalar type");
        let predicates = value.as_object().ok_or_else(invalid)?;
        for (field, operators) in predicates {
            let scalar = self.fields.get(field).ok_or_else(invalid)?;
            let operand = operators.get(&self.eq).into_iter();
            let inclusion = operators
                .get(&self.inclusion)
                .and_then(Value::as_array)
                .into_iter()
                .flatten();
            if !operand.chain(inclusion).all(|value| {
                value
                    .as_str()
                    .is_none_or(|text| text.len() <= limits.maximum_string_bytes as usize)
                    && scalar.accepts_exact(value)
            }) {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

fn predicate_object(properties: Map<String, Value>) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "additionalProperties": false,
        "minProperties": 1,
    })
}

#[derive(Clone, Copy, Debug)]
enum Operand {
    String,
    Boolean,
    Uuid,
    Integer { minimum: i64, maximum: u64 },
    Signed64,
    Decimal { precision: u8, scale: u8 },
    Money,
}

impl Operand {
    fn parse(value: &str) -> Option<Self> {
        let scalar = match value {
            "String" => Self::String,
            "Boolean" => Self::Boolean,
            "UUID" => Self::Uuid,
            "i8" => integer(i8::MIN.into(), i8::MAX as u64),
            "i16" => integer(i16::MIN.into(), i16::MAX as u64),
            "i32" => integer(i32::MIN.into(), i32::MAX as u64),
            "i64" => integer(i64::MIN, i64::MAX as u64),
            "u8" => integer(0, u8::MAX.into()),
            "u16" => integer(0, u16::MAX.into()),
            "u32" => integer(0, u32::MAX.into()),
            "u64" => integer(0, u64::MAX),
            "Signed64" => Self::Signed64,
            "Money" => Self::Money,
            _ => {
                let (precision, scale) = value.strip_prefix("Decimal:")?.split_once(':')?;
                let precision = precision.parse::<u8>().ok()?;
                let scale = scale.parse::<u8>().ok()?;
                if !(1..=18).contains(&precision) || scale > precision {
                    return None;
                }
                Self::Decimal { precision, scale }
            }
        };
        Some(scalar)
    }

    fn schema(self, limits: AiGraphqlQueryCapabilityLimits) -> Value {
        match self {
            Self::String => super::scalar_input_schema("String", limits),
            Self::Boolean => super::scalar_input_schema("Boolean", limits),
            Self::Uuid => {
                let hyphenated = "[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}";
                json!({
                    "type": "string",
                    "pattern": format!("^(?:[0-9a-fA-F]{{32}}|{hyphenated}|urn:uuid:{hyphenated}|\\{{{hyphenated}\\}})$"),
                    "maxLength": limits.maximum_string_bytes.min(45),
                })
            }
            Self::Integer { minimum, maximum } => {
                json!({"type": "integer", "minimum": minimum, "maximum": maximum})
            }
            Self::Signed64 => {
                let positive = fixed_digits_at_most(&i64::MAX.to_string(), b'1');
                let negative = fixed_digits_at_most(&i64::MIN.unsigned_abs().to_string(), b'1');
                json!({"anyOf": [
                    integer(i64::MIN, i64::MAX as u64).schema(limits),
                    {
                        "type": "string",
                        "pattern": format!("^(?:0|-?[1-9][0-9]{{0,17}}|{positive}|-{negative})$"),
                        "maxLength": limits.maximum_string_bytes.min(20),
                    }
                ]})
            }
            Self::Decimal { precision, scale } => decimal_schema(precision - scale, scale, limits),
            Self::Money => money_schema(limits),
        }
    }

    fn accepts_exact(self, value: &Value) -> bool {
        match self {
            Self::String | Self::Boolean => true,
            Self::Uuid => value
                .as_str()
                .is_some_and(|text| text.bytes().all(|byte| byte.is_ascii_graphic())),
            Self::Integer { minimum, maximum } => exact_integer(value)
                .is_some_and(|value| (i128::from(minimum)..=i128::from(maximum)).contains(&value)),
            Self::Signed64 => match value {
                Value::String(text) => text
                    .parse::<i64>()
                    .is_ok_and(|parsed| parsed.to_string() == *text),
                _ => value.as_i64().is_some(),
            },
            Self::Decimal { precision, scale } => exact_decimal(value, scale)
                .is_some_and(|scaled| scaled.unsigned_abs() < 10_u128.pow(u32::from(precision))),
            Self::Money => exact_decimal(value, MONEY_SCALE)
                .is_some_and(|scaled| i64::try_from(scaled).is_ok()),
        }
    }
}

// For a fixed width, enumerate where the first differing digit is smaller
// than the bound. Integer parts forbid leading zeros; fractions allow them.
fn fixed_digits_at_most(maximum: &str, first_minimum: u8) -> String {
    let mut alternatives = Vec::new();
    for (position, digit) in maximum.bytes().enumerate() {
        let minimum = if position == 0 { first_minimum } else { b'0' };
        if digit > minimum {
            alternatives.push(format!(
                "{}[{}-{}][0-9]{{{}}}",
                &maximum[..position],
                char::from(minimum),
                char::from(digit - 1),
                maximum.len() - position - 1,
            ));
        }
    }
    alternatives.push(maximum.to_owned());
    format!("(?:{})", alternatives.join("|"))
}

fn integer(minimum: i64, maximum: u64) -> Operand {
    Operand::Integer { minimum, maximum }
}

fn exact_integer(value: &Value) -> Option<i128> {
    value
        .as_i64()
        .map(i128::from)
        .or_else(|| value.as_u64().map(i128::from))
}

fn decimal_schema(integer_digits: u8, scale: u8, limits: AiGraphqlQueryCapabilityLimits) -> Value {
    let maximum = 10_i64.pow(u32::from(integer_digits)) - 1;
    let integer_part = if integer_digits == 0 {
        "0".to_owned()
    } else {
        format!("(?:0|[1-9][0-9]{{0,{}}})", integer_digits - 1)
    };
    let fraction = decimal_fraction_pattern(scale);
    decimal_wire_schema(maximum, format!("^-?{integer_part}{fraction}$"), limits)
}

fn decimal_fraction_pattern(scale: u8) -> String {
    if scale == 0 {
        r"(?:\.0+)?".to_owned()
    } else {
        format!(r"(?:\.[0-9]{{1,{scale}}}0*)?")
    }
}

fn decimal_wire_schema(
    maximum: i64,
    pattern: String,
    limits: AiGraphqlQueryCapabilityLimits,
) -> Value {
    json!({"anyOf": [
        super::bounded_integer_schema(-maximum, maximum),
        {
            "type": "string",
            "maxLength": limits.maximum_string_bytes.min(64),
            "pattern": pattern,
        }
    ]})
}

const MONEY_SCALE: u8 = 4;
const MONEY_FACTOR: u64 = 10_u64.pow(MONEY_SCALE as u32);

fn money_schema(limits: AiGraphqlQueryCapabilityLimits) -> Value {
    let maximum = i64::MAX.unsigned_abs() / MONEY_FACTOR;
    // Both signed endpoints share a whole part but differ by one unit at
    // scale 4. All smaller whole parts accept the full fractional grammar.
    let smaller = fixed_digits_at_most(&(maximum - 1).to_string(), b'1');
    let any_fraction = decimal_fraction_pattern(MONEY_SCALE);
    let edge = |scaled: i64| {
        let fraction = format!("{:04}", scaled.unsigned_abs() % MONEY_FACTOR);
        let mut widths = (1..fraction.len())
            .map(|width| fixed_digits_at_most(&fraction[..width], b'0'))
            .collect::<Vec<_>>();
        widths.push(format!("{}0*", fixed_digits_at_most(&fraction, b'0')));
        format!(r"{maximum}(?:\.(?:{}))?", widths.join("|"))
    };
    let positive = edge(i64::MAX);
    let negative = edge(i64::MIN);
    decimal_wire_schema(
        maximum as i64,
        format!("^(?:-?(?:0|[1-9][0-9]{{0,13}}|{smaller}){any_fraction}|{positive}|-{negative})$"),
        limits,
    )
}

fn exact_decimal(value: &Value, scale: u8) -> Option<i128> {
    let factor = 10_i128.pow(u32::from(scale));
    let Some(text) = value.as_str() else {
        return Some(exact_integer(value)? * factor);
    };
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let significant = fraction.trim_end_matches('0');
    if significant.len() > usize::from(scale) {
        return None;
    }
    let fraction = if significant.is_empty() {
        0
    } else {
        significant.parse::<i128>().ok()? * 10_i128.pow(u32::from(scale) - significant.len() as u32)
    };
    let scaled = whole
        .parse::<i128>()
        .ok()?
        .checked_mul(factor)?
        .checked_add(fraction)?;
    Some(if text.starts_with('-') {
        -scaled
    } else {
        scaled
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_exact_scalar_wires_and_bounds() {
        let cases = [
            ("Boolean", json!(true), json!("true")),
            ("i8", json!(-128), json!(-129)),
            ("i32", json!(1), json!(1.0)),
            ("u64", json!(u64::MAX), json!(-1)),
            (
                "Signed64",
                json!(i64::MIN.to_string()),
                json!("9223372036854775808"),
            ),
            ("Signed64", json!(i64::MAX), json!("-0")),
            ("Decimal:4:2", json!("12.3400"), json!("12.341")),
            ("Decimal:4:2", json!(99), json!(100)),
            (
                "Decimal:18:2",
                json!(format!("9999999999999999.99{}", "0".repeat(45))),
                json!("10000000000000000.00"),
            ),
            ("Decimal:2:0", json!("4.0"), json!("4.")),
            ("Decimal:2:2", json!("0.34"), json!("1.00")),
            (
                "Money",
                json!("-922337203685477.5808"),
                json!("922337203685477.5808"),
            ),
            (
                "UUID",
                json!("123e4567-e89b-12d3-a456-426614174000"),
                json!("invalid"),
            ),
        ];
        for (name, valid, invalid) in cases {
            let operand = Operand::parse(name).unwrap();
            let validator = jsonschema::validator_for(
                &operand.schema(AiGraphqlQueryCapabilityLimits::default()),
            )
            .unwrap();
            assert!(
                validator.is_valid(&valid) && operand.accepts_exact(&valid),
                "{name}: {valid}"
            );
            assert!(
                !validator.is_valid(&invalid) || !operand.accepts_exact(&invalid),
                "{name}: {invalid}"
            );
        }
    }
}

#[cfg(test)]
#[test]
fn signed64_schema_rejects_quoted_overflow() {
    let validator = jsonschema::validator_for(
        &Operand::Signed64.schema(AiGraphqlQueryCapabilityLimits::default()),
    )
    .unwrap();
    for (text, expected) in [
        ("9223372036854775807", true),
        ("9223372036854775808", false),
        ("-9223372036854775808", true),
        ("-9223372036854775809", false),
        ("-0", false),
    ] {
        let value = json!(text);
        assert_eq!(Operand::Signed64.accepts_exact(&value), expected, "{text}");
        assert_eq!(validator.is_valid(&value), expected, "{text}");
    }
}

#[cfg(test)]
#[test]
fn money_schema_and_compiler_share_signed_scaled_bounds() {
    let validator = jsonschema::validator_for(
        &Operand::Money.schema(AiGraphqlQueryCapabilityLimits::default()),
    )
    .unwrap();
    for (value, expected) in [
        (json!("922337203685477.5807"), true),
        (json!("-922337203685477.5808"), true),
        (json!("922337203685477.580700"), true),
        (json!("922337203685477.5808"), false),
        (json!("-922337203685477.5809"), false),
        (json!("999999999999999.0000"), false),
        (json!(922337203685477_i64), true),
        (json!(922337203685478_i64), false),
        (json!(-922337203685478_i64), false),
    ] {
        assert_eq!(Operand::Money.accepts_exact(&value), expected, "{value}");
        assert_eq!(validator.is_valid(&value), expected, "{value}");
    }
}
