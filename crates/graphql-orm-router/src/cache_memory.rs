//! Bounds the memory that Hive's operation caches retain, in bytes.
//!
//! Hive keeps the parsed document, validation errors, normalized operation and
//! plan of each distinct operation, and limits those caches by entry count
//! only. [`CacheMemory`] estimates the size of every cached value and removes
//! the largest ones once the caches of all live graphs together exceed one
//! budget. Entry counts stay as Hive configures them, so a workload below the
//! budget behaves as if this module did not exist.
//!
//! The work happens in a background task that runs after cache misses. Requests
//! answered from the caches do no accounting. The sizes are estimates, and the
//! task can lag behind by one round, so the budget is not an exact limit.
//! Values that a running request still uses are freed when it finishes.

use std::{
    collections::{HashMap, HashSet},
    hash::{Hash, Hasher},
    mem::size_of,
    panic::AssertUnwindSafe,
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use futures::FutureExt as _;
use hive_router::{
    RouterSharedState, SchemaState,
    executor::projection::plan::{Condition, Guard, ProjectionPlan, Range},
    graphql_tools::{
        parser::query::{
            Definition, Directive, Document, OperationDefinition, Selection, SelectionSet, Value,
        },
        validation::utils::ValidationError,
    },
    tokio::{sync::Notify, time},
};
use serde::Serialize;

/// Estimated bytes that all operation caches may hold together.
pub(crate) const DEFAULT_BUDGET_BYTES: usize = 512 * 1024 * 1024;

/// Shortest pause between two rounds of accounting.
const ROUND_INTERVAL: Duration = Duration::from_millis(100);

/// Longest delay before a miss that no hook reports, such as another operation
/// of an already parsed document, is accounted for.
const UNREPORTED_MISS_INTERVAL: Duration = Duration::from_secs(1);

/// Allocator and bookkeeping overhead of one heap allocation.
const ALLOCATION: usize = 16;

/// Bookkeeping that a cache keeps for each entry.
const ENTRY: usize = 512;

type ParsedDocument = Document<'static, String>;

/// Where a cached value lives. `runtime` is the address of the graph runtime
/// that owns the cache.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Slot {
    Parsed(u64),
    Validated { runtime: usize, key: u64 },
    Normalized { runtime: usize, key: u64 },
    Planned { runtime: usize, key: u128 },
}

/// The estimated size of each cached value. `None` marks a parsed document that
/// was found in the cache but has not been reported by the parse hook yet.
type Sizes = HashMap<Slot, Option<usize>>;

/// A document that the parse hook saw entering the cache.
struct NewDocument {
    key: u64,
    document: Weak<ParsedDocument>,
    source_bytes: usize,
}

/// What the latest round found.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct CacheMemorySnapshot {
    pub(crate) retained_bytes: usize,
    pub(crate) removed_entries: u64,
}

/// Accounts for the memory held by Hive's operation caches and keeps it below
/// a budget.
pub(crate) struct CacheMemory {
    budget: usize,
    documents: Mutex<Vec<NewDocument>>,
    missed: Notify,
    used: AtomicBool,
    latest: Mutex<CacheMemorySnapshot>,
}

impl Default for CacheMemory {
    fn default() -> Self {
        Self::new(DEFAULT_BUDGET_BYTES)
    }
}

impl CacheMemory {
    pub(crate) fn new(budget: usize) -> Self {
        Self {
            budget,
            documents: Mutex::default(),
            missed: Notify::new(),
            used: AtomicBool::new(false),
            latest: Mutex::default(),
        }
    }

    /// Records a document that Hive has just parsed and cached.
    pub(crate) fn document_parsed(&self, query: &Option<String>, document: &Arc<ParsedDocument>) {
        self.documents
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(NewDocument {
                key: parse_cache_key(query),
                document: Arc::downgrade(document),
                source_bytes: query.as_ref().map_or(0, String::len),
            });
        self.missed.notify_one();
    }

    /// Records that Hive has just planned and cached an operation.
    pub(crate) fn operation_planned(&self) {
        self.missed.notify_one();
    }

    /// Records that an operation reached normalization, whose cache misses no
    /// hook reports.
    pub(crate) fn operation_normalized(&self) {
        if !self.used.load(Ordering::Relaxed) {
            self.used.store(true, Ordering::Relaxed);
        }
    }

    #[cfg(test)]
    pub(crate) fn latest(&self) -> CacheMemorySnapshot {
        *self.latest.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keeps the caches within the budget until the router stops.
    pub(crate) async fn run(
        self: Arc<Self>,
        shared_state: Arc<RouterSharedState>,
        schema_state: Arc<SchemaState>,
    ) {
        let mut sizes = Sizes::new();
        loop {
            let reported = hive_router::tokio::select! {
                () = self.missed.notified() => true,
                () = time::sleep(UNREPORTED_MISS_INTERVAL) => false,
            };
            if self.used.swap(false, Ordering::Relaxed) || reported {
                let round = self.round(&mut sizes, &shared_state, &schema_state);
                // A failed round must not end the accounting: without it the
                // caches would be limited by entry count only.
                if let Err(panic) = AssertUnwindSafe(round).catch_unwind().await {
                    crate::containment::report("operation cache accounting", panic);
                    sizes.clear();
                }
            }
            time::sleep(ROUND_INTERVAL).await;
        }
    }

    async fn round(
        &self,
        known: &mut Sizes,
        shared_state: &RouterSharedState,
        schema_state: &SchemaState,
    ) {
        let new_documents = std::mem::take(
            &mut *self
                .documents
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for new in new_documents {
            if let Some(document) = new.document.upgrade() {
                let bytes = parsed_bytes(&document, new.source_bytes);
                known.insert(Slot::Parsed(new.key), Some(bytes));
            }
        }

        // Cloning a cache clones a handle to it.
        let parsed = &shared_state.parse_cache;
        let mut runtimes = Vec::new();
        schema_state.for_each_runtime(|runtime| {
            runtimes.push((
                std::ptr::from_ref(runtime).addr(),
                runtime.validate_cache.clone(),
                runtime.normalize_cache.clone(),
                runtime.plan_cache.clone(),
            ));
        });

        // Rebuild the sizes from what the caches hold now, so that entries
        // Hive has replaced and graphs it has dropped are forgotten.
        let mut live = Sizes::with_capacity(known.len());
        let mut unreported = Vec::new();
        for (key, _) in parsed.iter() {
            let slot = Slot::Parsed(*key);
            let size = known.get(&slot).copied();
            if size == Some(None) {
                // Still unknown after a whole round: its size cannot be
                // determined any more.
                unreported.push(slot);
            } else {
                live.insert(slot, size.flatten());
            }
        }
        for (runtime, validated, normalized, planned) in &runtimes {
            let runtime = *runtime;
            let mut measure = |slot, measured: &dyn Fn() -> usize| {
                let size = known.get(&slot).copied().flatten().unwrap_or_else(measured);
                live.insert(slot, Some(size));
            };
            for (key, errors) in validated.iter() {
                let slot = Slot::Validated { runtime, key: *key };
                measure(slot, &|| validated_bytes(&errors));
            }
            for (key, operation) in normalized.iter() {
                let slot = Slot::Normalized { runtime, key: *key };
                measure(slot, &|| {
                    let introspection = operation.operation_for_introspection.as_deref();
                    structure_bytes(&*operation.operation_for_plan)
                        + introspection.map_or(0, structure_bytes)
                        + projection_bytes(&operation.projection_plan)
                });
            }
            for (key, operation) in planned.iter() {
                let slot = Slot::Planned { runtime, key: *key };
                measure(slot, &|| structure_bytes(&*operation.plan));
            }
        }

        let (removed, retained) = over_budget(&live, self.budget);
        let removed = [unreported, removed].concat();
        for slot in &removed {
            live.remove(slot);
            let cached = |owner: usize| runtimes.iter().find(move |runtime| runtime.0 == owner);
            match *slot {
                Slot::Parsed(key) => parsed.invalidate(&key).await,
                Slot::Validated { runtime, key } => {
                    if let Some((_, validated, _, _)) = cached(runtime) {
                        validated.invalidate(&key).await;
                    }
                }
                Slot::Normalized { runtime, key } => {
                    if let Some((_, _, normalized, _)) = cached(runtime) {
                        normalized.invalidate(&key).await;
                    }
                }
                Slot::Planned { runtime, key } => {
                    if let Some((_, _, _, planned)) = cached(runtime) {
                        planned.invalidate(&key).await;
                    }
                }
            }
        }
        if !removed.is_empty() {
            // The caches free removed values when they process their queues.
            parsed.run_pending_tasks().await;
            for (_, validated, normalized, planned) in &runtimes {
                validated.run_pending_tasks().await;
                normalized.run_pending_tasks().await;
                planned.run_pending_tasks().await;
            }
            hive_router::tracing::warn!(
                removed_entries = removed.len(),
                retained_bytes = retained,
                budget_bytes = self.budget,
                "operation caches exceeded their memory budget; removed the largest entries"
            );
        }
        *known = live;
        let mut latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        latest.retained_bytes = retained;
        latest.removed_entries += removed.len() as u64;
    }
}

/// Hive's own key for a parsed document.
fn parse_cache_key(query: &Option<String>) -> u64 {
    let mut hasher = xxhash_rust::xxh3::Xxh3::new();
    query.hash(&mut hasher);
    hasher.finish()
}

/// Picks the entries to remove, largest first, and the bytes that remain.
/// Removal goes a quarter below the budget, so it does not run for each miss.
fn over_budget(sizes: &Sizes, budget: usize) -> (Vec<Slot>, usize) {
    let mut entries = sizes
        .iter()
        .filter_map(|(slot, size)| size.map(|size| (size, *slot)))
        .collect::<Vec<_>>();
    let mut retained = entries.iter().map(|(size, _)| size).sum::<usize>();
    if retained <= budget {
        return (Vec::new(), retained);
    }
    entries.sort_unstable_by_key(|(size, _)| std::cmp::Reverse(*size));
    let target = budget / 4 * 3;
    let removed = entries
        .into_iter()
        .take_while(|(size, _)| {
            let remove = retained > target;
            if remove {
                retained -= size;
            }
            remove
        })
        .map(|(_, slot)| slot)
        .collect();
    (removed, retained)
}

fn text_bytes(text: &str) -> usize {
    text.len() + ALLOCATION
}

/// A list at the size it grew to while the document was parsed. Hive shrinks
/// it afterwards, but what that frees lies between values that stay, where
/// hardly anything fits.
fn list_bytes<T>(list: &[T]) -> usize {
    match list.len() {
        0 => 0,
        length => length.next_power_of_two().max(4) * size_of::<T>() + ALLOCATION,
    }
}

fn validated_bytes(errors: &[ValidationError]) -> usize {
    let positions = size_of::<hive_router::graphql_tools::parser::Pos>();
    let errors = errors.iter().map(|error| {
        size_of::<ValidationError>()
            + text_bytes(&error.message)
            + error.locations.len() * positions
            + ALLOCATION
    });
    ENTRY + errors.sum::<usize>()
}

/// Estimates a value from its serialized form: the text it contains, plus the
/// node that each object, list or member stands for.
fn structure_bytes(value: &impl Serialize) -> usize {
    const NODE: usize = 64;

    struct Counter(usize);

    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let nodes = bytes
                .iter()
                .filter(|byte| matches!(byte, b'{' | b'[' | b','));
            self.0 += bytes.len() + NODE * nodes.count();
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut counter = Counter(ENTRY);
    // Counting cannot fail, and a value that cannot be serialized still counts
    // for the part that was written.
    let _ = serde_json::to_writer(&mut counter, value);
    counter.0
}

/// Estimates the response projection of an operation. It can list far more
/// fields than the normalized operation, because it is built first. It also keeps
/// the values of the enums and the types of the abstract types it selects.
fn projection_bytes(projection: &ProjectionPlan) -> usize {
    // Every table that grows with the operation counts twice, because it doubles
    // as it grows and leaves about its own size in holes.
    let mut tables = 0;
    // Names, and the sets of names that come from the schema.
    let mut text = 0;
    let (mut guards, mut sets) = (HashSet::new(), HashSet::new());
    let (mut conditions, mut names) = (HashSet::new(), HashSet::new());
    let mut set_bytes = |set| {
        if !sets.insert(set) {
            return 0;
        }
        let members = projection.members(set);
        let new = members.iter().filter(|name| names.insert(**name));
        let new = new.map(|name| size_of::<Range>() + projection.text(*name).len());
        size_of::<Range>() + size_of_val(members) + new.sum::<usize>()
    };
    let mut pending = vec![projection.root_fields()];
    while let Some(fields) = pending.pop() {
        for field in fields {
            // Repeated names count more than once.
            text += projection.response_key(field).len();
            tables += size_of_val(field);
            if field.has_children() {
                pending.push(projection.fields(field.children));
            }
            let mut field_guards = Vec::from_iter(field.parent_guard);
            let mut tests = Vec::from_iter(field.condition);
            while let Some(id) = tests.pop() {
                if !conditions.insert(id) {
                    continue;
                }
                let condition = projection.condition(id);
                tables += size_of_val(&condition);
                match condition {
                    Condition::And(left, right) | Condition::Or(left, right) => {
                        tests.extend([left, right]);
                    }
                    Condition::EnumValues(values) => text += set_bytes(values),
                    Condition::ParentType(guard) | Condition::FieldType(guard) => {
                        field_guards.push(guard);
                    }
                    Condition::Include(_) | Condition::Skip(_) => {}
                }
            }
            for guard in field_guards {
                if guards.insert(guard) {
                    let guard = projection.guard(guard);
                    tables += size_of_val(&guard);
                    if let Guard::Set(types) = guard {
                        text += set_bytes(types);
                    }
                }
            }
        }
    }
    2 * tables + text
}

/// Estimates a cached document: its syntax tree and the text Hive keeps of it.
fn parsed_bytes(document: &ParsedDocument, source_bytes: usize) -> usize {
    let mut bytes = ENTRY + source_bytes + list_bytes(&document.definitions);
    let (no_variables, no_directives) = (Vec::new(), Vec::new());
    let mut pending = Vec::new();
    for definition in &document.definitions {
        let (variables, directives, selections) = match definition {
            Definition::Fragment(fragment) => {
                bytes += text_bytes(&fragment.name) + text_bytes(fragment.type_condition.as_ref());
                (&no_variables, &fragment.directives, &fragment.selection_set)
            }
            Definition::Operation(OperationDefinition::SelectionSet(set)) => {
                (&no_variables, &no_directives, set)
            }
            Definition::Operation(OperationDefinition::Query(operation)) => (
                &operation.variable_definitions,
                &operation.directives,
                &operation.selection_set,
            ),
            Definition::Operation(OperationDefinition::Mutation(operation)) => (
                &operation.variable_definitions,
                &operation.directives,
                &operation.selection_set,
            ),
            Definition::Operation(OperationDefinition::Subscription(operation)) => (
                &operation.variable_definitions,
                &operation.directives,
                &operation.selection_set,
            ),
        };
        bytes += list_bytes(variables);
        for variable in variables {
            // Covers the name and a wrapped type.
            bytes += text_bytes(&variable.name) + 8 * ALLOCATION;
            bytes += variable.default_value.as_ref().map_or(0, value_bytes);
        }
        bytes += directives_bytes(directives);
        pending.push(selections);
    }
    while let Some(set) = pending.pop() {
        bytes += selection_set_bytes(set, &mut pending);
    }
    bytes
}

fn selection_set_bytes<'a>(
    set: &'a SelectionSet<'static, String>,
    pending: &mut Vec<&'a SelectionSet<'static, String>>,
) -> usize {
    let mut bytes = list_bytes(&set.items);
    for selection in &set.items {
        let directives = match selection {
            Selection::Field(field) => {
                bytes += text_bytes(&field.name);
                bytes += field.alias.as_deref().map_or(0, text_bytes);
                bytes += arguments_bytes(&field.arguments);
                if !field.selection_set.items.is_empty() {
                    pending.push(&field.selection_set);
                }
                &field.directives
            }
            Selection::FragmentSpread(spread) => {
                bytes += text_bytes(&spread.fragment_name);
                &spread.directives
            }
            Selection::InlineFragment(fragment) => {
                if let Some(condition) = &fragment.type_condition {
                    bytes += text_bytes(condition.as_ref());
                }
                pending.push(&fragment.selection_set);
                &fragment.directives
            }
        };
        bytes += directives_bytes(directives);
    }
    bytes
}

fn directives_bytes(directives: &[Directive<'static, String>]) -> usize {
    let each = directives
        .iter()
        .map(|directive| text_bytes(&directive.name) + arguments_bytes(&directive.arguments));
    list_bytes(directives) + each.sum::<usize>()
}

fn arguments_bytes(arguments: &[(String, Value<'static, String>)]) -> usize {
    let values = arguments
        .iter()
        .map(|(name, value)| text_bytes(name) + value_bytes(value));
    list_bytes(arguments) + values.sum::<usize>()
}

/// What a value allocates beyond its own size.
fn value_bytes(value: &Value<'static, String>) -> usize {
    match value {
        Value::Variable(text) | Value::Enum(text) | Value::String(text) => text_bytes(text),
        Value::List(values) => list_bytes(values) + values.iter().map(value_bytes).sum::<usize>(),
        Value::Object(fields) => arguments_bytes(fields),
        Value::Int(_) | Value::Float(_) | Value::Boolean(_) | Value::Null => 0,
    }
}

#[cfg(test)]
mod tests {
    use hive_router::{
        executor::introspection::schema::SchemaWithMetadata,
        query_planner::{
            ast::normalization::normalize_operation,
            consumer_schema::ConsumerSchema,
            state::supergraph_state::SupergraphState,
            utils::parsing::{parse_operation, parse_schema},
        },
    };

    use super::*;

    const NAMES: usize = 50;

    fn projection(sdl: &str, query: &str) -> usize {
        let schema = parse_schema(sdl);
        let metadata = ConsumerSchema::new_from_supergraph(&schema, false).schema_metadata();
        let operation = parse_operation(query);
        let operation =
            normalize_operation(&SupergraphState::new(&schema), &operation, None).unwrap();
        let (_, plan) = ProjectionPlan::from_operation(operation.executable_operation(), &metadata);
        projection_bytes(&plan)
    }

    #[test]
    fn a_selected_enum_counts_all_its_values() {
        let values = (0..NAMES)
            .map(|value| format!("VALUE_{value:03} "))
            .collect::<String>();
        let sdl = format!(
            "type Query {{ few: Few, many: Many, other: Many }} \
             enum Few {{ VALUE_000 }} enum Many {{ {values} }}"
        );
        let few = projection(&sdl, "{ few }");
        let many = projection(&sdl, "{ many }");
        assert!(many > few + NAMES * "VALUE_000".len(), "{few} {many}");
        // The same set is stored once, however many fields select it.
        let both = projection(&sdl, "{ many other }");
        assert!(both < many + few, "{few} {many} {both}");
    }

    #[test]
    fn a_selected_abstract_type_counts_all_its_types() {
        let types = (0..NAMES)
            .map(|index| format!("type Member{index:03} implements Many {{ id: ID }} "))
            .collect::<String>();
        let sdl = format!(
            "type Query {{ few: Few, many: Many }} \
             interface Few {{ id: ID }} interface Many {{ id: ID }} \
             type Single implements Few {{ id: ID }} {types}"
        );
        let few = projection(&sdl, "{ few { id } }");
        let many = projection(&sdl, "{ many { id } }");
        assert!(many > few + NAMES * "Member000".len(), "{few} {many}");
    }
}
