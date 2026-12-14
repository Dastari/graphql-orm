//! Refuses operations that Hive cannot plan in a bounded time.
//!
//! Hive does not look at its planning timeout while it merges the subgraph requests of an operation,
//! and three kinds of operation keep it there for long.
//!
//! - It runs the root fields of a mutation one after another: each waits for the last requests of
//!   the field before it. Several of its planning passes then visit a request once per path that
//!   leads to it. With two such requests per field, every field doubles the paths. [`plan_paths`]
//!   counts them from the subgraphs that resolve each field.
//! - It looks at the object types of each interface or union fragment around a field again for that
//!   field. [`fragment_types`] counts them.
//! - For a field with `@requires` on a type with more than one key, see
//!   [`requires_with_several_keys`].

use std::{
    cell::OnceCell,
    collections::{HashMap, HashSet},
};

use crate::document_limits::DocumentRefusal;
use hive_router::query_planner::{
    ast::{
        operation::OperationDefinition,
        selection_item::SelectionItem,
        selection_set::{InlineFragmentSelection, SelectionSet},
    },
    state::supergraph_state::{
        OperationKind, SupergraphDefinition, SupergraphField, SupergraphObjectType, SupergraphState,
    },
};

/// Why Hive must not plan `operation`, if so.
pub(crate) fn refusal_before_planning(
    supergraph: &SupergraphState,
    operation: &OperationDefinition,
) -> Option<DocumentRefusal> {
    if plan_paths(supergraph, operation) > MAX_PLAN_PATHS {
        return Some(DocumentRefusal::MutationPlan);
    }
    if fragment_types(supergraph, operation) > MAX_FRAGMENT_TYPES {
        return Some(DocumentRefusal::ExpandedSize);
    }
    requires_with_several_keys(supergraph, operation).then_some(DocumentRefusal::RequiresPlan)
}

/// The most paths through the requests of one mutation.
///
/// Hive takes up to half a microsecond for each, so this is about a quarter of a second. Root
/// fields that need one request after the other, or none but their own, add one path each.
const MAX_PLAN_PATHS: u64 = 500_000;

/// How many paths lead to a request of `operation`, at most. Zero for a query or subscription:
/// their root fields do not wait for each other.
fn plan_paths(supergraph: &SupergraphState, operation: &OperationDefinition) -> u64 {
    if operation.operation_kind != Some(OperationKind::Mutation) {
        return 0;
    }
    let Some(root) = supergraph.mutation_type.as_deref() else {
        return 0;
    };
    let paths = Paths {
        supergraph,
        unions: OnceCell::new(),
    };
    let (mut total, mut leading) = (0_u64, 1_u64);
    for item in &operation.selection_set.items {
        leading = leading.saturating_mul(paths.of_root(item, root).max(1));
        total = total.saturating_add(leading);
    }
    total
}

/// The most object types of the fragments around the fields of an operation, see
/// [`fragment_types`]. Hive takes up to a microsecond for each.
const MAX_FRAGMENT_TYPES: u64 = 500_000;

/// For each field of `operation`, the object types of every fragment around it. Fragments stay
/// inside each other when they have conditions.
fn fragment_types(supergraph: &SupergraphState, operation: &OperationDefinition) -> u64 {
    let mut types = 0_u64;
    let mut pending = vec![(&operation.selection_set, 0_u64)];
    while let Some((set, around)) = pending.pop() {
        for item in &set.items {
            match item {
                SelectionItem::Field(field) => {
                    types = types.saturating_add(around);
                    pending.push((&field.selections, around));
                }
                SelectionItem::InlineFragment(fragment) => {
                    let of = match supergraph.definitions.get(&fragment.type_condition) {
                        Some(SupergraphDefinition::Union(union)) => union.union_members.len(),
                        Some(SupergraphDefinition::Interface(_)) => supergraph
                            .interface_members(&fragment.type_condition)
                            .map_or(0, |members| members.len()),
                        _ => 1,
                    };
                    pending.push((&fragment.selections, around.saturating_add(of as u64)));
                }
                SelectionItem::FragmentSpread(_) => {}
            }
        }
    }
    types
}

/// Whether the operation needs a `@requires` field of an entity type with more than one key, itself
/// or for another such field. Keys count as written in any subgraph, also with `resolvable: false`
/// or with the same fields in another order.
///
/// Such a field takes a request that depends on others, and its subgraph can also be the one that
/// supplies a key for what it requires. Hive 0.3.27 cannot plan these reliably. Whether it can
/// depends on the other fields of the operation and the order of the keys, so all of them are
/// refused. With one key for the type, no request has to fetch another key first.
fn requires_with_several_keys(
    supergraph: &SupergraphState,
    operation: &OperationDefinition,
) -> bool {
    let root = supergraph.expect_root_type_name(operation.operation_kind.as_ref());
    let paths = Paths {
        supergraph,
        unions: OnceCell::new(),
    };
    paths.any_requires_with_several_keys(&operation.selection_set, root)
}

struct Paths<'a> {
    supergraph: &'a SupergraphState,
    /// The unions of each object type, with the subgraph.
    unions: OnceCell<HashMap<&'a str, Vec<(&'a str, &'a str)>>>,
}

/// What keeps requests apart: the `@skip` and `@include` of a field, or a conditional fragment.
#[derive(Clone, Copy, PartialEq)]
enum Condition<'a> {
    Field(Option<&'a str>, Option<&'a str>),
    Fragment(*const InlineFragmentSelection),
}

/// Fragments on object types that Hive plans alike, by position, and the fields that all of them
/// select. It plans those once.
struct Together<'a> {
    fragments: Vec<usize>,
    shared: Vec<&'a SelectionItem>,
}

/// Fields that one request to another subgraph fetches.
struct Away<'a> {
    subgraphs: &'a [u16],
    conditions: Vec<Condition<'a>>,
    /// Whether other fields can go into the same request.
    open: bool,
    /// Paths to the last requests from here on, at least the one to this request.
    paths: u64,
}

/// What a selection set needs when one subgraph resolved its parent.
#[derive(Default)]
struct Below<'a> {
    /// Paths to the last requests below the fields that the subgraph resolves itself.
    stays: u64,
    away: Vec<Away<'a>>,
}

impl<'a> Paths<'a> {
    fn of_root(&self, item: &'a SelectionItem, root: &str) -> u64 {
        match item {
            SelectionItem::Field(field) => {
                let Some(definition) = self.field(root, &field.name) else {
                    return 1;
                };
                let below = self.below(&field.selections, definition.field_type.inner_type());
                most(&below, &definition.resolvable_in).max(1)
            }
            SelectionItem::InlineFragment(fragment) => {
                fragment.selections.items.iter().fold(0, |paths, item| {
                    paths.saturating_add(self.of_root(item, root))
                })
            }
            SelectionItem::FragmentSpread(_) => 1,
        }
    }

    fn any_requires_with_several_keys(&self, set: &SelectionSet, type_name: &str) -> bool {
        set.items.iter().any(|item| match item {
            SelectionItem::Field(field) => {
                self.has_requires_with_several_keys(type_name, &field.name, &mut HashSet::new())
                    || self
                        .field(type_name, &field.name)
                        .is_some_and(|definition| {
                            let inner = definition.field_type.inner_type();
                            self.any_requires_with_several_keys(&field.selections, inner)
                        })
            }
            SelectionItem::InlineFragment(fragment) => {
                self.any_requires_with_several_keys(&fragment.selections, &fragment.type_condition)
            }
            SelectionItem::FragmentSpread(_) => false,
        })
    }

    /// `seen` has the required fields that were looked at already: they can require each other.
    fn has_requires_with_several_keys(
        &self,
        type_name: &str,
        name: &str,
        seen: &mut HashSet<(String, String)>,
    ) -> bool {
        if !seen.insert((type_name.to_owned(), name.to_owned())) {
            return false;
        }
        // Through an interface, it is the field of each of its types.
        let members = self.supergraph.interface_members(type_name);
        let members = members.into_iter().flatten().map(|member| member.as_str());
        std::iter::once(type_name).chain(members).any(|type_name| {
            let Some(field) = self.field(type_name, name) else {
                return false;
            };
            let mut required = field
                .join_field
                .iter()
                .filter_map(|join| join.requires.as_deref())
                .peekable();
            required.peek().is_some()
                && (self.has_several_keys(type_name)
                    || required.any(|fields| self.needs_such(type_name, fields, seen)))
        })
    }

    /// Whether one of the `fields` that a field of `type_name` requires is such a field.
    fn needs_such(
        &self,
        type_name: &str,
        fields: &str,
        seen: &mut HashSet<(String, String)>,
    ) -> bool {
        let spaced = fields
            .replace(['(', ')'], " ")
            .replace("...", " ... ")
            .replace('{', " { ")
            .replace('}', " } ");
        let mut words = spaced.split_whitespace().peekable();
        let (mut outer, mut current) = (Vec::new(), type_name);
        while let Some(word) = words.next() {
            match word {
                "{" => {}
                "}" => current = outer.pop().unwrap_or(type_name),
                "..." => {
                    outer.push(current);
                    if words.next_if_eq(&"on").is_some() {
                        current = words.next().unwrap_or(current);
                    }
                }
                name => {
                    if self.has_requires_with_several_keys(current, name, seen) {
                        return true;
                    }
                    if words.peek() == Some(&"{") {
                        outer.push(current);
                        let field = self.field(current, name);
                        current = field.map_or(current, |field| field.field_type.inner_type());
                    }
                }
            }
        }
        false
    }

    fn has_several_keys(&self, type_name: &str) -> bool {
        let Some(definition) = self.supergraph.definitions.get(type_name) else {
            return false;
        };
        let mut keys = definition
            .join_types()
            .iter()
            .filter_map(|join| join.key.as_deref());
        keys.next()
            .is_some_and(|first| keys.any(|key| key != first))
    }

    /// For each subgraph, the paths to the last requests below `selections` when that subgraph
    /// resolved their parent. Zero when it resolves all of them itself.
    fn below(&self, selections: &'a SelectionSet, type_name: &str) -> Vec<u64> {
        let mut below: Vec<Below<'a>> = Vec::new();
        below.resize_with(self.supergraph.subgraph_names.len(), Below::default);
        let items = selections.items.iter().collect::<Vec<_>>();
        self.collect(&items, type_name, &mut Vec::new(), &mut below);
        below
            .into_iter()
            .map(|below| {
                below.away.iter().fold(below.stays, |paths, request| {
                    paths.saturating_add(request.paths)
                })
            })
            .collect()
    }

    fn collect(
        &self,
        items: &[&'a SelectionItem],
        type_name: &str,
        conditions: &mut Vec<Condition<'a>>,
        into: &mut [Below<'a>],
    ) {
        let together = self.together(items);
        for (index, item) in items.iter().enumerate() {
            match item {
                SelectionItem::Field(field) => {
                    let Some(definition) = self.field(type_name, &field.name) else {
                        continue;
                    };
                    let below = if field.selections.items.is_empty() {
                        vec![0; into.len()]
                    } else {
                        self.below(&field.selections, definition.field_type.inner_type())
                    };
                    let conditional = field.skip_if.is_some() || field.include_if.is_some();
                    if conditional {
                        conditions.push(Condition::Field(
                            field.skip_if.as_deref(),
                            field.include_if.as_deref(),
                        ));
                    }
                    for (here, into) in into.iter_mut().enumerate() {
                        self.add(type_name, definition, &below, here as u16, conditions, into);
                    }
                    if conditional {
                        conditions.pop();
                    }
                }
                SelectionItem::InlineFragment(fragment) => {
                    let planned = together
                        .iter()
                        .find(|together| together.fragments[1..].contains(&index));
                    let items = fragment
                        .selections
                        .items
                        .iter()
                        .filter(|item| planned.is_none_or(|planned| !planned.shared.contains(item)))
                        .collect::<Vec<_>>();
                    let conditional = fragment.skip_if.is_some() || fragment.include_if.is_some();
                    if conditional {
                        conditions.push(Condition::Fragment(fragment));
                    }
                    self.collect(&items, &fragment.type_condition, conditions, into);
                    if conditional {
                        conditions.pop();
                    }
                }
                SelectionItem::FragmentSpread(_) => {}
            }
        }
    }

    /// The fragments in `items` that Hive plans together, found in its order.
    fn together(&self, items: &[&'a SelectionItem]) -> Vec<Together<'a>> {
        let mut found = Vec::<Together<'a>>::new();
        if !self.supergraph.contexts.is_empty() {
            return found;
        }
        for (index, item) in items.iter().enumerate() {
            let SelectionItem::InlineFragment(fragment) = item else {
                continue;
            };
            let mut joined = false;
            for together in &mut found {
                let SelectionItem::InlineFragment(first) = items[together.fragments[0]] else {
                    continue;
                };
                if first.skip_if != fragment.skip_if || first.include_if != fragment.include_if {
                    continue;
                }
                let (one, other) = (&first.type_condition, &fragment.type_condition);
                let mut shared = together.shared.clone();
                shared.retain(|item| fragment.selections.items.contains(item));
                let alike = self.alike(one, other)
                    && shared.iter().all(|item| {
                        matches!(item, SelectionItem::Field(field)
                            if self.alike_for(one, other, &field.name))
                    });
                if shared.is_empty() {
                    continue;
                }
                // Hive may still plan the two together, and then no more than this.
                together.shared = shared;
                if alike {
                    together.fragments.push(index);
                    joined = true;
                    break;
                }
            }
            if !joined {
                found.push(Together {
                    fragments: vec![index],
                    shared: fragment.selections.items.iter().collect(),
                });
            }
        }
        found
    }

    /// Adds a field of an object that the subgraph `here` resolved.
    fn add(
        &self,
        type_name: &str,
        definition: &'a SupergraphField,
        below: &[u64],
        here: u16,
        conditions: &[Condition<'a>],
        into: &mut Below<'a>,
    ) {
        let subgraphs = &*definition.resolvable_in;
        let ways = self.ways(type_name, definition, 0);
        if ways == 1 && subgraphs.contains(&here) {
            into.stays = into.stays.saturating_add(below[usize::from(here)]);
            return;
        }
        let elsewhere = most(below, subgraphs);
        let hops = subgraphs
            .iter()
            .map(|there| self.hops(type_name, here, *there))
            .max()
            .unwrap_or(1);
        let open = ways == 1 && hops == 1;
        let joined = into.away.iter_mut().find(|request| {
            open && request.open
                && request.subgraphs == subgraphs
                && request.conditions == conditions
        });
        if let Some(request) = joined {
            // The first field may have counted the request itself.
            request.paths = request.paths.saturating_add(elsewhere);
            return;
        }
        // A request for a key or a required field also leads to the field's own.
        let paths = elsewhere
            .max(1)
            .saturating_mul(ways)
            .saturating_mul(1 << (hops - 1))
            .saturating_mul(self.types(type_name, subgraphs, conditions));
        into.away.push(Away {
            subgraphs,
            conditions: conditions.to_vec(),
            open,
            paths,
        });
    }

    fn field(&self, type_name: &str, name: &str) -> Option<&'a SupergraphField> {
        match self.supergraph.definitions.get(type_name)? {
            definition @ (SupergraphDefinition::Object(_) | SupergraphDefinition::Interface(_)) => {
                definition.fields().get(name)
            }
            _ => None,
        }
    }

    /// The paths that a field with `@requires` adds: one for itself and, for each field that it
    /// requires, those to that field and through it.
    fn ways(&self, type_name: &str, field: &SupergraphField, depth: usize) -> u64 {
        let required = field
            .join_field
            .iter()
            .filter_map(|join| join.requires.as_deref());
        required
            .map(|fields| {
                names(fields).fold(1_u64, |ways, name| {
                    let more = match self.field(type_name, name) {
                        Some(field) if depth < 8 => self.ways(type_name, field, depth + 1),
                        _ => 1,
                    };
                    ways.saturating_add(more.saturating_mul(2))
                })
            })
            .max()
            .unwrap_or(1)
    }

    /// How many requests lead from an object in one subgraph to the same object in another: one
    /// when the first has a key of the second, more when others have to fetch the key. At most 8.
    fn hops(&self, type_name: &str, here: u16, there: u16) -> u32 {
        let Some(definition) = self.supergraph.definitions.get(type_name) else {
            return 1;
        };
        let mut reached = vec![here];
        for hops in 1..8 {
            let next = definition
                .join_types()
                .iter()
                .filter(|join| join.resolvable && !join.is_interface_object)
                .filter(|join| {
                    join.key.as_deref().is_some_and(|key| {
                        key.split_whitespace().all(|name| {
                            self.field(type_name, name).is_some_and(|field| {
                                field
                                    .resolvable_in
                                    .iter()
                                    .any(|subgraph| reached.contains(subgraph))
                            })
                        })
                    })
                })
                .filter_map(|join| self.subgraph(&join.graph_id))
                .filter(|subgraph| !reached.contains(subgraph))
                .collect::<Vec<_>>();
            if next.contains(&there) {
                return hops;
            }
            if next.is_empty() {
                break;
            }
            reached.extend(next);
        }
        8
    }

    /// How many requests fetch a field of `type_name` from `subgraphs`. An interface without a key
    /// there is fetched through each of its object types, and so is a conditional fragment on it.
    fn types(&self, type_name: &str, subgraphs: &[u16], conditions: &[Condition<'_>]) -> u64 {
        let Some(SupergraphDefinition::Interface(interface)) =
            self.supergraph.definitions.get(type_name)
        else {
            return 1;
        };
        let has_key = |subgraph: &u16| {
            interface.join_type.iter().any(|join| {
                join.key.is_some()
                    && join.resolvable
                    && self.subgraph(&join.graph_id) == Some(*subgraph)
            })
        };
        let conditional = |condition: &Condition<'_>| matches!(condition, Condition::Fragment(_));
        if subgraphs.iter().all(has_key) && !conditions.iter().any(conditional) {
            return 1;
        }
        self.supergraph
            .interface_members(type_name)
            .map_or(1, |types| types.len().max(1) as u64)
    }

    /// Whether requests for both object types take the same way between subgraphs. Stricter than
    /// what Hive compares, so that nothing is left out that it plans twice.
    fn alike(&self, one: &str, other: &str) -> bool {
        let definitions = &self.supergraph.definitions;
        let (Some(SupergraphDefinition::Object(first)), Some(SupergraphDefinition::Object(second))) =
            (definitions.get(one), definitions.get(other))
        else {
            return false;
        };
        // Hive keeps a type apart that has itself for a field.
        let names_itself = |object: &SupergraphObjectType| {
            let mut fields = object.fields.values();
            fields.any(|field| [one, other].contains(&field.field_type.inner_type()))
        };
        // And those that can be fetched as an interface.
        let keyed = |interface: &str| {
            definitions.get(interface).is_some_and(|interface| {
                let mut joins = interface.join_types().iter();
                joins.any(|join| join.key.is_some() || join.is_interface_object)
            })
        };
        let key = first.join_type.first().and_then(|join| join.key.as_deref());
        first.join_type.len() == second.join_type.len()
            && first
                .join_type
                .iter()
                .all(|join| join.key.as_deref() == key && second.join_type.contains(join))
            && key.is_none_or(|key| {
                let mut names = key.split_whitespace();
                names.all(|name| self.alike_for(one, other, name))
            })
            && first.join_implements.len() == second.join_implements.len()
            && first.join_implements.iter().all(|join| {
                !keyed(&join.interface)
                    && second.join_implements.iter().any(|other| {
                        other.graph_id == join.graph_id && other.interface == join.interface
                    })
            })
            && !names_itself(first)
            && !names_itself(second)
            && self.unions(one) == self.unions(other)
    }

    /// Whether the same subgraphs resolve the field `name` of both types.
    fn alike_for(&self, one: &str, other: &str, name: &str) -> bool {
        name == "__typename"
            || matches!((self.field(one, name), self.field(other, name)), (Some(one), Some(other))
                if one.join_field == other.join_field
                    && one.resolvable_in == other.resolvable_in
                    && one.join_field.iter().all(|join| join.requires.is_none()))
    }

    fn unions(&self, type_name: &str) -> &[(&'a str, &'a str)] {
        let unions = self.unions.get_or_init(|| {
            let mut unions = HashMap::<_, Vec<_>>::new();
            for (name, definition) in self.supergraph.definitions.iter() {
                if let SupergraphDefinition::Union(union) = definition {
                    for member in &union.union_members {
                        let of = unions.entry(member.member.as_str()).or_default();
                        of.push((name.as_str(), member.graph.as_str()));
                    }
                }
            }
            unions
                .values_mut()
                .for_each(|unions| unions.sort_unstable());
            unions
        });
        unions.get(type_name).map_or(&[], Vec::as_slice)
    }

    fn subgraph(&self, graph_id: &str) -> Option<u16> {
        let name = self.supergraph.known_subgraphs.get(graph_id)?;
        self.supergraph.subgraph_index(name)
    }
}

/// The names in a field set.
fn names(fields: &str) -> impl Iterator<Item = &str> {
    fields
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|name| !name.is_empty())
}

fn most(paths: &[u64], subgraphs: &[u16]) -> u64 {
    subgraphs
        .iter()
        .filter_map(|subgraph| paths.get(usize::from(*subgraph)))
        .copied()
        .max()
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::{ActiveGraph, CandidateSubgraph, build_active_graph};
    use hive_router::{
        graphql_tools::parser::parse_query,
        query_planner::{
            ast::normalization::normalize_operation, utils::cancellation::CancellationToken,
        },
    };
    use std::sync::Arc;

    const LINK: &str = r#"extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key", "@external", "@requires", "@shareable"])"#;

    fn graph() -> Arc<ActiveGraph> {
        let sdls = [
            "type Query { order: Order }
             type Mutation { place: Order, note: String, show: Media, local: Local, stock: Stock }
             type Order @key(fields: \"id\") { id: ID!, total: Int, buyer: User, seller: User }
             type User @key(fields: \"id\") { id: ID! }
             type Local { text: String, order: Order }
             interface Media { id: ID!, title: String }
             type Book implements Media @key(fields: \"id\") { id: ID!, title: String, weight: Int }
             type Film implements Media @key(fields: \"id\") { id: ID!, title: String, weight: Int }
             type Stock @key(fields: \"id\") { id: ID!, sku: ID! @shareable, best: Film, shelf: Shelf }
             type Shelf @key(fields: \"id\") { id: ID!, stock: Stock }
             type Part @key(fields: \"id\") { id: ID!, sku: ID! }",
            "type User @key(fields: \"id\") { id: ID!, name: String, best: User }
             type Order @key(fields: \"id\") { id: ID!, status: String }
             interface Media { id: ID!, rating: Int }
             type Book implements Media @key(fields: \"id\") { id: ID!, rating: Int }
             type Film implements Media @key(fields: \"id\") { id: ID!, rating: Int }
             type Part @key(fields: \"sku\") { sku: ID!, size: Int }
             type Stock @key(fields: \"sku\") { sku: ID!, count: Int, value: Int @external }
             type Shelf @key(fields: \"id\") {
                 id: ID!, stock: Stock @external,
                 price: Int @requires(fields: \"stock { value }\")
             }",
            "type Query { goods: Goods }
             type Mutation { part: Part }
             type Part @key(fields: \"id\") { id: ID! }
             interface Goods { id: ID!, value: Int }
             type User @key(fields: \"id\") { id: ID!, karma: Int }
             type Book @key(fields: \"id\") {
                 id: ID!, weight: Int @external, cost: Int @requires(fields: \"weight\")
             }
             type Stock implements Goods @key(fields: \"id\") {
                 id: ID!, sku: ID! @shareable, count: Int @external,
                 value: Int @requires(fields: \"count\")
             }
             type Shelf @key(fields: \"id\") {
                 id: ID!, stock: Stock @external, worth: Int @requires(fields: \"stock { count }\")
             }",
        ];
        graph_of(&sdls)
    }

    fn graph_of(sdls: &[&str]) -> Arc<ActiveGraph> {
        let inputs = sdls
            .iter()
            .enumerate()
            .map(|(index, sdl)| {
                CandidateSubgraph::new(
                    &format!("subgraph{index}"),
                    &format!("http://127.0.0.1:{}/graphql", 4200 + index),
                    &format!("{LINK} {sdl}"),
                )
            })
            .collect::<Vec<_>>();
        build_active_graph(&inputs, 1).unwrap()
    }

    fn operation(graph: &ActiveGraph, query: &str) -> OperationDefinition {
        let document = parse_query::<String>(query).unwrap().into_static();
        normalize_operation(graph.hive.planner.supergraph(), &document, None)
            .unwrap()
            .operation
    }

    fn paths(graph: &ActiveGraph, query: &str) -> u64 {
        plan_paths(graph.hive.planner.supergraph(), &operation(graph, query))
    }

    fn refused(graph: &ActiveGraph, query: &str) -> Option<DocumentRefusal> {
        refusal_before_planning(graph.hive.planner.supergraph(), &operation(graph, query))
    }

    fn repeated(times: usize, field: &str) -> String {
        let fields = (0..times)
            .map(|index| format!("m{index}: {field} "))
            .collect::<String>();
        format!("mutation {{ {fields} }}")
    }

    #[test]
    fn counts_the_last_requests_of_one_field() {
        let graph = graph();
        for (field, expected) in [
            // Nothing from another subgraph.
            ("note", 1),
            ("place { id total buyer { id } }", 1),
            ("local { text order { total } }", 1),
            // One request, also for two fields of it.
            ("place { status }", 1),
            ("place { buyer { name best { name } } }", 1),
            // One for each place and each subgraph.
            ("place { status buyer { name } }", 2),
            ("place { buyer { name karma } seller { name } }", 3),
            ("local { order { status buyer { name } } }", 2),
            // `best` takes a request, and `karma` one more below each.
            ("place { buyer { best { karma best { karma } } } }", 2),
            // Another one first, for the key.
            ("part { size }", 2),
            // One for object types that are alike, unless conditions differ.
            ("show { ... on Book { rating } ... on Film { rating } }", 1),
            (
                "show { ... on Book { rating title } ... on Film { rating @include(if: $v) } }",
                2,
            ),
            // What it requires takes a way of its own.
            ("show { ... on Book { cost } }", 3),
            // Conditions keep requests apart.
            ("place { status @include(if: $v) buyer { name } }", 2),
            (
                "show { ... on Book { rating @include(if: $v) cost @skip(if: $v) } }",
                4,
            ),
        ] {
            let query = format!("mutation($v: Boolean) {{ {field} }}");
            assert_eq!(paths(&graph, &query), expected, "{field}");
        }
    }

    #[test]
    fn paths_multiply_from_field_to_field() {
        let graph = graph();
        // Each field adds one: they wait for one request each.
        assert_eq!(paths(&graph, &repeated(40, "place { total }")), 40);
        assert_eq!(paths(&graph, &repeated(40, "place { status }")), 40);
        // 2 + 4 + 8 and so on.
        let two = "place { status buyer { name } }";
        assert_eq!(paths(&graph, &repeated(10, two)), 2_046);
        assert_eq!(
            paths(
                &graph,
                "mutation { place { status buyer { name } } note show { ... on Book { rating } } }"
            ),
            2 + 2 + 2
        );
        // Fields under conditions count at their place, each of them.
        let query = "mutation($v: Boolean!) {
            ... @include(if: $v) { a: place { status } b: place { status } }
            c: place { status buyer { name } }
        }";
        assert!(paths(&graph, query) >= 1 + 1 + 2);
        assert!(paths(&graph, &repeated(17, two)) <= MAX_PLAN_PATHS);
        assert!(paths(&graph, &repeated(18, two)) > MAX_PLAN_PATHS);
        // No overflow.
        assert_eq!(paths(&graph, &repeated(100, two)), u64::MAX);
        // Queries plan their root fields side by side.
        let query = repeated(10, two)
            .replace("mutation", "query")
            .replace("place", "order");
        assert_eq!(paths(&graph, &query), 0);
    }

    #[test]
    fn refuses_requires_on_a_type_with_more_than_one_key() {
        let graph = graph();
        let refusal = Some(DocumentRefusal::RequiresPlan);
        for (query, expected) in [
            ("mutation { stock { value } }", refusal),
            (
                "mutation { stock { shelf { stock { x: value } } } }",
                refusal,
            ),
            (
                "mutation { stock { ... @include(if: true) { value } } }",
                refusal,
            ),
            // Through an interface.
            ("query { goods { value } }", refusal),
            ("query { goods { id } }", None),
            // One that another field requires.
            ("mutation { stock { shelf { price } } }", refusal),
            // The other fields of the type, and `@requires` on a type with one key.
            ("mutation { stock { id sku count best { rating } } }", None),
            ("mutation { stock { shelf { worth } } }", None),
            ("mutation { show { ... on Book { cost } } }", None),
            ("query { order { total status } }", None),
        ] {
            assert_eq!(refused(&graph, query), expected, "{query}");
        }
        assert_eq!(
            refused(&graph, &repeated(30, "place { status buyer { name } }")),
            Some(DocumentRefusal::MutationPlan)
        );
    }

    /// Two subgraphs that declare `keys` for `Item`. Each field from `f1` on requires the one before
    /// it, which the other subgraph has.
    fn chained(keys: [&str; 2]) -> Arc<ActiveGraph> {
        let item = |subgraph: usize| {
            let fields = (subgraph.max(1)..12)
                .filter(|field| field % 2 == subgraph)
                .map(|field| {
                    let before = field - 1;
                    format!(
                        "f{field}: Int @requires(fields: \"f{before}\"), f{before}: Int @external, "
                    )
                })
                .collect::<String>();
            format!(
                "type Item {} {{ id: ID! @shareable, sku: ID! @shareable, {fields} }}",
                keys[subgraph]
            )
        };
        let first = item(0).replace("{ id", "{ f0: Int, id");
        graph_of(&[&format!("type Query {{ item: Item }} {first}"), &item(1)])
    }

    #[test]
    fn counts_keys_as_they_are_written_in_every_subgraph() {
        let (id, sku) = ("@key(fields: \"id\")", "@key(fields: \"sku\")");
        let both = format!("{id} {sku}");
        let unresolvable = format!("{id} @key(fields: \"sku\", resolvable: false)");
        let compound = ["@key(fields: \"id sku\")", "@key(fields: \"sku id\")"];
        for (keys, refusal) in [
            ([id, id], None),
            ([compound[0], compound[0]], None),
            ([id, &both], Some(DocumentRefusal::RequiresPlan)),
            ([&both, &both], Some(DocumentRefusal::RequiresPlan)),
            ([&unresolvable, id], Some(DocumentRefusal::RequiresPlan)),
            (compound, Some(DocumentRefusal::RequiresPlan)),
        ] {
            let graph = chained(keys);
            // However long the chain of required fields is.
            for field in ["f1", "f11"] {
                let query = format!("{{ item {{ {field} }} }}");
                assert_eq!(refused(&graph, &query), refusal, "{keys:?} {field}");
            }
            assert_eq!(refused(&graph, "{ item { f0 id sku } }"), None, "{keys:?}");
        }
    }

    #[test]
    fn refuses_fields_in_many_fragments_with_many_types() {
        let types = |count: usize| {
            let names = (0..count).map(|index| format!("Kind{index}"));
            let objects = names
                .clone()
                .map(|name| format!("type {name} @key(fields: \"id\") {{ id: ID! }} "))
                .collect::<String>();
            let union = names.collect::<Vec<_>>().join(" | ");
            let sdl = format!("{LINK} type Query {{ any: Any }} union Any = {union} {objects}");
            let subgraph = CandidateSubgraph::new("kinds", "http://127.0.0.1:4200/graphql", &sdl);
            build_active_graph(&[subgraph], 1).unwrap()
        };
        let query = |nested: usize, fields: usize| {
            let fields = (0..fields)
                .map(|index| format!("a{index}: __typename "))
                .collect::<String>();
            let inner = (0..nested).fold(fields, |inner, index| {
                format!("... on Any @include(if: $v{}) {{ {inner} }}", index % 2)
            });
            format!("query($v0: Boolean!, $v1: Boolean!) {{ any {{ id: __typename {inner} }} }}")
        };
        let graph = types(200);
        // Not the one outside.
        let counted = fragment_types(
            graph.hive.planner.supergraph(),
            &operation(&graph, &query(3, 2)),
        );
        assert_eq!(counted, 3 * 2 * 200);
        assert_eq!(refused(&graph, &query(20, 100)), None);
        let refusal = Some(DocumentRefusal::ExpandedSize);
        assert_eq!(refused(&graph, &query(20, 200)), refusal);
        assert_eq!(refused(&types(5), &query(20, 200)), None);
    }

    /// Fails if Hive no longer plans what the limit accepts in a short time.
    #[test]
    fn accepted_mutations_are_planned() {
        let graph = graph();
        for query in [
            repeated(50, "place { status buyer { id } }"),
            repeated(10, "place { status buyer { name } }"),
            repeated(5, "place { buyer { name karma } seller { name karma } }"),
        ] {
            assert!(paths(&graph, &query) <= MAX_PLAN_PATHS);
            let token = CancellationToken::with_timeout(std::time::Duration::from_secs(10));
            graph
                .hive
                .planner
                .plan_from_normalized_operation(
                    &operation(&graph, &query),
                    Default::default(),
                    &token,
                )
                .unwrap();
        }
    }
}
