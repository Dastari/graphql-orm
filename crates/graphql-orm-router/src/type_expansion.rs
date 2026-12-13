//! What an operation becomes when Hive normalizes it against the schema.
//!
//! Normalization rewrites a fragment on an interface or union into one copy
//! for each possible object type, and does the same for a field on an
//! interface whose object types resolve it differently. Copies nest, and equal
//! selections are then merged. This module finds how large the operation gets
//! on the way and how many fields are left, without building it.

use std::collections::{BTreeSet, HashMap};

use hive_router::graphql_tools::parser::query::{
    Field, OperationDefinition, Selection, SelectionSet, TypeCondition,
};
use hive_router::query_planner::state::supergraph_state::{
    SupergraphDefinition, SupergraphInterfaceType, SupergraphObjectType, SupergraphState,
};

use crate::document_limits::{DocumentRefusal, Fragments, field_size, is_dropped, selection_set};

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

    /// Checks the operation that will run against the expanded size that is
    /// `allowed` and against the configured field limit. The other limits on
    /// the document must hold already. Returns the size and the number of
    /// fields.
    ///
    /// The field limit applies to the cost of the normalized operation, which
    /// is more than the number of fields found here. A refusal here only comes
    /// earlier than the one after normalization.
    pub(crate) fn check(
        &self,
        operation: &OperationDefinition<'static, String>,
        fragments: &Fragments<'_>,
        allowed: u64,
        max_fields: usize,
    ) -> Result<(u64, usize), DocumentRefusal> {
        let root = match operation {
            OperationDefinition::SelectionSet(_) | OperationDefinition::Query(_) => self.query,
            OperationDefinition::Mutation(_) => self.mutation,
            OperationDefinition::Subscription(_) => self.subscription,
        };
        let mut walk = Walk {
            expansion: self,
            fragments,
            remaining: allowed,
            parents: Vec::new(),
            copies: Vec::new(),
            sets: 0,
            fields: 0,
            max_fields,
        };
        walk.check(selection_set(operation), root)?;
        if walk.merging() > allowed.saturating_mul(MERGING_PER_UNIT) {
            return Err(DocumentRefusal::ExpandedSize);
        }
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

/// Merging visits that each unit of the allowed size makes room for. Merging
/// two copies reads what they contain again.
const MERGING_PER_UNIT: u64 = 128;

/// Comparisons of names that take as long as one visit while merging.
const NAMES_PER_VISIT: u64 = 16;

/// A selection set below one merged field.
#[derive(Clone, Copy)]
struct Member<'d> {
    set: &'d SelectionSet<'static, String>,
    /// Which copy of a selection set this is, or is an inlined part of.
    copy: usize,
    /// The index in [`Walk::copies`] of what contains that copy.
    within: Option<usize>,
    /// The type Hive flattens fragments against, if the schema has it. It
    /// follows the declared types of the fields above.
    parent: Option<usize>,
    /// The type Hive copies fields for. It follows the object type of each
    /// copy, whose fields can return a narrower type than the interface's.
    expanded: Option<usize>,
    /// Whether its fields count towards the field limit. Introspection does
    /// not.
    counted: bool,
}

/// Fields that normalization can merge: those on one object type, or on the
/// type of the selection set itself, with one response name.
#[derive(Default)]
struct Merged<'d> {
    counted: bool,
    leaf: bool,
    selections: u64,
    /// Selections with directives, which may stay apart.
    conditional: u64,
    sets: Vec<Member<'d>>,
}

/// A merged field with a selection set.
struct Parent {
    above: Option<usize>,
    /// Whether the field limit counts it already or never. A field counts once
    /// a leaf is found below it, because the planner drops a field that nothing
    /// is left of.
    counted: bool,
    /// Selections that were merged into it.
    selections: u64,
    /// Visits that reading the merged selections once takes.
    visits: u64,
}

/// The fragments on one object type in one copy of a selection set. They are
/// merged before the fields in them are.
struct Copies {
    within: Option<usize>,
    fragments: u64,
    size: u64,
}

/// What is read for one merged field.
#[derive(Default)]
struct Level<'d> {
    fields: HashMap<(Option<usize>, &'d str), Merged<'d>>,
    /// Indexes in [`Walk::copies`] by copy and object type.
    copies: HashMap<(usize, Option<usize>), usize>,
}

struct Walk<'d> {
    expansion: &'d TypeExpansion,
    fragments: &'d Fragments<'d>,
    remaining: u64,
    parents: Vec<Parent>,
    copies: Vec<Copies>,
    sets: usize,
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

    fn count_field(&mut self) -> Result<(), DocumentRefusal> {
        self.fields += 1;
        // The cost counts the operation itself as well.
        if self.fields >= self.max_fields {
            return Err(DocumentRefusal::Fields);
        }
        Ok(())
    }

    /// Counts the fields around a leaf, innermost first.
    fn count_parents(&mut self, mut parent: Option<usize>) -> Result<(), DocumentRefusal> {
        while let Some(index) = parent
            && !self.parents[index].counted
        {
            self.parents[index].counted = true;
            self.count_field()?;
            parent = self.parents[index].above;
        }
        Ok(())
    }

    /// Adds `size` to the operation, in the copy that `member` belongs to and
    /// below a fragment on `object`.
    fn spend_in(
        &mut self,
        level: &mut Level<'d>,
        member: Member<'d>,
        object: Option<usize>,
        size: u64,
        is_fragment: bool,
    ) -> Result<(), DocumentRefusal> {
        self.spend(size)?;
        let next = self.copies.len();
        let index = *level.copies.entry((member.copy, object)).or_insert(next);
        if index == next {
            self.copies.push(Copies {
                within: member.within,
                fragments: 0,
                size: 0,
            });
        }
        self.copies[index].size += size;
        self.copies[index].fragments += u64::from(is_fragment);
        Ok(())
    }

    /// Visits that merging equal selections takes. Each time one is merged into
    /// another, the planner reads the result again.
    fn merging(&self) -> u64 {
        let mut visits = 0_u64;
        // What contains a copy comes before it.
        let mut sizes = self
            .copies
            .iter()
            .map(|copies| copies.size)
            .collect::<Vec<_>>();
        for (index, copies) in self.copies.iter().enumerate().rev() {
            visits = visits.saturating_add(copies.fragments.saturating_mul(sizes[index]));
            if let Some(within) = copies.within {
                sizes[within] += sizes[index];
            }
        }
        let mut below = self
            .parents
            .iter()
            .map(|parent| parent.visits)
            .collect::<Vec<_>>();
        for (index, parent) in self.parents.iter().enumerate().rev() {
            visits = visits.saturating_add((parent.selections - 1).saturating_mul(below[index]));
            if let Some(above) = parent.above {
                below[above] += below[index];
            }
        }
        visits
    }

    /// Visits every copy of every selection, so the size bounds the work.
    fn check(
        &mut self,
        root: &'d SelectionSet<'static, String>,
        root_type: Option<usize>,
    ) -> Result<(), DocumentRefusal> {
        let root = Member {
            set: root,
            copy: 0,
            within: None,
            parent: root_type,
            expanded: root_type,
            counted: true,
        };
        let mut pending = vec![(None::<usize>, vec![root])];
        while let Some((above, members)) = pending.pop() {
            let mut level = Level::default();
            // The object type is set below a fragment that narrows the type.
            let mut reading = Vec::new();
            for member in members {
                let before = self.remaining;
                reading.push((member, None));
                while let Some((member, object)) = reading.pop() {
                    self.read(&mut level, &mut reading, member, object)?;
                }
                if self.remaining == before {
                    // The planner selects `__typename` where nothing is left.
                    self.spend(1)?;
                }
            }
            if let Some(above) = above {
                let mut names = HashMap::<Option<usize>, u64>::new();
                for ((object, _), merged) in &level.fields {
                    *names.entry(*object).or_default() += 1 + merged.conditional;
                }
                let compared = |count: u64| count + count * count / NAMES_PER_VISIT;
                self.parents[above].visits = compared(names.len() as u64)
                    + names.values().copied().map(compared).sum::<u64>();
            }
            for merged in level.fields.into_values() {
                if merged.leaf {
                    self.count_parents(above)?;
                    if merged.counted {
                        self.count_field()?;
                    }
                }
                if !merged.sets.is_empty() {
                    let parent = self.parents.len();
                    self.parents.push(Parent {
                        above,
                        counted: merged.leaf || !merged.counted,
                        selections: merged.selections,
                        visits: 0,
                    });
                    pending.push((Some(parent), merged.sets));
                }
            }
        }
        Ok(())
    }

    fn read(
        &mut self,
        level: &mut Level<'d>,
        reading: &mut Vec<(Member<'d>, Option<usize>)>,
        member: Member<'d>,
        object: Option<usize>,
    ) -> Result<(), DocumentRefusal> {
        for selection in &member.set.items {
            match selection {
                Selection::Field(field) if is_dropped(&field.directives) => {}
                Selection::InlineFragment(fragment) if is_dropped(&fragment.directives) => {}
                Selection::FragmentSpread(spread) if is_dropped(&spread.directives) => {}
                Selection::Field(field) => self.field(level, field, member, object)?,
                Selection::InlineFragment(fragment) => {
                    let inner = Member {
                        set: &fragment.selection_set,
                        ..member
                    };
                    let condition = fragment.type_condition.as_ref();
                    let has_directives = !fragment.directives.is_empty();
                    self.fragment(level, reading, condition, has_directives, inner, object)?;
                }
                Selection::FragmentSpread(spread) => {
                    for fragment in self.fragments.named(&spread.fragment_name) {
                        let inner = Member {
                            set: &fragment.selection_set,
                            ..member
                        };
                        let condition = Some(&fragment.type_condition);
                        let has_directives = !spread.directives.is_empty();
                        self.fragment(level, reading, condition, has_directives, inner, object)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn field(
        &mut self,
        level: &mut Level<'d>,
        field: &'d Field<'static, String>,
        member: Member<'d>,
        object: Option<usize>,
    ) -> Result<(), DocumentRefusal> {
        let types = &self.expansion.types;
        let response_name = field.alias.as_ref().unwrap_or(&field.name).as_str();
        let counted = member.counted && !field.name.starts_with("__");
        let leaf = field.selection_set.items.is_empty() && (counted || field.name == "__typename");
        let definition_on =
            |parent: Option<usize>| parent.and_then(|parent| types[parent].fields.get(&field.name));
        let parent = definition_on(member.parent).and_then(|definition| definition.output);
        let size = field_size(field);
        let definition = definition_on(member.expanded);
        let output = definition.and_then(|definition| definition.output);
        let (objects, is_copied) = match (member.expanded, definition) {
            (Some(interface), Some(definition)) if definition.copied => {
                (types[interface].objects.as_slice(), true)
            }
            _ => (&[][..], false),
        };
        let copies = objects
            .iter()
            .map(|&copy| {
                let on_copy = definition_on(Some(copy));
                (Some(copy), on_copy.map_or(output, |on_copy| on_copy.output))
            })
            .chain((!is_copied).then_some((object, output)));
        for (object, expanded) in copies {
            // Each copy gets a fragment of its own.
            self.spend_in(
                level,
                member,
                object,
                size + u64::from(is_copied),
                is_copied,
            )?;
            let merged = level.fields.entry((object, response_name)).or_default();
            merged.counted |= counted;
            merged.leaf |= leaf;
            merged.selections += 1;
            merged.conditional += u64::from(!field.directives.is_empty());
            if !field.selection_set.items.is_empty() {
                self.sets += 1;
                merged.sets.push(Member {
                    set: &field.selection_set,
                    copy: self.sets,
                    within: level.copies.get(&(member.copy, object)).copied(),
                    parent,
                    expanded,
                    counted,
                });
            }
        }
        Ok(())
    }

    fn fragment(
        &mut self,
        level: &mut Level<'d>,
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
            self.spend_in(level, member, object, 1, true)?;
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
            self.spend_in(level, member, object, 1, false)?;
            reading.push((member, object));
        } else if target == parent && condition.is_some() {
            self.spend_in(level, member, object, 1, true)?;
            reading.push((on(Some(target)), object));
        } else if types[target].is_abstract {
            for copy in self.expansion.common_objects(target, parent) {
                self.spend_in(level, member, narrowed(copy), 1, true)?;
                reading.push((on(Some(copy)), narrowed(copy)));
            }
        } else if target == parent || types[parent].is_abstract {
            self.spend_in(level, member, narrowed(target), 1, true)?;
            reading.push((on(Some(target)), narrowed(target)));
        }
        // What is left is a fragment on another object type, which never
        // applies.
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        document_limits::DocumentLimits,
        federation::{ActiveGraph, CandidateSubgraph, build_active_graph},
    };
    use hive_router::{
        executor::introspection::partition::partition_operation,
        graphql_tools::parser::{parse_query, query::Document},
        query_planner::ast::normalization::normalize_operation,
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
        DocumentLimits::default()
            .with_max_fields(max_fields)
            .expand(&document(query), name, Some(&graph.document_schema))
            .map(|expansion| expansion.selected.unwrap_or_default())
    }

    fn normalized_cost(graph: &ActiveGraph, query: &str) -> u64 {
        normalize_operation(&graph.hive.planner.supergraph, &document(query), None)
            .unwrap()
            .operation
            .selection_set
            .cost()
    }

    /// The cost that the field limit applies to.
    fn planned_cost(graph: &ActiveGraph, query: &str) -> u64 {
        let normalized =
            normalize_operation(&graph.hive.planner.supergraph, &document(query), None).unwrap();
        partition_operation(normalized.operation.clone())
            .downstream_operation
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
                // The planner selects `__typename` where nothing is left.
                "{ item { related { related { id @skip(if: true) } } } }",
                "{ found { ... on Person { related { ... on Film { id @include(if: false) } } } } }",
                "{ ...A } fragment A on Query { item { ...B } items { ...B } } \
                 fragment B on Item { related { ...C } } fragment C on Named { name }",
            ] {
                let (size, fields) = check(&graph, query, None, usize::MAX).unwrap();
                let normalized = normalized_cost(&graph, query);
                // The planner also counts the operation itself.
                assert!(size + 1 >= normalized, "{size} < {normalized}: {query}");
                assert!(size <= 2 * normalized, "{size} > 2 * {normalized}: {query}");
                assert!(
                    (fields as u64) < planned_cost(&graph, query),
                    "{fields}: {query}"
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
        assert!((fields as u64) < planned_cost(&graph, &query), "{fields}");
    }

    #[test]
    fn size_limit_covers_merging_copies() {
        let graph = graph(&[LIBRARY, RATINGS]);
        let query = |nested: usize, copies: usize| {
            format!(
                "{{ item {{ ...A {} }} }} \
                 fragment A on Named {{ related {{ {} }} }} fragment B on Named {{ name }}",
                "...B ".repeat(copies),
                "related { id } ".repeat(nested),
            )
        };
        assert!(check(&graph, &query(10, 1_000), None, 500).is_ok());
        assert!(check(&graph, &query(1_000, 10), None, 500).is_ok());
        assert_eq!(
            check(&graph, &query(1_000, 1_500), None, 500),
            Err(DocumentRefusal::ExpandedSize)
        );
    }

    #[test]
    fn merged_and_dropped_selections_do_not_count_as_fields() {
        let graph = graph(&[LIBRARY, RATINGS]);
        for (query, expected) in [
            ("{ item { id id } item { id } }", 2),
            ("{ ...A ...A } fragment A on Query { item { id } }", 2),
            // Copies on one object type merge.
            ("{ item { ... on Book { name } ... on Named { name } } }", 3),
            // A field counts only if a selection below it is left.
            ("{ item { id @skip(if: true) other: id } }", 2),
            (
                "{ item { related { ... on Book { id @skip(if: true) } } } }",
                0,
            ),
            (
                "{ item { id @skip(if: true) ... @include(if: false) { id } } }",
                0,
            ),
            (
                "{ item { __typename } items @include(if: false) { related { id } } }",
                1,
            ),
            (
                "{ item { ...A @skip(if: true) id } } fragment A on Item { related { title } }",
                2,
            ),
            ("{ item { ... on Book { id @skip(if: false) } } }", 2),
            (
                "{ __typename item { __typename } __schema { types { name } } }",
                1,
            ),
        ] {
            let (size, fields) = check(&graph, query, None, usize::MAX).unwrap();
            assert_eq!(fields, expected, "{query}");
            assert!((fields as u64) < planned_cost(&graph, query), "{query}");
            let normalized = normalized_cost(&graph, query);
            // A `__typename` can replace what was dropped.
            assert!(
                size + fields as u64 + 2 >= normalized,
                "{size} < {normalized}: {query}"
            );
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
        assert_eq!(
            size(&nested(2_000), None),
            Err(DocumentRefusal::ExpandedSize)
        );
        // Only the operation that runs is expanded.
        let two = format!(
            "query Small {{ item {{ id }} }} query Large {}",
            nested(2_000)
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
            assert!(planned_cost(&graph, &query) > count);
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
