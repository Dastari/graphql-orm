//! What a generated relation resolver asks, reads and answers, in order (#677).
//!
//! Each case runs one operation and records every policy question with its
//! arguments, every related-row read and the response. The transcript is
//! compared with a golden recorded from the revision whose relation fields
//! were async-graphql's `#[ComplexObject]` and `#[Object]` over resolvers
//! written out in each entity. A moved, dropped or added check fails here, as
//! does a changed complexity, argument error or error path.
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
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use graphql_orm::async_graphql::extensions::{
    Extension, ExtensionContext, ExtensionFactory, NextResolve, NextValidation, ResolveInfo,
};
use graphql_orm::async_graphql::{
    self, Context, Request, ServerError, ServerResult, SimpleObject, ValidationMode,
    ValidationResult, Value,
};
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::auth::PolicyAuthority;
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
    /// Whether the request carries relation loaders.
    loaders: bool,
    /// Whether the request is authenticated.
    signed_in: bool,
    /// Whether the schema validates in `Fast` mode.
    fast: bool,
}

#[derive(Clone, Default)]
struct Recorder {
    rules: Arc<Mutex<Rules>>,
    transcript: Arc<Mutex<String>>,
    /// Long lines in order of first use; repeats name them by number.
    long_lines: Arc<Mutex<Vec<String>>>,
}

impl Recorder {
    fn note(&self, line: &str) {
        let mut transcript = self.transcript.lock().unwrap();
        if line.len() <= 120 {
            writeln!(transcript, "  {line}").unwrap();
            return;
        }
        let mut long_lines = self.long_lines.lock().unwrap();
        if let Some(number) = long_lines.iter().position(|known| known == line) {
            writeln!(transcript, "  #{number}").unwrap();
        } else {
            writeln!(transcript, "  #{} = {line}", long_lines.len()).unwrap();
            long_lines.push(line.to_owned());
        }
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
                ReadVisibility::Prefilter(match entity {
                    "SequenceWriter" => {
                        ReadPredicate::from_filter::<SqliteBackend, _>(&SequenceWriterWhereInput {
                            id: Some(not("w1")),
                            ..Default::default()
                        })?
                    }
                    _ => {
                        ReadPredicate::from_filter::<SqliteBackend, _>(&SequenceReviewWhereInput {
                            id: Some(not("r2")),
                            ..Default::default()
                        })?
                    }
                })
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
            self.ask(question)?;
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

// Every query has one relation batch in flight at a time: batches of sibling
// relations complete in no fixed order.
const ONE: &str = r#"{ sequenceBook(id: "b1") { label writer { id name badge } } }"#;
const NULL_KEY: &str = r#"{ sequenceBook(id: "b2") { writer { id } publishedByWriter { edges { cursor } pageInfo { totalCount } } } }"#;
const MISSING: &str = r#"{ sequenceBook(id: "b3") { writer { id } } }"#;
const RENAMED: &str = r#"{ sequenceBook(id: "b1") { chief: reviser { alias: name } } }"#;
const CONDITION: &str = r#"{ off: sequenceBook(id: "b1") { shelfKeeper { id } } on: sequenceBook(id: "b2") { shelfKeeper { id } } }"#;
const MANY: &str = r#"{ sequenceBook(id: "b1") { reviews { edges { cursor node { id body } } pageInfo { hasNextPage hasPreviousPage startCursor endCursor totalCount } } } }"#;
const PAGED: &str = r#"{ sequenceBook(id: "b1") { reviews(where: { body: { ne: "bad" } }, orderBy: [{ body: DESC }], page: { limit: 1, offset: 1 }) { edges { cursor node { id } } pageInfo { hasNextPage hasPreviousPage startCursor endCursor totalCount } } } }"#;
const TARGET_CONDITION: &str = r#"{ sequenceBook(id: "b1") { publishedByWriter(where: { body: { ne: "bad" } }) { edges { node { id } } pageInfo { totalCount } } } }"#;
const NESTED: &str = r#"{ sequenceBooks { edges { node { id reviews { edges { node { id book { reviser { name } } } } } } } } }"#;
const FRAGMENT: &str = r#"query ($page: PageInput) { sequenceBook(id: "b1") { ...Parts } } fragment Parts on SequenceBook { reviews(page: $page) { edges { node { ... on SequenceReview { body } } } } }"#;
const NESTED_FRAGMENT: &str = r#"{ sequenceBook(id: "b1") { ...Parts } } fragment Parts on SequenceBook { writer { ...Named } } fragment Named on SequenceWriter { __typename badge }"#;
const NEGATIVE: &str = r#"{ sequenceBook(id: "b1") { reviews(page: { limit: 1, offset: -3 }) { edges { cursor } } } }"#;

const READS: &[&str] = &[
    ONE,
    NULL_KEY,
    MISSING,
    RENAMED,
    CONDITION,
    MANY,
    PAGED,
    TARGET_CONDITION,
    NESTED,
    FRAGMENT,
    NESTED_FRAGMENT,
    NEGATIVE,
];

/// Argument values that validation refuses, or that the resolver's own parsing
/// refuses when a host validates in `Fast` mode.
const BAD_ARGUMENTS: &[&str] = &[
    r#"{ sequenceBook(id: "b1") { reviews(page: { limit: "many" }) { edges { cursor } } } }"#,
    r#"{ sequenceBook(id: "b1") { reviews(where: { body: 7 }) { edges { cursor } } } }"#,
    r#"{ sequenceBook(id: "b1") { reviews(orderBy: [{ body: SIDEWAYS }]) { edges { cursor } } } }"#,
    r#"{ sequenceBook(id: "b1") { reviews(orderBy: { body: DESC }) { edges { cursor } } } }"#,
    r#"{ sequenceBook(id: "b1") { reviews(first: 1) { edges { cursor } } } }"#,
    r#"{ sequenceBook(id: "b1") { reviews(where: null, orderBy: null, page: null) { edges { cursor } } } }"#,
    r#"{ sequenceBook(id: "b1") { reviews(page: { limit: "many" }, where: { body: 7 }) { edges { cursor } } } }"#,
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
        "INSERT INTO sequence_reviews VALUES ('r1', 'b1', 'w1', 1, 'fine'), ('r2', 'b1', 'w1', 0, 'good'), ('r3', 'b1', 'w1', 1, 'hidden'), ('r4', 'b1', 'w2', 1, 'bad'), ('r5', 'b3', 'w1', 1, 'late')",
    ] {
        sqlx::query(statement).execute(db.pool()).await.unwrap();
    }
    db.set_entity_policy(recorder.clone());
    db.set_field_policy(recorder.clone());
    db.set_row_policy(recorder.clone());
    db.with_read_query_observer(recorder.clone())
}

#[tokio::test]
async fn relation_resolvers_ask_and_answer_as_recorded() {
    let recorder = Recorder::default();
    let db = database(&recorder).await;
    // The generated builder registers the relation loaders; the same roots
    // without them take the direct query.
    let batched = schema_builder(db.clone())
        .extension(recorder.clone())
        .finish();
    let fast = schema_builder(db.clone())
        .extension(recorder.clone())
        .validation_mode(ValidationMode::Fast)
        .finish();
    let direct = async_graphql::Schema::build(
        QueryRoot::default(),
        MutationRoot::default(),
        SubscriptionRoot::default(),
    )
    .extension(graphql_orm::graphql::input_validation::GeneratedInputValidation)
    .extension(recorder.clone())
    .data(db)
    .finish();

    let allowed = Rules {
        signed_in: true,
        ..Rules::default()
    };
    let mut cases = Vec::new();
    for fast in [false, true] {
        for &query in BAD_ARGUMENTS {
            let rules = Rules {
                loaders: true,
                fast,
                ..allowed
            };
            cases.push(("arguments", rules, query));
        }
    }
    for loaders in [true, false] {
        let rules = Rules { loaders, ..allowed };
        for &query in READS {
            cases.push(("allowed", rules, query));
            cases.push((
                "callback rows",
                Rules {
                    callback_rows: true,
                    ..rules
                },
                query,
            ));
        }
        for query in [MANY, PAGED, NESTED] {
            cases.push((
                "relation predicate",
                Rules {
                    relation_predicate: true,
                    ..rules
                },
                query,
            ));
        }
        cases.push((
            "signed out",
            Rules {
                signed_in: false,
                ..rules
            },
            MANY,
        ));
        for &question in QUESTIONS {
            for answer in [Answer::Deny, Answer::Fail] {
                for query in [ONE, RENAMED, PAGED, FRAGMENT, NESTED_FRAGMENT] {
                    cases.push((
                        if answer == Answer::Deny {
                            "denied"
                        } else {
                            "failed"
                        },
                        Rules {
                            question: Some((question, answer)),
                            callback_rows: question.starts_with("row"),
                            ..rules
                        },
                        query,
                    ));
                }
            }
        }
    }

    for (name, rules, query) in cases {
        *recorder.rules.lock().unwrap() = rules;
        writeln!(
            recorder.transcript.lock().unwrap(),
            "{name}{} loaders={} fast={} {query}",
            rules
                .question
                .map(|(question, _)| format!(" [{question}]"))
                .unwrap_or_default(),
            rules.loaders,
            rules.fast,
        )
        .unwrap();
        let mut request = Request::new(query).variables(async_graphql::Variables::from_json(
            serde_json::json!({ "page": { "limit": 2 } }),
        ));
        if rules.signed_in {
            request = request.data(AuthSubject::new("reader"));
        }
        let schema = match rules {
            Rules { fast: true, .. } => &fast,
            Rules { loaders: true, .. } => &batched,
            _ => &direct,
        };
        let response = schema.execute(request).await;
        recorder.note(&serde_json::to_string(&response).unwrap());
    }

    let transcript = recorder.transcript.lock().unwrap().clone();
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/goldens/relation_resolver_sequence.txt");
    if std::env::var("UPDATE_RELATION_SEQUENCE_GOLDEN").as_deref() == Ok("1") {
        std::fs::write(&path, &transcript).unwrap();
    }
    let recorded = std::fs::read_to_string(&path).unwrap();
    for (index, (actual, expected)) in transcript.lines().zip(recorded.lines()).enumerate() {
        assert_eq!(actual, expected, "line {}", index + 1);
    }
    assert_eq!(transcript.lines().count(), recorded.lines().count());
}
