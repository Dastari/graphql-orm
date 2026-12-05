//! Shared input-object and enum glue for generated GraphQL types (#677).
//!
//! Generated `WhereInput`, `OrderByInput`, `KeysetOrderByInput`,
//! `AggregateMetricInput`, create/update input structs, and field enums used
//! to derive `async_graphql::InputObject` / `async_graphql::Enum`. That
//! proc-macro expansion is type-checked once per entity in the host crate.
//! These helpers move the registry construction, federation-field formatting,
//! and value conversion to `graphql-orm` while keeping the observable GraphQL
//! schema, parsing, and serialization behavior byte-identical.
//!
//! Reached by generated code through this absolute path only.

use async_graphql::indexmap::IndexMap;
use async_graphql::registry::{
    Deprecation, MetaEnumValue, MetaInputValue, MetaType, MetaTypeId, Registry,
};
use async_graphql::{InputType, InputValueError, Name, Value};

/// One input field of a generated input object.
pub struct InputField {
    /// GraphQL input field name after the struct's rename rule.
    pub name: &'static str,
    /// Field description from the field's doc comment, as the derive trims it.
    pub description: Option<&'static str>,
    /// `<FieldType as InputType>::create_type_info`.
    pub type_info: fn(&mut Registry) -> String,
    /// `<FieldType as InputType>::federation_fields`.
    pub federation_fields: fn() -> Option<String>,
}

/// Static input-field table shared by `create_type_info` and `federation_fields`.
pub trait GeneratedInputFields {
    /// Fields of the generated input object in declaration order.
    const FIELDS: &'static [InputField];
}

/// Register a generated input object as `#[derive(InputObject)]` would.
pub fn create_type_info<T: InputType>(
    registry: &mut Registry,
    name: &'static str,
    description: Option<&'static str>,
    fields: &[InputField],
) -> String {
    registry.create_input_type::<T, _>(MetaTypeId::InputObject, |registry| MetaType::InputObject {
        name: name.to_owned(),
        description: description.map(ToString::to_string),
        input_fields: {
            let mut map = IndexMap::with_capacity(fields.len());
            for field in fields {
                map.insert(
                    field.name.to_owned(),
                    MetaInputValue {
                        name: field.name.to_owned(),
                        description: field.description.map(ToString::to_string),
                        ty: (field.type_info)(registry),
                        deprecation: Deprecation::NoDeprecated,
                        default_value: None,
                        visible: None,
                        inaccessible: false,
                        tags: Vec::new(),
                        is_secret: false,
                        directive_invocations: Vec::new(),
                    },
                );
            }
            map
        },
        visible: None,
        inaccessible: false,
        tags: Vec::new(),
        rust_typename: Some(std::any::type_name::<T>()),
        oneof: false,
        directive_invocations: Vec::new(),
    })
}

/// Compute `InputType::federation_fields` as `#[derive(InputObject)]` would.
pub fn federation_fields(fields: &[InputField]) -> Option<String> {
    let mut res = Vec::with_capacity(fields.len());
    for field in fields {
        if let Some(sub) = (field.federation_fields)() {
            res.push(format!("{} {}", field.name, sub));
        } else {
            res.push(field.name.to_owned());
        }
    }
    Some(format!("{{ {} }}", res.join(" ")))
}

/// Extract the object map from an input value, or return `expected_type`.
pub fn expect_object<T: InputType>(
    value: Option<Value>,
) -> Result<IndexMap<Name, Value>, InputValueError<T>> {
    if let Some(Value::Object(obj)) = value {
        Ok(obj)
    } else {
        Err(InputValueError::expected_type(value.unwrap_or_default()))
    }
}

/// Parse one named input field from an input object map, propagating errors to
/// the enclosing input type `Outer`.
pub fn parse_field<Outer: InputType, T: InputType>(
    obj: &IndexMap<Name, Value>,
    name: &str,
) -> Result<T, InputValueError<Outer>> {
    T::parse(obj.get(name).cloned()).map_err(InputValueError::propagate)
}

/// An input field value serialized through its own `InputType`.
///
/// Object-safe, so generated `to_value` calls one shared helper instead of
/// repeating `IndexMap::insert` / `Name::new` per field.
pub trait InputFieldValue {
    /// `InputType::to_value` of the field.
    fn to_input_value(&self) -> Value;
}

impl<T: InputType> InputFieldValue for T {
    fn to_input_value(&self) -> Value {
        InputType::to_value(self)
    }
}

/// Build `Value::Object` from `(name, value)` pairs in declaration order.
pub fn to_value(fields: &[(&'static str, &dyn InputFieldValue)]) -> Value {
    let mut map = IndexMap::with_capacity(fields.len());
    for (name, value) in fields {
        map.insert(Name::new(*name), value.to_input_value());
    }
    Value::Object(map)
}

/// One enum value of a generated GraphQL enum.
pub struct EnumValueMeta {
    /// GraphQL enum value name after the enum's `rename_items` rule.
    pub name: &'static str,
    /// Value description from its doc comment, as the derive trims it.
    pub description: Option<&'static str>,
}

/// Register a generated GraphQL enum as `#[derive(Enum)]` would.
pub fn create_enum_type_info<T: InputType>(
    registry: &mut Registry,
    name: &'static str,
    description: Option<&'static str>,
    values: &[EnumValueMeta],
) -> String {
    registry.create_input_type::<T, _>(MetaTypeId::Enum, |_registry| MetaType::Enum {
        name: name.to_owned(),
        description: description.map(ToString::to_string),
        enum_values: {
            let mut map = IndexMap::with_capacity(values.len());
            for value in values {
                map.insert(
                    value.name.to_owned(),
                    MetaEnumValue {
                        name: value.name.to_owned(),
                        description: value.description.map(ToString::to_string),
                        deprecation: Deprecation::NoDeprecated,
                        visible: None,
                        inaccessible: false,
                        tags: Vec::new(),
                        directive_invocations: Vec::new(),
                    },
                );
            }
            map
        },
        visible: None,
        inaccessible: false,
        tags: Vec::new(),
        rust_typename: Some(std::any::type_name::<T>()),
        directive_invocations: Vec::new(),
        requires_scopes: Vec::new(),
    })
}
