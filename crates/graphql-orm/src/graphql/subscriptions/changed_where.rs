//! Admission and matching for opt-in generated Changed predicates.

use super::check_field;
use crate::{
    db::Database,
    graphql::{
        errors::{OrmErrorCode, OrmPublicError, graphql_error_from_callback},
        orm::{
            DecimalDef, Entity, OrmBackend, parse_runtime_decimal, runtime_decimal_from_integer,
        },
    },
};
use async_graphql::{Context, InputType, InputValueResult, Result, Value};

// `TypeDirective` turns the function below into a unit struct and an `apply` function that
// no doc comment can reach, and an `allow` beside the attribute does not cover them. The
// private module carries the allow instead; the re-export keeps the public path.
#[allow(
    missing_docs,
    reason = "async_graphql::TypeDirective generates the directive struct and its apply function without doc comments; the function's own doc comment is the directive's SDL description"
)]
mod changed_where_directive_definition {
    /// Describes the opted-in operand grammar on a generated Changed root's SDL.
    #[doc(hidden)]
    #[async_graphql::TypeDirective(name = "changedWhere", location = "FieldDefinition")]
    pub fn changed_where_directive(
        fields: Vec<String>,
        eq: String,
        inclusion: String,
        max_items: u32,
    ) {
    }
}
pub use changed_where_directive_definition::changed_where_directive;

/// An object of declared Changed field predicates, validated at admission.
#[doc(hidden)]
pub struct ChangedWhereInput(Value);

// Admit arbitrary GraphQL values at coercion so that invalid fields, operators
// and operands all receive the same ORM INVALID_INPUT code.
#[async_graphql::Scalar]
impl async_graphql::ScalarType for ChangedWhereInput {
    fn parse(value: Value) -> InputValueResult<Self> {
        Ok(Self(value))
    }

    fn to_value(&self) -> Value {
        self.0.clone()
    }
}

type Matches<Row> = Box<dyn Fn(&Row) -> bool + Send + Sync>;
pub(super) type WhereBinding = Vec<(&'static str, Option<String>, Option<Vec<String>>)>;

/// A generated field identity and its typed predicate compiler.
#[doc(hidden)]
pub struct ChangedWhereField<Row> {
    pub name: &'static str,
    pub compile: fn(ChangedWhereOperands) -> Result<Matches<Row>>,
}

/// Operands after structural validation and before scalar coercion.
#[doc(hidden)]
pub struct ChangedWhereOperands {
    eq: Option<Value>,
    inclusion: Option<Vec<Value>>,
}

impl ChangedWhereOperands {
    /// Coerce operands once and compare them with the authorized row's value.
    pub fn compile<Row: 'static, T>(self, read: fn(&Row) -> Option<&T>) -> Result<Matches<Row>>
    where
        T: InputType + PartialEq + Send + Sync + 'static,
    {
        self.compile_with(read, |value| T::parse(Some(value)).map_err(|_| invalid()))
    }

    /// Compile operands using the same exact wire scalar as Int64Filter.
    pub fn compile_signed64<Row: 'static>(
        self,
        read: fn(&Row) -> Option<&i64>,
    ) -> Result<Matches<Row>> {
        self.compile_with(read, |value| {
            crate::graphql::filters::Signed64::parse(Some(value))
                .map(|value| value.0)
                .map_err(|_| invalid())
        })
    }

    /// Compile exact integer or fixed-point string operands for a decimal column.
    pub fn compile_decimal<Row: 'static>(
        self,
        read: fn(&Row) -> Option<&rust_decimal::Decimal>,
        definition: DecimalDef,
    ) -> Result<Matches<Row>> {
        self.compile_with(read, |value| {
            let exact = match value {
                Value::String(mut text) => {
                    if text.len() > crate::graphql::orm::MAX_RUNTIME_DECIMAL_TEXT_BYTES {
                        return Err(invalid());
                    }
                    // Extra trailing zeros do not change the operand. Strip
                    // them before parsing the fixed-width decimal mantissa.
                    if let Some((whole, fraction)) = text.split_once('.')
                        && !fraction.is_empty()
                    {
                        let significant = fraction.trim_end_matches('0').len().max(1);
                        text.truncate(whole.len() + 1 + significant);
                    }
                    parse_runtime_decimal(definition, &text)
                }
                Value::Number(number) => {
                    // Float tokens may already have rounded during GraphQL/JSON
                    // parsing, even when the resulting number looks integral.
                    let integer = number
                        .as_i64()
                        .map(i128::from)
                        .or_else(|| number.as_u64().map(i128::from))
                        .ok_or_else(invalid)?;
                    runtime_decimal_from_integer(definition, integer)
                }
                _ => return Err(invalid()),
            };
            exact.map(|value| value.value()).map_err(|_| invalid())
        })
    }

    fn compile_with<Row: 'static, T: PartialEq + Send + Sync + 'static>(
        self,
        read: fn(&Row) -> Option<&T>,
        parse: impl Fn(Value) -> Result<T>,
    ) -> Result<Matches<Row>> {
        let eq = self.eq.map(&parse).transpose()?;
        let inclusion = self
            .inclusion
            .map(|values| values.into_iter().map(parse).collect::<Result<Vec<_>>>())
            .transpose()?;
        Ok(Box::new(move |row| {
            read(row).is_some_and(|value| {
                eq.as_ref().is_none_or(|eq| eq == value)
                    && inclusion.as_ref().is_none_or(|list| list.contains(value))
            })
        }))
    }
}

fn invalid() -> async_graphql::Error {
    OrmPublicError::new(OrmErrorCode::InvalidInput).into_graphql_error()
}

pub(super) struct ChangedWhere<Row> {
    predicates: Vec<(&'static str, Matches<Row>)>,
}

impl<Row: Entity + Send + Sync + 'static> ChangedWhere<Row> {
    pub(super) fn admit(
        input: ChangedWhereInput,
        fields: &[ChangedWhereField<Row>],
        eq_name: &str,
        in_name: &str,
        max_operands: usize,
    ) -> Result<(Self, WhereBinding)> {
        let Value::Object(object) = input.0 else {
            return Err(invalid());
        };
        if object.is_empty() {
            return Err(invalid());
        }
        let mut predicates = Vec::new();
        let mut binding = Vec::new();
        for (name, predicate) in object {
            let field = fields
                .iter()
                .find(|field| field.name == name.as_str())
                .ok_or_else(invalid)?;
            let Value::Object(mut operators) = predicate else {
                return Err(invalid());
            };
            let eq = operators.swap_remove(eq_name);
            let inclusion = match operators.swap_remove(in_name) {
                Some(Value::List(values)) if values.len() <= max_operands => Some(values),
                None => None,
                _ => return Err(invalid()),
            };
            if !operators.is_empty()
                || (eq.is_none() && inclusion.is_none())
                || eq.as_ref().is_some_and(|value| !is_operand(value))
                || inclusion
                    .as_ref()
                    .is_some_and(|values| values.iter().any(|value| !is_operand(value)))
            {
                return Err(invalid());
            }
            binding.push((
                field.name,
                eq.as_ref().map(ToString::to_string),
                inclusion.as_ref().map(|values| {
                    let mut values: Vec<_> = values.iter().map(ToString::to_string).collect();
                    values.sort_unstable();
                    values.dedup();
                    values
                }),
            ));
            predicates.push((
                field.name,
                (field.compile)(ChangedWhereOperands { eq, inclusion })?,
            ));
        }
        // Field/operator order and inclusion order/duplicates do not affect
        // matching. Preserve literal types in the cursor binding.
        binding.sort_unstable_by_key(|term| term.0);
        Ok((Self { predicates }, binding))
    }

    pub(super) async fn authorize_fields<B: OrmBackend>(
        &self,
        db: &Database<B>,
        ctx: &Context<'_>,
        row: Option<&Row>,
    ) -> Result<()> {
        for &(field, _) in &self.predicates {
            check_field(db, ctx, row, field)
                .await
                .map_err(graphql_error_from_callback)?;
        }
        Ok(())
    }

    pub(super) fn matches(&self, row: &Row) -> bool {
        self.predicates.iter().all(|(_, matches)| matches(row))
    }
}

fn is_operand(value: &Value) -> bool {
    matches!(
        value,
        Value::Boolean(_) | Value::Number(_) | Value::String(_)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    #[test]
    fn decimal_predicates_accept_lossless_padding_within_the_wire_limit() {
        for (definition, endpoint, overflow) in [
            (
                DecimalDef::new(18, 2).unwrap(),
                "9999999999999999.99",
                "10000000000000000.00",
            ),
            (
                DecimalDef::mssql_money(),
                "922337203685477.5807",
                "922337203685477.5808",
            ),
            (
                DecimalDef::mssql_money(),
                "-922337203685477.5808",
                "-922337203685477.5809",
            ),
        ] {
            let compile = |text: String| {
                ChangedWhereOperands {
                    eq: Some(Value::String(text)),
                    inclusion: None,
                }
                .compile_decimal(Option::<Decimal>::as_ref, definition)
            };
            let row = Some(endpoint.parse::<Decimal>().unwrap());
            let padded = format!("{endpoint}{}", "0".repeat(64 - endpoint.len()));
            assert!(compile(endpoint.to_owned()).unwrap()(&row));
            assert!(compile(padded.clone()).unwrap()(&row), "{endpoint}");
            assert!(compile(format!("{padded}0")).is_err());
            assert!(compile(overflow.to_owned()).is_err());
        }
    }
}
