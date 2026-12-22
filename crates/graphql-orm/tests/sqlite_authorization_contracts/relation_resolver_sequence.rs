//! What a generated relation resolver asks, reads and answers, in order (#677).
//!
//! Each case runs one operation and records every policy question with its
//! arguments, every related-row read and the response. The transcript is
//! compared with a golden recorded from the revision whose relation fields
//! were async-graphql's `#[ComplexObject]` and `#[Object]` over resolvers
//! written out in each entity. A moved, dropped or added check fails here, as
//! does a changed complexity, argument error or error path.
//!
//! The golden writes a line longer than 40 characters once, as `#n = …`, and
//! `#n` after that. A case with the same query and events as an earlier one
//! is written as `as case n`.
//!
//! `UPDATE_RELATION_SEQUENCE_GOLDEN=1` rewrites it.

// The fixed GraphQL names below are the default naming mode's.
#![cfg(not(any(
    graphql_orm_field_case = "pascal",
    graphql_orm_field_case = "snake",
    graphql_orm_field_case = "screaming_snake",
    graphql_orm_field_case = "lower",
    graphql_orm_field_case = "upper",
    graphql_orm_resolver_case = "pascal",
    graphql_orm_resolver_case = "snake",
    graphql_orm_resolver_case = "screaming_snake",
    graphql_orm_resolver_case = "lower",
    graphql_orm_resolver_case = "upper",
)))]
#![cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use graphql_orm::async_graphql::extensions::{
    Extension, ExtensionContext, ExtensionFactory, NextResolve, NextValidation, ResolveInfo,
};
use graphql_orm::async_graphql::{
    self, Context, EmptyMutation, EmptySubscription, Request, Response, ServerError, ServerResult,
    SimpleObject, ValidationMode, ValidationResult, Value, Variables,
};
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::auth::PolicyAuthority;
use graphql_orm::graphql::input_validation::GeneratedInputValidation;
use graphql_orm::prelude::*;

/// A relation target with a handwritten field.
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "sequence_writers",
    plural = "SequenceWriters",
    default_sort = "id ASC",
    read_policy = "writers.read"
)]
#[graphql_orm(object_fields)]
pub struct SequenceWriter {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    #[filterable(type = "string")]
    pub id: String,
    #[sortable]
    #[filterable(type = "string")]
    #[graphql_orm(read_policy = "writers.name")]
    pub name: String,
}

#[graphql_object_fields]
impl SequenceWriter {
    /// The name in capitals.
    #[graphql_orm(read_policy = "writers.badge")]
    async fn badge(&self) -> async_graphql::Result<String> {
        Ok(self.name.to_uppercase())
    }
}

/// A source with nullable, renamed, conditional and to-many relations.
#[derive(
    GraphQLEntity,
    GraphQLOperations,
    GraphQLRelations,
    SimpleObject,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[graphql_entity(
    backend = "sqlite",
    table = "sequence_books",
    plural = "SequenceBooks",
    default_sort = "id ASC",
    read_policy = "books.read"
)]
#[graphql_orm(compose_complex_object)]
pub struct SequenceBook {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    pub id: String,
    pub writer_id: Option<String>,
    pub editor_id: String,
    pub shelf: i64,
    #[graphql(skip)]
    #[relation(
        target = "SequenceWriter",
        from = "writer_id",
        to = "id",
        emit_fk = false
    )]
    pub writer: Option<SequenceWriter>,
    #[graphql(skip, name = "reviser")]
    #[graphql_orm(read_policy = "books.editor")]
    #[relation(
        target = "SequenceWriter",
        from = "editor_id",
        to = "id",
        emit_fk = false
    )]
    pub editor: Option<SequenceWriter>,
    #[graphql(skip)]
    #[relation(
        target = "SequenceWriter",
        from = "editor_id",
        to = "id",
        source_condition(field = "shelf", equals = 7),
        emit_fk = false
    )]
    pub shelf_keeper: Option<SequenceWriter>,
    #[graphql(skip)]
    #[graphql_orm(read_policy = "books.reviews")]
    #[relation(
        target = "SequenceReview",
        from = "id",
        to = "book_id",
        multiple,
        emit_fk = false
    )]
    pub reviews: Vec<SequenceReview>,
    #[graphql(skip)]
    #[relation(
        target = "SequenceReview",
        from = "writer_id",
        to = "writer_id",
        multiple,
        target_condition(column = "published", equals = true),
        emit_fk = false
    )]
    pub published_by_writer: Vec<SequenceReview>,
    #[graphql(skip)]
    #[relation(
        target = "SequenceReview",
        from = "id",
        to = "book_id",
        multiple,
        source_condition(field = "shelf", equals = 7),
        emit_fk = false
    )]
    pub shelf_reviews: Vec<SequenceReview>,
}

#[graphql_complex_object]
impl SequenceBook {
    /// A handwritten field beside the generated relations.
    async fn label(&self) -> async_graphql::Result<String> {
        Ok(format!("book {}", self.id))
    }
}

/// A target that relates back to its source, for nested reads.
#[graphql_orm::graphql_policy_object]
#[derive(
    GraphQLEntity,
    GraphQLOperations,
    GraphQLRelations,
    SimpleObject,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[graphql_entity(
    backend = "sqlite",
    table = "sequence_reviews",
    plural = "SequenceReviews",
    default_sort = "id ASC",
    read_policy = "reviews.read"
)]
pub struct SequenceReview {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    #[filterable(type = "string")]
    pub id: String,
    pub book_id: String,
    pub writer_id: String,
    pub published: bool,
    #[sortable]
    #[filterable(type = "string")]
    #[graphql_orm(read_policy = "reviews.body")]
    pub body: String,
    #[graphql(skip)]
    #[relation(target = "SequenceBook", from = "book_id", to = "id", emit_fk = false)]
    pub book: Option<SequenceBook>,
}

macro_rules! batch_by_id {
    ($($entity:ident),*) => {$(
        impl BatchLoadEntity for $entity {
            fn batch_column() -> &'static str {
                "id"
            }
            fn batch_key_from_row(row: &graphql_orm::DbRow) -> Result<String, sqlx::Error> {
                use sqlx::Row as _;
                row.try_get("id")
            }
        }
    )*};
}
batch_by_id!(SequenceWriter, SequenceBook, SequenceReview);

schema_roots! {
    backend: "sqlite",
    query_custom_ops: [],
    entities: [SequenceWriter, SequenceBook, SequenceReview],
}

/// A handwritten root that asks for no authentication, so that a relation's
/// own check decides what a signed-out caller sees.
struct OpenRoot;

#[async_graphql::Object]
impl OpenRoot {
    /// Book `b1` on shelf 1, or `b2` on shelf 7.
    async fn open_book(&self, shelf: i64) -> SequenceBook {
        SequenceBook {
            id: if shelf == 7 { "b2" } else { "b1" }.to_owned(),
            writer_id: Some("w1".to_owned()),
            editor_id: "w2".to_owned(),
            shelf,
            writer: None,
            editor: None,
            shelf_keeper: None,
            reviews: Vec::new(),
            published_by_writer: Vec::new(),
            shelf_reviews: Vec::new(),
        }
    }
}

/// The schema that runs a case.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Served {
    /// The generated builder, which registers the relation loaders.
    #[default]
    Batched,
    /// The same, validating in `Fast` mode.
    BatchedFast,
    /// The generated roots without loaders, which take the direct query.
    Direct,
    /// [`OpenRoot`], without loaders.
    Open,
    /// [`OpenRoot`] without `GeneratedInputValidation`.
    OpenUnvalidated,
}

/// How the fixture answers one policy question.
#[derive(Clone, Copy, PartialEq)]
enum Answer {
    Deny,
    Fail,
}

/// What one case changes about the fixture's all-allowing policies.
#[derive(Clone, Copy, Default)]
struct Rules {
    /// The question, as recorded, whose answer changes.
    question: Option<(&'static str, Answer)>,
    /// Whether related reviews and writers are checked row by row.
    callback_rows: bool,
    /// Whether related rows are narrowed by the relation's own predicate.
    relation_predicate: bool,
    /// Whether the request is authenticated.
    signed_in: bool,
}

#[derive(Clone, Default)]
struct Recorder {
    rules: Arc<Mutex<Rules>>,
    lines: Arc<Mutex<Vec<String>>>,
}

impl Recorder {
    fn note(&self, line: &str) {
        self.lines.lock().unwrap().push(line.to_owned());
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.lines.lock().unwrap())
    }

    fn ask(&self, question: String) -> async_graphql::Result<bool> {
        self.note(&question);
        match self.rules.lock().unwrap().question {
            Some((changed, answer)) if question.starts_with(changed) => match answer {
                Answer::Deny => Ok(false),
                Answer::Fail => {
                    Err(OrmPublicError::new(OrmErrorCode::ConstraintViolation).into_graphql_error())
                }
            },
            _ => Ok(true),
        }
    }
}

fn not(value: &str) -> StringFilter {
    StringFilter {
        ne: Some(value.to_owned()),
        ..Default::default()
    }
}

/// Hides one related row of a target and shows the rest.
fn hide_one(target: &str) -> async_graphql::Result<ReadPredicate> {
    match target {
        "SequenceWriter" => {
            ReadPredicate::from_filter::<SqliteBackend, _>(&SequenceWriterWhereInput {
                id: Some(not("w1")),
                ..Default::default()
            })
        }
        _ => ReadPredicate::from_filter::<SqliteBackend, _>(&SequenceReviewWhereInput {
            id: Some(not("r2")),
            ..Default::default()
        }),
    }
}

fn row_id(record: &(dyn Any + Send + Sync)) -> String {
    None.or_else(|| record.downcast_ref::<SequenceWriter>().map(|row| &row.id))
        .or_else(|| record.downcast_ref::<SequenceBook>().map(|row| &row.id))
        .or_else(|| record.downcast_ref::<SequenceReview>().map(|row| &row.id))
        .cloned()
        .unwrap_or_else(|| "another type".to_owned())
}

fn field_path(ctx: Option<&Context<'_>>) -> String {
    ctx.and_then(|ctx| ctx.path_node)
        .map(|node| node.to_string())
        .unwrap_or_default()
}

impl EntityPolicy<SqliteBackend> for Recorder {
    fn can_access_entity<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        _: &'a Database<SqliteBackend>,
        entity: &'static str,
        key: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        let question = format!(
            "entity {entity} {key:?} {kind:?} {surface:?} at {}",
            field_path(ctx)
        );
        Box::pin(async move { self.ask(question) })
    }
}

impl FieldPolicy<SqliteBackend> for Recorder {
    fn can_read_field<'a>(
        &'a self,
        ctx: &'a Context<'_>,
        _: &'a Database<SqliteBackend>,
        entity: &'static str,
        field: &'static str,
        key: Option<&'static str>,
        record: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        let question = format!(
            "field {entity}.{field} {key:?} of {:?} at {}",
            record.map(row_id),
            field_path(Some(ctx))
        );
        Box::pin(async move { self.ask(question) })
    }

    fn can_write_field<'a>(
        &'a self,
        _: &'a Context<'_>,
        _: &'a Database<SqliteBackend>,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
}

impl RowPolicy<SqliteBackend> for Recorder {
    fn read_visibility<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        _: &'a Database<SqliteBackend>,
        entity: &'static str,
        key: Option<&'static str>,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        let question = format!(
            "visibility {entity} {key:?} {surface:?} at {}",
            field_path(ctx)
        );
        Box::pin(async move {
            let shown = self.ask(question)?;
            let related = surface == EntityAccessSurface::GraphqlRelation;
            Ok(if !shown {
                // One related row is hidden in SQL and the rest are asked about.
                ReadVisibility::Prefilter(hide_one(entity)?)
            } else if related && self.rules.lock().unwrap().callback_rows {
                ReadVisibility::CallbackOnly
            } else {
                ReadVisibility::Unrestricted
            })
        })
    }

    fn relation_read_predicate<'a>(
        &'a self,
        _: PolicyAuthority<'a>,
        ctx: Option<&'a Context<'_>>,
        _: &'a Database<SqliteBackend>,
        scope: RelationReadScope,
    ) -> BoxFuture<'a, async_graphql::Result<Option<ReadPredicate>>> {
        let question = format!("{scope:?} at {}", field_path(ctx));
        Box::pin(async move {
            if !self.ask(question)? {
                return hide_one(scope.target_entity()).map(Some);
            }
            if !self.rules.lock().unwrap().relation_predicate
                || scope.target_entity() != "SequenceReview"
            {
                return Ok(None);
            }
            ReadPredicate::from_filter::<SqliteBackend, _>(&SequenceReviewWhereInput {
                body: Some(not("hidden")),
                ..Default::default()
            })
            .map(Some)
        })
    }

    fn can_read_row<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        _: &'a Database<SqliteBackend>,
        entity: &'static str,
        key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        let question = format!(
            "row {entity} {} {key:?} {surface:?} at {}",
            row_id(row),
            field_path(ctx)
        );
        Box::pin(async move { self.ask(question) })
    }

    fn can_write_row<'a>(
        &'a self,
        _: Option<&'a Context<'_>>,
        _: &'a Database<SqliteBackend>,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        _: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
}

impl ReadQueryObserver for Recorder {
    fn on_read(&self, statement: &str, rows: usize) {
        self.note(&format!("read {rows}: {statement}"));
    }
}

/// Notes the computed complexity and every relation field that resolves.
impl ExtensionFactory for Recorder {
    fn create(&self) -> Arc<dyn Extension> {
        Arc::new(self.clone())
    }
}

#[async_graphql::async_trait::async_trait]
impl Extension for Recorder {
    async fn validation(
        &self,
        ctx: &ExtensionContext<'_>,
        next: NextValidation<'_>,
    ) -> Result<ValidationResult, Vec<ServerError>> {
        let result = next.run(ctx).await;
        if let Ok(result) = &result {
            self.note(&format!(
                "complexity {} depth {}",
                result.complexity, result.depth
            ));
        }
        result
    }

    async fn resolve(
        &self,
        ctx: &ExtensionContext<'_>,
        info: ResolveInfo<'_>,
        next: NextResolve<'_>,
    ) -> ServerResult<Option<Value>> {
        let relation = info.return_type.starts_with("Sequence");
        let field = format!(
            "{}: {}.{} -> {}",
            info.path_node, info.parent_type, info.name, info.return_type
        );
        if relation {
            self.note(&format!("resolve {field}"));
        }
        next.run(ctx, info).await
    }
}

// A query that loads two relations at once has no fixed order of reads, so each
// of these has one relation batch in flight at a time. `NESTED` is the
// exception under callback rows with loaders: its three `reviews` scans run
// side by side, and the nested loads are batched as those finish. That case
// is recorded without its reads and in sorted order (see `is_unordered`), and
// `NESTED_ONE` records the exact sequence for a single book.
const ONE: &str = r#"{ sequenceBook(id: "b1") { label writer { id name badge } } }"#;
const NULL_KEY: &str = r#"{ sequenceBook(id: "b2") { writer { id } publishedByWriter { edges { cursor } pageInfo { totalCount } } } }"#;
const MISSING: &str = r#"{ sequenceBook(id: "b3") { writer { id } } }"#;
const RENAMED: &str = r#"{ sequenceBook(id: "b1") { chief: reviser { alias: name } } }"#;
const CONDITION: &str = r#"{ off: sequenceBook(id: "b1") { shelfKeeper { id } } on: sequenceBook(id: "b2") { shelfKeeper { id } } }"#;
const CONDITION_MANY: &str = r#"{ off: sequenceBook(id: "b1") { shelfReviews { edges { node { id } } pageInfo { hasNextPage hasPreviousPage startCursor endCursor totalCount } } } on: sequenceBook(id: "b2") { shelfReviews { edges { node { id } } pageInfo { hasNextPage hasPreviousPage startCursor endCursor totalCount } } } }"#;
const MANY: &str = r#"{ sequenceBook(id: "b1") { reviews { edges { cursor node { id body } } pageInfo { hasNextPage hasPreviousPage startCursor endCursor totalCount } } } }"#;
const PAGED: &str = r#"{ sequenceBook(id: "b1") { reviews(where: { body: { ne: "bad" } }, orderBy: { body: DESC }, page: { limit: 1, offset: 1 }) { edges { cursor node { id } } pageInfo { hasNextPage hasPreviousPage startCursor endCursor totalCount } } } }"#;
const TARGET_CONDITION: &str = r#"{ sequenceBook(id: "b1") { publishedByWriter(where: { body: { ne: "bad" } }) { edges { node { id } } pageInfo { totalCount } } } }"#;
const NESTED: &str = r#"{ sequenceBooks { edges { node { id reviews { edges { node { id book { reviser { name } } } } } } } } }"#;
const NESTED_ONE: &str = r#"{ sequenceBook(id: "b1") { id reviews { edges { node { id book { reviser { name } } } } } } }"#;
const FRAGMENT: &str = r#"query ($page: PageInput) { sequenceBook(id: "b1") { ...Parts } } fragment Parts on SequenceBook { reviews(page: $page) { edges { node { ... on SequenceReview { body } } } } }"#;
const NESTED_FRAGMENT: &str = r#"{ sequenceBook(id: "b1") { ...Parts } } fragment Parts on SequenceBook { writer { ...Named } } fragment Named on SequenceWriter { __typename badge }"#;
const NEGATIVE: &str = r#"{ sequenceBook(id: "b1") { reviews(page: { limit: 1, offset: -3 }) { edges { cursor } } } }"#;

const READS: &[&str] = &[
    ONE,
    NULL_KEY,
    MISSING,
    RENAMED,
    CONDITION,
    CONDITION_MANY,
    MANY,
    PAGED,
    TARGET_CONDITION,
    NESTED,
    NESTED_ONE,
    FRAGMENT,
    NESTED_FRAGMENT,
    NEGATIVE,
];

/// Argument values that validation refuses, or that the resolver's own parsing
/// refuses when a host validates in `Fast` mode.
const BAD_ARGUMENTS: &[&str] = &[
    r#"{ sequenceBook(id: "b1") { reviews(page: { limit: "many" }) { edges { cursor } } } }"#,
    r#"{ sequenceBook(id: "b1") { reviews(where: { body: 7 }) { edges { cursor } } } }"#,
    r#"{ sequenceBook(id: "b1") { reviews(orderBy: { body: SIDEWAYS }) { edges { cursor } } } }"#,
    r#"{ sequenceBook(id: "b1") { reviews(orderBy: [{ body: DESC }]) { edges { cursor } } } }"#,
    r#"{ sequenceBook(id: "b1") { reviews(first: 1) { edges { cursor } } } }"#,
    r#"{ sequenceBook(id: "b1") { reviews(where: null, orderBy: null, page: null) { edges { cursor } } } }"#,
    r#"{ sequenceBook(id: "b1") { reviews(page: { limit: "many" }, where: { body: 7 }) { edges { cursor } } } }"#,
];

/// Relations of the open root's book: to-one, to-many, and one of each whose
/// source condition is false on shelf 1.
const OPEN: &[&str] = &[
    "{ openBook(shelf: 1) { writer { id } } }",
    "{ openBook(shelf: 1) { reviews { edges { cursor } } } }",
    "{ openBook(shelf: 1) { shelfKeeper { id } } }",
    "{ openBook(shelf: 1) { shelfReviews { edges { cursor } } } }",
];

/// Questions whose answer decides a relation, each denied and failed in turn.
const QUESTIONS: &[&str] = &[
    "field SequenceBook.writer",
    "field SequenceBook.reviser",
    "field SequenceBook.reviews",
    "entity SequenceWriter",
    "entity SequenceReview",
    "visibility SequenceWriter",
    "visibility SequenceReview",
    "RelationReadScope { parent_entity: \"SequenceBook\"",
    "row SequenceWriter w1",
    "row SequenceReview r2",
    "field SequenceWriter.name",
    "field SequenceWriter.badge",
    "field SequenceReview.body",
];

async fn database(recorder: &Recorder) -> Database<SqliteBackend> {
    let mut db = Database::connect_sqlite("sqlite::memory:")
        .await
        .unwrap()
        .with_authorized_scan_config(AuthorizedScanConfig::new([23; 32], 2, 64));
    for statement in [
        "CREATE TABLE sequence_writers (id TEXT PRIMARY KEY, name TEXT NOT NULL)",
        "CREATE TABLE sequence_books (id TEXT PRIMARY KEY, writer_id TEXT, editor_id TEXT NOT NULL, shelf INTEGER NOT NULL)",
        "CREATE TABLE sequence_reviews (id TEXT PRIMARY KEY, book_id TEXT NOT NULL, writer_id TEXT NOT NULL, published INTEGER NOT NULL, body TEXT NOT NULL)",
        "INSERT INTO sequence_writers VALUES ('w1', 'ada'), ('w2', 'bo')",
        "INSERT INTO sequence_books VALUES ('b1', 'w1', 'w2', 1), ('b2', NULL, 'w2', 7), ('b3', 'gone', 'w1', 1)",
        "INSERT INTO sequence_reviews VALUES ('r1', 'b1', 'w1', 1, 'fine'), ('r2', 'b1', 'w1', 0, 'good'), ('r3', 'b1', 'w1', 1, 'hidden'), ('r4', 'b1', 'w2', 1, 'bad'), ('r5', 'b3', 'w1', 1, 'late'), ('r6', 'b2', 'w2', 1, 'calm')",
    ] {
        sqlx::query(statement).execute(db.pool()).await.unwrap();
    }
    db.set_entity_policy(recorder.clone());
    db.set_field_policy(recorder.clone());
    db.set_row_policy(recorder.clone());
    db.with_read_query_observer(recorder.clone())
}

/// The schemas of [`Served`] over one database.
struct Schemas {
    batched: async_graphql::Schema<QueryRoot, MutationRoot, SubscriptionRoot>,
    fast: async_graphql::Schema<QueryRoot, MutationRoot, SubscriptionRoot>,
    direct: async_graphql::Schema<QueryRoot, MutationRoot, SubscriptionRoot>,
    open: async_graphql::Schema<OpenRoot, EmptyMutation, EmptySubscription>,
    unvalidated: async_graphql::Schema<OpenRoot, EmptyMutation, EmptySubscription>,
}

impl Schemas {
    async fn new(recorder: &Recorder) -> Self {
        let db = database(recorder).await;
        let open = || {
            async_graphql::Schema::build(OpenRoot, EmptyMutation, EmptySubscription)
                .extension(recorder.clone())
                .data(db.clone())
        };
        Self {
            batched: schema_builder(db.clone())
                .extension(recorder.clone())
                .finish(),
            fast: schema_builder(db.clone())
                .extension(recorder.clone())
                .validation_mode(ValidationMode::Fast)
                .finish(),
            direct: async_graphql::Schema::build(
                QueryRoot::default(),
                MutationRoot::default(),
                SubscriptionRoot::default(),
            )
            .extension(GeneratedInputValidation)
            .extension(recorder.clone())
            .data(db.clone())
            .finish(),
            open: open().extension(GeneratedInputValidation).finish(),
            unvalidated: open().finish(),
        }
    }

    async fn execute(&self, served: Served, request: Request) -> Response {
        match served {
            Served::Batched => self.batched.execute(request).await,
            Served::BatchedFast => self.fast.execute(request).await,
            Served::Direct => self.direct.execute(request).await,
            Served::Open => self.open.execute(request).await,
            Served::OpenUnvalidated => self.unvalidated.execute(request).await,
        }
    }
}

/// What a case must do beyond matching the golden, so that a query that is
/// refused before it reaches a relation cannot pass as coverage.
#[derive(Clone, Copy, PartialEq)]
enum Expect {
    /// A response without errors, from at least one relation.
    Data,
    /// A relation asks its first question.
    Relation,
    /// The relation itself refuses with this code and asks nothing.
    Refused(&'static str),
    /// Argument values: the golden alone decides.
    Recorded,
}

struct Case {
    name: String,
    served: Served,
    rules: Rules,
    query: &'static str,
    expect: Expect,
}

fn cases() -> Vec<Case> {
    let allowed = Rules {
        signed_in: true,
        ..Rules::default()
    };
    let mut cases = Vec::new();
    let mut add = |name: String, served, rules, query, expect| {
        cases.push(Case {
            name,
            served,
            rules,
            query,
            expect,
        });
    };
    for served in [Served::Batched, Served::BatchedFast] {
        for &query in BAD_ARGUMENTS {
            add("arguments".into(), served, allowed, query, Expect::Recorded);
        }
    }
    for &query in OPEN {
        let signed_out = Rules::default();
        let refused = Expect::Refused("UNAUTHENTICATED");
        add(
            "signed out".into(),
            Served::Open,
            signed_out,
            query,
            refused,
        );
        add(
            "signed in".into(),
            Served::Open,
            allowed,
            query,
            Expect::Data,
        );
        // Only to-many relations take input objects.
        let expect = if query.contains("edges") {
            Expect::Refused("INPUT_VALIDATION_REQUIRED")
        } else {
            Expect::Data
        };
        add(
            "without input validation".into(),
            Served::OpenUnvalidated,
            allowed,
            query,
            expect,
        );
    }
    let callback_rows = Rules {
        callback_rows: true,
        ..allowed
    };
    let relation_predicate = Rules {
        relation_predicate: true,
        ..allowed
    };
    for served in [Served::Batched, Served::Direct] {
        for &query in READS {
            add("allowed".into(), served, allowed, query, Expect::Data);
            add(
                "callback rows".into(),
                served,
                callback_rows,
                query,
                Expect::Data,
            );
        }
        for query in [MANY, PAGED, NESTED] {
            add(
                "relation predicate".into(),
                served,
                relation_predicate,
                query,
                Expect::Data,
            );
        }
        for &question in QUESTIONS {
            for (name, answer) in [("denied", Answer::Deny), ("failed", Answer::Fail)] {
                for query in [ONE, RENAMED, PAGED, FRAGMENT, NESTED_FRAGMENT] {
                    let rules = Rules {
                        question: Some((question, answer)),
                        callback_rows: question.starts_with("row"),
                        ..allowed
                    };
                    let name = format!("{name} [{question}]");
                    add(name, served, rules, query, Expect::Relation);
                }
            }
        }
    }
    cases
}

/// Whether side-by-side scans decide how this case's nested loads are batched.
/// Its statements are then left out and its questions are compared without
/// their order. The same query keeps both without loaders, where scans take
/// turns on the one connection, and with loaders but no row callback.
fn is_unordered(case: &Case) -> bool {
    case.query == NESTED && case.rules.callback_rows && case.served == Served::Batched
}

/// The transcript as the golden stores it.
#[derive(Default)]
struct Golden {
    text: String,
    long_lines: HashMap<String, usize>,
    seen: HashMap<Vec<String>, usize>,
    cases: usize,
}

impl Golden {
    fn line(&mut self, line: &str) {
        if line.len() <= 40 {
            writeln!(self.text, "  {line}").unwrap();
        } else if let Some(number) = self.long_lines.get(line) {
            writeln!(self.text, "  #{number}").unwrap();
        } else {
            let number = self.long_lines.len();
            writeln!(self.text, "  #{number} = {line}").unwrap();
            self.long_lines.insert(line.to_owned(), number);
        }
    }

    fn case(&mut self, title: &str, lines: Vec<String>) {
        let number = self.cases;
        self.cases += 1;
        writeln!(self.text, "case {number}: {title}").unwrap();
        if let Some(earlier) = self.seen.get(&lines) {
            writeln!(self.text, "  as case {earlier}").unwrap();
            return;
        }
        for line in &lines {
            self.line(line);
        }
        self.seen.insert(lines, number);
    }
}

fn error_code(response: &Response) -> Option<String> {
    match response.errors.first()?.extensions.as_ref()?.get("code")? {
        Value::String(code) => Some(code.clone()),
        _ => None,
    }
}

#[tokio::test]
async fn relation_resolvers_ask_and_answer_as_recorded() {
    let recorder = Recorder::default();
    let schemas = Schemas::new(&recorder).await;
    let mut golden = Golden::default();
    let mut asked = HashSet::new();
    for case in cases() {
        let title = format!("{} {:?}", case.name, case.served);
        *recorder.rules.lock().unwrap() = case.rules;
        let mut request = Request::new(case.query).variables(Variables::from_json(
            serde_json::json!({ "page": { "limit": 2 } }),
        ));
        if case.rules.signed_in {
            request = request.data(AuthSubject::new("reader"));
        }
        let response = schemas.execute(case.served, request).await;
        let mut lines = recorder.take();

        let context = format!("{title}: {}\n{:?}", case.query, response.errors);
        let questions = lines
            .iter()
            .filter(|line| line.starts_with("field SequenceBook."))
            .count();
        match case.expect {
            Expect::Data => {
                assert!(response.errors.is_empty(), "{context}");
                // A false source condition is answered without a question.
                assert!(
                    questions > 0 || case.query.contains("shelf: 1"),
                    "{context}"
                );
            }
            Expect::Relation => assert!(questions > 0, "{context}"),
            Expect::Refused(code) => {
                assert_eq!(error_code(&response).as_deref(), Some(code), "{context}");
                assert_eq!(response.errors[0].path.len(), 2, "{context}");
                assert_eq!(questions, 0, "{context}");
            }
            Expect::Recorded => {}
        }
        if let Some((question, _)) = case.rules.question
            && lines.iter().any(|line| line.starts_with(question))
        {
            asked.insert(question);
        }

        if is_unordered(&case) {
            lines.retain(|line| !line.starts_with("read "));
            lines.sort();
        }
        lines.insert(0, case.query.to_owned());
        lines.push(serde_json::to_string(&response).unwrap());
        golden.case(&title, lines);
    }
    for question in QUESTIONS {
        assert!(asked.contains(question), "no case asks {question}");
    }

    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/goldens/relation_resolver_sequence.txt");
    if std::env::var("UPDATE_RELATION_SEQUENCE_GOLDEN").as_deref() == Ok("1") {
        std::fs::write(&path, &golden.text).unwrap();
    }
    let recorded = std::fs::read_to_string(&path).unwrap();
    for (index, (actual, expected)) in golden.text.lines().zip(recorded.lines()).enumerate() {
        assert_eq!(actual, expected, "line {}", index + 1);
    }
    assert_eq!(golden.text.lines().count(), recorded.lines().count());
}

/// Two relations of one record to one target, by the same key, are two
/// batches: a batch is identified by its relation, not by its statement.
#[tokio::test]
async fn sibling_relations_to_one_target_keep_their_own_batches() {
    let recorder = Recorder::default();
    let schemas = Schemas::new(&recorder).await;
    let request =
        Request::new(r#"{ sequenceBook(id: "b2") { reviser { id } shelfKeeper { id } } }"#)
            .data(AuthSubject::new("reader"));
    let response = schemas.execute(Served::Batched, request).await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(
        response.data.into_json().unwrap(),
        serde_json::json!({
            "sequenceBook": { "reviser": { "id": "w2" }, "shelfKeeper": { "id": "w2" } }
        })
    );
    let lines = recorder.take();
    let reads = lines
        .iter()
        .filter(|line| line.starts_with("read ") && line.contains("sequence_writers"))
        .count();
    assert_eq!(reads, 2, "{lines:#?}");
}
