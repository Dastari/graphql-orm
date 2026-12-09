// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
//! Closure parity across backends. SQLite and PostgreSQL render the closure
//! as a recursive CTE; SQL Server unrolls it into a breadth-first search.
//! Each backend evaluates the same generated truth-table cases over the same
//! generated rows, and every admitted set must equal the one a reference
//! evaluator of the documented rules computes. So the backends admit
//! identical sets. The rows cover cycles, self-loops, chains longer than the
//! bound, unreachable and partially NULL pointers, roots, UNKNOWN targets and
//! non-unique (fan-out) composite keys. The cases cover both quantifiers,
//! `not()`, several bounds and nested closures, and closures whose target
//! holds a closure beside or inside a relation, a hand-written fragment or a
//! generated filter with a relation predicate.
//!
//! The run prints a fingerprint of every admitted set, which is the same on
//! every backend.

#[path = "support/closure_legacy.rs"]
mod closure_legacy;
#[cfg(feature = "_mssql")]
#[allow(dead_code)]
#[path = "support/owned_mssql.rs"]
mod owned_mssql;
#[cfg(feature = "postgres")]
#[allow(dead_code)]
#[path = "support/owned_postgres.rs"]
mod owned_postgres;
use graphql_orm::graphql::orm::{FilterExpression, RelationFilterBudget};
use graphql_orm::prelude::*;
use std::collections::BTreeMap;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(table = "closure_parity_nodes", plural = "ClosureParityNodes")
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "closure_parity_nodes",
        plural = "ClosureParityNodes"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "closure_parity_nodes",
        plural = "ClosureParityNodes"
    )
)]
struct ClosureParityNode {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: i64,
    parent_id: Option<i64>,
    #[filterable(type = "number")]
    score: Option<i64>,
    key_a: Option<i64>,
    key_b: Option<i64>,
    ptr_a: Option<i64>,
    ptr_b: Option<i64>,
    name: Option<String>,
    label: Option<String>,
    /// The row this one points at, for generated relation filters.
    #[relation(
        target = "ClosureParityNode",
        from = "parent_id",
        to = "id",
        multiple,
        filter,
        emit_fk = false
    )]
    parents: Vec<ClosureParityNode>,
}

/// Text pointers and keys under declared collations. `ptr`/`tag` pair a
/// case-insensitive pointer with a case-sensitive key; `ptr_ci`/`tag_ci`
/// are both case-insensitive.
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(table = "closure_text_nodes", plural = "ClosureTextNodes")
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "closure_text_nodes",
        plural = "ClosureTextNodes"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "closure_text_nodes",
        plural = "ClosureTextNodes"
    )
)]
struct ClosureTextNode {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: i64,
    parent_id: Option<i64>,
    ptr: Option<String>,
    tag: Option<String>,
    ptr_ci: Option<String>,
    tag_ci: Option<String>,
    score: Option<i64>,
}
#[cfg(feature = "sqlite")]
schema_roots! { query_custom_ops: [], entities: [ClosureParityNode, ClosureTextNode] }
#[cfg(feature = "postgres")]
schema_roots! { backend: "postgres", query_custom_ops: [], entities: [ClosureParityNode, ClosureTextNode] }
#[cfg(feature = "_mssql")]
schema_roots! { backend: "mssql", schema_policy: "external_writable", query_custom_ops: [], entities: [ClosureParityNode, ClosureTextNode] }

type B = DefaultBackend;
type Node = ClosureParityNode;

/// The key relations walked: a unique parent chain, a composite key that is
/// not unique, and a single non-unique key.
#[derive(Clone, Copy, Debug)]
enum Keys {
    Parent,
    Composite,
    FanOut,
}
impl Keys {
    fn columns(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Parent => &[("parent_id", "id")],
            Self::Composite => &[("ptr_a", "key_a"), ("ptr_b", "key_b")],
            Self::FanOut => &[("ptr_a", "key_a")],
        }
    }
    fn pointer(self, row: &Node) -> Vec<Option<i64>> {
        match self {
            Self::Parent => vec![row.parent_id],
            Self::Composite => vec![row.ptr_a, row.ptr_b],
            Self::FanOut => vec![row.ptr_a],
        }
    }
    fn key(self, row: &Node) -> Vec<Option<i64>> {
        match self {
            Self::Parent => vec![Some(row.id)],
            Self::Composite => vec![row.key_a, row.key_b],
            Self::FanOut => vec![row.key_a],
        }
    }
}

#[derive(Clone, Debug)]
enum Target {
    AtLeast(i64),
    Below(i64),
    ScoreIsNull,
    Not(Box<Target>),
    And(Box<Target>, Box<Target>),
    Or(Box<Target>, Box<Target>),
    Closure(ReadPredicateQuantifier, Keys, Box<Target>, u32),
    /// The inner target (column tests, `And` and `Or`) written by hand: a
    /// tree of `__gom_self.<column>` fragments.
    Written(Box<Target>),
    /// `ReadPredicate::related` over the same table: some row whose key
    /// equals this row's pointer matches the target.
    Related(Keys, Box<Target>),
    /// A generated where input with a relation predicate: some parent has
    /// `score >= .0`, and this row has `score < .1` when given.
    ParentFilter(i32, Option<i32>),
    /// SQLite only: the hand-written `score & 4`, which is 4 (TRUE, and not
    /// 1) for score 5, 0 for score 1 and NULL for a NULL score.
    #[cfg(feature = "sqlite")]
    ScoreBit,
}
use Target::{And, AtLeast, Below, Closure, Not, Or, ParentFilter, Related, ScoreIsNull, Written};

/// A hand-written filter over the nodes: an expression of fragments.
struct Fragment(FilterExpression, bool);
impl DatabaseFilter for Fragment {
    fn to_sql_conditions(&self) -> (Vec<String>, Vec<SqlValue>) {
        unreachable!("the filter returns its own expression")
    }
    fn is_empty(&self) -> bool {
        false
    }
}
impl ReadVisibilityFilter for Fragment {
    fn entity_type_id() -> std::any::TypeId {
        std::any::TypeId::of::<Node>()
    }
    fn backend() -> DatabaseBackend {
        B::DIALECT
    }
    fn table_name() -> Option<&'static str> {
        Some(Node::TABLE_NAME)
    }
    fn is_stable_for_closure(&self) -> bool {
        self.1
    }
    fn to_row_bound_filter_expression(&self) -> Option<FilterExpression> {
        Some(self.0.clone())
    }
}

/// The generated where inputs behind [`Target::ParentFilter`], prepared with
/// a request context as a resolver prepares them.
const PARENT_FILTERS: [(i32, Option<i32>); 3] = [(5, None), (5, Some(5)), (1, None)];
static PREPARED_FILTERS: std::sync::OnceLock<
    BTreeMap<(i32, Option<i32>), ClosureParityNodeWhereInput>,
> = std::sync::OnceLock::new();

struct PrepareFilters;
#[async_graphql::Object]
impl PrepareFilters {
    async fn prepare(&self, ctx: &async_graphql::Context<'_>) -> async_graphql::Result<bool> {
        let mut prepared = BTreeMap::new();
        for (at_least, below) in PARENT_FILTERS {
            let score = |filter| Some(filter);
            let mut filter = ClosureParityNodeWhereInput {
                score: below.and_then(|below| {
                    score(IntFilter {
                        lt: Some(below),
                        ..Default::default()
                    })
                }),
                parents: Some(vec![ClosureParityNodeWhereInput {
                    score: score(IntFilter {
                        gte: Some(at_least),
                        ..Default::default()
                    }),
                    ..Default::default()
                }]),
                ..Default::default()
            };
            filter
                .__gom_prepare_read(ctx, 0, &mut RelationFilterBudget::new())
                .await?;
            prepared.insert((at_least, below), filter);
        }
        // Every fixture prepares the same clauses.
        let _ = PREPARED_FILTERS.set(prepared);
        Ok(true)
    }
}

impl Target {
    /// This target as a hand-written filter expression.
    fn fragment(&self) -> FilterExpression {
        let score = |test: &str, values| {
            FilterExpression::trusted_fragment(
                format!(
                    "__gom_self.{} {test}",
                    B::DIALECT.delimited_column_identifier("score")
                ),
                values,
            )
        };
        match self {
            AtLeast(value) => score(">= ?", vec![SqlValue::Int(*value)]),
            Below(value) => score("< ?", vec![SqlValue::Int(*value)]),
            ScoreIsNull => score("IS NULL", Vec::new()),
            #[cfg(feature = "sqlite")]
            Target::ScoreBit => score("& 4", Vec::new()),
            And(left, right) => FilterExpression::And(vec![left.fragment(), right.fragment()]),
            Or(left, right) => FilterExpression::Or(vec![left.fragment(), right.fragment()]),
            other => panic!("not a hand-written shape: {other:?}"),
        }
    }

    fn predicate(&self, legacy: bool) -> ReadPredicate {
        self.build(legacy).unwrap()
    }

    /// The predicate, or the refusal of a composition over a budget.
    fn build(&self, legacy: bool) -> async_graphql::Result<ReadPredicate> {
        // The original rendering of every closure composed from the leaf.
        let original = |predicate: ReadPredicate| {
            if legacy {
                predicate.__gom_original_closure_rendering()
            } else {
                predicate
            }
        };
        let score = |op, comparison, value| {
            if legacy {
                closure_legacy::predicate::<B, Node>("score", comparison, SqlValue::Int(value))
            } else {
                ReadPredicate::column::<B, Node>("score", op, SqlValue::Int(value)).unwrap()
            }
        };
        Ok(match self {
            AtLeast(value) => score(ReadPredicateOp::Gte, ">=", *value),
            Below(value) => score(ReadPredicateOp::Lt, "<", *value),
            ScoreIsNull if legacy => closure_legacy::null_test::<B, Node>("score", true),
            ScoreIsNull => ReadPredicate::is_null::<B, Node>("score").unwrap(),
            Written(target) => original(
                ReadPredicate::from_filter::<B, _>(&Fragment(target.fragment(), true)).unwrap(),
            ),
            #[cfg(feature = "sqlite")]
            Target::ScoreBit => original(
                ReadPredicate::from_filter::<B, _>(&Fragment(self.fragment(), true)).unwrap(),
            ),
            Related(keys, target) => {
                ReadPredicate::related::<B, Node, Node>(keys.columns(), target.build(legacy)?)?
            }
            ParentFilter(at_least, below) => original(
                ReadPredicate::from_filter::<B, _>(
                    &PREPARED_FILTERS.get().expect("the fixture prepares them")
                        [&(*at_least, *below)],
                )
                .unwrap(),
            ),
            Not(target) => target.build(legacy)?.not()?,
            And(left, right) => left.build(legacy)?.and(right.build(legacy)?)?,
            Or(left, right) => left.build(legacy)?.or(right.build(legacy)?)?,
            Closure(quantifier, keys, target, depth) => {
                ReadPredicate::related_closure_within::<B, Node>(
                    *quantifier,
                    keys.columns(),
                    target.build(legacy)?,
                    *depth,
                )?
            }
        })
    }

    /// The reference evaluator, per row: Kleene logic, `None` is UNKNOWN.
    fn truths(&self, rows: &[Node]) -> Vec<Option<bool>> {
        let each = |test: &dyn Fn(&Node) -> Option<bool>| rows.iter().map(test).collect();
        match self {
            AtLeast(value) => each(&|row| row.score.map(|score| score >= *value)),
            Below(value) => each(&|row| row.score.map(|score| score < *value)),
            ScoreIsNull => each(&|row| Some(row.score.is_none())),
            Written(target) => target.truths(rows),
            #[cfg(feature = "sqlite")]
            Target::ScoreBit => each(&|row| row.score.map(|score| score & 4 != 0)),
            // UNKNOWN with a NULL key column; otherwise the greatest truth
            // among the related rows, and FALSE when there is none.
            Related(keys, target) => {
                let truths = target.truths(rows);
                each(&|row| {
                    let pointer = keys.pointer(row);
                    if pointer.iter().any(Option::is_none) {
                        return None;
                    }
                    let related = rows
                        .iter()
                        .zip(&truths)
                        .filter(|(candidate, _)| keys.key(candidate) == pointer)
                        .map(|(_, truth)| *truth)
                        .collect::<Vec<_>>();
                    if related.contains(&Some(true)) {
                        Some(true)
                    } else if related.contains(&None) {
                        None
                    } else {
                        Some(false)
                    }
                })
            }
            // The generated relation clause is a plain `EXISTS`: TRUE or
            // FALSE, never UNKNOWN. The row's own comparison is three-valued.
            ParentFilter(at_least, below) => each(&|row| {
                let parent = rows.iter().any(|candidate| {
                    Some(candidate.id) == row.parent_id
                        && candidate
                            .score
                            .is_some_and(|score| score >= i64::from(*at_least))
                });
                match below.map(|below| row.score.map(|score| score < i64::from(below))) {
                    _ if !parent => Some(false),
                    Some(own) => own,
                    None => Some(true),
                }
            }),
            Not(target) => target
                .truths(rows)
                .into_iter()
                .map(|truth| truth.map(|truth| !truth))
                .collect(),
            And(left, right) => left
                .truths(rows)
                .into_iter()
                .zip(right.truths(rows))
                .map(|pair| match pair {
                    (Some(false), _) | (_, Some(false)) => Some(false),
                    (Some(true), Some(true)) => Some(true),
                    _ => None,
                })
                .collect(),
            Or(left, right) => left
                .truths(rows)
                .into_iter()
                .zip(right.truths(rows))
                .map(|pair| match pair {
                    (Some(true), _) | (_, Some(true)) => Some(true),
                    (Some(false), Some(false)) => Some(false),
                    _ => None,
                })
                .collect(),
            Closure(quantifier, keys, target, depth) => {
                let truths = target.truths(rows);
                (0..rows.len())
                    .map(|row| closure(rows, &truths, row, *quantifier, *keys, *depth))
                    .collect()
            }
        }
    }
}

/// The documented walk, level by level: the row itself at depth 0, then every
/// row whose key equals a pointer reached at the previous depth. `truths` is
/// the target's truth for each row.
fn closure(
    rows: &[Node],
    truths: &[Option<bool>],
    row: usize,
    quantifier: ReadPredicateQuantifier,
    keys: Keys,
    max_depth: u32,
) -> Option<bool> {
    use std::collections::{BTreeSet, HashMap};
    let complete = |pointer: &[Option<i64>]| pointer.iter().all(Option::is_some);
    // Rows by key; a key with a NULL column is never equal to a pointer.
    let mut named = HashMap::<Vec<Option<i64>>, Vec<usize>>::new();
    for (index, candidate) in rows.iter().enumerate() {
        named.entry(keys.key(candidate)).or_default().push(index);
    }
    let names = |pointer: &[Option<i64>]| {
        if complete(pointer) {
            named.get(pointer).cloned().unwrap_or_default()
        } else {
            Vec::new()
        }
    };
    // (pointer, truth) per depth, deduplicated as the CTE's UNION does.
    let mut levels = vec![BTreeSet::from([(keys.pointer(&rows[row]), truths[row])])];
    for _ in 1..=max_depth {
        let next = levels
            .last()
            .unwrap()
            .iter()
            .flat_map(|(pointer, _)| names(pointer))
            .map(|reached| (keys.pointer(&rows[reached]), truths[reached]))
            .collect::<BTreeSet<_>>();
        levels.push(next);
    }
    let below_bound = levels[..max_depth as usize]
        .iter()
        .flatten()
        .map(|(pointer, _)| pointer.clone())
        .collect::<BTreeSet<_>>();
    let incomplete = levels.iter().enumerate().any(|(depth, level)| {
        level.iter().any(|(pointer, _)| {
            let ambiguous = !complete(pointer) && pointer.iter().any(Option::is_some);
            let unreachable = complete(pointer) && names(pointer).is_empty();
            let cut =
                complete(pointer) && depth == max_depth as usize && !below_bound.contains(pointer);
            ambiguous || unreachable || cut
        })
    });
    let reached = levels
        .iter()
        .flatten()
        .map(|(_, truth)| *truth)
        .collect::<BTreeSet<_>>();
    match quantifier {
        ReadPredicateQuantifier::Any if reached.contains(&Some(true)) => Some(true),
        ReadPredicateQuantifier::All if reached.contains(&Some(false)) => Some(false),
        _ if incomplete || reached.contains(&None) => None,
        ReadPredicateQuantifier::Any => Some(false),
        ReadPredicateQuantifier::All => Some(true),
    }
}

/// A small deterministic generator (64-bit LCG), so every backend gets the
/// same rows.
struct Generator(u64);
impl Generator {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % bound
    }
}

/// 60 random rows, a 15-row chain (61 is its root) and a six-cycle (80-85).
fn rows() -> Vec<Node> {
    let mut random = Generator(779);
    let mut rows = Vec::new();
    let node = |id, parent_id, score, key: (i64, i64), pointer: (Option<i64>, Option<i64>)| Node {
        id,
        parent_id,
        score,
        key_a: Some(key.0),
        key_b: Some(key.1),
        ptr_a: pointer.0,
        ptr_b: pointer.1,
        name: (id % 3 != 0).then(|| if id % 2 == 0 { "abc" } else { "ABC" }.to_owned()),
        label: (id % 5 != 0).then(|| "abc ".to_owned()),
        parents: Vec::new(),
    };
    for id in 1..=85_i64 {
        let parent = match id {
            61 => None,
            62..=75 => Some(id - 1),
            76..=79 => Some(id - 15),
            80 => Some(85),
            81..=85 => Some(id - 1),
            _ => match random.below(100) {
                0..=11 => None,
                12..=17 => Some(id),
                18..=23 => Some(1000 + id),
                _ => Some(1 + random.below(60) as i64),
            },
        };
        let score = match random.below(10) {
            0 | 1 => None,
            2 | 3 => Some(1),
            _ => Some(5),
        };
        let key = (1 + random.below(5) as i64, 1 + random.below(3) as i64);
        let component = |random: &mut Generator| Some(1 + random.below(5) as i64);
        let pointer = match random.below(100) {
            0..=11 => (None, None),
            12..=15 => (component(&mut random), None),
            16..=19 => (None, component(&mut random)),
            20..=25 => (Some(99), Some(99)),
            _ => (component(&mut random), Some(1 + random.below(3) as i64)),
        };
        rows.push(node(id, parent, score, key, pointer));
    }
    rows
}

fn cases() -> Vec<(String, Target)> {
    use ReadPredicateQuantifier::{All, Any};
    let targets = [
        ("p", AtLeast(5)),
        ("fails", Below(5)),
        ("not(p)", Not(Box::new(AtLeast(5)))),
        ("p or null", Or(Box::new(AtLeast(5)), Box::new(ScoreIsNull))),
    ];
    let mut cases = Vec::new();
    for keys in [Keys::Parent, Keys::Composite, Keys::FanOut] {
        for quantifier in [Any, All] {
            // The default bound on the unique chain; shorter bounds, which
            // the fan-out keys reach in full, elsewhere.
            let depths = match keys {
                Keys::Parent => [1, 2, 3, 6, 64],
                Keys::Composite | Keys::FanOut => [1, 2, 3, 6, 12],
            };
            for (name, target) in &targets {
                for depth in depths {
                    let closure = Closure(quantifier, keys, Box::new(target.clone()), depth);
                    let label = format!("{keys:?} {quantifier:?}({name}) depth {depth}");
                    cases.push((format!("not {label}"), Not(Box::new(closure.clone()))));
                    cases.push((label, closure));
                }
            }
        }
    }
    let nested = [
        Closure(
            Any,
            Keys::Parent,
            Box::new(Closure(All, Keys::Parent, Box::new(AtLeast(5)), 3)),
            3,
        ),
        Closure(
            All,
            Keys::Composite,
            Box::new(Closure(Any, Keys::Parent, Box::new(Below(5)), 2)),
            2,
        ),
        Closure(
            All,
            Keys::FanOut,
            Box::new(Not(Box::new(Closure(
                Any,
                Keys::Composite,
                Box::new(ScoreIsNull),
                4,
            )))),
            6,
        ),
        Closure(
            Any,
            Keys::Parent,
            Box::new(Or(
                Box::new(Below(5)),
                Box::new(Closure(All, Keys::FanOut, Box::new(AtLeast(5)), 3)),
            )),
            64,
        ),
    ];
    for (index, closure) in nested.into_iter().enumerate() {
        cases.push((format!("nested {index}"), closure.clone()));
        cases.push((format!("not nested {index}"), Not(Box::new(closure))));
    }
    cases
}

fn composed_cases() -> Vec<(String, Target)> {
    use ReadPredicateQuantifier::{All, Any};
    let mut cases = Vec::new();
    for outer in [Any, All] {
        for inner in [Any, All] {
            for (keys, depth) in [(Keys::Parent, 1), (Keys::Composite, 3)] {
                // Shallow walks expose the depth cut, and composite keys
                // also expose partially NULL and dangling pointers.
                let walk = || Box::new(Closure(inner, keys, Box::new(AtLeast(5)), depth));
                let column = || Box::new(Below(5));
                let sibling = Box::new(Closure(
                    if inner == Any { All } else { Any },
                    Keys::FanOut,
                    Box::new(Below(5)),
                    2,
                ));
                for (name, target) in [
                    ("and", And(walk(), column())),
                    ("sibling or", Or(walk(), sibling)),
                    ("not or", Not(Box::new(Or(walk(), column())))),
                    ("and not", And(Box::new(Not(walk())), column())),
                ] {
                    let label =
                        format!("nested {outer:?}({name}) {inner:?} {keys:?} depth {depth}");
                    let closure = Closure(outer, Keys::Parent, Box::new(target), depth);
                    cases.push((format!("not {label}"), Not(Box::new(closure.clone()))));
                    cases.push((label, closure));
                }
            }
        }
    }
    cases
}

/// Closures whose target holds a closure together with a hand-written
/// fragment, a relation or a generated filter with a relation predicate.
/// Each is two closures deep, and each also runs negated.
fn target_shape_cases() -> Vec<(String, Target)> {
    use ReadPredicateQuantifier::{All, Any};
    let mut cases = Vec::new();
    for outer in [Any, All] {
        for inner in [Any, All] {
            let walk =
                |keys, target, depth| Box::new(Closure(inner, keys, Box::new(target), depth));
            let written = |target| Written(Box::new(target));
            let related = |keys, target| Box::new(Related(keys, target));
            let shapes = [
                // A hand-written fragment as the inner closure's target,
                // beside the inner closure, and under negations.
                (
                    "written",
                    Keys::Parent,
                    *walk(Keys::Composite, written(AtLeast(5)), 3),
                ),
                (
                    "written tree and walk",
                    Keys::FanOut,
                    And(
                        Box::new(written(Or(Box::new(Below(5)), Box::new(ScoreIsNull)))),
                        walk(Keys::Parent, AtLeast(5), 2),
                    ),
                ),
                (
                    "not walk over not written",
                    Keys::Parent,
                    Not(walk(Keys::Parent, Not(Box::new(written(Below(5)))), 2)),
                ),
                // A relation around the inner closure: its truth is
                // aggregated over the related rows.
                (
                    "related",
                    Keys::Parent,
                    *related(Keys::Parent, walk(Keys::FanOut, AtLeast(5), 2)),
                ),
                (
                    "not related",
                    Keys::Composite,
                    Not(related(Keys::Composite, walk(Keys::Parent, Below(5), 1))),
                ),
                (
                    "related or column",
                    Keys::Parent,
                    Or(
                        related(Keys::FanOut, walk(Keys::Parent, AtLeast(5), 2)),
                        Box::new(Below(5)),
                    ),
                ),
                (
                    "related and not related written",
                    Keys::Parent,
                    And(
                        related(Keys::Parent, walk(Keys::Parent, AtLeast(5), 1)),
                        Box::new(Not(related(
                            Keys::Composite,
                            Box::new(written(ScoreIsNull)),
                        ))),
                    ),
                ),
                (
                    "related twice",
                    Keys::FanOut,
                    *related(
                        Keys::Parent,
                        related(Keys::Composite, walk(Keys::Parent, AtLeast(5), 1)),
                    ),
                ),
                // The inner closure's own target is a relation.
                (
                    "walk over related",
                    Keys::Parent,
                    *walk(
                        Keys::Parent,
                        Related(Keys::Composite, Box::new(Below(5))),
                        2,
                    ),
                ),
                // A generated filter with a relation predicate.
                (
                    "filter",
                    Keys::Parent,
                    *walk(Keys::Parent, ParentFilter(5, None), 2),
                ),
                (
                    "filter and walk",
                    Keys::Composite,
                    And(
                        Box::new(ParentFilter(5, Some(5))),
                        walk(Keys::Parent, AtLeast(5), 1),
                    ),
                ),
                (
                    "not filter or walk",
                    Keys::Parent,
                    Or(
                        Box::new(Not(Box::new(ParentFilter(1, None)))),
                        walk(Keys::FanOut, Below(5), 2),
                    ),
                ),
                (
                    "related filter and walk",
                    Keys::Parent,
                    *related(
                        Keys::Parent,
                        Box::new(And(
                            Box::new(ParentFilter(5, None)),
                            walk(Keys::Parent, ScoreIsNull, 1),
                        )),
                    ),
                ),
            ];
            for (name, keys, target) in shapes {
                let label = format!("shape {outer:?}({name}) {inner:?} {keys:?}");
                let closure = Closure(outer, keys, Box::new(target), 2);
                cases.push((format!("not {label}"), Not(Box::new(closure.clone()))));
                cases.push((label, closure));
            }
        }
    }
    cases
}

#[cfg(feature = "sqlite")]
struct FixtureOwner;
#[cfg(feature = "sqlite")]
impl FixtureOwner {
    fn cleanup(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        Ok(())
    }
}
#[cfg(feature = "postgres")]
type FixtureOwner = owned_postgres::OwnedPostgres;
#[cfg(feature = "_mssql")]
type FixtureOwner = owned_mssql::OwnedSqlServer;

async fn fixture() -> (Database, FixtureOwner) {
    #[cfg(feature = "sqlite")]
    let (db, owner) = (
        Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
            .await
            .unwrap(),
        FixtureOwner,
    );
    #[cfg(feature = "postgres")]
    let (db, owner) = {
        let owner = FixtureOwner::start("read-predicate-closure-parity").unwrap();
        let pool = graphql_orm::sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .after_connect(|conn, _| {
                Box::pin(async move {
                    graphql_orm::sqlx::query("SET statement_timeout = '60s'")
                        .execute(conn)
                        .await?;
                    Ok(())
                })
            })
            .connect(&owner.url)
            .await
            .unwrap();
        (Database::new(pool), owner)
    };
    #[cfg(feature = "_mssql")]
    let (db, owner) = {
        let owner = FixtureOwner::start().await.unwrap();
        let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable_with(
            &owner.connection_string,
            graphql_orm::db::mssql::MssqlPoolOptions::default()
                .query_timeout(Some(std::time::Duration::from_secs(60))),
        )
        .await
        .unwrap();
        let db = Database::builder(pool)
            .schema_policy(SchemaPolicy::ExternalWritable)
            .build();
        (db, owner)
    };
    let execute = |sql: String| {
        let db = db.clone();
        async move {
            <B as WriteBackend>::execute_with_binds(db.pool(), &sql, &[])
                .await
                .unwrap();
        }
    };
    #[cfg(feature = "sqlite")]
    let text_columns = "name TEXT COLLATE NOCASE NULL, label TEXT COLLATE RTRIM NULL";
    #[cfg(feature = "postgres")]
    let text_columns = r#"name TEXT COLLATE "C" NULL, label TEXT COLLATE "POSIX" NULL"#;
    #[cfg(feature = "_mssql")]
    let text_columns = "name NVARCHAR(16) COLLATE Latin1_General_100_CI_AS NULL, \
                        label NVARCHAR(16) COLLATE Latin1_General_100_CS_AS NULL";
    execute(format!(
        "CREATE TABLE closure_parity_nodes (id BIGINT PRIMARY KEY, parent_id BIGINT NULL, \
         score BIGINT NULL, key_a BIGINT NULL, key_b BIGINT NULL, ptr_a BIGINT NULL, \
         ptr_b BIGINT NULL, {text_columns})"
    ))
    .await;
    let literal = |value: Option<i64>| value.map_or("NULL".to_owned(), |value| value.to_string());
    // The generated fixture strings contain only ASCII letters and spaces.
    let text_literal =
        |value: Option<&str>| value.map_or_else(|| "NULL".to_owned(), |value| format!("'{value}'"));
    let values = rows()
        .iter()
        .map(|row| {
            format!(
                "({}, {}, {}, {}, {}, {}, {}, {}, {})",
                row.id,
                literal(row.parent_id),
                literal(row.score),
                literal(row.key_a),
                literal(row.key_b),
                literal(row.ptr_a),
                literal(row.ptr_b),
                text_literal(row.name.as_deref()),
                text_literal(row.label.as_deref()),
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    execute(format!(
        "INSERT INTO closure_parity_nodes (id, parent_id, score, key_a, key_b, ptr_a, ptr_b, name, label) VALUES {values}"
    ))
    .await;
    let prepare = async_graphql::Schema::build(
        PrepareFilters,
        async_graphql::EmptyMutation,
        async_graphql::EmptySubscription,
    )
    .data(db.clone())
    .data(AuthSubject::builder("reader").build())
    .finish()
    .execute("{ prepare }")
    .await;
    assert!(prepare.errors.is_empty(), "{:?}", prepare.errors);
    (db, owner)
}

#[tokio::test]
#[cfg_attr(
    any(feature = "postgres", feature = "_mssql"),
    ignore = "owned database lane"
)]
async fn every_backend_admits_the_reference_sets() {
    let (db, mut owner) = fixture().await;
    let text = SqlText::default();
    let db = db.with_read_query_observer(text.clone());
    let rows = rows();
    let mut mismatches = Vec::new();
    let mut fingerprint = 0xcbf2_9ce4_8422_2325_u64;
    let mut cases = cases();
    let first_composed_case = cases.len();
    cases.extend(composed_cases());
    let first_shape_case = cases.len();
    cases.extend(target_shape_cases());
    let mut refused_originals = Vec::new();
    for (index, (name, target)) in cases.iter().enumerate() {
        let expected = rows
            .iter()
            .zip(target.truths(&rows))
            .filter(|(_, truth)| *truth == Some(true))
            .map(|(row, _)| row.id)
            .collect::<Vec<_>>();
        let mut admitted = EntityQuery::<Node>::new()
            .with_read_visibility(&ReadVisibility::Complete(target.predicate(false)))
            .unwrap()
            .fetch_all(&db)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"))
            .iter()
            .map(|row| row.id)
            .collect::<Vec<_>>();
        if index >= first_composed_case {
            // Check the executed SQL so parity also proves the shared path ran.
            let sql = text.0.lock().unwrap();
            assert!(sql.contains("AS __gom_closure_2_i"), "{name}: {sql}");
            if B::DIALECT == DatabaseBackend::Mssql {
                assert!(
                    index >= first_shape_case || sql.contains("(__gom_truth) FROM (VALUES "),
                    "{name}: {sql}"
                );
            }
        }
        admitted.sort();
        for id in admitted.iter().chain([&-1]) {
            fingerprint = (fingerprint ^ *id as u64).wrapping_mul(0x0100_0000_01b3);
        }
        if admitted != expected {
            mismatches.push(format!(
                "{name}: admitted {admitted:?}, expected {expected:?}"
            ));
        }

        if index >= first_shape_case {
            let candidate_sql = text.0.lock().unwrap().clone();
            // A relation directly in the outer target is aggregated.
            let Closure(_, _, outer_target, _) = (match target {
                Not(closure) => closure.as_ref(),
                closure => closure,
            }) else {
                unreachable!("every shape is a closure")
            };
            let holds_relation = |target: &Target| match target {
                Related(..) => true,
                Not(inner) => matches!(**inner, Related(..)),
                And(left, right) | Or(left, right) => {
                    matches!(**left, Related(..)) || matches!(**right, Related(..))
                }
                _ => false,
            };
            assert_eq!(
                candidate_sql.contains("(SELECT MAX(__gom_visibility_"),
                holds_relation(outer_target),
                "{name}: {candidate_sql}"
            );
            // The original rendering admits the same rows from more SQL,
            // where it fits the composition budgets at all.
            let Ok(original) = target.build(true) else {
                refused_originals.push(name.as_str());
                continue;
            };
            let mut original = EntityQuery::<Node>::new()
                .with_read_visibility(&ReadVisibility::Complete(original))
                .unwrap()
                .fetch_all(&db)
                .await
                .unwrap_or_else(|error| panic!("original {name}: {error}"))
                .iter()
                .map(|row| row.id)
                .collect::<Vec<_>>();
            original.sort();
            assert_eq!(admitted, original, "{name}");
            let original_sql = text.0.lock().unwrap();
            assert!(!original_sql.contains("AS __gom_closure_2_i"), "{name}");
            assert_nested_rendering(name, &original_sql, &candidate_sql);
        }
    }
    eprintln!(
        "closure parity on {:?}: {} cases, fingerprint {fingerprint:016x}",
        B::DIALECT,
        cases.len()
    );
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    // SQL Server allows nine relations in one predicate. The original
    // rendering writes a relation around a closure eight times, so some
    // shapes build only with the shared rendering there.
    eprintln!(
        "original rendering refused for {} shape cases: {refused_originals:?}",
        refused_originals.len()
    );
    assert_eq!(
        refused_originals.len(),
        if B::DIALECT == DatabaseBackend::Mssql {
            40
        } else {
            0
        },
        "{refused_originals:?}"
    );
    // The cases are not vacuous: they admit and refuse rows in both forms.
    let admits = |target: &Target| target.truths(&rows).contains(&Some(true));
    for group in [&cases[..first_shape_case], &cases[first_shape_case..]] {
        assert!(group.iter().filter(|(_, target)| admits(target)).count() > group.len() / 2);
    }
    owner.cleanup().unwrap();
}

/// SQLite accepts any value as a condition. A hand-written `score & 4` is 4
/// for score 5: TRUE, though not the number 1. The shared rendering turns a
/// target's truth into a number once per row, and must read that fragment as
/// the original rendering's `CASE WHEN` does.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_fragments_that_are_true_without_being_one_keep_their_truth() {
    use ReadPredicateQuantifier::{All, Any};
    let (db, _) = fixture().await;
    let text = SqlText::default();
    let db = db.with_read_query_observer(text.clone());
    let rows = rows();
    let bit = || Box::new(Target::ScoreBit);
    let mut decisive = 0;
    for outer in [Any, All] {
        let walk = || Box::new(Closure(All, Keys::Parent, Box::new(AtLeast(1)), 2));
        for target in [
            // The fragment alone under a relation, beside a closure.
            Or(
                Box::new(Related(Keys::Parent, bit())),
                Box::new(Not(walk())),
            ),
            // The fragment as a leaf beside a relation that holds a closure.
            And(bit(), Box::new(Related(Keys::Parent, walk()))),
            And(
                Box::new(Not(bit())),
                Box::new(Not(Box::new(Related(Keys::FanOut, walk())))),
            ),
        ] {
            for case in [
                Closure(outer, Keys::Parent, Box::new(target.clone()), 3),
                Not(Box::new(Closure(outer, Keys::Parent, Box::new(target), 3))),
            ] {
                let expected = rows
                    .iter()
                    .zip(case.truths(&rows))
                    .filter(|(_, truth)| *truth == Some(true))
                    .map(|(row, _)| row.id)
                    .collect::<Vec<_>>();
                for legacy in [false, true] {
                    let mut admitted = EntityQuery::<Node>::new()
                        .with_read_visibility(&ReadVisibility::Complete(case.predicate(legacy)))
                        .unwrap()
                        .fetch_all(&db)
                        .await
                        .unwrap()
                        .iter()
                        .map(|row| row.id)
                        .collect::<Vec<_>>();
                    admitted.sort();
                    assert_eq!(admitted, expected, "{case:?}, original {legacy}");
                    assert_eq!(
                        text.0.lock().unwrap().contains("AS __gom_closure_2_i"),
                        !legacy,
                        "{case:?}"
                    );
                }
                decisive += usize::from(!expected.is_empty() && expected.len() < rows.len());
            }
        }
    }
    // Most cases admit some rows and refuse others.
    assert!(decisive >= 8, "{decisive}");
}

fn fragment_predicate(expression: FilterExpression, stable: bool) -> ReadPredicate {
    ReadPredicate::from_filter::<B, _>(&Fragment(expression, stable)).unwrap()
}

fn parent_closure(quantifier: ReadPredicateQuantifier, target: ReadPredicate) -> ReadPredicate {
    ReadPredicate::related_closure_within::<B, Node>(quantifier, Keys::Parent.columns(), target, 2)
        .unwrap()
}

fn closure_sql(predicate: ReadPredicate) -> String {
    EntityQuery::<Node>::new()
        .with_read_visibility(&ReadVisibility::Complete(predicate))
        .unwrap()
        .build_delete_sql()
        .0
}

#[cfg(feature = "postgres")]
fn alternating_postgres_target() -> ReadPredicate {
    fragment_predicate(
        FilterExpression::trusted_fragment(
            "nextval('closure_truth_calls') % ? = ? AND __gom_self.id IS NOT NULL",
            vec![SqlValue::Int(2), SqlValue::Int(0)],
        ),
        false,
    )
}

#[cfg(feature = "postgres")]
#[test]
fn postgres_standalone_volatile_target_keeps_pre_pr_sql_sites() {
    use ReadPredicateQuantifier::Any;

    let inner = parent_closure(Any, alternating_postgres_target());
    let render = |predicate| {
        EntityQuery::<Node>::new()
            .with_read_visibility(&ReadVisibility::Complete(predicate))
            .unwrap()
            .try_build_delete_sql()
            .unwrap()
    };
    let (sql, binds) = render(inner.clone());
    // Before #785, PostgreSQL encoded the native Boolean verdict once in
    // the anchor and again in the recursive step, in that order.
    let target = "nextval('closure_truth_calls')";
    assert_eq!(sql.matches(target).count(), 2, "{sql}");
    assert_eq!(sql.matches("COALESCE(2 *").count(), 2, "{sql}");
    assert!(
        sql.contains(&format!(
            r#"{target} % $1 = $2 AND "closure_parity_nodes".id IS NOT NULL"#
        )) && sql.contains(&format!(
            "{target} % $3 = $4 AND __gom_closure_1_t.id IS NOT NULL"
        )),
        "{sql}"
    );
    let expected_binds = |sites| {
        [2, 0]
            .repeat(sites)
            .into_iter()
            .map(SqlValue::Int)
            .collect::<Vec<_>>()
    };
    assert_eq!(binds, expected_binds(2));

    // Composition still uses the inner closure's separate TRUE and FALSE
    // sites, with the inner binds replayed at each outer evaluation site.
    let (nested, binds) = render(parent_closure(Any, inner));
    assert_eq!(nested.matches(target).count(), 16, "{nested}");
    assert!(!nested.contains("COALESCE(2 *"), "{nested}");
    assert_eq!(binds, expected_binds(16));
}

#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "owned database lane"]
async fn postgres_standalone_volatile_target_evaluates_once_per_walk_row() {
    use ReadPredicateQuantifier::Any;
    let (db, mut owner) = fixture().await;
    for sql in [
        "CREATE SEQUENCE closure_truth_calls",
        "INSERT INTO closure_parity_nodes (id, parent_id) VALUES (1001, 1002), (1002, NULL)",
    ] {
        graphql_orm::sqlx::query(sql)
            .execute(db.pool())
            .await
            .unwrap();
    }

    // The anchor's FALSE is followed by a TRUE at its parent. Evaluating
    // NOT(target) again for the FALSE anchor consumes that parent's TRUE.
    let admitted = EntityQuery::<Node>::new()
        .where_clause("id = ?", SqlValue::Int(1001))
        .with_read_visibility(&ReadVisibility::Complete(parent_closure(
            Any,
            alternating_postgres_target(),
        )))
        .unwrap()
        .fetch_all(&db)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.id)
        .collect::<Vec<_>>();
    let calls: i64 = graphql_orm::sqlx::query_scalar("SELECT last_value FROM closure_truth_calls")
        .fetch_one(db.pool())
        .await
        .unwrap();
    owner.cleanup().unwrap();
    assert_eq!((admitted, calls), (vec![1001], 2));
}

#[test]
fn handwritten_volatile_fragments_keep_original_sites() {
    use ReadPredicateQuantifier::{All, Any};

    let condition = match B::DIALECT {
        DatabaseBackend::Postgres => "random() > 0.5",
        DatabaseBackend::Mssql => "CHECKSUM(NEWID()) > 0",
        _ => "random() > 0",
    };
    let fragment = || {
        fragment_predicate(
            FilterExpression::And(vec![FilterExpression::trusted_fragment(condition, vec![])]),
            false,
        )
    };
    let inner = || parent_closure(All, Target::AtLeast(5).predicate(false));

    // The volatile fragment may be inside the inner walk or behind a
    // relation next to it. Both still use the legacy TRUE and FALSE sites.
    for target in [
        parent_closure(
            All,
            fragment().and(Target::AtLeast(5).predicate(false)).unwrap(),
        ),
        inner()
            .or(
                ReadPredicate::related::<B, Node, Node>(Keys::Parent.columns(), fragment())
                    .unwrap(),
            )
            .unwrap(),
    ] {
        let expected = closure_sql(
            parent_closure(Any, target.clone().__gom_original_closure_rendering())
                .not()
                .unwrap(),
        );
        let actual = closure_sql(parent_closure(Any, target).not().unwrap());
        assert!(
            actual == expected,
            "volatile target changed its evaluation sites"
        );
        assert!(actual.matches(condition).count() >= 4);
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn prepared_relation_filter_keeps_its_handwritten_policy_sites() {
    struct VolatilePolicy;

    impl RowPolicy for VolatilePolicy {
        fn read_visibility<'a>(
            &'a self,
            _: Option<&'a async_graphql::Context<'_>>,
            _: &'a Database,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessSurface,
        ) -> futures::future::BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
            Box::pin(async {
                Ok(ReadVisibility::Complete(fragment_predicate(
                    FilterExpression::trusted_fragment("random() > 0", vec![]),
                    false,
                )))
            })
        }

        fn can_read_row<'a>(
            &'a self,
            _: Option<&'a async_graphql::Context<'_>>,
            _: &'a Database,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessSurface,
            _: &'a (dyn std::any::Any + Send + Sync),
        ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
            unreachable!("preparation uses complete SQL visibility")
        }

        fn can_write_row<'a>(
            &'a self,
            _: Option<&'a async_graphql::Context<'_>>,
            _: &'a Database,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessSurface,
            _: &'a (dyn std::any::Any + Send + Sync),
        ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
            unreachable!("preparation does not write")
        }
    }

    struct Prepare;
    #[async_graphql::Object]
    impl Prepare {
        async fn check(&self, ctx: &async_graphql::Context<'_>) -> async_graphql::Result<bool> {
            use ReadPredicateQuantifier::{All, Any};

            let mut filter = ClosureParityNodeWhereInput {
                and: Some(vec![ClosureParityNodeWhereInput {
                    parents: Some(vec![ClosureParityNodeWhereInput::default()]),
                    ..Default::default()
                }]),
                ..Default::default()
            };
            filter
                .__gom_prepare_read(ctx, 0, &mut RelationFilterBudget::new())
                .await?;
            let filter = ReadPredicate::from_filter::<B, _>(&filter)?;
            let inner = parent_closure(Any, AtLeast(5).predicate(false));
            let target = inner.or(filter)?;
            let legacy = parent_closure(All, target.clone().__gom_original_closure_rendering());
            let candidate = parent_closure(All, target);
            let sql = closure_sql(candidate);
            Ok(sql.contains("random() > 0") && sql == closure_sql(legacy))
        }
    }

    let (mut db, _) = fixture().await;
    db.set_row_policy(VolatilePolicy);
    let response = async_graphql::Schema::build(
        Prepare,
        async_graphql::EmptyMutation,
        async_graphql::EmptySubscription,
    )
    .data(db)
    .data(AuthSubject::builder("reader").build())
    .finish()
    .execute("{ check }")
    .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(response.data, async_graphql::value!({ "check": true }));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_singleton_fragment_compositions_keep_numeric_truth() {
    use ReadPredicateQuantifier::Any;
    let (db, _) = fixture().await;
    let leaf = || Target::ScoreBit.fragment();
    let rows = rows();
    let expected = rows
        .iter()
        .zip(
            Closure(
                Any,
                Keys::Parent,
                Box::new(Or(
                    Box::new(Target::ScoreBit),
                    Box::new(Closure(Any, Keys::Parent, Box::new(AtLeast(100)), 2)),
                )),
                2,
            )
            .truths(&rows),
        )
        .filter(|(_, truth)| *truth == Some(true))
        .map(|(row, _)| row.id)
        .collect::<Vec<_>>();
    assert!(!expected.is_empty() && expected.len() < rows.len());
    for expression in [
        FilterExpression::And(vec![leaf()]),
        FilterExpression::Or(vec![leaf()]),
    ] {
        let target = ReadPredicate::related::<B, Node, Node>(
            &[("id", "id")],
            fragment_predicate(expression, true),
        )
        .unwrap()
        .or(parent_closure(Any, AtLeast(100).predicate(false)))
        .unwrap();
        let candidate = parent_closure(Any, target);
        assert!(closure_sql(candidate.clone()).contains("AS __gom_closure_2_i"));
        assert_eq!(admitted_ids(&db, candidate).await, expected);
    }
}

#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "owned database lane"]
async fn postgres_untyped_truth_literal_uses_boolean_context() {
    use ReadPredicateQuantifier::{All, Any};
    let (db, mut owner) = fixture().await;
    let leaf = || fragment_predicate(FilterExpression::trusted_fragment("'t'", vec![]), true);
    let standalone = parent_closure(Any, leaf());
    let relation = ReadPredicate::related::<B, Node, Node>(&[("id", "id")], leaf()).unwrap();
    let target = relation
        .and(parent_closure(Any, AtLeast(5).predicate(false)))
        .unwrap();
    let candidate = parent_closure(All, target.clone());
    let original = parent_closure(All, target.__gom_original_closure_rendering());
    assert!(closure_sql(candidate.clone()).contains("AS __gom_closure_2_i"));
    assert_eq!(admitted_ids(&db, standalone).await.len(), rows().len());
    let expected = admitted_ids(&db, original).await;
    assert!(!expected.is_empty() && expected.len() < rows().len());
    assert_eq!(admitted_ids(&db, candidate).await, expected);
    owner.cleanup().unwrap();
}

#[cfg(feature = "_mssql")]
#[tokio::test]
#[ignore = "owned database lane"]
async fn mssql_empty_disjunction_beside_closure_keeps_deny_and_refuses_negation() {
    use ReadPredicateQuantifier::{All, Any};
    let (db, mut owner) = fixture().await;
    let deny = fragment_predicate(FilterExpression::Or(vec![]), true);
    let inner = parent_closure(Any, AtLeast(5).predicate(false));
    let denied = parent_closure(All, inner.clone().and(deny.clone()).unwrap());
    let either = parent_closure(Any, inner.clone().or(deny).unwrap());
    for candidate in [&denied, &either] {
        assert!(!closure_sql(candidate.clone()).contains("FROM (VALUES )"));
        assert!(candidate.clone().not().is_err());
    }
    assert!(admitted_ids(&db, denied).await.is_empty());
    let expected = admitted_ids(&db, parent_closure(Any, inner)).await;
    assert!(!expected.is_empty() && expected.len() < rows().len());
    assert_eq!(admitted_ids(&db, either).await, expected);
    owner.cleanup().unwrap();
}

async fn admitted_ids(db: &Database, predicate: ReadPredicate) -> Vec<i64> {
    let mut ids = EntityQuery::<Node>::new()
        .with_read_visibility(&ReadVisibility::Complete(predicate))
        .unwrap()
        .fetch_all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.id)
        .collect::<Vec<_>>();
    ids.sort_unstable();
    ids
}

fn assert_nested_rendering(name: &str, original: &str, candidate: &str) {
    assert!(
        candidate.len() + 64 < original.len(),
        "{name}: {} bytes, original {} bytes",
        candidate.len(),
        original.len(),
    );
}

/// The last read statement.
#[derive(Clone, Default)]
struct SqlText(std::sync::Arc<std::sync::Mutex<String>>);
impl graphql_orm::graphql::orm::ReadQueryObserver for SqlText {
    fn on_read(&self, sql: &str, _: usize) {
        *self.0.lock().unwrap() = sql.to_owned();
    }
}

#[tokio::test]
#[cfg_attr(
    any(feature = "postgres", feature = "_mssql"),
    ignore = "owned database lane"
)]
async fn directly_nested_closures_agree_with_original_sql() {
    use ReadPredicateQuantifier::{All, Any};
    use std::time::Instant;

    let (db, mut owner) = fixture().await;
    let text = SqlText::default();
    let db = db.with_read_query_observer(text.clone());
    let query = |policy| {
        EntityQuery::<Node>::new()
            .with_read_visibility(&ReadVisibility::Complete(policy))
            .unwrap()
    };
    let read = |query: EntityQuery<Node>| {
        let db = &db;
        let text = &text;
        async move {
            let start = Instant::now();
            let rows = query.fetch_all(db).await.unwrap();
            let elapsed = start.elapsed();
            let sql = text.0.lock().unwrap().clone();
            let mut ids = rows.into_iter().map(|row| row.id).collect::<Vec<_>>();
            ids.sort_unstable();
            (ids, sql, elapsed)
        }
    };

    let nested = |outer, inner, target, outer_depth, inner_depth| {
        let closure = |quantifier, target, depth| {
            ReadPredicate::related_closure_within::<B, Node>(
                quantifier,
                Keys::Parent.columns(),
                target,
                depth,
            )
            .unwrap()
        };
        closure(outer, closure(inner, target, inner_depth), outer_depth)
    };
    let [candidates, originals] = [false, true].map(|legacy| {
        let column = |column, op, comparison, value| {
            if legacy {
                closure_legacy::predicate::<B, Node>(column, comparison, value)
            } else {
                ReadPredicate::column::<B, Node>(column, op, value).unwrap()
            }
        };
        let null_test = |column, is_null| {
            if legacy {
                closure_legacy::null_test::<B, Node>(column, is_null)
            } else if is_null {
                ReadPredicate::is_null::<B, Node>(column).unwrap()
            } else {
                ReadPredicate::is_not_null::<B, Node>(column).unwrap()
            }
        };
        let text_eq = |name, value: &str| {
            column(
                name,
                ReadPredicateOp::Eq,
                "=",
                SqlValue::String(value.to_owned()),
            )
        };
        let score = column("score", ReadPredicateOp::Eq, "=", SqlValue::Float(5.0));
        let null = null_test("name", true);
        let score_is =
            |op, comparison, value| column("score", op, comparison, SqlValue::Int(value));
        [
            (
                "case folding",
                nested(All, All, text_eq("name", "abc"), 1, 1),
            ),
            (
                "trailing space",
                nested(All, All, text_eq("label", "abc"), 1, 1),
            ),
            (
                "case-sensitive label",
                nested(All, All, text_eq("label", "ABC "), 1, 1),
            ),
            (
                "float bind for integer column",
                nested(Any, Any, score.clone(), 1, 3),
            ),
            (
                "scalar negation",
                nested(All, Any, text_eq("name", "abc").not().unwrap(), 6, 1),
            ),
            ("null test", nested(Any, All, null.clone(), 1, 6)),
            (
                "disjunction",
                nested(
                    Any,
                    Any,
                    text_eq("name", "abc").or(null.clone()).unwrap(),
                    6,
                    1,
                ),
            ),
            (
                "conjunction",
                nested(All, All, score.and(null_test("name", false)).unwrap(), 6, 6),
            ),
            // Two distinct binds in the nested leaf. Exchanging them would
            // admit the score-5 rows instead of the score-1 rows.
            (
                "two bound values",
                nested(
                    Any,
                    All,
                    score_is(ReadPredicateOp::Gte, ">=", 1)
                        .and(score_is(ReadPredicateOp::Ne, "<>", 5))
                        .unwrap(),
                    3,
                    3,
                ),
            ),
            (
                "text and integer binds",
                nested(
                    All,
                    Any,
                    text_eq("name", "abc")
                        .and(score_is(ReadPredicateOp::Lt, "<", 5))
                        .unwrap(),
                    6,
                    3,
                ),
            ),
            (
                "complete cycle",
                nested(All, All, null_test("id", false), 6, 6),
            ),
        ]
    });
    for ((name, candidate), (_, original)) in candidates.into_iter().zip(originals) {
        let (before, before_sql, _) = read(query(original)).await;
        let (after, after_sql, _) = read(query(candidate.clone())).await;
        assert_nested_rendering(name, &before_sql, &after_sql);
        let (double_negated, _, _) = read(query(candidate.not().unwrap().not().unwrap())).await;
        assert_eq!(before, after, "{name}");
        assert_eq!(before, double_negated, "double negation of {name}");
        // Row 61 has no parent, name 'ABC', and label 'abc '. Check an
        // observable difference between the declared collations.
        match name {
            "case folding" | "trailing space" => {
                assert_eq!(after.contains(&61), !cfg!(feature = "postgres"), "{name}");
            }
            "case-sensitive label" => assert!(!after.contains(&61), "{name}"),
            "complete cycle" => assert!((80..=85).all(|id| after.contains(&id)), "{name}"),
            "two bound values" => {
                // Scores are NULL, 1 or 5, so the leaf is `score < 5` and the
                // exchanged binds would give `score >= 5`.
                let reference = |leaf: Target| {
                    let target = Closure(
                        Any,
                        Keys::Parent,
                        Box::new(Closure(All, Keys::Parent, Box::new(leaf), 3)),
                        3,
                    );
                    let rows = rows();
                    rows.iter()
                        .zip(target.truths(&rows))
                        .filter(|(_, truth)| *truth == Some(true))
                        .map(|(row, _)| row.id)
                        .collect::<Vec<_>>()
                };
                assert_eq!(after, reference(Below(5)), "{name}");
                assert_ne!(after, reference(AtLeast(5)), "{name}");
            }
            _ => {}
        }
    }
    if B::DIALECT == DatabaseBackend::Postgres {
        let primary_key_present = ReadPredicate::is_not_null::<B, Node>("id").unwrap();
        let primary_key_missing = ReadPredicate::is_null::<B, Node>("id").unwrap();
        // Each alternation adds one level while preserving the target's
        // truth. At this boundary the extra compact scalar parentheses
        // exceed the budget and the original renderer still fits.
        let deepen = |mut target: ReadPredicate, levels| {
            for step in 0..levels {
                target = if step % 2 == 0 {
                    target.and(primary_key_present.clone())
                } else {
                    target.or(primary_key_missing.clone())
                }
                .unwrap();
            }
            nested(All, All, target, 1, 1)
        };
        let initial =
            ReadPredicate::column::<B, Node>("id", ReadPredicateOp::Ne, SqlValue::Int(61)).unwrap();
        let legacy = closure_legacy::predicate::<B, Node>("id", "<>", SqlValue::Int(61));
        let below_limit = query(deepen(initial.clone(), 248));
        let fallback = query(deepen(initial, 249));
        let original = query(deepen(legacy, 249));
        let (_, below_binds) = below_limit.build_delete_sql();
        let (_, fallback_binds) = fallback.build_delete_sql();
        let (_, original_binds) = original.build_delete_sql();
        assert_eq!(fallback_binds, vec![SqlValue::Int(61); 16]);
        assert_eq!(fallback_binds, original_binds);
        assert!(below_binds.len() < fallback_binds.len(), "{below_binds:?}");
        let (before, _, _) = read(original).await;
        let (after, _, _) = read(fallback).await;
        let (below, _, _) = read(below_limit).await;
        assert_eq!(after, before, "compact cost fallback");
        assert_eq!(after, below, "at the compact cost boundary");
        assert!(!after.is_empty() && !after.contains(&61));
    }

    for outer_keys in [Keys::Parent, Keys::Composite, Keys::FanOut] {
        for inner_keys in [Keys::Parent, Keys::Composite, Keys::FanOut] {
            for outer in [Any, All] {
                for inner in [Any, All] {
                    // Model three principals with different score thresholds.
                    for minimum in [1, 5, 6] {
                        let target = Closure(
                            outer,
                            outer_keys,
                            Box::new(Closure(inner, inner_keys, Box::new(AtLeast(minimum)), 3)),
                            3,
                        );
                        let original = query(target.predicate(true));
                        let candidate = query(target.predicate(false));
                        let (before, before_sql, _) = read(original.clone()).await;
                        let (after, after_sql, _) = read(candidate.clone()).await;
                        assert_eq!(before, after, "{target:?}");
                        assert_nested_rendering(&format!("{target:?}"), &before_sql, &after_sql);
                        if matches!(
                            (outer_keys, inner_keys, outer, inner, minimum),
                            (Keys::Parent, Keys::Parent, Any, All, 5)
                        ) {
                            let mut before_times = Vec::new();
                            let mut after_times = Vec::new();
                            for _ in 0..3 {
                                before_times.push(read(original.clone()).await.2);
                                after_times.push(read(candidate.clone()).await.2);
                            }
                            before_times.sort_unstable();
                            after_times.sort_unstable();
                            eprintln!(
                                "{:?}: depth-3 any(all(score >= 5)), {} -> {} bytes, median {:?} -> {:?}",
                                B::DIALECT,
                                before_sql.len(),
                                after_sql.len(),
                                before_times[1],
                                after_times[1],
                            );
                        }
                    }
                }
            }
        }
    }

    owner.cleanup().unwrap();
}

/// Two rows reached at the same depth carry the pointers `'a'` and `'A'`
/// with different target truths. Under a case-insensitive pointer collation
/// they compare equal, so a walk that deduplicated them without their truth
/// could drop one before following it. `ptr`/`tag` pair a case-insensitive
/// pointer with a case-sensitive key, where each pointer names a different
/// row; `ptr_ci`/`tag_ci` are both case-insensitive, where each names both.
/// The original and candidate renderings must agree on every backend. The
/// SQL Server walk carries only pointers in both renderings, and PostgreSQL's
/// recursive tuple carries the truth in both.
#[tokio::test]
#[cfg_attr(
    any(feature = "postgres", feature = "_mssql"),
    ignore = "owned database lane"
)]
async fn collation_equal_text_pointers_agree_with_original_sql() {
    use ReadPredicateQuantifier::{All, Any};
    type Text = ClosureTextNode;

    let (db, mut owner) = fixture().await;
    let execute = |sql: &str| {
        let db = db.clone();
        let sql = sql.to_owned();
        async move {
            <B as WriteBackend>::execute_with_binds(db.pool(), &sql, &[])
                .await
                .unwrap();
        }
    };
    #[cfg(feature = "sqlite")]
    let columns = "ptr TEXT COLLATE NOCASE NULL, tag TEXT COLLATE BINARY NULL, \
                   ptr_ci TEXT COLLATE NOCASE NULL, tag_ci TEXT COLLATE NOCASE NULL";
    #[cfg(feature = "postgres")]
    let columns = {
        execute(
            "CREATE COLLATION closure_ci (provider = icu, \
             locale = 'und-u-ks-level2', deterministic = false)",
        )
        .await;
        r#"ptr VARCHAR(8) COLLATE closure_ci NULL, tag VARCHAR(8) COLLATE "C" NULL, ptr_ci VARCHAR(8) COLLATE closure_ci NULL, tag_ci VARCHAR(8) COLLATE closure_ci NULL"#
    };
    #[cfg(feature = "_mssql")]
    let columns = "ptr NVARCHAR(8) COLLATE Latin1_General_100_CI_AS NULL, \
                   tag NVARCHAR(8) COLLATE Latin1_General_100_CS_AS NULL, \
                   ptr_ci NVARCHAR(8) COLLATE Latin1_General_100_CI_AS NULL, \
                   tag_ci NVARCHAR(8) COLLATE Latin1_General_100_CI_AS NULL";
    execute(&format!(
        "CREATE TABLE closure_text_nodes (id BIGINT PRIMARY KEY, parent_id BIGINT NULL, \
         {columns}, score BIGINT NULL)"
    ))
    .await;
    // Row 1 points at 'p'. Rows 2 and 3 share the key 'p' and point at 'a'
    // (score 0, FALSE) and 'A' (score NULL, UNKNOWN); only key 'A' has score
    // 1. Rows 6 to 10 mirror this with score 1 under the lower-case key, so
    // whichever collation-equal pointer a deduplicating walk kept, one group
    // would lose its TRUE row. No row has a parent.
    let rows: [(i64, Option<&str>, &str, Option<i64>); 10] = [
        (1, Some("p"), "g", Some(0)),
        (2, Some("a"), "p", Some(0)),
        (3, Some("A"), "p", None),
        (4, None, "a", Some(0)),
        (5, None, "A", Some(1)),
        (6, Some("q"), "h", Some(0)),
        (7, Some("b"), "q", None),
        (8, Some("B"), "q", Some(0)),
        (9, None, "b", Some(1)),
        (10, None, "B", Some(0)),
    ];
    let values = rows
        .iter()
        .map(|(id, pointer, key, score)| {
            let pointer = pointer.map_or_else(|| "NULL".to_owned(), |text| format!("'{text}'"));
            let score = score.map_or_else(|| "NULL".to_owned(), |score| score.to_string());
            format!("({id}, NULL, {pointer}, '{key}', {pointer}, '{key}', {score})")
        })
        .collect::<Vec<_>>()
        .join(", ");
    execute(&format!(
        "INSERT INTO closure_text_nodes (id, parent_id, ptr, tag, ptr_ci, tag_ci, score) \
         VALUES {values}"
    ))
    .await;

    let text = SqlText::default();
    let db = db.with_read_query_observer(text.clone());
    let read = |policy: ReadPredicate| {
        let db = &db;
        let text = &text;
        async move {
            let rows = EntityQuery::<Text>::new()
                .with_read_visibility(&ReadVisibility::Complete(policy))
                .unwrap()
                .fetch_all(db)
                .await;
            let sql = text.0.lock().unwrap().clone();
            let rows = rows.map(|rows| {
                let mut ids = rows.into_iter().map(|row| row.id).collect::<Vec<_>>();
                ids.sort_unstable();
                ids
            });
            (rows.map_err(|error| error.to_string()), sql)
        }
    };
    let closure = |quantifier, keys: &[(&str, &str)], target| {
        ReadPredicate::related_closure_within::<B, Text>(quantifier, keys, target, 3).unwrap()
    };
    let parents = &[("parent_id", "id")];
    let mut outcomes = Vec::new();
    for (pair, keys) in [
        ("case-sensitive key", [("ptr", "tag")]),
        ("case-insensitive key", [("ptr_ci", "tag_ci")]),
    ] {
        for (quantifier, outer, inner, op, comparison) in [
            ("any", Any, Any, ReadPredicateOp::Eq, "="),
            ("all", All, All, ReadPredicateOp::Ne, "<>"),
            ("not any", Any, Any, ReadPredicateOp::Eq, "="),
        ] {
            let mut first_outcome = None;
            for (outer_keys, inner_keys) in [(parents, &keys), (&keys, parents)] {
                let make = |score| {
                    let predicate = closure(outer, outer_keys, closure(inner, inner_keys, score));
                    if quantifier == "not any" {
                        predicate.not().unwrap()
                    } else {
                        predicate
                    }
                };
                let name = format!("{pair}, {quantifier}, outer {outer_keys:?}");
                let candidate =
                    make(ReadPredicate::column::<B, Text>("score", op, SqlValue::Int(1)).unwrap());
                let original = make(closure_legacy::predicate::<B, Text>(
                    "score",
                    comparison,
                    SqlValue::Int(1),
                ));
                let (before, before_sql) = read(original).await;
                let (after, after_sql) = read(candidate).await;
                // A statement error is the same outcome for both renderings.
                assert_eq!(before.as_ref().ok(), after.as_ref().ok(), "{name}");
                assert_eq!(before.is_err(), after.is_err(), "{name}");
                if after.is_ok() {
                    assert_nested_rendering(&name, &before_sql, &after_sql);
                }
                if let Some(expected) = &first_outcome {
                    assert_eq!(&after.ok(), expected, "{name}");
                } else {
                    first_outcome = Some(after.ok());
                }
            }
            outcomes.push((format!("{pair}, {quantifier}"), first_outcome.unwrap()));
        }
    }
    let admitted = |ids: &[i64]| Some(ids.to_vec());
    // PostgreSQL and SQL Server refuse to compare a pointer and key with
    // different collations, so both renderings fail the statement there.
    let case_sensitive = if B::DIALECT == DatabaseBackend::Sqlite {
        [
            admitted(&[1, 3, 5, 6, 7, 9]),
            admitted(&[2, 4, 8, 10]),
            admitted(&[2, 4, 8, 10]),
        ]
    } else {
        [None, None, None]
    };
    let case_insensitive = [
        admitted(&[1, 2, 3, 5, 6, 7, 8, 9]),
        admitted(&[4, 10]),
        admitted(&[4, 10]),
    ];
    let expected = case_sensitive
        .into_iter()
        .chain(case_insensitive)
        .collect::<Vec<_>>();
    assert_eq!(
        outcomes
            .into_iter()
            .map(|(_, outcome)| outcome)
            .collect::<Vec<_>>(),
        expected
    );
    owner.cleanup().unwrap();
}
