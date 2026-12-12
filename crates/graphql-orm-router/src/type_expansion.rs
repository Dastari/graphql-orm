//! What an operation becomes when Hive normalizes it against the schema.
//!
//! Normalization rewrites a fragment on an interface or union into one copy
//! for each possible object type, and does the same for a field on an
//! interface whose object types resolve it differently. Copies nest, and equal
//! selections are then merged. This module finds how large the operation gets
//! on the way and how many fields are left, without building it.

use std::collections::{BTreeSet, HashMap};

use hive_router::graphql_tools::parser::query::{
    Definition, Directive, Document, Field, OperationDefinition, Selection, SelectionSet,
    TypeCondition, Value,
};
use hive_router::query_planner::state::supergraph_state::{
    SupergraphDefinition, SupergraphInterfaceType, SupergraphObjectType, SupergraphState,
};

use crate::document_limits::{DocumentRefusal, Fragments, field_size, selection_set};

/// The parts of one supergraph that decide how far an operation expands.
pub(crate) struct TypeExpansion {
    indexes: HashMap<String, usize>,
    types: Vec<ExpandedType>,
    query: Option<usize>,
    mutation: Option<usize>,
    subscription: Option<usize>,
}

struct ExpandedType {
    /// Possible object types of an interface or union, or the type itself.
    objects: Vec<usize>,
    is_abstract: bool,
    /// Fields that are copied for each object type or return a composite type.
    fields: HashMap<String, ExpandedField>,
}

struct ExpandedField {
    output: Option<usize>,
    copied: bool,
}

impl TypeExpansion {
    pub(crate) fn new(supergraph: &SupergraphState) -> Self {
        let indexes = supergraph
            .definitions
            .iter()
            .filter(|(_, definition)| {
                matches!(
                    definition,
                    SupergraphDefinition::Object(_)
                        | SupergraphDefinition::Interface(_)
                        | SupergraphDefinition::Union(_)
                )
            })
            .enumerate()
            .map(|(index, (name, _))| (name.clone(), index))
            .collect::<HashMap<_, _>>();
        let mut implementors = HashMap::<&str, Vec<(usize, &SupergraphObjectType)>>::new();
        for definition in supergraph.definitions.values() {
            if let SupergraphDefinition::Object(object) = definition {
                let interfaces = object
                    .join_implements
                    .iter()
                    .map(|implements| implements.interface.as_str())
                    .collect::<BTreeSet<_>>();
                for interface in interfaces {
                    implementors
                        .entry(interface)
                        .or_default()
                        .push((indexes[&object.name], object));
                }
            }
        }

        let mut types = Vec::new();
        types.resize_with(indexes.len(), || None);
        for (name, &index) in &indexes {
            let definition = &supergraph.definitions[name];
            let (mut objects, is_abstract) = match definition {
                SupergraphDefinition::Interface(_) => (
                    implementors
                        .get(name.as_str())
                        .into_iter()
                        .flatten()
                        .map(|(object, _)| *object)
                        .collect::<Vec<_>>(),
                    true,
                ),
                SupergraphDefinition::Union(union_type) => (
                    union_type
                        .union_members
                        .iter()
                        .filter_map(|member| indexes.get(&member.member).copied())
                        .collect(),
                    true,
                ),
                _ => (vec![index], false),
            };
            objects.sort_unstable();
            objects.dedup();
            let fields = definition
                .fields()
                .iter()
                .filter_map(|(field, definition_of_field)| {
                    let output = indexes
                        .get(definition_of_field.field_type.inner_type())
                        .copied();
                    let copied = matches!(definition, SupergraphDefinition::Interface(interface)
                    if copied_per_object(
                        supergraph,
                        interface,
                        implementors.get(name.as_str()).map_or(&[], Vec::as_slice),
                        field,
                    ));
                    (copied || output.is_some())
                        .then(|| (field.clone(), ExpandedField { output, copied }))
                })
                .collect();
            types[index] = Some(ExpandedType {
                objects,
                is_abstract,
                fields,
            });
        }
        let types = types.into_iter().flatten().collect::<Vec<_>>();
        let root =
            |name: &Option<String>| name.as_ref().and_then(|name| indexes.get(name)).copied();
        Self {
            query: indexes.get(&supergraph.query_type).copied(),
            mutation: root(&supergraph.mutation_type),
            subscription: root(&supergraph.subscription_type),
            indexes,
            types,
        }
    }

    /// Checks the operation that `operation_name` selects against the expanded
    /// size that [`crate::document_limits::DocumentLimits::check`] allowed and
    /// against the configured field limit. That check must have accepted the
    /// document. Returns the size and the number of fields.
    ///
    /// The field limit applies to the cost of the normalized operation, which
    /// is more than the number of fields found here. A refusal here only comes
    /// earlier than the one after normalization.
    pub(crate) fn check(
        &self,
        document: &Document<'static, String>,
        operation_name: Option<&str>,
        allowed: u64,
        max_fields: usize,
    ) -> Result<(u64, usize), DocumentRefusal> {
        let selected = document
            .definitions
            .iter()
            .filter_map(|definition| match definition {
                Definition::Operation(operation) => Some(operation),
                Definition::Fragment(_) => None,
            })
            .map(|operation| match operation {
                OperationDefinition::SelectionSet(_) => (operation, None, self.query),
                OperationDefinition::Query(query) => (operation, query.name.as_deref(), self.query),
                OperationDefinition::Mutation(mutation) => {
                    (operation, mutation.name.as_deref(), self.mutation)
                }
                OperationDefinition::Subscription(subscription) => {
                    (operation, subscription.name.as_deref(), self.subscription)
                }
            })
            // Hive runs the first operation when the request names none.
            .find(|(_, name, _)| operation_name.is_none_or(|selected| *name == Some(selected)));
        let Some((operation, _, root)) = selected else {
            return Ok((0, 0));
        };
        let fragments = Fragments::new(document);
        let mut walk = Walk {
            expansion: self,
            fragments: &fragments,
            remaining: allowed,
            fields: 0,
            max_fields,
        };
        walk.check(selection_set(operation), root)?;
        Ok((allowed - walk.remaining, walk.fields))
    }

    /// The object types two types have in common.
    fn common_objects(&self, left: usize, right: usize) -> impl Iterator<Item = usize> {
        let (left, right) = (&self.types[left].objects, &self.types[right].objects);
        let (short, long) = if left.len() < right.len() {
            (left, right)
        } else {
            (right, left)
        };
        short
            .iter()
            .copied()
            .filter(|object| long.binary_search(object).is_ok())
    }
}

/// Whether Hive rewrites `field` of `interface` into one copy for each object
/// type. Mirrors `type_expand` in the pinned query planner.
fn copied_per_object(
    supergraph: &SupergraphState,
    interface: &SupergraphInterfaceType,
    implementors: &[(usize, &SupergraphObjectType)],
    field: &str,
) -> bool {
    let resolved_differently =
        implementors
            .iter()
            .any(|(_, object)| match object.fields.get(field) {
                None => true,
                Some(field) => field.join_field.iter().any(|join| {
                    join.external
                        || join.used_overridden
                        || join
                            .override_value
                            .as_ref()
                            .is_some_and(|name| supergraph.subgraph_exists_by_name(name))
                }),
            });
    if resolved_differently {
        return true;
    }
    let defined_in = interface
        .join_type
        .iter()
        .filter(|join| !join.is_interface_object)
        .count();
    let Some(field) = interface.fields.get(field) else {
        return false;
    };
    if defined_in <= 1
        || field.join_field.is_empty()
        || field.join_field.iter().all(|join| join.graph_id.is_none())
    {
        return false;
    }
    let from_interface_object = field.join_field.iter().any(|join| {
        !join.external
            && join.graph_id.as_ref().is_some_and(|graph| {
                interface
                    .join_type
                    .iter()
                    .any(|of_type| of_type.is_interface_object && of_type.graph_id == *graph)
            })
    });
    let resolved_in = field
        .join_field
        .iter()
        .filter(|join| !join.external && join.graph_id.is_some())
        .count();
    !from_interface_object && resolved_in < defined_in
}

/// A selection set below one merged field.
#[derive(Clone, Copy)]
struct Member<'d> {
    set: &'d SelectionSet<'static, String>,
    /// The type Hive flattens fragments against, if the schema has it. It
    /// follows the declared types of the fields above.
    parent: Option<usize>,
    /// The type Hive copies fields for. It follows the object type of each
    /// copy, whose fields can return a narrower type than the interface's.
    expanded: Option<usize>,
    /// Whether its fields count towards the field limit. Introspection and
    /// selections with a constant `@skip` or `@include` do not.
    counted: bool,
}

/// Fields that normalization can merge: those on one object type, or on the
/// type of the selection set itself, with one response name.
#[derive(Default)]
struct Merged<'d> {
    counted: bool,
    sets: Vec<Member<'d>>,
}

type MergedFields<'d> = HashMap<(Option<usize>, &'d str), Merged<'d>>;

struct Walk<'d> {
    expansion: &'d TypeExpansion,
    fragments: &'d Fragments<'d, 'static, String>,
    remaining: u64,
    fields: usize,
    max_fields: usize,
}

impl<'d> Walk<'d> {
    fn spend(&mut self, size: u64) -> Result<(), DocumentRefusal> {
        self.remaining = self
            .remaining
            .checked_sub(size)
            .ok_or(DocumentRefusal::ExpandedSize)?;
        Ok(())
    }

    /// Visits every copy of every selection, so the size bounds the work.
    fn check(
        &mut self,
        root: &'d SelectionSet<'static, String>,
        root_type: Option<usize>,
    ) -> Result<(), DocumentRefusal> {
        let mut pending = vec![vec![Member {
            set: root,
            parent: root_type,
            expanded: root_type,
            counted: true,
        }]];
        while let Some(members) = pending.pop() {
            let mut fields = MergedFields::new();
            // The object type is set below a fragment that narrows the type.
            let mut reading = members
                .into_iter()
                .map(|member| (member, None))
                .collect::<Vec<_>>();
            while let Some((member, object)) = reading.pop() {
                for selection in &member.set.items {
                    match selection {
                        Selection::Field(field) => {
                            self.field(&mut fields, field, member, object)?;
                        }
                        Selection::InlineFragment(fragment) => {
                            let inner = Member {
                                set: &fragment.selection_set,
                                counted: member.counted && !has_constant(&fragment.directives),
                                ..member
                            };
                            let condition = fragment.type_condition.as_ref();
                            let has_directives = !fragment.directives.is_empty();
                            self.fragment(&mut reading, condition, has_directives, inner, object)?;
                        }
                        Selection::FragmentSpread(spread) => {
                            for fragment in self.fragments.named(&spread.fragment_name) {
                                let inner = Member {
                                    set: &fragment.selection_set,
                                    counted: member.counted && !has_constant(&spread.directives),
                                    ..member
                                };
                                let condition = Some(&fragment.type_condition);
                                let has_directives = !spread.directives.is_empty();
                                self.fragment(
                                    &mut reading,
                                    condition,
                                    has_directives,
                                    inner,
                                    object,
                                )?;
                            }
                        }
                    }
                }
            }
            for merged in fields.into_values() {
                if merged.counted {
                    self.fields += 1;
                    // The cost counts the operation itself as well.
                    if self.fields >= self.max_fields {
                        return Err(DocumentRefusal::Fields);
                    }
                }
                if !merged.sets.is_empty() {
                    pending.push(merged.sets);
                }
            }
        }
        Ok(())
    }

    fn field(
        &mut self,
        fields: &mut MergedFields<'d>,
        field: &'d Field<'static, String>,
        member: Member<'d>,
        object: Option<usize>,
    ) -> Result<(), DocumentRefusal> {
        let types = &self.expansion.types;
        let response_name = field.alias.as_ref().unwrap_or(&field.name).as_str();
        let counted =
            member.counted && !field.name.starts_with("__") && !has_constant(&field.directives);
        let definition_on =
            |parent: Option<usize>| parent.and_then(|parent| types[parent].fields.get(&field.name));
        let parent = definition_on(member.parent).and_then(|definition| definition.output);
        let mut add = |object, expanded| {
            let merged = fields.entry((object, response_name)).or_default();
            merged.counted |= counted;
            if !field.selection_set.items.is_empty() {
                merged.sets.push(Member {
                    set: &field.selection_set,
                    parent,
                    expanded,
                    counted,
                });
            }
        };
        let size = field_size(field);
        let definition = definition_on(member.expanded);
        let output = definition.and_then(|definition| definition.output);
        match (member.expanded, definition) {
            (Some(interface), Some(definition)) if definition.copied => {
                for &copy in &types[interface].objects {
                    // Each copy gets a fragment of its own.
                    self.spend(size + 1)?;
                    let on_copy = definition_on(Some(copy));
                    add(Some(copy), on_copy.map_or(output, |on_copy| on_copy.output));
                }
            }
            _ => {
                self.spend(size)?;
                add(object, output);
            }
        }
        Ok(())
    }

    fn fragment(
        &mut self,
        reading: &mut Vec<(Member<'d>, Option<usize>)>,
        condition: Option<&TypeCondition<'static, String>>,
        has_directives: bool,
        member: Member<'d>,
        object: Option<usize>,
    ) -> Result<(), DocumentRefusal> {
        let target = match condition {
            Some(TypeCondition::On(name)) => self.expansion.indexes.get(name).copied(),
            None => member.parent,
        };
        let on = |parent| Member {
            parent,
            expanded: parent,
            ..member
        };
        let (Some(target), Some(parent)) = (target, member.parent) else {
            self.spend(1)?;
            reading.push((on(target), object));
            return Ok(());
        };
        let types = &self.expansion.types;
        // Fields on the type the set already has are not narrowed.
        let narrowed = |copy| {
            if member.expanded == Some(copy) {
                object
            } else {
                Some(copy)
            }
        };
        if target == parent && !has_directives {
            self.spend(1)?;
            reading.push((member, object));
        } else if target == parent && condition.is_some() {
            self.spend(1)?;
            reading.push((on(Some(target)), object));
        } else if types[target].is_abstract {
            for copy in self.expansion.common_objects(target, parent) {
                self.spend(1)?;
                reading.push((on(Some(copy)), narrowed(copy)));
            }
        } else if target == parent || types[parent].is_abstract {
            self.spend(1)?;
            reading.push((on(Some(target)), narrowed(target)));
        }
        // What is left is a fragment on another object type, which never
        // applies.
        Ok(())
    }
}

/// Whether normalization can drop the selection that has `directives`.
fn has_constant(directives: &[Directive<'static, String>]) -> bool {
    directives.iter().any(|directive| {
        matches!(directive.name.as_str(), "skip" | "include")
            && directive
                .arguments
                .iter()
                .any(|(_, value)| !matches!(value, Value::Variable(_)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        document_limits::DocumentLimits,
        federation::{ActiveGraph, CandidateSubgraph, build_active_graph},
    };
    use hive_router::{
        graphql_tools::parser::parse_query, query_planner::ast::normalization::normalize_operation,
    };
    use std::sync::Arc;

    const LIBRARY: &str = r#"
        extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key"])
        type Query { item: Item, items: [Item!]!, found: Found, named: Named }
        interface Item { id: ID!, title: String, related: Item }
        interface Named { name: String, related: Item }
        union Found = Book | Film | Person
        type Book implements Item & Named @key(fields: "id") { id: ID!, title: String, name: String, related: Item, pages: Int }
        type Film implements Item & Named @key(fields: "id") { id: ID!, title: String, name: String, related: Film }
        type Song implements Item @key(fields: "id") { id: ID!, title: String, related: Item }
        type Person implements Named { name: String, related: Item }
    "#;
    /// Defines `Item` without all of its fields, so those are copied.
    const RATINGS: &str = r#"
        extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key"])
        interface Item { id: ID!, rating: Int }
        type Book implements Item @key(fields: "id") { id: ID!, rating: Int }
        type Film implements Item @key(fields: "id") { id: ID!, rating: Int }
        type Song implements Item @key(fields: "id") { id: ID!, rating: Int }
    "#;

    fn graph(sdls: &[&str]) -> Arc<ActiveGraph> {
        let inputs = sdls
            .iter()
            .enumerate()
            .map(|(index, sdl)| {
                CandidateSubgraph::new(
                    &format!("subgraph{index}"),
                    &format!("http://127.0.0.1:{}/graphql", 4200 + index),
                    sdl,
                )
            })
            .collect::<Vec<_>>();
        build_active_graph(&inputs, 1).unwrap()
    }

    fn document(query: &str) -> Document<'static, String> {
        parse_query::<String>(query).unwrap().into_static()
    }

    fn check(
        graph: &ActiveGraph,
        query: &str,
        name: Option<&str>,
        max_fields: usize,
    ) -> Result<(u64, usize), DocumentRefusal> {
        let document = document(query);
        let allowed = DocumentLimits::default().check(&document).unwrap();
        graph
            .type_expansion
            .check(&document, name, allowed, max_fields)
    }

    fn normalized_cost(graph: &ActiveGraph, query: &str) -> u64 {
        normalize_operation(&graph.hive.planner.supergraph, &document(query), None)
            .unwrap()
            .operation
            .selection_set
            .cost()
    }

    #[test]
    fn size_and_fields_match_what_the_planner_normalizes() {
        for sdls in [&[LIBRARY][..], &[LIBRARY, RATINGS]] {
            let graph = graph(sdls);
            for query in [
                "{ item { id } }",
                "{ item { title } }",
                "{ items { title related { title related { title id } } } }",
                "{ named { name related { title } } }",
                "{ item { ... on Named { name } } }",
                "{ item { ... on Named { related { ... on Named { name related { title } } } } } }",
                "{ item { ... on Book { related { title } pages } ... on Song { title } } }",
                "{ found { __typename ... on Named { name } ... on Item { title } } }",
                "{ found { ... on Item { related { ... on Book { related { title } } } } } }",
                "{ item { related { id title ... on Film { id title related { id } } } } }",
                "query($a: Boolean!) { item { ... @include(if: $a) { title } } }",
                "{ ...A } fragment A on Query { item { ...B } items { ...B } } \
                 fragment B on Item { related { ...C } } fragment C on Named { name }",
            ] {
                let (size, fields) = check(&graph, query, None, usize::MAX).unwrap();
                let normalized = normalized_cost(&graph, query);
                // The planner also counts the operation itself, and a
                // `__typename` for a field that nothing is left of.
                assert!(
                    size + fields as u64 + 1 >= normalized,
                    "{size} < {normalized}: {query}"
                );
                assert!(size <= 2 * normalized, "{size} > 2 * {normalized}: {query}");
                assert!(
                    (fields as u64) < normalized,
                    "{fields} >= {normalized}: {query}"
                );
            }
        }
    }

    #[test]
    fn size_covers_objects_that_narrow_the_type_of_an_interface_field() {
        let objects = ["Novel", "Poem", "Essay"].map(|name| {
            format!(
                "type {name} implements Text & Named @key(fields: \"id\") {{ \
                 id: ID!, sequel: {name}, source: Text }}"
            )
        });
        let texts = format!(
            "extend schema @link(url: \"https://specs.apollo.dev/federation/v2.7\", \
             import: [\"@key\"]) \
             type Query {{ text: Text }} \
             interface Text {{ id: ID!, sequel: Text, source: Text }} \
             interface Named {{ id: ID!, sequel: Named, source: Text }} {}",
            objects.join(" ")
        );
        let ratings = RATINGS
            .replace("Item", "Text")
            .replace("Book", "Novel")
            .replace("Film", "Poem")
            .replace("Song", "Essay");
        let graph = graph(&[&texts, &ratings]);
        let query = (0..2).fold("{ id }".to_owned(), |inner, _| {
            format!("{{ sequel {{ ... on Named {{ source {inner} }} }} }}")
        });
        let query = format!("{{ text {query} }}");
        let (size, fields) = check(&graph, &query, None, usize::MAX).unwrap();
        let normalized = normalized_cost(&graph, &query);
        assert!(size + 1 >= normalized, "{size} < {normalized}");
        assert!((fields as u64) < normalized, "{fields} >= {normalized}");
    }

    #[test]
    fn merged_and_dropped_selections_do_not_count_as_fields() {
        let graph = graph(&[LIBRARY, RATINGS]);
        for (query, expected) in [
            ("{ item { id id } item { id } }", 2),
            ("{ ...A ...A } fragment A on Query { item { id } }", 2),
            // Copies on one object type merge.
            ("{ item { ... on Book { name } ... on Named { name } } }", 3),
            (
                "{ item { id @skip(if: true) ... @include(if: false) { id } } }",
                1,
            ),
            (
                "{ __typename item { __typename } __schema { types { name } } }",
                1,
            ),
        ] {
            let (_, fields) = check(&graph, query, None, usize::MAX).unwrap();
            assert_eq!(fields, expected, "{query}");
            assert!((fields as u64) < normalized_cost(&graph, query), "{query}");
        }
    }

    #[test]
    fn refuses_operations_that_expand_beyond_the_limit() {
        let graph = graph(&[LIBRARY, RATINGS]);
        let nested = |repeats: usize| {
            let items = format!("{{ {} }}", "... on Book { id } ".repeat(repeats));
            let nested = (0..5).fold(items, |inner, _| format!("{{ related {inner} }}"));
            format!("{{ item {nested} }}")
        };
        let size = |query: &str, name| check(&graph, query, name, usize::MAX).map(drop);
        assert_eq!(size(&nested(10), None), Ok(()));
        assert_eq!(size(&nested(300), None), Err(DocumentRefusal::ExpandedSize));
        // Only the operation that runs is expanded.
        let two = format!(
            "query Small {{ item {{ id }} }} query Large {}",
            nested(300)
        );
        assert_eq!(size(&two, Some("Small")), Ok(()));
        assert_eq!(size(&two, None), Ok(()));
        assert_eq!(
            size(&two, Some("Large")),
            Err(DocumentRefusal::ExpandedSize)
        );
    }

    #[test]
    fn field_limit_refuses_only_what_the_normalized_cost_exceeds() {
        let graph = graph(&[LIBRARY]);
        for count in [498, 499, 500] {
            let fields = (0..count)
                .map(|index| format!("a{index}: __typename b{index}: item {{ __typename }}"))
                .collect::<Vec<_>>();
            let query = format!("{{ {} }}", fields.join(" "));
            assert_eq!(
                check(&graph, &query, None, 500).is_ok(),
                count < 500,
                "{count}"
            );
            assert!(normalized_cost(&graph, &query) > count);
        }
    }

    #[test]
    fn unknown_selections_are_left_to_validation() {
        let graph = graph(&[LIBRARY]);
        for query in [
            "{ missing { related { title } } }",
            "{ item { ... on Missing { related { title } } } }",
            "{ item { ... on Query { item { id } } } }",
            "mutation { change { id } }",
        ] {
            assert!(check(&graph, query, None, 500).is_ok(), "{query}");
        }
    }
}
