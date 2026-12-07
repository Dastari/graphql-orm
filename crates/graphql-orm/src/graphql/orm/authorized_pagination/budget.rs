use super::super::dialect::{SqlToken, SqlTokenKind};
use super::super::*;
use super::invalid;
use super::policy_sql::{CLOSURE_ALIASES, ROW_ALIASES, sql_tokens};

/// Hops a closure predicate follows when the caller gives no bound: see
/// [`ReadPredicate::related_closure`].
pub const READ_PREDICATE_CLOSURE_DEFAULT_DEPTH: u32 = 64;

/// The largest hop bound [`ReadPredicate::related_closure_within`] accepts.
/// A larger bound is refused with `AUTHORIZATION_MISCONFIGURED`.
pub const READ_PREDICATE_CLOSURE_MAX_DEPTH: u32 = 1024;

/// How a closure predicate quantifies over the rows it reaches: see
/// [`ReadPredicate::related_closure_within`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadPredicateQuantifier {
    /// Some reached row matches (existential).
    Any,
    /// Every reached row matches, and the walk is complete (universal).
    All,
}

/// The largest hop bound [`ReadPredicate::related_closure_within`] accepts on
/// SQL Server, where the walk is unrolled into one nested derived table per
/// hop. SQL Server refuses statements nested much deeper ("nested too
/// deeply", error 191), so a larger bound is refused with
/// `AUTHORIZATION_MISCONFIGURED`. It equals
/// [`READ_PREDICATE_CLOSURE_DEFAULT_DEPTH`], so `related_closure` and
/// `related_closure_all` behave the same on every backend.
pub const READ_PREDICATE_CLOSURE_MSSQL_MAX_DEPTH: u32 = 64;

/// The largest rendered SQL, in bytes, that one [`ReadPredicate`] may hold on
/// any backend. Composition embeds rendered SQL, so policies that duplicate
/// their inputs can grow geometrically. A predicate over this limit is refused with
/// `AUTHORIZATION_MISCONFIGURED` before it is rendered.
pub const READ_PREDICATE_MAX_RENDERED_BYTES: usize = 1 << 20;

/// How many closures may nest inside one another, through any number of
/// relations, negations, `and` and `or`, on any backend: a closure whose
/// target holds a closure is allowed, a third level is refused with
/// `AUTHORIZATION_MISCONFIGURED`. Each level evaluates the inner walk for
/// every row the outer walk reaches, so the cost multiplies per level. The
/// limit bounds that work, not the SQL: a nested closure adds one closure's
/// SQL per level (about 1.5 KB at three hops). With the limit lifted, three
/// levels over a non-unique key at three hops took 105 s on 85 rows in
/// SQLite, against 0.8 s for two levels.
pub const READ_PREDICATE_CLOSURE_MAX_NESTING: u32 = 2;

/// The deepest subquery nesting one [`ReadPredicate`] may render on SQL
/// Server, counted as nested `(SELECT ...)` levels. On the owned server,
/// statements failed with "nested too deeply" (error 191) from 97 levels,
/// and shapes up to 83 ran; the rest is left for the host query, such as a
/// page, count or relation filter around the policy. A deeper predicate is
/// refused with `AUTHORIZATION_MISCONFIGURED` when it is built. A closure at
/// [`READ_PREDICATE_CLOSURE_MSSQL_MAX_DEPTH`] uses 66 levels with the
/// standalone projection and 67 with the original rendering used for
/// composition and budgeting.
pub const READ_PREDICATE_MSSQL_MAX_NESTING: u32 = MSSQL_MAX_NESTING;
const MSSQL_MAX_NESTING: u32 = 75;

/// The deepest nesting of relation subqueries (`EXISTS (SELECT ...)`, as
/// [`ReadPredicate::related`] and [`ReadPredicate::not_related`] render) one
/// [`ReadPredicate`] may render on SQL Server. Relations are correlated
/// joins the optimizer plans together, and statements failed with
/// "insufficient resources" (error 8623) from 29 relations in all; see
/// [`READ_PREDICATE_MSSQL_MAX_STATEMENT_RELATIONS`]. A deeper predicate is
/// refused with `AUTHORIZATION_MISCONFIGURED`.
pub const READ_PREDICATE_MSSQL_MAX_RELATION_NESTING: u32 = MSSQL_MAX_RELATION_NESTING;
const MSSQL_MAX_RELATION_NESTING: u32 = 9;

/// The deepest nesting of relation subqueries one [`ReadPredicate`] may
/// render on SQLite and PostgreSQL. PostgreSQL plans nested relations
/// together, and its memory per statement grows steeply with their depth:
/// on a memory-capped server, a chain of 32 nested relations peaked at about
/// 30 MB, 64 at 230 MB, 96 at 900 MB and 128 at 2.5 GB. A deeper predicate is
/// refused with `AUTHORIZATION_MISCONFIGURED`.
pub const READ_PREDICATE_MAX_RELATION_NESTING: u32 = MAX_RELATION_NESTING;
const MAX_RELATION_NESTING: u32 = 32;

/// The most relation subqueries (`EXISTS (SELECT ...)`) one
/// [`ReadPredicate`] may render in total on SQLite and PostgreSQL, however
/// they are arranged. Each one is planned, so memory grows with the total as
/// well as the depth. A predicate over it is refused with
/// `AUTHORIZATION_MISCONFIGURED`. See also
/// [`READ_PREDICATE_MAX_STATEMENT_RELATIONS`].
pub const READ_PREDICATE_MAX_RELATIONS: u32 = MAX_RELATIONS;
const MAX_RELATIONS: u32 = 128;

/// The most relations one [`ReadPredicate`] may render in total on SQL
/// Server, closures counted at
/// [`READ_PREDICATE_MSSQL_CLOSURE_RELATION_WEIGHT`]. See
/// [`READ_PREDICATE_MSSQL_MAX_STATEMENT_RELATIONS`] for the measurements.
pub const READ_PREDICATE_MSSQL_MAX_RELATIONS: u32 = MSSQL_MAX_RELATIONS;
const MSSQL_MAX_RELATIONS: u32 = 9;

/// How many relations one closure counts as towards the relation totals on
/// SQLite and PostgreSQL ([`READ_PREDICATE_MAX_RELATIONS`] and
/// [`READ_PREDICATE_MAX_STATEMENT_RELATIONS`]). A closure walks and
/// evaluates its target for every row it reaches, so it costs far more than
/// one relation. The count includes each rendered closure and correlated
/// subquery, including the separate target tests in the original rendering.
pub const READ_PREDICATE_CLOSURE_RELATION_WEIGHT: u32 = CLOSURE_RELATION_WEIGHT;
const CLOSURE_RELATION_WEIGHT: u32 = 16;

/// As [`READ_PREDICATE_CLOSURE_RELATION_WEIGHT`], on SQL Server, where a
/// closure renders no relation subquery of its own.
pub const READ_PREDICATE_MSSQL_CLOSURE_RELATION_WEIGHT: u32 = MSSQL_CLOSURE_RELATION_WEIGHT;
const MSSQL_CLOSURE_RELATION_WEIGHT: u32 = 1;

/// The deepest nesting of `CASE` expressions one [`ReadPredicate`] may
/// render, on every backend. SQL Server refuses `CASE` nested deeper than
/// ten (error 125). A closure adds one level, and the negation of a relation
/// ([`ReadPredicate::related`] under [`ReadPredicate::not`], or
/// [`ReadPredicate::not_related`]) adds one around its target's own
/// negation. So this also bounds negation: a chain of more than ten nested
/// relations builds but cannot be negated, and a `not_related` chain stops at
/// twenty levels.
pub const READ_PREDICATE_MAX_CASE_NESTING: u32 = MAX_CASE_NESTING;
const MAX_CASE_NESTING: u32 = 10;

/// The deepest expression nesting one [`ReadPredicate`] may render on any
/// backend, counted as nested parentheses: each `not()`, each `and`/`or`
/// level, each relation and each subquery adds at least one. Rendering and
/// dropping a predicate recurse once per level, so this keeps that recursion
/// far inside a 2 MiB thread stack, even in debug builds. A deeper predicate
/// is refused with `AUTHORIZATION_MISCONFIGURED` when it is built. `and` and
/// `or` folds are flattened and render as balanced pairs, so a list of `n`
/// terms adds about `log2(n)` levels. SQLite, which refuses expressions over
/// 1,000 deep, counts about one level per counted parenthesis for negations
/// and `and`/`or`, and about two for relation chains (themselves limited to
/// [`READ_PREDICATE_MAX_RELATION_NESTING`]), so this stays well under it.
pub const READ_PREDICATE_MAX_EXPRESSION_DEPTH: u32 = MAX_EXPRESSION_DEPTH;
pub(super) const MAX_EXPRESSION_DEPTH: u32 = 256;

/// The deepest weighted nesting one [`ReadPredicate`] may render on SQL
/// Server. SQL Server's "nested too deeply" (error 191) counts subqueries,
/// negations and plain parentheses together, at different weights. On the
/// owned server, a statement failed from about 96 nested subqueries alone,
/// from about 525 nested `NOT (...)` alone, and in between on mixtures, in
/// proportion. So each level along the deepest path is weighted: a subquery
/// 11, a `NOT (` 2 and any other parenthesis 1. Failures start at about
/// 1,050 units; this limit leaves about 15% under that. It applies together
/// with [`READ_PREDICATE_MSSQL_MAX_NESTING`] and
/// [`READ_PREDICATE_MAX_EXPRESSION_DEPTH`].
pub const READ_PREDICATE_MSSQL_MAX_NESTING_UNITS: u32 = MSSQL_MAX_NESTING_UNITS;
const MSSQL_MAX_NESTING_UNITS: u32 = 900;
const SUBQUERY_UNITS: u32 = 11;
const NEGATION_UNITS: u32 = 2;

/// What a predicate costs to render and run: its rendered size, its deepest
/// parenthesis and subquery nesting, and its deepest chain of closures inside
/// closures. `units` is the SQL Server weighted nesting. `inner` and
/// `inner_units` are those of the deepest child of a flattened `and`/`or`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Cost {
    pub(super) bytes: usize,
    pub(super) depth: u32,
    pub(super) inner: u32,
    pub(super) units: u32,
    pub(super) inner_units: u32,
    pub(super) nesting: u32,
    pub(super) relations: u32,
    pub(super) exists: u32,
    pub(super) instances: u32,
    pub(super) cases: u32,
    pub(super) closures: u32,
}
impl Cost {
    /// Relation subqueries plus closures at their weight on `backend`.
    pub(super) fn relation_weight(self, backend: DatabaseBackend) -> u32 {
        let closure = if backend == DatabaseBackend::Mssql {
            MSSQL_CLOSURE_RELATION_WEIGHT
        } else {
            CLOSURE_RELATION_WEIGHT
        };
        self.exists
            .saturating_add(self.instances.saturating_mul(closure))
    }
    /// What `clause`, rendered SQL with anonymous placeholders, costs. SQL
    /// that cannot be read with certainty is refused.
    pub(super) fn of(backend: DatabaseBackend, clause: &str) -> async_graphql::Result<Self> {
        // Placeholders render as `$n` or `@Pn` on the server: count each as
        // up to seven bytes rather than the anonymous `?`.
        let placeholders = clause.bytes().filter(|byte| *byte == b'?').count();
        let Nesting {
            depth,
            units,
            subqueries: nesting,
            relations,
            exists,
            instances,
            cases,
            closures,
        } = nesting(backend, clause)?;
        Ok(Self {
            bytes: clause.len().saturating_add(placeholders.saturating_mul(6)),
            depth,
            inner: depth,
            units,
            inner_units: units,
            nesting,
            relations,
            exists,
            instances,
            cases,
            closures,
        })
    }
    pub(super) fn check(self, backend: DatabaseBackend) -> async_graphql::Result<Self> {
        let mssql = backend == DatabaseBackend::Mssql;
        let (relation_nesting, relations) = if mssql {
            (MSSQL_MAX_RELATION_NESTING, MSSQL_MAX_RELATIONS)
        } else {
            (MAX_RELATION_NESTING, MAX_RELATIONS)
        };
        if self.bytes > READ_PREDICATE_MAX_RENDERED_BYTES
            || self.closures > READ_PREDICATE_CLOSURE_MAX_NESTING
            || self.depth > MAX_EXPRESSION_DEPTH
            || self.cases > MAX_CASE_NESTING
            || self.relations > relation_nesting
            || self.relation_weight(backend) > relations
            || (mssql && (self.nesting > MSSQL_MAX_NESTING || self.units > MSSQL_MAX_NESTING_UNITS))
        {
            return Err(invalid());
        }
        Ok(self)
    }
}

/// Refuse before rendering when `copies` of a `bytes`-long target plus
/// `overhead` would exceed the rendered-size budget.
pub(super) fn reserve(bytes: usize, copies: usize, overhead: usize) -> async_graphql::Result<()> {
    if bytes.saturating_mul(copies).saturating_add(overhead) > READ_PREDICATE_MAX_RENDERED_BYTES {
        return Err(invalid());
    }
    Ok(())
}

/// How deeply rendered SQL nests along its deepest paths.
struct Nesting {
    /// Parentheses of any kind.
    depth: u32,
    /// SQL Server weighted levels: see [`READ_PREDICATE_MSSQL_MAX_NESTING_UNITS`].
    units: u32,
    /// `(SELECT ...)` and `(WITH ...)` subqueries.
    subqueries: u32,
    /// `EXISTS (SELECT ...)` relation subqueries.
    relations: u32,
    /// Relation subqueries in total, along every path.
    exists: u32,
    /// Closures in total, as rendered.
    instances: u32,
    /// `CASE ... END` expressions.
    cases: u32,
    /// How many distinct levels `N` open a closure (`__gom_closure_N`).
    /// A closure takes a level no closure inside it has, so this is at
    /// least how deep closures nest inside one another, and exactly that
    /// unless a name in the policy made a closure skip a level.
    closures: u32,
}

/// Measure `sql` over its tokens, so strings, delimited identifiers and
/// comments are never read as structure.
fn nesting(backend: DatabaseBackend, sql: &str) -> async_graphql::Result<Nesting> {
    let tokens = sql_tokens(backend, sql)?;
    let text = |token: &SqlToken| &sql[token.start..token.end];
    let is_word = |token: Option<&SqlToken>, word: &str| {
        token.is_some_and(|token| {
            token.kind == SqlTokenKind::Word && text(token).eq_ignore_ascii_case(word)
        })
    };
    // Per open parenthesis: (is a subquery, is a relation, weight).
    let mut open: Vec<(bool, bool, u32)> = Vec::new();
    let (mut subqueries, mut relations, mut units) = (0_u32, 0_u32, 0_u32);
    let mut deepest = Nesting {
        depth: 0,
        units: 0,
        subqueries: 0,
        relations: 0,
        exists: 0,
        instances: 0,
        cases: 0,
        closures: 0,
    };
    let mut cases = 0_u32;
    let mut levels = std::collections::BTreeSet::new();
    // The word before the current one, to recognise a closure's opening:
    // `WITH RECURSIVE __gom_closure_N` (the CTE form) or
    // `AS __gom_closure_N_g` (the SQL Server walk), once per closure.
    let mut previous = "";
    for (index, token) in tokens.iter().enumerate() {
        match (token.kind, text(token)) {
            (SqlTokenKind::Symbol, "(") => {
                let before = index.checked_sub(1).and_then(|at| tokens.get(at));
                let after = tokens.get(index + 1);
                let negation = is_word(before, "NOT");
                let subquery = is_word(after, "SELECT") || is_word(after, "WITH");
                // A relation renders as `EXISTS (SELECT ...)`, or, where a
                // closure needs its truth, as
                // `(SELECT MAX(__gom_visibility_N.__gom_truth) ...)`.
                let relation_truth = is_word(tokens.get(index + 2), "MAX")
                    && tokens.get(index + 4).is_some_and(|token| {
                        token.kind == SqlTokenKind::Word && text(token).starts_with(ROW_ALIASES[1])
                    });
                let relation = subquery && (is_word(before, "EXISTS") || relation_truth);
                let weight = if subquery {
                    SUBQUERY_UNITS
                } else if negation {
                    NEGATION_UNITS
                } else {
                    1
                };
                subqueries += u32::from(subquery);
                relations += u32::from(relation);
                deepest.exists += u32::from(relation);
                units += weight;
                open.push((subquery, relation, weight));
                deepest.depth = deepest.depth.max(open.len() as u32);
                deepest.units = deepest.units.max(units);
                deepest.subqueries = deepest.subqueries.max(subqueries);
                deepest.relations = deepest.relations.max(relations);
            }
            (SqlTokenKind::Symbol, ")") => {
                if let Some((subquery, relation, weight)) = open.pop() {
                    subqueries -= u32::from(subquery);
                    relations -= u32::from(relation);
                    units -= weight;
                }
            }
            (SqlTokenKind::Word, word) => {
                if word.eq_ignore_ascii_case("CASE") {
                    cases += 1;
                    deepest.cases = deepest.cases.max(cases);
                } else if word.eq_ignore_ascii_case("END") {
                    cases = cases.saturating_sub(1);
                } else if let Some(rest) = word.strip_prefix(CLOSURE_ALIASES[0]) {
                    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
                    let opening = (previous.eq_ignore_ascii_case("RECURSIVE")
                        && digits == rest.len())
                        || (previous.eq_ignore_ascii_case("AS") && &rest[digits..] == "_g");
                    if digits > 0 && opening {
                        deepest.instances += 1;
                        levels.insert(&rest[..digits]);
                    }
                }
                previous = word;
            }
            _ => {}
        }
    }
    deepest.closures = levels.len() as u32;
    Ok(deepest)
}
