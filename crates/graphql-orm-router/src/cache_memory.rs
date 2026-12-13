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
    #[cfg(test)]
    pub(crate) rounds: u64,
    #[cfg(test)]
    pub(crate) panics: u64,
}

/// Accounts for the memory held by Hive's operation caches and keeps it below
/// a budget.
pub(crate) struct CacheMemory {
    budget: usize,
    documents: Mutex<Vec<NewDocument>>,
    missed: Notify,
    used: AtomicBool,
    latest: Mutex<CacheMemorySnapshot>,
    #[cfg(test)]
    panic_next_round: AtomicBool,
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
            #[cfg(test)]
            panic_next_round: AtomicBool::new(false),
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

    #[cfg(test)]
    pub(crate) fn panic_next_round(&self) {
        self.panic_next_round.store(true, Ordering::Release);
        self.missed.notify_one();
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
                self.run_round(
                    &mut sizes,
                    |key| shared_state.parse_cache.contains_key(&key),
                    async |known| self.round(known, &shared_state, &schema_state).await,
                )
                .await;
            }
            time::sleep(ROUND_INTERVAL).await;
        }
    }

    fn ingest_parsed_documents(&self, known: &mut Sizes) {
        self.ingest_parsed_documents_with(known, parsed_bytes);
    }

    fn ingest_parsed_documents_with(
        &self,
        known: &mut Sizes,
        mut measure: impl FnMut(&ParsedDocument, usize) -> usize,
    ) {
        let new_documents = std::mem::take(
            &mut *self
                .documents
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for new in new_documents {
            if let Some(document) = new.document.upgrade()
                && let Some(bytes) =
                    crate::containment::contain_now("operation cache accounting", || {
                        measure(&document, new.source_bytes)
                    })
            {
                known.insert(Slot::Parsed(new.key), Some(bytes));
            }
        }
    }

    /// Runs one accounting round and contains any unexpected panic.
    ///
    /// `work` borrows `sizes` immutably and returns the replacement map only on
    /// completion, so a panic cannot leave `sizes` half-changed. After a panic,
    /// parsed-document entries that were already measured safely and are still
    /// present in Hive's parse cache are kept because Hive does not expose
    /// cached ASTs for re-measurement; evicted parsed entries and all other
    /// cache slots are dropped.
    async fn run_round<F>(
        &self,
        sizes: &mut Sizes,
        mut parsed_still_cached: impl FnMut(u64) -> bool,
        work: F,
    ) where
        F: AsyncFnOnce(&Sizes) -> Sizes,
    {
        self.ingest_parsed_documents(sizes);
        // A failed round must not end the accounting: without it the caches
        // would be limited by entry count only.
        match AssertUnwindSafe(work(sizes)).catch_unwind().await {
            Ok(live) => *sizes = live,
            Err(panic) => {
                crate::containment::report("operation cache accounting", panic);
                if crate::containment::contain_now("operation cache accounting", || {
                    sizes.retain(|slot, _| match *slot {
                        Slot::Parsed(key) => parsed_still_cached(key),
                        _ => false,
                    });
                })
                .is_none()
                {
                    sizes.clear();
                }
                #[cfg(test)]
                {
                    self.latest
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .panics += 1;
                }
            }
        }
    }

    async fn round(
        &self,
        known: &Sizes,
        shared_state: &RouterSharedState,
        schema_state: &SchemaState,
    ) -> Sizes {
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
        #[cfg(test)]
        assert!(
            !self.panic_next_round.swap(false, Ordering::AcqRel),
            "synthetic cache accounting failure"
        );
        for (runtime, validated, normalized, planned) in &runtimes {
            let runtime = *runtime;
            for (key, errors) in validated.iter() {
                let slot = Slot::Validated { runtime, key: *key };
                measure_slot(known, &mut live, &mut unreported, slot, || {
                    validated_bytes(&errors)
                });
            }
            for (key, operation) in normalized.iter() {
                let slot = Slot::Normalized { runtime, key: *key };
                measure_slot(known, &mut live, &mut unreported, slot, || {
                    let introspection = operation.operation_for_introspection.as_deref();
                    structure_bytes(&*operation.operation_for_plan)
                        + introspection.map_or(0, structure_bytes)
                        + projection_bytes(&operation.projection_plan)
                });
            }
            for (key, operation) in planned.iter() {
                let slot = Slot::Planned { runtime, key: *key };
                measure_slot(known, &mut live, &mut unreported, slot, || {
                    plan_bytes(&*operation.plan)
                });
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
        let mut latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        latest.retained_bytes = retained;
        latest.removed_entries += removed.len() as u64;
        #[cfg(test)]
        {
            latest.rounds += 1;
        }
        live
    }
}

/// Hive's own key for a parsed document.
fn parse_cache_key(query: &Option<String>) -> u64 {
    let mut hasher = xxhash_rust::xxh3::Xxh3::new();
    query.hash(&mut hasher);
    hasher.finish()
}

/// Reuses a known size for `slot` or measures it behind panic containment.
/// An entry whose measurement panics is queued for removal so it cannot stay
/// outside the budget or break later rounds.
fn measure_slot(
    known: &Sizes,
    live: &mut Sizes,
    unmeasurable: &mut Vec<Slot>,
    slot: Slot,
    measure: impl FnOnce() -> usize,
) {
    if let Some(size) = known.get(&slot).copied().flatten() {
        live.insert(slot, Some(size));
    } else if let Some(size) =
        crate::containment::contain_now("operation cache accounting", measure)
    {
        live.insert(slot, Some(size));
    } else {
        unmeasurable.push(slot);
    }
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

/// Estimates a query plan.
///
/// Its serialized form leaves out what Hive works out once for each fetch, above
/// all the shape of its response. That lists every field again for each object
/// type that selects others, so it can be far larger than the fetch itself. Hive
/// shows the shape only as debug text, which is three to five times as long as
/// the arrays of numbers and names that it describes.
fn plan_bytes(plan: &(impl Serialize + std::fmt::Debug)) -> usize {
    const TEXT_PER_BYTE: usize = 3;

    struct Counter(usize);

    impl std::fmt::Write for Counter {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            self.0 += text.len();
            Ok(())
        }
    }

    let mut counter = Counter(0);
    // Counting cannot fail.
    let _ = std::fmt::write(&mut counter, format_args!("{plan:?}"));
    structure_bytes(plan) + counter.0 / TEXT_PER_BYTE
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
            utils::{
                cancellation::CancellationToken,
                parsing::{parse_operation, parse_schema},
            },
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

    /// Hive prepares a list of 16 bytes for each field of each object type that
    /// selects other fields than its siblings.
    #[test]
    fn a_plan_counts_the_prepared_shape_of_its_responses() {
        let types = (0..NAMES)
            .map(|index| format!("type Member{index:03} implements Many {{ id: ID own: ID }} "))
            .collect::<String>();
        let schema = format!("type Query {{ many: Many }} interface Many {{ id: ID }} {types}");
        let graph = crate::federation::build_active_graph(
            &[crate::federation::CandidateSubgraph::new(
                "members",
                "http://127.0.0.1:4201/graphql",
                &schema,
            )],
            1,
        )
        .unwrap();
        let shared = (0..NAMES)
            .map(|index| format!("shared{index}: id "))
            .collect::<String>();
        let own = (0..NAMES)
            .map(|index| format!("... on Member{index:03} {{ own{index}: own }} "))
            .collect::<String>();
        let planner = &graph.hive.planner;
        let operation = normalize_operation(
            planner.supergraph(),
            &parse_operation(&format!("{{ many {{ {shared} {own} }} }}")),
            None,
        )
        .unwrap();
        let plan = planner
            .plan_from_normalized_operation(
                operation.executable_operation(),
                Default::default(),
                &CancellationToken::new(),
            )
            .unwrap()
            .into_executable(planner.supergraph());
        let (shown, shape) = (structure_bytes(&plan), NAMES * NAMES * 16);
        assert!(shown < shape, "{shown} {shape}");
        assert!(plan_bytes(&plan) > shape, "{} {shape}", plan_bytes(&plan));
    }

    #[test]
    fn ingest_parsed_documents_contains_a_panic_and_keeps_other_documents() {
        let cache_memory = CacheMemory::default();
        let existing_query = Some("query Existing { hello }".to_owned());
        let bad_query = Some("query Panicking { hello }".to_owned());
        let good_query = Some("query Healthy { hello }".to_owned());
        let bad_doc = Arc::new(parse_operation(bad_query.as_deref().unwrap()));
        let good_doc = Arc::new(parse_operation(good_query.as_deref().unwrap()));
        let existing_key = parse_cache_key(&existing_query);
        let bad_key = parse_cache_key(&bad_query);
        let good_key = parse_cache_key(&good_query);

        cache_memory.document_parsed(&bad_query, &bad_doc);
        cache_memory.document_parsed(&good_query, &good_doc);

        let mut sizes = Sizes::from([(Slot::Parsed(existing_key), Some(1_024))]);
        let bad_ptr = Arc::as_ptr(&bad_doc);
        cache_memory.ingest_parsed_documents_with(&mut sizes, |doc, source_bytes| {
            assert!(
                !std::ptr::eq(doc, bad_ptr),
                "synthetic single-document measurement failure"
            );
            parsed_bytes(doc, source_bytes)
        });

        assert_eq!(sizes.get(&Slot::Parsed(existing_key)), Some(&Some(1_024)));
        assert!(!sizes.contains_key(&Slot::Parsed(bad_key)));
        assert!(
            matches!(sizes.get(&Slot::Parsed(good_key)), Some(Some(bytes)) if *bytes > 0),
            "other parsed documents must still be measured after one panics: {sizes:?}"
        );
    }

    #[test]
    fn measure_slot_contains_a_panic_and_marks_only_that_entry_for_removal() {
        let known = Sizes::new();
        let mut live = Sizes::new();
        let mut unmeasurable = Vec::new();
        let failing = Slot::Planned { runtime: 1, key: 1 };
        let healthy = Slot::Planned { runtime: 1, key: 2 };

        measure_slot(&known, &mut live, &mut unmeasurable, failing, || {
            panic!("synthetic entry measurement failure");
        });
        measure_slot(&known, &mut live, &mut unmeasurable, healthy, || 4_096);

        assert_eq!(unmeasurable, vec![failing]);
        assert!(!live.contains_key(&failing));
        assert_eq!(live.get(&healthy), Some(&Some(4_096)));
    }

    #[test]
    fn run_round_keeps_parsed_sizes_and_clears_other_slots_after_a_panic() {
        let cache_memory = CacheMemory::default();
        let query = Some("query Kept { hello }".to_owned());
        let evicted_query = Some("query Evicted { hello }".to_owned());
        let document = Arc::new(parse_operation(query.as_deref().unwrap()));
        let parsed_key = parse_cache_key(&query);
        let evicted_key = parse_cache_key(&evicted_query);
        cache_memory.document_parsed(&query, &document);

        let mut sizes = Sizes::from([
            (Slot::Parsed(evicted_key), Some(2_048)),
            (Slot::Validated { runtime: 1, key: 1 }, Some(512)),
            (Slot::Normalized { runtime: 1, key: 2 }, Some(4_096)),
            (Slot::Planned { runtime: 1, key: 3 }, Some(8_192)),
        ]);

        futures::executor::block_on(cache_memory.run_round(
            &mut sizes,
            |key| key == parsed_key,
            async |_| {
                panic!("synthetic size calculation failure");
            },
        ));

        assert!(
            matches!(sizes.get(&Slot::Parsed(parsed_key)), Some(Some(bytes)) if *bytes > 0),
            "parsed document size must survive a contained round panic: {sizes:?}"
        );
        assert!(
            !sizes.contains_key(&Slot::Parsed(evicted_key)),
            "evicted parsed document sizes must be dropped on a contained panic: {sizes:?}"
        );
        assert_eq!(
            sizes.len(),
            1,
            "evicted parsed and non-parsed slots must be cleared: {sizes:?}"
        );
        assert_eq!(cache_memory.latest().panics, 1);
    }
}
