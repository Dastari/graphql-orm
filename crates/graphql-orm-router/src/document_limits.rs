//! Limits on a parsed GraphQL document, checked before validation and planning.
//!
//! The configured request limits describe the operation a client wrote or the
//! operation that remains after normalization. These limits cover the document
//! in between, where fragment spreads are followed and repeated selections are
//! compared. They are loose on purpose: `max_fields`, `max_depth` and the token
//! limit are how a host makes the router strict.

use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashMap},
    ops::RangeInclusive,
    sync::{Arc, Mutex, PoisonError, Weak},
};

use hive_router::{
    executor::introspection::schema::SchemaMetadata,
    graphql_tools::{
        ast::{OperationVisitor, OperationVisitorContext},
        parser::query::{
            Definition, Directive, Document, Field, FragmentDefinition, OperationDefinition,
            Selection, SelectionSet, Type, TypeCondition, Value, VariableDefinition,
        },
        validation::{
            rules::{ValidationRule, ValidationVisitor},
            utils::{ValidationError, ValidationErrorContext},
        },
    },
    query_planner::planner::Planner,
};

use crate::{
    config::RequestLimits,
    type_expansion::{Expanded, TypeExpansion},
    validation_work::{COMPARISON, ValidationSchema, ValidationWork},
};

/// Most selection sets that may enclose a selection once fragment spreads are
/// followed, and how far a raised `max_depth` can raise it.
const NESTING: RangeInclusive<usize> = 256..=512;

/// How far fragments and object types may expand a document beyond the size it
/// was written with, in the units of [`Size::units`], and how far a raised
/// `max_fields` can raise it.
const EXPANSION: RangeInclusive<u64> = 80_000..=200_000;

/// Expansion allowed for each field of `max_fields`.
const EXPANSION_PER_FIELD: u64 = 160;

/// Most comparisons between overlapping selections, and how far a raised
/// `max_fields` can raise it.
const COMPARISONS: RangeInclusive<u64> = 250_000..=500_000;

/// Comparisons allowed for each field of `max_fields`.
const COMPARISONS_PER_FIELD: u64 = 500;

/// Most steps that comparing the copies of fields takes, and how far a raised
/// `max_fields` can raise it. A million steps take up to four milliseconds on an otherwise idle
/// core.
const COPY_STEPS: RangeInclusive<u64> = 50_000_000..=150_000_000;

/// Steps allowed for each field of `max_fields`.
const COPY_STEPS_PER_FIELD: u64 = 100_000;

/// Longest GraphQL name in bytes.
const MAX_NAME_BYTES: usize = 1_024;

/// Introspection lists that may be nested in each other. The standard
/// introspection query nests one.
const INTROSPECTION_LISTS: usize = 2;

/// Bytes of names and strings that count as one selection.
const BYTES_PER_UNIT: u64 = 64;

/// Results that [`CheckedDocuments`] keeps at least, and half of what it keeps
/// at most. Hive keeps 1,000 parsed documents.
const CHECKED_DOCUMENTS: usize = 1_024;

/// Why a document is refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DocumentRefusal {
    Nesting,
    FragmentCycle,
    ExpandedSize,
    Overlap,
    Conflicts,
    VariableUses,
    NameLength,
    IntrospectionNesting,
    UntypedIntrospectionFragment,
    /// The configured `max_fields`.
    Fields,
    /// [`crate::plan_limits::MAX_PLAN_PATHS`], checked just before planning.
    MutationPlan,
    /// [`crate::plan_limits::requires_with_several_keys`], checked just before planning.
    RequiresPlan,
}

impl DocumentRefusal {
    pub(crate) const ALL: [Self; 12] = [
        Self::Nesting,
        Self::FragmentCycle,
        Self::ExpandedSize,
        Self::Overlap,
        Self::Conflicts,
        Self::VariableUses,
        Self::NameLength,
        Self::IntrospectionNesting,
        Self::UntypedIntrospectionFragment,
        Self::Fields,
        Self::MutationPlan,
        Self::RequiresPlan,
    ];

    /// Distinct error codes returned by [`Self::code`] across [`Self::ALL`].
    pub(crate) const CODES: [&str; 2] = ["OPERATION_LIMIT_EXCEEDED", "GRAPHQL_VALIDATION_FAILED"];

    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::Nesting => "GraphQL operation exceeds the nesting limit",
            Self::FragmentCycle => "GraphQL fragments must not spread themselves",
            Self::ExpandedSize => "GraphQL operation exceeds the size limit for expanded fragments",
            Self::Overlap => "GraphQL operation exceeds the limit for overlapping selections",
            Self::Conflicts => "GraphQL document exceeds the limit for conflicting selections",
            Self::VariableUses => "GraphQL document exceeds the limit for shared variable uses",
            Self::NameLength => "GraphQL document contains a name that is too long",
            Self::IntrospectionNesting => "GraphQL introspection exceeds the nesting limit",
            Self::UntypedIntrospectionFragment => {
                "GraphQL introspection inline fragments must include a type condition"
            }
            Self::Fields => "GraphQL operation exceeds the configured field limit",
            Self::MutationPlan => {
                "GraphQL mutation has too many root fields that need several subgraph requests"
            }
            Self::RequiresPlan => {
                "GraphQL operation selects a field with @requires on a type with more than one key"
            }
        }
    }

    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::FragmentCycle | Self::UntypedIntrospectionFragment => "GRAPHQL_VALIDATION_FAILED",
            _ => "OPERATION_LIMIT_EXCEEDED",
        }
    }
}

/// The parts of one supergraph that the limits need.
pub(crate) struct DocumentSchema {
    pub(crate) expansion: TypeExpansion,
    validation: ValidationSchema,
    /// Belongs to the supergraph, so a new one checks every document again.
    checked: Mutex<CheckedDocuments>,
}

impl DocumentSchema {
    pub(crate) fn new(planner: &Planner, schema: &SchemaMetadata) -> Self {
        Self {
            expansion: TypeExpansion::new(planner.supergraph(), schema),
            validation: ValidationSchema::new(&planner.consumer_schema.document),
            checked: Mutex::default(),
        }
    }
}

/// A parsed document, the operation that runs and the limits it was checked
/// against. The document is the one Hive goes on with and not the text of the
/// request, because Hive finds its parsed documents by a hash that does not
/// prove which text they came from. The address stays taken for as long as the
/// entry holds its [`Weak`] reference, so it never stands for another document.
type CheckedKey = (usize, Option<usize>, DocumentLimits);

/// Results of earlier checks. New results push out those that were not used for
/// longest, in two halves. A result keeps nothing of the document itself.
#[derive(Default)]
struct CheckedDocuments {
    recent: HashMap<CheckedKey, CheckedDocument>,
    older: HashMap<CheckedKey, CheckedDocument>,
}

struct CheckedDocument {
    _address: Weak<Document<'static, String>>,
    result: Result<(), DocumentRefusal>,
}

impl CheckedDocuments {
    fn get(&mut self, key: &CheckedKey) -> Option<Result<(), DocumentRefusal>> {
        if let Some(checked) = self.recent.get(key) {
            return Some(checked.result);
        }
        let checked = self.older.remove(key)?;
        let result = checked.result;
        self.insert(*key, checked);
        Some(result)
    }

    fn insert(&mut self, key: CheckedKey, checked: CheckedDocument) {
        if self.recent.len() >= CHECKED_DOCUMENTS {
            self.older = std::mem::take(&mut self.recent);
        }
        self.recent.insert(key, checked);
    }
}

/// The document limits that follow from the configured request limits.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct DocumentLimits {
    nesting: usize,
    expansion: u64,
    comparisons: u64,
    copy_steps: u64,
    max_fields: usize,
}

/// What a document that is within the limits expands to.
pub(crate) struct Expansion {
    /// Units of the whole document as written.
    written: u64,
    /// What the selected operation expands to, if there is a schema.
    #[cfg_attr(not(test), expect(dead_code))]
    pub(crate) selected: Option<Expanded>,
}

impl DocumentLimits {
    pub(crate) fn new(limits: &RequestLimits) -> Self {
        let scaled = |range: RangeInclusive<u64>, per_field: u64| {
            (limits.max_fields as u64)
                .saturating_mul(per_field)
                .clamp(*range.start(), *range.end())
        };
        Self {
            nesting: limits.max_depth.clamp(*NESTING.start(), *NESTING.end()),
            expansion: scaled(EXPANSION, EXPANSION_PER_FIELD),
            comparisons: scaled(COMPARISONS, COMPARISONS_PER_FIELD),
            copy_steps: scaled(COPY_STEPS, COPY_STEPS_PER_FIELD),
            max_fields: limits.max_fields,
        }
    }

    /// Checks `document` and the operation that `operation_name` selects.
    ///
    /// Validation reads every definition, so nesting, cycles, names and the
    /// work of validation cover all of them. Only the selected operation is
    /// normalized and run, so only that one is limited in size, fields and
    /// introspection. Without a schema nothing runs and those limits that need
    /// one are left out.
    pub(crate) fn check(
        &self,
        document: &Document<'static, String>,
        operation_name: Option<&str>,
        schema: Option<&DocumentSchema>,
    ) -> Result<(), DocumentRefusal> {
        let Expansion { written, .. } = self.expand(document, operation_name, schema)?;
        let Some(schema) = schema else {
            return Ok(());
        };
        let units = (self.comparisons + written) * COMPARISON;
        ValidationWork::new(&schema.validation, document, units).check(document)
    }

    /// As [`Self::check`], and remembers the result for as long as `document`
    /// is the same one.
    pub(crate) fn check_once(
        &self,
        document: &Arc<Document<'static, String>>,
        operation_name: Option<&str>,
        schema: &DocumentSchema,
    ) -> Result<(), DocumentRefusal> {
        // The name only decides which operation runs.
        let selected = document
            .definitions
            .iter()
            .position(|definition| match definition {
                Definition::Operation(operation) => is_selected(operation, operation_name),
                Definition::Fragment(_) => false,
            });
        let key = (Arc::as_ptr(document).addr(), selected, *self);
        let checked = || {
            schema
                .checked
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        };
        if let Some(result) = checked().get(&key) {
            return result;
        }
        let result = self.check(document, operation_name, Some(schema));
        checked().insert(
            key,
            CheckedDocument {
                _address: Arc::downgrade(document),
                result,
            },
        );
        result
    }

    /// Everything in [`Self::check`] except the work of validation.
    pub(crate) fn expand(
        &self,
        document: &Document<'static, String>,
        operation_name: Option<&str>,
        schema: Option<&DocumentSchema>,
    ) -> Result<Expansion, DocumentRefusal> {
        let fragments = Fragments::new(document);
        let (bodies, operations) = bodies(document, &fragments);
        if bodies.iter().any(|body| body.longest_name > MAX_NAME_BYTES) {
            return Err(DocumentRefusal::NameLength);
        }
        // A document is never refused for the size it was written with, which
        // the body and token limits bound.
        let written = bodies.iter().map(|body| body.written.units()).sum::<u64>();
        let allowed = written + self.expansion;
        let selected = operations
            .iter()
            .position(|operation| is_selected(operation, operation_name));
        let spread = Spread::new(&bodies, self.nesting)?;
        // Normalization expands every fragment definition as well.
        let expanded = (0..fragments.definitions.len()).fold(0, |total: u64, index| {
            total.saturating_add(spread.size[index])
        });
        let selected_size =
            selected.map_or(0, |index| spread.size[fragments.definitions.len() + index]);
        if expanded.max(selected_size) > allowed {
            return Err(DocumentRefusal::ExpandedSize);
        }
        if let Some(index) = selected
            && spread.lists_from_outside[fragments.definitions.len() + index] > INTROSPECTION_LISTS
        {
            return Err(DocumentRefusal::IntrospectionNesting);
        }
        if let Some(index) = selected
            && spread.untyped_inline_in_introspection[fragments.definitions.len() + index]
        {
            return Err(DocumentRefusal::UntypedIntrospectionFragment);
        }

        let selected = match (selected, schema) {
            (Some(index), Some(schema)) => Some(schema.expansion.check(
                operations[index],
                &fragments,
                allowed,
                self.copy_steps,
                self.max_fields,
            )?),
            _ => None,
        };
        Ok(Expansion { written, selected })
    }
}

#[cfg(test)]
impl Default for DocumentLimits {
    fn default() -> Self {
        Self::new(&RequestLimits::default())
    }
}

#[cfg(test)]
impl DocumentLimits {
    /// Changes the field limit alone, not the limits that follow from it.
    pub(crate) fn with_max_fields(self, max_fields: usize) -> Self {
        Self { max_fields, ..self }
    }
}

/// Whether Hive runs `operation` for a request. It runs the first operation
/// when the request names none.
pub(crate) fn is_selected(
    operation: &OperationDefinition<'static, String>,
    operation_name: Option<&str>,
) -> bool {
    operation_name.is_none_or(|selected| name(operation) == Some(selected))
}

/// The fragment definitions of a document by name. Definitions that share a
/// name are invalid GraphQL and are treated as one.
pub(crate) struct Fragments<'d> {
    indexes: BTreeMap<&'d str, usize>,
    definitions: Vec<Vec<&'d FragmentDefinition<'static, String>>>,
}

impl<'d> Fragments<'d> {
    pub(crate) fn new(document: &'d Document<'static, String>) -> Self {
        let mut fragments = Self {
            indexes: BTreeMap::new(),
            definitions: Vec::new(),
        };
        for definition in &document.definitions {
            if let Definition::Fragment(fragment) = definition {
                let next = fragments.definitions.len();
                let index = *fragments.indexes.entry(&fragment.name).or_insert(next);
                if index == next {
                    fragments.definitions.push(Vec::new());
                }
                fragments.definitions[index].push(fragment);
            }
        }
        fragments
    }

    pub(crate) fn named(&self, name: &str) -> &[&'d FragmentDefinition<'static, String>] {
        self.indexes
            .get(name)
            .map_or(&[], |index| &self.definitions[*index])
    }
}

pub(crate) fn selection_set<'d>(
    operation: &'d OperationDefinition<'static, String>,
) -> &'d SelectionSet<'static, String> {
    match operation {
        OperationDefinition::Query(query) => &query.selection_set,
        OperationDefinition::Mutation(mutation) => &mutation.selection_set,
        OperationDefinition::Subscription(subscription) => &subscription.selection_set,
        OperationDefinition::SelectionSet(set) => set,
    }
}

pub(crate) fn name<'d>(operation: &'d OperationDefinition<'static, String>) -> Option<&'d str> {
    match operation {
        OperationDefinition::Query(query) => query.name.as_deref(),
        OperationDefinition::Mutation(mutation) => mutation.name.as_deref(),
        OperationDefinition::Subscription(subscription) => subscription.name.as_deref(),
        OperationDefinition::SelectionSet(_) => None,
    }
}

pub(crate) fn variable_definitions<'d>(
    operation: &'d OperationDefinition<'static, String>,
) -> &'d [VariableDefinition<'static, String>] {
    match operation {
        OperationDefinition::Query(query) => &query.variable_definitions,
        OperationDefinition::Mutation(mutation) => &mutation.variable_definitions,
        OperationDefinition::Subscription(subscription) => &subscription.variable_definitions,
        OperationDefinition::SelectionSet(_) => &[],
    }
}

pub(crate) fn directives<'d>(
    operation: &'d OperationDefinition<'static, String>,
) -> &'d [Directive<'static, String>] {
    match operation {
        OperationDefinition::Query(query) => &query.directives,
        OperationDefinition::Mutation(mutation) => &mutation.directives,
        OperationDefinition::Subscription(subscription) => &subscription.directives,
        OperationDefinition::SelectionSet(_) => &[],
    }
}

/// Whether normalization drops the selection that has `directives`, before it
/// follows any spread. Mirrors `drop_skipped_fields` in the pinned planner.
pub(crate) fn is_dropped(directives: &[Directive<'static, String>]) -> bool {
    let constant = |name: &str| {
        directives
            .iter()
            .filter(|directive| directive.name == name)
            .flat_map(|directive| &directive.arguments)
            .find_map(|(argument, value)| match value {
                Value::Boolean(value) if argument == "if" => Some(*value),
                _ => None,
            })
    };
    constant("skip") == Some(true) || constant("include") == Some(false)
}

/// How large a part of a document is.
#[derive(Clone, Copy, Default)]
struct Size {
    /// Selections, directives and argument values.
    nodes: u64,
    /// Bytes of names and strings.
    bytes: u64,
}

impl Size {
    fn units(self) -> u64 {
        self.nodes + self.bytes / BYTES_PER_UNIT
    }
}

/// One operation, or every fragment definition that shares a name, as written.
#[derive(Default)]
struct Body {
    written: Size,
    /// What normalization drops again.
    dropped: Size,
    longest_name: usize,
    /// Deepest selection set.
    depth: usize,
    /// Most introspection lists nested in each other, if the body is spread
    /// inside introspection and if it is not.
    lists_from_inside: usize,
    lists_from_outside: usize,
    /// Whether this body contains a kept inline fragment without a type
    /// condition anywhere in its selections.
    untyped_inline: bool,
    /// Whether this body contains a kept inline fragment without a type
    /// condition inside a `__` introspection selection.
    untyped_inline_in_introspection: bool,
    spreads: Vec<SpreadAt>,
}

/// Where a body spreads a fragment.
struct SpreadAt {
    target: usize,
    /// Selection sets around the spread.
    around: usize,
    /// Whether normalization follows it.
    followed: bool,
    position: Introspection,
}

/// Introspection position and list nesting around a selection within one body.
#[derive(Clone, Copy, Default)]
struct Introspection {
    /// Whether a `__` introspection field encloses this selection in this body.
    /// Hive's `flatten_fragments` skips the selection set of every `__` field,
    /// leaving any untyped inline fragment below it without a type condition.
    inside: bool,
    /// If the body is spread inside introspection.
    from_inside: usize,
    /// If it is not: none until `__schema` or `__type`.
    from_outside: Option<usize>,
}

impl Introspection {
    fn enter(mut self, field: &str) -> Self {
        if field.starts_with("__") {
            self.inside = true;
        }
        match field {
            "__schema" | "__type" => {
                self.from_outside.get_or_insert(0);
            }
            "fields" | "interfaces" | "possibleTypes" | "inputFields" => {
                self.from_inside += 1;
                self.from_outside = self.from_outside.map(|lists| lists + 1);
            }
            _ => {}
        }
        self
    }
}

impl Body {
    fn name(&mut self, name: &str) {
        self.written.bytes += name.len() as u64;
        self.longest_name = self.longest_name.max(name.len());
    }

    fn value(&mut self, root: &Value<'static, String>) {
        let mut pending = vec![root];
        while let Some(value) = pending.pop() {
            self.written.nodes += 1;
            match value {
                Value::Variable(name) | Value::Enum(name) => self.name(name),
                Value::String(text) => self.written.bytes += text.len() as u64,
                Value::List(values) => pending.extend(values),
                Value::Object(entries) => {
                    for (name, value) in entries {
                        self.name(name);
                        pending.push(value);
                    }
                }
                Value::Int(_) | Value::Float(_) | Value::Boolean(_) | Value::Null => {}
            }
        }
    }

    fn arguments(&mut self, arguments: &[(String, Value<'static, String>)]) {
        for (name, value) in arguments {
            self.name(name);
            self.value(value);
        }
    }

    fn directives(&mut self, directives: &[Directive<'static, String>]) {
        for directive in directives {
            self.written.nodes += 1;
            self.name(&directive.name);
            self.arguments(&directive.arguments);
        }
    }

    fn field(&mut self, field: &Field<'static, String>) {
        self.written.nodes += 1;
        self.name(&field.name);
        if let Some(alias) = &field.alias {
            self.name(alias);
        }
        self.arguments(&field.arguments);
        self.directives(&field.directives);
    }

    fn variables(&mut self, variables: &[VariableDefinition<'static, String>]) {
        for variable in variables {
            self.written.nodes += 1;
            self.name(&variable.name);
            self.name(type_name(&variable.var_type));
            if let Some(value) = &variable.default_value {
                self.value(value);
            }
        }
    }

    fn selections(&mut self, root: &SelectionSet<'static, String>, fragments: &Fragments<'_>) {
        let mut pending = vec![(root, 1_usize, true, Introspection::default())];
        while let Some((set, level, kept, position)) = pending.pop() {
            self.depth = self.depth.max(level);
            for selection in &set.items {
                let before = self.written;
                let kept = match selection {
                    Selection::Field(field) => {
                        self.field(field);
                        let kept = kept && !is_dropped(&field.directives);
                        let position = position.enter(&field.name);
                        self.lists_from_inside = self.lists_from_inside.max(position.from_inside);
                        self.lists_from_outside = self
                            .lists_from_outside
                            .max(position.from_outside.unwrap_or(0));
                        if !field.selection_set.items.is_empty() {
                            pending.push((&field.selection_set, level + 1, kept, position));
                        }
                        kept
                    }
                    Selection::InlineFragment(fragment) => {
                        self.written.nodes += 1;
                        if let Some(TypeCondition::On(name)) = &fragment.type_condition {
                            self.name(name);
                        }
                        self.directives(&fragment.directives);
                        let kept = kept && !is_dropped(&fragment.directives);
                        if kept && fragment.type_condition.is_none() {
                            self.untyped_inline = true;
                            if position.inside {
                                self.untyped_inline_in_introspection = true;
                            }
                        }
                        pending.push((&fragment.selection_set, level + 1, kept, position));
                        kept
                    }
                    Selection::FragmentSpread(spread) => {
                        self.written.nodes += 1;
                        self.name(&spread.fragment_name);
                        self.directives(&spread.directives);
                        let kept = kept && !is_dropped(&spread.directives);
                        if let Some(&target) = fragments.indexes.get(spread.fragment_name.as_str())
                        {
                            self.spreads.push(SpreadAt {
                                target,
                                around: level,
                                followed: kept,
                                position,
                            });
                        }
                        kept
                    }
                };
                if !kept {
                    self.dropped.nodes += self.written.nodes - before.nodes;
                    self.dropped.bytes += self.written.bytes - before.bytes;
                }
            }
        }
    }

    fn normalized(&self) -> Size {
        Size {
            nodes: self.written.nodes - self.dropped.nodes,
            bytes: self.written.bytes - self.dropped.bytes,
        }
    }
}

/// The name in a type, without its list and non-null wrappers.
pub(crate) fn type_name<'d>(mut wrapped: &'d Type<'static, String>) -> &'d str {
    loop {
        match wrapped {
            Type::NamedType(name) => return name,
            Type::ListType(inner) | Type::NonNullType(inner) => wrapped = inner,
        }
    }
}

/// The size a field counts with, without its selection set.
pub(crate) fn field_size(field: &Field<'static, String>) -> u64 {
    let mut body = Body::default();
    body.field(field);
    body.written.units()
}

/// The fragment bodies in index order followed by one body for each operation,
/// and the operations in the same order.
fn bodies<'d>(
    document: &'d Document<'static, String>,
    fragments: &Fragments<'_>,
) -> (Vec<Body>, Vec<&'d OperationDefinition<'static, String>>) {
    let mut bodies = Vec::new();
    let mut operations = Vec::new();
    bodies.resize_with(fragments.definitions.len(), Body::default);
    for definition in &document.definitions {
        match definition {
            Definition::Fragment(fragment) => {
                let body = &mut bodies[fragments.indexes[fragment.name.as_str()]];
                let TypeCondition::On(type_name) = &fragment.type_condition;
                body.name(&fragment.name);
                body.name(type_name);
                body.directives(&fragment.directives);
                body.selections(&fragment.selection_set, fragments);
            }
            Definition::Operation(operation) => {
                let mut body = Body::default();
                if let Some(name) = name(operation) {
                    body.name(name);
                }
                body.variables(variable_definitions(operation));
                body.directives(directives(operation));
                body.selections(selection_set(operation), fragments);
                bodies.push(body);
                operations.push(operation);
            }
        }
    }
    (bodies, operations)
}

/// What each body becomes when its spreads are followed.
struct Spread {
    /// Units after normalization drops and expands selections.
    size: Vec<u64>,
    /// [`Body::lists_from_outside`] with spreads.
    lists_from_outside: Vec<usize>,
    /// Whether the body reaches a kept untyped inline fragment inside a `__`
    /// introspection selection after following spreads.
    untyped_inline_in_introspection: Vec<bool>,
}

impl Spread {
    /// Refuses cycles and more than `nesting` levels in any body.
    fn new(bodies: &[Body], nesting: usize) -> Result<Self, DocumentRefusal> {
        // Resolve each body after everything it spreads. `waiting` counts a
        // body's unresolved spreads and `users` is the reverse of `spreads`.
        let mut waiting = bodies
            .iter()
            .map(|body| body.spreads.len())
            .collect::<Vec<_>>();
        let mut users = vec![Vec::new(); bodies.len()];
        for (user, body) in bodies.iter().enumerate() {
            for spread in &body.spreads {
                users[spread.target].push(user);
            }
        }
        let mut depth = vec![0; bodies.len()];
        let mut size = vec![0; bodies.len()];
        let mut lists_from_inside = vec![0; bodies.len()];
        let mut lists_from_outside = vec![0; bodies.len()];
        let mut untyped_inline = vec![false; bodies.len()];
        let mut untyped_inline_in_introspection = vec![false; bodies.len()];
        let mut ready = (0..bodies.len())
            .filter(|&index| waiting[index] == 0)
            .collect::<Vec<_>>();
        let mut resolved = 0;
        while let Some(index) = ready.pop() {
            resolved += 1;
            let body = &bodies[index];
            let mut deepest = body.depth;
            let mut units = body.normalized().units();
            let mut inside = body.lists_from_inside;
            let mut outside = body.lists_from_outside;
            let mut has_untyped = body.untyped_inline;
            let mut has_untyped_in_introspection = body.untyped_inline_in_introspection;
            for spread in &body.spreads {
                let target = spread.target;
                deepest = deepest.max(spread.around + depth[target]);
                if spread.followed {
                    units = units.saturating_add(size[target]);
                    has_untyped |= untyped_inline[target];
                    has_untyped_in_introspection |= untyped_inline_in_introspection[target]
                        || (spread.position.inside && untyped_inline[target]);
                }
                inside = inside.max(spread.position.from_inside + lists_from_inside[target]);
                outside = outside.max(match spread.position.from_outside {
                    Some(lists) => lists + lists_from_inside[target],
                    None => lists_from_outside[target],
                });
            }
            if deepest > nesting {
                return Err(DocumentRefusal::Nesting);
            }
            depth[index] = deepest;
            size[index] = units;
            lists_from_inside[index] = inside;
            lists_from_outside[index] = outside;
            untyped_inline[index] = has_untyped;
            untyped_inline_in_introspection[index] = has_untyped_in_introspection;
            for &user in &users[index] {
                waiting[user] -= 1;
                if waiting[user] == 0 {
                    ready.push(user);
                }
            }
        }
        // What is left spreads itself, directly or through other fragments.
        if resolved < bodies.len() {
            return Err(DocumentRefusal::FragmentCycle);
        }
        Ok(Self {
            size,
            lists_from_outside,
            untyped_inline_in_introspection,
        })
    }
}

/// Most errors that validation reports for one document.
const MAX_VALIDATION_ERRORS: usize = 100;

/// Longest message of one validation error in bytes.
const MAX_ERROR_MESSAGE_BYTES: usize = 1_024;

/// Longest messages of all validation errors together in bytes.
const MAX_ERROR_TEXT_BYTES: usize = 64 * 1_024;

/// Most source positions that one validation error reports.
const MAX_ERROR_LOCATIONS: usize = 16;

/// A validation rule that reports nothing and keeps the errors of the other
/// rules within the limits above. Rules share one list, and each step runs the
/// rules in the order they were added.
pub(crate) struct ErrorLimit;

/// Source order. Some rules report errors in the order of a hash map, which
/// differs from run to run.
fn error_order(left: &ValidationError, right: &ValidationError) -> Ordering {
    left.locations
        .cmp(&right.locations)
        .then_with(|| left.error_code.cmp(right.error_code))
        .then_with(|| left.message.cmp(&right.message))
}

/// Keeps the first errors in source order, so the errors that are left do not
/// depend on when this runs.
fn keep_first_errors(errors: &mut Vec<ValidationError>) {
    if errors.len() > MAX_VALIDATION_ERRORS {
        errors.select_nth_unstable_by(MAX_VALIDATION_ERRORS, error_order);
        errors.truncate(MAX_VALIDATION_ERRORS);
    }
}

fn bound_errors(errors: &mut Vec<ValidationError>) {
    keep_first_errors(errors);
    errors.sort_unstable_by(error_order);
    let mut text = 0;
    errors.retain_mut(|error| {
        if error.message.len() > MAX_ERROR_MESSAGE_BYTES {
            let end = error
                .message
                .floor_char_boundary(MAX_ERROR_MESSAGE_BYTES - 3);
            error.message.truncate(end);
            error.message.push_str("...");
            error.message.shrink_to_fit();
        }
        error.locations.truncate(MAX_ERROR_LOCATIONS);
        error.locations.shrink_to_fit();
        text += error.message.len();
        text <= MAX_ERROR_TEXT_BYTES
    });
    errors.shrink_to_fit();
}

impl ValidationRule for ErrorLimit {
    fn visitor<'doc>(&self) -> ValidationVisitor<'doc> {
        Box::new(Self)
    }

    fn error_code(&self) -> &'static str {
        "ErrorLimit"
    }
}

impl<'doc> OperationVisitor<'doc, ValidationErrorContext> for ErrorLimit {
    fn enter_selection_set(
        &mut self,
        _: &mut OperationVisitorContext<'doc>,
        context: &mut ValidationErrorContext,
        _: &'doc SelectionSet<'static, String>,
    ) {
        keep_first_errors(&mut context.errors);
    }

    fn leave_document(
        &mut self,
        _: &mut OperationVisitorContext<'doc>,
        context: &mut ValidationErrorContext,
        _: &Document<'static, String>,
    ) {
        bound_errors(&mut context.errors);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hive_router::graphql_tools::{
        parser::{Pos, parse_query, parse_schema},
        validation::{rules::default_rules_validation_plan, validate::validate},
    };

    const STANDARD_INTROSPECTION: &str = r#"
        query IntrospectionQuery {
          __schema {
            description
            queryType { name kind }
            mutationType { name kind }
            subscriptionType { name kind }
            types { ...FullType }
            directives { name description isRepeatable locations args(includeDeprecated: true) { ...InputValue } }
          }
        }
        fragment FullType on __Type {
          kind name description specifiedByURL isOneOf
          fields(includeDeprecated: true) {
            name description args(includeDeprecated: true) { ...InputValue } type { ...TypeRef } isDeprecated deprecationReason
          }
          inputFields(includeDeprecated: true) { ...InputValue }
          interfaces { ...TypeRef }
          enumValues(includeDeprecated: true) { name description isDeprecated deprecationReason }
          possibleTypes { ...TypeRef }
        }
        fragment InputValue on __InputValue {
          name description type { ...TypeRef } defaultValue isDeprecated deprecationReason
        }
        fragment TypeRef on __Type {
          kind name
          ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType {
            kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name } } }
          } } } } } }
        }
    "#;

    fn check_selected(
        query: &str,
        name: Option<&str>,
        limits: &RequestLimits,
    ) -> Result<(), DocumentRefusal> {
        let document = parse_query::<String>(query).unwrap().into_static();
        DocumentLimits::new(limits).check(&document, name, None)
    }

    fn check_with(query: &str, limits: &RequestLimits) -> Result<(), DocumentRefusal> {
        check_selected(query, None, limits)
    }

    fn check(query: &str) -> Result<(), DocumentRefusal> {
        check_with(query, &RequestLimits::default())
    }

    fn schema(sdl: &str) -> Arc<DocumentSchema> {
        let subgraph = crate::federation::CandidateSubgraph::new(
            "library",
            "http://127.0.0.1:4200/graphql",
            sdl,
        );
        crate::federation::build_active_graph(&[subgraph], 1)
            .unwrap()
            .document_schema
            .clone()
    }

    #[test]
    fn remembers_each_document_and_operation_on_its_own() {
        let schema = schema("type Query { a: Int b: Int }");
        let limits = DocumentLimits::default();
        let parse = |query: &str| Arc::new(parse_query::<String>(query).unwrap().into_static());
        let fields = |count: usize| {
            (0..count)
                .map(|index| format!("a{index}: a "))
                .collect::<String>()
        };
        let two = parse(&format!(
            "query Small {{ a }} query Large {{ {} }}",
            fields(600)
        ));
        // These differ only at their end.
        let short = parse(&format!(
            "{{ {} ...F }} fragment F on Query {{ b }}",
            fields(498)
        ));
        let long = parse(&format!(
            "{{ {} ...F }} fragment F on Query {{ b c: b d: b }}",
            fields(498)
        ));
        let refused = Err(DocumentRefusal::Fields);
        for _ in 0..3 {
            for (document, name, expected) in [
                (&two, Some("Small"), Ok(())),
                (&two, Some("Large"), refused),
                (&two, None, Ok(())),
                (&two, Some("Missing"), Ok(())),
                (&short, None, Ok(())),
                (&long, None, refused),
            ] {
                assert_eq!(limits.check_once(document, name, &schema), expected);
            }
        }
        assert_eq!(schema.checked.lock().unwrap().recent.len(), 5);
        // Other limits never share a result.
        let raised = DocumentLimits::new(&RequestLimits::default().with_max_fields(1_000));
        assert_eq!(raised.check_once(&long, None, &schema), Ok(()));
        assert_eq!(limits.check_once(&long, None, &schema), refused);
    }

    #[test]
    fn checks_a_document_again_against_another_schema() {
        let with_types = |count: usize| {
            let objects = (0..count)
                .map(|index| format!("type T{index} implements Item & Named {{ id: ID }} "))
                .collect::<String>();
            schema(&format!(
                "type Query {{ item: Item }} interface Item {{ id: ID }} \
                 interface Named {{ id: ID }} {objects}"
            ))
        };
        let (few, many) = (with_types(2), with_types(600));
        let document = parse_query::<String>("{ item { ... on Named { id } } }").unwrap();
        let document = Arc::new(document.into_static());
        let limits = DocumentLimits::default();
        for _ in 0..2 {
            assert_eq!(limits.check_once(&document, None, &few), Ok(()));
            assert_eq!(
                limits.check_once(&document, None, &many),
                Err(DocumentRefusal::Fields)
            );
        }
    }

    #[test]
    fn remembers_a_bounded_number_of_results() {
        let schema = schema("type Query { a: Int }");
        let limits = DocumentLimits::default();
        let parse = |index: usize| {
            Arc::new(
                parse_query::<String>(&format!("{{ a{index}: a }}"))
                    .unwrap()
                    .into_static(),
            )
        };
        let used = parse(0);
        for index in 0..3 * CHECKED_DOCUMENTS {
            assert_eq!(limits.check_once(&used, None, &schema), Ok(()));
            assert_eq!(limits.check_once(&parse(index), None, &schema), Ok(()));
        }
        let mut checked = schema.checked.lock().unwrap();
        assert!(checked.recent.len() + checked.older.len() <= 2 * CHECKED_DOCUMENTS);
        // A document in use stays, and nothing keeps its content.
        let key = (Arc::as_ptr(&used).addr(), Some(0), limits);
        assert_eq!(checked.get(&key), Some(Ok(())));
        assert_eq!(Arc::strong_count(&used), 1);
    }

    /// `links` fragments, each spread by the previous one.
    fn chain(links: usize) -> String {
        let mut query = String::from("query { ...F1 }");
        for index in 1..links {
            query.push_str(&format!(
                " fragment F{index} on Query {{ ...F{} }}",
                index + 1
            ));
        }
        query.push_str(&format!(" fragment F{links} on Query {{ value }}"));
        query
    }

    #[test]
    fn nesting_limit_follows_fragment_spreads() {
        let limit = *NESTING.start();
        // The operation is one level and each fragment adds one.
        assert_eq!(check(&chain(limit - 1)), Ok(()));
        assert_eq!(check(&chain(limit)), Err(DocumentRefusal::Nesting));
        // Levels around a spread count as well.
        let inner = chain(limit - 2);
        assert_eq!(check(&inner.replacen("...F1", "a { ...F1 }", 1)), Ok(()));
        assert_eq!(
            check(&inner.replacen("...F1", "a { ... { ...F1 } }", 1)),
            Err(DocumentRefusal::Nesting)
        );
        // Unused fragments count, and a repeated name takes its deepest body.
        let unused = chain(limit + 1).replacen("query { ...F1 }", "{ value }", 1);
        assert_eq!(check(&unused), Err(DocumentRefusal::Nesting));
        let repeated = format!("{} fragment F1 on Query {{ value }}", chain(limit));
        assert_eq!(check(&repeated), Err(DocumentRefusal::Nesting));
    }

    #[test]
    fn nesting_limit_follows_the_configured_depth_up_to_its_maximum() {
        let depth = |depth| RequestLimits::new().with_max_depth(depth);
        // Each fragment but the last adds two levels.
        let pairs = |levels: usize| {
            let chain = chain(levels / 2).replace("on Query { ...", "on Query { a { ...");
            chain
                .replace(" } fragment", " } } fragment")
                .replacen(" } }", " }", 1)
        };
        assert_eq!(check_with(&pairs(300), &depth(300)), Ok(()));
        assert_eq!(
            check_with(&pairs(302), &depth(300)),
            Err(DocumentRefusal::Nesting)
        );
        let maximum = DocumentLimits::new(&depth(1_000)).nesting;
        assert_eq!(maximum, *NESTING.end());
    }

    #[test]
    fn refuses_every_fragment_cycle() {
        for query in [
            "{ ...A } fragment A on Query { ...A }",
            "{ ...A } fragment A on Query { ...B } fragment B on Query { ...A }",
            "{ ...A } fragment A on Query { value a { ... { ...A } } }",
            // Unused, next to a valid operation.
            "{ value } fragment A on Query { ...B } fragment B on Query { ...A }",
            // Definitions that share a name.
            "{ ...A } fragment A on Query { value } fragment A on Query { ...A }",
            "{ ...A } fragment A on Query { ...B } fragment B on Query { value } \
             fragment B on Query { ...A }",
            // Spread from outside the cycle.
            "{ ...C } fragment C on Query { ...A } fragment A on Query { ...A }",
        ] {
            assert_eq!(check(query), Err(DocumentRefusal::FragmentCycle), "{query}");
        }
        assert_eq!(check("{ ...Missing }"), Ok(()));
    }

    /// Spreads a fragment `spreads` times that has one field, a list argument
    /// and its elements.
    fn repeated(spreads: usize, elements: usize) -> String {
        format!(
            "{{ {} }} fragment F on Query {{ a(b: [{}]) }}",
            "...F ".repeat(spreads),
            "1 ".repeat(elements)
        )
    }

    #[test]
    fn size_limit_allows_expansion_beyond_the_written_size() {
        let limit = *EXPANSION.start() as usize;
        // Written once and spread 11 times, so ten copies are expansion.
        let elements = limit / 10 - 2;
        assert_eq!(check(&repeated(11, elements)), Ok(()));
        assert_eq!(
            check(&repeated(11, elements + 2)),
            Err(DocumentRefusal::ExpandedSize)
        );
        // The size a document is written with leaves all of it to expansion.
        let large = "a".repeat(BYTES_PER_UNIT as usize * 2 * limit);
        let with_text = |elements| {
            repeated(11, elements).replacen('{', &format!("{{ text(of: \"{large}\")"), 1)
        };
        assert_eq!(check(&with_text(elements)), Ok(()));
        assert_eq!(
            check(&with_text(elements + 2)),
            Err(DocumentRefusal::ExpandedSize)
        );
        // Strings count as well.
        let text = format!(
            "{{ ...F ...F ...F }} fragment F on Query {{ a(b: \"{}\") }}",
            "a".repeat(limit * BYTES_PER_UNIT as usize)
        );
        assert_eq!(check(&text), Err(DocumentRefusal::ExpandedSize));
    }

    #[test]
    fn size_limit_covers_the_selected_operation_and_the_fragments() {
        let limit = *EXPANSION.start() as usize;
        let defaults = RequestLimits::default();
        let large = repeated(30, limit / 20);
        let query = format!("query Small {{ a }} query Large {large}");
        let select = |query: &str, name| check_selected(query, name, &defaults);
        assert_eq!(select(&query, Some("Small")), Ok(()));
        assert_eq!(select(&query, None), Ok(()));
        assert_eq!(select(&query, Some("Missing")), Ok(()));
        assert_eq!(
            select(&query, Some("Large")),
            Err(DocumentRefusal::ExpandedSize)
        );
        // Many operations can share a fragment.
        let shared = (0..150).map(|index| format!("query Q{index} {{ ...F }} "));
        let shared = shared.collect::<String>() + &large[large.find("fragment").unwrap()..];
        assert_eq!(select(&shared, Some("Q7")), Ok(()));
        // Fragments expand whether or not the operation uses them.
        let nested = large.replacen('{', "{ a } fragment Unused on Query {", 1);
        assert_eq!(select(&nested, None), Err(DocumentRefusal::ExpandedSize));
    }

    #[test]
    fn constant_conditions_drop_selections_before_they_expand() {
        let limit = *EXPANSION.start() as usize;
        let with = |directive: &str| {
            format!(
                "{{ a {directive} {} }}",
                repeated(30, limit / 20).replacen(" }", " } }", 1)
            )
            .replacen("{ a", "{ a { b } a", 1)
        };
        let with = |directive: &str| {
            let query = with(directive);
            query[..query.len() - 2].to_owned()
        };
        for dropped in ["@skip(if: true)", "@include(if: false)"] {
            assert_eq!(check(&with(dropped)), Ok(()), "{dropped}");
        }
        for kept in [
            "",
            "@skip(if: false)",
            "@include(if: true)",
            "@skip(if: $a)",
        ] {
            assert_eq!(
                check(&with(kept)),
                Err(DocumentRefusal::ExpandedSize),
                "{kept}"
            );
        }
    }

    #[test]
    fn name_limit_covers_every_name() {
        let long = "a".repeat(MAX_NAME_BYTES);
        for template in [
            "query NAME { a }",
            "query ($NAME: Int) { a }",
            "query ($a: NAME) { a }",
            "{ NAME }",
            "{ NAME: a }",
            "{ a(NAME: 1) }",
            "{ a(a: $NAME) }",
            "{ a(a: [NAME]) }",
            "{ a(a: {NAME: 1}) }",
            "{ a @NAME }",
            "{ a @a(NAME: 1) }",
            "{ ...NAME }",
            "{ ... on NAME { a } }",
            "{ a } fragment NAME on Query { a }",
            "{ a } fragment A on NAME { a }",
        ] {
            assert_eq!(
                check(&template.replace("NAME", &long)),
                Ok(()),
                "{template}"
            );
            assert_eq!(
                check(&template.replace("NAME", &format!("{long}a"))),
                Err(DocumentRefusal::NameLength),
                "{template}"
            );
        }
        assert_eq!(check(&format!("{{ a(a: \"{long}a\") }}")), Ok(()));
    }

    #[test]
    fn introspection_limit_accepts_the_standard_query() {
        assert_eq!(check(STANDARD_INTROSPECTION), Ok(()));
        let nested = "{ __schema { types { interfaces { possibleTypes { name } } } } }";
        assert_eq!(check(nested), Ok(()));
        assert_eq!(
            check(&nested.replace("name", "fields { name }")),
            Err(DocumentRefusal::IntrospectionNesting)
        );
        assert_eq!(
            check(
                "{ __type(name: \"A\") { ...A } } \
                 fragment A on __Type { fields { type { ...B } } } \
                 fragment B on __Type { fields { type { inputFields { name } } } }"
            ),
            Err(DocumentRefusal::IntrospectionNesting)
        );
        // Only the operation that runs introspects.
        let other = format!(
            "query A {{ a }} query B {}",
            nested.replace("name", "fields { name }")
        );
        let defaults = RequestLimits::default();
        assert_eq!(check_selected(&other, Some("A"), &defaults), Ok(()));
        assert_eq!(
            check_selected(&other, Some("B"), &defaults),
            Err(DocumentRefusal::IntrospectionNesting)
        );
        // The same names outside introspection are ordinary fields.
        assert_eq!(
            check("{ fields { fields { fields { fields { name } } } } }"),
            Ok(())
        );
    }

    #[test]
    fn size_and_overlap_limits_follow_the_configured_fields_up_to_their_maximum() {
        for (configured, size, comparisons, copy_steps) in [
            (1, 80_000, 250_000, 50_000_000),
            (500, 80_000, 250_000, 50_000_000),
            (600, 96_000, 300_000, 60_000_000),
            (1_000, 160_000, 500_000, 100_000_000),
            (1_000_000, 200_000, 500_000, 150_000_000),
        ] {
            let limits = DocumentLimits::new(&RequestLimits::new().with_max_fields(configured));
            assert_eq!(limits.expansion, size, "{configured}");
            assert_eq!(limits.comparisons, comparisons, "{configured}");
            assert_eq!(limits.copy_steps, copy_steps, "{configured}");
        }
    }

    #[test]
    fn validation_reports_a_bounded_number_of_errors() {
        let schema = parse_schema::<String>("type Query { a(b: Int): Int }")
            .unwrap()
            .into_static();
        let mut plan = default_rules_validation_plan();
        plan.add_rule(Box::new(ErrorLimit));
        let errors = |query: String| {
            let document = parse_query::<String>(&query).unwrap().into_static();
            validate(&schema, &document, &plan)
        };
        assert!(errors("{ a(b: 1) }".to_owned()).is_empty());
        let few = errors("{ missing other }".to_owned());
        assert_eq!(few.len(), 2);
        for query in [
            // Errors from fields, from comparisons and from the end of a document.
            (0..150).map(|index| format!("missing{index} ")).collect(),
            (0..50)
                .map(|index| format!("a(b: {index}) "))
                .collect::<String>(),
            "a } ".to_owned()
                + &(0..150)
                    .map(|index| format!("fragment F{index} on Query {{ a "))
                    .collect::<Vec<_>>()
                    .join(" } "),
        ] {
            let query = format!("{{ {query} }}");
            let first = errors(query.clone());
            assert_eq!(first.len(), MAX_VALIDATION_ERRORS);
            assert!(first.iter().all(|error| error.error_code != "ErrorLimit"));
            // Every run reports the same errors.
            for _ in 0..5 {
                assert_eq!(format!("{first:?}"), format!("{:?}", errors(query.clone())));
            }
        }
    }

    #[test]
    fn validation_errors_have_a_bounded_length() {
        let error = |line: usize, length: usize| ValidationError {
            locations: vec![Pos { line, column: 1 }; 40],
            message: "é".repeat(length / 2),
            error_code: "Rule",
        };
        let mut errors = (0..80).rev().map(|line| error(line, 5_000)).collect();
        bound_errors(&mut errors);
        assert_eq!(errors.len(), MAX_ERROR_TEXT_BYTES / MAX_ERROR_MESSAGE_BYTES);
        for (line, error) in errors.iter().enumerate() {
            assert!(error.message.len() <= MAX_ERROR_MESSAGE_BYTES);
            assert!(error.message.ends_with("é..."));
            assert_eq!(error.locations.len(), MAX_ERROR_LOCATIONS);
            assert_eq!(error.locations[0].line, line);
        }
        let mut short = vec![error(2, 100), error(1, 100)];
        bound_errors(&mut short);
        assert_eq!(short[0].locations[0].line, 1);
        assert_eq!(short[0].message, "é".repeat(50));
    }

    #[test]
    fn untyped_inline_fragment_inside_introspection_is_refused_in_every_shape() {
        let cases = [
            // Directly inside `__schema` and `__type`.
            "query { __schema { ... { queryType { name } } } }",
            "query { __type(name: \"Query\") { ... { name } } }",
            // Aliased `__schema` and `__type`.
            "query { s: __schema { ... { queryType { name } } } }",
            "query { t: __type(name: \"Query\") { ... { name } } }",
            // Nested introspection fields.
            "query { __schema { queryType { ... { name } } } }",
            "query { __schema { types { fields { type { ... { name } } } } } }",
            "query { __type(name: \"Query\") { fields { ... { name } } } }",
            // Untyped inline fragment nested inside a typed inline fragment.
            "query { __schema { ... on __Schema { ... { queryType { name } } } } }",
            "query { __type(name: \"Query\") { ... on __Type { ... { name } } } }",
            // Named fragment spread into `__schema` / `__type` (direct, nested, chained).
            "query { __schema { ...S } } fragment S on __Schema { ... { queryType { name } } }",
            "query { __schema { types { ...T } } } fragment T on __Type { ... { name } }",
            "query { __type(name: \"Query\") { ...T } } fragment T on __Type { fields { ... { name } } }",
            "query { __schema { ...A } } fragment A on __Schema { ...B } fragment B on __Schema { ... { queryType { name } } }",
            // Named fragment on Query wrapping introspection with an untyped inline fragment.
            "query { ...Root } fragment Root on Query { __schema { ... { queryType { name } } } }",
            "query { ... { __schema { ... { queryType { name } } } } }",
            "query { ... on Query { __schema { ... { queryType { name } } } } }",
            // Directives that normalization keeps.
            "query($v: Boolean!) { __schema { ... @include(if: $v) { queryType { name } } } }",
            "query { __schema { ... @skip(if: false) { queryType { name } } } }",
        ];
        for query in cases {
            let refused =
                check(query).expect_err(&format!("expected validation refusal for: {query}"));
            assert_eq!(
                refused.code(),
                "GRAPHQL_VALIDATION_FAILED",
                "unexpected error code for: {query}"
            );
        }
    }

    #[test]
    fn valid_introspection_and_non_introspection_untyped_fragments_stay_allowed() {
        let cases = [
            STANDARD_INTROSPECTION,
            // Typed inline fragments inside introspection.
            "query { __schema { ... on __Schema { queryType { name } } } }",
            "query { __type(name: \"Query\") { ... on __Type { name } } }",
            "query { __schema { types { ... on __Type { name } } } }",
            // Named fragments without untyped inline fragments.
            "query { __schema { ...S } } fragment S on __Schema { queryType { name } }",
            "query { __type(name: \"Query\") { ...T } } fragment T on __Type { name }",
            // Untyped inline fragment outside introspection wrapping valid introspection.
            "query { ... { __schema { queryType { name } } } }",
            "query { ...Root } fragment Root on Query { ... { __schema { queryType { name } } } }",
            // Untyped inline fragment as a sibling of valid introspection.
            "query { __schema { queryType { name } } ... { product(id: \"p1\") { name } } }",
            // Untyped inline fragment on ordinary fields.
            "query { product(id: \"p1\") { ... { name } } }",
            // Statically dropped untyped inline fragments or spreads inside introspection.
            "query { __schema { ... @skip(if: true) { queryType { name } } queryType { name } } }",
            "query { __schema { ... @include(if: false) { queryType { name } } queryType { name } } }",
            "query { __schema @skip(if: true) { ... { queryType { name } } } __typename }",
            "query { __schema { ...S @skip(if: true) queryType { name } } } fragment S on __Schema { ... { queryType { name } } }",
        ];
        for query in cases {
            assert_eq!(check(query), Ok(()), "should allow: {query}");
        }
        // Selecting a valid operation in a multi-operation document is unaffected by another operation.
        let multi = "query Good { __schema { queryType { name } } } query Bad { __schema { ... { queryType { name } } } }";
        let defaults = RequestLimits::default();
        assert_eq!(check_selected(multi, Some("Good"), &defaults), Ok(()));
        assert_eq!(
            check_selected(multi, Some("Bad"), &defaults).map_err(DocumentRefusal::code),
            Err("GRAPHQL_VALIDATION_FAILED")
        );
    }
}
