//! Entity and row policy for the read-only AI projection entities.

use std::any::Any;
use std::sync::Arc;

use crate::principal_projection::{
    AiCurrentPrincipalResolver, refuse_delegated_request, resolve_current_reference,
    resolved_identity_matches,
};
use agql_auth::{AuthPrincipal, CurrentPrincipalResolver};
use graphql_orm::db::Database;
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::auth::{AuthorizationMode, PolicyAuthority};
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{
    EntityAccessKind, EntityAccessSurface, EntityPolicy, PostImageReader, ReadPredicate,
    ReadPredicateOp, ReadVisibility, ReadVisibilityCapability, RelationReadScope,
    RelationTransition, RowPolicy, SqlValue,
};
use graphql_orm::uuid::Uuid;

use super::entities::{
    AiApprovalSummary, AiAttachmentSummary, AiMessageSummary, AiRunSummary, AiSessionSummary,
};
use crate::persistence::AiSessionRecord;
use crate::{
    AiAccessPolicy, AiApprovalAccessPolicy, AiApprovalAction, AiOrmBackend, AiSessionAction,
    AiSessionId,
};

type Backend = AiOrmBackend;

/// The projection entities this policy decides, by generated entity name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Projection {
    Session,
    Run,
    Message,
    Attachment,
    Approval,
}

impl Projection {
    // A propagated event checks its source through the target's handle. In a
    // composed schema, authorization on that handle alone does not establish
    // that the source belongs to the same set (or was mounted at all).
    fn bound_to(self, ctx: &async_graphql::Context<'_>, db: &Database<Backend>) -> bool {
        use graphql_orm::db::request_entity_database_opt;

        let bound = match self {
            Self::Session => request_entity_database_opt::<AiSessionSummary, Backend>(ctx),
            Self::Run => request_entity_database_opt::<AiRunSummary, Backend>(ctx),
            Self::Message => request_entity_database_opt::<AiMessageSummary, Backend>(ctx),
            Self::Attachment => request_entity_database_opt::<AiAttachmentSummary, Backend>(ctx),
            Self::Approval => request_entity_database_opt::<AiApprovalSummary, Backend>(ctx),
        };
        bound.is_some_and(|handle| std::ptr::eq(handle, db))
    }

    fn of(entity_name: &str) -> Option<Self> {
        match entity_name {
            "AiSessionSummary" => Some(Self::Session),
            "AiRunSummary" => Some(Self::Run),
            "AiMessageSummary" => Some(Self::Message),
            "AiApprovalSummary" => Some(Self::Approval),
            "AiAttachmentSummary" => Some(Self::Attachment),
            _ => None,
        }
    }
}

/// Session lifecycle states a projection reader may see. Deleting and purged
/// sessions are hidden, as on the existing session roots.
pub(super) const VISIBLE_SESSION_STATES: [&str; 2] = ["active", "archived"];

/// Host authorities shared by both halves of [`AiProjectionPolicy::install_with`].
///
/// Start with [`Self::new`]. Use [`Self::with_changed_subscriptions`] to
/// install a guarded resolver for subscription admission and delivery.
#[derive(Clone)]
pub struct AiProjectionPolicyConfig {
    /// Required for every projection, including approval summaries.
    pub access: Arc<dyn AiAccessPolicy>,
    /// Additional owner-only approval read gate. When absent, approval roots
    /// and relations fail with `AUTHORIZATION_MISCONFIGURED`.
    pub approvals: Option<Arc<dyn AiApprovalAccessPolicy>>,
    // Both policy halves retain only the guarded handle.
    principal_resolver: Option<AiCurrentPrincipalResolver>,
}

impl AiProjectionPolicyConfig {
    /// Enables session, run, message and attachment reads under `access`.
    pub fn new(access: Arc<dyn AiAccessPolicy>) -> Self {
        Self {
            access,
            approvals: None,
            principal_resolver: None,
        }
    }

    /// Enables owner-only lifecycle reads using [`AiApprovalAction::Read`].
    ///
    /// Summaries never open protected previews or bindings and never call
    /// [`AiApprovalAccessPolicy::can_access_bound_approval`]. Leave this unset
    /// and use `aiApprovals` for bound-resource checks or non-owner approvers.
    /// Decision and revocation commands remain separate.
    #[must_use]
    pub fn with_approvals(mut self, approvals: Arc<dyn AiApprovalAccessPolicy>) -> Self {
        self.approvals = Some(approvals);
        self
    }

    /// Enables `Changed` for the configured projections. Subscription decisions
    /// resolve the original request reference afresh, with no outage grace period.
    #[must_use]
    pub fn with_changed_subscriptions(
        mut self,
        resolver: Arc<dyn CurrentPrincipalResolver>,
    ) -> Self {
        self.principal_resolver = Some(resolver.into());
        self
    }

    fn check_configured(&self, projection: Projection) -> async_graphql::Result<()> {
        if projection == Projection::Approval && self.approvals.is_none() {
            return Err(misconfigured());
        }
        Ok(())
    }
}

/// Entity and row policy for the policy-safe AI projection entities
/// ([`crate::AiSessionSummary`], [`crate::AiRunSummary`],
/// [`crate::AiMessageSummary`], [`crate::AiAttachmentSummary`] and
/// [`crate::AiApprovalSummary`]), wrapped
/// around the host's own policy.
///
/// A `Database` holds one entity policy and one row policy. Install this
/// wrapper in both positions, each around the host's policy of that kind:
/// it answers every decision about the projection entities itself and
/// forwards every other decision, with its authority, to `inner` unchanged.
///
/// For the projection entities it proves, on every request:
///
/// - **Entity:** only reads by an authenticated, non-delegated
///   [`AuthPrincipal`] in the GraphQL request data, on a generated query root
///   or relation field, or a configured subscription. Writes, repository reads and calls
///   without a request are refused.
/// - **Rows, in SQL** (`ReadVisibility::Prefilter`): a session row must be
///   owned by the caller's principal class and subject, not deleted, and
///   `active` or `archived`. If the caller has a tenant claim, the session must
///   name exactly that tenant. A run, message or approval row must belong to such a
///   session. An attachment row must be owned by the caller, not deleted,
///   and belong to such a session. The predicate is applied before paging
///   and counts, on root reads and relation traversal alike, so a parent
///   never discloses a child its own policy hides.
/// - **Rows, per row** (`can_read_row`): the same ownership and tenant match
///   again, then the host [`AiAccessPolicy`] must allow both
///   [`AiSessionAction::Read`] on the session and on its stored scope
///   (including its tenant), evaluated against the current request principal.
///   Approval reads also require [`AiApprovalAction::Read`] on the stored
///   scope and session. A denied row is absent, exactly like a missing one.
///
/// For a principal without a tenant claim, which includes every API token,
/// the policy adds no tenant restriction. The host's `can_access_scope` must
/// then decide on the tenant of the stored scope.
///
/// Hosts supply a current principal for queries and relations. Subscriptions
/// also rehydrate at every authority, visibility and row check. Because rows are decided per row, generated list roots and
/// to-many relations need the host's `AuthorizedScanConfig`; without it they
/// fail closed with `AUTHORIZATION_MISCONFIGURED`. Generated Keyset roots are
/// not declared, and the policy declares
/// [`ReadVisibilityCapability::ResidualOnly`] for the projections.
///
/// # Wiring
///
/// Use [`AiProjectionPolicy::install_with`] for approval reads or
/// [`AiProjectionPolicy::install`] without them. Both fill both slots in one
/// call. Each half also checks, on every projection decision, that it is not
/// running alone, and fails closed with `AUTHORIZATION_MISCONFIGURED`
/// otherwise:
///
/// - Both halves refuse every projection decision under
///   `AuthorizationMode::LegacyPermissive`, where the ORM requires no
///   provider for a declared policy key.
/// - The entity half refuses unless the installed row policy is this
///   wrapper (it declares `ResidualOnly` for the projection and answers the
///   wrapper's private wiring probe). A host row policy left unwrapped would
///   otherwise decide projection rows by itself.
/// - The row half refuses when no entity policy is installed.
///
/// Under `LegacyPermissive` with neither half installed, no code of this
/// crate runs for the projections, so never list them in a schema whose
/// handle uses that mode.
pub struct AiProjectionPolicy<H> {
    config: AiProjectionPolicyConfig,
    inner: H,
}

impl<H> AiProjectionPolicy<H> {
    /// Wraps the host's entity or row policy `inner`, deciding the AI
    /// projection entities with `access_policy`.
    pub fn new(access_policy: Arc<dyn AiAccessPolicy>, inner: H) -> Self {
        Self {
            config: AiProjectionPolicyConfig::new(access_policy),
            inner,
        }
    }

    /// The wrapped host policy.
    pub fn inner(&self) -> &H {
        &self.inner
    }
}

/// Why [`AiProjectionPolicy::install`] refused a database handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum AiProjectionPolicyError {
    /// The handle uses `AuthorizationMode::LegacyPermissive`, under which the
    /// ORM requires no policy provider for a declared policy key. The
    /// projections refuse every read in that mode.
    #[error("AI projections cannot be served under AuthorizationMode::LegacyPermissive")]
    LegacyPermissive,
}

impl AiProjectionPolicy<()> {
    /// Installs the wrapper as both the entity policy and the row policy of
    /// `database`, around the host's own `host_entity_policy` and
    /// `host_row_policy`, deciding the projections with `access_policy`.
    ///
    /// Filling both slots in one call is the supported wiring: either half
    /// alone fails closed. Install it after any other change to the entity or
    /// row policy of the handle, because a later `set_entity_policy` or
    /// `set_row_policy` replaces this wrapper.
    ///
    /// # Errors
    ///
    /// Returns [`AiProjectionPolicyError::LegacyPermissive`], leaving the
    /// handle unchanged, when `database` uses
    /// `AuthorizationMode::LegacyPermissive`.
    pub fn install<E, R>(
        database: &mut Database<Backend>,
        access_policy: Arc<dyn AiAccessPolicy>,
        host_entity_policy: E,
        host_row_policy: R,
    ) -> Result<(), AiProjectionPolicyError>
    where
        E: EntityPolicy<Backend> + 'static,
        R: RowPolicy<Backend> + 'static,
    {
        Self::install_with(
            database,
            AiProjectionPolicyConfig::new(access_policy),
            host_entity_policy,
            host_row_policy,
        )
    }

    /// Installs both policy halves with the selected host authorities.
    ///
    /// Use [`AiProjectionPolicyConfig::with_approvals`] only when the coarse
    /// approval read gate suffices for owner-only lifecycle metadata.
    ///
    /// For [subscriptions](AiProjectionPolicyConfig::with_changed_subscriptions),
    /// derive the host, custody writer and composed `ai` handles from the same
    /// `Database::connect` so they share `EventSenders`. Install before serving.
    /// Enabling a companion lasts for the lifetime of the shared bus.
    ///
    /// # Errors
    ///
    /// Returns [`AiProjectionPolicyError::LegacyPermissive`] without changing
    /// a handle using `AuthorizationMode::LegacyPermissive`.
    pub fn install_with<E, R>(
        database: &mut Database<Backend>,
        config: AiProjectionPolicyConfig,
        host_entity_policy: E,
        host_row_policy: R,
    ) -> Result<(), AiProjectionPolicyError>
    where
        E: EntityPolicy<Backend> + 'static,
        R: RowPolicy<Backend> + 'static,
    {
        if permissive(database) {
            return Err(AiProjectionPolicyError::LegacyPermissive);
        }
        if config.principal_resolver.is_some() {
            database.enable_changed_companion::<AiSessionSummary>();
            database.enable_changed_companion::<AiRunSummary>();
            database.enable_changed_companion::<AiMessageSummary>();
            database.enable_changed_companion::<AiAttachmentSummary>();
            if config.approvals.is_some() {
                database.enable_changed_companion::<AiApprovalSummary>();
            }
        }
        database.set_entity_policy(AiProjectionPolicy {
            config: config.clone(),
            inner: host_entity_policy,
        });
        database.set_row_policy(AiProjectionPolicy {
            config,
            inner: host_row_policy,
        });
        Ok(())
    }
}

impl<H: Clone> Clone for AiProjectionPolicy<H> {
    fn clone(&self) -> Self {
        Self {
            config: self.config.clone(),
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

pub(super) fn forbidden() -> async_graphql::Error {
    OrmPublicError::new(OrmErrorCode::Forbidden).into_graphql_error()
}

pub(super) fn misconfigured() -> async_graphql::Error {
    OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured).into_graphql_error()
}

/// An entity name no generated entity has. The row half of the wrapper
/// answers it with [`ReadVisibilityCapability::Complete`]; with
/// `ResidualOnly` for the projections, that identifies the row half, so the
/// entity half can refuse to run beside a host row policy that was left
/// unwrapped.
const ROW_HALF_PROBE: &str = "graphql_orm_ai::AiProjectionPolicy::row_half";

pub(super) fn permissive(db: &Database<Backend>) -> bool {
    db.authorization_mode() == AuthorizationMode::LegacyPermissive
}

/// The entity half decides a projection only beside the row half, and never
/// under `LegacyPermissive`.
fn entity_half_wired(
    db: &Database<Backend>,
    entity_name: &'static str,
    policy_key: Option<&'static str>,
) -> async_graphql::Result<()> {
    let row_half = db.row_policy().is_some_and(|row_policy| {
        row_policy.read_visibility_capability(entity_name, policy_key)
            == ReadVisibilityCapability::ResidualOnly
            && row_policy.read_visibility_capability(ROW_HALF_PROBE, None)
                == ReadVisibilityCapability::Complete
    });
    if permissive(db) || !row_half {
        return Err(misconfigured());
    }
    Ok(())
}

/// The row half decides a projection only beside an entity policy, and never
/// under `LegacyPermissive`.
fn row_half_wired(db: &Database<Backend>) -> async_graphql::Result<()> {
    if permissive(db) || db.entity_policy().is_none() {
        return Err(misconfigured());
    }
    Ok(())
}

impl AiProjectionPolicyConfig {
    // Never cache a resolved principal across decisions, even within one frame.
    async fn read_principal(
        &self,
        projection: Projection,
        ctx: Option<&async_graphql::Context<'_>>,
        db: &Database<Backend>,
        surface: EntityAccessSurface,
    ) -> async_graphql::Result<Option<AuthPrincipal>> {
        self.check_configured(projection)?;
        let resolver = match surface {
            EntityAccessSurface::GraphqlSubscription => {
                if !ctx.is_some_and(|ctx| projection.bound_to(ctx, db)) {
                    return Ok(None);
                }
                Some(self.principal_resolver.as_ref().ok_or_else(misconfigured)?)
            }
            EntityAccessSurface::GraphqlQuery | EntityAccessSurface::GraphqlRelation => None,
            _ => return Ok(None),
        };
        let Some(principal) = ctx.and_then(agql_auth::principal_from_ctx_opt) else {
            return Ok(None);
        };
        if refuse_delegated_request(&principal).is_err() {
            return Ok(None);
        }
        let Some(resolver) = resolver else {
            return Ok(Some(principal));
        };
        let reference = principal.reference();
        let resolved = resolve_current_reference(resolver, &reference)
            .await
            .map_err(|_| forbidden())?;
        if !resolved_identity_matches(&resolved, &reference)
            || refuse_delegated_request(resolved.principal()).is_err()
        {
            return Err(forbidden());
        }
        Ok(Some(resolved.principal().clone()))
    }
}

fn text(value: &str) -> SqlValue {
    SqlValue::String(value.to_owned())
}

/// Sessions the caller owns and may see, in SQL. Every projection is decided
/// through this predicate, so all of them share one tenant rule. The per-row
/// half is [`crate::orm_approvals::principal_tenant_permits`], which stays exact
/// where a collation treats distinct tenants as equal.
fn owned_sessions(principal: &AuthPrincipal) -> async_graphql::Result<ReadPredicate> {
    let (kind, subject) = crate::orm_support::principal_identity(principal);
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
    let sessions = ReadPredicate::column::<Backend, AiSessionSummary>(
        "owner_principal_kind",
        ReadPredicateOp::Eq,
        text(&kind),
    )?
    .and(ReadPredicate::column::<Backend, AiSessionSummary>(
        "owner_subject",
        ReadPredicateOp::Eq,
        text(subject),
    )?)?
    .and(ReadPredicate::is_null::<Backend, AiSessionSummary>(
        "deleted_at",
    )?)?
    .and(state)?;
    match principal.tenant_id() {
        Some(tenant) => sessions.and(ReadPredicate::column::<Backend, AiSessionSummary>(
            "tenant_id",
            ReadPredicateOp::Eq,
            text(tenant),
        )?),
        None => Ok(sessions),
    }
}

fn prefilter(
    projection: Projection,
    principal: &AuthPrincipal,
) -> async_graphql::Result<ReadPredicate> {
    let sessions = owned_sessions(principal)?;
    match projection {
        Projection::Session => Ok(sessions),
        Projection::Approval => ReadPredicate::related::<
            Backend,
            AiApprovalSummary,
            AiSessionSummary,
        >(&[("session_id", "id")], sessions),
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
        Projection::Attachment => {
            let (kind, subject) = crate::orm_support::principal_identity(principal);
            ReadPredicate::column::<Backend, AiAttachmentSummary>(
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
            >(&[("session_id", "id")], sessions)?)
        }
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
    /// Ownership, lifecycle, tenant and current host access to one session.
    async fn session_readable(
        &self,
        principal: &AuthPrincipal,
        session: SessionFacts<'_>,
        projection: Projection,
    ) -> bool {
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
        if !crate::orm_approvals::principal_tenant_permits(principal, &scope) {
            return false;
        }
        let session_id = AiSessionId(session.id);
        if !self
            .config
            .access
            .can_access_session(principal, session_id, AiSessionAction::Read)
            .await
            .is_allowed()
            || !self
                .config
                .access
                .can_access_scope(principal, &scope, AiSessionAction::Read)
                .await
                .is_allowed()
        {
            return false;
        }
        if projection == Projection::Approval {
            let Some(policy) = &self.config.approvals else {
                return false;
            };
            return policy
                .can_access_approval(principal, &scope, session_id, AiApprovalAction::Read)
                .await;
        }
        true
    }

    /// Looks up the parent session through the crate's custody handle.
    async fn parent_session_readable(
        &self,
        db: &Database<Backend>,
        principal: &AuthPrincipal,
        session_id: Uuid,
        projection: Projection,
    ) -> async_graphql::Result<bool> {
        let database = crate::custody_field_policy::custody_database(db.clone());
        let Some(session) = AiSessionRecord::find_by_id(&database, &session_id)
            .await
            .map_err(|error| OrmPublicError::from(error).into_graphql_error())?
        else {
            return Ok(false);
        };
        Ok(self
            .session_readable(principal, SessionFacts::from(&session), projection)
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
        row_half_wired(db)?;
        let Some(principal) = self
            .config
            .read_principal(projection, ctx, db, surface)
            .await?
        else {
            return Ok(false);
        };
        match projection {
            Projection::Session => match row.downcast_ref::<AiSessionSummary>() {
                Some(session) => Ok(self
                    .session_readable(&principal, SessionFacts::from(session), projection)
                    .await),
                None => Ok(false),
            },
            Projection::Approval => match row.downcast_ref::<AiApprovalSummary>() {
                Some(approval) => {
                    self.parent_session_readable(db, &principal, approval.session_id, projection)
                        .await
                }
                None => Ok(false),
            },
            Projection::Run => match row.downcast_ref::<AiRunSummary>() {
                Some(run) => {
                    self.parent_session_readable(db, &principal, run.session_id, projection)
                        .await
                }
                None => Ok(false),
            },
            Projection::Message => match row.downcast_ref::<AiMessageSummary>() {
                Some(message) => {
                    self.parent_session_readable(db, &principal, message.session_id, projection)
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
                    self.parent_session_readable(db, &principal, attachment.session_id, projection)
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
        if let Some(projection) = Projection::of(entity_name) {
            return Box::pin(async move {
                entity_half_wired(db, entity_name, policy_key)?;
                Ok(kind == EntityAccessKind::Read
                    && self
                        .config
                        .read_principal(projection, ctx, db, surface)
                        .await?
                        .is_some())
            });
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
        if let Some(projection) = Projection::of(entity_name) {
            return Box::pin(async move {
                entity_half_wired(db, entity_name, policy_key)?;
                Ok(kind == EntityAccessKind::Read
                    && self
                        .config
                        .read_principal(projection, ctx, db, surface)
                        .await?
                        .is_some())
            });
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
        if entity_name == ROW_HALF_PROBE {
            return ReadVisibilityCapability::Complete;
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
            return Box::pin(async move {
                row_half_wired(db)?;
                let principal = self
                    .config
                    .read_principal(projection, ctx, db, surface)
                    .await?
                    .ok_or_else(forbidden)?;
                prefilter(projection, &principal).map(ReadVisibility::Prefilter)
            });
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
            return Box::pin(async move {
                row_half_wired(db)?;
                let principal = self
                    .config
                    .read_principal(projection, ctx, db, surface)
                    .await?
                    .ok_or_else(forbidden)?;
                prefilter(projection, &principal).map(ReadVisibility::Prefilter)
            });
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

    fn can_read_relation_transition<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a Database<Backend>,
        surface: EntityAccessSurface,
        transition: &'a RelationTransition,
        source_row: &'a (dyn Any + Send + Sync),
        former_target_row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        // Current visibility never authorizes disclosure of a historical edge.
        if Projection::of(transition.source_entity()).is_some()
            || Projection::of(transition.target_entity()).is_some()
        {
            return Box::pin(async { Ok(false) });
        }
        self.inner.can_read_relation_transition(
            ctx,
            db,
            surface,
            transition,
            source_row,
            former_target_row,
        )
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

    fn relation_read_predicate<'a>(
        &'a self,
        authority: PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a Database<Backend>,
        scope: RelationReadScope,
    ) -> BoxFuture<'a, async_graphql::Result<Option<ReadPredicate>>> {
        // Never leak host relation-predicate logic onto AI projection entities;
        // verify wrapper wiring and leave the projection's own read_visibility
        // and can_read_row authoritative.
        let projections = [
            Projection::of(scope.parent_entity()),
            Projection::of(scope.target_entity()),
        ];
        if projections.iter().any(Option::is_some) {
            return Box::pin(async move {
                row_half_wired(db)?;
                for projection in projections.into_iter().flatten() {
                    self.config.check_configured(projection)?;
                }
                Ok(None)
            });
        }
        self.inner
            .relation_read_predicate(authority, ctx, db, scope)
    }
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
                AiApprovalSummary::metadata().entity_name,
                Projection::Approval,
            ),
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
            AiApprovalSummary::metadata(),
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
