//! What Hive copies of an operation while it flattens the fragments in it.
//!
//! A fragment on an interface or union becomes one fragment for each object type. Hive copies what
//! is in it for each of them first, and only then drops the fragments in there that are for another
//! object type. After that it lists the object types of every selection set on an interface, and
//! looks at them again for each field in it. What is left of the operation says little about either.
//!
//! This counts both without doing them, and how many of its copies Hive holds at once. The result
//! depends only on the selection set and the type it is flattened for, so each pair is counted once,
//! however often fragments repeat it.

use std::{collections::HashMap, ptr};

use hive_router::graphql_tools::parser::query::{
    Directive, Selection, SelectionSet, TypeCondition,
};

use crate::{
    document_limits::{Fragments, field_size, is_dropped},
    type_expansion::TypeExpansion,
};

/// Steps that copying one unit of the size takes. Hive flattens each copy again and drops it later.
const STEPS_PER_COPIED: u64 = 80;

/// Steps that looking at one object type or one selection takes.
const STEPS_PER_LOOK: u64 = 8;

/// Units of the size that a fragment takes, without what is in it.
const UNITS_PER_FRAGMENT: u64 = 1;

/// Bytes that one unit of the size takes, with room for lists that grow.
const BYTES_PER_UNIT_HELD: u64 = 450;

/// The conditions of one name, `@include` or `@skip`, on some fragments.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Condition<'d> {
    #[default]
    None,
    /// All with these arguments.
    Same(&'d Directive<'static, String>),
    Different,
}

impl<'d> Condition<'d> {
    fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::None, only) | (only, Self::None) => only,
            (Self::Same(one), Self::Same(two)) if one.arguments == two.arguments => self,
            _ => Self::Different,
        }
    }

    /// Whether both cannot be on one fragment.
    fn conflicts(self, other: Self) -> bool {
        self.join(other) == Self::Different
    }
}

/// The conditions on some fragments.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Conditions<'d> {
    include: Condition<'d>,
    skip: Condition<'d>,
    /// Whether there are other directives.
    others: bool,
}

impl<'d> Conditions<'d> {
    fn of(directives: &'d [Directive<'static, String>]) -> Self {
        let mut conditions = Self::default();
        for directive in directives {
            match directive.name.as_str() {
                "include" => conditions.include = Condition::Same(directive),
                "skip" => conditions.skip = Condition::Same(directive),
                _ => conditions.others = true,
            }
        }
        conditions
    }

    fn any(self) -> bool {
        self != Self::default()
    }

    fn join(self, other: Self) -> Self {
        Self {
            include: self.include.join(other.include),
            skip: self.skip.join(other.skip),
            others: self.others || other.others,
        }
    }

    /// Whether a fragment with one of both needs another fragment around it for the other.
    fn conflicts(self, other: Self) -> bool {
        self.include.conflicts(other.include)
            || self.skip.conflicts(other.skip)
            || (self.others && other.others)
    }

    /// The conditions of the outermost fragments once these are around fragments with `inner`.
    fn around(self, inner: Self) -> Self {
        let outer = |own: Condition<'d>, inner| {
            if own == Condition::None { inner } else { own }
        };
        Self {
            include: outer(self.include, inner.include),
            skip: outer(self.skip, inner.skip),
            others: self.others || inner.others,
        }
    }
}

/// A selection set after its fragments were flattened for one type. Sizes include what is below,
/// and are at least what Hive has: some fragments that it joins count on their own.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Flattened<'d> {
    /// Size of what applies to every object type of that type: fields, and fragments on the type
    /// itself that Hive keeps for their conditions.
    shared: u64,
    /// Size of the fragments on one object type.
    narrowed: u64,
    /// Fields directly in it.
    fields: u64,
    /// Fragments directly in it that are part of `shared`.
    shared_fragments: u64,
    /// Fragments directly in it that are part of `narrowed`.
    narrowed_fragments: u64,
    /// The conditions on those fragments.
    conditions: Conditions<'d>,
    /// Most units that Hive held at once to flatten it: copies, and what was left of earlier ones.
    held: u64,
    /// Steps that flattening it took.
    flattening: u64,
    /// Steps that listing the object types of the selection sets in it takes.
    listing: u64,
}

impl<'d> Flattened<'d> {
    fn size(&self) -> u64 {
        self.shared.saturating_add(self.narrowed)
    }

    /// Adds what comes after this in the same selection set.
    fn add(&mut self, other: Self) {
        self.hold(other.held);
        self.shared = self.shared.saturating_add(other.shared);
        self.narrowed = self.narrowed.saturating_add(other.narrowed);
        self.fields = self.fields.saturating_add(other.fields);
        self.shared_fragments = self.shared_fragments.saturating_add(other.shared_fragments);
        self.narrowed_fragments = self
            .narrowed_fragments
            .saturating_add(other.narrowed_fragments);
        self.conditions = self.conditions.join(other.conditions);
        self.flattening = self.flattening.saturating_add(other.flattening);
        self.listing = self.listing.saturating_add(other.listing);
    }

    /// Holds `units` besides what is left so far.
    fn hold(&mut self, units: u64) {
        self.held = self.held.max(self.size().saturating_add(units));
    }

    fn copy(&mut self, units: u64) {
        let steps = units.saturating_mul(STEPS_PER_COPIED);
        self.flattening = self.flattening.saturating_add(steps);
    }

    fn look(&mut self, times: u64) {
        let steps = times.saturating_mul(STEPS_PER_LOOK);
        self.flattening = self.flattening.saturating_add(steps);
    }
}

/// What flattening an operation takes.
#[derive(Debug, PartialEq)]
pub(crate) struct FlatteningWork {
    /// Includes the steps to list the object types of what is left.
    pub(crate) steps: u64,
    /// Memory that Hive needs at once.
    pub(crate) bytes: u64,
}

/// What Hive takes to flatten `operation`, which selects from `root`.
pub(crate) fn flattening_work<'d>(
    expansion: &'d TypeExpansion,
    fragments: &'d Fragments<'d>,
    operation: &'d SelectionSet<'static, String>,
    root: usize,
) -> FlatteningWork {
    let mut flattening = Flattening {
        expansion,
        fragments,
        flattened: HashMap::new(),
        sizes: HashMap::new(),
        common: HashMap::new(),
    };
    let flattened = flattening.flatten(operation, root);
    let held = flattening.size(operation).saturating_add(flattened.held);
    FlatteningWork {
        steps: flattened.flattening.saturating_add(flattened.listing),
        bytes: held.saturating_mul(BYTES_PER_UNIT_HELD),
    }
}

struct Flattening<'d> {
    expansion: &'d TypeExpansion,
    fragments: &'d Fragments<'d>,
    /// By the address of the selection set and the type.
    flattened: HashMap<(usize, usize), Flattened<'d>>,
    /// Sizes before flattening, by the address of the selection set.
    sizes: HashMap<usize, u64>,
    /// How many object types two types have in common.
    common: HashMap<(usize, usize), u64>,
}

/// A fragment with its spread, if it has one.
struct Fragment<'d> {
    condition: Option<&'d str>,
    directives: &'d [Directive<'static, String>],
    set: &'d SelectionSet<'static, String>,
}

impl<'d> Flattening<'d> {
    /// The fragments that `selection` stands for. A field stands for none.
    fn fragments_of(
        &self,
        selection: &'d Selection<'static, String>,
    ) -> impl Iterator<Item = Fragment<'d>> + use<'d> {
        let (inline, spread) = match selection {
            Selection::Field(_) => (None, None),
            Selection::InlineFragment(fragment) => (Some(fragment), None),
            Selection::FragmentSpread(spread) => (None, Some(spread)),
        };
        let inline = inline.map(|fragment| Fragment {
            condition: fragment
                .type_condition
                .as_ref()
                .map(|TypeCondition::On(name)| name.as_str()),
            directives: &fragment.directives,
            set: &fragment.selection_set,
        });
        let fragments = self.fragments;
        let spread = spread.into_iter().flat_map(|spread| {
            fragments
                .named(&spread.fragment_name)
                .iter()
                .map(|fragment| {
                    let TypeCondition::On(name) = &fragment.type_condition;
                    Fragment {
                        condition: Some(name),
                        directives: &spread.directives,
                        set: &fragment.selection_set,
                    }
                })
        });
        inline
            .into_iter()
            .chain(spread)
            .filter(|fragment| !is_dropped(fragment.directives))
    }

    fn objects(&self, of_type: usize) -> u64 {
        self.expansion.types[of_type].objects.len() as u64
    }

    fn common(&mut self, left: usize, right: usize) -> u64 {
        let expansion = self.expansion;
        *self
            .common
            .entry((left, right))
            .or_insert_with(|| expansion.common_objects(left, right).count() as u64)
    }

    /// The size of `set` before flattening, with every spread replaced by its fragment.
    fn size(&mut self, set: &'d SelectionSet<'static, String>) -> u64 {
        let key = ptr::from_ref(set).addr();
        if let Some(&size) = self.sizes.get(&key) {
            return size;
        }
        let mut size = 0_u64;
        for selection in &set.items {
            if let Selection::Field(field) = selection
                && !is_dropped(&field.directives)
            {
                size = size
                    .saturating_add(field_size(field))
                    .saturating_add(self.size(&field.selection_set));
            }
            for fragment in self.fragments_of(selection) {
                size = size
                    .saturating_add(UNITS_PER_FRAGMENT)
                    .saturating_add(self.size(fragment.set));
            }
        }
        self.sizes.insert(key, size);
        size
    }

    /// Steps that listing the object types for a selection set on `of_type` takes, without what is
    /// below.
    fn list(&self, of_type: usize, set: &Flattened<'d>) -> u64 {
        if self.expansion.types[of_type].is_interface {
            self.objects(of_type)
                .saturating_mul(set.fields.saturating_add(1))
                .saturating_mul(STEPS_PER_LOOK)
        } else {
            0
        }
    }

    fn flatten(&mut self, set: &'d SelectionSet<'static, String>, parent: usize) -> Flattened<'d> {
        let key = (ptr::from_ref(set).addr(), parent);
        if let Some(&flattened) = self.flattened.get(&key) {
            return flattened;
        }
        let expansion = self.expansion;
        let types = &expansion.types;
        let mut flattened = Flattened::default();
        for selection in &set.items {
            if let Selection::Field(field) = selection
                && !is_dropped(&field.directives)
            {
                let mut size = field_size(field);
                if field.name.starts_with("__") {
                    // Hive leaves introspection as it is.
                    size = size.saturating_add(self.size(&field.selection_set));
                } else {
                    flattened.fields += 1;
                    if let Some(definition) = types[parent].fields.get(&field.name)
                        && let Some(output) = definition.output
                    {
                        let below = self.flatten(&field.selection_set, output);
                        let listing = below.listing.saturating_add(self.list(output, &below));
                        // Listed again in the copy for each object type.
                        let copies = if definition.copied {
                            self.objects(parent)
                        } else {
                            1
                        };
                        size = size.saturating_add(below.size());
                        flattened.add(Flattened {
                            held: below.held,
                            flattening: below.flattening,
                            listing: listing.saturating_mul(copies),
                            ..Flattened::default()
                        });
                    }
                }
                flattened.shared = flattened.shared.saturating_add(size);
            }
            for fragment in self.fragments_of(selection) {
                self.flatten_fragment(&mut flattened, fragment, parent);
            }
        }
        flattened.hold(0);
        self.flattened.insert(key, flattened);
        flattened
    }

    /// Adds what is left of `fragment` in a selection set on `parent` to `flattened`.
    fn flatten_fragment(
        &mut self,
        flattened: &mut Flattened<'d>,
        fragment: Fragment<'d>,
        parent: usize,
    ) {
        let expansion = self.expansion;
        let types = &expansion.types;
        let target = match fragment.condition {
            None => parent,
            Some(name) => match expansion.indexes.get(name) {
                Some(&target) => target,
                None => return,
            },
        };
        let conditions = Conditions::of(fragment.directives);
        if target != parent {
            if types[target].is_abstract {
                self.copy_for_objects(flattened, fragment, target, parent);
            } else if types[parent].is_abstract {
                let inner = self.flatten(fragment.set, target);
                flattened.add(Flattened {
                    narrowed: inner.size().saturating_add(UNITS_PER_FRAGMENT),
                    narrowed_fragments: 1,
                    conditions,
                    held: inner.held,
                    flattening: inner.flattening,
                    listing: inner.listing,
                    ..Flattened::default()
                });
            }
            // What is left is a fragment on another object type, which never applies.
            return;
        }
        let inner = self.flatten(fragment.set, parent);
        if !conditions.any() {
            flattened.add(inner);
        } else if fragment.condition.is_none() && types[parent].is_abstract {
            self.copy_again(flattened, fragment.set, conditions, inner, parent);
        } else if inner.fields == 0 && !conditions.others && !conditions.conflicts(inner.conditions)
        {
            // Hive moves the conditions to the fragments in it, also if there are none. It copies
            // those.
            flattened.hold(inner.size().saturating_mul(2));
            flattened.add(Flattened {
                conditions: if inner.size() > 0 {
                    conditions.around(inner.conditions)
                } else {
                    Conditions::default()
                },
                ..inner
            });
        } else {
            flattened.add(Flattened {
                shared: inner.size().saturating_add(UNITS_PER_FRAGMENT),
                shared_fragments: 1,
                conditions,
                held: inner.held,
                flattening: inner.flattening,
                listing: inner.listing.saturating_add(self.list(parent, &inner)),
                ..Flattened::default()
            });
        }
    }

    /// A fragment on the interface or union `target`. Hive copies what is in it for each object
    /// type that both types have, before it flattens it.
    fn copy_for_objects(
        &mut self,
        flattened: &mut Flattened<'d>,
        fragment: Fragment<'d>,
        target: usize,
        parent: usize,
    ) {
        let objects = self.common(target, parent);
        // The last object type gets the original.
        let copies = objects.saturating_sub(1);
        let (mut fields, mut fragments) = (0_u64, 0_u64);
        // At most what Hive copies for one object type.
        let mut copied = UNITS_PER_FRAGMENT;
        let mut applying = 0_u64;
        let mut conditions = Conditions::default();
        for selection in &fragment.set.items {
            if let Selection::Field(field) = selection
                && !is_dropped(&field.directives)
            {
                fields += 1;
                let size = field_size(field).saturating_add(self.size(&field.selection_set));
                flattened.copy(size.saturating_mul(copies));
                copied = copied.saturating_add(size);
            }
            for inner in self.fragments_of(selection) {
                fragments += 1;
                // Only for the object types that it can apply to itself.
                let applies = match inner.condition {
                    None => objects,
                    Some(name) => match self.expansion.indexes.get(name) {
                        Some(&narrower) => self
                            .common(narrower, parent)
                            .min(self.common(narrower, target))
                            .min(objects),
                        None => 0,
                    },
                };
                applying = applying.saturating_add(applies);
                conditions = conditions.join(Conditions::of(inner.directives));
                let size = self.size(inner.set).saturating_add(UNITS_PER_FRAGMENT);
                flattened.copy(size.saturating_mul(applies.min(copies)));
                if applies > 0 {
                    copied = copied.saturating_add(size);
                }
            }
        }
        flattened.copy(copies.saturating_mul(UNITS_PER_FRAGMENT));
        flattened.look(objects.saturating_mul(fields + fragments + 1));
        let mut left = Flattened::default();
        let expansion = self.expansion;
        for object in expansion.common_objects(target, parent) {
            let inner = self.flatten(fragment.set, object);
            left.hold(copied.saturating_add(inner.held));
            left.flattening = left.flattening.saturating_add(inner.flattening);
            // Hive drops empty ones.
            if inner.size() > 0 {
                left.narrowed = left.narrowed.saturating_add(inner.size());
                left.narrowed_fragments += 1;
                left.listing = left.listing.saturating_add(inner.listing);
            }
        }
        let parts = Parts {
            with_fields: if fields > 0 {
                left.narrowed_fragments
            } else {
                0
            },
            fragments: applying.min(left.narrowed_fragments.saturating_mul(fragments)),
            conditions,
        };
        flattened.add(parts.separate(left, Conditions::of(fragment.directives)));
    }

    /// A fragment with `conditions` and without a type on the interface or union `parent`. Hive
    /// flattens it for that type first, which leaves `inner`, and copies and flattens that for each
    /// object type.
    fn copy_again(
        &mut self,
        flattened: &mut Flattened<'d>,
        set: &'d SelectionSet<'static, String>,
        conditions: Conditions<'d>,
        inner: Flattened<'d>,
        parent: usize,
    ) {
        let objects = self.objects(parent);
        let copies = objects.saturating_sub(1);
        flattened.flattening = flattened.flattening.saturating_add(inner.flattening);
        flattened.copy(inner.shared.saturating_mul(copies));
        flattened.copy(if copies > 0 { inner.narrowed } else { 0 });
        flattened.copy(copies.saturating_mul(UNITS_PER_FRAGMENT));
        let selections = inner
            .fields
            .saturating_add(inner.shared_fragments)
            .saturating_add(inner.narrowed_fragments);
        flattened.look(objects.saturating_mul(selections.saturating_add(1)));
        // Nothing in the copies needs a copy for each object type any more.
        let mut left = Flattened::default();
        let mut again = 0_u64;
        let expansion = self.expansion;
        for &object in &expansion.types[parent].objects {
            let inner = self.flatten(set, object);
            if inner.size() > 0 {
                again = again.saturating_add(inner.size());
                left.narrowed_fragments += 1;
                left.listing = left.listing.saturating_add(inner.listing);
            }
        }
        // The fragments on one object type stay as they are. They can have more fragments around
        // them than what was flattened for that object type from the start.
        left.narrowed = if inner.shared == 0 {
            inner.narrowed
        } else if inner.conditions.any() {
            inner.narrowed.saturating_add(again)
        } else {
            again
        };
        // Hive copies what it flattened first, and has all of that until it is done.
        let copied = inner.shared.saturating_add(inner.narrowed);
        left.hold(
            inner
                .size()
                .saturating_add(copied)
                .saturating_add(UNITS_PER_FRAGMENT),
        );
        left.held = left.held.max(inner.held);
        let parts = Parts {
            with_fields: if inner.fields > 0 {
                left.narrowed_fragments
            } else {
                0
            },
            fragments: inner
                .shared_fragments
                .saturating_mul(left.narrowed_fragments)
                .saturating_add(inner.narrowed_fragments),
            conditions: inner.conditions,
        };
        flattened.add(parts.separate(left, conditions));
    }
}

/// What a fragment on several object types has in it, added up over those types.
struct Parts<'d> {
    /// Object types that get fields.
    with_fields: u64,
    /// Fragments directly in it.
    fragments: u64,
    /// The conditions on those.
    conditions: Conditions<'d>,
}

impl<'d> Parts<'d> {
    /// The fragments that Hive makes of it. `left` has what is in them, with one for each object
    /// type. If one in it has conditions, they all stay fragments of their own, and each of them
    /// can get another one around it for the `conditions` of the outer fragment.
    fn separate(&self, left: Flattened<'d>, conditions: Conditions<'d>) -> Flattened<'d> {
        if !self.conditions.any() {
            return Flattened {
                narrowed: left
                    .narrowed
                    .saturating_add(left.narrowed_fragments.saturating_mul(UNITS_PER_FRAGMENT)),
                conditions: if left.narrowed_fragments > 0 {
                    conditions
                } else {
                    Conditions::default()
                },
                ..left
            };
        }
        let fragments = self.with_fields.saturating_add(self.fragments);
        Flattened {
            narrowed: left
                .narrowed
                .saturating_add(fragments.saturating_mul(UNITS_PER_FRAGMENT)),
            narrowed_fragments: fragments,
            conditions: conditions.around(self.conditions),
            ..left
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        document_limits::{DocumentLimits, DocumentRefusal, selection_set},
        federation::{ActiveGraph, CandidateSubgraph, build_active_graph},
    };
    use hive_router::{
        graphql_tools::parser::{
            parse_query,
            query::{Definition, Document, OperationDefinition},
        },
        query_planner::ast::normalization::{context::NormalizationContext, pipeline},
    };
    use std::sync::Arc;

    const ITEMS: &str = r#"
        extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key"])
        type Query { item: Item, found: Found }
        interface Item { id: ID!, title: String, related: Item, found: Found }
        interface Named { name: String, related: Item }
        union Found = Book | Film | Person
        type Book implements Item & Named @key(fields: "id") { id: ID!, title: String, name: String, related: Item, found: Found }
        type Film implements Item & Named @key(fields: "id") { id: ID!, title: String, name: String, related: Film, found: Found }
        type Song implements Item @key(fields: "id") { id: ID!, title: String, related: Item, found: Found }
        type Poem implements Item @key(fields: "id") { id: ID!, title: String, related: Item, found: Found }
        type Person implements Named { name: String, related: Item }
    "#;
    /// Defines `Item` without all of its fields, so Hive copies those.
    const RATINGS: &str = r#"
        extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key"])
        interface Item { id: ID!, rating: Int }
        type Book implements Item @key(fields: "id") { id: ID!, rating: Int }
        type Film implements Item @key(fields: "id") { id: ID!, rating: Int }
        type Song implements Item @key(fields: "id") { id: ID!, rating: Int }
        type Poem implements Item @key(fields: "id") { id: ID!, rating: Int }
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

    fn expansion(graph: &ActiveGraph) -> TypeExpansion {
        TypeExpansion::new(graph.hive.planner.supergraph(), &graph.hive.metadata)
    }

    fn document(query: &str) -> Document<'static, String> {
        parse_query::<String>(query).unwrap().into_static()
    }

    fn operation<'d>(
        document: &'d Document<'static, String>,
    ) -> &'d OperationDefinition<'static, String> {
        let operation = |definition: &'d Definition<'static, String>| match definition {
            Definition::Operation(operation) => Some(operation),
            Definition::Fragment(_) => None,
        };
        document.definitions.iter().find_map(operation).unwrap()
    }

    struct Counted {
        size: u64,
        flattening: u64,
        listing: u64,
    }

    /// What the module counts for `query`, with the type of its root.
    fn counted(expansion: &TypeExpansion, query: &str) -> Counted {
        let document = document(query);
        let fragments = Fragments::new(&document);
        let mut flattening = Flattening {
            expansion,
            fragments: &fragments,
            flattened: HashMap::new(),
            sizes: HashMap::new(),
            common: HashMap::new(),
        };
        let set = selection_set(operation(&document));
        let root = expansion.indexes["Query"];
        let flattened = flattening.flatten(set, root);
        assert_eq!(
            flattening_work(expansion, &fragments, set, root).steps,
            flattened.flattening + flattened.listing
        );
        Counted {
            size: flattened.size(),
            flattening: flattened.flattening,
            listing: flattened.listing,
        }
    }

    /// The size and the steps to list object types of what Hive flattens `query` to.
    fn hive(graph: &ActiveGraph, expansion: &TypeExpansion, query: &str) -> (u64, u64) {
        let mut document = document(query);
        let supergraph = graph.hive.planner.supergraph();
        let mut context = NormalizationContext {
            supergraph,
            operation_name: None,
            document: &mut document,
            root_types: (&**supergraph).into(),
            subgraph_name: None,
        };
        pipeline::drop_skipped_fields(&mut context).unwrap();
        pipeline::normalize_fields(&mut context).unwrap();
        pipeline::inline_fragment_spreads(&mut context).unwrap();
        pipeline::drop_fragment_definitions(&mut context).unwrap();
        pipeline::flatten_fragments(&mut context).unwrap();
        measure(
            expansion,
            selection_set(operation(&document)),
            expansion.indexes["Query"],
        )
    }

    fn measure(
        expansion: &TypeExpansion,
        set: &SelectionSet<'static, String>,
        of_type: usize,
    ) -> (u64, u64) {
        let definition = &expansion.types[of_type];
        let objects = definition.objects.len() as u64;
        let looks = u64::from(definition.is_interface) * objects * STEPS_PER_LOOK;
        let (mut size, mut listing) = (0, looks);
        for selection in &set.items {
            match selection {
                Selection::Field(field) => {
                    size += field_size(field);
                    listing += looks;
                    if let Some(field_definition) = definition.fields.get(&field.name)
                        && let Some(output) = field_definition.output
                    {
                        let below = measure(expansion, &field.selection_set, output);
                        size += below.0;
                        listing += below.1 * if field_definition.copied { objects } else { 1 };
                    }
                }
                Selection::InlineFragment(fragment) => {
                    let TypeCondition::On(name) = fragment.type_condition.as_ref().unwrap();
                    let below =
                        measure(expansion, &fragment.selection_set, expansion.indexes[name]);
                    size += UNITS_PER_FRAGMENT + below.0;
                    listing += below.1;
                }
                Selection::FragmentSpread(_) => unreachable!("spreads were inlined"),
            }
        }
        (size, listing)
    }

    #[test]
    fn matches_what_the_planner_flattens() {
        for sdls in [&[ITEMS][..], &[ITEMS, RATINGS]] {
            let graph = graph(sdls);
            let expansion = expansion(&graph);
            for query in [
                "{ item { id } }",
                "{ item { title related { id related { id } } } }",
                "{ item { ... on Named { name related { title } } } }",
                "{ item { ... on Item { title } ... on Book { title } } }",
                "{ found { ... on Item { title related { id } } ... on Person { name } } }",
                "{ found { ... on Named { ... on Item { ... on Book { title } } name } } }",
                "{ item { related { ... on Named { ... on Song { title } } } } }",
                "query($a: Boolean!) { item { ... @include(if: $a) { title related { id } } } }",
                "query($a: Boolean!) { item { ... on Item @include(if: $a) { title related { id } } } }",
                "query($a: Boolean!) { item { ... on Item @include(if: $a) { ... on Book { title } } } }",
                "query($a: Boolean!) { item { ... @include(if: $a) { ... on Book { title } ... on Named { name } } } }",
                "query($a: Boolean!, $b: Boolean!) { item { ... @include(if: $a) { ... on Item @include(if: $b) { title ... on Film { related { title } } } } } }",
                "query($a: Boolean!, $b: Boolean!) { item { ... on Item @include(if: $a) { ... on Item @include(if: $b) { ... on Film { title } } } } }",
                "query($a: Boolean!, $b: Boolean!, $c: Boolean!) { item { ... @include(if: $a) { ... @include(if: $b) { ... @include(if: $c) { title ... on Book @skip(if: $a) { id } ... on Named @skip(if: $b) { name } ... on Named @skip(if: $b) { name } } } } } }",
                "query($a: Boolean!, $b: Boolean!, $c: Boolean!) { item { ... @include(if: $a) { ... on Item @include(if: $b) { ... @include(if: $c) { ... on Named @skip(if: $a) { name } ... on Named @skip(if: $b) { name } } } } } }",
                "query($a: Boolean!, $b: Boolean!) { item { ... on Named @include(if: $a) { \
                     ... on Book @include(if: $b) { name } ... on Book @include(if: $b) { title } \
                     ... on Book @include(if: $b) { id } } } }",
                "query($a: Boolean!) { found { ... on Film @include(if: $a) { related { ... on Item { title } } } } }",
                "{ item { id @skip(if: true) ... on Named @include(if: false) { name } title } }",
                "{ ...A } fragment A on Query { item { ...B ...B } } \
                 fragment B on Item { title related { ...C } } fragment C on Named { name }",
            ] {
                let counted = counted(&expansion, query);
                let (size, listing) = hive(&graph, &expansion, query);
                assert!(counted.size >= size && counted.size <= size * 2, "{query}");
                assert_eq!(counted.listing, listing, "{query}");
            }
        }
    }

    /// Steps to copy `units`, and to look `looks` times.
    fn steps(units: u64, looks: u64) -> u64 {
        units * STEPS_PER_COPIED + looks * STEPS_PER_LOOK
    }

    #[test]
    fn counts_copies_that_are_dropped_again() {
        let graph = graph(&[ITEMS]);
        let expansion = expansion(&graph);
        for (query, copied) in [
            ("{ item { title related { title } } }", 0),
            // One type keeps the original, and only the types in both are looked at.
            ("{ item { ... on Named { name } } }", steps(1 + 1, 2 * 2)),
            ("{ item { ... on Book { title } } }", 0),
            // The fragment on `Song` is left out, unless it is in another one that is copied.
            (
                "{ item { ... on Named { ... on Song { title } } } }",
                steps(1, 2 * 2),
            ),
            (
                "{ item { ... on Named { ... on Item { ... on Song { title } } } } }",
                steps(1 + 3, 2 * 2 + 2 * (1 + 1)),
            ),
            // Flattened for the interface first, then copied for each of its four types.
            (
                "query($a: Boolean!) { item { ... @include(if: $a) { title id } } }",
                steps(3 * 2 + 3, 4 * 3),
            ),
            // Only the fragments for the object type itself are copied again.
            (
                "query($a: Boolean!) { item { ... @include(if: $a) { \
                     ... on Book { title } ... on Film { title id } } } }",
                steps(2 + 3 + 3, 4 * 3),
            ),
            // Three fragments stay apart for their conditions, and get another one around each of
            // them for every condition around them.
            (
                "query($a: Boolean!, $b: Boolean!, $c: Boolean!) { item { \
                     ... @include(if: $c) { ... @include(if: $b) { \
                         ... on Book @include(if: $a) { title } \
                         ... on Book @include(if: $a) { id } \
                         ... on Film @include(if: $a) { id } } } } }",
                steps(3 * 2 + 3 + 3 * 3 + 3, 2 * 4 * 4),
            ),
        ] {
            assert_eq!(counted(&expansion, query).flattening, copied, "{query}");
        }
    }

    #[test]
    fn limits_cover_work_for_every_object_type() {
        let doubled = |selected: &str| {
            let fragments = (1..=12)
                .map(|index| {
                    format!(
                        "fragment F{index} on Item {{ ...F{0} ...F{0} }} ",
                        index - 1
                    )
                })
                .collect::<String>();
            format!("fragment F0 on Item {{ {selected} }} {fragments}")
        };
        // What is for one object type is copied for all of them.
        let copied = format!(
            "query($a: Boolean!, $b: Boolean!) {{ item {{ ... @include(if: $a) {{ \
                 ... on Item @include(if: $b) {{ id ... on Item0 {{ ...F12 }} }} \
             }} }} }} {}",
            doubled("related { related { related { id } } }")
        );
        // Only selection sets on the interface, whose object types are listed.
        let listed = format!(
            "{{ item {{ ...F12 }} }} {}",
            doubled("related { related { related { related { related { id } } } } }")
        );
        for (types, refusal) in [(5, None), (150, Some(DocumentRefusal::ExpandedSize))] {
            let objects = (0..types)
                .map(|index| {
                    format!("type Item{index} implements Item {{ id: ID! related: Item }} ")
                })
                .collect::<String>();
            let graph = graph(&[&format!(
                "type Query {{ item: Item }} interface Item {{ id: ID! related: Item }} {objects}"
            )]);
            for query in [&copied, &listed] {
                let expanded = DocumentLimits::default().expand(
                    &document(query),
                    None,
                    Some(&graph.document_schema),
                );
                assert_eq!(expanded.err(), refusal, "{types}: {query}");
            }
        }
    }
}
