use std::fmt;

use serde::Deserialize;
use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};

use super::{GraphqlSemanticTypeRef, MAXIMUM_TYPE_LIST_DEPTH};

impl<'de> Deserialize<'de> for GraphqlSemanticTypeRef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        TypeRefAtDepth(0).deserialize(deserializer)
    }
}

#[derive(Deserialize)]
#[serde(variant_identifier, rename_all = "snake_case")]
enum Shape {
    Named,
    List,
}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "snake_case")]
enum Field {
    Shape,
    Name,
    Kind,
    Nullable,
    MaximumItems,
    Item,
}

// The internally tagged derive buffers the whole object, including every item.
// Visit each map directly so the seed checks depth before decoding a child.
struct TypeRefAtDepth(usize);

impl<'de> DeserializeSeed<'de> for TypeRefAtDepth {
    type Value = GraphqlSemanticTypeRef;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        if self.0 > MAXIMUM_TYPE_LIST_DEPTH {
            return Err(D::Error::custom("semantic type nesting is invalid"));
        }
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for TypeRefAtDepth {
    type Value = GraphqlSemanticTypeRef;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a semantic GraphQL type reference")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        // Preserve the positional form accepted by the internally tagged derive.
        let type_ref = match read_element(&mut seq, "shape")? {
            Shape::Named => GraphqlSemanticTypeRef::named(
                read_element::<_, String>(&mut seq, "name")?,
                read_element(&mut seq, "kind")?,
                read_element(&mut seq, "nullable")?,
            ),
            Shape::List => GraphqlSemanticTypeRef::list(
                read_element(&mut seq, "nullable")?,
                read_element(&mut seq, "maximum_items")?,
                seq.next_element_seed(TypeRefAtDepth(self.0 + 1))?
                    .ok_or_else(|| A::Error::missing_field("item"))?,
            ),
        };
        let _ = seq.next_element_seed(RejectTrailingElement)?;
        Ok(type_ref)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut shape = None;
        let mut name = None;
        let mut kind = None;
        let mut nullable = None;
        let mut maximum_items = None;
        let mut item = None;

        while let Some(field) = map.next_key()? {
            match field {
                Field::Shape => read_field(&mut map, &mut shape, "shape")?,
                Field::Name => read_field(&mut map, &mut name, "name")?,
                Field::Kind => read_field(&mut map, &mut kind, "kind")?,
                Field::Nullable => read_field(&mut map, &mut nullable, "nullable")?,
                Field::MaximumItems => read_field(&mut map, &mut maximum_items, "maximum_items")?,
                Field::Item => {
                    if item.is_some() {
                        return Err(A::Error::duplicate_field("item"));
                    }
                    item = Some(map.next_value_seed(TypeRefAtDepth(self.0 + 1))?);
                }
            }
        }

        match shape.ok_or_else(|| A::Error::missing_field("shape"))? {
            Shape::Named => {
                const FIELDS: &[&str] = &["name", "kind", "nullable"];
                if maximum_items.is_some() {
                    return Err(A::Error::unknown_field("maximum_items", FIELDS));
                }
                if item.is_some() {
                    return Err(A::Error::unknown_field("item", FIELDS));
                }
                Ok(GraphqlSemanticTypeRef::Named {
                    name: name.ok_or_else(|| A::Error::missing_field("name"))?,
                    kind: kind.ok_or_else(|| A::Error::missing_field("kind"))?,
                    nullable: nullable.ok_or_else(|| A::Error::missing_field("nullable"))?,
                })
            }
            Shape::List => {
                const FIELDS: &[&str] = &["nullable", "maximum_items", "item"];
                if name.is_some() {
                    return Err(A::Error::unknown_field("name", FIELDS));
                }
                if kind.is_some() {
                    return Err(A::Error::unknown_field("kind", FIELDS));
                }
                Ok(GraphqlSemanticTypeRef::list(
                    nullable.ok_or_else(|| A::Error::missing_field("nullable"))?,
                    maximum_items.flatten(),
                    item.ok_or_else(|| A::Error::missing_field("item"))?,
                ))
            }
        }
    }
}

struct RejectTrailingElement;

impl<'de> DeserializeSeed<'de> for RejectTrailingElement {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, _: D) -> Result<Self::Value, D::Error> {
        Err(D::Error::custom("unexpected semantic type reference element"))
    }
}

fn read_element<'de, A, T>(seq: &mut A, field: &'static str) -> Result<T, A::Error>
where
    A: SeqAccess<'de>,
    T: Deserialize<'de>,
{
    seq.next_element()?
        .ok_or_else(|| A::Error::missing_field(field))
}

fn read_field<'de, A, T>(
    map: &mut A,
    value: &mut Option<T>,
    field: &'static str,
) -> Result<(), A::Error>
where
    A: MapAccess<'de>,
    T: Deserialize<'de>,
{
    if value.is_some() {
        return Err(A::Error::duplicate_field(field));
    }
    *value = Some(map.next_value()?);
    Ok(())
}

#[cfg(test)]
mod tests;
