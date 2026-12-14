//! What an operation becomes when Hive normalizes it against the schema.
//!
//! Normalization rewrites a fragment on an interface or union into one copy
//! for each possible object type, and does the same for a field on an
//! interface whose object types resolve it differently. Copies nest, and equal
//! selections are then merged. This module finds how large the operation gets
//! on the way and how many fields are left, without building it.

use std::collections::{BTreeSet, HashMap, HashSet};

use hive_router::graphql_tools::parser::query::{
    Directive, Field, OperationDefinition, Selection, SelectionSet, TypeCondition, Value,
};
use hive_router::query_planner::state::supergraph_state::{
    SupergraphDefinition, SupergraphInterfaceType, SupergraphObjectType, SupergraphState,
};

use crate::document_limits::{DocumentRefusal, Fragments, field_size, is_dropped, selection_set};
use crate::flattening::flattening_work;

/// The parts of one supergraph that decide how far an operation expands.
pub(crate) struct TypeExpansion {
    pub(crate) indexes: HashMap<String, usize>,
    pub(crate) types: Vec<ExpandedType>,
    query: Option<usize>,
    mutation: Option<usize>,
    subscription: Option<usize>,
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
    /// `allowed`, the `steps` that may be taken to flatten its fragments and to
    /// plan its response, the memory for both, and the configured field limit.
    /// The other limits on the document must hold already. Returns the size and
    /// the number of fields.
    ///
    /// The field limit applies to the cost of the normalized operation, which
    /// is more than the number of fields found here. A refusal here only comes
    /// earlier than the one after normalization.
    pub(crate) fn check(
        &self,
        operation: &OperationDefinition<'static, String>,
        fragments: &Fragments<'_>,
        allowed: u64,
        steps: u64,
        max_fields: usize,
    ) -> Result<(u64, usize), DocumentRefusal> {
        let (mut walk, root) = self.walk(operation, fragments, allowed, max_fields)?;
        walk.steps = steps;
        if let Some(root) = root {
            let set = selection_set(operation);
            let flattening = flattening_work(self, fragments, set, root);
            walk.spend_steps(flattening.steps)?;
            // Freed before Hive plans the response.
            if flattening.bytes > MAX_PLANNED_BYTES {
                return Err(DocumentRefusal::ExpandedSize);
            }
        }
        walk.plan_response(root)?;
        Ok((allowed - walk.remaining, walk.fields))
    }

    /// Reads the operation within the `allowed` size, and returns the type of
    /// its root.
    fn walk<'d>(
        &'d self,
        operation: &'d OperationDefinition<'static, String>,
        fragments: &'d Fragments<'d>,
        allowed: u64,
        max_fields: usize,
    ) -> Result<(Walk<'d>, Option<usize>), DocumentRefusal> {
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
            steps: 0,
            bytes: MAX_PLANNED_BYTES,
            selected: Vec::new(),
            roots: Vec::new(),
        };
        walk.check(selection_set(operation), root)?;
        if walk.merging() > allowed.saturating_mul(MERGING_PER_UNIT) {
            return Err(DocumentRefusal::ExpandedSize);
        }
        Ok((walk, root))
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

/// Steps that adding a selected field to the plan of the response takes.
const STEPS_PER_PLANNED: u64 = 40;

/// Steps that reading a field of that plan again takes, after another one was
/// merged into one around it.
const STEPS_PER_READ: u64 = 8;

/// Steps that each object type of a place takes whenever the planner lists them
/// or adds a field that returns them.
const STEPS_PER_OBJECT: u64 = 100;

/// How often the plan that shapes the response may merge one field in one
/// place. Hive joins the conditions of each into one nested condition, whose
/// depth this bounds.
const MAX_MERGED: u64 = 1_000;

/// Memory in bytes that flattening the fragments may take, and that planning the
/// response may take after it. It does not grow with `max_fields`.
const MAX_PLANNED_BYTES: u64 = 250_000_000;

/// Bytes that a field of the response plan takes each time Hive writes it. Hive
/// keeps every earlier version until the plan is complete.
const BYTES_PER_FIELD: u64 = 120;

/// How often Hive writes a field, with room for lists that grow: in the list of
/// its name, in that of its selection set and in the plan it returns, and once
/// more for an object type it is copied for.
const WRITES_PER_PLANNED: u64 = 5;

/// Bytes for a condition of a field each time Hive rewrites them: two operands
/// for each that is joined.
const BYTES_PER_CONDITION: u64 = 48;

/// How often Hive rewrites the conditions of a selected field while it reads
/// the operation.
const REWRITES_PER_SELECTED: u64 = 3;

/// Conditions that Hive adds to those of a field itself: the types around it,
/// the types it returns and its enum values.
const ADDED_CONDITIONS: u64 = 3;

/// Bytes for an object type in a list, with room for lists that grow.
const BYTES_PER_OBJECT: u64 = 32;

/// What the fragments around a field narrow its selection set to.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Scope {
    /// There is no fragment around it, or around any field above.
    Everything,
    /// A fragment on the type of the selection set, kept for its conditions, or
    /// none directly around it but one further out. Hive keeps this apart from
    /// `Everything`.
    SameType,
    Object(usize),
}

/// A field of the normalized operation, as the response plan reads it.
struct Selected<'d> {
    name: &'d str,
    response_name: &'d str,
    /// The type of the outermost fragment around it, up to the field above.
    scope: Scope,
    /// Fragments around it, up to the field above.
    fragments: u64,
    /// Conditions that its own is joined from, with those of everything around
    /// it.
    conditions: u64,
    /// The `@skip` and `@include` conditions among them. What is below the field
    /// has them too.
    inherited: u64,
    /// Indexes in [`Walk::selected`].
    fields: Vec<usize>,
}

/// A field of the response plan.
struct Planned {
    above: Option<usize>,
    /// Selected fields that were merged into it.
    merged: u64,
    /// Steps to merge the selection set below it once, without what is below
    /// that.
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
    /// Whether its fields count towards the field limit. Introspection does
    /// not.
    counted: bool,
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
}

/// A constant or variable condition of `@skip` or `@include`.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Condition<'d> {
    Constant(&'d str, bool),
    Variable(&'d str, &'d str),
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

/// The selection sets below one merged field, with its indexes in
/// [`Walk::parents`] and [`Walk::selected`].
type Pending<'d> = (Option<usize>, Option<usize>, Vec<Member<'d>>);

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
    /// Places by index in `joined` and the conditions of what is in there.
    joined_places: HashMap<(usize, usize), Option<usize>>,
    /// Fragments on the type of the selection set itself. The planner inlines
    /// them unless they select `__typename`.
    inlined: HashSet<usize>,
    /// Indexes in [`Walk::copies`] by copy and object type.
    copies: HashMap<(usize, Option<usize>), usize>,
    /// Whether the planner may keep a selection. It keeps some fragments even
    /// if nothing is left in them.
    keeps: bool,
}

impl<'d> Level<'d> {
    /// The index of the conditions of a selection. Others than `@skip` and
    /// `@include` are left out.
    fn conditions(&mut self, directives: &'d [Directive<'static, String>], sort: bool) -> usize {
        let mut conditions = directives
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
    fn join(&mut self, position: Position, conditions: usize) -> Option<Joins> {
        let around = position.joins;
        self.joined
            .push((conditions, around.map(|joins| joins.joined)));
        Some(Joins {
            around: around.map_or(position.place, |joins| joins.around),
            joined: self.joined.len() - 1,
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
        let key = (joins.joined, conditions);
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
                            around: joins.around,
                            joined: outside,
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
    sets: usize,
    fields: usize,
    max_fields: usize,
    /// Steps that are left to flatten fragments and to plan the response.
    steps: u64,
    /// Bytes that are left to plan the response.
    bytes: u64,
    selected: Vec<Selected<'d>>,
    /// Indexes in `selected` of the root fields.
    roots: Vec<usize>,
}

impl<'d> Walk<'d> {
    fn spend(&mut self, size: u64) -> Result<(), DocumentRefusal> {
        self.remaining = self
            .remaining
            .checked_sub(size)
            .ok_or(DocumentRefusal::ExpandedSize)?;
        Ok(())
    }

    /// Takes steps to flatten fragments or to plan the response.
    fn spend_steps(&mut self, steps: u64) -> Result<(), DocumentRefusal> {
        self.steps = self
            .steps
            .checked_sub(steps)
            .ok_or(DocumentRefusal::ExpandedSize)?;
        Ok(())
    }

    /// Takes memory to plan the response.
    fn spend_bytes(&mut self, bytes: u64) -> Result<(), DocumentRefusal> {
        self.bytes = self
            .bytes
            .checked_sub(bytes)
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

    /// Counts the fields of the plan that shapes the response. Where a field is
    /// selected both for every object type and for some of them, the plan gets a
    /// copy of it, and of everything below it, for each object type. Such copies
    /// nest. Each time a field is merged into another, Hive reads the result
    /// again. Returns the number of fields.
    ///
    /// The steps bound the time. The memory is counted on its own, because a
    /// condition takes more of it than its share of the time: Hive writes the
    /// conditions around a field again for each copy of the field, and frees
    /// nothing before the plan is complete.
    fn plan_response(&mut self, root: Option<usize>) -> Result<usize, DocumentRefusal> {
        let types = &self.expansion.types;
        let selected = std::mem::take(&mut self.selected);
        for field in &selected {
            // It moves to the list of each fragment around it.
            self.spend_bytes(
                (field.fragments + 1).saturating_mul(2 * BYTES_PER_FIELD)
                    + field.conditions * REWRITES_PER_SELECTED * BYTES_PER_CONDITION,
            )?;
        }
        let mut planned = Vec::<Planned>::new();
        let mut pending = vec![(None, std::mem::take(&mut self.roots), root)];
        while let Some((above, fields, of_type)) = pending.pop() {
            let objects = of_type.map_or(&[][..], |of_type| &types[of_type].objects);
            let listing = objects.len() as u64 * STEPS_PER_OBJECT;
            let mut names = HashMap::<&str, Vec<usize>>::new();
            for field in fields {
                let name = selected[field].response_name;
                names.entry(name).or_default().push(field);
            }
            for fields in names.into_values() {
                let mut scopes = HashMap::<_, Vec<usize>>::new();
                for &field in &fields {
                    scopes.entry(selected[field].scope).or_default().push(field);
                }
                let are_apart = |scope: &Scope| matches!(scope, Scope::Object(_));
                let is_copied =
                    objects.len() > 1 && scopes.len() > 1 && !scopes.keys().all(are_apart);
                let variants = if objects.len() < 2 {
                    vec![(Scope::Everything, fields)]
                } else if !is_copied {
                    scopes.into_iter().collect()
                } else {
                    self.spend_steps((objects.len() * fields.len()) as u64)?;
                    if let Some(above) = above {
                        let above: &mut Planned = &mut planned[above];
                        above.listing = listing;
                    }
                    // Hive plans what is below for the declared type first, and
                    // copies that for each object type.
                    objects
                        .iter()
                        .map(|&object| {
                            let applies = |field: &usize| match selected[*field].scope {
                                Scope::Object(narrowed) => narrowed == object,
                                _ => true,
                            };
                            let fields = fields.iter().copied().filter(applies);
                            (Scope::Everything, fields.collect::<Vec<_>>())
                        })
                        .collect()
                };
                for (scope, fields) in variants {
                    let merged = fields.len() as u64;
                    if merged > MAX_MERGED {
                        return Err(DocumentRefusal::ExpandedSize);
                    }
                    let output = |of_type: usize| {
                        let field = types[of_type].fields.get(selected[fields[0]].name);
                        field.and_then(|field| field.output)
                    };
                    let output = match scope {
                        Scope::Object(object) => {
                            output(object).or_else(|| of_type.and_then(output))
                        }
                        _ => of_type.and_then(output),
                    };
                    let outputs = output.map_or(0, |output| types[output].objects.len() as u64);
                    self.spend_steps(
                        merged.saturating_mul(STEPS_PER_PLANNED + outputs * STEPS_PER_OBJECT),
                    )?;
                    // Any field that is not for one object type and has a
                    // selection set lists the object types it applies to.
                    let is_for_one = is_copied || matches!(scope, Scope::Object(_));
                    let has_selections = fields
                        .iter()
                        .any(|&field| !selected[field].fields.is_empty());
                    let listed = if is_for_one || !has_selections {
                        1
                    } else {
                        objects.len() as u64
                    };
                    // The condition of a planned field joins those of all that
                    // were merged into it, and is rewritten at the end.
                    let conditions = fields
                        .iter()
                        .map(|&field| selected[field].conditions + 1)
                        .sum::<u64>();
                    self.spend_bytes(
                        merged * WRITES_PER_PLANNED * BYTES_PER_FIELD
                            + conditions * BYTES_PER_CONDITION
                            + merged * outputs * BYTES_PER_OBJECT
                            + listed * BYTES_PER_OBJECT,
                    )?;
                    let below = fields
                        .iter()
                        .flat_map(|&field| &selected[field].fields)
                        .copied()
                        .collect::<Vec<_>>();
                    if !below.is_empty() {
                        pending.push((Some(planned.len()), below, output));
                    }
                    planned.push(Planned {
                        above,
                        merged,
                        listing: 0,
                    });
                }
            }
        }
        // What contains a field comes before it.
        let mut reads = vec![0_u64; planned.len()];
        let mut fields = vec![0_u64; planned.len()];
        for (index, field) in planned.iter().enumerate().rev() {
            let read = reads[index]
                .saturating_add(STEPS_PER_READ)
                .saturating_add(field.listing);
            self.spend_steps(field.listing)?;
            self.spend_steps((field.merged - 1).saturating_mul(read))?;
            // Each merge writes all that is below again.
            let written = (field.merged - 1).saturating_mul(fields[index]);
            self.spend_bytes(written.saturating_mul(WRITES_PER_PLANNED * BYTES_PER_FIELD))?;
            if let Some(above) = field.above {
                fields[above] = fields[above].saturating_add(fields[index] + 1);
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
    ) -> Result<(), DocumentRefusal> {
        let root = Member {
            set: root,
            copy: 0,
            within: None,
            parent: root_type,
            expanded: root_type,
            counted: true,
            is_nested: false,
            condition: None,
            declared: None,
        };
        let mut pending = vec![(None, None, vec![root])];
        while let Some((above, selected, members)) = pending.pop() {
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
            self.places(&mut level, above, selected, counted, &mut pending)?;
        }
        Ok(())
    }

    /// Counts the fields that were read below `above`, and leaves their
    /// selection sets in `pending`.
    fn places(
        &mut self,
        level: &mut Level<'d>,
        above: Option<usize>,
        selected: Option<usize>,
        counted: bool,
        pending: &mut Vec<Pending<'d>>,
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
        let mut names = HashMap::<Option<usize>, u64>::new();
        for key in fields.keys() {
            *names.entry(key.place).or_default() += 1;
        }
        // A fragment comes after the one around it.
        let mut parents = vec![None; level.places.len()];
        let mut scopes = vec![Scope::Everything; level.places.len()];
        // Fragments around what is in a place, and their directives.
        let mut around_place = vec![(0_u64, 0_u64); level.places.len()];
        for (index, place) in level.places.iter().enumerate() {
            let above = match place.within {
                Some(within) if !level.inlined.contains(&within) => {
                    scopes[index] = scopes[within];
                    around_place[index] = around_place[within];
                    parents[within]
                }
                _ => {
                    scopes[index] = place.object.map_or(Scope::SameType, Scope::Object);
                    above
                }
            };
            around_place[index].0 += 1;
            around_place[index].1 += level.condition_list(place.conditions).len() as u64;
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
        let inherited = selected.map_or(0, |around| self.selected[around].inherited);
        let around = match selected.map(|around| self.selected[around].scope) {
            None | Some(Scope::Everything) => Scope::Everything,
            Some(_) => Scope::SameType,
        };
        for (key, merged) in fields {
            let above = parent_of(key.place);
            let index = self.selected.len();
            let (fragments, directives) = key.place.map_or((0, 0), |place| around_place[place]);
            let own = level.condition_list(key.conditions).len() as u64;
            let inherited = inherited + directives + own;
            self.selected.push(Selected {
                name: merged.name,
                response_name: key.response_name,
                scope: key.place.map_or(around, |place| scopes[place]),
                fragments,
                conditions: inherited + fragments + ADDED_CONDITIONS,
                inherited,
                fields: Vec::new(),
            });
            match selected {
                Some(around) => self.selected[around].fields.push(index),
                None => self.roots.push(index),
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
                pending.push((Some(parent), Some(index), merged.sets));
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
        let counted = member.counted && (!field.name.starts_with("__") || is_typename);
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
                    is_nested: true,
                    condition: None,
                    declared: definition_on(member.declared)
                        .and_then(|definition| definition.output),
                });
            }
        }
        Ok(())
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
        let on = |parent| Member {
            parent,
            expanded: parent,
            ..member
        };
        let own = conditions.unwrap_or_default();
        let (Some(target), Some(parent)) = (target, member.parent) else {
            level.keeps = true;
            self.spend_in(level, member, object, 1, true)?;
            reading.push((on(target), position));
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
            let inner = level.enter_at(member.copy, position, object, 0, false);
            let member = Member {
                declared: declared.and(Some(target)),
                ..member
            };
            reading.push((member, inner));
        } else if target == parent && condition.is_some() {
            level.keeps = true;
            self.spend_in(level, member, object, 1, true)?;
            let inner = level.enter_at(member.copy, position, object, own, false);
            let member = Member {
                declared: declared.and(Some(target)),
                ..on(Some(target))
            };
            reading.push((member, inner));
        } else if types[target].is_abstract {
            for copy in self.expansion.common_objects(target, parent) {
                let object = narrowed(copy);
                self.spend_in(level, member, object, 1, true)?;
                let mut inner = level.enter_at(member.copy, position, object, own, is_own(object));
                if position.joins.is_none() || (on_interface && !is_declared) {
                    inner.joins = level.join(position, own);
                }
                let member = Member {
                    declared: match declared {
                        None => condition.is_none().then_some(target),
                        Some(_) if is_declared => declared,
                        Some(_) => Some(copy),
                    },
                    ..on(Some(copy))
                };
                reading.push((member, inner));
            }
        } else if target == parent || types[parent].is_abstract {
            let object = narrowed(target);
            level.keeps |= object.is_some() || conditions.is_some();
            self.spend_in(level, member, object, 1, true)?;
            let mut inner = level.enter_at(member.copy, position, object, own, is_own(object));
            if on_interface && condition.is_none() {
                inner.joins = level.join(position, own);
            }
            let member = Member {
                declared: if is_declared {
                    declared
                } else {
                    declared.and(Some(target))
                },
                ..on(Some(target))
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
            introspection::{partition::partition_operation, schema::SchemaWithMetadata},
            projection::plan::ProjectionPlan,
        },
        graphql_tools::parser::{
            parse_query,
            query::{Definition, Document},
        },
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

    /// The fields of the plan that Hive shapes the response with, and how many
    /// this module counts.
    fn response_fields(graph: &ActiveGraph, query: &str) -> (usize, usize) {
        let document = document(query);
        let supergraph = &graph.hive.planner.supergraph;
        let normalized = normalize_operation(supergraph, &document, None).unwrap();
        let metadata = graph.hive.planner.consumer_schema.schema_metadata();
        let (_, plan) = ProjectionPlan::from_operation(&normalized.operation, &metadata);
        let plan = plan.to_string();
        let planned = plan.lines().filter(|line| line.trim().ends_with(": {"));
        let expansion = TypeExpansion::new(supergraph);
        let fragments = Fragments::new(&document);
        let operation = document.definitions.iter().find_map(|definition| {
            let Definition::Operation(operation) = definition else {
                return None;
            };
            Some(operation)
        });
        let (mut walk, root) = expansion
            .walk(operation.unwrap(), &fragments, u64::MAX / 1_000, usize::MAX)
            .unwrap();
        walk.steps = u64::MAX;
        (planned.count(), walk.plan_response(root).unwrap())
    }

    /// Selects `related` for every object type and for the first one, at each
    /// of `levels`.
    fn overlapping_query(levels: usize) -> String {
        let selected = (0..levels).fold("id".to_owned(), |inner, _| {
            format!("related {{ {inner} }} ... on Book {{ related {{ id }} }}")
        });
        format!("{{ item {{ {selected} }} }}")
    }

    #[test]
    fn response_fields_match_the_plan() {
        let graph = graph(&[LIBRARY]);
        for query in [
            "{ item { id } }",
            "{ item { id ... on Book { id pages } ... on Film { title } } }",
            "{ item { related { id } ... on Book { related { title } } } }",
            "{ item { related { id ... on Film { title } } ... on Film { related { id } } } }",
            "{ item { ... on Book { related { id } } ... on Film { related { id } } } }",
            "query($v: Boolean!) { item { related { id } ... @include(if: $v) { related { title } } } }",
            "query($v: Boolean!) { item { related { id } ... on Item @include(if: $v) { related { title } } } }",
            "query($v: Boolean!) { item { ... @include(if: $v) { related { id } ... on Book { related { title } } } } }",
            &overlapping_query(2),
            &overlapping_query(6),
        ] {
            let (planned, counted) = response_fields(&graph, query);
            assert!(planned <= counted, "{planned} > {counted}: {query}");
            assert!(counted <= planned * 2, "{counted} > {planned} * 2: {query}");
        }
        let refused = Err(DocumentRefusal::ExpandedSize);
        let check = |levels| check(&graph, &overlapping_query(levels), None, 500);
        assert!(check(6).is_ok());
        assert_eq!(check(18), refused);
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
                "{ __typename item { __typename } __schema { types { name } } }",
                3,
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
        for count in [165, 166, 167] {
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

    /// Steps and bytes that an operation takes to flatten its fragments, and
    /// those to plan its response.
    fn planning_work(graph: &ActiveGraph, query: &str) -> [u64; 4] {
        let document = document(query);
        let expansion = TypeExpansion::new(&graph.hive.planner.supergraph);
        let fragments = Fragments::new(&document);
        let operation = document.definitions.iter().find_map(|definition| {
            let Definition::Operation(operation) = definition else {
                return None;
            };
            Some(operation)
        });
        let operation = operation.unwrap();
        let (mut walk, root) = expansion
            .walk(operation, &fragments, 80_000, 500)
            .expect("the older limits accept it");
        let flattening = flattening_work(
            &expansion,
            &fragments,
            selection_set(operation),
            root.unwrap(),
        );
        let plenty = 1_000_000_000;
        (walk.steps, walk.bytes) = (plenty, plenty);
        walk.plan_response(root).unwrap();
        [
            flattening.steps,
            flattening.bytes,
            plenty - walk.steps,
            plenty - walk.bytes,
        ]
    }

    #[test]
    fn each_kind_of_planning_work_has_a_limit_of_its_own() {
        let conditional = |levels: usize, inner: String| {
            (0..levels).fold(inner, |inner, level| {
                let variable = ["a", "b"][level % 2];
                format!("... on Item @include(if: ${variable}) {{ {inner} }}")
            })
        };
        let doubled = |doublings: usize, levels: usize| {
            let below =
                (0..levels).fold("id".to_owned(), |inner, _| format!("related {{ {inner} }}"));
            (1..=doublings).fold(
                format!("fragment F0 on Item {{ {below} }}"),
                |all, index| {
                    format!(
                        "{all} fragment F{index} on Item {{ ...F{0} ...F{0} }}",
                        index - 1
                    )
                },
            )
        };
        // A large fragment for one object type, inside conditional ones for all of them.
        let copied = |levels: usize, doublings: usize, below: usize| {
            let inner = conditional(levels, format!("... on Item0 {{ ...F{doublings} }}"));
            format!(
                "query($a: Boolean!, $b: Boolean!, $c: Boolean!) {{ item {{ \
                     ... @include(if: $c) {{ {inner} }} }} }} {}",
                doubled(doublings, below)
            )
        };
        // The same, with all of them inside a fragment for that object type.
        let copied_within = |levels: usize, doublings: usize, below: usize| {
            let inner = conditional(levels, format!("...F{doublings}"));
            format!(
                "query($a: Boolean!, $b: Boolean!) {{ item {{ ... on Item0 {{ {inner} }} }} }} {}",
                doubled(doublings, below)
            )
        };
        // `related` for every object type and again for one of them, at each level.
        let overlapping = |fragments: usize, levels: usize, leaves: &str| {
            let selected = (0..levels).fold(leaves.to_owned(), |inner, _| {
                format!("related {{ {inner} }} ... on Item0 {{ related {{ id }} }}")
            });
            let variables = if fragments > 1 {
                "query($a: Boolean!, $b: Boolean!) "
            } else {
                ""
            };
            format!(
                "{variables}{{ item {{ {} }} }}",
                conditional(fragments, selected)
            )
        };
        let limits = [50_000_000, MAX_PLANNED_BYTES, 50_000_000, MAX_PLANNED_BYTES];
        for (beyond, types, refused, accepted) in [
            (0, 200, copied(40, 7, 3), copied(10, 7, 3)),
            (1, 1, copied(40, 11, 9), copied(10, 11, 9)),
            (1, 2, copied_within(40, 11, 6), copied_within(10, 11, 6)),
            (2, 100, overlapping(0, 2, "id"), overlapping(0, 1, "id")),
            (
                3,
                5,
                overlapping(40, 7, "id x: id y: id z: id"),
                overlapping(10, 7, "id"),
            ),
        ] {
            let objects = (0..types)
                .map(|index| {
                    format!("type Item{index} implements Item {{ id: ID! related: Item }} ")
                })
                .collect::<String>();
            let graph = graph(&[&format!(
                "type Query {{ item: Item }} interface Item {{ id: ID! related: Item }} {objects}"
            )]);
            let work = planning_work(&graph, &refused);
            for (kind, (work, limit)) in work.into_iter().zip(limits).enumerate() {
                assert_eq!(work > limit, kind == beyond, "{beyond}: {kind} took {work}");
            }
            assert_eq!(
                check(&graph, &refused, None, 500),
                Err(DocumentRefusal::ExpandedSize),
                "{beyond}"
            );
            assert!(check(&graph, &accepted, None, 500).is_ok(), "{beyond}");
        }
    }

    #[test]
    fn small_operations_on_many_object_types_are_planned() {
        // Common fields, and more for one object type, at two levels.
        let overlapping =
            "{ item { related { id ... on Item0 { id } } ... on Item0 { related { id } } } }";
        let with_more_fields = "{ item { __typename id title \
            related { __typename id title ... on Item1 { __typename id title } } \
            ... on Item0 { __typename id title related { __typename id title } } } }";
        // The same fragment at two levels, and at two levels of three sections.
        let nested = "{ item { ...Card related { ...Card } } } \
            fragment Card on Item { __typename id title \
                ... on Item0 { __typename id related { __typename id title } } \
                ... on Item1 { __typename id other { __typename id title } } }";
        let sections = "{ a: item { ...Card related { ...Card } } \
            b: item { ...Card related { ...Card } } \
            c: item { ...Card related { ...Card } } } \
            fragment Card on Item { __typename id title \
                ... on Item0 { __typename id related { __typename id title } } }";
        for types in [150, 200] {
            let fields = "id: ID! title: String related: Item other: Item";
            let objects = (0..types)
                .map(|index| format!("type Item{index} implements Item {{ {fields} }} "))
                .collect::<String>();
            let graph = graph(&[&format!(
                "type Query {{ item: Item }} interface Item {{ {fields} }} {objects}"
            )]);
            for query in [overlapping, with_more_fields, nested, sections] {
                assert!(
                    check(&graph, query, None, 500).is_ok(),
                    "{types}: {query} took {:?}",
                    planning_work(&graph, query)
                );
            }
        }
    }
}
