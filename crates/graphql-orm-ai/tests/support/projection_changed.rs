//! Shared checks against the actual session-service transaction and GraphQL stream.

use super::projection_fixtures::*;
use super::*;
use agql_auth::{AuthPrincipal, CurrentPrincipalResolver, PrincipalReference, ResolvedPrincipal};
use async_graphql::{Executor, Response};
use async_trait::async_trait;
use graphql_orm::futures::{StreamExt, future::BoxFuture, stream::BoxStream};
use graphql_orm::graphql::orm::{MutationContext, MutationEvent, MutationHook, MutationPhase};
use graphql_orm::graphql::subscriptions::SubscriptionEvent;
use graphql_orm::prelude::Database;
use serde_json::Value;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tokio::time::{Duration, timeout};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Resolver {
    deny_message_link: Arc<AtomicBool>,
    pub callers: Mutex<Vec<AuthPrincipal>>,
    pub failure: Mutex<Option<agql_auth::AuthError>>,
}

#[async_trait]
impl CurrentPrincipalResolver for Resolver {
    async fn resolve(
        &self,
        reference: &PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        match self.failure.lock().unwrap().as_ref() {
            Some(agql_auth::AuthError::AuthServiceUnavailable) => {
                return Err(agql_auth::AuthError::AuthServiceUnavailable);
            }
            Some(_) => return Err(agql_auth::AuthError::Forbidden),
            None => {}
        }
        let callers = self.callers.lock().unwrap();
        let caller = callers
            .iter()
            .find(|c| c.reference() == *reference)
            .or_else(|| callers.first())
            .unwrap()
            .clone();
        ResolvedPrincipal::new(reference.clone(), caller, time::OffsetDateTime::now_utc())
    }
}

// Deny only the propagation source relation, leaving the parent readable.
struct MessageLinkPolicy(Arc<AtomicBool>);

impl graphql_orm::graphql::orm::FieldPolicy<AiOrmBackend> for MessageLinkPolicy {
    fn can_read_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database<AiOrmBackend>,
        entity: &'static str,
        field: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        let denied = self.0.load(Ordering::SeqCst)
            && entity == "AiMessageSummary"
            && field.eq_ignore_ascii_case("session");
        Box::pin(async move { Ok(!denied) })
    }

    fn can_write_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database<AiOrmBackend>,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

pub(super) fn enable(
    db: &mut Database<AiOrmBackend>,
    access: Arc<SwitchableAccess>,
    resolver: Arc<Resolver>,
) {
    db.set_field_policy(MessageLinkPolicy(resolver.deny_message_link.clone()));
    AiProjectionPolicy::install_with(
        db,
        AiProjectionPolicyConfig::new(access.clone())
            .with_approvals(access)
            .with_changed_subscriptions(resolver),
        HostEntityPolicy,
        HostRowPolicy,
    )
    .unwrap();
}

// The service writer is independent of the subscriber's switchable read gates.
struct Writer;

#[async_trait]
impl AiAccessPolicy for Writer {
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
        _: AiSessionId,
        _: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("test", "v1")
    }
}

#[async_trait]
impl AiContentProtectionPolicyResolver for Writer {
    async fn resolve(
        &self,
        _: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        Ok(AiContentProtectionPolicy {
            scope: scope.clone(),
            mode: AiContentProtectionMode::DatabaseManaged,
            key_policy_reference: None,
            version: 1,
            ready: true,
        })
    }
}

pub(super) fn writer(db: &Database<AiOrmBackend>) -> OrmAiSessionService {
    OrmAiSessionService::new(
        db.clone(),
        Arc::new(Writer),
        Arc::new(Writer),
        Arc::new(DatabaseManagedContentProtector),
    )
}

pub(super) async fn create(sessions: &OrmAiSessionService, owner: &AuthPrincipal) -> Uuid {
    sessions
        .create_session(
            owner,
            CreateAiSessionInput {
                execution_selection: None,
                scope: AiScopeInput {
                    kind: "project".into(),
                    id: "s1".into(),
                    tenant_id: Some("tenant-1".into()),
                },
                title: Some("Conversation".into()),
            },
        )
        .await
        .unwrap()
        .id
}

pub(super) fn message_input(session_id: Uuid) -> SendAiMessageInput {
    SendAiMessageInput {
        session_id,
        text: "Protected text".into(),
        attachment_ids: vec![],
        client_message_id: Uuid::new_v4(),
        references: vec![],
    }
}

pub(super) type Frames = BoxStream<'static, Response>;

pub(super) async fn subscribe(
    schema: &impl Executor,
    caller: AuthPrincipal,
    view: &str,
    key: Option<Uuid>,
) -> Frames {
    let key = key.map_or_else(String::new, |id| format!("(key: \"{id}\")"));
    let request = as_principal(
        &format!(
            "subscription {{ {view}Changed{key} {{ action changeKind id sourceEntity sourceId path {view} {{ id }} }} }}"
        ),
        caller,
    );
    let mut stream = schema.execute_stream(request, None);
    // Drive lazy registration before the write.
    assert!(graphql_orm::futures::poll!(stream.next()).is_pending());
    stream
}

pub(super) async fn next(stream: &mut Frames) -> Value {
    let result = timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("missing frame")
        .expect("stream ended");
    let data = ok_json(result);
    data.as_object().unwrap().values().next().unwrap().clone()
}

pub(super) async fn quiet(stream: &mut Frames) {
    if let Ok(frame) = timeout(Duration::from_millis(150), stream.next()).await {
        panic!("unexpected frame: {frame:?}");
    }
}

struct AbortRun;

impl MutationHook<AiOrmBackend> for AbortRun {
    fn on_mutation<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a mut MutationContext<'_, AiOrmBackend>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            if event.phase == MutationPhase::After && event.entity_name == "AiRunRecord" {
                return Err(async_graphql::Error::new("abort after message"));
            }
            Ok(())
        })
    }
}

pub(super) async fn service_changes(
    schema: &impl Executor,
    db: &Database<AiOrmBackend>,
    access: &SwitchableAccess,
    resolver: &Resolver,
) {
    let owner = principal("alice");
    resolver.callers.lock().unwrap().push(owner.clone());
    let sessions = writer(db);
    let mut session = subscribe(schema, owner.clone(), "aiSessionSummary", None).await;
    let id = create(&sessions, &owner).await;
    let direct = next(&mut session).await;
    assert_eq!(direct["changeKind"], "DIRECT");
    assert_eq!(direct["aiSessionSummary"]["id"], id.to_string());
    let mut message = subscribe(schema, owner.clone(), "aiMessageSummary", None).await;
    let mut run = subscribe(schema, owner.clone(), "aiRunSummary", None).await;
    let mut abort = db.clone();
    abort.set_mutation_hook(AbortRun);
    let mut queued = db
        .ensure_event_sender::<SubscriptionEvent<AiSessionSummaryChangedEvent, AiOrmBackend>>()
        .subscribe();
    assert!(
        writer(&abort)
            .send_message(&owner, message_input(id))
            .await
            .is_err()
    );
    assert!(queued.try_recv().is_err());
    quiet(&mut session).await;
    quiet(&mut message).await;

    let sent = sessions
        .send_message(&owner, message_input(id))
        .await
        .unwrap();
    for (stream, key) in [(&mut message, sent.message_id), (&mut run, sent.run_id)] {
        let frame = next(stream).await;
        assert_eq!(frame["changeKind"], "DIRECT");
        assert_eq!(frame["id"], key.to_string());
    }
    let mut sources = std::collections::BTreeSet::new();
    for _ in 0..3 {
        let frame = next(&mut session).await;
        assert_eq!(frame["id"], id.to_string());
        if frame["changeKind"] == "PROPAGATED" {
            assert_eq!(frame["action"], "UPDATED");
            let source = frame["sourceEntity"].as_str().unwrap();
            let key = if source == "AiMessageSummary" {
                sent.message_id
            } else {
                sent.run_id
            };
            assert_eq!(frame["sourceId"], key.to_string());
            sources.insert(source.to_owned());
        }
    }
    assert_eq!(
        sources,
        ["AiMessageSummary".to_owned(), "AiRunSummary".to_owned()].into()
    );

    // A revoked source relation must suppress just its own parent event.
    let restricted = create(&sessions, &owner).await;
    assert_eq!(next(&mut session).await["id"], restricted.to_string());
    resolver.deny_message_link.store(true, Ordering::SeqCst);
    let sent = sessions
        .send_message(&owner, message_input(restricted))
        .await
        .unwrap();
    assert_eq!(next(&mut message).await["id"], sent.message_id.to_string());
    assert_eq!(next(&mut run).await["id"], sent.run_id.to_string());
    let mut readable = [next(&mut session).await, next(&mut session).await];
    readable.sort_by_key(|frame| frame["sourceEntity"].is_string());
    assert_eq!(readable[0]["changeKind"], "DIRECT");
    assert_eq!(readable[1]["sourceEntity"], "AiRunSummary");
    quiet(&mut session).await;
    resolver.deny_message_link.store(false, Ordering::SeqCst);

    let denied = create(&sessions, &owner).await;
    assert_eq!(next(&mut session).await["id"], denied.to_string());
    access.denied_sessions.lock().unwrap().insert(denied);
    sessions
        .send_message(&owner, message_input(denied))
        .await
        .unwrap();
    quiet(&mut session).await;
    quiet(&mut message).await;
    quiet(&mut run).await;
}
