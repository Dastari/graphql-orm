//! Tenant isolation of all five summaries under a host that allows everything.
//!
//! One owner has sessions in the claimed tenant, in another tenant and in none,
//! so only the crate's own tenant rule can separate them.

use super::projection_changed::{Frames, Resolver, enable, message_input, next, subscribe, writer};
use super::projection_fixtures::*;
use super::*;
use agql_auth::{ApiTokenPrincipalKind, AuthPrincipal};
use async_graphql::Executor;
use async_trait::async_trait;
use graphql_orm::futures::StreamExt;
use graphql_orm::graphql::orm::{AuthorizedScanConfig, SqlValue};
use graphql_orm::prelude::Database;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use tokio::time::{Duration, timeout};
use uuid::Uuid;

pub(super) const OWNER: &str = "dana";
pub(super) const TENANT: &str = "tenant-1";

/// List root, point-read root and ID base of each summary.
const ROOTS: [(&str, &str, u128); 5] = [
    ("aiSessionSummaries", "aiSessionSummary", 0x5000),
    ("aiRunSummaries", "aiRunSummary", 0x6000),
    ("aiMessageSummaries", "aiMessageSummary", 0x7000),
    ("aiAttachmentSummaries", "aiAttachmentSummary", 0x8000),
    ("aiApprovalSummaries", "aiApprovalSummary", 0x9000),
];
pub(super) const SESSION: usize = 0;
pub(super) const RUN: usize = 1;
pub(super) const MESSAGE: usize = 2;
pub(super) const ATTACHMENT: usize = 3;
pub(super) const APPROVAL: usize = 4;

// Rows of the owner, one session with one child of each kind per number.
pub(super) const OWN: u128 = 1;
const OWN_ARCHIVED: u128 = 2;
pub(super) const OTHER_TENANT: u128 = 3;
pub(super) const NO_TENANT: u128 = 4;
pub(super) const CASE_VARIANT: u128 = 5;
pub(super) const PADDED: u128 = 6;
const EMPTY: u128 = 7;
const OTHER_OWNER: u128 = 8;
const API_TOKEN: u128 = 9;
// Children whose links cross from one tenant's session into another's.
const OWN_LINKED_OUT: u128 = 0x51;
const OTHER_LINKED_IN: u128 = 0x52;

pub(super) fn id(root: usize, number: u128) -> Uuid {
    Uuid::from_u128(ROOTS[root].2 + number)
}

fn ids_of(root: usize, numbers: &[u128]) -> BTreeSet<Uuid> {
    numbers.iter().map(|number| id(root, *number)).collect()
}

fn text(value: &str) -> SqlValue {
    SqlValue::String(value.to_owned())
}

/// A host that allows every read and records the sessions it was asked about.
#[derive(Default)]
pub(super) struct AllowEverything {
    asked: Mutex<BTreeSet<Uuid>>,
}

#[async_trait]
impl AiAccessPolicy for AllowEverything {
    async fn can_access_scope(
        &self,
        _: &AuthPrincipal,
        _: &AiScope,
        _: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("test", "v1")
    }

    async fn can_access_session(
        &self,
        _: &AuthPrincipal,
        session_id: AiSessionId,
        _: AiSessionAction,
    ) -> AiAccessDecision {
        self.asked.lock().unwrap().insert(session_id.0);
        AiAccessDecision::allow("test", "v1")
    }
}

#[async_trait]
impl AiApprovalAccessPolicy for AllowEverything {
    async fn can_access_approval(
        &self,
        _: &AuthPrincipal,
        _: &AiScope,
        _: AiSessionId,
        _: AiApprovalAction,
    ) -> bool {
        true
    }

    async fn can_access_bound_approval(
        &self,
        _: &AuthPrincipal,
        _: &AiScope,
        _: AiSessionId,
        _: AiApprovalAction,
        _: &AiApprovalAccessEvidence,
    ) -> bool {
        panic!("a lifecycle read must never open bound evidence")
    }
}

/// Installs the permissive host on `ai`. The first handle can scan every row
/// of the fixture, the second at most eight candidates per read.
pub(super) fn permissive(
    mut ai: Database<AiOrmBackend>,
) -> (
    Database<AiOrmBackend>,
    Database<AiOrmBackend>,
    Arc<AllowEverything>,
) {
    let access = Arc::new(AllowEverything::default());
    AiProjectionPolicy::install_with(
        &mut ai,
        AiProjectionPolicyConfig::new(access.clone()).with_approvals(access.clone()),
        HostEntityPolicy,
        HostRowPolicy,
    )
    .unwrap();
    let wide = ai
        .clone()
        .with_authorized_scan_config(AuthorizedScanConfig::new([11; 32], 16, 256));
    let tight = ai.with_authorized_scan_config(AuthorizedScanConfig::new([12; 32], 2, 8));
    (wide, tight, access)
}

async fn session_row(
    db: &Database<AiOrmBackend>,
    number: u128,
    (kind, subject): (&str, &str),
    tenant: Option<&str>,
    first: bool,
) {
    // `first` rows precede the others in every default order.
    let descending = i64::try_from(number).unwrap() + if first { 2_000 } else { 1_000 };
    let state = if number == OWN_ARCHIVED {
        "archived"
    } else {
        "active"
    };
    let mut values = vec![
        ("id", SqlValue::Uuid(id(SESSION, number))),
        ("owner_principal_kind", text(kind)),
        ("owner_subject", text(subject)),
        ("scope_kind", text("project")),
        ("scope_id", text("p1")),
        ("title", text("Conversation")),
        ("state", text(state)),
        ("last_activity_at", SqlValue::Int(descending)),
    ];
    if let Some(tenant) = tenant {
        values.push(("tenant_id", text(tenant)));
    }
    insert(db, "graphql_orm_ai_sessions", &values).await;
}

/// One child of each kind in session `session`, linked to message and run `linked`.
async fn child_rows(
    db: &Database<AiOrmBackend>,
    number: u128,
    session: u128,
    linked: u128,
    (kind, subject): (&str, &str),
    first: bool,
) {
    let offset = i64::try_from(number).unwrap();
    let ascending = offset + if first { 0 } else { 1_000 };
    let descending = offset + if first { 2_000 } else { 1_000 };
    let session_id = SqlValue::Uuid(id(SESSION, session));
    insert(
        db,
        "graphql_orm_ai_runs",
        &[
            ("id", SqlValue::Uuid(id(RUN, number))),
            ("session_id", session_id.clone()),
            ("input_message_id", SqlValue::Uuid(id(MESSAGE, number))),
            ("state", text("completed")),
            ("created_at", SqlValue::Int(ascending)),
        ],
    )
    .await;
    message(
        db,
        id(MESSAGE, number),
        id(SESSION, session),
        Some(id(RUN, linked)),
        ascending,
    )
    .await;
    insert(
        db,
        "graphql_orm_ai_attachments",
        &[
            ("id", SqlValue::Uuid(id(ATTACHMENT, number))),
            ("owner_principal_kind", text(kind)),
            ("owner_subject", text(subject)),
            ("session_id", session_id),
            ("message_id", SqlValue::Uuid(id(MESSAGE, linked))),
            ("safe_filename", text("notes.txt")),
            ("quarantine_state", text("released")),
            ("scan_state", text("clean")),
            ("processing_state", text("ready")),
            ("created_at", SqlValue::Int(descending)),
        ],
    )
    .await;
    approval(db, id(APPROVAL, number), id(SESSION, session), ascending).await;
}

pub(super) async fn seed_tenants(db: &Database<AiOrmBackend>) {
    let owner = ("user", OWNER);
    let token = format!(
        "api_token:{}",
        ApiTokenPrincipalKind::integration().as_str()
    );
    for (number, owner, tenant) in [
        (OWN, owner, Some(TENANT)),
        (OWN_ARCHIVED, owner, Some(TENANT)),
        (OTHER_TENANT, owner, Some("tenant-2")),
        (NO_TENANT, owner, None),
        // Equal to the claim under some SQL collations, but not the same tenant.
        (CASE_VARIANT, owner, Some("TENANT-1")),
        (PADDED, owner, Some("tenant-1 ")),
        (EMPTY, owner, Some("")),
        (OTHER_OWNER, ("user", "erin"), Some(TENANT)),
        (API_TOKEN, (token.as_str(), OWNER), Some("tenant-2")),
    ] {
        session_row(db, number, owner, tenant, false).await;
        child_rows(db, number, number, number, owner, false).await;
    }
    child_rows(db, OWN_LINKED_OUT, OWN, OTHER_TENANT, owner, false).await;
    child_rows(db, OTHER_LINKED_IN, OTHER_TENANT, OWN, owner, false).await;
}

/// Foreign rows that would exhaust the narrow scan budget on their own.
async fn seed_foreign_pressure(db: &Database<AiOrmBackend>) {
    let owner = ("user", OWNER);
    for index in 0..16 {
        let number = 0x100 + index;
        let tenant = (index % 2 == 0).then_some("tenant-2");
        session_row(db, number, owner, tenant, true).await;
        child_rows(db, number, number, number, owner, true).await;
    }
}

async fn read(schema: &impl Executor, caller: &AuthPrincipal, query: &str) -> Value {
    ok_json(schema.execute(as_principal(query, caller.clone())).await)
}

/// Every ID each list root returns, after checking it against the total count.
async fn listed(schema: &impl Executor, caller: &AuthPrincipal) -> BTreeMap<usize, BTreeSet<Uuid>> {
    let fields = ROOTS
        .iter()
        .map(|(list, ..)| {
            format!("{list}({PAGE}) {{ edges {{ node {{ id }} }} pageInfo {{ totalCount hasNextPage }} }}")
        })
        .collect::<Vec<_>>()
        .join(" ");
    let data = read(schema, caller, &format!("{{ {fields} }}")).await;
    ROOTS
        .iter()
        .enumerate()
        .map(|(root, (list, ..))| {
            let found = ids(&data[list]);
            assert_eq!(data[list]["pageInfo"]["totalCount"], found.len(), "{list}");
            assert_eq!(data[list]["pageInfo"]["hasNextPage"], false, "{list}");
            (root, found)
        })
        .collect()
}

fn expected(sessions: &[u128], extra_children: &[u128]) -> BTreeMap<usize, BTreeSet<Uuid>> {
    let children = [sessions, extra_children].concat();
    (0..ROOTS.len())
        .map(|root| {
            let numbers = if root == SESSION { sessions } else { &children };
            (root, ids_of(root, numbers))
        })
        .collect()
}

/// Runs every generated read path of both schemas over [`seed_tenants`] rows.
pub(super) async fn check_reads(
    wide: &impl Executor,
    tight: &impl Executor,
    db: &Database<AiOrmBackend>,
    access: &AllowEverything,
) {
    let bound = tenant_principal(OWNER, TENANT);
    let visible = expected(&[OWN, OWN_ARCHIVED], &[OWN_LINKED_OUT]);

    assert_eq!(listed(wide, &bound).await, visible);
    // Rows of another tenant are dropped before the host is consulted.
    assert_eq!(
        std::mem::take(&mut *access.asked.lock().unwrap()),
        visible[&SESSION]
    );
    check_point_reads_and_filters(wide, &bound).await;
    check_order_and_pages(wide, &bound, &visible).await;
    check_relations(wide, &bound).await;
    assert!(
        access
            .asked
            .lock()
            .unwrap()
            .is_subset(&ids_of(SESSION, &[OWN, OWN_ARCHIVED]))
    );

    // The comparison is exact, whatever the database collation does.
    for (claim, sessions, extra) in [
        ("tenant-2", vec![OTHER_TENANT], vec![OTHER_LINKED_IN]),
        ("TENANT-1", vec![CASE_VARIANT], vec![]),
        ("tenant-1 ", vec![PADDED], vec![]),
        // An empty claim is a claim. It never matches a missing tenant.
        ("", vec![EMPTY], vec![]),
        ("tenant-9", vec![], vec![]),
    ] {
        let found = listed(wide, &tenant_principal(OWNER, claim)).await;
        assert_eq!(found, expected(&sessions, &extra), "claim {claim:?}");
    }

    // Without a tenant claim only ownership and the host policy apply.
    let every_own = [
        OWN,
        OWN_ARCHIVED,
        OTHER_TENANT,
        NO_TENANT,
        CASE_VARIANT,
        PADDED,
        EMPTY,
    ];
    assert_eq!(
        listed(wide, &principal(OWNER)).await,
        expected(&every_own, &[OWN_LINKED_OUT, OTHER_LINKED_IN])
    );
    assert_eq!(
        listed(wide, &api_token(OWNER)).await,
        expected(&[API_TOKEN], &[])
    );

    // Foreign rows sort first and never use up the caller's scan budget.
    seed_foreign_pressure(db).await;
    assert_eq!(listed(tight, &bound).await, visible);
}

/// A row of another tenant answers exactly like an ID that does not exist.
async fn check_point_reads_and_filters(schema: &impl Executor, caller: &AuthPrincipal) {
    let missing = 0xfff;
    for (root, (list, single, _)) in ROOTS.iter().enumerate() {
        let probe = async |number| {
            let id = id(root, number);
            let mut filters = vec![format!("id: {{ eq: \"{id}\" }}")];
            if root != SESSION {
                let session = self::id(SESSION, number);
                filters.push(format!("sessionId: {{ eq: \"{session}\" }}"));
            }
            let mut answers = vec![
                schema
                    .execute(as_principal(
                        &format!("{{ {single}(id: \"{id}\") {{ id }} }}"),
                        caller.clone(),
                    ))
                    .await,
            ];
            for filter in filters {
                let query = format!(
                    "{{ {list}(where: {{ {filter} }}, {PAGE}) \
                       {{ edges {{ cursor node {{ id }} }} \
                          pageInfo {{ totalCount hasNextPage hasPreviousPage startCursor endCursor }} }} }}"
                );
                answers.push(schema.execute(as_principal(&query, caller.clone())).await);
            }
            answers.into_iter().map(ok_json).collect::<Vec<_>>()
        };
        let absent = probe(missing).await;
        assert_eq!(absent[0], json!({ (*single): null }));
        assert_eq!(absent[1][list]["pageInfo"]["totalCount"], 0);
        for number in [OTHER_TENANT, NO_TENANT, CASE_VARIANT, PADDED, EMPTY] {
            assert_eq!(probe(number).await, absent, "{single} {number}");
        }
        let own = probe(OWN).await;
        assert_eq!(own[0][single]["id"], id(root, OWN).to_string());
        assert_eq!(own[1][list]["pageInfo"]["totalCount"], 1);
    }
}

async fn check_order_and_pages(
    schema: &impl Executor,
    caller: &AuthPrincipal,
    visible: &BTreeMap<usize, BTreeSet<Uuid>>,
) {
    for (root, (list, ..)) in ROOTS.iter().enumerate() {
        let column = if root == SESSION {
            "lastActivityAt"
        } else {
            "createdAt"
        };
        for direction in ["ASC", "DESC"] {
            let mut walked = Vec::new();
            let total = visible[&root].len();
            for offset in 0..=total {
                let query = format!(
                    "{{ {list}(orderBy: [{{ {column}: {direction} }}], page: {{ limit: 1, offset: {offset} }}) \
                       {{ edges {{ node {{ id }} }} pageInfo {{ totalCount hasNextPage }} }} }}"
                );
                let page = &read(schema, caller, &query).await[list];
                assert_eq!(page["pageInfo"]["totalCount"], total, "{list}");
                assert_eq!(page["pageInfo"]["hasNextPage"], offset + 1 < total);
                walked.extend(ids(page));
            }
            // Row numbers rise with every sort column in the fixture.
            let mut expected = visible[&root].iter().copied().collect::<Vec<_>>();
            if direction == "DESC" {
                expected.reverse();
            }
            assert_eq!(walked, expected, "{list} {direction}");
        }
    }
}

async fn check_relations(schema: &impl Executor, caller: &AuthPrincipal) {
    let connection = "{ edges { node { id } } pageInfo { totalCount } }";
    let query = format!(
        r#"{{
        aiSessionSummary(id: "{session}") {{
            runs {connection} messages {connection}
            attachments {connection} approvals {connection}
        }}
        aiRunSummary(id: "{run}") {{ session {{ id }} messages {connection} }}
        aiMessageSummary(id: "{message}") {{ session {{ id }} run {{ id }} attachments {connection} }}
        aiAttachmentSummary(id: "{attachment}") {{ session {{ id }} message {{ id }} }}
        aiApprovalSummary(id: "{approval}") {{ session {{ id }} }}
    }}"#,
        session = id(SESSION, OWN),
        run = id(RUN, OWN),
        message = id(MESSAGE, OWN),
        attachment = id(ATTACHMENT, OWN),
        approval = id(APPROVAL, OWN),
    );
    let own = read(schema, caller, &query).await;
    let counted = |connection: &Value, expected: BTreeSet<Uuid>| {
        assert_eq!(ids(connection), expected);
        assert_eq!(connection["pageInfo"]["totalCount"], expected.len());
    };
    for (root, relation) in [
        (RUN, "runs"),
        (MESSAGE, "messages"),
        (ATTACHMENT, "attachments"),
        (APPROVAL, "approvals"),
    ] {
        counted(
            &own["aiSessionSummary"][relation],
            ids_of(root, &[OWN, OWN_LINKED_OUT]),
        );
        assert_eq!(
            own[ROOTS[root].1]["session"]["id"],
            id(SESSION, OWN).to_string()
        );
    }
    // A child of another tenant that points at an own row stays hidden.
    counted(&own["aiRunSummary"]["messages"], ids_of(MESSAGE, &[OWN]));
    counted(
        &own["aiMessageSummary"]["attachments"],
        ids_of(ATTACHMENT, &[OWN]),
    );
    assert_eq!(
        own["aiMessageSummary"]["run"]["id"],
        id(RUN, OWN).to_string()
    );
    assert_eq!(
        own["aiAttachmentSummary"]["message"]["id"],
        id(MESSAGE, OWN).to_string()
    );

    // An own child that points at another tenant's row does not reveal it.
    let query = format!(
        r#"{{
        aiMessageSummary(id: "{}") {{ id run {{ id session {{ id }} }} }}
        aiAttachmentSummary(id: "{}") {{ id message {{ id session {{ id }} }} }}
    }}"#,
        id(MESSAGE, OWN_LINKED_OUT),
        id(ATTACHMENT, OWN_LINKED_OUT),
    );
    let crossing = read(schema, caller, &query).await;
    assert_eq!(
        crossing,
        json!({
            "aiMessageSummary": { "id": id(MESSAGE, OWN_LINKED_OUT), "run": null },
            "aiAttachmentSummary": { "id": id(ATTACHMENT, OWN_LINKED_OUT), "message": null },
        })
    );
}

async fn create(
    sessions: &OrmAiSessionService,
    owner: &AuthPrincipal,
    tenant: Option<&str>,
) -> Uuid {
    sessions
        .create_session(
            owner,
            CreateAiSessionInput {
                execution_selection: None,
                scope: AiScopeInput {
                    kind: "project".into(),
                    id: "p1".into(),
                    tenant_id: tenant.map(str::to_owned),
                },
                title: Some("Conversation".into()),
            },
        )
        .await
        .unwrap()
        .id
}

/// The next periodic authority check ends the stream. No row is released first.
async fn closed(stream: &mut Frames) {
    while let Some(frame) = timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("a refused principal must end the stream")
    {
        assert!(!frame.errors.is_empty(), "unexpected frame: {frame:?}");
        assert_eq!(frame.data, async_graphql::Value::Null);
    }
}

async fn subscribe_keys(schema: &impl Executor, caller: &AuthPrincipal, keys: [Uuid; 2]) -> Frames {
    let [first, second] = keys;
    let request = as_principal(
        &format!(
            r#"subscription {{ aiSessionSummaryChanged(keys: ["{first}", "{second}"]) {{ id }} }}"#
        ),
        caller.clone(),
    );
    let mut stream = schema.execute_stream(request, None);
    // Drive lazy registration before the write.
    assert!(graphql_orm::futures::poll!(stream.next()).is_pending());
    stream
}

/// Subscriptions on a schema over a handle prepared by [`subscribable`].
///
/// Events of one entity arrive in commit order. Each case therefore commits
/// the foreign changes first and an own change last, and checks that the own
/// change is the first frame. No case depends on how long a stream stays quiet.
///
/// The writes come from the session service, so the rows belong to an owner no
/// other check uses.
pub(super) async fn check_changed(
    schema: &impl Executor,
    db: &Database<AiOrmBackend>,
    resolver: &Resolver,
) {
    let bound = tenant_principal("frank", TENANT);
    let unbound = principal("frank");
    *resolver.callers.lock().unwrap() = vec![bound.clone(), unbound.clone()];
    let sessions = writer(db);
    let own = create(&sessions, &bound, Some(TENANT)).await;

    let mut session = subscribe(schema, bound.clone(), "aiSessionSummary", None).await;
    let mut message = subscribe(schema, bound.clone(), "aiMessageSummary", None).await;
    let mut run = subscribe(schema, bound.clone(), "aiRunSummary", None).await;
    let mut control = subscribe(schema, unbound.clone(), "aiSessionSummary", None).await;
    let mut keyed = Vec::new();
    for tenant in [Some("tenant-2"), None, Some("TENANT-1")] {
        let foreign = create(&sessions, &unbound, tenant).await;
        keyed.push(subscribe_keys(schema, &bound, [foreign, own]).await);
        sessions
            .send_message(&unbound, message_input(foreign))
            .await
            .unwrap();
        // The events exist: a caller without a claim receives all four.
        for _ in 0..4 {
            assert_eq!(next(&mut control).await["id"], foreign.to_string());
        }
    }
    let sent = sessions
        .send_message(&bound, message_input(own))
        .await
        .unwrap();
    assert_eq!(next(&mut message).await["id"], sent.message_id.to_string());
    assert_eq!(next(&mut run).await["id"], sent.run_id.to_string());
    for stream in keyed.iter_mut().chain([&mut session]) {
        for _ in 0..3 {
            assert_eq!(next(stream).await["id"], own.to_string());
        }
    }

    // The caller's tenant changes after the write commits and before delivery.
    // Neither the old tenant's queued event nor the new tenant's is released.
    for (before, tenant) in [
        (&bound, Some("tenant-2")),
        (&bound, None),
        (&unbound, Some(TENANT)),
    ] {
        *resolver.callers.lock().unwrap() = vec![before.clone()];
        let mut stream = subscribe(schema, before.clone(), "aiSessionSummary", None).await;
        create(&sessions, &unbound, before.tenant_id()).await;
        create(&sessions, &unbound, tenant).await;
        *resolver.callers.lock().unwrap() = vec![with_tenant(before, tenant)];
        closed(&mut stream).await;
    }

    // A new subscription follows the new claim only.
    let moved = with_tenant(&bound, Some("tenant-2"));
    *resolver.callers.lock().unwrap() = vec![moved.clone()];
    let mut stream = subscribe(schema, moved, "aiSessionSummary", None).await;
    create(&sessions, &unbound, Some(TENANT)).await;
    let current = create(&sessions, &unbound, Some("tenant-2")).await;
    assert_eq!(next(&mut stream).await["id"], current.to_string());
}

/// The same user session under another tenant claim, or none.
fn with_tenant(caller: &AuthPrincipal, tenant: Option<&str>) -> AuthPrincipal {
    let AuthPrincipal::User(mut user) = caller.clone() else {
        unreachable!()
    };
    user.token_claims.tenant_id = tenant.map(str::to_owned);
    AuthPrincipal::User(user)
}

/// Enables subscriptions on `ai` for a host that allows everything.
pub(super) fn subscribable(ai: &mut Database<AiOrmBackend>) -> Arc<Resolver> {
    let resolver = Arc::new(Resolver::default());
    ai.set_subscription_authority_recheck_interval(Duration::from_secs(1));
    enable(ai, Arc::new(SwitchableAccess::default()), resolver.clone());
    resolver
}
