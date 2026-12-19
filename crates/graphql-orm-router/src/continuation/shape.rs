//! Compile the requested response keys once per invocation, before dispatch.
//! A matching digest and an unchanged projection alone cannot establish that
//! a subgraph returned an object, or even that it included every nullable key.

use std::collections::{BTreeMap, HashMap};

use hive_router::{
    query_planner::{
        ast::{selection_item::SelectionItem, selection_set::SelectionSet},
        state::supergraph_state::{SupergraphDefinition, SupergraphState, TypeNode},
    },
    sonic_rs::{JsonValueTrait, Value as Variable},
};
use serde_json::Value;

#[derive(Default)]
pub(super) struct PageShape(BTreeMap<String, Field>);

struct Field {
    ty: TypeNode,
    children: PageShape,
}

impl PageShape {
    pub(super) fn compile(
        schema: &SupergraphState,
        selections: &SelectionSet,
        variables: Option<&HashMap<String, Variable>>,
    ) -> Option<Self> {
        let mut shape = Self::default();
        shape.collect(schema, &schema.query_type, selections, variables, 0)?;
        (!shape.0.is_empty()).then_some(shape)
    }

    fn collect(
        &mut self,
        schema: &SupergraphState,
        parent: &str,
        selections: &SelectionSet,
        variables: Option<&HashMap<String, Variable>>,
        depth: usize,
    ) -> Option<()> {
        // Bound recursion independently of host-configurable operation limits.
        if depth >= 128 {
            return None;
        }
        let SupergraphDefinition::Object(object) = schema.definitions.get(parent)? else {
            // Abstract return types need type-dependent field collection.
            return None;
        };
        let boolean = |name: &str| variables?.get(name.trim_start_matches('$'))?.as_bool();
        let included = |skip: Option<&str>, include: Option<&str>| {
            let skip = skip.map_or(Some(false), boolean)?;
            let include = include.map_or(Some(true), boolean)?;
            Some(!skip && include)
        };
        for selection in &selections.items {
            match selection {
                SelectionItem::Field(field) => {
                    if field.omit_from_response
                        || !included(field.skip_if.as_deref(), field.include_if.as_deref())?
                    {
                        continue;
                    }
                    let ty = &object.fields.get(&field.name)?.field_type;
                    let entry = self
                        .0
                        .entry(field.selection_identifier().to_owned())
                        .or_insert_with(|| Field {
                            ty: ty.clone(),
                            children: Self::default(),
                        });
                    if &entry.ty != ty {
                        return None;
                    }
                    let name = ty.inner_type();
                    if field.selections.is_empty() {
                        // An arbitrary custom scalar has no known JSON representation.
                        if !matches!(name, "String" | "ID" | "Boolean" | "Int" | "Float") {
                            return None;
                        }
                    } else {
                        entry.children.collect(
                            schema,
                            name,
                            &field.selections,
                            variables,
                            depth + 1,
                        )?;
                    }
                }
                SelectionItem::InlineFragment(fragment) => {
                    if fragment.defer.is_some() || fragment.type_condition != parent {
                        return None;
                    }
                    if included(fragment.skip_if.as_deref(), fragment.include_if.as_deref())? {
                        self.collect(schema, parent, &fragment.selections, variables, depth + 1)?;
                    }
                }
                // Normalization expands named fragments before execution.
                SelectionItem::FragmentSpread(_) => return None,
            }
        }
        Some(())
    }

    pub(super) fn matches(&self, value: &Value) -> bool {
        value.as_object().is_some_and(|object| {
            object.len() == self.0.len()
                && self.0.iter().all(|(key, field)| {
                    object.get(key).is_some_and(|v| field.matches(&field.ty, v))
                })
        })
    }
}

impl Field {
    fn matches(&self, ty: &TypeNode, value: &Value) -> bool {
        if value.is_null() {
            return !ty.is_non_null();
        }
        match ty {
            TypeNode::NonNull(inner) => self.matches(inner, value),
            TypeNode::List(inner) => value
                .as_array()
                .is_some_and(|items| items.iter().all(|v| self.matches(inner, v))),
            TypeNode::Named(name) => match name.as_str() {
                "String" | "ID" => value.is_string(),
                "Boolean" => value.is_boolean(),
                "Int" => value.as_i64().is_some_and(|n| i32::try_from(n).is_ok()),
                "Float" => value.is_number(),
                _ => self.children.matches(value),
            },
        }
    }
}
