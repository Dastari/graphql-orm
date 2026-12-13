//! How much work GraphQL validation does for a document.
//!
//! Most validation rules read a document once. The rules counted here compare
//! parts of it with each other, or read a fragment again for each operation.
//! [`ValidationWork`] takes the steps the pinned `graphql-tools` rules take,
//! with the same memory of what they compared, but without their searches
//! through the schema. A test compares the two, so review this module whenever
//! that version changes.

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

use hive_router::graphql_tools::{
    parser::query::{
        Definition, Directive, Document, Field, FragmentDefinition, OperationDefinition, Selection,
        SelectionSet, Type, TypeCondition, Value,
    },
    static_graphql::schema,
};

use crate::document_limits::{
    DocumentRefusal, directives, name, selection_set, type_name, variable_definitions,
};

/// Units for comparing two fields that share a response name.
pub(crate) const COMPARISON: u64 = 64;

/// Units for collecting the fields of a selection set, and for each selection
/// read for it.
const SET: u64 = 64;
const READ: u64 = 16;

/// Units for looking a type up by name.
const TYPE: u64 = 32;

/// Units for finding that two fragments were compared before.
const REMEMBERED: u64 = 2;

/// Bytes of an error, next to its names: text, positions and allocations.
const ERROR_BYTES: u64 = 256;

/// Most bytes of conflicts that validation may build. A valid document has no
/// conflicts. One between nested selections is copied at each level.
const MAX_CONFLICT_BYTES: u64 = 1024 * 1024;

/// Most bytes of errors that the variables in shared fragments could lead to,
/// beyond the uses as written. Each operation checks them again.
const MAX_VARIABLE_BYTES: u64 = 8 * 1024 * 1024;

type Set = SelectionSet<'static, String>;

/// The types of the schema that requests are validated against.
pub(crate) struct ValidationSchema {
    indexes: HashMap<String, usize>,
    types: Vec<ValidatedType>,
    query: Option<usize>,
    mutation: Option<usize>,
    subscription: Option<usize>,
}

struct ValidatedType {
    name: String,
    is_object: bool,
    is_leaf: bool,
    fields: HashMap<String, FieldType>,
}

struct FieldType {
    /// List and non-null wrappers from the outside in.
    wrappers: Vec<Wrapper>,
    named: Option<usize>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Wrapper {
    List,
    NonNull,
}

impl ValidationSchema {
    pub(crate) fn new(document: &schema::Document) -> Self {
        let definitions = document
            .definitions
            .iter()
            .filter_map(|definition| match definition {
                schema::Definition::TypeDefinition(definition) => Some(definition),
                _ => None,
            })
            .collect::<Vec<_>>();
        let mut indexes = HashMap::new();
        for (index, definition) in definitions.iter().enumerate() {
            indexes.entry(definition.name().to_owned()).or_insert(index);
        }
        let types = definitions
            .iter()
            .map(|definition| {
                let fields = match definition {
                    schema::TypeDefinition::Object(object) => &object.fields[..],
                    schema::TypeDefinition::Interface(interface) => &interface.fields[..],
                    _ => &[],
                };
                ValidatedType {
                    name: definition.name().to_owned(),
                    is_object: definition.is_object_type(),
                    is_leaf: definition.is_leaf_type(),
                    fields: fields
                        .iter()
                        .map(|field| {
                            (
                                field.name.clone(),
                                FieldType::new(&field.field_type, &indexes),
                            )
                        })
                        .collect(),
                }
            })
            .collect();
        let root = |name: &String| indexes.get(name).copied();
        Self {
            query: root(&document.query_type().name),
            mutation: document
                .mutation_type()
                .and_then(|root_type| root(&root_type.name)),
            subscription: document
                .subscription_type()
                .and_then(|root_type| root(&root_type.name)),
            indexes,
            types,
        }
    }

    fn condition(&self, condition: &TypeCondition<'static, String>) -> Option<usize> {
        let TypeCondition::On(name) = condition;
        self.indexes.get(name).copied()
    }

    fn field(&self, parent: Option<usize>, name: &str) -> Option<&FieldType> {
        parent.and_then(|parent| self.types[parent].fields.get(name))
    }

    /// Whether the types of two fields cannot be merged.
    fn conflict(&self, left: &FieldType, right: &FieldType) -> bool {
        let leaf = |field: &FieldType| field.named.is_some_and(|named| self.types[named].is_leaf);
        left.wrappers != right.wrappers
            || ((leaf(left) || leaf(right)) && left.named != right.named)
    }
}

impl FieldType {
    fn new(mut field_type: &Type<'static, String>, indexes: &HashMap<String, usize>) -> Self {
        let mut wrappers = Vec::new();
        loop {
            match field_type {
                Type::NamedType(name) => {
                    return Self {
                        wrappers,
                        named: indexes.get(name).copied(),
                    };
                }
                Type::ListType(inner) => {
                    wrappers.push(Wrapper::List);
                    field_type = inner;
                }
                Type::NonNullType(inner) => {
                    wrappers.push(Wrapper::NonNull);
                    field_type = inner;
                }
            }
        }
    }
}

/// A field with the type it was selected on and its definition there.
#[derive(Clone, Copy)]
struct Member<'d> {
    field: &'d Field<'static, String>,
    parent: Option<usize>,
    definition: Option<&'d FieldType>,
    /// Units for comparing its arguments with equal ones.
    arguments: u64,
}

/// The fields of a selection set by response name, in the order they appear,
/// and the fragments it spreads. Inline fragments are part of the set.
#[derive(Default)]
struct Fields<'d> {
    indexes: HashMap<&'d str, usize>,
    groups: Vec<(&'d str, Vec<Member<'d>>)>,
    spreads: Vec<usize>,
    /// Units for collecting them.
    units: u64,
}

/// Errors that a comparison leads to.
#[derive(Clone, Copy, Default)]
struct Conflicts {
    count: u64,
    bytes: u64,
}

impl Conflicts {
    fn add(&mut self, other: Self) {
        self.count += other.count;
        self.bytes += other.bytes;
    }
}

/// What the rules that follow an operation into its fragments read in one
/// operation or fragment. Definitions that share a name count as one.
#[derive(Default)]
struct Scope {
    spreads: Vec<usize>,
    /// Selections and values.
    nodes: u64,
    /// Uses of variables, and the bytes of their names.
    uses: u64,
    use_bytes: u64,
    /// Variable definitions, and the longest name of their types.
    definitions: u64,
    type_bytes: u64,
}

/// Follows `OverlappingFieldsCanBeMerged`. The functions match its functions
/// one to one and are as deep as they are, so the caller must have refused
/// cycles and bounded the nesting.
pub(crate) struct ValidationWork<'d> {
    schema: &'d ValidationSchema,
    /// Every fragment name that is defined or spread.
    names: HashMap<&'d str, usize>,
    fragments: Vec<Option<&'d FragmentDefinition<'static, String>>>,
    /// Pairs of fragments already compared, and whether that was for fields
    /// that can never apply to one object.
    compared: HashMap<(usize, usize), bool>,
    fields: HashMap<(*const Set, Option<usize>), Rc<Fields<'d>>>,
    remaining: u64,
    /// Bytes of conflicts found so far.
    conflict_bytes: u64,
}

impl<'d> ValidationWork<'d> {
    pub(crate) fn new(
        schema: &'d ValidationSchema,
        document: &'d Document<'static, String>,
        units: u64,
    ) -> Self {
        let mut work = Self {
            schema,
            names: HashMap::new(),
            fragments: Vec::new(),
            compared: HashMap::new(),
            fields: HashMap::new(),
            remaining: units,
            conflict_bytes: 0,
        };
        for definition in &document.definitions {
            if let Definition::Fragment(fragment) = definition {
                let index = work.name(&fragment.name);
                work.fragments[index] = Some(fragment);
            }
        }
        work
    }

    fn spend(&mut self, units: u64) -> Result<(), DocumentRefusal> {
        self.remaining = self
            .remaining
            .checked_sub(units)
            .ok_or(DocumentRefusal::Overlap)?;
        Ok(())
    }

    /// Checks the work that validation does for `document`.
    pub(crate) fn check(
        &mut self,
        document: &'d Document<'static, String>,
    ) -> Result<(), DocumentRefusal> {
        self.operations(document)?;
        self.compare(document).map(drop)
    }

    /// Counts what following each operation into its fragments takes.
    fn operations(
        &mut self,
        document: &'d Document<'static, String>,
    ) -> Result<(), DocumentRefusal> {
        let mut fragments = HashMap::<usize, Scope>::new();
        let mut operations = HashMap::<Option<&str>, Scope>::new();
        for definition in &document.definitions {
            match definition {
                Definition::Fragment(fragment) => {
                    let name = self.name(&fragment.name);
                    let scope = fragments.entry(name).or_default();
                    self.read(scope, &fragment.directives, &fragment.selection_set);
                }
                Definition::Operation(operation) => {
                    let scope = operations.entry(name(operation)).or_default();
                    for variable in variable_definitions(operation) {
                        scope.definitions += 1;
                        scope.type_bytes = scope
                            .type_bytes
                            .max(type_name(&variable.var_type).len() as u64);
                    }
                    self.read(scope, directives(operation), selection_set(operation));
                }
            }
        }

        let mut reached_before = HashSet::new();
        let mut variable_bytes = 0;
        for definition in &document.definitions {
            let Definition::Operation(operation) = definition else {
                continue;
            };
            let name = name(operation);
            let is_subscription = matches!(operation, OperationDefinition::Subscription(_));
            if is_subscription && let Some(root) = self.schema.subscription {
                // `SingleFieldSubscriptions` copies the type.
                self.spend(READ * self.schema.types[root].fields.len() as u64)?;
            }
            let root = &operations[&name];
            let error_bytes =
                ERROR_BYTES + root.type_bytes + name.map_or(0, |name| name.len() as u64);
            let mut reached = HashSet::new();
            let mut pending = vec![(None, root)];
            while let Some((index, scope)) = pending.pop() {
                self.spend(scope.uses * (READ + root.definitions / 16))?;
                if is_subscription {
                    // It copies the fields as well.
                    self.spend(READ * scope.nodes)?;
                }
                if index.is_some_and(|index| !reached_before.insert(index)) {
                    variable_bytes += scope.uses * error_bytes + scope.use_bytes;
                    if variable_bytes > MAX_VARIABLE_BYTES {
                        return Err(DocumentRefusal::VariableUses);
                    }
                }
                self.spend(READ * scope.spreads.len() as u64)?;
                for &spread in &scope.spreads {
                    if reached.insert(spread)
                        && let Some(fragment) = fragments.get(&spread)
                    {
                        self.spend(READ)?;
                        pending.push((Some(spread), fragment));
                    }
                }
            }
        }
        Ok(())
    }

    fn read(
        &mut self,
        scope: &mut Scope,
        directives: &'d [Directive<'static, String>],
        set: &'d Set,
    ) {
        let mut sets = vec![set];
        let mut values = Vec::new();
        let read_directives =
            |directives: &'d [Directive<'static, String>],
             values: &mut Vec<&'d Value<'static, String>>| {
                for directive in directives {
                    values.extend(directive.arguments.iter().map(|(_, value)| value));
                }
            };
        read_directives(directives, &mut values);
        while let Some(set) = sets.pop() {
            for selection in &set.items {
                scope.nodes += 1;
                match selection {
                    Selection::Field(field) => {
                        read_directives(&field.directives, &mut values);
                        values.extend(field.arguments.iter().map(|(_, value)| value));
                        sets.push(&field.selection_set);
                    }
                    Selection::InlineFragment(fragment) => {
                        read_directives(&fragment.directives, &mut values);
                        sets.push(&fragment.selection_set);
                    }
                    Selection::FragmentSpread(spread) => {
                        read_directives(&spread.directives, &mut values);
                        let name = self.name(&spread.fragment_name);
                        scope.spreads.push(name);
                    }
                }
            }
        }
        while let Some(value) = values.pop() {
            scope.nodes += 1;
            match value {
                Value::Variable(name) => {
                    scope.uses += 1;
                    scope.use_bytes += name.len() as u64;
                }
                Value::String(text) => scope.nodes += text.len() as u64 / 64,
                Value::List(items) => values.extend(items),
                Value::Object(entries) => {
                    values.extend(entries.iter().map(|(_, value)| value));
                }
                _ => {}
            }
        }
    }

    /// Counts what comparing the selections of `document` takes. Returns how
    /// many conflicts validation will report.
    fn compare(&mut self, document: &'d Document<'static, String>) -> Result<u64, DocumentRefusal> {
        let mut count = 0;
        for definition in &document.definitions {
            let (root, set) = match definition {
                Definition::Fragment(fragment) => (
                    self.schema.condition(&fragment.type_condition),
                    &fragment.selection_set,
                ),
                Definition::Operation(operation) => (
                    match operation {
                        OperationDefinition::Query(_) | OperationDefinition::SelectionSet(_) => {
                            self.schema.query
                        }
                        OperationDefinition::Mutation(_) => self.schema.mutation,
                        OperationDefinition::Subscription(_) => self.schema.subscription,
                    },
                    selection_set(operation),
                ),
            };
            // Parents come before their children, in document order.
            let mut pending = vec![(root, set)];
            while let Some((parent, set)) = pending.pop() {
                let conflicts = self.within_selection_set(parent, set)?;
                count += conflicts.count;
                for selection in set.items.iter().rev() {
                    match selection {
                        Selection::Field(field) if !field.selection_set.items.is_empty() => {
                            let output = self
                                .schema
                                .field(parent, &field.name)
                                .and_then(|definition| definition.named);
                            pending.push((output, &field.selection_set));
                        }
                        Selection::InlineFragment(fragment) => {
                            let output = fragment
                                .type_condition
                                .as_ref()
                                .map_or(parent, |condition| self.schema.condition(condition));
                            pending.push((output, &fragment.selection_set));
                        }
                        Selection::Field(_) | Selection::FragmentSpread(_) => {}
                    }
                }
            }
        }
        Ok(count)
    }

    fn name(&mut self, name: &'d str) -> usize {
        let next = self.fragments.len();
        let index = *self.names.entry(name).or_insert(next);
        if index == next {
            self.fragments.push(None);
        }
        index
    }

    /// `get_fields_and_fragment_names`, which collects anew each time.
    fn fields(
        &mut self,
        parent: Option<usize>,
        set: &'d Set,
    ) -> Result<Rc<Fields<'d>>, DocumentRefusal> {
        let key = (std::ptr::from_ref(set), parent);
        if let Some(fields) = self.fields.get(&key).cloned() {
            self.spend(fields.units)?;
            return Ok(fields);
        }
        let mut fields = Fields {
            units: SET,
            ..Fields::default()
        };
        let mut reading = vec![(parent, set.items.iter())];
        while let Some((parent, items)) = reading.last_mut() {
            let parent = *parent;
            let Some(selection) = items.next() else {
                reading.pop();
                continue;
            };
            fields.units += READ;
            match selection {
                Selection::Field(field) => {
                    let response_name = field.alias.as_ref().unwrap_or(&field.name).as_str();
                    let next = fields.groups.len();
                    let group = *fields.indexes.entry(response_name).or_insert(next);
                    if group == next {
                        fields.groups.push((response_name, Vec::new()));
                    }
                    fields.groups[group].1.push(Member {
                        field,
                        parent,
                        definition: self.schema.field(parent, &field.name),
                        arguments: argument_units(&field.arguments),
                    });
                }
                Selection::FragmentSpread(spread) => {
                    let name = self.name(&spread.fragment_name);
                    // The rule searches its list for each spread.
                    fields.units += fields.spreads.len() as u64 / 16;
                    if !fields.spreads.contains(&name) {
                        fields.spreads.push(name);
                    }
                }
                Selection::InlineFragment(fragment) => {
                    let inner = fragment.type_condition.as_ref().and_then(|condition| {
                        fields.units += TYPE;
                        self.schema.condition(condition)
                    });
                    reading.push((inner.or(parent), fragment.selection_set.items.iter()));
                }
            }
        }
        self.spend(fields.units)?;
        let fields = Rc::new(fields);
        self.fields.insert(key, fields.clone());
        Ok(fields)
    }

    fn fragment_fields(
        &mut self,
        fragment: &'d FragmentDefinition<'static, String>,
    ) -> Result<Rc<Fields<'d>>, DocumentRefusal> {
        self.spend(TYPE)?;
        let parent = self.schema.condition(&fragment.type_condition);
        self.fields(parent, &fragment.selection_set)
    }

    /// `find_conflicts_within_selection_set`
    fn within_selection_set(
        &mut self,
        parent: Option<usize>,
        set: &'d Set,
    ) -> Result<Conflicts, DocumentRefusal> {
        let mut conflicts = Conflicts::default();
        let mut visited = HashSet::new();
        let fields = self.fields(parent, set)?;
        for (name, members) in &fields.groups {
            for (index, first) in members.iter().enumerate() {
                for second in &members[index + 1..] {
                    conflicts.add(self.field_pair(name, first, second, false, &mut visited)?);
                }
            }
        }
        for (index, &first) in fields.spreads.iter().enumerate() {
            conflicts.add(self.fields_and_fragment(&fields, first, false, &mut visited)?);
            for &second in &fields.spreads[index + 1..] {
                conflicts.add(self.fragment_pair(first, second, false, &mut visited)?);
            }
        }
        Ok(conflicts)
    }

    /// `find_conflict`
    fn field_pair(
        &mut self,
        name: &str,
        first: &Member<'d>,
        second: &Member<'d>,
        parents_exclusive: bool,
        visited: &mut HashSet<usize>,
    ) -> Result<Conflicts, DocumentRefusal> {
        self.spend(COMPARISON)?;
        let types = &self.schema.types;
        let exclusive = parents_exclusive
            || matches!((first.parent, second.parent), (Some(first), Some(second))
                if first != second && types[first].is_object && types[second].is_object);
        let names = (name.len() + first.field.name.len() + second.field.name.len()) as u64;
        if !exclusive {
            if first.field.name != second.field.name {
                return self.error(names);
            }
            self.spend(first.arguments.max(second.arguments))?;
            if !same_arguments(first.field, second.field) {
                return self.error(names);
            }
        }
        if let (Some(left), Some(right)) = (first.definition, second.definition)
            && self.schema.conflict(left, right)
        {
            let type_name = |field: &FieldType| {
                field.named.map_or(0, |named| types[named].name.len()) + field.wrappers.len() * 2
            };
            return self.error(names + (type_name(left) + type_name(right)) as u64);
        }
        let (left, right) = (&first.field.selection_set, &second.field.selection_set);
        if left.items.is_empty() || right.items.is_empty() {
            return Ok(Conflicts::default());
        }
        let output = |member: &Member<'_>| member.definition.and_then(|field| field.named);
        let (left_type, right_type) = (output(first), output(second));
        let nested = self
            .between_sub_selection_sets(exclusive, left_type, left, right_type, right, visited)?;
        if nested.count == 0 {
            return Ok(nested);
        }
        // `subfield_conflicts` copies every nested reason.
        self.error(names + nested.bytes)
    }

    fn error(&mut self, names: u64) -> Result<Conflicts, DocumentRefusal> {
        let bytes = names + ERROR_BYTES;
        self.conflict_bytes += bytes;
        if self.conflict_bytes > MAX_CONFLICT_BYTES {
            return Err(DocumentRefusal::Conflicts);
        }
        Ok(Conflicts { count: 1, bytes })
    }

    /// `find_conflicts_between_sub_selection_sets`
    fn between_sub_selection_sets(
        &mut self,
        exclusive: bool,
        left_type: Option<usize>,
        left: &'d Set,
        right_type: Option<usize>,
        right: &'d Set,
        visited: &mut HashSet<usize>,
    ) -> Result<Conflicts, DocumentRefusal> {
        self.spend(2 * TYPE)?;
        let left = self.fields(left_type, left)?;
        let right = self.fields(right_type, right)?;
        let mut conflicts = self.between_fields(exclusive, &left, &right, visited)?;
        for &name in &right.spreads {
            conflicts.add(self.fields_and_fragment(&left, name, exclusive, visited)?);
        }
        for &name in &left.spreads {
            conflicts.add(self.fields_and_fragment(&right, name, exclusive, visited)?);
        }
        for &first in &left.spreads {
            for &second in &right.spreads {
                conflicts.add(self.fragment_pair(first, second, exclusive, visited)?);
            }
        }
        Ok(conflicts)
    }

    /// `collect_conflicts_between_fields_and_fragment`
    fn fields_and_fragment(
        &mut self,
        fields: &Rc<Fields<'d>>,
        name: usize,
        exclusive: bool,
        visited: &mut HashSet<usize>,
    ) -> Result<Conflicts, DocumentRefusal> {
        let Some(fragment) = self.fragments[name] else {
            self.spend(REMEMBERED)?;
            return Ok(Conflicts::default());
        };
        let other = self.fragment_fields(fragment)?;
        if other.spreads.contains(&name) {
            return Ok(Conflicts::default());
        }
        let mut conflicts = self.between_fields(exclusive, fields, &other, visited)?;
        for &nested in &other.spreads {
            // The rule searches a list here as well.
            self.spend(REMEMBERED + visited.len() as u64 / 16)?;
            if !visited.insert(nested) {
                return Ok(conflicts);
            }
            conflicts.add(self.fields_and_fragment(fields, nested, exclusive, visited)?);
        }
        Ok(conflicts)
    }

    /// `collect_conflicts_between_fragments`
    fn fragment_pair(
        &mut self,
        first: usize,
        second: usize,
        exclusive: bool,
        visited: &mut HashSet<usize>,
    ) -> Result<Conflicts, DocumentRefusal> {
        self.spend(REMEMBERED)?;
        if first == second {
            return Ok(Conflicts::default());
        }
        let pair = (first.min(second), first.max(second));
        if self
            .compared
            .get(&pair)
            .is_some_and(|&compared_exclusive| exclusive || !compared_exclusive)
        {
            return Ok(Conflicts::default());
        }
        // Remembering the pair counts as well.
        self.spend(COMPARISON)?;
        self.compared.insert(pair, exclusive);
        let (Some(left), Some(right)) = (self.fragments[first], self.fragments[second]) else {
            return Ok(Conflicts::default());
        };
        let left = self.fragment_fields(left)?;
        let right = self.fragment_fields(right)?;
        let mut conflicts = self.between_fields(exclusive, &left, &right, visited)?;
        for &nested in &right.spreads {
            conflicts.add(self.fragment_pair(first, nested, exclusive, visited)?);
        }
        for &nested in &left.spreads {
            conflicts.add(self.fragment_pair(nested, second, exclusive, visited)?);
        }
        Ok(conflicts)
    }

    /// `collect_conflicts_between`
    fn between_fields(
        &mut self,
        exclusive: bool,
        left: &Fields<'d>,
        right: &Fields<'d>,
        visited: &mut HashSet<usize>,
    ) -> Result<Conflicts, DocumentRefusal> {
        let mut conflicts = Conflicts::default();
        self.spend(left.groups.len() as u64)?;
        for (name, members) in &left.groups {
            let Some(&group) = right.indexes.get(name) else {
                continue;
            };
            for first in members {
                for second in &right.groups[group].1 {
                    conflicts.add(self.field_pair(name, first, second, exclusive, visited)?);
                }
            }
        }
        Ok(conflicts)
    }
}

/// `is_same_arguments`
fn same_arguments(left: &Field<'static, String>, right: &Field<'static, String>) -> bool {
    left.arguments.len() == right.arguments.len()
        && left.arguments.iter().all(|(name, value)| {
            right
                .arguments
                .iter()
                .find(|(other, _)| other == name)
                .is_some_and(|(_, other)| value.compare(other))
        })
}

/// Units for comparing `arguments` with equal ones. The rule searches the
/// names of arguments and of object fields, and compares each value that has
/// the name.
fn argument_units(arguments: &[(String, Value<'static, String>)]) -> u64 {
    let mut quarters = square(arguments.len()) / 4;
    let mut pending = arguments
        .iter()
        .map(|(_, value)| (value, 1_u64))
        .collect::<Vec<_>>();
    while let Some((value, times)) = pending.pop() {
        let own = match value {
            Value::String(text) => text.len() / 64,
            Value::List(values) => {
                pending.extend(values.iter().map(|value| (value, times)));
                0
            }
            Value::Object(entries) => {
                let mut same = HashMap::<&str, u64>::new();
                for (name, _) in entries {
                    *same.entry(name).or_default() += 1;
                }
                pending.extend(
                    entries
                        .iter()
                        .map(|(name, value)| (value, times.saturating_mul(same[name.as_str()]))),
                );
                square(entries.len()) as usize / 4
            }
            _ => 0,
        };
        quarters = quarters.saturating_add(times.saturating_mul(1 + own as u64));
    }
    quarters / 4
}

fn square(count: usize) -> u64 {
    (count as u64).saturating_mul(count as u64)
}

#[cfg(test)]
mod tests {
    use hive_router::graphql_tools::{
        parser::{parse_query, parse_schema},
        validation::{
            rules::OverlappingFieldsCanBeMerged,
            validate::{ValidationPlan, validate},
        },
    };

    use super::*;

    const SCHEMA: &str = r#"
        schema { query: Query mutation: Change subscription: Events }
        type Query { item(id: ID, filter: Filter): Item items: [Item!]! found: Found book: Book text: String }
        type Change { update(text: String): Item }
        type Events { changed: Item }
        interface Item { id: ID! title: String related: Item owner: User }
        type Book implements Item { id: ID! title: String related: Item owner: User size: Int pages: Int }
        type Film implements Item { id: ID! title: String related: Film owner: User label: String size: Size }
        type User { id: ID! name: String friends: [User!] item: Item }
        enum Size { SMALL LARGE }
        union Found = Book | Film | User
        input Filter { text: String any: [Filter!] }
    "#;

    fn schema() -> schema::Document {
        parse_schema::<String>(SCHEMA).unwrap().into_static()
    }

    fn document(query: &str) -> Document<'static, String> {
        parse_query::<String>(query).unwrap().into_static()
    }

    fn check(query: &str, comparisons: u64) -> Result<(), DocumentRefusal> {
        let schema = ValidationSchema::new(&schema());
        let document = document(query);
        ValidationWork::new(&schema, &document, comparisons * COMPARISON).check(&document)
    }

    /// The conflicts counted here and the messages of the pinned rule.
    fn conflicts(schema: &schema::Document, query: &str) -> (u64, u64, Vec<String>) {
        let document = document(query);
        let indexed = ValidationSchema::new(schema);
        let mut work = ValidationWork::new(&indexed, &document, u64::MAX);
        let count = work.compare(&document).unwrap();
        let plan = ValidationPlan::from(vec![Box::new(OverlappingFieldsCanBeMerged::new())]);
        let messages = validate(schema, &document, &plan)
            .into_iter()
            .map(|error| error.message)
            .collect();
        (count, work.conflict_bytes, messages)
    }

    fn assert_same_conflicts(schema: &schema::Document, query: &str) -> usize {
        let (count, bytes, messages) = conflicts(schema, query);
        assert_eq!(count, messages.len() as u64, "{query}\n{messages:#?}");
        let text = messages.iter().map(String::len).sum::<usize>() as u64;
        assert!(bytes >= text, "{bytes} < {text}: {query}");
        messages.len()
    }

    #[test]
    fn finds_the_conflicts_that_validation_reports() {
        let schema = schema();
        for (expected, query) in [
            (0, "{ item { id id title } item { id } }"),
            (1, "{ a: text a: __typename }"),
            (1, "{ item(id: 1) { id } item(id: 2) { id } }"),
            (0, "{ item(id: 1) { id } item(id: 1) { title } }"),
            (1, "{ item { a: id } item { a: title } }"),
            (
                3,
                "{ item { a: id } item { a: title } item { a: related { id } } }",
            ),
            // Different object types never apply together.
            (
                0,
                "{ found { ... on Book { a: id } ... on User { a: id } } }",
            ),
            (
                0,
                "{ found { ... on Book { a: title } ... on User { a: name } } }",
            ),
            (1, "{ found { ... on Book { size } ... on Film { size } } }"),
            (
                1,
                "{ found { ... on Item { a: id } ... on User { a: name } } }",
            ),
            (
                1,
                "{ found { ...A ...B } } fragment A on Book { a: size } fragment B on Film { a: size }",
            ),
            (
                2,
                "{ item { ...A ...B } } fragment A on Item { a: id related { ...B } } \
                 fragment B on Item { a: title related { a: id } }",
            ),
            // Unknown names.
            (
                0,
                "{ ...Missing ...Other missing { id } ... on Missing { id } }",
            ),
            (1, "mutation { update { a: id a: title } }"),
            (1, "subscription { changed { ... { a: id } a: title } }"),
            (
                2,
                "query A { text ...F } query B { ...F } fragment F on Query { a: text a: book { id } }",
            ),
        ] {
            let found = assert_same_conflicts(&schema, query);
            // Validation reads a fragment once itself and once per spread.
            assert!(found >= expected.min(1), "{found} {expected}: {query}");
            assert_eq!(found == 0, expected == 0, "{found} {expected}: {query}");
        }
    }

    /// Writes a selection set from the bits of `random`.
    fn write_set(
        random: &mut impl FnMut(u64) -> u64,
        fragments: std::ops::Range<u64>,
        depth: usize,
        out: &mut String,
    ) {
        out.push_str("{ ");
        for _ in 0..=random(4) {
            let alias = ["", "", "a: ", "b: "][random(4) as usize];
            match random(8) {
                0 | 1 if !fragments.is_empty() => {
                    let index = fragments.start + random(fragments.end - fragments.start);
                    out.push_str(&format!("...F{index} "));
                }
                2 if depth > 0 => {
                    let on = [
                        "",
                        "on Item ",
                        "on Book ",
                        "on Film ",
                        "on User ",
                        "on Missing ",
                    ];
                    out.push_str(&format!("... {}", on[random(6) as usize]));
                    write_set(random, fragments.clone(), depth - 1, out);
                }
                3..=5 if depth > 0 => {
                    let name = ["item", "related", "owner", "found", "friends", "items"];
                    let arguments = ["", "", "(id: 1)", "(id: 2)"][random(4) as usize];
                    out.push_str(&format!("{alias}{}{arguments} ", name[random(6) as usize]));
                    write_set(random, fragments.clone(), depth - 1, out);
                }
                _ => {
                    let name = ["id", "title", "size", "name", "__typename"];
                    out.push_str(&format!("{alias}{} ", name[random(5) as usize]));
                }
            }
        }
        out.push_str("} ");
    }

    #[test]
    fn finds_the_conflicts_of_random_documents() {
        let schema = schema();
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = |below: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 16) % below
        };
        let (mut valid, mut invalid) = (0, 0);
        for _ in 0..400 {
            let fragments = random(6);
            let mut query = String::from("query ");
            write_set(&mut random, 0..fragments, 4, &mut query);
            for index in 0..fragments {
                let on = ["Query", "Item", "Book", "Film", "User"][random(5) as usize];
                query.push_str(&format!("fragment F{index} on {on} "));
                // Later fragments only, so there are no cycles.
                write_set(&mut random, index + 1..fragments, 3, &mut query);
            }
            if assert_same_conflicts(&schema, &query) == 0 {
                valid += 1;
            } else {
                invalid += 1;
            }
        }
        assert!(valid > 20 && invalid > 50, "{valid} {invalid}");
    }

    #[test]
    fn overlap_limit_counts_comparisons() {
        let fields = |count: usize| format!("{{ {} }}", "text ".repeat(count));
        // 100 fields make 4,950 pairs.
        assert_eq!(check(&fields(100), 5_100), Ok(()));
        assert_eq!(check(&fields(100), 4_900), Err(DocumentRefusal::Overlap));
        // Different response names do not overlap.
        let distinct = (0..3_000)
            .map(|index| format!("a{index}: text "))
            .collect::<String>();
        assert_eq!(check(&format!("{{ {distinct} }}"), 1_000), Ok(()));
        // Two fragments are compared once, however often both are spread.
        let spread = format!(
            "{{ {} }} fragment A on Item {{ id title }} fragment B on Item {{ id title }}",
            "items { ...A ...B } ".repeat(60)
        );
        assert_eq!(check(&spread, 40_000), Ok(()));
        // Every operation and unused fragment is validated.
        for query in [
            format!("query A {{ text }} query B {}", fields(100)),
            format!("{{ text }} fragment F on Query {}", fields(100)),
        ] {
            assert_eq!(check(&query, 5_100), Ok(()));
            assert_eq!(check(&query, 4_900), Err(DocumentRefusal::Overlap));
        }
    }

    #[test]
    fn conflict_limit_accepts_every_valid_document() {
        let aliased = |second: &str| {
            let books = "... on Book { a: title b: owner { c: id } } ".repeat(20);
            let others =
                format!("... on {second} {{ a: label b: related {{ c: id }} }} ").repeat(20);
            format!(
                "{{ {} }}",
                format!("found {{ {books} {others} }} ").repeat(6)
            )
        };
        let budget = 1_000_000;
        // One response name may stand for different fields on object types that
        // cannot both apply. On an interface it conflicts.
        assert_eq!(conflicts(&schema(), &aliased("Film")).0, 0);
        assert_eq!(check(&aliased("Film"), budget), Ok(()));
        assert_eq!(
            check(&aliased("Item"), budget),
            Err(DocumentRefusal::Conflicts)
        );
        // A few conflicts are left for validation to report.
        assert_eq!(
            check("{ a: text a: __typename b: text b: book { id } }", budget),
            Ok(())
        );
    }

    #[test]
    fn conflict_limit_bounds_what_validation_reports() {
        let schema = schema();
        let query = |blocks: usize, fields: usize| {
            let set = (0..fields)
                .map(|index| format!("a: {} ", ["id", "title"][index % 2]))
                .collect::<String>();
            format!("{{ {} }}", format!("item {{ {set} }} ").repeat(blocks))
        };
        let (mut accepted, mut refused) = (0, 0);
        for blocks in 1..12 {
            for fields in [2, 4, 8, 16] {
                let query = query(blocks, fields);
                if check(&query, 1_000_000).is_ok() {
                    accepted += 1;
                    let (.., messages) = conflicts(&schema, &query);
                    let text = messages.iter().map(String::len).sum::<usize>();
                    assert!(text as u64 <= MAX_CONFLICT_BYTES, "{text}");
                } else {
                    refused += 1;
                    assert_eq!(check(&query, 1_000_000), Err(DocumentRefusal::Conflicts));
                }
            }
        }
        assert!(accepted > 5 && refused > 5, "{accepted} {refused}");
    }

    #[test]
    fn operations_count_the_variables_of_shared_fragments() {
        let query = |operations: usize, uses: usize| {
            let operations = (0..operations)
                .map(|index| format!("query Q{index}($id: ID) {{ ...F }} "))
                .collect::<String>();
            let uses = (0..uses)
                .map(|index| format!("a{index}: item(id: $id) {{ id }} "))
                .collect::<String>();
            format!("{operations} fragment F on Query {{ {uses} }}")
        };
        assert_eq!(check(&query(150, 100), 100_000), Ok(()));
        assert_eq!(
            check(&query(300, 200), 1_000_000),
            Err(DocumentRefusal::VariableUses)
        );
        // The uses of one operation are as written.
        assert_eq!(check(&query(1, 40_000), 100_000), Ok(()));
        // Each subscription copies its fields.
        let subscriptions = query(300, 500)
            .replace("query", "subscription")
            .replace("($id: ID)", "")
            .replace("(id: $id)", "")
            .replace("Query", "Events");
        assert_eq!(check(&subscriptions, 10_000), Err(DocumentRefusal::Overlap));
        assert_eq!(check(&subscriptions, 400_000), Ok(()));
    }

    #[test]
    fn arguments_count_towards_comparisons() {
        let with = |argument: &str| {
            let field = format!("item(filter: {{text: \"a\" any: [{argument}]}}) {{ id }} ");
            format!("{{ {} }}", field.repeat(20))
        };
        let short = with("{text: \"b\"}");
        let long = with(&"{text: \"b\"} ".repeat(2_000));
        assert_eq!(check(&short, 2_500), Ok(()));
        assert_eq!(check(&long, 2_500), Err(DocumentRefusal::Overlap));
        assert_eq!(check(&long, 10_000), Ok(()));
    }
}
