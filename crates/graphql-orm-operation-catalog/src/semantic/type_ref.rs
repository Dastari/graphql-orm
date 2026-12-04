//! Stack-safe trait implementations for [`GraphqlSemanticTypeRef`].
//!
//! Its public variants allow any list depth, so nothing here may recurse past
//! the catalogue limit.

use std::fmt;
use std::mem;

use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde::ser::{self, SerializeStruct, Serializer};
use serde::{Deserialize, Serialize};

use super::{GraphqlSemanticTypeKind, GraphqlSemanticTypeRef, MAXIMUM_TYPE_LIST_DEPTH};

pub(super) const NESTING_INVALID: &str = "semantic type nesting is invalid";

impl GraphqlSemanticTypeRef {
    fn exceeds_list_limit(&self) -> bool {
        let mut current = self;
        for _ in 0..=MAXIMUM_TYPE_LIST_DEPTH {
            match current {
                Self::Named { .. } => return false,
                Self::List { item, .. } => current = item,
            }
        }
        true
    }

    // Takes a list item that is itself a list, leaving a leaf in its place.
    fn detach_nested_list(&mut self) -> Option<Self> {
        match self {
            Self::List { item, .. } if matches!(**item, Self::List { .. }) => Some(mem::replace(
                &mut **item,
                Self::named(String::new(), GraphqlSemanticTypeKind::Scalar, false),
            )),
            _ => None,
        }
    }
}

// Compiler-generated drop glue would recurse once per list wrapper.
impl Drop for GraphqlSemanticTypeRef {
    fn drop(&mut self) {
        let mut next = self.detach_nested_list();
        while let Some(mut current) = next {
            next = current.detach_nested_list();
        }
    }
}

impl Clone for GraphqlSemanticTypeRef {
    fn clone(&self) -> Self {
        let mut wrappers = Vec::new();
        let mut current = self;
        let mut cloned = loop {
            match current {
                Self::Named {
                    name,
                    kind,
                    nullable,
                } => break Self::named(name.clone(), *kind, *nullable),
                Self::List {
                    nullable,
                    maximum_items,
                    item,
                } => {
                    wrappers.push((*nullable, *maximum_items));
                    current = item;
                }
            }
        };
        for (nullable, maximum_items) in wrappers.into_iter().rev() {
            cloned = Self::list(nullable, maximum_items, cloned);
        }
        cloned
    }
}

impl PartialEq for GraphqlSemanticTypeRef {
    fn eq(&self, other: &Self) -> bool {
        let (mut left, mut right) = (self, other);
        loop {
            match (left, right) {
                (
                    Self::Named {
                        name,
                        kind,
                        nullable,
                    },
                    Self::Named {
                        name: other_name,
                        kind: other_kind,
                        nullable: other_nullable,
                    },
                ) => return name == other_name && kind == other_kind && nullable == other_nullable,
                (
                    Self::List {
                        nullable,
                        maximum_items,
                        item,
                    },
                    Self::List {
                        nullable: other_nullable,
                        maximum_items: other_maximum_items,
                        item: other_item,
                    },
                ) => {
                    if nullable != other_nullable || maximum_items != other_maximum_items {
                        return false;
                    }
                    (left, right) = (item, other_item);
                }
                _ => return false,
            }
        }
    }
}

impl fmt::Debug for GraphqlSemanticTypeRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        DebugAtDepth(self, 0).fmt(formatter)
    }
}

struct DebugAtDepth<'a>(&'a GraphqlSemanticTypeRef, usize);

impl fmt::Debug for DebugAtDepth<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            GraphqlSemanticTypeRef::Named {
                name,
                kind,
                nullable,
            } => formatter
                .debug_struct("Named")
                .field("name", name)
                .field("kind", kind)
                .field("nullable", nullable)
                .finish(),
            GraphqlSemanticTypeRef::List {
                nullable,
                maximum_items,
                item,
            } => {
                let mut list = formatter.debug_struct("List");
                list.field("nullable", nullable)
                    .field("maximum_items", maximum_items);
                if self.1 < MAXIMUM_TYPE_LIST_DEPTH {
                    list.field("item", &DebugAtDepth(item, self.1 + 1)).finish()
                } else {
                    list.finish_non_exhaustive()
                }
            }
        }
    }
}

// Serde encodes nested values through nested calls, so the depth is checked
// before any item is visited.
impl Serialize for GraphqlSemanticTypeRef {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        const TYPE: &str = "GraphqlSemanticTypeRef";
        if self.exceeds_list_limit() {
            return Err(ser::Error::custom(NESTING_INVALID));
        }
        match self {
            Self::Named {
                name,
                kind,
                nullable,
            } => {
                let mut state = serializer.serialize_struct(TYPE, 4)?;
                state.serialize_field("shape", "named")?;
                state.serialize_field("name", name)?;
                state.serialize_field("kind", kind)?;
                state.serialize_field("nullable", nullable)?;
                state.end()
            }
            Self::List {
                nullable,
                maximum_items,
                item,
            } => {
                let length = 3 + usize::from(maximum_items.is_some());
                let mut state = serializer.serialize_struct(TYPE, length)?;
                state.serialize_field("shape", "list")?;
                state.serialize_field("nullable", nullable)?;
                if maximum_items.is_some() {
                    state.serialize_field("maximum_items", maximum_items)?;
                } else {
                    state.skip_field("maximum_items")?;
                }
                state.serialize_field("item", item)?;
                state.end()
            }
        }
    }
}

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
            return Err(D::Error::custom(NESTING_INVALID));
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
        Err(D::Error::custom(
            "unexpected semantic type reference element",
        ))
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
