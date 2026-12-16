// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(feature = "sqlite")]
//! Committed relation transitions: an update that moves a source row from one
//! parent to another (or to none) invalidates both parents after commit, each
//! under its own current authority, and the former parent only with the
//! host's explicit `RowPolicy::can_read_relation_transition` opt-in.

use graphql_orm::async_graphql::{Request, Response};
use graphql_orm::futures::{Stream, StreamExt, future::poll_fn};
use graphql_orm::graphql::subscriptions::SubscriptionEvent;
use graphql_orm::prelude::*;
use std::any::Any;
use std::collections::{BTreeMap, HashSet};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::task::Poll;
use tokio::time::{Duration, timeout};

// Distinct identifiers for every security tenant, customer, parent and child.
const TENANT_A: &str = "0b5f6a1e-3c2d-4e7f-8a91-1a2b3c4d5e01";
const TENANT_B: &str = "0b5f6a1e-3c2d-4e7f-8a91-1a2b3c4d5e02";
const CUSTOMER_1: &str = "5d8e2f40-7a6b-4c1d-9e3f-2b3c4d5e6f11";
const CUSTOMER_2: &str = "5d8e2f40-7a6b-4c1d-9e3f-2b3c4d5e6f12";
const PARENT_1: &str = "9a7c3b21-1d4e-4f5a-8b6c-3c4d5e6f7a21";
const PARENT_2: &str = "9a7c3b21-1d4e-4f5a-8b6c-3c4d5e6f7a22";
const PARENT_3: &str = "9a7c3b21-1d4e-4f5a-8b6c-3c4d5e6f7a23";
const REGION_1: &str = "c2e4a6b8-5f3d-4a1b-9c7e-4d5e6f7a8b31";
const REGION_2: &str = "c2e4a6b8-5f3d-4a1b-9c7e-4d5e6f7a8b32";
const ORDER_1: &str = "e1f2a3b4-6c5d-4e8f-a0b1-5e6f7a8b9c41";
const ORDER_2: &str = "e1f2a3b4-6c5d-4e8f-a0b1-5e6f7a8b9c42";
const ORDER_3: &str = "e1f2a3b4-6c5d-4e8f-a0b1-5e6f7a8b9c43";

#[derive(
    GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[graphql_entity(table = "transition_regions", plural = "TransitionRegions")]
#[graphql_orm(operation_authorization(categories = ["subscription"], all_scopes = ["regions.events"]))]
struct TransitionRegion {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    owner: String,
}

#[derive(
    GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[graphql_entity(table = "transition_customers", plural = "TransitionCustomers")]
#[graphql_orm(operation_authorization(categories = ["subscription"], all_scopes = ["customers.events"]))]
struct TransitionCustomer {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    security_tenant_id: String,
    #[primary_key]
    customer_id: String,
    #[primary_key]
    id: String,
    owner: String,
    region_id: String,
    #[graphql(skip)]
    #[relation(
        target = "TransitionRegion",
        from = "region_id",
        to = "id",
        propagate_change = "up",
        emit_fk = false
    )]
    region: Option<TransitionRegion>,
}

#[derive(
    GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[graphql_entity(
    table = "transition_orders",
    plural = "TransitionOrders",
    upsert = "external_ref"
)]
#[graphql_orm(operation_authorization(categories = ["subscription"], all_scopes = ["orders.events"]))]
struct TransitionOrder {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[unique]
    external_ref: String,
    owner: String,
    security_tenant_id: String,
    customer_id: String,
    parent_id: Option<String>,
    note: String,
    #[graphql_orm(version, default = "0")]
    version: i64,
    #[graphql(skip)]
    #[relation(
        target = "TransitionCustomer",
        from = ["security_tenant_id", "customer_id", "parent_id"],
        to = ["security_tenant_id", "customer_id", "id"],
        propagate_change = "up",
        emit_fk = false
    )]
    customer: Option<TransitionCustomer>,
}

schema_roots! { query_custom_ops: [], entities: [TransitionRegion, TransitionCustomer, TransitionOrder], }

/// Current subscriber authority. Every switch applies to the subscription
/// surface only, so writes keep working while delivery is revoked.
#[derive(Clone, Default)]
struct Authority {
    source_entity_denied: Arc<AtomicBool>,
    source_row_denied: Arc<AtomicBool>,
    link_denied: Arc<AtomicBool>,
    source_assurance_denied: Arc<AtomicBool>,
    parent_assurance_denied: Arc<AtomicBool>,
    hidden_parents: Arc<Mutex<HashSet<(String, String, String)>>>,
    transition_decisions: Arc<AtomicUsize>,
}

impl Authority {
    fn hide(&self, tenant: &str, customer: &str, id: &str) {
        self.hidden_parents
            .lock()
            .unwrap()
            .insert((tenant.into(), customer.into(), id.into()));
    }

    fn subscriber_reads(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        surface: EntityAccessSurface,
        row: &(dyn Any + Send + Sync),
    ) -> bool {
        if surface != EntityAccessSurface::GraphqlSubscription {
            return true;
        }
        let subject = ctx.and_then(|ctx| ctx.auth_subject_opt());
        let owned = |owner: &str| subject.is_some_and(|subject| subject.id == owner);
        if let Some(order) = row.downcast_ref::<TransitionOrder>() {
            return owned(&order.owner) && !self.source_row_denied.load(Ordering::SeqCst);
        }
        if let Some(customer) = row.downcast_ref::<TransitionCustomer>() {
            return owned(&customer.owner)
                && !self.hidden_parents.lock().unwrap().contains(&(
                    customer.security_tenant_id.clone(),
                    customer.customer_id.clone(),
                    customer.id.clone(),
                ));
        }
        row.downcast_ref::<TransitionRegion>()
            .is_some_and(|region| owned(&region.owner))
    }
}

impl EntityPolicy for Authority {
    fn can_access_entity<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        entity: &'static str,
        _: Option<&'static str>,
        _: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            Ok(surface != EntityAccessSurface::GraphqlSubscription
                || entity != "TransitionOrder"
                || !self.source_entity_denied.load(Ordering::SeqCst))
        })
    }
}

impl FieldPolicy for Authority {
    fn can_read_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database,
        entity: &'static str,
        field: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            Ok(entity != "TransitionOrder"
                || !matches!(
                    field,
                    "securityTenantId" | "customerId" | "parentId" | "customer"
                )
                || !self.link_denied.load(Ordering::SeqCst))
        })
    }

    fn can_write_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

/// Opts in to historical relation disclosure for the subscriber's own rows.
#[derive(Clone)]
struct OptIn(Authority);

impl RowPolicy for OptIn {
    fn can_read_row<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move { Ok(self.0.subscriber_reads(ctx, surface, row)) })
    }

    fn can_write_row<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        _: &'a (dyn Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_read_relation_transition<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        surface: EntityAccessSurface,
        transition: &'a RelationTransition,
        source_row: &'a (dyn Any + Send + Sync),
        former_target_row: &'a (dyn Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            self.0.transition_decisions.fetch_add(1, Ordering::SeqCst);
            let (Some(source), Some(former)) = (
                source_row.downcast_ref::<TransitionOrder>(),
                former_target_row.downcast_ref::<TransitionCustomer>(),
            ) else {
                return Ok(false);
            };
            let subject = ctx.and_then(|ctx| ctx.auth_subject_opt());
            Ok(surface == EntityAccessSurface::GraphqlSubscription
                && transition.is_committed()
                && transition.source_entity() == "TransitionOrder"
                && transition.relation() == "customer"
                && transition.target_entity() == "TransitionCustomer"
                && transition.former_tuple().len() == 3
                && transition.former_target_keys().len() == 3
                && source.security_tenant_id == former.security_tenant_id
                && subject.is_some_and(|subject| {
                    subject.id == source.owner && subject.id == former.owner
                }))
        })
    }
}

/// The same row decisions without overriding the default-deny transition
/// decision.
#[derive(Clone)]
struct DefaultDeny(Authority);

impl RowPolicy for DefaultDeny {
    fn can_read_row<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move { Ok(self.0.subscriber_reads(ctx, surface, row)) })
    }

    fn can_write_row<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        _: &'a (dyn Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

#[derive(Debug)]
struct Assurance(Authority);

impl AssuranceRequirementEvaluator for Assurance {
    fn enforce(
        &self,
        _: &graphql_orm::graphql::assurance::AssuranceCheck<'_>,
        _: AssuranceActorClass,
        policy: &str,
    ) -> async_graphql::Result<()> {
        let denied = match policy {
            "source-session" => &self.0.source_assurance_denied,
            _ => &self.0.parent_assurance_denied,
        };
        if denied.load(Ordering::SeqCst) {
            Err(async_graphql::Error::new("synthetic assurance refusal"))
        } else {
            Ok(())
        }
    }
}

impl std::fmt::Debug for Authority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Authority")
    }
}

struct Fixture {
    schema: AppSchema,
    db: Database,
    authority: Authority,
}

const SCHEMA_SQL: &[&str] = &[
    "CREATE TABLE transition_regions (id TEXT PRIMARY KEY, owner TEXT NOT NULL)",
    "CREATE TABLE transition_customers (security_tenant_id TEXT NOT NULL, customer_id TEXT NOT NULL, id TEXT NOT NULL, owner TEXT NOT NULL, region_id TEXT NOT NULL, PRIMARY KEY (security_tenant_id, customer_id, id))",
    "CREATE TABLE transition_orders (id TEXT PRIMARY KEY, external_ref TEXT NOT NULL UNIQUE, owner TEXT NOT NULL, security_tenant_id TEXT NOT NULL, customer_id TEXT NOT NULL, parent_id TEXT, note TEXT NOT NULL, version INTEGER NOT NULL DEFAULT 0)",
];

async fn setup(opt_in: bool) -> Fixture {
    let mut db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    for sql in SCHEMA_SQL {
        sqlx::query(sql).execute(db.pool()).await.unwrap();
    }
    for id in [REGION_1, REGION_2] {
        sqlx::query("INSERT INTO transition_regions VALUES (?, 'alice')")
            .bind(id)
            .execute(db.pool())
            .await
            .unwrap();
    }
    for (tenant, customer, id, region) in [
        (TENANT_A, CUSTOMER_1, PARENT_1, REGION_1),
        (TENANT_A, CUSTOMER_1, PARENT_2, REGION_2),
        (TENANT_A, CUSTOMER_1, PARENT_3, REGION_2),
        // Same tenant, different customer, colliding parent ids.
        (TENANT_A, CUSTOMER_2, PARENT_1, REGION_1),
        (TENANT_A, CUSTOMER_2, PARENT_2, REGION_1),
        // Different tenant, colliding customer and parent ids.
        (TENANT_B, CUSTOMER_1, PARENT_1, REGION_1),
        (TENANT_B, CUSTOMER_1, PARENT_2, REGION_1),
    ] {
        sqlx::query("INSERT INTO transition_customers VALUES (?, ?, ?, 'alice', ?)")
            .bind(tenant)
            .bind(customer)
            .bind(id)
            .bind(region)
            .execute(db.pool())
            .await
            .unwrap();
    }
    for (id, tenant, customer, reference) in [
        (ORDER_1, TENANT_A, CUSTOMER_1, "reference-1"),
        (ORDER_2, TENANT_A, CUSTOMER_2, "reference-2"),
        (ORDER_3, TENANT_B, CUSTOMER_1, "reference-3"),
    ] {
        sqlx::query(
            "INSERT INTO transition_orders (id, external_ref, owner, security_tenant_id, customer_id, parent_id, note) VALUES (?, ?, 'alice', ?, ?, ?, 'initial')",
        )
        .bind(id)
        .bind(reference)
        .bind(tenant)
        .bind(customer)
        .bind(PARENT_1)
        .execute(db.pool())
        .await
        .unwrap();
    }
    let authority = Authority::default();
    db.set_entity_policy(authority.clone());
    db.set_field_policy(authority.clone());
    if opt_in {
        db.set_row_policy(OptIn(authority.clone()));
    } else {
        db.set_row_policy(DefaultDeny(authority.clone()));
    }
    let mut registry = OperationAssuranceRegistry::builder(
        graphql_orm_operation_catalog(),
        AssuranceSchemaConfig::legacy(),
    );
    registry
        .require(
            GraphqlOperationKind::Subscription,
            "transitionOrderChanged",
            "source-session",
        )
        .unwrap();
    registry
        .require(
            GraphqlOperationKind::Subscription,
            "transitionCustomerChanged",
            "parent-session",
        )
        .unwrap();
    let schema = schema_builder(db.clone())
        .data(AssuranceEnforcement::new(
            Arc::new(registry.build().unwrap()),
            Arc::new(Assurance(authority.clone())),
        ))
        .finish();
    Fixture {
        schema,
        db,
        authority,
    }
}

fn subscriber(scopes: &[&str]) -> AuthSubject {
    let mut subject = AuthSubject::new("alice");
    subject.scopes = scopes.iter().map(|scope| scope.to_string()).collect();
    subject
}

fn full_subscriber() -> AuthSubject {
    subscriber(&["customers.events", "orders.events", "regions.events"])
}

const CUSTOMER_SUBSCRIPTION: &str = "subscription { transitionCustomerChanged { sourceEntity sourceId path transitionCustomer { securityTenantId customerId id } } }";
const REGION_SUBSCRIPTION: &str =
    "subscription { transitionRegionChanged { sourceId path transitionRegion { id } } }";

impl Fixture {
    async fn customers(&self, subject: AuthSubject) -> impl Stream<Item = Response> + Unpin {
        let mut stream = Box::pin(
            self.schema
                .execute_stream(Request::new(CUSTOMER_SUBSCRIPTION).data(subject)),
        );
        registered(&mut stream).await;
        stream
    }

    async fn regions(&self) -> impl Stream<Item = Response> + Unpin {
        let mut stream = Box::pin(
            self.schema
                .execute_stream(Request::new(REGION_SUBSCRIPTION).data(full_subscriber())),
        );
        registered(&mut stream).await;
        stream
    }

    /// Move a child through the generated GraphQL update mutation.
    async fn graphql_move(&self, order: &str, parent: Option<&str>) {
        let parent = parent.map_or("null".to_string(), |parent| format!("\"{parent}\""));
        let response = self
            .schema
            .execute(
                Request::new(format!(
                    "mutation {{ updateTransitionOrder(id: \"{order}\", input: {{ parentId: {parent} }}) {{ success error }} }}"
                ))
                .data(full_subscriber()),
            )
            .await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        assert_eq!(
            response.data.into_json().unwrap()["updateTransitionOrder"]["success"],
            true
        );
    }

    /// Move a child through the repository update helper.
    async fn repository_move(&self, order: &str, parent: Option<&str>) {
        TransitionOrder::update_by_id(
            &self.db,
            &order.to_string(),
            UpdateTransitionOrderInput {
                parent_id: Some(parent.map(str::to_string)),
                ..UpdateTransitionOrderInput::default()
            },
        )
        .await
        .unwrap()
        .expect("the moved child exists");
    }
}

async fn registered<S: Stream<Item = Response> + Unpin>(stream: &mut S) {
    poll_fn(|cx| match stream.poll_next_unpin(cx) {
        Poll::Pending => Poll::Ready(()),
        other => panic!("unexpected initial event {other:?}"),
    })
    .await;
}

type ParentKey = (String, String, String);

fn key(tenant: &str, customer: &str, id: &str) -> ParentKey {
    (tenant.into(), customer.into(), id.into())
}

/// Every parent invalidation released within a quiet window, counted per
/// parent. Each one must name its source child and the one-hop path.
async fn released<S: Stream<Item = Response> + Unpin>(
    stream: &mut S,
) -> BTreeMap<ParentKey, usize> {
    let mut released = BTreeMap::new();
    while let Ok(item) = timeout(Duration::from_millis(400), stream.next()).await {
        let response = item.expect("the subscription stays open");
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        let data = response.data.into_json().unwrap();
        let event = &data["transitionCustomerChanged"];
        assert_eq!(event["sourceEntity"], "TransitionOrder");
        assert_eq!(event["path"], serde_json::json!(["customer"]));
        let row = &event["transitionCustomer"];
        let parent = key(
            row["securityTenantId"].as_str().unwrap(),
            row["customerId"].as_str().unwrap(),
            row["id"].as_str().unwrap(),
        );
        *released.entry(parent).or_default() += 1;
    }
    released
}

fn once(parents: &[ParentKey]) -> BTreeMap<ParentKey, usize> {
    parents.iter().cloned().map(|parent| (parent, 1)).collect()
}

fn parents(released: &BTreeMap<ParentKey, usize>) -> Vec<ParentKey> {
    released.keys().cloned().collect()
}

#[tokio::test]
async fn commit_releases_the_former_and_new_parents_and_nothing_before_commit() {
    let fixture = setup(true).await;
    let mut stream = fixture.customers(full_subscriber()).await;
    let mut witnesses = fixture
        .db
        .ensure_event_sender::<SubscriptionEvent<TransitionCustomerChangedEvent, SqliteBackend>>()
        .subscribe();
    let mut raw = fixture
        .db
        .ensure_event_sender::<TransitionCustomerChangedEvent>()
        .subscribe();
    fixture
        .db
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.update_by_id::<TransitionOrder>(
                    &ORDER_1.to_string(),
                    UpdateTransitionOrderInput {
                        parent_id: Some(Some(PARENT_2.into())),
                        ..UpdateTransitionOrderInput::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)?;
                // Even an explicit early drain releases neither parent.
                tx.emit_queued_events();
                assert!(witnesses.try_recv().is_err());
                assert!(raw.try_recv().is_err());
                Ok(())
            })
        })
        .await
        .unwrap();
    assert_eq!(
        released(&mut stream).await,
        once(&[
            key(TENANT_A, CUSTOMER_1, PARENT_1),
            key(TENANT_A, CUSTOMER_1, PARENT_2),
        ])
    );
    assert!(
        fixture
            .authority
            .transition_decisions
            .load(Ordering::SeqCst)
            > 0
    );
}

#[tokio::test]
async fn the_default_row_policy_withholds_the_former_parent() {
    let fixture = setup(false).await;
    let mut stream = fixture.customers(full_subscriber()).await;
    fixture.graphql_move(ORDER_1, Some(PARENT_2)).await;
    assert_eq!(
        released(&mut stream).await,
        once(&[key(TENANT_A, CUSTOMER_1, PARENT_2)])
    );
    // Moving to no parent releases nothing at all by default.
    fixture.graphql_move(ORDER_1, None).await;
    assert!(released(&mut stream).await.is_empty());
}

#[tokio::test]
async fn rollback_releases_neither_parent_and_a_later_commit_releases_both() {
    let fixture = setup(true).await;
    let mut stream = fixture.customers(full_subscriber()).await;
    let result = fixture
        .db
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.update_by_id::<TransitionOrder>(
                    &ORDER_1.to_string(),
                    UpdateTransitionOrderInput {
                        parent_id: Some(Some(PARENT_2.into())),
                        ..UpdateTransitionOrderInput::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)?;
                Err::<(), _>(OrmPublicError::forbidden())
            })
        })
        .await;
    assert!(result.is_err());
    assert!(released(&mut stream).await.is_empty());
    fixture.graphql_move(ORDER_1, Some(PARENT_2)).await;
    assert_eq!(
        released(&mut stream).await,
        once(&[
            key(TENANT_A, CUSTOMER_1, PARENT_1),
            key(TENANT_A, CUSTOMER_1, PARENT_2),
        ])
    );
}

#[tokio::test]
async fn a_null_new_parent_still_invalidates_the_former_and_rebinding_invalidates_the_new() {
    let fixture = setup(true).await;
    let mut stream = fixture.customers(full_subscriber()).await;
    fixture.graphql_move(ORDER_1, None).await;
    assert_eq!(
        released(&mut stream).await,
        once(&[key(TENANT_A, CUSTOMER_1, PARENT_1)])
    );
    fixture.graphql_move(ORDER_1, Some(PARENT_3)).await;
    assert_eq!(
        released(&mut stream).await,
        once(&[key(TENANT_A, CUSTOMER_1, PARENT_3)])
    );
}

#[tokio::test]
async fn revoking_current_source_authority_after_commit_suppresses_both_parents() {
    for revoked in [
        "source entity",
        "source row",
        "relation field",
        "source assurance",
        "parent assurance",
    ] {
        let fixture = setup(true).await;
        let mut stream = fixture.customers(full_subscriber()).await;
        let authority = &fixture.authority;
        let switch = match revoked {
            "source entity" => &authority.source_entity_denied,
            "source row" => &authority.source_row_denied,
            "relation field" => &authority.link_denied,
            "source assurance" => &authority.source_assurance_denied,
            _ => &authority.parent_assurance_denied,
        };
        fixture.repository_move(ORDER_1, Some(PARENT_2)).await;
        // Revoked after commit, before the subscriber releases the events.
        switch.store(true, Ordering::SeqCst);
        assert!(
            released(&mut stream).await.is_empty(),
            "{revoked} revocation released a parent"
        );
        switch.store(false, Ordering::SeqCst);
        fixture.repository_move(ORDER_1, Some(PARENT_3)).await;
        assert_eq!(
            released(&mut stream).await,
            once(&[
                key(TENANT_A, CUSTOMER_1, PARENT_2),
                key(TENANT_A, CUSTOMER_1, PARENT_3),
            ]),
            "{revoked} restoration"
        );
    }
}

#[tokio::test]
async fn each_parent_is_authorized_independently() {
    let fixture = setup(true).await;
    let mut stream = fixture.customers(full_subscriber()).await;
    fixture.authority.hide(TENANT_A, CUSTOMER_1, PARENT_2);
    fixture.graphql_move(ORDER_1, Some(PARENT_2)).await;
    assert_eq!(
        released(&mut stream).await,
        once(&[key(TENANT_A, CUSTOMER_1, PARENT_1)]),
        "a denied new parent must not block the former parent"
    );

    let fixture = setup(true).await;
    let mut stream = fixture.customers(full_subscriber()).await;
    fixture.authority.hide(TENANT_A, CUSTOMER_1, PARENT_1);
    fixture.graphql_move(ORDER_1, Some(PARENT_2)).await;
    assert_eq!(
        released(&mut stream).await,
        once(&[key(TENANT_A, CUSTOMER_1, PARENT_2)]),
        "a denied former parent must not block the new parent"
    );
}

#[tokio::test]
async fn colliding_composite_parent_keys_stay_isolated() {
    let fixture = setup(true).await;
    let mut stream = fixture.customers(full_subscriber()).await;
    fixture.graphql_move(ORDER_1, Some(PARENT_2)).await;
    assert_eq!(
        parents(&released(&mut stream).await),
        vec![
            key(TENANT_A, CUSTOMER_1, PARENT_1),
            key(TENANT_A, CUSTOMER_1, PARENT_2),
        ]
    );
    // Same tenant, different customer: only that customer's parents.
    fixture.graphql_move(ORDER_2, Some(PARENT_2)).await;
    assert_eq!(
        released(&mut stream).await,
        once(&[
            key(TENANT_A, CUSTOMER_2, PARENT_1),
            key(TENANT_A, CUSTOMER_2, PARENT_2),
        ])
    );
    // Different tenant: only that tenant's parent.
    fixture.graphql_move(ORDER_3, None).await;
    assert_eq!(
        released(&mut stream).await,
        once(&[key(TENANT_B, CUSTOMER_1, PARENT_1)])
    );
}

#[tokio::test]
async fn parent_scope_alone_does_not_authorize_the_source_changed_operation() {
    let fixture = setup(true).await;
    let mut parent_only = fixture.customers(subscriber(&["customers.events"])).await;
    let mut full = fixture.customers(full_subscriber()).await;
    fixture.graphql_move(ORDER_1, Some(PARENT_2)).await;
    assert!(released(&mut parent_only).await.is_empty());
    assert_eq!(
        released(&mut full).await,
        once(&[
            key(TENANT_A, CUSTOMER_1, PARENT_1),
            key(TENANT_A, CUSTOMER_1, PARENT_2),
        ])
    );
}

#[tokio::test]
async fn an_unchanged_edge_emits_exactly_one_parent_invalidation() {
    let fixture = setup(true).await;
    let mut stream = fixture.customers(full_subscriber()).await;
    let response = fixture
        .schema
        .execute(
            Request::new(format!(
                "mutation {{ updateTransitionOrder(id: \"{ORDER_1}\", input: {{ note: \"edited\" }}) {{ success error }} }}"
            ))
            .data(full_subscriber()),
        )
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(
        released(&mut stream).await,
        once(&[key(TENANT_A, CUSTOMER_1, PARENT_1)])
    );
    // Rewriting the same parent is also unchanged.
    fixture.graphql_move(ORDER_1, Some(PARENT_1)).await;
    assert_eq!(
        released(&mut stream).await,
        once(&[key(TENANT_A, CUSTOMER_1, PARENT_1)])
    );
    assert_eq!(
        fixture
            .authority
            .transition_decisions
            .load(Ordering::SeqCst),
        0
    );
}

#[tokio::test]
async fn compare_and_swap_upsert_and_bulk_updates_report_the_former_parent() {
    let fixture = setup(true).await;
    let mut stream = fixture.customers(full_subscriber()).await;

    let swapped = TransitionOrder::compare_and_swap(
        &fixture.db,
        &ORDER_1.to_string(),
        0,
        TransitionOrderWhereInput::default(),
        UpdateTransitionOrderInput {
            parent_id: Some(Some(PARENT_2.into())),
            ..UpdateTransitionOrderInput::default()
        },
    )
    .await
    .unwrap();
    assert!(matches!(swapped, ConditionalUpdateOutcome::Updated(_)));
    assert_eq!(
        released(&mut stream).await,
        once(&[
            key(TENANT_A, CUSTOMER_1, PARENT_1),
            key(TENANT_A, CUSTOMER_1, PARENT_2),
        ]),
        "compare-and-swap"
    );

    let upserted = TransitionOrder::upsert(
        &fixture.db,
        CreateTransitionOrderInput {
            id: ORDER_1.into(),
            external_ref: "reference-1".into(),
            owner: "alice".into(),
            security_tenant_id: TENANT_A.into(),
            customer_id: CUSTOMER_1.into(),
            parent_id: Some(PARENT_3.into()),
            note: "upserted".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(upserted.action, ChangeAction::Updated);
    assert_eq!(
        released(&mut stream).await,
        once(&[
            key(TENANT_A, CUSTOMER_1, PARENT_2),
            key(TENANT_A, CUSTOMER_1, PARENT_3),
        ]),
        "upsert of an existing row"
    );

    let response = fixture
        .schema
        .execute(
            Request::new(format!(
                "mutation {{ updateTransitionOrders(where: {{ id: {{ eq: \"{ORDER_1}\" }} }}, input: {{ parentId: \"{PARENT_1}\" }}) {{ success error }} }}"
            ))
            .data(full_subscriber()),
        )
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(
        released(&mut stream).await,
        once(&[
            key(TENANT_A, CUSTOMER_1, PARENT_3),
            key(TENANT_A, CUSTOMER_1, PARENT_1),
        ]),
        "bulk update"
    );

    TransitionOrder::update_where(
        &fixture.db,
        TransitionOrderWhereInput {
            id: Some(StringFilter {
                eq: Some(ORDER_1.into()),
                ..StringFilter::default()
            }),
            ..TransitionOrderWhereInput::default()
        },
        UpdateTransitionOrderInput {
            parent_id: Some(Some(PARENT_2.into())),
            ..UpdateTransitionOrderInput::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        released(&mut stream).await,
        once(&[
            key(TENANT_A, CUSTOMER_1, PARENT_1),
            key(TENANT_A, CUSTOMER_1, PARENT_2),
        ]),
        "repository bulk update"
    );
}

async fn move_twice_in_one_transaction(fixture: &Fixture, first: &str, second: &str) {
    let (first, second) = (first.to_string(), second.to_string());
    fixture
        .db
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                for parent in [first, second] {
                    tx.update_by_id::<TransitionOrder>(
                        &ORDER_1.to_string(),
                        UpdateTransitionOrderInput {
                            parent_id: Some(Some(parent)),
                            ..UpdateTransitionOrderInput::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                }
                Ok(())
            })
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn repeated_transitions_in_one_transaction_report_only_committed_parents() {
    let fixture = setup(true).await;
    let mut stream = fixture.customers(full_subscriber()).await;
    // A -> B -> C: the committed former parent and the final parent only.
    move_twice_in_one_transaction(&fixture, PARENT_2, PARENT_3).await;
    assert_eq!(
        parents(&released(&mut stream).await),
        vec![
            key(TENANT_A, CUSTOMER_1, PARENT_1),
            key(TENANT_A, CUSTOMER_1, PARENT_3),
        ]
    );
    // C -> A -> C: the uncommitted intermediate parent hears nothing.
    move_twice_in_one_transaction(&fixture, PARENT_1, PARENT_3).await;
    assert_eq!(
        parents(&released(&mut stream).await),
        vec![key(TENANT_A, CUSTOMER_1, PARENT_3)]
    );
}

#[tokio::test]
async fn a_row_created_and_moved_in_one_transaction_has_no_former_parent() {
    let fixture = setup(true).await;
    let mut stream = fixture.customers(full_subscriber()).await;
    fixture
        .db
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.insert::<TransitionOrder>(CreateTransitionOrderInput {
                    id: "new-order".into(),
                    external_ref: "reference-new".into(),
                    owner: "alice".into(),
                    security_tenant_id: TENANT_A.into(),
                    customer_id: CUSTOMER_1.into(),
                    parent_id: Some(PARENT_1.into()),
                    note: "created".into(),
                })
                .await
                .map_err(OrmPublicError::from)?;
                tx.update_by_id::<TransitionOrder>(
                    &"new-order".to_string(),
                    UpdateTransitionOrderInput {
                        parent_id: Some(Some(PARENT_2.into())),
                        ..UpdateTransitionOrderInput::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)?;
                Ok(())
            })
        })
        .await
        .unwrap();
    assert_eq!(
        parents(&released(&mut stream).await),
        vec![key(TENANT_A, CUSTOMER_1, PARENT_2)]
    );
    assert_eq!(
        fixture
            .authority
            .transition_decisions
            .load(Ordering::SeqCst),
        0
    );
}

#[tokio::test]
async fn deleting_the_current_source_or_former_parent_before_release_fails_closed() {
    let fixture = setup(true).await;
    let mut stream = fixture.customers(full_subscriber()).await;
    fixture.repository_move(ORDER_1, Some(PARENT_2)).await;
    sqlx::query("DELETE FROM transition_orders WHERE id = ?")
        .bind(ORDER_1)
        .execute(fixture.db.pool())
        .await
        .unwrap();
    assert!(released(&mut stream).await.is_empty());

    let fixture = setup(true).await;
    let mut stream = fixture.customers(full_subscriber()).await;
    fixture.repository_move(ORDER_1, Some(PARENT_2)).await;
    sqlx::query(
        "DELETE FROM transition_customers WHERE security_tenant_id = ? AND customer_id = ? AND id = ?",
    )
    .bind(TENANT_A)
    .bind(CUSTOMER_1)
    .bind(PARENT_1)
    .execute(fixture.db.pool())
    .await
    .unwrap();
    assert_eq!(
        released(&mut stream).await,
        once(&[key(TENANT_A, CUSTOMER_1, PARENT_2)])
    );
}

#[tokio::test]
async fn the_former_parent_invalidation_reaches_its_ancestors() {
    let fixture = setup(true).await;
    let mut regions = fixture.regions().await;
    fixture.graphql_move(ORDER_1, Some(PARENT_2)).await;
    let mut released = BTreeMap::<String, usize>::new();
    while let Ok(item) = timeout(Duration::from_millis(400), regions.next()).await {
        let response = item.expect("the subscription stays open");
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        let data = response.data.into_json().unwrap();
        let event = &data["transitionRegionChanged"];
        assert_eq!(event["sourceId"], ORDER_1);
        assert_eq!(event["path"], serde_json::json!(["customer", "region"]));
        *released
            .entry(event["transitionRegion"]["id"].as_str().unwrap().into())
            .or_default() += 1;
    }
    assert_eq!(
        released,
        BTreeMap::from([(REGION_1.to_string(), 1), (REGION_2.to_string(), 1)])
    );
}
