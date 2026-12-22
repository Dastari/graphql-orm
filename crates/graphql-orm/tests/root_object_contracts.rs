// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
// The goldens spell out the default (camel case) names.
#![cfg(not(any(
    graphql_orm_field_case = "pascal",
    graphql_orm_field_case = "snake",
    graphql_orm_field_case = "screaming_snake",
    graphql_orm_field_case = "lower",
    graphql_orm_field_case = "upper",
    graphql_orm_argument_case = "pascal",
    graphql_orm_argument_case = "snake",
    graphql_orm_argument_case = "screaming_snake",
    graphql_orm_argument_case = "lower",
    graphql_orm_argument_case = "upper",
    graphql_orm_resolver_case = "pascal",
    graphql_orm_resolver_case = "snake",
    graphql_orm_resolver_case = "screaming_snake",
    graphql_orm_resolver_case = "lower",
    graphql_orm_resolver_case = "upper",
)))]
//! #677: the generated query and mutation roots no longer expand
//! `#[async_graphql::Object]`.
//!
//! Both goldens were captured from the revision that still did. The registry
//! golden holds every value the attribute macro stored for each root, on each
//! backend. The dispatch golden holds full SQLite responses and the callbacks
//! each request reached, so it pins the order of argument parsing,
//! authentication, scopes, assurance and policies, and every error's text,
//! path and code. `UPDATE_ROOT_OBJECT_GOLDENS=1` rewrites them.
//!
//! The relation registry golden was captured the same way, from the revision
//! whose relation fields expanded `#[ComplexObject]` and `#[Object]`.
//!
//! The goldens are a recording. [`parity`] compares the generated roots with
//! `#[Object]` and `#[Subscription]` twins built with the resolved async-graphql.
//! Subscription comparisons cover registration, setup and event delivery.

use std::fmt::Write as _;

use async_graphql::registry::{MetaDirectiveInvocation, MetaType, Registry};
use async_graphql::{InputObject, OutputType, SimpleObject, SubscriptionType};
use graphql_orm::prelude::*;

// A `#[path]` module, so the contract keeps one target for CI to name.
#[path = "root_object_contracts/parity.rs"]
mod parity;

/// Typed request-only input: its argument is `secret` and carries a directive.
#[derive(InputObject, Clone)]
pub struct ItemProof {
    pub nonce: String,
}

macro_rules! backend_entity {
    ($(#[$meta:meta])* ($table:literal, $plural:literal, $($extra:tt)*) $($item:tt)*) => {
        #[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
        #[cfg_attr(feature = "sqlite", graphql_entity(
            backend = "sqlite", table = $table, plural = $plural, $($extra)*
        ))]
        #[cfg_attr(feature = "postgres", graphql_entity(
            backend = "postgres", table = $table, plural = $plural, $($extra)*
        ))]
        #[cfg_attr(feature = "_mssql", graphql_entity(
            backend = "mssql", schema_policy = "external_writable",
            table = $table, plural = $plural, $($extra)*
        ))]
        $(#[$meta])*
        $($item)*
    };
}

backend_entity! {
    /// Every generated root attribute: scopes, the authenticated directive,
    /// a secret argument with a directive, and several Federation keys.
    #[cfg_attr(not(feature = "_mssql"), graphql_orm(search(index = true)))]
    #[graphql_orm(operation_authorization(
        categories = ["list", "keyset_list", "single_read"],
        all_scopes = ["items.read", "items.use"]
    ))]
    #[cfg_attr(not(feature = "_mssql"), graphql_orm(operation_authorization(
        categories = ["search"],
        all_scopes = ["items.read", "items.use"]
    )))]
    #[graphql_orm(operation_authorization(
        categories = ["create", "update", "delete"],
        any_scopes = [["items.write"], ["items.admin", "items.use"]]
    ))]
    (
        "root_items",
        "RootItems",
        auth = "required",
        keyset = "name asc, id asc",
        default_sort = "name ASC",
        aggregate = true,
        read_policy = "item.read",
        write_policy = "item.write",
        node_id,
        federation_key(fields = ["id"]),
        federation_key(fields = ["tenant", "code"]),
        unique_composite = "tenant,code",
        transient_input(type = "ItemProof", on = "create", name = "proof", max_bytes = 64)
    )
    pub struct RootItem {
        #[primary_key]
        #[filterable(type = "uuid")]
        pub id: uuid::Uuid,
        #[filterable(type = "string")]
        pub tenant: String,
        #[filterable(type = "number")]
        pub code: i32,
        #[filterable(type = "string")]
        #[sortable]
        #[cfg_attr(not(feature = "_mssql"), graphql_orm(searchable(weight = "A")))]
        pub name: String,
        #[graphql_orm(version = "managed", default = "0")]
        pub version: i64,
    }
}

backend_entity! {
    /// Composite key: several point-read arguments and a hidden write placeholder.
    ("root_parts", "RootParts", auth = "optional")
    pub struct RootPart {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        pub tenant: String,
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        pub number: i32,
        #[sortable]
        pub label: String,
    }
}

backend_entity! {
    /// Public entity with an upsert root and no declared authorization.
    ("root_notes", "RootNotes", auth = "none", upsert = "slug")
    pub struct RootNote {
        #[primary_key]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
        #[unique]
        #[filterable(type = "string")]
        pub slug: String,
        pub body: String,
    }
}

backend_entity! {
    /// Subscription root exercising started frames, replay cursors, scopes,
    /// authenticated directive and parameterized `@changedWhere` directive.
    #[graphql_orm(operation_authorization(
        categories = ["subscription"],
        all_scopes = ["feeds.read"]
    ))]
    (
        "root_feeds",
        "RootFeeds",
        auth = "required",
        read_policy = "feed.read",
        changed_started = true,
        changed_replay = true
    )
    pub struct RootFeed {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
        #[filterable(type = "string")]
        #[subscription_filterable]
        pub channel: String,
    }
}

backend_entity! {
    /// A relation source: nullable, renamed, guarded and to-many relations
    /// next to the generated identity fields.
    #[derive(GraphQLRelations, SimpleObject)]
    #[graphql(complex)]
    ("root_shelves", "RootShelves", node_id)
    pub struct RootShelf {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: uuid::Uuid,
        #[graphql_orm(version = "managed", default = "0")]
        pub version: i64,
        pub keeper_id: Option<uuid::Uuid>,
        /// Who keeps the shelf.
        #[graphql(skip)]
        #[relation(target = "RootVolume", from = "keeper_id", to = "id", emit_fk = false)]
        pub keeper: Option<Box<RootVolume>>,
        #[graphql(skip, name = "chief")]
        #[graphql_orm(read_policy = "shelves.first")]
        #[relation(target = "RootVolume", from = "id", to = "shelf_id", emit_fk = false)]
        pub first: Option<Box<RootVolume>>,
        /// Every volume on the shelf.
        #[graphql(skip)]
        #[relation(target = "RootVolume", from = "id", to = "shelf_id", multiple, emit_fk = false)]
        pub volumes: Vec<RootVolume>,
    }
}

backend_entity! {
    /// A relation source whose handwritten fields are composed with the
    /// generated ones through a flattened wrapper.
    #[derive(GraphQLRelations, SimpleObject)]
    #[graphql(complex)]
    #[graphql_orm(compose_complex_object)]
    ("root_volumes", "RootVolumes", node_id)
    pub struct RootVolume {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: uuid::Uuid,
        #[filterable(type = "uuid")]
        pub shelf_id: uuid::Uuid,
        #[graphql(skip)]
        #[relation(target = "RootShelf", from = "shelf_id", to = "id", emit_fk = false)]
        pub shelf: Option<Box<RootShelf>>,
    }
}

#[graphql_complex_object]
impl RootVolume {
    /// A handwritten field beside the generated relation.
    async fn spine(&self) -> async_graphql::Result<String> {
        Ok(self.id.to_string())
    }
}

/// Every registry value of one object or subscription type. The exhaustive
/// patterns make a new async-graphql field a compile error rather than an
/// unchecked value.
fn format_registry_entry(
    out: &mut String,
    qualified: String,
    type_name: std::borrow::Cow<'static, str>,
    registry: &Registry,
) {
    let MetaType::Object {
        name,
        description,
        fields,
        cache_control,
        extends,
        shareable,
        resolvable,
        keys,
        visible,
        inaccessible,
        interface_object,
        tags,
        is_subscription,
        rust_typename,
        directive_invocations,
        requires_scopes,
    } = &registry.types[type_name.as_ref()]
    else {
        panic!("{type_name} is not an object");
    };
    writeln!(
        out,
        "object {name} ({qualified}) description={description:?} cache={cache_control:?} \
         extends={extends} shareable={shareable} resolvable={resolvable} keys={keys:?} \
         visible={} inaccessible={inaccessible} interface_object={interface_object} tags={tags:?} \
         subscription={is_subscription} rust={rust_typename:?} directives={} scopes={requires_scopes:?}",
        visible.is_some(),
        directives(directive_invocations),
    )
    .unwrap();
    for (key, field) in fields {
        assert_eq!(key, &field.name);
        writeln!(
            out,
            "  field {}: {} description={:?} deprecated={:?} cache={:?} external={} requires={:?} \
             provides={:?} visible={} shareable={} inaccessible={} tags={:?} override={:?} \
             complexity={} directives={} scopes={:?}",
            field.name,
            field.ty,
            field.description,
            field.deprecation,
            field.cache_control,
            field.external,
            field.requires,
            field.provides,
            field.visible.is_some(),
            field.shareable,
            field.inaccessible,
            field.tags,
            field.override_from,
            field.compute_complexity.is_some(),
            directives(&field.directive_invocations),
            field.requires_scopes,
        )
        .unwrap();
        for (key, argument) in &field.args {
            assert_eq!(key, &argument.name);
            writeln!(
                out,
                "    argument {}: {} description={:?} deprecated={:?} default={:?} visible={} \
                 inaccessible={} tags={:?} secret={} directives={}",
                argument.name,
                argument.ty,
                argument.description,
                argument.deprecation,
                argument.default_value,
                argument.visible.is_some(),
                argument.inaccessible,
                argument.tags,
                argument.is_secret,
                directives(&argument.directive_invocations),
            )
            .unwrap();
        }
    }
    // What registering the root also registered: its types, the directives
    // it applied and the Federation keys its entity resolvers added.
    writeln!(
        out,
        "  types {:?}",
        registry.types.keys().collect::<Vec<_>>()
    )
    .unwrap();
    writeln!(
        out,
        "  directives {:?}",
        registry.directives.keys().collect::<Vec<_>>()
    )
    .unwrap();
    for (name, ty) in &registry.types {
        if let MetaType::Object {
            keys: Some(keys), ..
        } = ty
        {
            writeln!(out, "  keys {name} {keys:?}").unwrap();
        }
    }
}

fn object_registry_entry<T: OutputType>(out: &mut String) {
    let mut registry = Registry::default();
    let qualified = T::create_type_info(&mut registry);
    format_registry_entry(out, qualified, T::type_name(), &registry);
}

fn subscription_registry_entry<T: SubscriptionType>(out: &mut String) {
    let mut registry = Registry::default();
    let qualified = T::create_type_info(&mut registry);
    format_registry_entry(out, qualified, T::type_name(), &registry);
}

fn directives(invocations: &[MetaDirectiveInvocation]) -> String {
    let rendered = invocations
        .iter()
        .map(MetaDirectiveInvocation::sdl)
        .collect::<Vec<_>>();
    format!("{rendered:?}")
}

fn assert_golden(file: &str, actual: &str) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/goldens")
        .join(file);
    if std::env::var("UPDATE_ROOT_OBJECT_GOLDENS").as_deref() == Ok("1") {
        std::fs::write(&path, actual).unwrap();
    }
    let expected = std::fs::read_to_string(&path).unwrap();
    for (line, (expected, actual)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(expected, actual, "{file}:{}", line + 1);
    }
    assert_eq!(expected, actual, "{file}");
}

#[test]
fn registry_entries_match_the_attribute_macro() {
    let mut actual = String::new();
    object_registry_entry::<RootItemQueries>(&mut actual);
    object_registry_entry::<RootItemMutations>(&mut actual);
    object_registry_entry::<RootPartQueries>(&mut actual);
    // SQL Server emits no placeholder for an entity without generated writes.
    #[cfg(not(feature = "_mssql"))]
    object_registry_entry::<RootPartMutations>(&mut actual);
    object_registry_entry::<RootNoteQueries>(&mut actual);
    object_registry_entry::<RootNoteMutations>(&mut actual);
    // SQLite and PostgreSQL register the same roots; SQL Server has no search.
    let golden = if cfg!(feature = "_mssql") {
        "root_object_registry_mssql.txt"
    } else {
        "root_object_registry.txt"
    };
    assert_golden(golden, &actual);
}

#[test]
fn relation_registry_entries_match_the_attribute_macro() {
    let mut actual = String::new();
    object_registry_entry::<RootShelf>(&mut actual);
    object_registry_entry::<RootVolume>(&mut actual);
    object_registry_entry::<RootVolumeGeneratedRelations<'static>>(&mut actual);
    assert_golden("relation_object_registry.txt", &actual);
}

#[cfg(feature = "sqlite")]
mod dispatch {
    use super::*;
    use std::sync::{Arc, Mutex};

    use async_graphql::{Request, Response, Variables};
    use graphql_orm::futures::future::BoxFuture;
    use serde_json::json;

    schema_roots! {
        backend: "sqlite",
        query_custom_ops: [],
        entities: [RootItem, RootPart, RootNote],
    }

    pub(super) const ITEM: &str = "11111111-1111-4111-8111-111111111111";
    const READ: &[&str] = &["items.read", "items.use"];
    const WRITE: &[&str] = &["items.write"];

    /// Which callbacks a request reached, in order.
    #[derive(Clone, Debug, Default)]
    pub(super) struct Calls(Arc<Mutex<Vec<String>>>);

    impl Calls {
        fn push(&self, call: String) {
            self.0.lock().unwrap().push(call);
        }

        /// The calls since the last time this was asked.
        pub(super) fn take(&self) -> Vec<String> {
            std::mem::take(&mut *self.0.lock().unwrap())
        }
    }

    /// Request data: the entity policy refuses.
    pub(super) struct PolicyRefuses;
    /// Request data: assurance refuses.
    struct AssuranceRefuses;

    impl EntityPolicy for Calls {
        fn can_access_entity<'a>(
            &'a self,
            ctx: Option<&'a async_graphql::Context<'_>>,
            _: &'a Database,
            entity: &'static str,
            policy: Option<&'static str>,
            kind: EntityAccessKind,
            surface: EntityAccessSurface,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            self.push(format!("policy {entity} {policy:?} {kind:?} {surface:?}"));
            let allowed = ctx.is_none_or(|ctx| ctx.data_opt::<PolicyRefuses>().is_none());
            Box::pin(async move { Ok(allowed) })
        }
    }

    impl AssuranceRequirementEvaluator for Calls {
        fn enforce(
            &self,
            check: &AssuranceCheck<'_>,
            _: AssuranceActorClass,
            policy: &str,
        ) -> async_graphql::Result<()> {
            self.push(format!("assurance {policy}"));
            if check.data_opt::<AssuranceRefuses>().is_some() {
                return Err(async_graphql::Error::new("assurance refused"));
            }
            Ok(())
        }
    }

    pub(super) async fn database(calls: &Calls) -> Database {
        let mut db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
        let plan = db
            .schema()
            .plan_migration_to_entities(
                "roots",
                "roots",
                &[
                    RootItem::metadata(),
                    RootPart::metadata(),
                    RootNote::metadata(),
                ],
            )
            .await
            .unwrap();
        db.schema()
            .apply_migration(&plan, ApplyOptions::default())
            .await
            .unwrap();
        for sql in [
            "INSERT INTO root_parts (tenant, number, label) VALUES ('west', 1, 'bolt')",
            "INSERT INTO root_notes (id, slug, body) VALUES ('n1', 'one', 'first')",
        ] {
            graphql_orm::sqlx::query(sql)
                .execute(db.pool())
                .await
                .unwrap();
        }
        graphql_orm::sqlx::query(
            "INSERT INTO root_items (id, tenant, code, name, version) VALUES (?, 'west', 7, 'lamp', 0)",
        )
        .bind(ITEM)
        .execute(db.pool())
        .await
        .unwrap();
        db.set_entity_policy(calls.clone());
        // Row and field policies are not under test.
        db.with_authorization_mode(AuthorizationMode::LegacyPermissive)
    }

    fn assurance(calls: &Calls) -> AssuranceEnforcement {
        let mut registry = OperationAssuranceRegistry::builder(
            graphql_orm_operation_catalog(),
            AssuranceSchemaConfig::legacy(),
        );
        for (kind, root) in [
            (GraphqlOperationKind::Query, "rootItems"),
            (GraphqlOperationKind::Query, "rootItem"),
            (GraphqlOperationKind::Mutation, "deleteRootItem"),
        ] {
            registry
                .require(kind, root, format!("{root}.assured"))
                .unwrap();
        }
        AssuranceEnforcement::new(Arc::new(registry.build().unwrap()), Arc::new(calls.clone()))
    }

    pub(super) fn subject(scopes: &[&str]) -> AuthSubject {
        AuthSubject::builder("reader")
            .scopes(scopes.iter().map(ToString::to_string).collect())
            .build()
    }

    struct Fixture {
        calls: Calls,
        schema: AppSchema,
        transcript: String,
    }

    impl Fixture {
        async fn new() -> Self {
            let calls = Calls::default();
            let schema = schema_builder(database(&calls).await)
                .data(assurance(&calls))
                .enable_federation()
                .finish();
            Self {
                calls,
                schema,
                transcript: String::new(),
            }
        }

        /// Run one request and record its response and the callbacks it reached.
        async fn run(
            &mut self,
            name: &str,
            request: impl Into<Request>,
        ) -> (Response, Vec<String>) {
            let request = request.into();
            self.calls.take();
            writeln!(self.transcript, "## {name}\n{}", request.query.trim()).unwrap();
            let response = self.schema.execute(request).await;
            let calls = self.calls.take();
            writeln!(
                self.transcript,
                "{}",
                serde_json::to_string_pretty(&sorted(serde_json::to_value(&response).unwrap()))
                    .unwrap()
            )
            .unwrap();
            writeln!(self.transcript, "calls: {calls:?}\n").unwrap();
            (response, calls)
        }
    }

    /// Root fields resolve concurrently, so key order is completion order.
    fn sorted(value: serde_json::Value) -> serde_json::Value {
        use serde_json::Value;
        match value {
            Value::Object(map) => {
                let mut entries = map.into_iter().collect::<Vec<_>>();
                entries.sort_by(|left, right| left.0.cmp(&right.0));
                Value::Object(
                    entries
                        .into_iter()
                        .map(|(key, value)| (key, sorted(value)))
                        .collect(),
                )
            }
            Value::Array(items) => Value::Array(items.into_iter().map(sorted).collect()),
            value => value,
        }
    }

    fn message(response: &Response) -> &str {
        assert_eq!(response.errors.len(), 1, "{:?}", response.errors);
        &response.errors[0].message
    }

    fn code(response: &Response) -> String {
        assert_eq!(response.errors.len(), 1, "{:?}", response.errors);
        let extensions = response.errors[0].extensions.as_ref();
        match extensions.and_then(|extensions| extensions.get("code")) {
            Some(async_graphql::Value::String(code)) => code.clone(),
            other => panic!("no string code: {other:?}"),
        }
    }

    /// Arguments parse first, in declaration order; then authentication,
    /// scopes, assurance, the entity policy and only then the database. These
    /// assertions stand on their own, so a rewritten golden cannot hide a
    /// reordered check.
    #[tokio::test]
    async fn dispatch_matches_the_attribute_macro() {
        let mut fixture = Fixture::new().await;
        let point = format!("{{ rootItem(id: \"{ITEM}\") {{ id name }} }}");
        let bad_point = "{ picked: rootItem(id: \"not-a-uuid\") { id } }";

        // A denied caller with an invalid argument learns only that the
        // argument is invalid, at the aliased path; nothing else runs.
        let (response, calls) = fixture
            .run("denied caller, invalid argument", bad_point)
            .await;
        assert!(message(&response).contains("UUID"), "{response:?}");
        assert_eq!(
            response.errors[0].path,
            vec![async_graphql::PathSegment::Field("picked".into())]
        );
        assert!(calls.is_empty());

        let (response, calls) = fixture.run("denied caller", point.as_str()).await;
        assert_eq!(code(&response), "UNAUTHENTICATED");
        assert!(calls.is_empty());

        let request = Request::new(&point)
            .data(subject(&["items.read"]))
            .data(AssuranceRefuses)
            .data(PolicyRefuses);
        let (response, calls) = fixture
            .run("missing scope precedes assurance", request)
            .await;
        assert_eq!(code(&response), "FORBIDDEN");
        assert!(calls.is_empty());

        let request = Request::new(&point)
            .data(subject(READ))
            .data(AssuranceRefuses)
            .data(PolicyRefuses);
        let (response, calls) = fixture.run("assurance precedes policy", request).await;
        assert_eq!(message(&response), "assurance refused");
        assert_eq!(calls, ["assurance rootItem.assured"]);

        let request = Request::new(&point).data(subject(READ)).data(PolicyRefuses);
        let (response, calls) = fixture.run("policy refusal", request).await;
        assert_eq!(code(&response), "FORBIDDEN");
        assert_eq!(calls.len(), 2);

        let request = Request::new(&point).data(subject(READ));
        let (response, _) = fixture.run("allowed point read", request).await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);

        fixture
            .run(
                "invalid argument from a variable",
                Request::new(
                    "query($number: Int!) { rootPart(tenant: \"west\", number: $number) { label } }",
                )
                .variables(Variables::from_json(json!({ "number": 99999999999i64 }))),
            )
            .await;
        // Both arguments are invalid, and the first in declaration order is
        // the one reported, whatever order the document uses.
        let proof = format!("proof: {{ nonce: \"{}\" }}", "n".repeat(200));
        let (response, calls) = fixture
            .run(
                "two invalid arguments",
                format!(
                    "mutation {{ createRootItem({proof}, input: {{ tenant: \"west\", code: 99999999999, name: \"x\" }}) {{ success }} }}"
                ),
            )
            .await;
        assert!(message(&response).contains("Only integers"), "{response:?}");
        assert!(calls.is_empty());
        let (response, calls) = fixture
            .run(
                "invalid transient argument precedes authorization",
                format!(
                    "mutation {{ createRootItem(input: {{ tenant: \"west\", code: 1, name: \"x\" }}, {proof}) {{ success }} }}"
                ),
            )
            .await;
        assert!(message(&response).contains("size limit"), "{response:?}");
        assert!(calls.is_empty());
        fixture
            .run(
                "invalid mutation key precedes authorization",
                "mutation { deleteRootItem(id: \"nope\") { success error } }",
            )
            .await;
        fixture
            .run(
                "denied mutation",
                format!("mutation {{ deleteRootItem(id: \"{ITEM}\") {{ success error }} }}"),
            )
            .await;
        fixture
            .run(
                "mutation assurance refusal",
                Request::new(format!(
                    "mutation {{ deleteRootItem(id: \"{ITEM}\") {{ success error }} }}"
                ))
                .data(subject(WRITE))
                .data(AssuranceRefuses),
            )
            .await;
        fixture
            .run(
                "hidden placeholder refuses",
                "mutation { gomRootPartWritesUnavailable }",
            )
            .await;
        fixture
            .run(
                "upsert and typename",
                "mutation { __typename upsertRootNote(input: { slug: \"one\", body: \"second\" }) { success rootNote { slug body } } }",
            )
            .await;

        // Selection handling: aliases, named and inline fragments, several
        // roots in one document and partial failure.
        fixture
            .run(
                "aliases and fragments",
                "query { __typename ...Parts ... on Query { one: rootPart(tenant: \"west\", number: 1) { __typename label } } none: rootPart(tenant: \"east\", number: 1) { label } rootNotes { edges { node { slug } } } } fragment Parts on Query { again: rootPart(number: 1, tenant: \"west\") { number } }",
            )
            .await;
        fixture
            .run(
                "one failing field leaves its siblings",
                "query { rootPart(tenant: \"west\", number: 1) { label } rootItems { edges { cursor } } bad: rootItem(id: \"x\") { id } }",
            )
            .await;
        fixture.run("unknown field", "{ rootMissing { id } }").await;
        fixture
            .run(
                "unknown argument",
                "{ rootParts(nope: 1) { edges { cursor } } }",
            )
            .await;
        fixture
            .run(
                "missing argument",
                "{ rootPart(tenant: \"west\") { label } }",
            )
            .await;

        // Federation: the representation is checked before any resolver, and
        // a key that does not parse matches no resolver.
        let entities = "query($r: [_Any!]!) { _entities(representations: $r) { ... on RootItem { id name } } }";
        for (name, representation) in [
            ("entity without typename", json!({ "id": ITEM })),
            (
                "entity of another type",
                json!({ "__typename": "Other", "id": ITEM }),
            ),
            (
                "entity with an unparsable key",
                json!({ "__typename": "RootItem", "id": "nope" }),
            ),
            (
                "entity with half a key",
                json!({ "__typename": "RootItem", "tenant": "west" }),
            ),
            (
                "entity by two keys",
                json!({ "__typename": "RootItem", "tenant": "west", "code": 7 }),
            ),
            (
                "entity by id",
                json!({ "__typename": "RootItem", "id": ITEM }),
            ),
            (
                "entity by foreign NodeId",
                json!({ "__typename": "RootItem", "NodeId": "bm9wZQ" }),
            ),
        ] {
            let variables = Variables::from_json(json!({ "r": [representation] }));
            let request = Request::new(entities).variables(variables);
            fixture.run(name, request.data(subject(READ))).await;
        }
        let variables =
            Variables::from_json(json!({ "r": [{ "__typename": "RootItem", "id": ITEM }] }));
        let (response, calls) = fixture
            .run("denied entity", Request::new(entities).variables(variables))
            .await;
        assert_eq!(code(&response), "UNAUTHENTICATED");
        assert!(calls.is_empty());

        assert_golden("root_object_dispatch_sqlite.txt", &fixture.transcript);
    }

    /// Without a registered `Database` the resolver still parses arguments
    /// and authorizes first. Without strict validation an unknown field
    /// reaches the roots, and each one passes it on.
    #[tokio::test]
    async fn missing_context_and_unvalidated_fields() {
        let calls = Calls::default();
        let schema = async_graphql::Schema::build(
            QueryRoot::default(),
            MutationRoot::default(),
            SubscriptionRoot::default(),
        )
        .validation_mode(async_graphql::ValidationMode::Fast)
        .finish();
        let mut fixture = Fixture {
            calls,
            schema,
            transcript: String::new(),
        };
        let point = format!("{{ rootItem(id: \"{ITEM}\") {{ id }} }}");
        let (response, _) = fixture
            .run(
                "no database, invalid argument",
                "{ rootItem(id: \"x\") { id } }",
            )
            .await;
        assert!(message(&response).contains("UUID"), "{response:?}");
        let (response, _) = fixture
            .run("no database, denied caller", point.as_str())
            .await;
        assert_eq!(code(&response), "UNAUTHENTICATED");
        let request = Request::new(&point).data(subject(READ));
        fixture.run("no database", request).await;
        fixture
            .run("no input validation", "{ rootNotes { edges { cursor } } }")
            .await;
        fixture
            .run("unknown field without validation", "{ rootMissing { id } }")
            .await;
        fixture
            .run(
                "missing argument without validation",
                "{ rootPart(tenant: \"west\") { label } }",
            )
            .await;
        assert_golden(
            "root_object_missing_context_sqlite.txt",
            &fixture.transcript,
        );
    }
}
