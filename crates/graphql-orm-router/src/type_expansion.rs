//! What an operation becomes when Hive normalizes it against the schema.
//!
//! Normalization rewrites a fragment on an interface or union into one copy
//! for each possible object type, and does the same for a field on an
//! interface whose object types resolve it differently. Copies nest, and equal
//! selections are then merged. This module finds how large the operation gets
//! on the way and how many fields are left, without building it.

use std::collections::{BTreeSet, HashMap, HashSet, hash_map::Entry};

use hive_router::graphql_tools::parser::query::{
    Directive, Field, OperationDefinition, Selection, SelectionSet, TypeCondition, Value,
};
use hive_router::query_planner::state::supergraph_state::{
    SupergraphDefinition, SupergraphInterfaceType, SupergraphObjectType, SupergraphState,
};

use crate::{
    document_limits::{DocumentRefusal, Fragments, field_size, is_dropped, selection_set},
    flattening::flattening_steps,
};

/// The parts of one supergraph that decide how far an operation expands.
pub(crate) struct TypeExpansion {
    pub(crate) indexes: HashMap<String, usize>,
    pub(crate) types: Vec<ExpandedType>,
    query: Option<usize>,
    mutation: Option<usize>,
    subscription: Option<usize>,
}

/// What the operation that runs expands to.
#[derive(Default)]
#[cfg_attr(not(test), expect(dead_code))]
pub(crate) struct Expanded {
    pub(crate) size: u64,
    pub(crate) fields: usize,
    /// Fields of the plan that shapes the response.
    pub(crate) planned: usize,
    /// Steps that the copies of its fields take.
    pub(crate) copy_steps: u64,
}

pub(crate) struct ExpandedType {
    /// Possible object types of an interface or union, or the type itself.
    pub(crate) objects: Vec<usize>,
    pub(crate) is_abstract: bool,
    pub(crate) is_interface: bool,
    /// Fields that are copied for each object type or return a composite type.
    pub(crate) fields: HashMap<String, ExpandedField>,
}

pub(crate) struct ExpandedField {
    pub(crate) output: Option<usize>,
    pub(crate) copied: bool,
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
                is_interface: matches!(definition, SupergraphDefinition::Interface(_)),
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
    /// the document must hold already.
    ///
    /// Hive compares each copy of a field with the earlier ones that have the
    /// same response path, so that work grows with the square of their number.
    /// Each comparison reads the conditions and object types around both.
    /// `copy_steps` limits it.
    ///
    /// The field limit applies to the cost of the normalized operation, which
    /// is more than the number of fields found here. A refusal here only comes
    /// earlier than the one after normalization.
    pub(crate) fn check(
        &self,
        operation: &OperationDefinition<'static, String>,
        fragments: &Fragments<'_>,
        allowed: u64,
        copy_steps: u64,
        max_fields: usize,
    ) -> Result<Expanded, DocumentRefusal> {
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
            path_indexes: HashMap::new(),
            paths: vec![ResponsePath::default()],
            selected: Vec::new(),
            roots: Vec::new(),
            remaining_steps: copy_steps,
            compared: 0,
            is_mutation: matches!(operation, OperationDefinition::Mutation(_)),
            sets: 0,
            fields: 0,
            max_fields,
        };
        let is_subscription = matches!(operation, OperationDefinition::Subscription(_));
        walk.check(selection_set(operation), root, !is_subscription)?;
        if walk.merging() > allowed.saturating_mul(MERGING_PER_UNIT) {
            return Err(DocumentRefusal::ExpandedSize);
        }
        let planned = walk.plan_response(root)?;
        if let Some(root) = root {
            let steps = flattening_steps(self, fragments, selection_set(operation), root);
            walk.spend_steps(steps)?;
        }
        Ok(Expanded {
            size: allowed - walk.remaining,
            fields: walk.fields,
            planned,
            copy_steps: copy_steps - walk.remaining_steps,
        })
    }

    /// The object types two types have in common.
    pub(crate) fn common_objects(&self, left: usize, right: usize) -> impl Iterator<Item = usize> {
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

/// Steps that comparing a condition around two copies of a field takes. A step is
/// comparing the object type of one fragment around them.
const STEPS_PER_CONDITION: u64 = 10;

/// Bytes in the name of a variable that take as long to compare as one step.
const BYTES_PER_STEP: u64 = 16;

/// Comparisons that take as long as recording what is around a new copy.
const COMPARISONS_PER_COPY: u64 = 32;

/// Steps that copying one unit of the size takes while the planner moves the
/// conditions of a fragment onto the fragments in it.
const STEPS_PER_COPIED_UNIT: u64 = 30;

/// Units of the size that copying the type and conditions of a fragment takes
/// on top of that.
const UNITS_PER_FRAGMENT: u64 = 4;

/// Steps that adding a selected field to the plan of the response takes.
const STEPS_PER_PLANNED: u64 = 40;

/// Steps that reading a field of that plan again takes, after another one was
/// merged into one around it.
const STEPS_PER_READ: u64 = 8;

/// Steps that adding a field of an interface or union takes for each of its object types.
const STEPS_PER_OUTPUT: u64 = 100;

/// Steps that count for each object type of a place, whenever the planner merges a selection set
/// there of which some is for one object type only. It lists and sorts them.
const STEPS_PER_LISTED: u64 = 12;

/// How often the plan that shapes the response may merge one field in one place. Hive joins the
/// conditions of each into one nested condition, whose depth this bounds.
const MAX_MERGED: u64 = 1_000;

/// The place of a field in the response.
#[derive(Default)]
struct ResponsePath {
    /// The response names around it.
    depth: u64,
    /// Copies that were not merged.
    copies: u64,
}

/// What is around the selections of one merged field.
#[derive(Clone, Copy)]
struct Around {
    /// Index in [`Walk::paths`].
    path: usize,
    /// Steps that comparing the conditions and fragments around two copies
    /// takes.
    steps: u64,
    /// Index in [`Walk::selected`], or none for the operation.
    selected: Option<usize>,
    /// Copies of the root field that the planner makes, at most.
    copied: u64,
}

/// A field of the normalized operation, as the response plan reads it.
struct Selected<'d> {
    name: &'d str,
    response_name: &'d str,
    /// The object type of the fragments around it, up to the field above.
    object: Option<usize>,
    /// Steps that comparing the conditions around it takes.
    steps: u64,
    /// Copies of the root field around it.
    copied: u64,
    /// Indexes in [`Walk::selected`].
    fields: Vec<usize>,
}

/// A field of the response plan.
struct Planned {
    above: Option<usize>,
    /// Selected fields that were merged into it.
    merged: u64,
    /// Steps to merge the selection set below it once, without what is below that.
    listing: u64,
}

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
    /// Whether its fields count towards the field limit. What the router
    /// answers itself, like introspection, does not.
    counted: bool,
    /// Whether it belongs to the operation itself, where the router answers
    /// `__typename`. A subscription asks a subgraph for it.
    is_root: bool,
    /// Whether it is below a field of the same definition. The planner sorts
    /// directives and arguments and drops redundant aliases only above that.
    is_nested: bool,
    /// The type condition of the closest fragment around it, up to a field.
    condition: Option<&'d str>,
    /// Set in a fragment without a type, which the planner flattens for the
    /// declared type and then for each object type. This is the type at this
    /// place the first time. The second time inlines fragments on the object
    /// type.
    declared: Option<usize>,
    /// Fragments around it, up to the operation, that the planner flattens for
    /// the declared type and then again for each object type.
    flattened_again: u64,
    /// How often the planner copies it to move the conditions of the fragments
    /// around it onto the fragments in those.
    copied: u64,
}

/// A constant or variable condition of `@skip` or `@include`.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Condition<'d> {
    Constant(&'d str, bool),
    Variable(&'d str, &'d str),
}

/// The conditions among `directives`.
fn conditions_of<'d>(
    directives: &'d [Directive<'static, String>],
) -> impl Iterator<Item = Condition<'d>> {
    directives
        .iter()
        .filter(|directive| matches!(directive.name.as_str(), "skip" | "include"))
        .filter_map(|directive| {
            let name = directive.name.as_str();
            directive.arguments.iter().find_map(|(argument, value)| {
                match value {
                    Value::Boolean(value) => Some(Condition::Constant(name, *value)),
                    Value::Variable(variable) => Some(Condition::Variable(name, variable)),
                    _ => None,
                }
                .filter(|_| argument == "if")
            })
        })
}

/// Steps that comparing `conditions` with equal ones takes. The planner keeps
/// only the variable ones.
fn comparing(conditions: &[Condition<'_>]) -> u64 {
    conditions
        .iter()
        .map(|condition| match condition {
            Condition::Constant(..) => 0,
            Condition::Variable(_, variable) => {
                STEPS_PER_CONDITION + variable.len() as u64 / BYTES_PER_STEP
            }
        })
        .sum()
}

/// Most copies that Hive makes of one root field of a mutation. It refuses the
/// operation when their conditions are more than that.
const MAX_ROOT_COPIES: u64 = 1024;

/// How many times Hive copies the selections of each root field of a mutation,
/// at most. `fields` has the response name and steps of each selection that
/// was not merged.
///
/// Root fields run in order, so where a field is selected under several
/// conditions the planner writes out each way in which one of those selections
/// is the first that applies. That multiplies by the conditions of each earlier
/// selection.
fn root_copies<'d>(fields: impl Iterator<Item = (&'d str, u64)>) -> HashMap<&'d str, u64> {
    let mut selections = HashMap::<&str, (u64, u64)>::new();
    for (response_name, steps) in fields {
        let (count, conditions) = selections.entry(response_name).or_default();
        *count += 1;
        *conditions = (*conditions).max(steps / STEPS_PER_CONDITION);
    }
    selections
        .into_iter()
        .map(|(response_name, (count, conditions))| {
            let (mut ways, mut copies) = (1_u64, 0_u64);
            for _ in 0..count {
                copies = copies.saturating_add(ways);
                if copies >= MAX_ROOT_COPIES {
                    break;
                }
                ways = ways.saturating_mul(conditions.max(1));
            }
            (response_name, copies.min(MAX_ROOT_COPIES))
        })
        .collect()
}

/// Most conditions that are read from one selection. A valid one has two.
const MAX_CONDITIONS: usize = 4;

/// A fragment that stays after the planner merged the fragments with the same
/// type and conditions in one copy of a selection set. The fields that contain
/// those copies are merged later, so the fragments of different copies stay
/// apart.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
struct Place {
    copy: usize,
    /// Index in [`Level::places`] of the fragment around it.
    within: Option<usize>,
    /// The object type, or none for the type of the selection set.
    object: Option<usize>,
    /// Index in [`Level::conditions`].
    conditions: usize,
}

/// Where the selections that are being read end up.
#[derive(Clone, Copy, Default)]
struct Position {
    /// Index in [`Level::places`], or none for the selection set itself.
    place: Option<usize>,
    /// The object type that a fragment narrows the selection set to.
    object: Option<usize>,
    /// Set directly in a fragment on an interface or union. The planner joins
    /// the fragments there with the fragment itself.
    joins: Option<Joins>,
}

#[derive(Clone, Copy)]
struct Joins {
    /// The place around the fragment.
    around: Option<usize>,
    /// Index in [`Level::joined`].
    joined: usize,
    /// Whether only fragments are in there. Fragments on the same type in there
    /// were flattened before the planner joined them.
    flattened: bool,
}

/// What the planner compares before it merges two fields, next to where they
/// are.
#[derive(Eq, Hash, PartialEq)]
struct FieldKey<'d> {
    place: Option<usize>,
    response_name: &'d str,
    conditions: usize,
    has_redundant_alias: bool,
    /// Names of the arguments in order, if there are several.
    arguments: Vec<&'d str>,
}

/// Fields that normalization merges.
#[derive(Default)]
struct Merged<'d> {
    name: &'d str,
    counted: bool,
    leaf: bool,
    selections: u64,
    sets: Vec<Member<'d>>,
}

impl Merged<'_> {
    fn add(&mut self, mut other: Self) {
        self.name = other.name;
        self.counted |= other.counted;
        self.leaf |= other.leaf;
        self.selections += other.selections;
        self.sets.append(&mut other.sets);
    }
}

/// A merged field with a selection set, or a fragment on one object type.
struct Parent {
    above: Option<usize>,
    /// Whether the field limit counts it already or never. It counts once a leaf
    /// is found below it, because the planner drops what nothing is left of.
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
    fields: HashMap<FieldKey<'d>, Merged<'d>>,
    places: Vec<Place>,
    place_indexes: HashMap<Place, usize>,
    conditions: Vec<Vec<Condition<'d>>>,
    condition_indexes: HashMap<Vec<Condition<'d>>, usize>,
    /// Conditions of a fragment that the ones in it are joined with, and the
    /// index of the fragment which that one is joined with.
    joined: Vec<(usize, Option<usize>)>,
    /// Places by index in `joined`, and the object type and conditions of what
    /// is in there.
    joined_places: HashMap<(usize, Option<usize>, usize), Option<usize>>,
    /// Fragments on the type of the selection set itself. The planner inlines
    /// them unless they select `__typename`.
    inlined: HashSet<usize>,
    /// Indexes in [`Walk::copies`] by copy and object type.
    copies: HashMap<(usize, Option<usize>), usize>,
    /// Fragments that the planner does not merge, by the place around them.
    kept: HashMap<Option<usize>, u64>,
    /// Whether the planner may keep a selection. It keeps some fragments even
    /// if nothing is left in them.
    keeps: bool,
}

impl<'d> Level<'d> {
    /// The index of the conditions of a selection. Others than `@skip` and
    /// `@include` are left out.
    fn conditions(&mut self, directives: &'d [Directive<'static, String>], sort: bool) -> usize {
        let mut conditions = conditions_of(directives)
            .take(MAX_CONDITIONS)
            .collect::<Vec<_>>();
        if sort {
            conditions.sort_by_key(Condition::name);
        }
        self.condition_index(conditions)
    }

    /// Zero stands for no conditions.
    fn condition_index(&mut self, conditions: Vec<Condition<'d>>) -> usize {
        if conditions.is_empty() {
            return 0;
        }
        if let Some(&index) = self.condition_indexes.get(&conditions) {
            return index;
        }
        self.conditions.push(conditions.clone());
        let index = self.conditions.len();
        self.condition_indexes.insert(conditions, index);
        index
    }

    /// Joins what is directly in a fragment with `conditions` with it.
    fn join(&mut self, position: Position, conditions: usize, flattened: bool) -> Option<Joins> {
        let around = position.joins;
        self.joined
            .push((conditions, around.map(|joins| joins.joined)));
        Some(Joins {
            around: around.map_or(position.place, |joins| joins.around),
            joined: self.joined.len() - 1,
            flattened,
        })
    }

    fn condition_list(&self, index: usize) -> &[Condition<'d>] {
        index
            .checked_sub(1)
            .map_or(&[], |index| &self.conditions[index])
    }

    /// The place of what is in a fragment on `object` with `conditions`.
    fn enter(
        &mut self,
        copy: usize,
        within: Option<usize>,
        object: Option<usize>,
        conditions: usize,
    ) -> Option<usize> {
        match within.map(|within| self.places[within]) {
            None if object.is_none() && conditions == 0 => return None,
            // A fragment in an equal one joins it.
            Some(around)
                if around.object == object
                    && (conditions == 0 || around.conditions == conditions) =>
            {
                return within;
            }
            _ => {}
        }
        let place = Place {
            copy,
            within,
            object,
            conditions,
        };
        let next = self.places.len();
        let index = *self.place_indexes.entry(place).or_insert(next);
        if index == next {
            self.places.push(place);
        }
        Some(index)
    }

    /// The place of what is in a fragment with `conditions` that is joined with
    /// the ones around it.
    fn enter_joined(
        &mut self,
        copy: usize,
        joins: Joins,
        object: Option<usize>,
        conditions: usize,
    ) -> Option<usize> {
        let key = (joins.joined, object, conditions);
        if let Some(&place) = self.joined_places.get(&key) {
            return place;
        }
        // From the inside out. The same directive with other arguments cannot
        // be joined.
        let mut joined = conditions;
        let mut next = Some(joins.joined);
        let mut around = joins.around;
        while let Some(index) = next {
            let (outer, outside) = self.joined[index];
            let (own, others) = (self.condition_list(joined), self.condition_list(outer));
            let with_name = |condition: &Condition<'d>| {
                own.iter()
                    .find(|own| own.name() == condition.name())
                    .map(|own| own == condition)
            };
            if others
                .iter()
                .any(|condition| with_name(condition) == Some(false))
            {
                around = match outside {
                    Some(outside) => {
                        let joins = Joins {
                            joined: outside,
                            ..joins
                        };
                        self.enter_joined(copy, joins, object, outer)
                    }
                    None => self.enter(copy, around, object, outer),
                };
                break;
            }
            if others
                .iter()
                .any(|condition| with_name(condition).is_none())
            {
                let added = others
                    .iter()
                    .filter(|condition| with_name(condition).is_none());
                let all = own.iter().chain(added).copied().collect();
                joined = self.condition_index(all);
            }
            next = outside;
        }
        let place = self.enter(copy, around, object, joined);
        self.joined_places.insert(key, place);
        place
    }

    /// The position in a fragment on `object` with `conditions` that is
    /// selected at `position`. `is_own` is set if that is the type of the
    /// selection set, although another one is declared.
    fn enter_at(
        &mut self,
        copy: usize,
        position: Position,
        object: Option<usize>,
        conditions: usize,
        is_own: bool,
    ) -> Position {
        let mut place = match position.joins {
            None => self.enter(copy, position.place, object, conditions),
            Some(joins) => self.enter_joined(copy, joins, object, conditions),
        };
        if place.is_none() && position.joins.is_some() {
            place = position.place;
        } else if place.is_none() && is_own {
            let fragment = Place {
                copy,
                within: None,
                object: None,
                conditions: 0,
            };
            let next = self.places.len();
            let index = *self.place_indexes.entry(fragment).or_insert(next);
            if index == next {
                self.places.push(fragment);
                self.inlined.insert(index);
            }
            place = Some(index);
        }
        Position {
            place,
            object,
            joins: None,
        }
    }
}

impl<'d> Condition<'d> {
    fn name(&self) -> &'d str {
        match self {
            Self::Constant(name, _) | Self::Variable(name, _) => name,
        }
    }
}

struct Walk<'d> {
    expansion: &'d TypeExpansion,
    fragments: &'d Fragments<'d>,
    remaining: u64,
    parents: Vec<Parent>,
    copies: Vec<Copies>,
    /// Indexes in `paths` by the path around a field and its response name.
    path_indexes: HashMap<(usize, &'d str), usize>,
    paths: Vec<ResponsePath>,
    /// Fields of the normalized operation, and the indexes of its root fields.
    selected: Vec<Selected<'d>>,
    roots: Vec<usize>,
    /// Steps left for comparing copies of fields.
    remaining_steps: u64,
    /// Comparisons of selections with the others next to them.
    compared: u64,
    is_mutation: bool,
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

    /// Counts a copy of the field `response_name` in the response at `around`,
    /// which takes `steps` to compare with another one, and returns the path of
    /// that field.
    fn count_copy(
        &mut self,
        around: Around,
        response_name: &'d str,
        steps: u64,
    ) -> Result<usize, DocumentRefusal> {
        let next = self.paths.len();
        let index = *self
            .path_indexes
            .entry((around.path, response_name))
            .or_insert(next);
        if index == next {
            self.paths.push(ResponsePath {
                depth: self.paths[around.path].depth + 1,
                copies: 0,
            });
        }
        let path = &mut self.paths[index];
        // With the copies before it and with the others of the same root field.
        let compared = (path.copies + around.copied / 2).saturating_mul(steps + 1);
        let recorded = COMPARISONS_PER_COPY.saturating_mul(steps + path.depth);
        path.copies += around.copied;
        self.spend_steps(
            compared
                .saturating_add(recorded)
                .saturating_mul(around.copied),
        )?;
        Ok(index)
    }

    fn spend_steps(&mut self, steps: u64) -> Result<(), DocumentRefusal> {
        self.remaining_steps = self
            .remaining_steps
            .checked_sub(steps)
            .ok_or(DocumentRefusal::ExpandedSize)?;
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
        let units = size + UNITS_PER_FRAGMENT * u64::from(is_fragment);
        let copied = units.saturating_mul(member.copied);
        self.spend_steps(copied.saturating_mul(STEPS_PER_COPIED_UNIT))?;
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

    /// Counts the fragments that the planner puts around a fragment that is joined
    /// with the ones around `position`, if their conditions cannot go on one
    /// fragment. Each fragment that selects fields gets its own until they are
    /// merged.
    fn count_wrappers(
        &mut self,
        level: &mut Level<'d>,
        member: Member<'d>,
        position: Position,
        inner: Position,
    ) -> Result<(), DocumentRefusal> {
        let is_field =
            |selection: &Selection<'static, String>| matches!(selection, Selection::Field(_));
        let Some(joins) = position
            .joins
            .filter(|_| member.set.items.iter().any(is_field))
        else {
            return Ok(());
        };
        let mut wrappers = 0;
        let mut place = inner.place.and_then(|place| level.places[place].within);
        while let Some(index) = place.filter(|_| place != joins.around) {
            wrappers += 1;
            place = level.places[index].within;
        }
        // The outer ones are in fewer of the fragments that are copied.
        let copied = wrappers * member.copied / 2;
        self.spend_steps(copied.saturating_mul(STEPS_PER_COPIED_UNIT))?;
        self.spend(wrappers)
    }

    /// Visits that merging equal selections takes. Each time one is merged into
    /// another, the planner reads the result again.
    fn merging(&self) -> u64 {
        let mut visits = self.compared / NAMES_PER_VISIT;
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

    /// Counts the fields of the plan that shapes the response. Where a field is
    /// selected both for every object type and for some of them, the plan gets a
    /// copy of it, and of everything below it, for each object type. Such copies
    /// nest. Each time a field is merged into another, the planner reads the
    /// result again.
    fn plan_response(&mut self, root: Option<usize>) -> Result<usize, DocumentRefusal> {
        let types = &self.expansion.types;
        let selected = std::mem::take(&mut self.selected);
        let output = |of_type: Option<usize>, name: &str| {
            of_type
                .and_then(|of_type| types[of_type].fields.get(name))
                .and_then(|field| field.output)
        };
        let mut planned = Vec::<Planned>::new();
        let mut pending = vec![(None, std::mem::take(&mut self.roots), root)];
        while let Some((above, fields, of_type)) = pending.pop() {
            let objects = of_type.map_or(&[][..], |of_type| &types[of_type].objects);
            if let Some(above) = above
                && fields.iter().any(|&field| selected[field].object.is_some())
            {
                let above: &mut Planned = &mut planned[above];
                above.listing = objects.len() as u64 * STEPS_PER_LISTED;
                let listed = above.merged.saturating_mul(above.listing);
                self.spend_steps(listed)?;
            }
            let mut names = HashMap::<&str, Vec<usize>>::new();
            for &field in &fields {
                names
                    .entry(selected[field].response_name)
                    .or_default()
                    .push(field);
            }
            for fields in names.into_values() {
                // A field for the only object type there is applies to all.
                let object_of =
                    |field: usize| selected[field].object.filter(|object| objects != [*object]);
                let some = fields.iter().filter(|&&field| object_of(field).is_some());
                let variants = match some.count() {
                    0 => vec![(of_type, fields)],
                    count if count == fields.len() => {
                        let mut variants = HashMap::<_, Vec<usize>>::new();
                        for field in fields {
                            variants.entry(object_of(field)).or_default().push(field);
                        }
                        variants.into_iter().collect()
                    }
                    _ => {
                        // What is below was copied for the declared type first.
                        self.spend_steps((objects.len() * fields.len()) as u64)?;
                        objects
                            .iter()
                            .map(|object| {
                                let applies = |field: &usize| {
                                    object_of(*field).is_none_or(|narrowed| narrowed == *object)
                                };
                                let fields = fields.iter().copied().filter(applies);
                                (of_type, fields.collect())
                            })
                            .collect()
                    }
                };
                for (of_type, fields) in variants {
                    let steps = fields
                        .iter()
                        .map(|&field| {
                            let steps = selected[field].steps + STEPS_PER_PLANNED;
                            steps.saturating_mul(selected[field].copied)
                        })
                        .fold(0, u64::saturating_add);
                    self.spend_steps(steps)?;
                    let index = planned.len();
                    let merged = fields
                        .iter()
                        .map(|&field| selected[field].copied)
                        .fold(0, u64::saturating_add);
                    if merged > MAX_MERGED {
                        return Err(DocumentRefusal::ExpandedSize);
                    }
                    let outputs = output(of_type, selected[fields[0]].name)
                        .map_or(0, |of_type| types[of_type].objects.len() as u64);
                    if outputs > 1 {
                        self.spend_steps(merged.saturating_mul(outputs * STEPS_PER_OUTPUT))?;
                    }
                    planned.push(Planned {
                        above,
                        merged,
                        listing: 0,
                    });
                    let below = fields
                        .iter()
                        .flat_map(|&field| &selected[field].fields)
                        .copied()
                        .collect::<Vec<_>>();
                    if !below.is_empty() {
                        let of_type = output(of_type, selected[fields[0]].name);
                        pending.push((Some(index), below, of_type));
                    }
                }
            }
        }
        // What contains a field comes before it.
        let mut reads = vec![0_u64; planned.len()];
        for (index, field) in planned.iter().enumerate().rev() {
            let read = reads[index] + STEPS_PER_READ + field.listing;
            self.spend_steps((field.merged - 1).saturating_mul(read))?;
            if let Some(above) = field.above {
                reads[above] = reads[above].saturating_add(read);
            }
        }
        Ok(planned.len())
    }

    /// Visits every copy of every selection, so the size bounds the work.
    fn check(
        &mut self,
        root: &'d SelectionSet<'static, String>,
        root_type: Option<usize>,
        answers_typename: bool,
    ) -> Result<(), DocumentRefusal> {
        let root = Member {
            set: root,
            copy: 0,
            within: None,
            parent: root_type,
            expanded: root_type,
            counted: true,
            is_root: answers_typename,
            is_nested: false,
            condition: None,
            declared: None,
            flattened_again: 0,
            copied: 0,
        };
        let around = Around {
            path: 0,
            steps: 0,
            selected: None,
            copied: 1,
        };
        let mut pending = vec![(None::<usize>, around, vec![root])];
        while let Some((above, around, members)) = pending.pop() {
            let mut level = Level::default();
            // The object type is set below a fragment that narrows the type.
            let mut reading = Vec::new();
            let counted = members.iter().any(|member| member.counted);
            for member in members {
                let before = self.remaining;
                reading.push((member, Position::default()));
                while let Some((member, position)) = reading.pop() {
                    self.read(&mut level, &mut reading, member, position)?;
                }
                if self.remaining == before {
                    // The planner selects `__typename` where nothing is left.
                    self.spend(1)?;
                }
            }
            if counted && above.is_some() && !level.keeps {
                // The planner selects `__typename` here.
                self.count_parents(above)?;
                self.count_field()?;
            }
            self.places(&mut level, above, around, counted, &mut pending)?;
        }
        Ok(())
    }

    /// Counts the fields that were read below `above`, and leaves their
    /// selection sets in `pending`.
    fn places(
        &mut self,
        level: &mut Level<'d>,
        above: Option<usize>,
        around: Around,
        counted: bool,
        pending: &mut Vec<(Option<usize>, Around, Vec<Member<'d>>)>,
    ) -> Result<(), DocumentRefusal> {
        let mut fields = HashMap::<FieldKey<'d>, Merged<'d>>::with_capacity(level.fields.len());
        for (mut key, merged) in level.fields.drain() {
            if key
                .place
                .is_some_and(|place| level.inlined.contains(&place))
            {
                key.place = None;
            }
            fields.entry(key).or_default().add(merged);
        }
        // What the planner compares each selection with.
        let mut names = std::mem::take(&mut level.kept);
        for key in fields.keys() {
            *names.entry(key.place).or_default() += 1;
        }
        for (key, merged) in &fields {
            let compared = merged.selections.saturating_mul(names[&key.place]);
            self.compared = self.compared.saturating_add(compared);
        }
        // A fragment comes after the one around it.
        let mut parents = vec![None; level.places.len()];
        let mut steps = vec![around.steps; level.places.len()];
        let mut objects = vec![None; level.places.len()];
        // Places that differ in nothing but their fragments count as one copy.
        let mut alike = (0..level.places.len()).map(Some).collect::<Vec<_>>();
        for (index, place) in level.places.iter().enumerate() {
            let above = match place.within {
                Some(within) if !level.inlined.contains(&within) => parents[within],
                _ => above,
            };
            if let Some(within) = place.within {
                steps[index] = steps[within];
                objects[index] = objects[within];
            }
            objects[index] = place.object.or(objects[index]);
            if place.object.is_none() && place.conditions == 0 {
                alike[index] = place.within.and_then(|within| alike[within]);
            }
            steps[index] += u64::from(place.object.is_some())
                + comparing(level.condition_list(place.conditions));
            parents[index] = Some(self.parents.len());
            self.parents.push(Parent {
                above,
                counted: !counted,
                selections: 1,
                visits: 1,
            });
        }
        let parent_of = |place: Option<usize>| place.map_or(above, |place| parents[place]);
        for (&place, &names) in &names {
            if let Some(parent) = parent_of(place) {
                self.parents[parent].visits += names + names * names / NAMES_PER_VISIT;
            }
        }
        let steps_of = |key: &FieldKey<'d>| {
            key.place.map_or(around.steps, |place| steps[place])
                + comparing(level.condition_list(key.conditions))
        };
        let mut copied = HashMap::<&str, u64>::new();
        if self.is_mutation && around.selected.is_none() {
            copied = root_copies(fields.keys().map(|key| (key.response_name, steps_of(key))));
        }
        let mut copies = HashMap::new();
        for (key, merged) in fields {
            let above = parent_of(key.place);
            let steps = steps_of(&key);
            let around = Around {
                copied: *copied.get(key.response_name).unwrap_or(&around.copied),
                ..around
            };
            let place = key.place.and_then(|place| alike[place]);
            let copy = copies.entry((place, key.response_name, key.conditions));
            let path = match copy {
                Entry::Occupied(path) => *path.get(),
                Entry::Vacant(path) => {
                    *path.insert(self.count_copy(around, key.response_name, steps)?)
                }
            };
            let selected = self.selected.len();
            self.selected.push(Selected {
                name: merged.name,
                response_name: key.response_name,
                object: key.place.and_then(|place| objects[place]),
                steps,
                copied: around.copied,
                fields: Vec::new(),
            });
            match around.selected {
                Some(above) => self.selected[above].fields.push(selected),
                None => self.roots.push(selected),
            }
            if merged.leaf {
                self.count_parents(above)?;
                self.count_field()?;
            }
            if !merged.sets.is_empty() {
                let parent = self.parents.len();
                self.parents.push(Parent {
                    above,
                    counted: merged.leaf || !merged.counted,
                    selections: merged.selections,
                    visits: 0,
                });
                let around = Around {
                    path,
                    steps,
                    selected: Some(selected),
                    ..around
                };
                pending.push((Some(parent), around, merged.sets));
            }
        }
        Ok(())
    }

    fn read(
        &mut self,
        level: &mut Level<'d>,
        reading: &mut Vec<(Member<'d>, Position)>,
        member: Member<'d>,
        position: Position,
    ) -> Result<(), DocumentRefusal> {
        for selection in &member.set.items {
            match selection {
                Selection::Field(field) if is_dropped(&field.directives) => {}
                Selection::InlineFragment(fragment) if is_dropped(&fragment.directives) => {}
                Selection::FragmentSpread(spread) if is_dropped(&spread.directives) => {}
                Selection::Field(field) => self.field(level, field, member, position)?,
                Selection::InlineFragment(fragment) => {
                    let condition = fragment.type_condition.as_ref();
                    let inner = Member {
                        set: &fragment.selection_set,
                        condition: condition.map(|TypeCondition::On(name)| name.as_str()),
                        ..member
                    };
                    let conditions = level.conditions(&fragment.directives, !member.is_nested);
                    let directives = (!fragment.directives.is_empty()).then_some(conditions);
                    self.fragment(level, reading, condition, directives, inner, position)?;
                }
                Selection::FragmentSpread(spread) => {
                    for fragment in self.fragments.named(&spread.fragment_name) {
                        let TypeCondition::On(name) = &fragment.type_condition;
                        let inner = Member {
                            set: &fragment.selection_set,
                            condition: Some(name),
                            is_nested: false,
                            ..member
                        };
                        if member.condition == Some(name) && spread.directives.is_empty() {
                            // The planner puts the selections in its place.
                            self.spend_in(level, member, position.object, 1, false)?;
                            reading.push((inner, position));
                            continue;
                        }
                        let condition = Some(&fragment.type_condition);
                        let conditions = level.conditions(&spread.directives, false);
                        let directives = (!spread.directives.is_empty()).then_some(conditions);
                        self.fragment(level, reading, condition, directives, inner, position)?;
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
        position: Position,
    ) -> Result<(), DocumentRefusal> {
        level.keeps = true;
        let types = &self.expansion.types;
        let response_name = field.alias.as_ref().unwrap_or(&field.name).as_str();
        let is_typename = field.name == "__typename";
        let is_answered = if is_typename {
            member.is_root
        } else {
            field.name.starts_with("__")
        };
        let counted = member.counted && !is_answered;
        let leaf = counted && field.selection_set.items.is_empty();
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
            .chain((!is_copied).then_some((position.object, output)));
        let conditions = level.conditions(&field.directives, !member.is_nested);
        if is_typename && let Some(place) = position.place {
            level.inlined.remove(&place);
        }
        let mut arguments = Vec::new();
        if field.arguments.len() > 1 {
            arguments.extend(field.arguments.iter().map(|(name, _)| name.as_str()));
            if !member.is_nested {
                arguments.sort_unstable();
            }
        }
        for (object, expanded) in copies {
            // Each copy gets a fragment of its own.
            self.spend_in(
                level,
                member,
                object,
                size + u64::from(is_copied),
                is_copied,
            )?;
            let place = if is_copied {
                level.enter(member.copy, position.place, object, conditions)
            } else {
                position.place
            };
            let key = FieldKey {
                place,
                response_name,
                conditions,
                has_redundant_alias: member.is_nested && field.alias.as_ref() == Some(&field.name),
                arguments: arguments.clone(),
            };
            let merged = level.fields.entry(key).or_default();
            merged.name = &field.name;
            merged.counted |= counted;
            merged.leaf |= leaf;
            merged.selections += 1;
            if !field.selection_set.items.is_empty() {
                self.sets += 1;
                merged.sets.push(Member {
                    set: &field.selection_set,
                    copy: self.sets,
                    within: level.copies.get(&(member.copy, object)).copied(),
                    parent,
                    expanded,
                    counted,
                    is_root: false,
                    is_nested: true,
                    condition: None,
                    declared: definition_on(member.declared)
                        .and_then(|definition| definition.output),
                    flattened_again: member.flattened_again,
                    copied: member.copied,
                });
            }
        }
        Ok(())
    }

    /// Whether nothing but fragments is left in `set` on the type `parent`,
    /// and none of them has a condition that differs from the one of the same
    /// name in `around`. Hive then puts the conditions `around` on them.
    fn takes_conditions(
        &self,
        set: &'d SelectionSet<'static, String>,
        parent: usize,
        around: &[Condition<'d>],
    ) -> bool {
        let takes = |directives: &'d [Directive<'static, String>],
                     condition: Option<&TypeCondition<'static, String>>,
                     set: &'d SelectionSet<'static, String>| {
            let is_inlined = directives.is_empty()
                && condition.is_none_or(|TypeCondition::On(name)| {
                    self.expansion.indexes.get(name) == Some(&parent)
                });
            if is_inlined {
                return self.takes_conditions(set, parent, around);
            }
            conditions_of(directives).all(|own| {
                around
                    .iter()
                    .all(|around| around.name() != own.name() || *around == own)
            })
        };
        set.items.iter().all(|selection| match selection {
            Selection::Field(field) => is_dropped(&field.directives),
            Selection::InlineFragment(fragment) => {
                is_dropped(&fragment.directives)
                    || takes(
                        &fragment.directives,
                        fragment.type_condition.as_ref(),
                        &fragment.selection_set,
                    )
            }
            Selection::FragmentSpread(spread) => {
                is_dropped(&spread.directives)
                    || self
                        .fragments
                        .named(&spread.fragment_name)
                        .iter()
                        .all(|fragment| {
                            takes(
                                &spread.directives,
                                Some(&fragment.type_condition),
                                &fragment.selection_set,
                            )
                        })
            }
        })
    }

    /// Reads what is in a fragment. `conditions` are those of its directives,
    /// if it has any.
    fn fragment(
        &mut self,
        level: &mut Level<'d>,
        reading: &mut Vec<(Member<'d>, Position)>,
        condition: Option<&TypeCondition<'static, String>>,
        conditions: Option<usize>,
        member: Member<'d>,
        position: Position,
    ) -> Result<(), DocumentRefusal> {
        let object = position.object;
        let target = match condition {
            Some(TypeCondition::On(name)) => self.expansion.indexes.get(name).copied(),
            None => member.parent,
        };
        let own = conditions.unwrap_or_default();
        let on = |member: Member<'d>, parent| Member {
            parent,
            expanded: parent,
            ..member
        };
        let (Some(target), Some(parent)) = (target, member.parent) else {
            // Introspection. The planner leaves the fragments in there as they
            // are and merges only the fields.
            level.keeps = true;
            self.spend_in(level, member, object, 1, false)?;
            let inner = Position {
                place: Some(level.places.len()),
                ..position
            };
            level.places.push(Place {
                copy: member.copy,
                within: position.place,
                object: None,
                conditions: own,
            });
            *level.kept.entry(position.place).or_default() += 1;
            reading.push((on(member, target), inner));
            return Ok(());
        };
        let types = &self.expansion.types;
        let declared = member.declared;
        let is_declared = declared.is_some() && (condition.is_none() || declared == Some(target));
        let on_interface = declared.is_some_and(|declared| types[declared].is_abstract);
        if is_declared && on_interface && conditions.is_none() {
            self.spend_in(level, member, object, 1, false)?;
            reading.push((member, position));
            return Ok(());
        }
        let member = if own == 0 {
            member
        } else {
            let again = condition.is_none() && (types[parent].is_abstract || on_interface);
            Member {
                flattened_again: member.flattened_again + u64::from(again),
                copied: member.copied + member.flattened_again + 1,
                ..member
            }
        };
        // Fields on the type the set already has are not narrowed.
        let narrowed = |copy| {
            if member.expanded == Some(copy) {
                object
            } else {
                Some(copy)
            }
        };
        // Flattening a second time inlines fragments on the object type.
        let is_own = |object: Option<usize>| {
            object.is_none() && (declared.is_none() || member.parent != member.expanded)
        };
        if target == parent && conditions.is_none() {
            self.spend_in(level, member, object, 1, false)?;
            let inner = if position.joins.is_some_and(|joins| joins.flattened) {
                position
            } else {
                level.enter_at(member.copy, position, object, 0, false)
            };
            self.count_wrappers(level, member, position, inner)?;
            let member = Member {
                declared: declared.and(Some(target)),
                ..member
            };
            reading.push((member, inner));
        } else if target == parent && condition.is_some() {
            let flattened = self.takes_conditions(member.set, target, level.condition_list(own));
            level.keeps |= !flattened;
            self.spend_in(level, member, object, 1, true)?;
            let mut inner = level.enter_at(member.copy, position, object, own, false);
            self.count_wrappers(level, member, position, inner)?;
            if flattened {
                inner.joins = level.join(position, own, true);
            }
            let member = Member {
                declared: declared.and(Some(target)),
                ..on(member, Some(target))
            };
            reading.push((member, inner));
        } else if types[target].is_abstract {
            for copy in self.expansion.common_objects(target, parent) {
                let object = narrowed(copy);
                self.spend_in(level, member, object, 1, true)?;
                let mut inner = level.enter_at(member.copy, position, object, own, is_own(object));
                self.count_wrappers(level, member, position, inner)?;
                if position.joins.is_none() || (on_interface && !is_declared) {
                    inner.joins = level.join(position, own, false);
                }
                let member = Member {
                    declared: match declared {
                        None => condition.is_none().then_some(target),
                        Some(_) if is_declared => declared,
                        Some(_) => Some(copy),
                    },
                    ..on(member, Some(copy))
                };
                reading.push((member, inner));
            }
        } else if target == parent || types[parent].is_abstract {
            let object = narrowed(target);
            let flattened = target == parent
                && conditions.is_some()
                && self.takes_conditions(member.set, target, level.condition_list(own));
            level.keeps |= object.is_some() || (conditions.is_some() && !flattened);
            self.spend_in(level, member, object, 1, true)?;
            let mut inner = level.enter_at(member.copy, position, object, own, is_own(object));
            self.count_wrappers(level, member, position, inner)?;
            if flattened || (on_interface && condition.is_none()) {
                inner.joins = level.join(position, own, flattened);
            }
            let member = Member {
                declared: if is_declared {
                    declared
                } else {
                    declared.and(Some(target))
                },
                ..on(member, Some(target))
            };
            reading.push((member, inner));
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
        executor::{
            introspection::partition::partition_operation, projection::plan::ProjectionPlan,
        },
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
            .map(|expanded| (expanded.size, expanded.fields))
    }

    fn normalized_cost(graph: &ActiveGraph, query: &str) -> u64 {
        normalize_operation(graph.hive.planner.supergraph(), &document(query), None)
            .unwrap()
            .operation
            .selection_set
            .cost()
    }

    /// The cost that the field limit applies to.
    fn planned_cost(graph: &ActiveGraph, query: &str) -> u64 {
        let normalized =
            normalize_operation(graph.hive.planner.supergraph(), &document(query), None).unwrap();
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

    /// Object types that return a narrower type for a field of an interface.
    const NARROWED: &str = r#"
        extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key"])
        type Query { item: Item, named: Named }
        interface Item { id: ID!, title(a: Int, b: Int): String, related: Item }
        interface Named { id: ID!, title(a: Int, b: Int): String, related: Item }
        type Book implements Item & Named @key(fields: "id") { id: ID!, title(a: Int, b: Int): String, related: Book }
        type Film implements Item & Named @key(fields: "id") { id: ID!, title(a: Int, b: Int): String, related: Item }
        type Song implements Item & Named @key(fields: "id") { id: ID!, title(a: Int, b: Int): String, related: Song }
    "#;

    #[test]
    fn fields_count_once_for_each_copy_that_stays() {
        for sdls in [[LIBRARY, RATINGS], [NARROWED, RATINGS]] {
            let graph = graph(&sdls);
            for query in [
                "{ item { ... on Named { related { title } } } item { ... on Named { related { title } } } }",
                "{ item { ...A ...A } } fragment A on Named { related { ... on Named { related { id } } } }",
                "{ item { related { related { id } } related { related { id } } related { title } } }",
                "{ item { ... on Book { related { related { title } related { title } } } } }",
                "{ item { ... on Film { related { related { title } related { title } } } } }",
                "{ named { ... on Item { title related { id } } } named { related { title } } }",
                "{ item { related { related { id @skip(if: true) } } } }",
                "{ item { related { ... on Named { id @skip(if: true) } } } }",
                "{ item { related { ... on Book { id @skip(if: true) } } related { id } } }",
            ] {
                let (_, fields) = check(&graph, query, None, usize::MAX).unwrap();
                assert_eq!(fields as u64 + 1, planned_cost(&graph, query), "{query}");
            }
            let repeated = format!(
                "{{ item {{ {} }} }} \
                 fragment A on Named {{ related {{ ... on Named {{ related {{ id }} }} }} }}",
                "...A ".repeat(200)
            );
            assert!(planned_cost(&graph, &repeated) > 500);
            assert_eq!(
                check(&graph, &repeated, None, 500),
                Err(DocumentRefusal::Fields)
            );
        }
    }

    #[test]
    fn selections_that_stay_apart_count_as_fields() {
        for sdls in [[LIBRARY, RATINGS], [NARROWED, RATINGS]] {
            let graph = graph(&sdls);
            for selected in [
                // Conditions that differ, also only in their order.
                "{ item { ... on Named @include(if: $v) { id ... on Item @skip(if: $v) { title } } } }",
                "{ item { ... on Named @include(if: $v) { ... on Item @include(if: $w) { id } } } }",
                "{ item { ... on Book @include(if: $v) { id } ... on Book @include(if: $w) { id } } }",
                "{ item { related { id @include(if: $v) id @include(if: true) id } } }",
                "{ item { related { id @include(if: $v) @skip(if: $w) id @skip(if: $w) @include(if: $v) } } }",
                "{ item { id @include(if: $v) @skip(if: $w) id @skip(if: $w) @include(if: $v) } }",
                // Conditions on a fragment without a type.
                "{ item { ... @include(if: $v) { ...A } } } fragment A on Named { ... @skip(if: false) { __typename } }",
                "{ item { ... @include(if: $v) { ... @include(if: $w) { ... @skip(if: $w) { id } } } } }",
                "{ item { ... on Item { ... @skip(if: $v) { related { ... on Item { __typename } } } } } }",
                "{ item { ... @include(if: $v) { related { ... @include(if: $v) { ... on Named @skip(if: $w) { id } } } } } }",
                "{ item { ... @include(if: $v) { related { ... on Item @include(if: $v) { ... @skip(if: $w) { id } } } } } }",
                "{ item { ... @include(if: $v) { related { ...B ... on Named { ...B } } } } } fragment B on Book { ... @skip(if: $w) { id } }",
                // Conditions that move to the fragments below them.
                "{ item { ... on Item @include(if: $v) { ... on Named { id } } } }",
                "{ item { ... on Item @include(if: $v) { ... on Item { ... on Book @skip(if: $w) { id } } } } }",
                "{ item { ... on Item @include(if: $v) { ...B } } } fragment B on Item { ... on Book { id } }",
                "{ item { ... on Item @include(if: $v) { ... on Book { id } id } } }",
                "{ item { ... on Item @include(if: $v) { ... on Book @include(if: $w) { id } ... on Film { id } } } }",
                "{ item { ... on Item @include(if: $v) { id @skip(if: true) } } }",
                // Fragments that select the type name.
                "{ item { related { ... on Book { __typename } } } item { related { ... on Book { __typename } } } }",
                "{ item { related { ... on Named { ... { __typename id } ... on Item { __typename } } } } }",
                // Aliases that repeat the name.
                "{ item { id id: id related { id id: id } } }",
            ] {
                let query = format!("query($v: Boolean!, $w: Boolean!) {selected}");
                let (_, fields) = check(&graph, &query, None, usize::MAX).unwrap();
                assert_eq!(fields as u64 + 1, planned_cost(&graph, &query), "{query}");
            }
        }
        let graph = graph(&[NARROWED, RATINGS]);
        for query in [
            "{ item { related { title(a: 1, b: 2) title(b: 2, a: 1) } } }",
            "{ item { title(a: 1, b: 2) title(b: 2, a: 1) } }",
        ] {
            let (_, fields) = check(&graph, query, None, usize::MAX).unwrap();
            assert_eq!(fields as u64 + 1, planned_cost(&graph, query), "{query}");
        }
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

    /// Two subgraphs that define `Item` with this many object types, so each
    /// field on it is copied for each of them.
    fn copying_graph(types: usize) -> Arc<ActiveGraph> {
        let objects = |fields: &str| {
            (0..types)
                .map(|index| {
                    format!(
                        "type Object{index} implements Item @key(fields: \"id\") \
                         {{ id: ID! {fields} }} "
                    )
                })
                .collect::<String>()
        };
        let link = "extend schema @link(url: \"https://specs.apollo.dev/federation/v2.7\", \
                    import: [\"@key\"]) ";
        let items = format!(
            "{link} type Query {{ item: Item }} interface Item {{ id: ID! related: Item }} {}",
            objects("related: Item")
        );
        let ratings = format!(
            "{link} interface Item {{ id: ID! rating: Int }} {}",
            objects("rating: Int")
        );
        graph(&[&items, &ratings])
    }

    /// An operation with `levels` fields inside each other, conditional
    /// fragments around all of it and around each level. Nothing is left in
    /// the innermost fragment, so no field counts.
    fn copying_query(levels: usize, around: usize, each_level: usize) -> String {
        let conditional = |count: usize, inner: String| {
            (0..count).fold(inner, |inner, index| {
                format!("{{ ... @include(if: $v{index}) {inner} }}")
            })
        };
        let inner = "{ ... on Object0 { id @skip(if: true) } }".to_owned();
        let item = (0..levels).fold(inner, |inner, _| {
            conditional(each_level, format!("{{ related {inner} }}"))
        });
        let variables = (0..around.max(each_level).max(1))
            .map(|index| format!("$v{index}: Boolean! "))
            .collect::<String>();
        let selected = conditional(around, format!("{{ item {item} }}"));
        format!("query({variables}) {selected}")
    }

    #[test]
    fn size_limit_covers_comparing_copies() {
        let check = |types, max_fields, query: &str| {
            let limits = crate::RequestLimits::new().with_max_fields(max_fields);
            let graph = copying_graph(types);
            DocumentLimits::new(&limits)
                .expand(&document(query), None, Some(&graph.document_schema))
                .map(drop)
        };
        for (types, levels, around, each_level, max_fields, expected) in [
            (3, 7, 0, 0, 500, Ok(())),
            (3, 8, 0, 0, 500, Err(DocumentRefusal::ExpandedSize)),
            (5, 4, 10, 0, 500, Ok(())),
            (5, 4, 0, 2, 500, Ok(())),
            // Conditions around the copies take longer to compare.
            (5, 5, 0, 0, 500, Ok(())),
            (5, 5, 2, 0, 500, Err(DocumentRefusal::ExpandedSize)),
            (5, 5, 0, 2, 500, Err(DocumentRefusal::ExpandedSize)),
            // The limit follows the configured fields.
            (5, 5, 2, 0, 2_000, Ok(())),
            (5, 5, 10, 0, 2_000, Err(DocumentRefusal::ExpandedSize)),
        ] {
            assert_eq!(
                check(
                    types,
                    max_fields,
                    &copying_query(levels, around, each_level)
                ),
                expected,
                "{types} {levels} {around} {each_level} {max_fields}"
            );
        }
    }

    /// The comparisons that Hive makes between the copies of fields in
    /// `selections`, in the steps of [`comparing`].
    fn add_copies(
        selections: &hive_router::query_planner::ast::selection_set::SelectionSet,
        path: &[String],
        steps: u64,
        copies: &mut HashMap<Vec<String>, Vec<u64>>,
    ) {
        use hive_router::query_planner::ast::selection_item::SelectionItem;
        let around = |skip: &Option<String>, include: &Option<String>| {
            STEPS_PER_CONDITION * u64::from(skip.is_some() || include.is_some())
        };
        for item in &selections.items {
            match item {
                SelectionItem::Field(field) => {
                    let path = [path, &[field.selection_identifier().to_string()]].concat();
                    let steps = steps + around(&field.skip_if, &field.include_if);
                    copies.entry(path.clone()).or_default().push(steps);
                    add_copies(&field.selections, &path, steps, copies);
                }
                SelectionItem::InlineFragment(fragment) => {
                    let steps = steps + 1 + around(&fragment.skip_if, &fragment.include_if);
                    add_copies(&fragment.selections, path, steps, copies);
                }
                SelectionItem::FragmentSpread(_) => unreachable!("normalization inlines them"),
            }
        }
    }

    #[test]
    fn comparing_copies_is_not_underestimated() {
        let limits = DocumentLimits::new(&crate::RequestLimits::new().with_max_fields(100_000));
        for (types, levels) in [(1, 6), (2, 6), (3, 4), (5, 3)] {
            let graph = copying_graph(types);
            for (around, each_level) in [(0, 0), (1, 0), (6, 0), (0, 1), (0, 3), (2, 2)] {
                let query = copying_query(levels, around, each_level);
                let expansion = limits
                    .expand(&document(&query), None, Some(&graph.document_schema))
                    .unwrap();
                let estimated = expansion.selected.unwrap().copy_steps;
                let normalized =
                    normalize_operation(graph.hive.planner.supergraph(), &document(&query), None)
                        .unwrap();
                let mut copies = HashMap::new();
                add_copies(&normalized.operation.selection_set, &[], 0, &mut copies);
                let compared = copies
                    .values()
                    .flat_map(|copies| {
                        let before = |(before, steps): (usize, &u64)| before as u64 * steps;
                        copies.iter().enumerate().map(before)
                    })
                    .sum::<u64>();
                assert!(compared <= estimated, "{compared} > {estimated}: {query}");
            }
        }
    }

    fn expanded(graph: &ActiveGraph, query: &str) -> Result<Expanded, DocumentRefusal> {
        DocumentLimits::default()
            .expand(&document(query), None, Some(&graph.document_schema))
            .map(|expansion| expansion.selected.unwrap_or_default())
    }

    /// Fragments without a type in each other, each with a condition of its own,
    /// around `selected`. The parser nests less than this, so every 30th goes on
    /// in a fragment definition.
    fn nested_query(nested: usize, selected: &str) -> String {
        let variables = (0..nested)
            .map(|index| format!("$v{index}: Boolean! "))
            .collect::<String>();
        let mut query = format!("query({variables}) {{ item {{ ...F0 }} }} ");
        for part in 0..nested.div_ceil(30) {
            let conditions = part * 30..nested.min((part + 1) * 30);
            let ends = " }".repeat(conditions.len() + 1);
            let next = if conditions.end == nested {
                selected.to_owned()
            } else {
                format!("...F{}", part + 1)
            };
            let fragments = conditions
                .map(|index| format!("... @include(if: $v{index}) {{ "))
                .collect::<String>();
            query += &format!("fragment F{part} on Item {{ {fragments}{next}{ends} ");
        }
        query
    }

    #[test]
    fn size_limit_covers_conditional_fragments_in_each_other() {
        let refused = Some(DocumentRefusal::ExpandedSize);
        let graph = copying_graph(4);
        for (nested, fields, expected) in [
            (1, 5_000, None),
            (5, 1_000, None),
            (20, 100, None),
            (60, 1, None),
            (20, 2_000, refused),
            (90, 1_000, refused),
        ] {
            let query = nested_query(nested, &"id ".repeat(fields));
            let result = expanded(&graph, &query).err();
            assert_eq!(result, expected, "{nested} {fields}");
        }
        let fields = "id ".repeat(1_000);
        // Side by side, they do not copy each other.
        let apart = format!("... @include(if: $v) {{ {} }} ", "id ".repeat(30)).repeat(90);
        let apart = format!("query($v: Boolean!) {{ item {{ {apart} }} }}");
        assert_eq!(expanded(&graph, &apart).err(), None);
        // With the type of the field, they are not flattened again for each
        // object type.
        let typed = nested_query(90, &fields).replace("... @", "... on Item @");
        assert_eq!(expanded(&graph, &typed).err(), None);
    }

    /// The fragments left after the planner flattened the ones in `query`.
    fn flattened_fragments(graph: &ActiveGraph, query: &str) -> u64 {
        use hive_router::query_planner::ast::normalization::{
            context::NormalizationContext,
            pipeline::{drop_fragment_definitions, flatten_fragments, inline_fragment_spreads},
        };
        let supergraph: &SupergraphState = graph.hive.planner.supergraph();
        let mut document = document(query);
        let mut context = NormalizationContext {
            supergraph,
            operation_name: None,
            document: &mut document,
            root_types: supergraph.into(),
            subgraph_name: None,
        };
        inline_fragment_spreads(&mut context).unwrap();
        drop_fragment_definitions(&mut context).unwrap();
        flatten_fragments(&mut context).unwrap();
        fn count(set: &SelectionSet<'static, String>) -> u64 {
            let count = |selection: &Selection<'static, String>| match selection {
                Selection::Field(field) => count(&field.selection_set),
                Selection::InlineFragment(fragment) => 1 + count(&fragment.selection_set),
                Selection::FragmentSpread(_) => unreachable!("already inlined"),
            };
            set.items.iter().map(count).sum()
        }
        match &document.definitions[0] {
            hive_router::graphql_tools::parser::query::Definition::Operation(operation) => {
                count(selection_set(operation))
            }
            _ => unreachable!("fragment definitions were dropped"),
        }
    }

    #[test]
    fn size_covers_the_fragments_around_each_joined_one() {
        let graph = copying_graph(3);
        for nested in [1, 5, 20, 40] {
            // Each level has fragments of its own next to the nested one.
            let mut query = nested_query(nested, "id");
            let level = ") { ... on Object0 { id } ... on Object1 { id } ... on Object2 { id } ";
            query = query.replace(") { ... @", &format!("{level}... @"));
            let size = expanded(&graph, &query).unwrap().size;
            let fragments = flattened_fragments(&graph, &query);
            assert!(fragments <= size, "{nested}: {fragments} > {size}");
        }
    }

    #[test]
    fn steps_count_each_part_of_a_comparison() {
        let graph = copying_graph(2);
        let steps = |query: &str| expanded(&graph, query).unwrap().copy_steps;
        // Around one copy of `id` below `item`: what is recorded for both
        // fields, and their place in the plan of the response, where
        // `item` has two object types.
        let planned = 2 * 40 + 2 * 100;
        // Both object types are listed for `item` and for each field in it.
        let listed = |fields: u64| 2 * 8 * (fields + 1);
        assert_eq!(steps("{ item { id } }"), 32 + 32 * 2 + planned + listed(1));
        // A fragment around `id`, and the planner lists both object types for it.
        assert_eq!(
            steps("{ item { ... on Object0 { id } } }"),
            32 + 32 * 2 + (32 + 1) + planned + 2 * 12 + listed(0)
        );
        // One condition around both.
        assert_eq!(
            steps("query($v: Boolean!) { item @include(if: $v) { id } }"),
            32 * (10 + 1) + 32 * (10 + 2) + 10 + 10 + planned + listed(1)
        );
        // Sixteen bytes of its name take one more step.
        let name = "v".repeat(32);
        assert_eq!(
            steps(&format!(
                "query(${name}: Boolean!) {{ item @include(if: ${name}) {{ id }} }}"
            )),
            32 * (12 + 1) + 32 * (12 + 2) + 12 + 12 + planned + listed(1)
        );
        // Two copies of `id`, in either order. The second one is compared with
        // the first one, and merging it in the plan reads the field again.
        let copies = steps("query($v: Boolean!) { item { id id @include(if: $v) } }");
        let recorded = 32 + 32 * 2 + 32 * (10 + 2);
        let planned = 3 * 40 + 2 * 100 + 10 + 8;
        let compared = copies - recorded - planned - listed(2);
        assert!([1, 10 + 1].contains(&compared), "{compared}");
    }

    /// The fields of the plan that Hive shapes the response with.
    fn planned_fields(graph: &ActiveGraph, query: &str) -> usize {
        let normalized =
            normalize_operation(graph.hive.planner.supergraph(), &document(query), None).unwrap();
        let (_, plan) = ProjectionPlan::from_operation(&normalized.operation, &graph.hive.metadata);
        let is_field = |line: &&str| {
            let line = line.trim();
            line.ends_with(": {")
        };
        plan.to_string().lines().filter(is_field).count()
    }

    /// Selects `link` for every object type and for the first one, at each of
    /// `levels`.
    fn overlapping_query(levels: usize) -> String {
        let selected = (0..levels).fold("name".to_owned(), |inner, _| {
            format!("related {{ {inner} }} ... on Book {{ related {{ name }} }}")
        });
        format!("{{ named {{ {selected} }} }}")
    }

    #[test]
    fn response_fields_match_the_plan() {
        // Nothing here is copied before the response is planned.
        let graph = graph(&[r#"
            type Query { named: Named, item: Item, found: Found }
            interface Named { name: String, related: Named }
            interface Item { id: ID!, related: Named }
            union Found = Book | Film
            type Book implements Item & Named { id: ID!, name: String, related: Named, pages: Int }
            type Film implements Item & Named { id: ID!, name: String, related: Film }
            type Person implements Named { name: String, related: Named }
        "#]);
        for query in [
            "{ named { name } }",
            "{ named { name ... on Book { name pages } ... on Film { id } } }",
            "{ named { related { name } ... on Book { related { name } } } }",
            "{ named { related { name ... on Film { name } } ... on Film { related { id } } } }",
            "{ found { ... on Book { related { name } } ... on Film { related { name } } } }",
            "{ item { id related { name ... on Film { name id } } } }",
            &overlapping_query(2),
            &overlapping_query(6),
        ] {
            let (counted, planned) = (
                expanded(&graph, query).unwrap().planned,
                planned_fields(&graph, query),
            );
            assert!(planned <= counted, "{planned} > {counted}: {query}");
            assert!(counted <= planned * 2, "{counted} > {planned} * 2: {query}");
        }
        let refused = Some(DocumentRefusal::ExpandedSize);
        assert_eq!(expanded(&graph, &overlapping_query(18)).err(), refused);
    }

    #[test]
    fn size_limit_covers_fragments_in_introspection() {
        let graph = graph(&[LIBRARY]);
        let query = |copies: usize| {
            let types = "ofType { ... on __Type { name } } ".repeat(100);
            format!(
                "{{ __schema {{ queryType {{ {} }} }} }} fragment F on __Type {{ {types} }}",
                "...F ".repeat(copies)
            )
        };
        // Each is merged into one field, whose conditions Hive follows by recursion.
        assert!(expanded(&graph, &query(10)).is_ok());
        assert_eq!(
            expanded(&graph, &query(11)).err(),
            Some(DocumentRefusal::ExpandedSize)
        );
        // Fields that the planner merges before do not count.
        let repeated = format!("{{ item {{ {} }} }}", "... on Item { id } ".repeat(600));
        let twice = format!(
            "{{ item {{ ...F ...F }} }} fragment F on Item {{ {} }}",
            "... on Item { id } ".repeat(600)
        );
        for query in [repeated, twice] {
            assert_eq!(expanded(&copying_graph(2), &query).err(), None);
        }
    }

    /// Planning lists the object types of an interface for each copy of a field.
    #[test]
    fn size_limit_covers_object_types_of_repeated_fields() {
        let query = |copies: usize| {
            // Nothing is left in the innermost fragment, so few fields count.
            let nothing = "... on Object0 { ... on Item { ... on Object1 { id } } }".to_owned();
            let related = (0..15).fold(nothing, |inner, _| {
                format!("... on Object0 {{ related {{ {inner} }} }}")
            });
            let item = format!("... on Object0 {{ related {{ {related} }} }} ");
            format!(
                "{{ item {{ {} }} }} fragment F on Item {{ {item} }}",
                "...F ".repeat(copies)
            )
        };
        for (types, copies, expected) in [
            (2, 300, None),
            (150, 10, None),
            (150, 300, Some(DocumentRefusal::ExpandedSize)),
        ] {
            let result = expanded(&copying_graph(types), &query(copies)).err();
            assert_eq!(result, expected, "{types} {copies}");
        }
    }

    #[test]
    fn size_limit_covers_copies_of_mutation_fields() {
        let graph = graph(&[r#"
            type Query { one: One }
            type Mutation { one: One, two: One }
            type One { id: ID!, one: One }
        "#]);
        let query = |fields: usize, between: &str| {
            let variables = (0..fields)
                .map(|index| format!("$v{index}: Boolean! "))
                .collect::<String>();
            let selected = (0..fields)
                .map(|index| format!("one @include(if: $v{index}) {{ ...F }} {between} "))
                .collect::<String>();
            let below = "one { ".repeat(8);
            let end = "} ".repeat(8);
            format!(
                "mutation({variables}) {{ {selected} }} fragment F on One {{ {below} id {end} }}"
            )
        };
        // As a query, or with few of them, there are not many copies.
        let as_query = query(44, "").replacen("mutation", "query", 1);
        assert!(expanded(&graph, &as_query).is_ok());
        assert!(expanded(&graph, &query(10, "two { id }")).is_ok());
        assert_eq!(
            expanded(&graph, &query(44, "two { id }")).err(),
            Some(DocumentRefusal::ExpandedSize)
        );
    }

    #[test]
    fn merged_and_dropped_selections_do_not_count_as_fields() {
        let graph = graph(&[LIBRARY, RATINGS]);
        for (query, expected) in [
            ("{ item { id id } item { id } }", 2),
            ("{ ...A ...A } fragment A on Query { item { id } }", 2),
            // Copies on one object type merge, and each fragment counts.
            ("{ item { ... on Book { name } ... on Named { name } } }", 5),
            // A field counts only if a selection below it is left, which the
            // planner adds where the set is empty.
            ("{ item { id @skip(if: true) other: id } }", 2),
            (
                "{ item { related { ... on Book { id @skip(if: true) } } } }",
                0,
            ),
            (
                "{ item { id @skip(if: true) ... @include(if: false) { id } } }",
                2,
            ),
            (
                "{ item { __typename } items @include(if: false) { related { id } } }",
                2,
            ),
            (
                "{ item { ...A @skip(if: true) id } } fragment A on Item { related { title } }",
                2,
            ),
            ("{ item { ... on Book { id @skip(if: false) } } }", 3),
            (
                "{ __typename ... on Query { __typename } item { __typename } __schema { types { name } } }",
                2,
            ),
        ] {
            let (size, fields) = check(&graph, query, None, usize::MAX).unwrap();
            assert_eq!(fields, expected, "{query}");
            // The planner also counts the operation itself.
            assert_eq!(fields as u64 + 1, planned_cost(&graph, query), "{query}");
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
        for count in [249, 250, 251] {
            let fields = (0..count)
                .map(|index| format!("a{index}: __typename b{index}: item {{ __typename }}"))
                .collect::<Vec<_>>();
            let query = format!("{{ {} }}", fields.join(" "));
            assert_eq!(
                check(&graph, &query, None, 500).is_ok(),
                planned_cost(&graph, &query) <= 500,
                "{count}"
            );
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
