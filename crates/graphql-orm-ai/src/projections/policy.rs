//! Entity and row policy for the read-only AI projection entities.

use std::any::Any;
use std::sync::Arc;

use agql_auth::AuthPrincipal;
use graphql_orm::db::Database;
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::auth::PolicyAuthority;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{
    EntityAccessKind, EntityAccessSurface, EntityPolicy, PostImageReader, ReadPredicate,
    ReadPredicateOp, ReadVisibility, ReadVisibilityCapability, RowPolicy, SqlValue,
};
use graphql_orm::uuid::Uuid;

use super::entities::{AiAttachmentSummary, AiMessageSummary, AiRunSummary, AiSessionSummary};
use crate::persistence::AiSessionRecord;
use crate::{AiAccessPolicy, AiOrmBackend, AiSessionAction, AiSessionId};

type Backend = AiOrmBackend;

/// The projection entities this policy decides, by generated entity name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Projection {
    Session,
    Run,
    Message,
    Attachment,
}

impl Projection {
    fn of(entity_name: &str) -> Option<Self> {
        match entity_name {
            "AiSessionSummary" => Some(Self::Session),
            "AiRunSummary" => Some(Self::Run),
            "AiMessageSummary" => Some(Self::Message),
            "AiAttachmentSummary" => Some(Self::Attachment),
            _ => None,
        }
    }
}

/// Session lifecycle states a projection reader may see. Deleting and purged
/// sessions are hidden, as on the existing session roots.
const VISIBLE_SESSION_STATES: [&str; 2] = ["active", "archived"];

/// Entity and row policy for the policy-safe AI projection entities
/// ([`crate::AiSessionSummary`], [`crate::AiRunSummary`],
/// [`crate::AiMessageSummary`] and [`crate::AiAttachmentSummary`]), wrapped
/// around the host's own policy.
///
/// A `Database` holds one entity policy and one row policy. Install this
/// wrapper in both positions, each around the host's policy of that kind:
/// it answers every decision about the four projection entities itself and
/// forwards every other decision, with its authority, to `inner` unchanged.
///
/// For the projection entities it proves, on every request:
///
/// - **Entity:** only reads by an authenticated, non-delegated
///   [`AuthPrincipal`] in the GraphQL request data, on a generated query root
///   or relation field. Writes, subscriptions, repository reads and calls
///   without a request are refused.
/// - **Rows, in SQL** (`ReadVisibility::Prefilter`): a session row must be
///   owned by the caller's principal class and subject, not deleted, and
///   `active` or `archived`. A run or message row must belong to such a
///   session. An attachment row must be owned by the caller, not deleted,
///   and belong to such a session. The predicate is applied before paging
///   and counts, on root reads and relation traversal alike, so a parent
///   never discloses a child its own policy hides.
/// - **Rows, per row** (`can_read_row`): the same ownership again, then the
///   host [`AiAccessPolicy`] must allow both [`AiSessionAction::Read`] on the
///   session and on its stored scope (including its tenant), evaluated
///   against the current request principal. A denied row is absent, exactly
///   like a missing one.
///
/// It does not prove that the principal in the request is current: hosts
/// rehydrate it from the authentication layer before execution, as for every
/// other AI root. Because rows are decided per row, generated list roots and
/// to-many relations need the host's `AuthorizedScanConfig`; without it they
/// fail closed with `AUTHORIZATION_MISCONFIGURED`. Generated Keyset roots are
/// not declared, and the policy declares
/// [`ReadVisibilityCapability::ResidualOnly`] for the projections.
///
/// Under `AuthorizationMode::LegacyPermissive` the ORM does not require these
/// providers at all, so the projections must not be exposed in that mode.
pub struct AiProjectionPolicy<H> {
    access_policy: Arc<dyn AiAccessPolicy>,
    inner: H,
}

impl<H> AiProjectionPolicy<H> {
    /// Wraps the host's entity or row policy `inner`, deciding the AI
    /// projection entities with `access_policy`.
    pub fn new(access_policy: Arc<dyn AiAccessPolicy>, inner: H) -> Self {
        Self {
            access_policy,
            inner,
        }
    }

    /// The wrapped host policy.
    pub fn inner(&self) -> &H {
        &self.inner
    }
}

impl<H: Clone> Clone for AiProjectionPolicy<H> {
    fn clone(&self) -> Self {
        Self {
            access_policy: Arc::clone(&self.access_policy),
            inner: self.inner.clone(),
        }
    }
}

impl<H> std::fmt::Debug for AiProjectionPolicy<H> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiProjectionPolicy")
            .finish_non_exhaustive()
    }
}

fn forbidden() -> async_graphql::Error {
    OrmPublicError::new(OrmErrorCode::Forbidden).into_graphql_error()
}

/// The admitted request principal, or `None` without a request, without a
/// principal, or for a delegated credential.
fn admitted_principal(ctx: Option<&async_graphql::Context<'_>>) -> Option<AuthPrincipal> {
    let principal = agql_auth::principal_from_ctx_opt(ctx?)?;
    crate::principal_projection::refuse_delegated_request(&principal).ok()?;
    Some(principal)
}

fn admits_entity(
    ctx: Option<&async_graphql::Context<'_>>,
    kind: EntityAccessKind,
    surface: EntityAccessSurface,
) -> bool {
    kind == EntityAccessKind::Read
        && matches!(
            surface,
            EntityAccessSurface::GraphqlQuery | EntityAccessSurface::GraphqlRelation
        )
        && admitted_principal(ctx).is_some()
}

fn text(value: &str) -> SqlValue {
    SqlValue::String(value.to_owned())
}

/// Sessions the caller owns and may see, in SQL.
fn owned_sessions(kind: &str, subject: &str) -> async_graphql::Result<ReadPredicate> {
    let [first, second] = VISIBLE_SESSION_STATES;
    let state = ReadPredicate::column::<Backend, AiSessionSummary>(
        "state",
        ReadPredicateOp::Eq,
        text(first),
    )?
    .or(ReadPredicate::column::<Backend, AiSessionSummary>(
        "state",
        ReadPredicateOp::Eq,
        text(second),
    )?)?;
    ReadPredicate::column::<Backend, AiSessionSummary>(
        "owner_principal_kind",
        ReadPredicateOp::Eq,
        text(kind),
    )?
    .and(ReadPredicate::column::<Backend, AiSessionSummary>(
        "owner_subject",
        ReadPredicateOp::Eq,
        text(subject),
    )?)?
    .and(ReadPredicate::is_null::<Backend, AiSessionSummary>(
        "deleted_at",
    )?)?
    .and(state)
}

fn prefilter(
    projection: Projection,
    principal: &AuthPrincipal,
) -> async_graphql::Result<ReadPredicate> {
    let (kind, subject) = crate::orm_support::principal_identity(principal);
    let sessions = owned_sessions(&kind, subject)?;
    match projection {
        Projection::Session => Ok(sessions),
        Projection::Run => ReadPredicate::related::<Backend, AiRunSummary, AiSessionSummary>(
            &[("session_id", "id")],
            sessions,
        ),
        Projection::Message => {
            ReadPredicate::related::<Backend, AiMessageSummary, AiSessionSummary>(
                &[("session_id", "id")],
                sessions,
            )
        }
        Projection::Attachment => ReadPredicate::column::<Backend, AiAttachmentSummary>(
            "owner_principal_kind",
            ReadPredicateOp::Eq,
            text(&kind),
        )?
        .and(ReadPredicate::column::<Backend, AiAttachmentSummary>(
            "owner_subject",
            ReadPredicateOp::Eq,
            text(subject),
        )?)?
        .and(ReadPredicate::is_null::<Backend, AiAttachmentSummary>(
            "deleted_at",
        )?)?
        .and(ReadPredicate::related::<
            Backend,
            AiAttachmentSummary,
            AiSessionSummary,
        >(&[("session_id", "id")], sessions)?),
    }
}

/// The session facts the per-row decision needs.
struct SessionFacts<'a> {
    id: Uuid,
    owner_principal_kind: &'a str,
    owner_subject: &'a str,
    tenant_id: Option<&'a str>,
    scope_kind: &'a str,
    scope_id: &'a str,
    state: &'a str,
    deleted: bool,
}

impl<'a> From<&'a AiSessionSummary> for SessionFacts<'a> {
    fn from(session: &'a AiSessionSummary) -> Self {
        Self {
            id: session.id,
            owner_principal_kind: &session.owner_principal_kind,
            owner_subject: &session.owner_subject,
            tenant_id: session.tenant_id.as_deref(),
            scope_kind: &session.scope_kind,
            scope_id: &session.scope_id,
            state: &session.state,
            deleted: session.deleted_at.is_some(),
        }
    }
}

impl<'a> From<&'a AiSessionRecord> for SessionFacts<'a> {
    fn from(session: &'a AiSessionRecord) -> Self {
        Self {
            id: session.id,
            owner_principal_kind: &session.owner_principal_kind,
            owner_subject: &session.owner_subject,
            tenant_id: session.tenant_id.as_deref(),
            scope_kind: &session.scope_kind,
            scope_id: &session.scope_id,
            state: &session.state,
            deleted: session.deleted_at.is_some(),
        }
    }
}

fn owns(principal: &AuthPrincipal, kind: &str, subject: &str) -> bool {
    let (principal_kind, principal_subject) = crate::orm_support::principal_identity(principal);
    principal_kind == kind && principal_subject == subject
}

impl<H> AiProjectionPolicy<H> {
    /// Ownership, lifecycle and current host access to one session.
    async fn session_readable(&self, principal: &AuthPrincipal, session: SessionFacts<'_>) -> bool {
        if session.deleted
            || !VISIBLE_SESSION_STATES.contains(&session.state)
            || !owns(
                principal,
                session.owner_principal_kind,
                session.owner_subject,
            )
        {
            return false;
        }
        let scope = crate::orm_support::stored_scope(
            session.scope_kind,
            session.scope_id,
            session.tenant_id,
        );
        self.access_policy
            .can_access_session(principal, AiSessionId(session.id), AiSessionAction::Read)
            .await
            .is_allowed()
            && self
                .access_policy
                .can_access_scope(principal, &scope, AiSessionAction::Read)
                .await
                .is_allowed()
    }

    /// Looks up the parent session through the crate's custody handle.
    async fn parent_session_readable(
        &self,
        db: &Database<Backend>,
        principal: &AuthPrincipal,
        session_id: Uuid,
    ) -> async_graphql::Result<bool> {
        let database = crate::custody_field_policy::custody_database(db.clone());
        let Some(session) = AiSessionRecord::find_by_id(&database, &session_id)
            .await
            .map_err(|error| OrmPublicError::from(error).into_graphql_error())?
        else {
            return Ok(false);
        };
        Ok(self
            .session_readable(principal, SessionFacts::from(&session))
            .await)
    }

    async fn row_readable(
        &self,
        projection: Projection,
        ctx: Option<&async_graphql::Context<'_>>,
        db: &Database<Backend>,
        surface: EntityAccessSurface,
        row: &(dyn Any + Send + Sync),
    ) -> async_graphql::Result<bool> {
        if !admits_entity(ctx, EntityAccessKind::Read, surface) {
            return Ok(false);
        }
        let Some(principal) = admitted_principal(ctx) else {
            return Ok(false);
        };
        match projection {
            Projection::Session => match row.downcast_ref::<AiSessionSummary>() {
                Some(session) => Ok(self
                    .session_readable(&principal, SessionFacts::from(session))
                    .await),
                None => Ok(false),
            },
            Projection::Run => match row.downcast_ref::<AiRunSummary>() {
                Some(run) => {
                    self.parent_session_readable(db, &principal, run.session_id)
                        .await
                }
                None => Ok(false),
            },
            Projection::Message => match row.downcast_ref::<AiMessageSummary>() {
                Some(message) => {
                    self.parent_session_readable(db, &principal, message.session_id)
                        .await
                }
                None => Ok(false),
            },
            Projection::Attachment => match row.downcast_ref::<AiAttachmentSummary>() {
                Some(attachment)
                    if attachment.deleted_at.is_none()
                        && owns(
                            &principal,
                            &attachment.owner_principal_kind,
                            &attachment.owner_subject,
                        ) =>
                {
                    self.parent_session_readable(db, &principal, attachment.session_id)
                        .await
                }
                _ => Ok(false),
            },
        }
    }
}

impl<H: EntityPolicy<Backend>> EntityPolicy<Backend> for AiProjectionPolicy<H> {
    fn can_access_entity<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a Database<Backend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        if Projection::of(entity_name).is_some() {
            return Box::pin(async move { Ok(admits_entity(ctx, kind, surface)) });
        }
        self.inner
            .can_access_entity(ctx, db, entity_name, policy_key, kind, surface)
    }

    fn can_access_entity_with_authority<'a>(
        &'a self,
        authority: PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a Database<Backend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        if Projection::of(entity_name).is_some() {
            return Box::pin(async move { Ok(admits_entity(ctx, kind, surface)) });
        }
        self.inner.can_access_entity_with_authority(
            authority,
            ctx,
            db,
            entity_name,
            policy_key,
            kind,
            surface,
        )
    }
}

impl<H: RowPolicy<Backend>> RowPolicy<Backend> for AiProjectionPolicy<H> {
    fn read_visibility_capability(
        &self,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
    ) -> ReadVisibilityCapability {
        if Projection::of(entity_name).is_some() {
            return ReadVisibilityCapability::ResidualOnly;
        }
        self.inner
            .read_visibility_capability(entity_name, policy_key)
    }

    fn read_visibility<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a Database<Backend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        if let Some(projection) = Projection::of(entity_name) {
            return Box::pin(async move { projection_visibility(projection, ctx, surface) });
        }
        self.inner
            .read_visibility(ctx, db, entity_name, policy_key, surface)
    }

    fn read_visibility_with_authority<'a>(
        &'a self,
        authority: PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a Database<Backend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        if let Some(projection) = Projection::of(entity_name) {
            return Box::pin(async move { projection_visibility(projection, ctx, surface) });
        }
        self.inner.read_visibility_with_authority(
            authority,
            ctx,
            db,
            entity_name,
            policy_key,
            surface,
        )
    }

    fn can_read_row<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a Database<Backend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        if let Some(projection) = Projection::of(entity_name) {
            return Box::pin(self.row_readable(projection, ctx, db, surface, row));
        }
        self.inner
            .can_read_row(ctx, db, entity_name, policy_key, surface, row)
    }

    fn can_read_row_with_authority<'a>(
        &'a self,
        authority: PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a Database<Backend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        if let Some(projection) = Projection::of(entity_name) {
            return Box::pin(self.row_readable(projection, ctx, db, surface, row));
        }
        self.inner.can_read_row_with_authority(
            authority,
            ctx,
            db,
            entity_name,
            policy_key,
            surface,
            row,
        )
    }

    fn can_read_deleted_preimage<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a Database<Backend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        if Projection::of(entity_name).is_some() {
            return Box::pin(async { Ok(false) });
        }
        self.inner
            .can_read_deleted_preimage(ctx, db, entity_name, policy_key, surface, row)
    }

    fn can_write_row<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a Database<Backend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        if Projection::of(entity_name).is_some() {
            return Box::pin(async { Ok(false) });
        }
        self.inner
            .can_write_row(ctx, db, entity_name, policy_key, surface, row)
    }

    fn can_write_row_with_authority<'a>(
        &'a self,
        authority: PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a Database<Backend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        if Projection::of(entity_name).is_some() {
            return Box::pin(async { Ok(false) });
        }
        self.inner.can_write_row_with_authority(
            authority,
            ctx,
            db,
            entity_name,
            policy_key,
            surface,
            row,
        )
    }

    fn can_write_post_image<'a>(
        &'a self,
        authority: PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a Database<Backend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
        reader: PostImageReader<'a, '_, Backend>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        if Projection::of(entity_name).is_some() {
            return Box::pin(async { Ok(false) });
        }
        self.inner.can_write_post_image(
            authority,
            ctx,
            db,
            entity_name,
            policy_key,
            surface,
            row,
            reader,
        )
    }

    fn write_target_prefilter<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a Database<Backend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<Option<ReadPredicate>>> {
        if Projection::of(entity_name).is_some() {
            return Box::pin(async { Err(forbidden()) });
        }
        self.inner
            .write_target_prefilter(ctx, db, entity_name, policy_key, surface)
    }
}

fn projection_visibility(
    projection: Projection,
    ctx: Option<&async_graphql::Context<'_>>,
    surface: EntityAccessSurface,
) -> async_graphql::Result<ReadVisibility> {
    if !admits_entity(ctx, EntityAccessKind::Read, surface) {
        return Err(forbidden());
    }
    let principal = admitted_principal(ctx).ok_or_else(forbidden)?;
    prefilter(projection, &principal).map(ReadVisibility::Prefilter)
}

#[cfg(test)]
mod tests {
    use graphql_orm::graphql::orm::Entity;

    use super::*;

    #[test]
    fn projection_names_match_generated_entity_names() {
        for (name, projection) in [
            (
                AiSessionSummary::metadata().entity_name,
                Projection::Session,
            ),
            (AiRunSummary::metadata().entity_name, Projection::Run),
            (
                AiMessageSummary::metadata().entity_name,
                Projection::Message,
            ),
            (
                AiAttachmentSummary::metadata().entity_name,
                Projection::Attachment,
            ),
        ] {
            assert_eq!(Projection::of(name), Some(projection), "{name}");
        }
        assert_eq!(Projection::of("AiSessionRecord"), None);
    }

    #[test]
    fn projections_declare_the_documented_read_policy() {
        for metadata in [
            AiSessionSummary::metadata(),
            AiRunSummary::metadata(),
            AiMessageSummary::metadata(),
            AiAttachmentSummary::metadata(),
        ] {
            assert_eq!(
                metadata.read_policy,
                Some(super::super::entities::AI_PROJECTION_READ_POLICY),
                "{}",
                metadata.entity_name
            );
            assert_eq!(metadata.write_policy, None);
            assert!(!metadata.backup_enabled, "{}", metadata.entity_name);
        }
    }
}
