//! Limits on a parsed GraphQL document, checked before validation and planning.
//!
//! The configured request limits describe the operation a client wrote or the
//! operation that remains after normalization. These limits cover the document
//! in between, where fragment spreads are followed and repeated selections are
//! compared. Every pass is iterative and linear in what it accepts.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::RangeInclusive,
};

use hive_router::graphql_tools::{
    ast::{OperationVisitor, OperationVisitorContext},
    parser::query::{
        Definition, Directive, Document, Field, FragmentDefinition, OperationDefinition, Selection,
        SelectionSet, Text, Type, TypeCondition, Value, VariableDefinition,
    },
    validation::{
        rules::{ValidationRule, ValidationVisitor},
        utils::ValidationErrorContext,
    },
};

use crate::config::RequestLimits;

/// Most selection sets that may enclose a selection once fragment spreads are
/// followed, and how far a raised `max_depth` can raise it.
const NESTING: RangeInclusive<usize> = 256..=512;

/// Largest expanded size in the units of [`Body::size`], and how far a raised
/// `max_fields` can raise it.
const EXPANDED_SIZE: RangeInclusive<u64> = 10_000..=200_000;

/// Expanded size allowed for each field of `max_fields`.
const EXPANDED_SIZE_PER_FIELD: u64 = 10;

/// Most comparisons between overlapping selections, and how far a raised
/// `max_fields` can raise it.
const COMPARISONS: RangeInclusive<u64> = 50_000..=500_000;

/// Comparisons allowed for each field of `max_fields`.
const COMPARISONS_PER_FIELD: u64 = 50;

/// Longest GraphQL name in bytes.
const MAX_NAME_BYTES: usize = 1_024;

/// Introspection lists that may be nested in each other, plus one. The
/// standard introspection query nests one.
const INTROSPECTION_LIST_LIMIT: usize = 3;

/// Bytes of names and strings that count as one selection.
const BYTES_PER_UNIT: u64 = 64;

/// Selections read for a comparison that cost as much as the comparison.
const READS_PER_COMPARISON: u64 = 8;

/// Why a document is refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DocumentRefusal {
    Nesting,
    FragmentCycle,
    ExpandedSize,
    Overlap,
    NameLength,
    IntrospectionNesting,
    /// The configured `max_fields`.
    Fields,
}

impl DocumentRefusal {
    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::Nesting => "GraphQL operation exceeds the nesting limit",
            Self::FragmentCycle => "GraphQL fragments must not spread themselves",
            Self::ExpandedSize => "GraphQL operation exceeds the size limit for expanded fragments",
            Self::Overlap => "GraphQL operation exceeds the limit for overlapping selections",
            Self::NameLength => "GraphQL document contains a name that is too long",
            Self::IntrospectionNesting => "GraphQL introspection exceeds the nesting limit",
            Self::Fields => "GraphQL operation exceeds the configured field limit",
        }
    }

    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::FragmentCycle => "GRAPHQL_VALIDATION_FAILED",
            _ => "OPERATION_LIMIT_EXCEEDED",
        }
    }
}

/// The document limits that follow from the configured request limits.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DocumentLimits {
    nesting: usize,
    expanded_size: u64,
    comparisons: u64,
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
            expanded_size: scaled(EXPANDED_SIZE, EXPANDED_SIZE_PER_FIELD),
            comparisons: scaled(COMPARISONS, COMPARISONS_PER_FIELD),
        }
    }

    /// Checks every definition of `document`, used or not.
    ///
    /// Returns the largest expanded size the document may have. A document is
    /// never refused for the size it was written with, which the body and
    /// token limits bound.
    pub(crate) fn check<'a, T: Text<'a>>(
        &self,
        document: &Document<'a, T>,
    ) -> Result<u64, DocumentRefusal> {
        let fragments = Fragments::new(document);
        let bodies = bodies(document, &fragments);
        if bodies.iter().any(|body| body.longest_name > MAX_NAME_BYTES) {
            return Err(DocumentRefusal::NameLength);
        }
        let written = bodies.iter().map(Body::size).sum::<u64>();
        let allowed = self.expanded_size.max(written);
        let spread = expand(&bodies, self.nesting, allowed)?;

        let mut overlap = Overlap {
            fragments: &fragments,
            remaining: self.comparisons,
        };
        for definition in &document.definitions {
            match definition {
                Definition::Operation(operation) => overlap.check(selection_set(operation))?,
                // A spread fragment is covered by what spreads it.
                Definition::Fragment(fragment) => {
                    if !spread[fragments.indexes[fragment.name.as_ref()]] {
                        overlap.check(&fragment.selection_set)?;
                    }
                }
            }
        }
        Ok(allowed)
    }
}

#[cfg(test)]
impl Default for DocumentLimits {
    fn default() -> Self {
        Self::new(&RequestLimits::default())
    }
}

/// The fragment definitions of a document by name. Definitions that share a
/// name are invalid GraphQL and are treated as one.
pub(crate) struct Fragments<'d, 'a, T: Text<'a>> {
    indexes: BTreeMap<&'d str, usize>,
    definitions: Vec<Vec<&'d FragmentDefinition<'a, T>>>,
}

impl<'d, 'a, T: Text<'a>> Fragments<'d, 'a, T> {
    pub(crate) fn new(document: &'d Document<'a, T>) -> Self {
        let mut fragments = Self {
            indexes: BTreeMap::new(),
            definitions: Vec::new(),
        };
        for definition in &document.definitions {
            if let Definition::Fragment(fragment) = definition {
                let next = fragments.definitions.len();
                let index = *fragments
                    .indexes
                    .entry(fragment.name.as_ref())
                    .or_insert(next);
                if index == next {
                    fragments.definitions.push(Vec::new());
                }
                fragments.definitions[index].push(fragment);
            }
        }
        fragments
    }

    pub(crate) fn named(&self, name: &str) -> &[&'d FragmentDefinition<'a, T>] {
        self.indexes
            .get(name)
            .map_or(&[], |index| &self.definitions[*index])
    }
}

pub(crate) fn selection_set<'d, 'a, T: Text<'a>>(
    operation: &'d OperationDefinition<'a, T>,
) -> &'d SelectionSet<'a, T> {
    match operation {
        OperationDefinition::Query(query) => &query.selection_set,
        OperationDefinition::Mutation(mutation) => &mutation.selection_set,
        OperationDefinition::Subscription(subscription) => &subscription.selection_set,
        OperationDefinition::SelectionSet(set) => set,
    }
}

/// One operation, or every fragment definition that shares a name, as written.
#[derive(Default)]
struct Body {
    /// Deepest selection set.
    depth: usize,
    /// Selections, directives and argument values.
    nodes: u64,
    /// Bytes of names and strings.
    bytes: u64,
    longest_name: usize,
    /// Spread fragments, with the number of selection sets around each spread.
    spreads: Vec<(usize, usize)>,
}

impl Body {
    fn size(&self) -> u64 {
        self.nodes.saturating_add(self.bytes / BYTES_PER_UNIT)
    }

    fn name(&mut self, name: &str) {
        self.bytes += name.len() as u64;
        self.longest_name = self.longest_name.max(name.len());
    }

    fn value<'a, T: Text<'a>>(&mut self, root: &Value<'a, T>) {
        let mut pending = vec![root];
        while let Some(value) = pending.pop() {
            self.nodes += 1;
            match value {
                Value::Variable(name) | Value::Enum(name) => self.name(name.as_ref()),
                Value::String(text) => self.bytes += text.len() as u64,
                Value::List(values) => pending.extend(values),
                Value::Object(entries) => {
                    for (name, value) in entries {
                        self.name(name.as_ref());
                        pending.push(value);
                    }
                }
                Value::Int(_) | Value::Float(_) | Value::Boolean(_) | Value::Null => {}
            }
        }
    }

    fn arguments<'a, T: Text<'a>>(&mut self, arguments: &[(T::Value, Value<'a, T>)]) {
        for (name, value) in arguments {
            self.name(name.as_ref());
            self.value(value);
        }
    }

    fn directives<'a, T: Text<'a>>(&mut self, directives: &[Directive<'a, T>]) {
        for directive in directives {
            self.nodes += 1;
            self.name(directive.name.as_ref());
            self.arguments::<T>(&directive.arguments);
        }
    }

    fn field<'a, T: Text<'a>>(&mut self, field: &Field<'a, T>) {
        self.nodes += 1;
        self.name(field.name.as_ref());
        if let Some(alias) = &field.alias {
            self.name(alias.as_ref());
        }
        self.arguments::<T>(&field.arguments);
        self.directives(&field.directives);
    }

    fn variables<'a, T: Text<'a>>(&mut self, variables: &[VariableDefinition<'a, T>]) {
        for variable in variables {
            self.nodes += 1;
            self.name(variable.name.as_ref());
            let mut var_type = &variable.var_type;
            loop {
                match var_type {
                    Type::NamedType(name) => break self.name(name.as_ref()),
                    Type::ListType(inner) | Type::NonNullType(inner) => var_type = inner,
                }
            }
            if let Some(value) = &variable.default_value {
                self.value(value);
            }
        }
    }

    fn selections<'a, T: Text<'a>>(
        &mut self,
        root: &SelectionSet<'a, T>,
        fragments: &Fragments<'_, 'a, T>,
    ) {
        let mut pending = vec![(root, 1_usize)];
        while let Some((set, level)) = pending.pop() {
            self.depth = self.depth.max(level);
            for selection in &set.items {
                match selection {
                    Selection::Field(field) => {
                        self.field(field);
                        if !field.selection_set.items.is_empty() {
                            pending.push((&field.selection_set, level + 1));
                        }
                    }
                    Selection::InlineFragment(fragment) => {
                        self.nodes += 1;
                        if let Some(TypeCondition::On(name)) = &fragment.type_condition {
                            self.name(name.as_ref());
                        }
                        self.directives(&fragment.directives);
                        pending.push((&fragment.selection_set, level + 1));
                    }
                    Selection::FragmentSpread(spread) => {
                        self.nodes += 1;
                        self.name(spread.fragment_name.as_ref());
                        self.directives(&spread.directives);
                        if let Some(&target) = fragments.indexes.get(spread.fragment_name.as_ref())
                        {
                            self.spreads.push((target, level));
                        }
                    }
                }
            }
        }
    }
}

/// The size a field counts with, without its selection set.
pub(crate) fn field_size<'a, T: Text<'a>>(field: &Field<'a, T>) -> u64 {
    let mut body = Body::default();
    body.field(field);
    body.size()
}

/// The fragment bodies in index order, then one body for each operation.
fn bodies<'a, T: Text<'a>>(
    document: &Document<'a, T>,
    fragments: &Fragments<'_, 'a, T>,
) -> Vec<Body> {
    let mut bodies = Vec::new();
    bodies.resize_with(fragments.definitions.len(), Body::default);
    for definition in &document.definitions {
        match definition {
            Definition::Fragment(fragment) => {
                let body = &mut bodies[fragments.indexes[fragment.name.as_ref()]];
                let TypeCondition::On(type_name) = &fragment.type_condition;
                body.name(fragment.name.as_ref());
                body.name(type_name.as_ref());
                body.directives(&fragment.directives);
                body.selections(&fragment.selection_set, fragments);
            }
            Definition::Operation(operation) => {
                let mut body = Body::default();
                let (name, variables, directives) = match operation {
                    OperationDefinition::Query(query) => (
                        &query.name,
                        &query.variable_definitions[..],
                        &query.directives[..],
                    ),
                    OperationDefinition::Mutation(mutation) => (
                        &mutation.name,
                        &mutation.variable_definitions[..],
                        &mutation.directives[..],
                    ),
                    OperationDefinition::Subscription(subscription) => (
                        &subscription.name,
                        &subscription.variable_definitions[..],
                        &subscription.directives[..],
                    ),
                    OperationDefinition::SelectionSet(_) => (&None, &[][..], &[][..]),
                };
                if let Some(name) = name {
                    body.name(name.as_ref());
                }
                body.variables(variables);
                body.directives(directives);
                body.selections(selection_set(operation), fragments);
                bodies.push(body);
            }
        }
    }
    bodies
}

/// Follows the spreads of `bodies` and checks nesting, cycles and size.
///
/// The size covers every operation and every fragment that nothing spreads,
/// because validation reads them all. Returns which bodies are spread.
fn expand(bodies: &[Body], nesting: usize, allowed: u64) -> Result<Vec<bool>, DocumentRefusal> {
    // Resolve each body after everything it spreads. `waiting` counts a body's
    // unresolved spreads and `users` is the reverse of `spreads`.
    let mut waiting = bodies
        .iter()
        .map(|body| body.spreads.len())
        .collect::<Vec<_>>();
    let mut depth = bodies.iter().map(|body| body.depth).collect::<Vec<_>>();
    let mut size = bodies.iter().map(Body::size).collect::<Vec<_>>();
    let mut users = vec![Vec::new(); bodies.len()];
    for (user, body) in bodies.iter().enumerate() {
        for &(target, around) in &body.spreads {
            users[target].push((user, around));
        }
    }
    let mut ready = (0..bodies.len())
        .filter(|&index| waiting[index] == 0)
        .collect::<Vec<_>>();
    let mut resolved = 0;
    let mut total = 0_u64;
    while let Some(index) = ready.pop() {
        resolved += 1;
        if depth[index] > nesting {
            return Err(DocumentRefusal::Nesting);
        }
        if users[index].is_empty() {
            total = total.saturating_add(size[index]);
        }
        if size[index].max(total) > allowed {
            return Err(DocumentRefusal::ExpandedSize);
        }
        for &(user, around) in &users[index] {
            depth[user] = depth[user].max(around + depth[index]);
            size[user] = size[user].saturating_add(size[index]);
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
    Ok(users.iter().map(|users| !users.is_empty()).collect())
}

/// Fields that share a response name in one merged selection set.
struct Overlapping<'d, 'a, T: Text<'a>> {
    fields: u64,
    /// Cost of comparing two of the fields, without their selection sets.
    weight: u64,
    introspection: Introspection,
    sets: Vec<&'d SelectionSet<'a, T>>,
}

/// Position relative to the introspection entry points.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
enum Introspection {
    #[default]
    Outside,
    /// Inside, below this many nested lists.
    Inside(usize),
}

impl Introspection {
    fn enter(self, field: &str) -> Self {
        match (self, field) {
            (Self::Outside, "__schema" | "__type") => Self::Inside(0),
            (Self::Inside(lists), "fields" | "interfaces" | "possibleTypes" | "inputFields") => {
                Self::Inside(lists + 1)
            }
            _ => self,
        }
    }
}

/// Counts the comparisons GraphQL validation makes between selections that can
/// overlap: every pair of fields with one response name, and every pair of
/// fragments spread together.
struct Overlap<'d, 'a, T: Text<'a>> {
    fragments: &'d Fragments<'d, 'a, T>,
    remaining: u64,
}

impl<'d, 'a, T: Text<'a>> Overlap<'d, 'a, T> {
    fn spend(&mut self, comparisons: u64) -> Result<(), DocumentRefusal> {
        self.remaining = self
            .remaining
            .checked_sub(comparisons)
            .ok_or(DocumentRefusal::Overlap)?;
        Ok(())
    }

    /// Follows spreads, so the caller must have refused cycles and bounded the
    /// expanded size.
    fn check(&mut self, root: &'d SelectionSet<'a, T>) -> Result<(), DocumentRefusal> {
        let mut pending = vec![(vec![root], Introspection::Outside)];
        while let Some((sets, introspection)) = pending.pop() {
            let mut groups = HashMap::<&str, Overlapping<'d, 'a, T>>::new();
            let (mut selections, mut spreads, mut spread_selections) = (0_u64, 0_u64, 0_u64);
            let members = sets.len() as u64;
            for set in sets {
                // Validation reads a fragment once for each selection set.
                let mut seen = HashSet::new();
                let mut reading = vec![(set, false)];
                while let Some((set, in_spread)) = reading.pop() {
                    selections += set.items.len() as u64;
                    if in_spread {
                        spread_selections += set.items.len() as u64;
                    }
                    for selection in &set.items {
                        match selection {
                            Selection::Field(field) => {
                                let introspection = introspection.enter(field.name.as_ref());
                                if introspection >= Introspection::Inside(INTROSPECTION_LIST_LIMIT)
                                {
                                    return Err(DocumentRefusal::IntrospectionNesting);
                                }
                                add_field(&mut groups, field, introspection);
                            }
                            Selection::InlineFragment(fragment) => {
                                reading.push((&fragment.selection_set, in_spread));
                            }
                            Selection::FragmentSpread(spread) => {
                                let name = spread.fragment_name.as_ref();
                                if seen.insert(name) {
                                    spreads += 1;
                                    for fragment in self.fragments.named(name) {
                                        reading.push((&fragment.selection_set, true));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            self.spend(pairs(spreads))?;
            self.spend(
                (members - 1).saturating_mul(selections) / READS_PER_COMPARISON
                    + spreads.saturating_sub(1).saturating_mul(spread_selections)
                        / READS_PER_COMPARISON,
            )?;
            for group in groups.into_values() {
                self.spend(pairs(group.fields).saturating_mul(group.weight))?;
                if !group.sets.is_empty() {
                    pending.push((group.sets, group.introspection));
                }
            }
        }
        Ok(())
    }
}

fn add_field<'d, 'a, T: Text<'a>>(
    groups: &mut HashMap<&'d str, Overlapping<'d, 'a, T>>,
    field: &'d Field<'a, T>,
    introspection: Introspection,
) {
    let name = field.name.as_ref();
    let response_name = field.alias.as_ref().map_or(name, AsRef::as_ref);
    let group = groups.entry(response_name).or_insert_with(|| Overlapping {
        fields: 0,
        weight: 0,
        introspection,
        sets: Vec::new(),
    });
    group.fields += 1;
    group.weight = group.weight.max(
        1 + (name.len() + response_name.len()) as u64 / BYTES_PER_UNIT
            + field.arguments.len() as u64 / 4,
    );
    group.introspection = group.introspection.max(introspection);
    if !field.selection_set.items.is_empty() {
        group.sets.push(&field.selection_set);
    }
}

fn pairs(count: u64) -> u64 {
    count.saturating_mul(count.saturating_sub(1)) / 2
}

/// Most errors that validation reports for one document.
const MAX_VALIDATION_ERRORS: usize = 100;

/// A validation rule that reports nothing and drops errors beyond
/// [`MAX_VALIDATION_ERRORS`]. Rules share one list, and each step runs the
/// rules in the order they were added.
pub(crate) struct ErrorLimit;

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
        context.errors.truncate(MAX_VALIDATION_ERRORS);
    }

    fn leave_document(
        &mut self,
        _: &mut OperationVisitorContext<'doc>,
        context: &mut ValidationErrorContext,
        _: &Document<'static, String>,
    ) {
        context.errors.truncate(MAX_VALIDATION_ERRORS);
        context.errors.shrink_to_fit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hive_router::graphql_tools::{
        parser::{parse_query, parse_schema},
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

    fn check_with(query: &str, limits: &RequestLimits) -> Result<(), DocumentRefusal> {
        DocumentLimits::new(limits)
            .check(&parse_query::<&str>(query).unwrap())
            .map(drop)
    }

    fn check(query: &str) -> Result<(), DocumentRefusal> {
        check_with(query, &RequestLimits::default())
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

    #[test]
    fn size_limit_counts_each_spread() {
        let limit = *EXPANDED_SIZE.start() as usize;
        // Two spreads of a fragment with one field, its list and the elements.
        let twice = |elements: usize| {
            format!(
                "{{ ...F ...F }} fragment F on Query {{ a(b: [{}]) }}",
                "1 ".repeat(elements)
            )
        };
        let elements = (limit - 2) / 2 - 2;
        assert_eq!(check(&twice(elements)), Ok(()));
        assert_eq!(
            check(&twice(elements + 1)),
            Err(DocumentRefusal::ExpandedSize)
        );
        // The size a document is written with is not limited here.
        let once = twice(3 * limit).replacen("...F ...F", "...F", 1);
        assert_eq!(check(&once), Ok(()));
        // Strings count, and so does every operation that spreads a fragment.
        let text = format!(
            "{{ ...F ...F }} fragment F on Query {{ a(b: \"{}\") }}",
            "a".repeat(limit * BYTES_PER_UNIT as usize)
        );
        assert_eq!(check(&text), Err(DocumentRefusal::ExpandedSize));
        let operations = format!(
            "query A {{ ...F }} query B {{ ...F }} {}",
            &twice(elements + 1)["{ ...F ...F }".len()..]
        );
        assert_eq!(check(&operations), Err(DocumentRefusal::ExpandedSize));
    }

    #[test]
    fn overlap_limit_counts_pairs() {
        // 316 selections make 49,770 pairs and 317 make 50,086.
        let fields = |count: usize| format!("{{ {} }}", "a ".repeat(count));
        assert_eq!(check(&fields(316)), Ok(()));
        assert_eq!(check(&fields(317)), Err(DocumentRefusal::Overlap));
        let fragments = |count: usize| {
            let spreads = (0..count)
                .map(|index| format!("...F{index}"))
                .collect::<Vec<_>>();
            format!("{{ {} }}", spreads.join(" "))
        };
        assert_eq!(check(&fragments(316)), Ok(()));
        assert_eq!(check(&fragments(317)), Err(DocumentRefusal::Overlap));
        // Different response names do not overlap.
        let distinct = (0..3_000)
            .map(|index| format!("a{index}: a"))
            .collect::<Vec<_>>();
        assert_eq!(check(&format!("{{ {} }}", distinct.join(" "))), Ok(()));
        // A fragment is compared once in one selection set, but again in each
        // selection set that overlaps with it.
        let body = "fragment F on Query { b c }";
        let spreads = format!("{{ {} }} {body}", "...F ".repeat(1_000));
        assert_eq!(check(&spreads), Ok(()));
        let sets = format!("{{ {} }} {body}", "a { ...F } ".repeat(200));
        assert_eq!(check(&sets), Err(DocumentRefusal::Overlap));
        // Fragments that nothing spreads are validated too.
        let unused = format!("{{ a }} fragment F on Query {}", fields(317));
        assert_eq!(check(&unused), Err(DocumentRefusal::Overlap));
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
        // The same names outside introspection are ordinary fields.
        assert_eq!(
            check("{ fields { fields { fields { fields { name } } } } }"),
            Ok(())
        );
    }

    #[test]
    fn size_and_overlap_limits_follow_the_configured_fields_up_to_their_maximum() {
        let fields = |fields| DocumentLimits::new(&RequestLimits::new().with_max_fields(fields));
        for (configured, size, comparisons) in [
            (1, 10_000, 50_000),
            (500, 10_000, 50_000),
            (1_000, 10_000, 50_000),
            (2_000, 20_000, 100_000),
            (1_000_000, 200_000, 500_000),
        ] {
            let limits = fields(configured);
            assert_eq!(limits.expanded_size, size, "{configured}");
            assert_eq!(limits.comparisons, comparisons, "{configured}");
        }
    }

    /// A screen built from components: each declares the fields it needs on an
    /// object, several share a smaller component, and lists nest.
    #[test]
    fn accepts_ordinary_fragment_reuse() {
        let components = 25;
        let mut query = String::from("query Screen($first: Int!) {");
        for list in 0..6 {
            query.push_str(&format!(" list{list}(first: $first) {{ edges {{ node {{"));
            for component in 0..components {
                query.push_str(&format!(" ...Component{component}"));
            }
            query.push_str(" } cursor } pageInfo { hasNextPage endCursor } }");
        }
        query.push('}');
        for component in 0..components {
            query.push_str(&format!(
                " fragment Component{component} on Item {{ __typename id name field{component} \
                 owner {{ __typename id ...Avatar }} }}"
            ));
        }
        query.push_str(" fragment Avatar on User { __typename id name image(size: 64) { url } }");
        assert_eq!(check(&query), Ok(()));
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
            let errors = errors(format!("{{ {query} }}"));
            assert_eq!(errors.len(), MAX_VALIDATION_ERRORS);
            assert!(errors.iter().all(|error| error.error_code != "ErrorLimit"));
        }
    }
}
