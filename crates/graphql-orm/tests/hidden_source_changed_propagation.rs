#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#[cfg(feature = "_mssql")]
#[path = "support/owned_mssql.rs"]
mod owned_mssql;
#[cfg(feature = "postgres")]
#[allow(dead_code)]
#[path = "support/owned_postgres.rs"]
mod owned_postgres;

macro_rules! entities {
    ($($propagation:tt)*) => {
        use graphql_orm::prelude::*;

        #[derive(
            GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
        )]
        #[cfg_attr(
            not(feature = "_mssql"),
            graphql_entity(table = "bound_groups", plural = "BoundGroups")
        )]
        #[cfg_attr(
            feature = "_mssql",
            graphql_entity(
                backend = "mssql",
                schema_policy = "external_writable",
                table = "bound_groups",
                plural = "BoundGroups"
            )
        )]
        struct BoundGroup {
            #[primary_key]
            #[graphql_orm(auto_generated = false)]
            #[filterable(type = "number")]
            #[sortable]
            id: i32,
            rank: i32,
        }
        impl graphql_orm::graphql::subscriptions::ChangedReplaySize for BoundGroup {
            fn replay_heap_bytes(&self) -> usize {
                0
            }
        }

        #[derive(
            GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
        )]
        #[cfg_attr(
            not(feature = "_mssql"),
            graphql_entity(
                table = "bound_parents",
                plural = "BoundParents",
                changed_started = true,
                changed_replay = true
            )
        )]
        #[cfg_attr(
            feature = "_mssql",
            graphql_entity(
                backend = "mssql",
                schema_policy = "external_writable",
                table = "bound_parents",
                plural = "BoundParents",
                changed_started = true,
                changed_replay = true
            )
        )]
        struct BoundParent {
            #[primary_key]
            #[graphql_orm(auto_generated = false)]
            #[filterable(type = "number")]
            #[sortable]
            id: i32,
            #[graphql_orm(read_policy = "audience")]
            tenant: String,
            active: i32,
            #[graphql(skip)]
            #[relation(
                target = "BoundGroup",
                from = "active",
                to = "id",
                propagate_change = "up",
                emit_fk = false
            )]
            group: Option<BoundGroup>,
        }

        #[derive(
            GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
        )]
        #[cfg_attr(
            not(feature = "_mssql"),
            graphql_entity(table = "bound_children", plural = "BoundChildren")
        )]
        #[cfg_attr(
            feature = "_mssql",
            graphql_entity(
                backend = "mssql",
                schema_policy = "external_writable",
                table = "bound_children",
                plural = "BoundChildren"
            )
        )]
        #[graphql_orm(operation_authorization(categories = ["subscription"], all_scopes = ["children.events"]))]
        struct BoundChild {
            #[primary_key]
            #[graphql_orm(auto_generated = false)]
            #[filterable(type = "number")]
            #[sortable]
            id: i32,
            parent_id: Option<i32>,
            kind: i32,
            label: String,
            #[graphql(skip)]
            #[graphql_orm(
                read = false,
                subscribe = false,
                read_policy = "key_access",
                filter = "repository"
            )]
            #[filterable(type = "string")]
            partition: String,
            #[graphql(skip)]
            #[graphql_orm(read = false, read_policy = "edge_access")]
            #[relation(target = "BoundParent", from = ["parent_id", "partition"], to = ["id", "tenant"],
                source_condition(field = "kind", equals = 1), target_condition(column = "active", equals = 1),
                emit_fk = false $($propagation)*)]
            parent: Option<BoundParent>,
            #[graphql(skip)]
            #[relation(
                target = "BoundGroup",
                from = "kind",
                to = "id",
                propagate_change = "up",
                emit_fk = false
            )]
            sibling: Option<BoundGroup>,
        }

        #[cfg(not(feature = "_mssql"))]
        schema_roots! { query_custom_ops: [], entities: [BoundChild, BoundParent, BoundGroup], client_metadata: true, }
        #[cfg(feature = "_mssql")]
        schema_roots! { backend: "mssql", query_custom_ops: [], entities: [BoundChild, BoundParent, BoundGroup], client_metadata: true, }
    };
}
entities!(, propagate_change = "up", hidden_source_key(from = "partition", to = "tenant"));
#[cfg(feature = "sqlite")]
mod baseline {
    entities!();
}

mod tests {
    use super::*;
    use graphql_orm::async_graphql::{Context, Request, Response};
    use graphql_orm::futures::{
        Stream, StreamExt,
        future::{BoxFuture, poll_fn},
    };
    use graphql_orm::graphql::subscriptions::SubscriptionEvent;
    use std::{
        any::Any,
        sync::{Arc, Mutex},
        task::Poll,
    };
    use tokio::time::{Duration, timeout};
    type Row = dyn Any + Send + Sync;
    type Decision<'a> = BoxFuture<'a, async_graphql::Result<bool>>;
    type Events = std::pin::Pin<Box<dyn Stream<Item = Response> + Send>>;

    #[derive(Clone, Default)]
    struct Policy(Arc<Mutex<&'static str>>);
    impl Policy {
        fn deny(&self, field: &'static str) {
            *self.0.lock().unwrap() = field;
        }
        fn allows(&self, what: &str) -> bool {
            *self.0.lock().unwrap() != what
        }
        fn field(&self, field: &str, policy: Option<&str>, row: Option<&Row>) -> bool {
            let expected = match field {
                "parent" => Some("edge_access"),
                "partition" => Some("key_access"),
                "tenant" => Some("audience"),
                _ => None,
            };
            assert_eq!(policy, expected);
            if matches!(field, "parent" | "partition") {
                assert!(row.is_some_and(|r| r.is::<BoundChild>()));
            }
            self.allows(field)
        }
    }

    impl EntityPolicy for Policy {
        fn can_access_entity<'a>(
            &'a self,
            _: Option<&'a Context<'_>>,
            _: &'a Database,
            entity: &'static str,
            _: Option<&'static str>,
            kind: EntityAccessKind,
            _: EntityAccessSurface,
        ) -> Decision<'a> {
            Box::pin(async move {
                Ok(kind != EntityAccessKind::Read || self.allows(&format!("read {entity}")))
            })
        }
    }
    impl RowPolicy for Policy {
        fn read_visibility<'a>(
            &'a self,
            _: Option<&'a Context<'_>>,
            _: &'a Database,
            entity: &'static str,
            _: Option<&'static str>,
            _: EntityAccessSurface,
        ) -> BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
            Box::pin(async move {
                let mode = *self.0.lock().unwrap();
                Ok(match (mode, entity) {
                    ("source sql", "BoundChild") => {
                        ReadVisibility::Prefilter(ReadPredicate::column::<
                            DefaultBackend,
                            BoundChild,
                        >(
                            "id", ReadPredicateOp::Eq, SqlValue::Int(-1)
                        )?)
                    }
                    ("target sql", "BoundParent") => {
                        ReadVisibility::Complete(ReadPredicate::column::<
                            DefaultBackend,
                            BoundParent,
                        >(
                            "id", ReadPredicateOp::Eq, SqlValue::Int(-1)
                        )?)
                    }
                    ("missing sql", "BoundChild") => ReadVisibility::Complete(
                        ReadPredicate::column::<DefaultBackend, BoundChild>(
                            "id",
                            ReadPredicateOp::Ne,
                            SqlValue::Int(-1),
                        )?,
                    ),
                    _ => ReadVisibility::CallbackOnly,
                })
            })
        }
        fn can_read_row<'a>(
            &'a self,
            ctx: Option<&'a Context<'_>>,
            _: &'a Database,
            entity: &'static str,
            _: Option<&'static str>,
            surface: EntityAccessSurface,
            row: &'a Row,
        ) -> Decision<'a> {
            Box::pin(async move {
                assert_eq!(ctx.is_some(), surface != EntityAccessSurface::Repository);
                Ok(self.allows(entity)
                    && !row
                        .downcast_ref::<BoundChild>()
                        .is_some_and(|child| child.label == "replacement"))
            })
        }
        fn can_write_row<'a>(
            &'a self,
            _: Option<&'a Context<'_>>,
            _: &'a Database,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessSurface,
            _: &'a Row,
        ) -> Decision<'a> {
            Box::pin(async { Ok(true) })
        }
        fn can_read_deleted_preimage<'a>(
            &'a self,
            _: Option<&'a Context<'_>>,
            _: &'a Database,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessSurface,
            row: &'a Row,
        ) -> Decision<'a> {
            Box::pin(async move {
                Ok(self.allows("preimage")
                    && row
                        .downcast_ref::<BoundChild>()
                        .is_some_and(|r| r.label.starts_with("private")))
            })
        }
        fn can_read_relation_transition<'a>(
            &'a self,
            _: Option<&'a Context<'_>>,
            _: &'a Database,
            _: EntityAccessSurface,
            transition: &'a RelationTransition,
            _: &'a Row,
            _: &'a Row,
        ) -> Decision<'a> {
            assert_eq!(transition.relation(), "sibling");
            Box::pin(async { Ok(true) })
        }
    }
    impl FieldPolicy for Policy {
        fn can_read_field<'a>(
            &'a self,
            ctx: &'a Context<'_>,
            _: &'a Database,
            _: &'static str,
            field: &'static str,
            key: Option<&'static str>,
            row: Option<&'a Row>,
        ) -> Decision<'a> {
            Box::pin(async move {
                if field == "parent" && ctx.auth_subject_opt().is_some_and(|s| s.id == "writer") {
                    return Ok(false);
                }
                // The first authorization checks provenance both before and
                // after loading the parent. Revoke after its last field check
                // so only the check after preparation can catch the change.
                if field == "partition" {
                    if !self.allows("revoke on release") {
                        self.deny("second check");
                    } else if !self.allows("second check") {
                        self.deny("partition");
                        return Ok(true);
                    }
                }
                Ok(self.field(field, key, row))
            })
        }
        fn can_read_repository_field<'a>(
            &'a self,
            _: Option<graphql_orm::graphql::auth::AccessContext<'a>>,
            _: &'a Database,
            _: &'static str,
            field: &'static str,
            key: Option<&'static str>,
            row: Option<&'a Row>,
        ) -> Decision<'a> {
            Box::pin(async move { Ok(self.field(field, key, row)) })
        }
        fn can_write_field<'a>(
            &'a self,
            _: &'a Context<'_>,
            _: &'a Database,
            _: &'static str,
            _: &'static str,
            _: Option<&'static str>,
            _: Option<&'a Row>,
            _: Option<&'a Row>,
        ) -> Decision<'a> {
            Box::pin(async { Ok(true) })
        }
    }

    async fn execute(db: &Database, sql: &str) {
        <DefaultBackend as WriteBackend>::execute_with_binds(db.pool(), sql, &[])
            .await
            .unwrap();
    }
    #[cfg(feature = "sqlite")]
    async fn setup() -> (Database, Policy) {
        setup_without("").await
    }
    #[cfg(feature = "sqlite")]
    async fn setup_without(missing: &str) -> (Database, Policy) {
        let db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
        prepare(db, missing).await
    }
    async fn prepare(db: Database, missing: &str) -> (Database, Policy) {
        let mut db = db.with_subscription_authority_recheck_interval(Duration::from_secs(1));
        execute(
            &db,
            "CREATE TABLE bound_parents(id INTEGER PRIMARY KEY,tenant VARCHAR(64),active INTEGER)",
        )
        .await;
        execute(
            &db,
            "CREATE TABLE bound_children(id INTEGER PRIMARY KEY, parent_id INTEGER,
             kind INTEGER, label VARCHAR(256), \"partition\" VARCHAR(64))",
        )
        .await;
        execute(
            &db,
            "INSERT INTO bound_parents VALUES (1,'north',1),(2,'south',1),(3,'north',0)",
        )
        .await;
        execute(
            &db,
            "CREATE TABLE bound_groups(id INTEGER PRIMARY KEY, rank INTEGER)",
        )
        .await;
        execute(&db, "INSERT INTO bound_groups VALUES (1,1),(2,2)").await;
        let policy = Policy::default();
        if missing != "entity" {
            db.set_entity_policy(policy.clone());
        }
        if missing != "row" {
            db.set_row_policy(policy.clone());
        }
        if missing != "field" {
            db.set_field_policy(policy.clone());
        }
        (db, policy)
    }
    fn child(id: i32) -> CreateBoundChildInput {
        CreateBoundChildInput {
            id,
            parent_id: Some(1),
            partition: "north".into(),
            kind: 1,
            label: "private label".into(),
        }
    }
    async fn subscribe(db: &Database, after: Option<&str>) -> Events {
        let args = after.map_or(String::new(), |cursor| format!("(after: \"{cursor}\")"));
        let query = format!(
            "subscription {{ boundParentChanged{args} {{ cursor started id action sourceEntity sourceId path boundParent {{ id }} }} }}"
        );
        let mut reader = AuthSubject::new("reader");
        reader.scopes.push("children.events".into());
        let mut events: Events = Box::pin(
            schema_builder(db.clone())
                .finish()
                .execute_stream(Request::new(query).data(reader)),
        );
        if after.is_none() {
            poll_fn(|cx| match events.poll_next_unpin(cx) {
                Poll::Pending => Poll::Ready(()),
                v => panic!("unexpected event {v:?}"),
            })
            .await;
        }
        events
    }
    async fn next(events: &mut Events) -> serde_json::Value {
        let response = timeout(Duration::from_secs(3), events.next())
            .await
            .unwrap()
            .unwrap();
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        let json = response.data.into_json().unwrap();
        for secret in ["partition", "private", "north"] {
            assert!(!json.to_string().contains(secret));
        }
        json["boundParentChanged"].clone()
    }
    async fn silent(events: &mut Events) {
        let item = timeout(Duration::from_millis(80), events.next()).await;
        assert!(item.is_err(), "{item:?}");
    }

    #[tokio::test]
    #[cfg_attr(
        not(feature = "sqlite"),
        ignore = "requires a test-owned database container"
    )]
    async fn full_tuple_and_deleted_preimage_survive_replay_and_key_reuse() {
        #[cfg(feature = "sqlite")]
        let db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
        #[cfg(feature = "postgres")]
        let db = Database::new(
            owned_postgres::OwnedPostgres::pool("hidden-changed", 4)
                .await
                .unwrap(),
        );
        #[cfg(feature = "_mssql")]
        let mut owner = owned_mssql::OwnedSqlServer::start().await.unwrap();
        #[cfg(feature = "_mssql")]
        let db = {
            let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(
                &owner.connection_string,
            )
            .await
            .unwrap();
            Database::builder(pool)
                .schema_policy(SchemaPolicy::ExternalWritable)
                .build()
        };
        let (db, policy) = prepare(db, "").await;
        exercise_delete_and_replay(db, policy).await;
        #[cfg(feature = "_mssql")]
        owner.cleanup().unwrap();
    }

    async fn exercise_delete_and_replay(db: Database, policy: Policy) {
        let mut observer = db
            .ensure_event_sender::<BoundChildChangedEvent>()
            .subscribe();
        let mut witness = db
            .ensure_event_sender::<SubscriptionEvent<BoundChildChangedEvent>>()
            .subscribe();
        let mut events = subscribe(&db, None).await;
        BoundChild::insert(&db, child(10)).await.unwrap();
        let created = next(&mut events).await;
        assert_eq!(created["action"], "CREATED");
        assert_eq!(created["sourceId"], "10");
        assert_eq!(created["path"], serde_json::json!(["parent"]));
        let rows = EntityQuery::<BoundChild>::new()
            .filter(&BoundChildWhereInput {
                partition: Some(StringFilter {
                    eq: Some("north".to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .fetch_all(&db)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        BoundChild::update_by_id(
            &db,
            &10,
            UpdateBoundChildInput {
                parent_id: Some(Some(2)),
                partition: Some("south".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let updated = next(&mut events).await;
        assert_eq!(updated["action"], "UPDATED");
        assert_eq!(updated["id"], 2);
        silent(&mut events).await;
        let cursor = updated["cursor"].as_str().unwrap();
        BoundChild::delete_by_id(&db, &10).await.unwrap();
        execute(
            &db,
            "INSERT INTO bound_children VALUES (10,1,1,'replacement','north')",
        )
        .await;
        for _ in 0..3 {
            let direct = observer.try_recv().unwrap();
            assert!(direct.entity.is_none());
            assert!(
                !serde_json::to_string(&direct)
                    .unwrap()
                    .contains("partition")
            );
            assert!(witness.try_recv().unwrap().event.entity.is_none());
        }
        for mut stream in [events, subscribe(&db, Some(cursor)).await] {
            let deleted = next(&mut stream).await;
            assert_eq!(deleted["action"], "DELETED");
            assert_eq!(deleted["boundParent"]["id"], 2);
            assert!(deleted["sourceId"].is_null() && deleted["sourceEntity"].is_null());
        }
        for revoked in [
            "missing sql",
            "preimage",
            "partition",
            "BoundChild",
            "BoundParent",
            "parent",
            "tenant",
        ] {
            policy.deny(revoked);
            assert_eq!(
                next(&mut subscribe(&db, Some(cursor)).await).await["started"],
                true,
                "{revoked}"
            );
        }
        policy.deny("");
        execute(&db, "UPDATE bound_parents SET tenant='north' WHERE id=2").await;
        assert_eq!(
            next(&mut subscribe(&db, Some(cursor)).await).await["started"],
            true
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn admission_before_observers_and_again_after_commit() {
        let (db, policy) = setup().await;
        let mut events = subscribe(&db, None).await;
        let mut observer = db
            .ensure_event_sender::<BoundParentChangedEvent>()
            .subscribe();
        let mut witness = db
            .ensure_event_sender::<SubscriptionEvent<BoundParentChangedEvent>>()
            .subscribe();
        for (i, revoked) in [
            "source sql",
            "target sql",
            "BoundParent",
            "BoundChild",
            "read BoundChild",
            "read BoundParent",
            "parentId",
            "partition",
            "tenant",
            "parent",
            "kind",
            "active",
            "id",
        ]
        .into_iter()
        .enumerate()
        {
            policy.deny(revoked);
            BoundChild::insert(&db, child(i as i32)).await.unwrap();
            assert!(observer.is_empty() && witness.is_empty(), "{revoked}");
            policy.deny("");
            BoundChild::insert(&db, child(100 + i as i32))
                .await
                .unwrap();
            assert_eq!(observer.try_recv().unwrap().id, 1);
            let event = witness.try_recv().unwrap();
            assert_eq!(event.keys.len(), 1);
            assert!(!format!("{event:?}").contains("north"));
            policy.deny(revoked);
            silent(&mut events).await;
        }
        policy.deny("");
        for (id, parent_id, kind) in [
            (51, None, 1),
            (52, Some(2), 1),
            (53, Some(3), 1),
            (54, Some(1), 0),
        ] {
            BoundChild::insert(
                &db,
                CreateBoundChildInput {
                    parent_id,
                    kind,
                    ..child(id)
                },
            )
            .await
            .unwrap();
        }
        assert!(observer.is_empty() && witness.is_empty());
        BoundChild::insert(&db, child(60)).await.unwrap();
        execute(
            &db,
            "UPDATE bound_children SET partition='south' WHERE id=60",
        )
        .await;
        silent(&mut events).await;
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn missing_read_providers_never_authorize_an_edge() {
        for missing in ["entity", "row", "field"] {
            let (db, _) = setup_without(missing).await;
            let mut events = db
                .ensure_event_sender::<BoundParentChangedEvent>()
                .subscribe();
            BoundChild::insert(&db, child(1)).await.unwrap();
            BoundChild::delete_by_id(&db, &1).await.unwrap();
            assert!(events.try_recv().is_err(), "{missing}");
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn no_delete_without_explicit_bounded_private_authority() {
        let (db, policy) = setup().await;
        let mut raw = db
            .ensure_event_sender::<BoundParentChangedEvent>()
            .subscribe();
        let mut witnesses = db
            .ensure_event_sender::<SubscriptionEvent<BoundParentChangedEvent>>()
            .subscribe();
        for (id, denial) in [
            (1, "preimage"),
            (2, "parent"),
            (3, "BoundChild"),
            (4, "BoundParent"),
            (5, "tenant"),
            (6, ""),
            (7, "missing sql"),
        ] {
            execute(
                &db,
                &format!(
                    "INSERT INTO bound_children VALUES ({id},1,1,'private'||zeroblob({}), 'north')",
                    if id == 6 { 70000 } else { 0 }
                ),
            )
            .await;
            policy.deny(denial);
            assert!(BoundChild::delete_by_id(&db, &id).await.unwrap());
            assert!(raw.is_empty() && witnesses.is_empty(), "{denial}");
        }
        policy.deny("");
        let mut direct = db
            .ensure_event_sender::<BoundChildChangedEvent>()
            .subscribe();
        let result: Result<(), TransactionError> = db
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.insert::<BoundChild>(child(10)).await?;
                    tx.delete_by_id::<BoundChild>(&10).await?;
                    tx.emit_queued_events();
                    Err(OrmPublicError::forbidden())
                })
            })
            .await;
        assert!(result.is_err());
        assert!(direct.try_recv().is_err());
        assert!(raw.is_empty() && witnesses.is_empty());
        assert!(raw.try_recv().is_err() && witnesses.try_recv().is_err());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn revocation_after_the_first_proof_suppresses_the_prepared_payload() {
        let (db, policy) = setup().await;
        let mut events = subscribe(&db, None).await;
        BoundChild::insert(&db, child(10)).await.unwrap();
        let checkpoint = next(&mut events).await;
        BoundChild::delete_by_id(&db, &10).await.unwrap();
        policy.deny("revoke on release");
        silent(&mut events).await;
        assert!(!policy.allows("partition"));
        policy.deny("revoke on release");
        let mut resumed = subscribe(&db, checkpoint["cursor"].as_str()).await;
        assert_eq!(next(&mut resumed).await["started"], true);
        assert!(!policy.allows("partition"));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn replay_charges_the_private_heap_even_if_only_the_parent_opts_into_replay() {
        let (db, _) = setup().await;
        let mut events = subscribe(&db, None).await;
        BoundChild::insert(&db, child(10)).await.unwrap();
        let checkpoint = next(&mut events).await;
        // Fewer than 128 events, but over the 2 MiB retention budget.
        for id in 20..55 {
            execute(&db, &format!(
                "INSERT INTO bound_children VALUES ({id},1,1,'private'||zeroblob(62000), 'north')"
            )).await;
            BoundChild::delete_by_id(&db, &id).await.unwrap();
            assert_eq!(next(&mut events).await["action"], "DELETED");
        }
        let mut resumed = subscribe(&db, checkpoint["cursor"].as_str()).await;
        let response = timeout(Duration::from_secs(3), resumed.next())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response.errors.len(), 1, "{response:?}");
        assert_eq!(
            response.errors[0]
                .extensions
                .as_ref()
                .and_then(|ext| ext.get("code")),
            Some(&async_graphql::Value::from("SUBSCRIPTION_REPLAY_RESET"))
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn graphql_enqueue_uses_writer_context_and_subscriber_needs_both_operations() {
        let (db, _) = setup().await;
        let schema = schema_builder(db.clone()).finish();
        let mut denied: Events = Box::pin(
            schema.execute_stream(
                Request::new("subscription { boundParentChanged { id } }")
                    .data(AuthSubject::new("no-child-scope")),
            ),
        );
        let mut raw = db
            .ensure_event_sender::<BoundParentChangedEvent>()
            .subscribe();
        let mut allowed = subscribe(&db, None).await;
        silent(&mut denied).await;
        BoundChild::insert(&db, child(80)).await.unwrap();
        assert_eq!(next(&mut allowed).await["id"], 1);
        assert!(raw.try_recv().is_ok());
        silent(&mut denied).await;
        for (actor, expected) in [("writer", false), ("other", true)] {
            let mutation = format!(
                r#"mutation {{ updateBoundChild(id: 80,input: {{label: "{actor}"}}) {{success error}} }}"#
            );
            let response = schema
                .execute(Request::new(mutation).data(AuthSubject::new(actor)))
                .await;
            assert!(response.errors.is_empty(), "{response:?}");
            assert_eq!(
                response.data.into_json().unwrap()["updateBoundChild"]["success"],
                true
            );
            assert_eq!(raw.try_recv().is_ok(), expected);
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn hidden_hop_is_rechecked_for_ancestors_and_ordinary_moves_still_work() {
        let (db, policy) = setup().await;
        let schema = schema_builder(db.clone()).finish();
        let mut reader = AuthSubject::new("reader");
        reader.scopes.push("children.events".into());
        let mut groups: Events = Box::pin(schema.execute_stream(
            Request::new("subscription { boundGroupChanged { id path sourceId } }").data(reader),
        ));
        silent(&mut groups).await;
        BoundChild::insert(&db, child(41)).await.unwrap();
        policy.deny("partition");
        async fn receive(events: &mut Events) -> serde_json::Value {
            let response = timeout(Duration::from_secs(3), events.next())
                .await
                .unwrap()
                .unwrap();
            assert!(response.errors.is_empty(), "{response:?}");
            response.data.into_json().unwrap()["boundGroupChanged"].clone()
        }
        assert_eq!(
            receive(&mut groups).await["path"],
            serde_json::json!(["sibling"])
        );
        silent(&mut groups).await;
        policy.deny("");
        BoundChild::update_by_id(
            &db,
            &41,
            UpdateBoundChildInput {
                kind: Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut ids = vec![];
        for _ in 0..2 {
            let event = receive(&mut groups).await;
            assert_eq!(event["path"], serde_json::json!(["sibling"]));
            ids.push(event["id"].as_i64().unwrap());
        }
        ids.sort();
        assert_eq!(ids, [1, 2]);
        execute(&db, "UPDATE bound_children SET kind=1 WHERE id=41").await;
        BoundChild::delete_by_id(&db, &41).await.unwrap();
        let mut nested = false;
        for _ in 0..2 {
            let event = receive(&mut groups).await;
            assert!(event["sourceId"].is_null());
            nested |= event["path"] == serde_json::json!(["parent", "group"]);
        }
        assert!(nested);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn public_contract_is_unchanged_and_catalogues_omit_the_source_key() {
        let (db, _) = setup().await;
        let sdl = schema_builder(db.clone()).finish().sdl();
        assert_eq!(sdl, baseline::schema_builder(db).finish().sdl());
        for text in [
            sdl,
            serde_json::to_string(graphql_orm_semantic_catalog()).unwrap(),
            serde_json::to_string(graphql_orm_resolver_catalog().unwrap()).unwrap(),
            serde_json::to_string(graphql_orm_client_metadata()).unwrap(),
            format!("{:?}", graphql_orm_operation_catalog()),
        ] {
            assert!(!text.to_lowercase().contains("partition"), "{text}");
        }
        for operation in graphql_orm_operation_catalog().operations() {
            assert!(
                !operation
                    .generated()
                    .schema_signature()
                    .contains("partition")
            );
        }
    }
}
