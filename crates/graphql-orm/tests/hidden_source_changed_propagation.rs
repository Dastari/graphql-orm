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
            #[cfg(feature = "sqlite")]
            #[graphql(skip)]
            #[relation(target = "BoundChild", from = "id", to = "kind", multiple, nested_create, emit_fk = false)]
            children: Vec<BoundChild>,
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
            #[filterable(type = "number")]
            #[subscription_filterable]
            group_id: i32,
            #[graphql(skip)]
            #[relation(
                target = "BoundGroup",
                from = "group_id",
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
            graphql_entity(table = "bound_children", plural = "BoundChildren", nested_create_keys = ["kind"])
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
            if field == "groupId"
                && !self.allows("alternate")
                && let Some(parent) = row.and_then(|value| value.downcast_ref::<BoundParent>())
            {
                assert_eq!(
                    parent.group_id, 1,
                    "selection and Where require the admitted image"
                );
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
                    ("alternate", "BoundParent") => ReadVisibility::Unrestricted,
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
        fn relation_read_predicate<'a>(
            &'a self,
            _: graphql_orm::graphql::auth::PolicyAuthority<'a>,
            _: Option<&'a Context<'_>>,
            _: &'a Database,
            scope: graphql_orm::graphql::orm::RelationReadScope,
        ) -> BoxFuture<'a, async_graphql::Result<Option<ReadPredicate>>> {
            Box::pin(async move {
                if scope.target_entity() == "BoundParent" && !self.allows("relation sql") {
                    return Ok(Some(ReadPredicate::column::<DefaultBackend, BoundParent>(
                        "id",
                        ReadPredicateOp::Eq,
                        SqlValue::Int(-1),
                    )?));
                }
                Ok(None)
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
                    && (self.allows("alternate")
                        || !row
                            .downcast_ref::<BoundParent>()
                            .is_some_and(|p| p.group_id == 2))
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
                #[cfg(feature = "sqlite")]
                if row.is::<stored::BoolChild>()
                    || row.is::<stored::FloatChild>()
                    || row.is::<stored::UnsignedChild>()
                    || row.is::<other_deletes::BoundPart>()
                    || row.is::<other_deletes::BoundLog>()
                {
                    return Ok(true);
                }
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
            access: Option<graphql_orm::graphql::auth::AccessContext<'a>>,
            _: &'a Database,
            _: &'static str,
            field: &'static str,
            key: Option<&'static str>,
            row: Option<&'a Row>,
        ) -> Decision<'a> {
            Box::pin(async move {
                if field == "parent"
                    && access
                        .and_then(|a| a.system())
                        .is_some_and(|s| s.name == "denied")
                {
                    return Ok(false);
                }
                Ok(self.field(field, key, row))
            })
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
            "CREATE TABLE bound_parents(id INTEGER PRIMARY KEY,tenant VARCHAR(64),active INTEGER, group_id INTEGER)",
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
            "INSERT INTO bound_parents VALUES (1,'north',1,1),(2,'south',1,1),(3,'north',0,1)",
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
        subscribe_parent(db, after, None).await
    }
    async fn subscribe_parent(db: &Database, after: Option<&str>, group: Option<i32>) -> Events {
        let cursor = after.map_or(String::new(), |c| format!("after: \"{c}\""));
        let filter = group.map_or(String::new(), |g| {
            format!("where: {{groupId: {{eq: {g}}}}}")
        });
        let args = if cursor.is_empty() && filter.is_empty() {
            String::new()
        } else {
            format!("({cursor} {filter})")
        };
        let query = format!(
            "subscription {{ boundParentChanged{args} {{ cursor started id action sourceEntity sourceId path boundParent {{ id groupId }} }} }}"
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
            "relation sql",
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

    #[cfg(feature = "sqlite")]
    impl SetDeleteEntity for BoundChild {}

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn set_delete_requires_the_revalidated_image() {
        let (mut db, _) = setup().await;
        db.set_mutation_hook(ChangeBeforeDelete);
        let mut raw = db
            .ensure_event_sender::<BoundParentChangedEvent>()
            .subscribe();
        for id in [10, 12] {
            BoundChild::insert(&db, child(id)).await.unwrap();
            assert_eq!(raw.try_recv().unwrap().action, ChangeAction::Created);
            let result = db
                .transaction(TransactionMode::StateMachine, |tx| {
                    Box::pin(async move {
                        tx.delete_keys_set_bounded::<BoundChild>(&[id], MutationLimit::new(1)?)
                            .await
                            .map_err(OrmPublicError::from)
                    })
                })
                .await;
            if id == 10 {
                assert!(result.is_err());
                assert!(raw.is_empty());
            } else {
                assert_eq!(
                    result.unwrap(),
                    BoundedMutationOutcome::Applied { affected: 1 }
                );
                assert_eq!(raw.try_recv().unwrap().action, ChangeAction::Deleted);
            }
        }
    }

    #[cfg(feature = "sqlite")]
    struct ChangeBeforeDelete;
    #[cfg(feature = "sqlite")]
    impl MutationHook for ChangeBeforeDelete {
        fn on_mutation<'a>(
            &'a self,
            _: Option<&'a Context<'_>>,
            tx: &'a mut MutationContext<'_>,
            event: &'a MutationEvent,
        ) -> BoxFuture<'a, async_graphql::Result<()>> {
            Box::pin(async move {
                if event.entity_name == "BoundChild"
                    && event.phase == MutationPhase::Before
                    && event.action == ChangeAction::Deleted
                    && event.id == "10"
                {
                    tx.execute("UPDATE bound_children SET label='denied' WHERE id=10", &[])
                        .await?;
                    tx.execute(
                        "UPDATE bound_children SET parent_id=2, partition='south' WHERE id=11",
                        &[],
                    )
                    .await?;
                }
                Ok(())
            })
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn delete_proof_uses_post_hook_policy_fields_and_bulk_tuple() {
        for op in ["single", "graphql", "bulk", "graphql_bulk", "replace"] {
            let (mut db, _) = setup().await;
            db.set_mutation_hook(ChangeBeforeDelete);
            let mut live = subscribe(&db, None).await;
            BoundChild::insert(&db, child(10)).await.unwrap();
            let mut checkpoint = next(&mut live).await;
            let bulk = matches!(op, "bulk" | "graphql_bulk" | "replace");
            if bulk {
                BoundChild::insert(&db, child(11)).await.unwrap();
                checkpoint = next(&mut live).await;
            }
            let mut raw = db
                .ensure_event_sender::<BoundParentChangedEvent>()
                .subscribe();
            match op {
                "single" => assert!(BoundChild::delete_by_id(&db, &10).await.unwrap()),
                "bulk" => assert_eq!(BoundChild::delete_all(&db).await.unwrap(), 2),
                "replace" => assert!(BoundChild::replace_all(&db, []).await.unwrap().is_empty()),
                _ => {
                    let call = if bulk {
                        "deleteBoundChildren(where: {id: {gte: 10}})"
                    } else {
                        "deleteBoundChild(id: 10)"
                    };
                    write(&db, call, "other").await;
                }
            }
            let mut replay = subscribe(&db, checkpoint["cursor"].as_str()).await;
            if bulk {
                assert_eq!(raw.try_recv().unwrap().id, 2, "{op}");
                for stream in [&mut live, &mut replay] {
                    let event = next(stream).await;
                    assert_eq!(event["id"], 2, "{op}");
                    assert_eq!(event["action"], "DELETED");
                }
            }
            assert!(raw.is_empty(), "{op}");
            silent(&mut live).await;
            assert_eq!(next(&mut replay).await["started"], true);
        }
    }

    #[cfg(feature = "sqlite")]
    async fn write(db: &Database, call: &str, actor: &str) {
        let mutation = format!("mutation {{ {call} {{ success error }} }}");
        let response = schema_builder(db.clone())
            .finish()
            .execute(Request::new(mutation).data(AuthSubject::new(actor)))
            .await;
        assert!(response.errors.is_empty(), "{response:?}");
        let data = response.data.into_json().unwrap();
        assert_eq!(
            data[call.split('(').next().unwrap()]["success"],
            true,
            "{data}"
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn ambiguous_hidden_parent_leaves_the_last_slot_for_a_sibling() {
        use graphql_orm::graphql::subscriptions::MAX_SUBSCRIPTION_PROPAGATION_EVENTS;

        let (db, _) = setup().await;
        execute(&db, "ALTER TABLE bound_parents RENAME TO stored_parents").await;
        execute(
            &db,
            "CREATE VIEW bound_parents AS SELECT * FROM stored_parents
            UNION ALL SELECT * FROM stored_parents WHERE id = 1",
        )
        .await;
        let parents = db
            .ensure_event_sender::<BoundParentChangedEvent>()
            .subscribe();
        let mut groups = db
            .ensure_event_sender::<BoundGroupChangedEvent>()
            .subscribe();
        db.transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.execute(
                    "INSERT INTO bound_children VALUES (10,1,1,'saved','north')",
                    &[],
                )
                .await?;
                let row = BoundChild {
                    id: 10,
                    parent_id: Some(1),
                    kind: 1,
                    label: "saved".into(),
                    partition: "north".into(),
                    parent: None,
                    sibling: None,
                };
                // Enter the generated traversal with a single event left.
                let mut visited = (1..MAX_SUBSCRIPTION_PROPAGATION_EVENTS)
                    .map(|i| i.to_string())
                    .collect();
                BoundChild::__gom_propagate_changed_event(
                    tx,
                    ChangeAction::Created,
                    &row,
                    None,
                    "BoundChild",
                    "10",
                    Vec::new(),
                    &mut visited,
                    &[],
                    false,
                    None,
                )
                .await?;
                Ok(())
            })
        })
        .await
        .unwrap();
        assert!(parents.is_empty());
        assert_eq!(groups.try_recv().unwrap().id, 1);
        assert!(groups.is_empty());
        assert!(BoundChild::find_by_id(&db, &10).await.unwrap().is_some());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn stored_parent_image_is_admitted_for_live_and_replay() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let reads = Arc::new(AtomicUsize::new(0));
        let counter = reads.clone();
        let options = graphql_orm::sqlx::sqlite::SqliteConnectOptions::new()
            .in_memory(true)
            .collation("image", move |_, _| {
                // Only the second read sees the denied group. A PK-only
                // payload read used to fall between two successful proofs.
                if counter.fetch_add(1, Ordering::SeqCst) % 3 == 1 {
                    std::cmp::Ordering::Equal
                } else {
                    std::cmp::Ordering::Less
                }
            });
        let pool = graphql_orm::sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        let (db, policy) = prepare(Database::new(pool), "").await;
        execute(&db, "UPDATE bound_parents SET group_id=2 WHERE id=1").await;
        let mut live = subscribe(&db, None).await;
        let mut filtered = subscribe_parent(&db, None, Some(2)).await;
        BoundChild::insert(&db, child(10)).await.unwrap();
        let checkpoint = next(&mut live).await;
        let filtered_checkpoint = next(&mut filtered).await;
        BoundChild::insert(&db, child(11)).await.unwrap();
        execute(&db, "ALTER TABLE bound_parents RENAME TO stored_parents").await;
        execute(&db, "CREATE VIEW bound_parents AS SELECT id, tenant, active,
            CASE WHEN tenant COLLATE image = 'denied' THEN 2 ELSE 1 END AS group_id FROM stored_parents").await;
        policy.deny("alternate");
        let mut replay = subscribe(&db, checkpoint["cursor"].as_str()).await;
        let mut filtered_replay =
            subscribe_parent(&db, filtered_checkpoint["cursor"].as_str(), Some(2)).await;
        for stream in [&mut live, &mut replay] {
            reads.store(0, Ordering::SeqCst);
            let event = next(stream).await;
            assert_eq!(event["boundParent"]["groupId"], 1);
            assert!(reads.load(Ordering::SeqCst) >= 2);
        }
        reads.store(0, Ordering::SeqCst);
        silent(&mut filtered).await;
        reads.store(0, Ordering::SeqCst);
        assert_eq!(next(&mut filtered_replay).await["started"], true);
    }

    #[cfg(feature = "sqlite")]
    mod stored {
        use super::*;
        use uuid::Uuid;

        #[derive(
            GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
        )]
        #[graphql_entity(
            table = "stored_targets",
            plural = "StoredTargets",
            changed_started = true,
            changed_replay = true
        )]
        struct StoredTarget {
            #[primary_key]
            #[graphql_orm(auto_generated = false)]
            #[sortable]
            id: i32,
            code: Uuid,
        }

        macro_rules! source {
            ($name:ident, $table:literal, $plural:literal, $ty:ident, $expected:literal) => {
                #[derive(
                    GraphQLEntity,
                    GraphQLOperations,
                    Clone,
                    Debug,
                    serde::Serialize,
                    serde::Deserialize,
                )]
                #[graphql_entity(table = $table, plural = $plural)]
                pub(super) struct $name {
                    #[primary_key]
                    #[graphql_orm(auto_generated = false)]
                    #[sortable]
                    id: i32,
                    flag: $ty,
                    #[graphql(skip)]
                    #[graphql_orm(read = false, subscribe = false)]
                    owner: Uuid,
                    #[graphql(skip)]
                    #[graphql_orm(read = false)]
                    #[relation(
                                        target = "StoredTarget", from = "owner", to = "code",
                                        source_condition(field = "flag", equals = $expected),
                                        emit_fk = false, propagate_change = "up",
                                        hidden_source_key(from = "owner", to = "code")
                                    )]
                    account: Option<StoredTarget>,
                }
                impl SetDeleteEntity for $name {}
            };
        }
        source!(BoolChild, "bool_children", "BoolChildren", bool, true);
        source!(FloatChild, "float_children", "FloatChildren", f32, 1.0);

        #[derive(
            GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
        )]
        #[graphql_entity(table = "unsigned_children", plural = "UnsignedChildren")]
        pub(super) struct UnsignedChild {
            #[primary_key]
            #[graphql_orm(auto_generated = false)]
            #[sortable]
            id: i32,
            flag: u64,
            #[graphql(skip)]
            #[graphql_orm(read = false, subscribe = false)]
            owner: u64,
            #[graphql(skip)]
            #[graphql_orm(read = false, subscribe = false)]
            alternate: Option<u64>,
            #[graphql(skip)]
            #[graphql_orm(read = false)]
            #[relation(
                target = "StoredTarget",
                from = "owner",
                to = "id",
                source_condition(field = "flag", equals = 1),
                emit_fk = false,
                propagate_change = "up",
                hidden_source_key(from = "owner", to = "id")
            )]
            account: Option<StoredTarget>,
            #[graphql(skip)]
            #[graphql_orm(read = false)]
            #[relation(
                target = "StoredTarget",
                from = "alternate",
                to = "id",
                emit_fk = false,
                propagate_change = "up",
                hidden_source_key(from = "alternate", to = "id")
            )]
            backup: Option<StoredTarget>,
        }

        schema_roots! { query_custom_ops: [], entities: [StoredTarget, BoolChild, FloatChild, UnsignedChild] }

        #[tokio::test]
        async fn unsigned_delete_checks_both_hidden_edges_before_propagating() {
            let (db, _) = setup().await;
            execute(
                &db,
                "CREATE TABLE stored_targets(id INTEGER PRIMARY KEY, code TEXT)",
            )
            .await;
            execute(
                &db,
                "INSERT INTO stored_targets VALUES
                (1,'aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa'),
                (2,'bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb')",
            )
            .await;
            execute(
                &db,
                "CREATE TABLE unsigned_children(id INTEGER PRIMARY KEY,
                flag INTEGER, owner INTEGER, alternate INTEGER)",
            )
            .await;
            execute(
                &db,
                "INSERT INTO unsigned_children VALUES(1,1,1,NULL),(2,0,1,2),(3,1,1,2)",
            )
            .await;
            let mut observed = db
                .ensure_event_sender::<StoredTargetChangedEvent>()
                .subscribe();
            for (id, expected) in [(1, vec![1]), (2, vec![2]), (3, vec![1, 2])] {
                assert!(UnsignedChild::delete_by_id(&db, &id).await.unwrap());
                let mut parents = Vec::new();
                while let Ok(event) = observed.try_recv() {
                    parents.push(event.id);
                }
                parents.sort_unstable();
                assert_eq!(parents, expected);
            }
        }

        #[tokio::test]
        async fn unsigned_delete_rejects_overflow_instead_of_matching_a_negative_cell() {
            use graphql_orm::graphql::orm::FromSqlRow;

            let (db, _) = setup().await;
            // SQLite cannot store u64::MAX as INTEGER. A wrapping cast would
            // wrongly certify it against a stored -1.
            let stored =
                graphql_orm::sqlx::query("SELECT 1 AS id, 1 AS flag, 1 AS owner, -1 AS alternate")
                    .fetch_one(db.pool())
                    .await
                    .unwrap();
            let child = UnsignedChild {
                id: 1,
                flag: 1,
                owner: 1,
                alternate: Some(u64::MAX),
                account: None,
                backup: None,
            };
            assert!(!child.__gom_delete_storage_matches(&stored));
        }

        async fn stream(db: &Database, after: Option<&str>) -> Events {
            let args = after.map_or(String::new(), |c| format!("(after: \"{c}\")"));
            let query = format!(
                "subscription {{ storedTargetChanged{args} {{ cursor started id action }} }}"
            );
            let mut events: Events = Box::pin(
                schema_builder(db.clone())
                    .finish()
                    .execute_stream(Request::new(query).data(AuthSubject::new("reader"))),
            );
            if after.is_none() {
                silent(&mut events).await;
            }
            events
        }
        async fn take(events: &mut Events) -> serde_json::Value {
            let response = timeout(Duration::from_secs(3), events.next())
                .await
                .unwrap()
                .unwrap();
            assert!(response.errors.is_empty(), "{:?}", response.errors);
            response.data.into_json().unwrap()["storedTargetChanged"].clone()
        }

        #[tokio::test]
        async fn stored_delete_comparisons_survive_decoding() {
            let (db, _) = setup().await;
            let code = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
            execute(
                &db,
                "CREATE TABLE stored_targets(id INTEGER PRIMARY KEY, code TEXT)",
            )
            .await;
            execute(
                &db,
                &format!("INSERT INTO stored_targets VALUES(1,'{code}')"),
            )
            .await;
            for (table, ty, valid, invalid) in [
                ("bool_children", "INTEGER", "1", "2"),
                ("float_children", "REAL", "1.0", "1.00000001"),
            ] {
                execute(
                    &db,
                    &format!("CREATE TABLE {table}(id INTEGER PRIMARY KEY, flag {ty}, owner TEXT)"),
                )
                .await;
                execute(&db, &format!("INSERT INTO {table} VALUES(1,{valid},'{code}'),(2,{invalid},'{code}'),(3,{valid},'{}'),(4,{valid},'{code}')",code.to_uppercase())).await;
            }
            let mut live = stream(&db, None).await;
            assert!(BoolChild::delete_by_id(&db, &1).await.unwrap());
            let checkpoint = take(&mut live).await;
            let mut observer = db
                .ensure_event_sender::<StoredTargetChangedEvent>()
                .subscribe();
            for id in [2, 3] {
                assert!(BoolChild::delete_by_id(&db, &id).await.unwrap());
                db.transaction(TransactionMode::StateMachine, |tx| {
                    Box::pin(async move {
                        tx.delete_keys_set_bounded::<FloatChild>(&[id], MutationLimit::new(1)?)
                            .await
                            .map_err(OrmPublicError::from)
                    })
                })
                .await
                .unwrap();
            }
            assert!(observer.is_empty(), "unexpected events: {}", observer.len());
            silent(&mut live).await;
            assert!(FloatChild::delete_by_id(&db, &4).await.unwrap());
            assert_eq!(observer.try_recv().unwrap().id, 1);
            assert_eq!(take(&mut live).await["action"], "DELETED");
            let mut replay = stream(&db, checkpoint["cursor"].as_str()).await;
            assert_eq!(take(&mut replay).await["action"], "DELETED");
            assert_eq!(take(&mut replay).await["started"], true);
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn observer_and_recursion_use_the_admitted_parent() {
        // A view produces a different outgoing FK after the initial lookup,
        // simulating two READ COMMITTED reads without a timing-dependent race.
        use std::sync::atomic::{AtomicUsize, Ordering};
        let reads = Arc::new(AtomicUsize::new(0));
        let counter = reads.clone();
        let options = graphql_orm::sqlx::sqlite::SqliteConnectOptions::new()
            .in_memory(true)
            .collation("image", move |_, _| {
                if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                    std::cmp::Ordering::Equal
                } else {
                    std::cmp::Ordering::Less
                }
            });
        let pool = graphql_orm::sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        let (db, _) = prepare(Database::new(pool), "").await;
        execute(&db, "ALTER TABLE bound_parents RENAME TO stored_parents").await;
        execute(&db, "CREATE VIEW bound_parents AS SELECT id, tenant, active,
            CASE WHEN tenant COLLATE image = 'old' THEN 1 ELSE 2 END AS group_id FROM stored_parents").await;
        let mut parents = db
            .ensure_event_sender::<BoundParentChangedEvent>()
            .subscribe();
        let mut groups = db
            .ensure_event_sender::<BoundGroupChangedEvent>()
            .subscribe();
        BoundChild::insert(&db, child(10)).await.unwrap();
        assert!(reads.load(Ordering::SeqCst) >= 2);
        assert_eq!(parents.try_recv().unwrap().entity.unwrap().group_id, 2);
        assert_eq!(groups.try_recv().unwrap().id, 2);
        assert_eq!(groups.try_recv().unwrap().id, 1); // ordinary sibling
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn standalone_create_uses_the_writer_field_policy_before_queueing() {
        let (db, _) = setup().await;
        execute(
            &db,
            "CREATE TRIGGER assign_partition AFTER INSERT ON bound_children
             BEGIN UPDATE bound_children SET partition='north' WHERE id=NEW.id; END",
        )
        .await;
        let mut raw = db
            .ensure_event_sender::<BoundParentChangedEvent>()
            .subscribe();
        for (id, actor, allowed) in [(10, "writer", false), (11, "other", true)] {
            let call = format!(
                r#"createBoundChild(input: {{id:{id}, parentId:1, kind:1, label:"private"}})"#
            );
            write(&db, &call, actor).await;
            assert_eq!(
                raw.try_recv().ok().map(|event| event.action),
                allowed.then_some(ChangeAction::Created),
                "{actor}"
            );
            assert!(raw.try_recv().is_err());
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn nested_and_bulk_writes_use_the_writer_field_policy() {
        for (actor, allowed) in [("writer", false), ("other", true)] {
            let (db, _) = setup().await;
            execute(&db, "DELETE FROM bound_groups WHERE id=1").await;
            // The partition comes from storage, never a nested GraphQL argument.
            execute(
                &db,
                "CREATE TRIGGER assign_partition AFTER INSERT ON bound_children
                BEGIN UPDATE bound_children SET partition='north' WHERE id=NEW.id; END",
            )
            .await;
            let mut raw = db
                .ensure_event_sender::<BoundParentChangedEvent>()
                .subscribe();
            for (call, action) in [
                (
                    r#"createBoundGroup(input: {id:1, rank:1, children:[{id:10, parentId:1, label:"private"}]})"#,
                    ChangeAction::Created,
                ),
                (
                    r#"updateBoundChildren(where:{id:{eq:10}}, input:{label:"private new"})"#,
                    ChangeAction::Updated,
                ),
                (
                    "deleteBoundChildren(where:{id:{eq:10}})",
                    ChangeAction::Deleted,
                ),
            ] {
                write(&db, call, actor).await;
                assert_eq!(
                    raw.try_recv().ok().map(|e| e.action),
                    allowed.then_some(action),
                    "{actor} {call}"
                );
            }
        }
    }

    #[cfg(feature = "sqlite")]
    struct InsertFromHook;
    #[cfg(feature = "sqlite")]
    impl MutationHook for InsertFromHook {
        fn on_mutation<'a>(
            &'a self,
            _: Option<&'a Context<'_>>,
            tx: &'a mut MutationContext<'_>,
            event: &'a MutationEvent,
        ) -> BoxFuture<'a, async_graphql::Result<()>> {
            Box::pin(async move {
                if event.entity_name == "BoundGroup" && event.phase == MutationPhase::After {
                    tx.insert::<BoundChild>(child(90)).await?;
                }
                Ok(())
            })
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn named_repository_access_and_inherited_hook_authority_are_distinct() {
        let (mut db, _) = setup().await;
        db.set_mutation_hook(InsertFromHook);
        let db = db.with_request_authority_propagated_to_hooks(true);
        let mut raw = db
            .ensure_event_sender::<BoundParentChangedEvent>()
            .subscribe();
        let mut direct = db
            .ensure_event_sender::<BoundChildChangedEvent>()
            .subscribe();
        write(&db, "updateBoundGroup(id:1, input:{rank:3})", "other").await;
        assert_eq!(direct.try_recv().unwrap().id, 90);
        assert!(raw.is_empty());
        for (id, name, allowed) in [(91, "denied", false), (92, "allowed", true)] {
            let worker = db.clone().with_system_access(SystemAccess::new(name));
            BoundChild::insert(&worker, child(id)).await.unwrap();
            assert_eq!(raw.try_recv().is_ok(), allowed);
        }
    }

    #[cfg(feature = "sqlite")]
    mod other_deletes {
        use super::*;
        #[derive(
            GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
        )]
        #[graphql_entity(
            table = "bound_parts",
            plural = "BoundParts",
            mutation_shapes = "delete"
        )]
        pub(super) struct BoundPart {
            #[primary_key]
            #[sortable]
            part: i32,
            #[primary_key]
            #[sortable]
            section: i32,
            #[graphql(skip)]
            #[graphql_orm(read = false, subscribe = false)]
            owner: i32,
            #[graphql(skip)]
            #[graphql_orm(read = false)]
            #[relation(
                target = "BoundParent",
                from = "owner",
                to = "id",
                emit_fk = false,
                propagate_change = "up",
                hidden_source_key(from = "owner", to = "id")
            )]
            account: Option<BoundParent>,
        }

        #[derive(
            GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
        )]
        #[graphql_entity(
            table = "bound_logs",
            plural = "BoundLogs",
            append_only = true,
            retention_purge = "purge"
        )]
        pub(super) struct BoundLog {
            #[primary_key]
            #[sortable]
            id: String,
            #[filterable(type = "string")]
            label: String,
            eligible: bool,
            #[graphql(skip)]
            #[graphql_orm(read = false, subscribe = false)]
            owner: i32,
            #[graphql(skip)]
            #[graphql_orm(read = false)]
            #[relation(
                target = "BoundParent",
                from = "owner",
                to = "id",
                source_condition(field = "eligible", equals = true),
                emit_fk = false,
                propagate_change = "up",
                hidden_source_key(from = "owner", to = "id")
            )]
            account: Option<BoundParent>,
        }
        schema_roots! { query_custom_ops: [], entities: [BoundPart, BoundLog] }

        struct Move;
        impl MutationHook for Move {
            fn on_mutation<'a>(
                &'a self,
                _: Option<&'a Context<'_>>,
                tx: &'a mut MutationContext<'_>,
                event: &'a MutationEvent,
            ) -> BoxFuture<'a, async_graphql::Result<()>> {
                Box::pin(async move {
                    if event.phase == MutationPhase::Before && event.action == ChangeAction::Deleted
                    {
                        let statement = match event.entity_name {
                            "BoundPart" => "UPDATE bound_parts SET owner=2",
                            "BoundLog" => "UPDATE bound_logs SET owner=2",
                            _ => return Ok(()),
                        };
                        tx.execute(statement, &[]).await?;
                    }
                    Ok(())
                })
            }
        }

        #[tokio::test]
        async fn composite_repository_and_graphql_recheck_the_moved_tuple() {
            let (mut db, _) = setup().await;
            execute(&db, "CREATE TABLE bound_parts(part INTEGER, section INTEGER, owner INTEGER, PRIMARY KEY(part, section))").await;
            db.set_mutation_hook(Move);
            let mut raw = db
                .ensure_event_sender::<BoundParentChangedEvent>()
                .subscribe();
            for graphql in [false, true] {
                execute(&db, "INSERT INTO bound_parts VALUES(1,2,1)").await;
                if graphql {
                    let response = schema_builder(db.clone()).finish().execute(
                        Request::new("mutation { deleteBoundPart(key:{part:1,section:2}) {success error} }").data(AuthSubject::new("other"))
                    ).await;
                    assert!(response.errors.is_empty(), "{response:?}");
                    let data = response.data.into_json().unwrap();
                    assert_eq!(data["deleteBoundPart"]["success"], true, "{data}");
                } else {
                    assert!(
                        BoundPart::delete_by_key(
                            &db,
                            &BoundPartKey {
                                part: 1,
                                section: 2
                            }
                        )
                        .await
                        .unwrap()
                    );
                }
                assert_eq!(raw.try_recv().unwrap().id, 2);
                assert!(raw.is_empty());
            }
        }

        #[tokio::test]
        async fn retention_requires_exact_storage_and_no_mutable_hooks() {
            for (hooks, eligible) in [(false, 1), (true, 1), (false, 2)] {
                let (mut db, _) = setup().await;
                execute(
                    &db,
                    "CREATE TABLE __graphql_orm_retention_context(table_name TEXT PRIMARY KEY)",
                )
                .await;
                execute(
                    &db,
                    "CREATE TABLE bound_logs(id TEXT PRIMARY KEY, label TEXT, eligible INTEGER, owner INTEGER)",
                )
                .await;
                execute(
                    &db,
                    &format!("INSERT INTO bound_logs VALUES(1,'expired',{eligible},1)"),
                )
                .await;
                if hooks {
                    db.set_mutation_hook(Move);
                }
                let mut raw = db
                    .ensure_event_sender::<BoundParentChangedEvent>()
                    .subscribe();
                let mut direct = db.ensure_event_sender::<BoundLogChangedEvent>().subscribe();
                let result = db
                    .retention_transaction(|tx| {
                        Box::pin(async move {
                            tx.purge::<BoundLog>(
                                BoundLogWhereInput {
                                    label: Some(StringFilter {
                                        eq: Some("expired".into()),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                },
                                MutationLimit::new(1)?,
                            )
                            .await
                            .map_err(Into::into)
                        })
                    })
                    .await
                    .unwrap();
                assert_eq!(result, RetentionPurgeOutcome::Purged { affected: 1 });
                assert!(direct.try_recv().unwrap().entity.is_none());
                assert_eq!(
                    raw.try_recv().ok().map(|e| e.id),
                    (!hooks && eligible == 1).then_some(1)
                );
            }
        }
    }
}
