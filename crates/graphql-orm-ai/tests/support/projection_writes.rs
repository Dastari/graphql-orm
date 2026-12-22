//! Library-side coverage for writes that require private custody types.

use crate::persistence::{
    AiApprovalRecord, AiAttachmentRecord, AiMessageRecord, AiRunRecord,
    UpdateAiApprovalRecordInput, UpdateAiAttachmentRecordInput, UpdateAiMessageRecordInput,
    UpdateAiRunRecordInput,
};
use crate::*;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::{ReadQueryObserver, TransactionMode};
use graphql_orm::graphql::subscriptions::SubscriptionEvent;
use graphql_orm::prelude::Database;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

#[allow(dead_code)]
mod projection_changed;
#[allow(dead_code)]
mod projection_fixtures;
#[allow(dead_code)]
mod projection_tenants;
use projection_changed::*;
use projection_fixtures::*;

mod schema {
    use super::*;
    graphql_orm::schema_roots! {
        backend: "sqlite",
        schema_policy: "managed",
        entities: [AiSessionSummary, AiRunSummary, AiMessageSummary, AiAttachmentSummary, AiApprovalSummary],
    }
}

type Db = Database<AiOrmBackend>;
type Witness<E> = SubscriptionEvent<E, AiOrmBackend>;

async fn setup() -> (
    Db,
    schema::AppSchema,
    Arc<SwitchableAccess>,
    agql_auth::AuthPrincipal,
) {
    let (mut db, _server) = crate::migrated_test_database::migrated_test_database().await;
    seed(&db).await;
    let access = Arc::new(SwitchableAccess::default());
    let resolver = Arc::new(Resolver::default());
    let owner = principal("alice");
    resolver.callers.lock().unwrap().push(owner.clone());
    enable(&mut db, access.clone(), resolver);
    let schema = schema::schema_builder(db.clone()).finish();
    (db, schema, access, owner)
}

async fn rename(db: &Db, id: Uuid) {
    AiAttachmentRecord::update_by_id(
        db,
        &id,
        UpdateAiAttachmentRecordInput {
            safe_filename: Some("edited.txt".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
}

async fn set_approval_state(db: &Db, state: &str) {
    AiApprovalRecord::update_by_id(
        db,
        &ALICE_APPROVAL,
        UpdateAiApprovalRecordInput {
            state: Some(state.into()),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
}

#[tokio::test]
async fn attachment_and_approval_propagation_rechecks_the_source() {
    let (db, schema, access, alice) = setup().await;
    let mut session = subscribe(
        &schema,
        alice.clone(),
        "aiSessionSummary",
        Some(ALICE_SESSION),
    )
    .await;
    let mut message = subscribe(&schema, alice.clone(), "aiMessageSummary", None).await;
    let mut attachment = subscribe(&schema, alice.clone(), "aiAttachmentSummary", None).await;
    let mut approval = subscribe(&schema, alice, "aiApprovalSummary", Some(ALICE_APPROVAL)).await;
    rename(&db, FOREIGN_ATTACHMENT).await;
    rename(&db, ALICE_ATTACHMENT).await;
    assert_eq!(
        next(&mut attachment).await["id"],
        ALICE_ATTACHMENT.to_string()
    );
    let parent = next(&mut session).await;
    assert_eq!(parent["sourceEntity"], "AiAttachmentSummary");
    assert_eq!(parent["sourceId"], ALICE_ATTACHMENT.to_string());
    assert_eq!(parent["path"], serde_json::json!([name("session")]));
    quiet(&mut message).await;
    for state in ["approved", "consumed"] {
        set_approval_state(&db, state).await;
        if state == "approved" {
            assert_eq!(next(&mut approval).await["id"], ALICE_APPROVAL.to_string());
            assert_eq!(
                next(&mut session).await["sourceEntity"],
                "AiApprovalSummary"
            );
            access
                .denied_approvals
                .lock()
                .unwrap()
                .insert(ALICE_SESSION);
        } else {
            quiet(&mut approval).await;
            quiet(&mut session).await;
        }
    }

    AiAttachmentRecord::delete_by_id(&db, &ALICE_ATTACHMENT)
        .await
        .unwrap();
    let parent = next(&mut session).await;
    assert_eq!(parent["changeKind"], "PROPAGATED");
    assert_eq!(parent["action"], "UPDATED");
    assert!(parent["sourceEntity"].is_null() && parent["sourceId"].is_null());
    quiet(&mut attachment).await;
}

#[tokio::test]
async fn message_updates_invalidate_the_linked_run_and_session() {
    let (db, schema, _, alice) = setup().await;
    let mut run = subscribe(&schema, alice.clone(), "aiRunSummary", Some(ALICE_RUN)).await;
    let mut session = subscribe(&schema, alice, "aiSessionSummary", Some(ALICE_SESSION)).await;
    AiMessageRecord::update_by_id(
        &db,
        &ALICE_MESSAGE,
        UpdateAiMessageRecordInput {
            finalized_at: Some(Some(42)),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
    for (stream, path) in [(&mut run, "run"), (&mut session, "session")] {
        let event = next(stream).await;
        assert_eq!(event["sourceEntity"], "AiMessageSummary");
        assert_eq!(event["path"], serde_json::json!([name(path)]));
        assert_eq!(event["sourceId"], ALICE_MESSAGE.to_string());
    }
}

#[derive(Clone, Default)]
struct Reads(Arc<Mutex<Vec<String>>>);
impl ReadQueryObserver for Reads {
    fn on_read(&self, sql: &str, _: usize) {
        self.0.lock().unwrap().push(sql.to_owned());
    }
}

#[tokio::test]
async fn disabled_companions_and_unmapped_heartbeats_skip_parent_reads() {
    let (db, _server) = crate::migrated_test_database::migrated_test_database().await;
    seed(&db).await;
    let reads = Reads::default();
    let mut db = db.with_read_query_observer(reads.clone());
    let access = Arc::new(SwitchableAccess::default());
    AiProjectionPolicy::install(&mut db, access.clone(), HostEntityPolicy, HostRowPolicy).unwrap();
    let mut run = db
        .ensure_event_sender::<Witness<AiRunSummaryChangedEvent>>()
        .subscribe();
    let mut session = db
        .ensure_event_sender::<Witness<AiSessionSummaryChangedEvent>>()
        .subscribe();
    rename(&db, ALICE_ATTACHMENT).await;
    let config = AiProjectionPolicyConfig::new(access)
        .with_changed_subscriptions(Arc::new(Resolver::default()));
    AiProjectionPolicy::install_with(&mut db, config, HostEntityPolicy, HostRowPolicy).unwrap();
    set_approval_state(&db, "approved").await;
    AiRunRecord::update_by_id(
        &db,
        &ALICE_RUN,
        UpdateAiRunRecordInput {
            lease_heartbeat_at: Some(Some(10)),
            lease_expires_at: Some(Some(20)),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
    assert!(session.try_recv().is_err() && run.try_recv().is_err());
    assert!(
        !reads
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|sql| sql.contains("graphql_orm_ai_sessions"))
    );
    rename(&db, FOREIGN_ATTACHMENT).await;
    assert!(session.try_recv().is_ok());
    assert!(
        reads
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|sql| sql.contains("graphql_orm_ai_sessions"))
    );
}

#[tokio::test]
async fn deferred_commit_failure_discards_direct_and_propagated_witnesses() {
    let (db, schema, _, alice) = setup().await;
    graphql_orm::sqlx::query("CREATE TABLE commit_guard (parent INTEGER REFERENCES commit_guard(row_id) DEFERRABLE INITIALLY DEFERRED, row_id INTEGER PRIMARY KEY)").execute(db.pool()).await.unwrap();
    let mut stream = subscribe(&schema, alice, "aiSessionSummary", None).await;
    let mut session = db
        .ensure_event_sender::<Witness<AiSessionSummaryChangedEvent>>()
        .subscribe();
    let mut child = db
        .ensure_event_sender::<Witness<AiAttachmentSummaryChangedEvent>>()
        .subscribe();
    let outcome = db
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.update_by_id::<AiAttachmentRecord>(
                    &ALICE_ATTACHMENT,
                    UpdateAiAttachmentRecordInput {
                        safe_filename: Some("discard.txt".into()),
                        ..Default::default()
                    },
                )
                .await
                .unwrap()
                .unwrap();
                tx.emit_queued_events();
                graphql_orm::sqlx::query("INSERT INTO commit_guard (parent) VALUES (99)")
                    .execute(tx.executor().unwrap())
                    .await
                    .unwrap();
                Ok::<_, OrmPublicError>(())
            })
        })
        .await;
    assert!(outcome.is_err());
    assert!(session.try_recv().is_err() && child.try_recv().is_err());
    quiet(&mut stream).await;
}

mod projection_roots;
mod four_projections {
    use super::projection_roots::*;
    use super::*;

    composed_schema_roots!();
}

mod five_projections {
    use super::projection_roots::*;
    use super::*;

    composed_schema_roots!(AiApprovalSummary);
}

struct ComposedFixture {
    db: Db,
    host: Db,
    ai: Db,
    owner: agql_auth::AuthPrincipal,
    access: Arc<SwitchableAccess>,
}

async fn composed_setup() -> ComposedFixture {
    use graphql_orm::graphql::orm::SchemaPolicy;

    let (db, _server) = crate::migrated_test_database::migrated_test_database().await;
    seed(&db).await;
    let host = db.clone().with_source_label("host");
    let mut ai = db
        .clone()
        .with_source_label("ai")
        .with_schema_policy(SchemaPolicy::ExternalReadOnly);
    let resolver = Arc::new(Resolver::default());
    let owner = principal("alice");
    resolver.callers.lock().unwrap().push(owner.clone());
    let access = Arc::new(SwitchableAccess::default());
    enable(&mut ai, access.clone(), resolver);
    ComposedFixture {
        db,
        host,
        ai,
        owner,
        access,
    }
}

// The permitted attachment must be next, with no approval event before or after it.
async fn expect_only_attachment(db: &Db, session: &mut Frames) {
    rename(db, ALICE_ATTACHMENT).await;
    let event = next(session).await;
    assert_eq!(event["id"], ALICE_SESSION.to_string());
    assert_eq!(event["changeKind"], "PROPAGATED");
    assert_eq!(event["sourceEntity"], "AiAttachmentSummary");
    assert_eq!(event["sourceId"], ALICE_ATTACHMENT.to_string());
    assert_eq!(event["path"], serde_json::json!([name("session")]));
    quiet(session).await;
}

#[tokio::test]
async fn composed_session_stream_only_identifies_mounted_sources() {
    use four_projections::{RootSetDatabases, try_schema_builder};

    let ComposedFixture {
        db,
        host,
        ai,
        owner,
        ..
    } = composed_setup().await;
    let schema = try_schema_builder(RootSetDatabases { host, ai })
        .unwrap()
        .finish();
    let mut stream = subscribe(&schema, owner, "aiSessionSummary", Some(ALICE_SESSION)).await;

    set_approval_state(&db, "approved").await;
    expect_only_attachment(&db, &mut stream).await;
}

#[tokio::test]
async fn composed_approval_delivery_requires_current_access() {
    use five_projections::{RootSetDatabases, try_schema_builder};

    let ComposedFixture {
        db,
        host,
        ai,
        owner,
        access,
    } = composed_setup().await;
    let schema = try_schema_builder(RootSetDatabases { host, ai })
        .unwrap()
        .finish();
    let mut session = subscribe(
        &schema,
        owner.clone(),
        "aiSessionSummary",
        Some(ALICE_SESSION),
    )
    .await;
    let mut approval = subscribe(&schema, owner, "aiApprovalSummary", Some(ALICE_APPROVAL)).await;

    set_approval_state(&db, "approved").await;
    let direct = next(&mut approval).await;
    assert_eq!(direct["changeKind"], "DIRECT");
    assert_eq!(direct["id"], ALICE_APPROVAL.to_string());
    let parent = next(&mut session).await;
    assert_eq!(parent["changeKind"], "PROPAGATED");
    assert_eq!(parent["id"], ALICE_SESSION.to_string());
    assert_eq!(parent["sourceEntity"], "AiApprovalSummary");
    assert_eq!(parent["sourceId"], ALICE_APPROVAL.to_string());
    assert_eq!(parent["path"], serde_json::json!([name("session")]));

    set_approval_state(&db, "consumed").await;
    // Revoke after the write commits but before either stream polls for delivery.
    access
        .denied_approvals
        .lock()
        .unwrap()
        .insert(ALICE_SESSION);
    expect_only_attachment(&db, &mut session).await;
    quiet(&mut approval).await;
}

/// Changes one row of each child kind of tenant fixture `number`.
async fn edit_children(db: &Db, number: u128) {
    use projection_tenants::*;

    AiRunRecord::update_by_id(
        db,
        &id(RUN, number),
        UpdateAiRunRecordInput {
            state: Some("failed".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
    AiMessageRecord::update_by_id(
        db,
        &id(MESSAGE, number),
        UpdateAiMessageRecordInput {
            finalized_at: Some(Some(42)),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
    rename(db, id(ATTACHMENT, number)).await;
    AiApprovalRecord::update_by_id(
        db,
        &id(APPROVAL, number),
        UpdateAiApprovalRecordInput {
            state: Some("approved".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
}

/// Events arrive in commit order, so an own change committed last must be the
/// first frame of every stream.
#[tokio::test]
async fn tenant_claims_bound_direct_propagated_and_deleted_child_events() {
    use projection_tenants::*;

    let (mut db, _server) = crate::migrated_test_database::migrated_test_database().await;
    seed_tenants(&db).await;
    let resolver = subscribable(&mut db);
    let caller = tenant_principal(OWNER, TENANT);
    resolver.callers.lock().unwrap().push(caller.clone());
    let schema = schema::schema_builder(db.clone()).finish();
    let mut session = subscribe(&schema, caller.clone(), "aiSessionSummary", None).await;
    let mut children = Vec::new();
    for (root, view) in [
        (RUN, "aiRunSummary"),
        (MESSAGE, "aiMessageSummary"),
        (ATTACHMENT, "aiAttachmentSummary"),
        (APPROVAL, "aiApprovalSummary"),
    ] {
        let stream = subscribe(&schema, caller.clone(), view, None).await;
        children.push((root, stream));
    }
    let rows = [OTHER_TENANT, NO_TENANT, CASE_VARIANT, PADDED, OWN];

    for number in rows {
        edit_children(&db, number).await;
    }
    for (root, stream) in &mut children {
        assert_eq!(next(stream).await["id"], id(*root, OWN).to_string());
    }
    // Every own child reaches its session. A message may reach it twice, once
    // through its run. A frame of any other session fails here.
    let mut sources = std::collections::BTreeSet::new();
    while sources.len() < children.len() {
        let parent = next(&mut session).await;
        assert_eq!(parent["changeKind"], "PROPAGATED");
        assert_eq!(parent["id"], id(SESSION, OWN).to_string());
        sources.insert(parent["sourceEntity"].as_str().unwrap().to_owned());
    }

    // A deleted child leaves only its parent's event, without a source.
    for number in rows {
        AiAttachmentRecord::delete_by_id(&db, &id(ATTACHMENT, number))
            .await
            .unwrap();
    }
    loop {
        let parent = next(&mut session).await;
        assert_eq!(parent["id"], id(SESSION, OWN).to_string());
        if parent["sourceEntity"].is_null() {
            assert!(parent["sourceId"].is_null());
            break;
        }
    }
}
