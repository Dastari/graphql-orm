//! Request principal and authorization-mode helpers for generated resolvers.

use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;

use graphql_orm_operation_catalog::GraphqlScopeMatchingMode;

/// Backend-neutral authentication assurance accepted by the host application.
///
/// This deliberately contains no token material. Optional bridge integrations
/// copy only validated, session-bound assurance facts into this value.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct AuthAssurance {
    /// Unix timestamp of the authentication or step-up event.
    pub authenticated_at: i64,
    /// Normalized authentication method references.
    pub methods: Vec<String>,
    /// Optional authentication context class reference.
    pub acr: Option<String>,
    /// Optional host/provider policy namespace.
    pub context: Option<String>,
    /// Whether the host accepted these facts as satisfying MFA policy.
    pub mfa_satisfied: bool,
}

/// Project-agnostic request principal understood by `graphql-orm`.
///
/// Applications inject this value into an `async-graphql` request with
/// `request.data(subject)`. Only this typed value authenticates a request;
/// other context data, such as a bare `String` id, is not read as a subject.
/// Use [`AuthSubject::new`] for a subject with only an id.
///
/// This type must never contain raw tokens, cookies, authorization headers, or
/// other secrets. Optional claim JSON is treated as application-owned metadata
/// and is redacted in [`Debug`] output.
#[derive(Clone, PartialEq, Eq)]
pub struct AuthSubject {
    /// Stable principal subject identifier (user id, service id, or machine id).
    pub id: String,
    /// Optional application user id when distinct from [`Self::id`].
    pub user_id: Option<String>,
    /// Application roles associated with the subject.
    pub roles: Vec<String>,
    /// Application scopes associated with the subject.
    pub scopes: Vec<String>,
    /// Optional tenant identifier for multi-tenant applications.
    pub tenant_id: Option<String>,
    /// Optional safe claim metadata (never tokens or secrets).
    pub claims: Option<serde_json::Value>,
    /// Optional token reference (`jti` or opaque token id), never the raw token.
    pub token_id: Option<String>,
    /// Optional session reference.
    pub session_id: Option<String>,
    /// Optional actor/on-behalf-of identity for delegation.
    pub actor_id: Option<String>,
    /// Optional organization identifier when distinct from tenant.
    pub organization_id: Option<String>,
    /// Optional authorization/audit correlation identifier.
    pub correlation_id: Option<String>,
    /// Optional host-accepted, session-bound authentication assurance.
    pub assurance: Option<AuthAssurance>,
}

impl fmt::Debug for AuthSubject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthSubject")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("roles_len", &self.roles.len())
            .field("scopes_len", &self.scopes.len())
            .field("tenant_id", &self.tenant_id)
            .field("claims", &self.claims.as_ref().map(|_| "[redacted]"))
            .field("token_id", &self.token_id)
            .field("session_id", &self.session_id)
            .field("actor_id", &self.actor_id)
            .field("organization_id", &self.organization_id)
            .field("correlation_id", &self.correlation_id)
            .field("assurance", &self.assurance)
            .finish()
    }
}

impl AuthSubject {
    /// Create a subject from an identifier with no roles, scopes, or tenant.
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            user_id: None,
            roles: Vec::new(),
            scopes: Vec::new(),
            tenant_id: None,
            claims: None,
            token_id: None,
            session_id: None,
            actor_id: None,
            organization_id: None,
            correlation_id: None,
            assurance: None,
        }
    }

    /// Create a subject from the historical four-field shape.
    ///
    /// Prefer [`Self::builder`] when setting token/session/actor metadata.
    pub fn from_parts(
        id: impl Into<String>,
        roles: Vec<String>,
        scopes: Vec<String>,
        tenant_id: Option<String>,
    ) -> Self {
        Self {
            id: id.into(),
            user_id: None,
            roles: dedupe_sorted(roles),
            scopes: dedupe_sorted(scopes),
            tenant_id,
            claims: None,
            token_id: None,
            session_id: None,
            actor_id: None,
            organization_id: None,
            correlation_id: None,
            assurance: None,
        }
    }

    /// Start a builder for a fully populated subject.
    pub fn builder(id: impl Into<String>) -> AuthSubjectBuilder {
        AuthSubjectBuilder {
            subject: Self::new(id),
        }
    }

    /// Alias for [`Self::id`] used by bridge/documentation code.
    pub fn subject(&self) -> &str {
        &self.id
    }

    /// Return true when the subject has the exact scope string.
    ///
    /// Scope comparison is case-sensitive.
    pub fn has_scope(&self, scope: &str) -> bool {
        self.scopes.iter().any(|candidate| candidate == scope)
    }

    /// Return true when the subject has any exact scope in `scopes`.
    pub fn has_any_scope(&self, scopes: &[&str]) -> bool {
        scopes.iter().any(|scope| self.has_scope(scope))
    }

    /// Return true when the subject has all exact scopes in `scopes`.
    pub fn has_all_scopes(&self, scopes: &[&str]) -> bool {
        scopes.iter().all(|scope| self.has_scope(scope))
    }

    /// Structural identity for authorization-aware batching and caching.
    ///
    /// Role and scope order is normalized. Every optional field and complete
    /// claim value participates; delimiters in user-provided strings are data.
    pub fn partition_key(&self) -> AuthPartitionKey {
        let mut roles = self.roles.clone();
        roles.sort();
        roles.dedup();
        let mut scopes = self.scopes.clone();
        scopes.sort();
        scopes.dedup();
        AuthPartitionKey(serde_json::json!([
            "subject-v2",
            self.id,
            self.user_id,
            self.tenant_id,
            self.organization_id,
            roles,
            scopes,
            self.token_id,
            self.session_id,
            self.actor_id,
            self.correlation_id,
            self.assurance,
            [self.claims.is_some(), self.claims]
        ]))
    }

    /// Versioned SHA-256 digest of the complete structural authorization key.
    ///
    /// Invalidate older external cache keys on upgrade. This opaque identifier
    /// contains no raw claims, but must still be treated as request metadata.
    pub fn canonical_key(&self) -> String {
        self.partition_key().canonical_key()
    }
}

/// Builder for [`AuthSubject`].
#[derive(Clone, Debug)]
pub struct AuthSubjectBuilder {
    subject: AuthSubject,
}

impl AuthSubjectBuilder {
    /// Set an application user id distinct from the subject id.
    pub fn user_id(mut self, user_id: impl Into<String>) -> Self {
        self.subject.user_id = Some(user_id.into());
        self
    }

    /// Replace roles (deduplicated deterministically).
    pub fn roles(mut self, roles: Vec<String>) -> Self {
        self.subject.roles = dedupe_sorted(roles);
        self
    }

    /// Replace scopes (deduplicated deterministically).
    pub fn scopes(mut self, scopes: Vec<String>) -> Self {
        self.subject.scopes = dedupe_sorted(scopes);
        self
    }

    /// Set tenant identifier.
    pub fn tenant_id(mut self, tenant_id: impl Into<String>) -> Self {
        self.subject.tenant_id = Some(tenant_id.into());
        self
    }

    /// Attach safe claim metadata.
    pub fn claims(mut self, claims: serde_json::Value) -> Self {
        self.subject.claims = Some(claims);
        self
    }

    /// Set a token reference (never a raw secret token).
    pub fn token_id(mut self, token_id: impl Into<String>) -> Self {
        self.subject.token_id = Some(token_id.into());
        self
    }

    /// Set a session reference.
    pub fn session_id(mut self, session_id: impl Into<String>) -> Self {
        self.subject.session_id = Some(session_id.into());
        self
    }

    /// Set an actor/on-behalf-of identity.
    pub fn actor_id(mut self, actor_id: impl Into<String>) -> Self {
        self.subject.actor_id = Some(actor_id.into());
        self
    }

    /// Set an organization identifier distinct from the tenant identifier.
    pub fn organization_id(mut self, organization_id: impl Into<String>) -> Self {
        self.subject.organization_id = Some(organization_id.into());
        self
    }

    /// Set an authorization/audit correlation identifier.
    pub fn correlation_id(mut self, correlation_id: impl Into<String>) -> Self {
        self.subject.correlation_id = Some(correlation_id.into());
        self
    }

    /// Attach validated, session-bound authentication assurance.
    pub fn assurance(mut self, assurance: AuthAssurance) -> Self {
        self.subject.assurance = Some(assurance);
        self
    }

    /// Finish building the subject.
    pub fn build(self) -> AuthSubject {
        self.subject
    }
}

/// Explicit authorization policy enforcement mode for generated runtime checks.
///
/// # Defaults
///
/// The default requires providers for declared policy keys. Unmarked operations
/// and tenant membership still need deliberate host policies. Sensitive apps
/// should select [`AuthorizationMode::ExplicitPolicyForAllExposedOperations`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AuthorizationMode {
    /// Missing providers allow access when no policy decision is available.
    ///
    /// Schema diagnostics still report declared policies without providers so
    /// applications can migrate safely.
    LegacyPermissive,
    /// Entities/fields that declare a policy key require a registered provider.
    ///
    /// Missing providers fail closed for those declared policy keys.
    #[default]
    DeclaredPoliciesRequired,
    /// Every exposed operation requires a registered entity policy decision.
    ///
    /// A missing entity provider denies the operation. A missing row provider
    /// denies rows for declared row policies. A declared field policy without a
    /// field provider is a configuration error.
    ExplicitPolicyForAllExposedOperations,
}

/// Deliberate system/internal access distinct from end-user principals.
///
/// Construct this only for trusted background jobs, migrations, and internal
/// tooling. Do not treat `None` as system authority.
#[derive(Clone, PartialEq, Eq)]
pub struct SystemAccess {
    /// Stable name for audit logs (for example `"backup-worker"`).
    pub name: String,
    /// Optional capability labels granted to this system context.
    pub capabilities: Vec<String>,
}

impl fmt::Debug for SystemAccess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SystemAccess")
            .field("name", &self.name)
            .field("capabilities", &self.capabilities)
            .finish()
    }
}

impl SystemAccess {
    /// Create a named system access context.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            capabilities: Vec::new(),
        }
    }

    /// Attach capability labels.
    pub fn with_capabilities(mut self, capabilities: Vec<String>) -> Self {
        self.capabilities = dedupe_sorted(capabilities);
        self
    }

    /// Return true when `capability` is present.
    pub fn has_capability(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|item| item == capability)
    }
}

/// Explicit repository/database access context.
///
/// Prefer this over optional `None` arguments so system authority is never
/// accidental.
#[derive(Clone, Copy, Debug)]
pub enum AccessContext<'a> {
    /// End-user or service principal mapped into a database auth context.
    Principal(&'a crate::graphql::orm::DbAuthContext),
    /// Deliberate system/internal access.
    System(&'a SystemAccess),
}

impl<'a> AccessContext<'a> {
    /// Return the principal context when this is principal access.
    pub fn principal(self) -> Option<&'a crate::graphql::orm::DbAuthContext> {
        match self {
            Self::Principal(context) => Some(context),
            Self::System(_) => None,
        }
    }

    /// Return the system context when this is system access.
    pub fn system(self) -> Option<&'a SystemAccess> {
        match self {
            Self::Principal(_) => None,
            Self::System(system) => Some(system),
        }
    }

    /// Tenant id for principal access, if present.
    pub fn tenant_id(self) -> Option<&'a str> {
        self.principal()
            .and_then(|context| context.tenant_id.as_deref())
    }
}

/// The authority of the GraphQL request whose generated mutation is running a
/// mutation hook, presented to entity and row policies for that hook's nested
/// writes and reads.
///
/// The ORM creates one only when the host opted in with
/// [`DatabaseBuilder::propagate_request_authority_to_hooks`](crate::db::DatabaseBuilder::propagate_request_authority_to_hooks),
/// when a generated GraphQL mutation whose request is admitted to write the
/// mutation's entity invokes the mutation hook. It is presented only on the
/// entity and row checks of operations that hook makes through its
/// [`MutationContext`](crate::graphql::orm::MutationContext), and it ends
/// when the hook invocation ends, including on an error or a dropped future:
/// every read checks that.
///
/// It is a typed copy of the request's identity, not the request: it holds no
/// GraphQL `Context` and cannot be cloned or constructed by host code. It
/// belongs to the transaction: no [`Database`](crate::db::Database) handle
/// carries it, so it is never presented by a repository call, another
/// transaction, a spawned task, a post-commit action or a later request.
///
/// It grants nothing by itself. A policy that does not read it decides as it
/// did before, and a policy that honours it applies the same checks it
/// applies to the request's own operations.
///
/// Revocation applies to this marker and its accessors: after the hook
/// invocation ends they return nothing and `Debug` prints no identity. A
/// policy callback that clones the [`AuthSubject`] or the accepted agql-auth
/// identity into state of its own keeps identity data only. The ORM never
/// reads authority from such a copy, so it cannot attach to a write, and a
/// host must not treat it as live authority either: decide on what the
/// accessors return at the time of each decision.
pub struct HookRequestAuthority {
    subject: Option<AuthSubject>,
    #[cfg(feature = "auth-agql")]
    agql_accepted: Option<crate::graphql::auth_agql::AgqlAcceptedRequest>,
    live: std::sync::atomic::AtomicBool,
}

impl fmt::Debug for HookRequestAuthority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The identity is printed only while the hook invocation is running.
        let live = self.is_live();
        let mut debug = f.debug_struct("HookRequestAuthority");
        if live {
            debug.field("subject", &self.subject);
        } else {
            debug.field("subject", &"[revoked]");
        }
        debug.field("live", &live).finish_non_exhaustive()
    }
}

impl HookRequestAuthority {
    /// Copy the identity a generated mutation's request presents.
    pub(crate) fn capture(ctx: &async_graphql::Context<'_>) -> Self {
        Self {
            subject: ctx.auth_subject_opt(),
            // A request whose accepted identity is absent or incoherent
            // presents none, so the bridge refuses the nested write.
            #[cfg(feature = "auth-agql")]
            agql_accepted: crate::graphql::auth_agql::AgqlAcceptedRequest::from_context(ctx)
                .ok()
                .cloned(),
            live: std::sync::atomic::AtomicBool::new(true),
        }
    }

    pub(crate) fn is_live(&self) -> bool {
        self.live.load(std::sync::atomic::Ordering::Acquire)
    }

    /// End the hook invocation this authority belongs to.
    pub(crate) fn revoke(&self) {
        self.live.store(false, std::sync::atomic::Ordering::Release);
    }

    /// The originating request's subject. `None` for a request that
    /// presented no [`AuthSubject`], and once the hook invocation has ended:
    /// liveness is checked on every call, so a reference kept across an
    /// `await` yields nothing after revocation.
    pub fn subject(&self) -> Option<&AuthSubject> {
        self.subject.as_ref().filter(|_| self.is_live())
    }

    /// The originating request's accepted agql-auth identity, when the
    /// request carried one that passed
    /// [`AgqlAcceptedRequest::from_context`](crate::graphql::auth_agql::AgqlAcceptedRequest::from_context).
    /// It was accepted when the hook was invoked; current authority must
    /// still be revalidated for every decision made on it. `None` once the
    /// hook invocation has ended.
    #[cfg(feature = "auth-agql")]
    pub fn agql_accepted_request(&self) -> Option<&crate::graphql::auth_agql::AgqlAcceptedRequest> {
        self.agql_accepted.as_ref().filter(|_| self.is_live())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PolicyClockBinding {
    /// Inherit the active scoped or GraphQL request `PolicyClock` when a read
    /// policy callback runs.
    #[default]
    Inherit,
    /// Explicitly suppress inheriting any unpinned `PolicyClock` (for example
    /// on non-clock-bound `gomp1` authorized pages).
    None,
    /// Verified request or query `PolicyClock` (not cursor-bound).
    Request(crate::graphql::orm::PolicyClock),
    /// Verified cursor-bound `PolicyClock` from a clock-bound authorized page
    /// (`gomp2`).
    Cursor(crate::graphql::orm::CursorPolicyClock),
}

/// The explicit authority a policy call is made under, besides the GraphQL
/// request context the callback also receives.
///
/// Every entity, row and repository field policy callback the ORM makes goes
/// through the `*_with_authority` trait method and passes this value. The
/// default implementations ignore it and call the method without it, so an
/// existing policy decides exactly as before.
///
/// [`Self::is_none`] with `ctx = None` is a call that presents no authority at
/// all: a plain repository helper, transaction or unlabelled hook write. It is
/// never system authority, and a policy can refuse it while admitting a named
/// [`SystemAccess`] or a hook's [`HookRequestAuthority`].
///
/// During reads, [`Self::policy_clock`] and [`Self::cursor_policy_clock`]
/// expose the verified request or authenticated cursor-bound
/// [`PolicyClock`](crate::graphql::orm::PolicyClock) for row-visibility and
/// residual row callbacks without altering [`Self::is_none`].
#[derive(Clone, Copy, Debug, Default)]
pub struct PolicyAuthority<'a> {
    system: Option<&'a SystemAccess>,
    hook_request: Option<&'a HookRequestAuthority>,
    policy_clock: PolicyClockBinding,
}

impl<'a> PolicyAuthority<'a> {
    /// No explicit authority.
    pub const fn none() -> Self {
        Self {
            system: None,
            hook_request: None,
            policy_clock: PolicyClockBinding::Inherit,
        }
    }

    pub(crate) fn new(
        system: Option<&'a SystemAccess>,
        hook_request: Option<&'a HookRequestAuthority>,
    ) -> Self {
        Self {
            system,
            hook_request,
            policy_clock: PolicyClockBinding::Inherit,
        }
    }

    pub(crate) fn with_policy_clock(mut self, clock: crate::graphql::orm::PolicyClock) -> Self {
        self.policy_clock = PolicyClockBinding::Request(clock);
        self
    }

    pub(crate) fn with_cursor_policy_clock(
        mut self,
        clock: crate::graphql::orm::CursorPolicyClock,
    ) -> Self {
        self.policy_clock = PolicyClockBinding::Cursor(clock);
        self
    }

    pub(crate) fn without_policy_clock(mut self) -> Self {
        self.policy_clock = PolicyClockBinding::None;
        self
    }

    pub(crate) fn resolve_policy_clock(mut self, ctx: Option<&async_graphql::Context<'_>>) -> Self {
        if matches!(self.policy_clock, PolicyClockBinding::Inherit) {
            let resolved = crate::graphql::orm::scoped_policy_clock().or_else(|| {
                ctx.and_then(|c| c.data_opt::<crate::graphql::orm::PolicyClock>().copied())
            });
            self.policy_clock = match resolved {
                Some(clock) => PolicyClockBinding::Request(clock),
                None => PolicyClockBinding::None,
            };
        }
        self
    }

    /// The named system access of the handle or scope the call runs on; the
    /// same value as [`Database::system_access`](crate::db::Database::system_access)
    /// on the handle the callback receives.
    pub fn system(self) -> Option<&'a SystemAccess> {
        self.system
    }

    /// The originating request of the mutation hook making this call, when
    /// the host opted in to propagating it. Presented to entity and row
    /// decisions only; always `None` for a repository field decision and
    /// inside a
    /// [`MutationContext::with_system_access`](crate::graphql::orm::MutationContext::with_system_access)
    /// scope, whose named access replaces it.
    ///
    /// Liveness is checked on every call: once the hook invocation has ended
    /// this returns `None`, also for a value obtained before it ended.
    pub fn hook_request(self) -> Option<&'a HookRequestAuthority> {
        self.hook_request.filter(|request| request.is_live())
    }

    /// The verified active [`PolicyClock`](crate::graphql::orm::PolicyClock)
    /// for this policy evaluation, if one is bound.
    ///
    /// During a clock-bound authorized page
    /// ([`EntityQuery::fetch_authorized_page_with_clock`](crate::graphql::orm::EntityQuery::fetch_authorized_page_with_clock)
    /// or [`EntityQuery::fetch_authorized_page`](crate::graphql::orm::EntityQuery::fetch_authorized_page)
    /// with `with_pinned_clock` / `with_exact_clock`), this returns the
    /// authenticated cursor-bound clock's
    /// [`CursorPolicyClock::effective_clock`](crate::graphql::orm::CursorPolicyClock::effective_clock).
    /// During other reads (including nested relations resolved under
    /// [`PinnedClockNode`](crate::graphql::orm::PinnedClockNode)), it returns
    /// the bound query, scoped, or GraphQL request `PolicyClock`. On
    /// non-clock-bound `gomp1` authorized pages, `PolicyAuthority` suppresses
    /// the clock (`policy_clock()` and `cursor_policy_clock()` both return
    /// `None`); note that this suppression applies to `PolicyAuthority` only,
    /// not to
    /// [`policy_clock_from_context`](crate::graphql::orm::policy_clock_from_context)
    /// (which still reads any request-level `PolicyClock` stored on GraphQL
    /// `Context`). Row policies that require cursor-stable time across pages
    /// must read [`Self::cursor_policy_clock`] (and fail closed when it is
    /// `None`).
    pub fn policy_clock(self) -> Option<crate::graphql::orm::PolicyClock> {
        match self.policy_clock {
            PolicyClockBinding::Cursor(clock) => Some(clock.effective_clock()),
            PolicyClockBinding::Request(clock) => Some(clock),
            PolicyClockBinding::Inherit | PolicyClockBinding::None => None,
        }
    }

    /// The authenticated, cursor-bound
    /// [`CursorPolicyClock`](crate::graphql::orm::CursorPolicyClock) for this
    /// policy evaluation, present only during a clock-bound authorized page
    /// (`gomp2`).
    ///
    /// On page 1 this carries the host-supplied request clock; on continuations
    /// it is delivered only after the `gomp2` cursor has been authenticated
    /// against `AuthorizedPageBinding`, key ring, entity, filter fingerprint,
    /// and `cursor_ttl`. Policies that strictly require cursor-stable time
    /// across pages must read this method (rather than
    /// [`policy_clock_from_context`](crate::graphql::orm::policy_clock_from_context))
    /// and fail closed when it returns `None`.
    pub fn cursor_policy_clock(self) -> Option<crate::graphql::orm::CursorPolicyClock> {
        match self.policy_clock {
            PolicyClockBinding::Cursor(clock) => Some(clock),
            PolicyClockBinding::Inherit
            | PolicyClockBinding::None
            | PolicyClockBinding::Request(_) => None,
        }
    }

    /// Whether the call presents neither a named system access nor a live
    /// hook's originating request.
    ///
    /// A [`PolicyClock`](crate::graphql::orm::PolicyClock) is a timestamp, not
    /// an authority grant, so binding a clock never changes this result.
    pub fn is_none(self) -> bool {
        self.system.is_none() && self.hook_request().is_none()
    }
}

/// Authentication helpers for generated resolvers and policy hooks.
pub trait AuthExt {
    /// Deprecated compatibility alias for [`AuthExt::auth_user_id`].
    #[deprecated(note = "use auth_user_id() or auth_subject()")]
    fn auth_user(&self) -> async_graphql::Result<String> {
        self.auth_user_id()
    }

    /// Return the authenticated subject id.
    fn auth_user_id(&self) -> async_graphql::Result<String>;

    /// Return the authenticated [`AuthSubject`] from the GraphQL context.
    ///
    /// Only a typed `AuthSubject` authenticates a request. Other context data,
    /// including a bare `String`, is never read as a subject.
    fn auth_subject(&self) -> async_graphql::Result<AuthSubject>;

    /// Return the authenticated subject when present.
    fn auth_subject_opt(&self) -> Option<AuthSubject>;
}

impl AuthExt for async_graphql::Context<'_> {
    fn auth_user_id(&self) -> async_graphql::Result<String> {
        Ok(self.auth_subject()?.id)
    }

    fn auth_subject(&self) -> async_graphql::Result<AuthSubject> {
        self.auth_subject_opt().ok_or_else(|| {
            crate::graphql::errors::OrmPublicError::unauthenticated().into_graphql_error()
        })
    }

    fn auth_subject_opt(&self) -> Option<AuthSubject> {
        self.data_opt::<AuthSubject>().cloned()
    }
}

/// Generated resolver authentication mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolverAuthMode {
    /// Require an auth subject before any generated resolver database work.
    Required,
    /// Read the auth subject when one is present and let policies decide.
    Optional,
    /// Do not read auth from the GraphQL context in generated resolvers.
    None,
}

impl ResolverAuthMode {
    /// Backward-compatible default for generated resolver auth enforcement.
    ///
    /// Generated resolvers previously called `ctx.auth_user()?` before
    /// database access. Keeping the default required preserves that fail-closed
    /// behavior unless a schema or entity explicitly opts into `optional` or
    /// `none`.
    pub const DEFAULT: Self = Self::Required;
}

/// Schema-level generated resolver auth configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolverAuthConfig {
    /// Default mode used by generated entity resolvers in the schema.
    pub mode: ResolverAuthMode,
}

impl ResolverAuthConfig {
    /// Create a schema auth configuration.
    pub const fn new(mode: ResolverAuthMode) -> Self {
        Self { mode }
    }
}

/// Apply generated resolver auth enforcement and return the request subject
/// when the selected mode reads auth.
pub fn enforce_resolver_auth(
    ctx: &async_graphql::Context<'_>,
    entity_mode: Option<ResolverAuthMode>,
) -> async_graphql::Result<Option<AuthSubject>> {
    let mode = entity_mode
        .or_else(|| {
            ctx.data_opt::<ResolverAuthConfig>()
                .map(|config| config.mode)
        })
        .unwrap_or(ResolverAuthMode::DEFAULT);

    match mode {
        ResolverAuthMode::Required => ctx.auth_subject().map(Some),
        ResolverAuthMode::Optional => Ok(ctx.auth_subject_opt()),
        ResolverAuthMode::None => Ok(None),
    }
}

/// Why a [`ScopeMatcher`] could not decide whether a subject holds a scope.
///
/// Returning it denies the request with `AUTHORIZATION_MISCONFIGURED`. The
/// reason is an operator diagnostic: it is attached as the error's internal
/// detail and never shown to the client.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScopeMatchError {
    reason: Cow<'static, str>,
}

impl ScopeMatchError {
    /// An undecidable match, with a short operator-facing reason that must not
    /// contain credentials or other secrets.
    pub fn new(reason: impl Into<Cow<'static, str>>) -> Self {
        Self {
            reason: reason.into(),
        }
    }

    /// The matcher's authority source is unavailable.
    pub fn unavailable() -> Self {
        Self::new("scope matcher authority is unavailable")
    }

    /// Returns the operator-facing reason.
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

impl fmt::Display for ScopeMatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "scope matching failed: {}", self.reason)
    }
}

impl std::error::Error for ScopeMatchError {}

/// One question a [`ScopeMatcher`] answers: does this subject hold this one
/// required scope?
///
/// The ORM owns the shape of a declared requirement. It asks the matcher
/// once per required scope and combines the answers itself: every scope of an
/// all-of set, at least one complete set of an any-of requirement. Empty
/// requirements and empty sets are refused before any matcher is asked, and
/// argument templates are expanded before the question is put. A matcher can
/// therefore neither widen a requirement's shape nor satisfy an empty one.
#[derive(Clone, Copy, Debug)]
pub struct ScopeMatchRequest<'a> {
    subject: &'a AuthSubject,
    required_scope: &'a str,
}

impl<'a> ScopeMatchRequest<'a> {
    /// The request's authenticated subject, as admitted for this request or
    /// connection.
    pub const fn subject(&self) -> &'a AuthSubject {
        self.subject
    }

    /// The subject's granted scopes.
    pub fn granted_scopes(&self) -> &'a [String] {
        &self.subject.scopes
    }

    /// The one declared (and, for a template, expanded) scope being decided.
    /// It is never empty and contains no whitespace or control character.
    pub const fn required_scope(&self) -> &'a str {
        self.required_scope
    }
}

/// Host scope-matching semantics for generated operation authorization.
///
/// Install one with [`ScopeMatching::host_custom`] on the serving database
/// ([`DatabaseBuilder::scope_matching`](crate::db::DatabaseBuilder::scope_matching)).
/// It then decides every declared scope of generated queries, mutations and
/// subscriptions, of `#[graphql_orm_custom_operations]` roots and of
/// [`ScopeEntityPolicy`](crate::graphql::orm::ScopeEntityPolicy), in place of
/// exact string equality. A typical implementation delegates to the matching
/// rules the host already applies elsewhere, such as hierarchical scopes or an
/// administrator scope.
///
/// The matcher decides only whether a subject holds one scope. It cannot
/// grant access beyond that answer:
///
/// - it is consulted only for an authenticated subject and a non-empty
///   declared requirement, never for public or authenticated-only roots;
/// - entity, row and field policies, tenant restrictions, operation assurance
///   and database row-level security run exactly as before, and a grant here
///   overrides none of their denials (PostgreSQL `graphql_orm.has_scope`
///   remains exact);
/// - `Err` and a panic deny the request with `AUTHORIZATION_MISCONFIGURED`.
///
/// It is consulted again at every check of an open `Changed` subscription:
/// before each event is released and on the authority-recheck timer. A
/// matcher that consults current host state therefore revokes access to an
/// open stream as soon as that state changes. Keep it fast and non-blocking:
/// it runs on the request's task.
pub trait ScopeMatcher: Send + Sync + 'static {
    /// Whether `request.subject()` holds `request.required_scope()`.
    ///
    /// # Errors
    ///
    /// Returns an error when the host cannot decide, which denies the request.
    fn matches(&self, request: ScopeMatchRequest<'_>) -> Result<bool, ScopeMatchError>;
}

/// How a database's declared scope requirements are matched: exact (the
/// default) or by a host [`ScopeMatcher`].
///
/// The generated schema builders add the serving database's value to the
/// schema data. A schema built by hand must add
/// [`Database::scope_matching`](crate::db::Database::scope_matching) itself:
/// a request whose schema or request data disagrees with its database's
/// value, in either direction, is refused with `AUTHORIZATION_MISCONFIGURED`
/// at its first generated entity access, before any SQL runs.
///
/// Declare the same mode on the exported catalogues with
/// [`GraphqlOperationCatalog::with_scope_matching`](crate::graphql::orm::GraphqlOperationCatalog::with_scope_matching)
/// and [`Self::mode`], and publish the Federation SDL through
/// [`federation_sdl_with_scope_matching`](crate::graphql::federation::federation_sdl_with_scope_matching),
/// so routers and AI brokers never apply exact matching to host-matched
/// requirements.
#[derive(Clone, Default)]
pub struct ScopeMatching {
    matcher: Option<Arc<dyn ScopeMatcher>>,
}

impl fmt::Debug for ScopeMatching {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopeMatching")
            .field("mode", &self.mode())
            .finish()
    }
}

static EXACT_SCOPE_MATCHING: ScopeMatching = ScopeMatching::exact();

impl ScopeMatching {
    /// Exact, case-sensitive scope string equality ([`AuthSubject::has_scope`]).
    pub const fn exact() -> Self {
        Self { matcher: None }
    }

    /// Delegate scope matching to `matcher`.
    pub fn host_custom(matcher: impl ScopeMatcher) -> Self {
        Self::host_custom_shared(Arc::new(matcher))
    }

    /// Delegate scope matching to a shared `matcher`.
    pub fn host_custom_shared(matcher: Arc<dyn ScopeMatcher>) -> Self {
        Self {
            matcher: Some(matcher),
        }
    }

    /// The catalogue mode this value declares.
    pub fn mode(&self) -> GraphqlScopeMatchingMode {
        if self.matcher.is_some() {
            GraphqlScopeMatchingMode::HostCustom
        } else {
            GraphqlScopeMatchingMode::Exact
        }
    }

    /// Whether both values match identically: both exact, or the same
    /// installed matcher instance.
    pub fn is_same(&self, other: &Self) -> bool {
        match (&self.matcher, &other.matcher) {
            (None, None) => true,
            (Some(left), Some(right)) => std::ptr::eq(
                Arc::as_ptr(left).cast::<()>(),
                Arc::as_ptr(right).cast::<()>(),
            ),
            _ => false,
        }
    }

    /// Whether `subject` holds `required_scope`.
    ///
    /// # Errors
    ///
    /// Returns the host matcher's error, or an error when it panics.
    pub fn holds(
        &self,
        subject: &AuthSubject,
        required_scope: &str,
    ) -> Result<bool, ScopeMatchError> {
        let Some(matcher) = &self.matcher else {
            return Ok(subject.has_scope(required_scope));
        };
        // A scope no bearer token can carry is never put to a host matcher,
        // so a broad host rule cannot satisfy an unsatisfiable placeholder.
        if required_scope.is_empty()
            || required_scope
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
        {
            return Ok(false);
        }
        let request = ScopeMatchRequest {
            subject,
            required_scope,
        };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| matcher.matches(request)))
            .unwrap_or_else(|_| Err(ScopeMatchError::new("scope matcher panicked")))
    }

    /// Whether `subject` holds every scope of at least one alternative.
    ///
    /// Each inner slice is an all-of set; the outer slice is any-of. Empty
    /// alternatives and empty sets never match. Alternatives are decided in
    /// declaration order, and the first matcher error is returned.
    ///
    /// # Errors
    ///
    /// Returns the host matcher's first error, or an error when it panics.
    pub fn satisfies(
        &self,
        subject: &AuthSubject,
        alternatives: &[&[&str]],
    ) -> Result<bool, ScopeMatchError> {
        for required_scopes in alternatives {
            if required_scopes.is_empty() {
                continue;
            }
            let mut held = true;
            for scope in *required_scopes {
                if !self.holds(subject, scope)? {
                    held = false;
                    break;
                }
            }
            if held {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The scope matching a request was served with: the schema data value
    /// the generated builders add, or exact when the schema has none.
    pub fn of_request<'c>(ctx: &'c async_graphql::Context<'_>) -> &'c Self {
        ctx.data_opt::<Self>().unwrap_or(&EXACT_SCOPE_MATCHING)
    }

    /// Refuse a request that [`Self::of_request`] would not match with this
    /// database value.
    ///
    /// The request's schema or request data must carry this same value. An
    /// exact database also accepts a request that carries none, since
    /// [`Self::of_request`] then reads exact matching; it refuses one that
    /// carries a host matcher, which would otherwise decide its declared
    /// scopes while the database and its catalogues declare exact matching.
    pub(crate) fn admit_request(
        &self,
        ctx: &async_graphql::Context<'_>,
    ) -> async_graphql::Result<()> {
        match (&self.matcher, ctx.data_opt::<Self>()) {
            (None, None) => Ok(()),
            (_, Some(request)) if request.is_same(self) => Ok(()),
            _ => Err(crate::graphql::errors::OrmPublicError::new(
                crate::graphql::errors::OrmErrorCode::AuthorizationMisconfigured,
            )
            .with_internal(
                "the request's scope matching disagrees with the database's; add Database::scope_matching() to the schema data and none to the request data",
            )
            .into_graphql_error()),
        }
    }
}

/// Map a scope decision to the request's outcome.
pub(crate) fn scope_decision(decision: Result<bool, ScopeMatchError>) -> async_graphql::Result<()> {
    match decision {
        Ok(true) => Ok(()),
        Ok(false) => Err(crate::graphql::errors::OrmPublicError::forbidden().into_graphql_error()),
        Err(error) => Err(crate::graphql::errors::OrmPublicError::new(
            crate::graphql::errors::OrmErrorCode::AuthorizationMisconfigured,
        )
        .with_internal(error.to_string())
        .into_graphql_error()),
    }
}

/// Require an authenticated subject that satisfies one complete scope
/// alternative.
///
/// Each inner slice is an all-of requirement; the outer slice is any-of. Scope
/// comparison is exact and case-sensitive unless the schema carries a host
/// [`ScopeMatching`], which then decides each scope. Empty alternatives and
/// empty scope sets fail closed so generated policy metadata cannot
/// accidentally grant access through an incomplete declaration.
///
/// # Errors
///
/// Returns `UNAUTHENTICATED` without a subject, `FORBIDDEN` when no
/// alternative is satisfied, and `AUTHORIZATION_MISCONFIGURED` when a host
/// matcher fails.
pub fn enforce_resolver_scopes(
    ctx: &async_graphql::Context<'_>,
    alternatives: &[&[&str]],
) -> async_graphql::Result<AuthSubject> {
    let subject = ctx.auth_subject()?;
    scope_decision(ScopeMatching::of_request(ctx).satisfies(&subject, alternatives))?;
    Ok(subject)
}

/// Enforce the authorization a handwritten root declares with
/// `#[graphql_orm_custom_operations]`.
///
/// This is the check a generated operation with `auth = "required"` and the
/// same fixed `operation_authorization` scopes runs: the request must carry a
/// typed [`AuthSubject`], and with `alternatives` non-empty the subject must
/// hold every scope of at least one alternative. Unlike a generated
/// operation, it never follows the schema-level [`ResolverAuthConfig`]: a
/// declared requirement is enforced whatever the schema default is.
///
/// Scopes are matched by [`ScopeMatching::of_request`]: the value in the
/// schema data, or exact matching when the schema has none. This function has
/// no database handle, so it cannot tell whether that value is the serving
/// database's. Generated schema builders add it. On a schema built by hand, a
/// resolver that reaches non-ORM resources (a pool, a repository, another
/// service) without a generated entity access must call
/// [`Database::admit_scope_matching`](crate::db::Database::admit_scope_matching)
/// first, or a missing host matcher silently falls back to exact matching.
///
/// # Errors
///
/// Returns `UNAUTHENTICATED` without a subject, `FORBIDDEN` when no scope
/// alternative is satisfied, and `AUTHORIZATION_MISCONFIGURED` when a host
/// matcher fails.
pub fn enforce_declared_authorization(
    ctx: &async_graphql::Context<'_>,
    alternatives: &[&[&str]],
) -> async_graphql::Result<AuthSubject> {
    if alternatives.is_empty() {
        ctx.auth_subject()
    } else {
        enforce_resolver_scopes(ctx, alternatives)
    }
}

/// Guard that `#[graphql_orm_custom_operations]` installs on every described
/// root that declares authorization.
///
/// It runs [`enforce_declared_authorization`] before the operation-assurance
/// guard, any host guard and the resolver body. It matches scopes with the
/// schema's [`ScopeMatching`] and does not check that value against a
/// database; see [`enforce_declared_authorization`] for the hand-built schema
/// boundary and
/// [`Database::admit_scope_matching`](crate::db::Database::admit_scope_matching).
#[derive(Clone, Copy, Debug)]
pub struct DeclaredAuthorizationGuard {
    alternatives: &'static [&'static [&'static str]],
}

impl DeclaredAuthorizationGuard {
    /// Require an authenticated subject.
    pub const fn authenticated() -> Self {
        Self { alternatives: &[] }
    }

    /// Require an authenticated subject holding every scope of at least one
    /// alternative. An empty alternative never matches.
    pub const fn scopes(alternatives: &'static [&'static [&'static str]]) -> Self {
        Self { alternatives }
    }
}

impl async_graphql::Guard for DeclaredAuthorizationGuard {
    async fn check(&self, ctx: &async_graphql::Context<'_>) -> async_graphql::Result<()> {
        enforce_declared_authorization(ctx, self.alternatives).map(drop)
    }
}

/// Require an authenticated subject that satisfies one scope-template
/// alternative after substituting already-coerced root-field arguments.
///
/// Templates use `{argument}` placeholders. Expansion scans only the original
/// template, so braces contained in an argument value remain inert data and
/// can never introduce another placeholder. Missing arguments, malformed
/// templates, empty alternatives, and empty scope sets fail closed.
#[doc(hidden)]
pub fn enforce_resolver_scope_templates(
    ctx: &async_graphql::Context<'_>,
    alternatives: &[&[&str]],
    arguments: &[(&str, &str)],
) -> async_graphql::Result<AuthSubject> {
    let subject = ctx.auth_subject()?;
    let matching = ScopeMatching::of_request(ctx);
    let decision = (|| -> Result<bool, ScopeMatchError> {
        for templates in alternatives {
            if templates.is_empty() {
                continue;
            }
            let mut held = true;
            for template in *templates {
                let Some(scope) = render_scope_template(template, arguments) else {
                    held = false;
                    break;
                };
                if !matching.holds(&subject, &scope)? {
                    held = false;
                    break;
                }
            }
            if held {
                return Ok(true);
            }
        }
        Ok(false)
    })();
    scope_decision(decision)?;
    Ok(subject)
}

fn render_scope_template(template: &str, arguments: &[(&str, &str)]) -> Option<String> {
    if template.is_empty()
        || template
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return None;
    }

    let mut rendered = String::with_capacity(template.len());
    let mut remaining = template;
    loop {
        let Some(start) = remaining.find(['{', '}']) else {
            rendered.push_str(remaining);
            return Some(rendered);
        };
        if remaining.as_bytes()[start] == b'}' {
            return None;
        }
        rendered.push_str(&remaining[..start]);
        let after_start = &remaining[start + 1..];
        let end = after_start.find('}')?;
        let argument_name = &after_start[..end];
        if argument_name.is_empty() || argument_name.contains('{') {
            return None;
        }
        let value = arguments
            .iter()
            .find_map(|(name, value)| (*name == argument_name).then_some(*value))?;
        rendered.push_str(value);
        remaining = &after_start[end + 1..];
    }
}

#[cfg(test)]
fn subject_satisfies_scope_alternatives(subject: &AuthSubject, alternatives: &[&[&str]]) -> bool {
    ScopeMatching::exact()
        .satisfies(subject, alternatives)
        .expect("exact matching cannot fail")
}

fn dedupe_sorted(mut values: Vec<String>) -> Vec<String> {
    values.sort();
    values.dedup();
    values
}

/// Opaque structural authorization partition used by loaders and host caches.
///
/// Equality and hashing retain complete typed claim values rather than relying
/// on a digest. Debug output deliberately redacts the retained key material.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct AuthPartitionKey(pub(crate) serde_json::Value);

impl fmt::Debug for AuthPartitionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AuthPartitionKey([redacted])")
    }
}

impl AuthPartitionKey {
    /// Return an opaque, versioned digest suitable for external cache keys.
    pub fn canonical_key(&self) -> String {
        use sha2::{Digest, Sha256};
        // Explicitly sort objects even when a consumer enables serde_json's
        // preserve_order feature through Cargo feature unification.
        fn sorted(value: &serde_json::Value) -> serde_json::Value {
            match value {
                serde_json::Value::Array(values) => {
                    serde_json::Value::Array(values.iter().map(sorted).collect())
                }
                serde_json::Value::Object(values) => {
                    let ordered: std::collections::BTreeMap<_, _> = values
                        .iter()
                        .map(|(key, value)| (key.clone(), sorted(value)))
                        .collect();
                    serde_json::Value::Object(ordered.into_iter().collect())
                }
                other => other.clone(),
            }
        }
        format!(
            "auth-v2:{:x}",
            Sha256::digest(sorted(&self.0).to_string().as_bytes())
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_claims() {
        let subject = AuthSubject::builder("user-1")
            .claims(serde_json::json!({"email": "a@example.com"}))
            .token_id("jti-1")
            .build();
        let debug = format!("{subject:?}");
        assert!(debug.contains("[redacted]"));
        assert!(!debug.contains("a@example.com"));
        assert!(debug.contains("jti-1"));
    }

    #[test]
    fn scope_comparison_is_case_sensitive() {
        let subject = AuthSubject::from_parts("u", vec![], vec!["Tickets.Read".to_string()], None);
        assert!(subject.has_scope("Tickets.Read"));
        assert!(!subject.has_scope("tickets.read"));
    }

    #[test]
    fn roles_and_scopes_are_deduplicated() {
        let subject = AuthSubject::from_parts(
            "u",
            vec!["b".into(), "a".into(), "a".into()],
            vec!["s2".into(), "s1".into(), "s1".into()],
            None,
        );
        assert_eq!(subject.roles, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(subject.scopes, vec!["s1".to_string(), "s2".to_string()]);
    }

    #[test]
    fn scope_alternatives_require_every_scope_in_one_alternative() {
        let subject = AuthSubject::from_parts(
            "u",
            vec![],
            vec!["tickets.read".to_string(), "tickets.write".to_string()],
            None,
        );
        let alternatives: &[&[&str]] = &[
            &["tickets.read", "tickets.admin"],
            &["tickets.read", "tickets.write"],
        ];

        assert!(subject_satisfies_scope_alternatives(&subject, alternatives));
        assert!(!subject_satisfies_scope_alternatives(
            &subject,
            &[&["tickets.read", "tickets.admin"]],
        ));
    }

    #[test]
    fn scope_alternatives_are_exact_and_case_sensitive() {
        let subject = AuthSubject::from_parts("u", vec![], vec!["Tickets.Read".into()], None);

        assert!(subject_satisfies_scope_alternatives(
            &subject,
            &[&["Tickets.Read"]],
        ));
        assert!(!subject_satisfies_scope_alternatives(
            &subject,
            &[&["tickets.read"]],
        ));
    }

    #[test]
    fn empty_scope_alternatives_fail_closed() {
        let subject = AuthSubject::from_parts("u", vec![], vec!["tickets.read".into()], None);

        assert!(!subject_satisfies_scope_alternatives(&subject, &[]));
        assert!(!subject_satisfies_scope_alternatives(&subject, &[&[]]));
        assert!(!subject_satisfies_scope_alternatives(
            &subject,
            &[&[], &["tickets.write"]],
        ));
    }

    /// A host matcher that grants every scope it is asked about.
    struct GrantsEverything(std::sync::atomic::AtomicUsize);

    impl ScopeMatcher for GrantsEverything {
        fn matches(&self, _: ScopeMatchRequest<'_>) -> Result<bool, ScopeMatchError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(true)
        }
    }

    #[test]
    fn host_matching_cannot_satisfy_an_empty_or_unsatisfiable_requirement() {
        let matcher = Arc::new(GrantsEverything(Default::default()));
        let matching = ScopeMatching::host_custom_shared(matcher.clone());
        let subject = AuthSubject::new("u");
        assert_eq!(matching.satisfies(&subject, &[]), Ok(false));
        assert_eq!(matching.satisfies(&subject, &[&[]]), Ok(false));
        assert_eq!(
            matching.satisfies(
                &subject,
                &[&[graphql_orm_operation_catalog::GRAPHQL_UNSATISFIABLE_SCOPE]]
            ),
            Ok(false)
        );
        for scope in ["", "a b", "a\tb", "a\u{7}"] {
            assert_eq!(matching.holds(&subject, scope), Ok(false), "{scope:?}");
        }
        assert_eq!(matcher.0.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(matching.satisfies(&subject, &[&[], &["a.b"]]), Ok(true));
        assert_eq!(matcher.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn host_matching_errors_and_panics_fail_closed_in_declared_order() {
        struct Rules;
        impl ScopeMatcher for Rules {
            fn matches(&self, request: ScopeMatchRequest<'_>) -> Result<bool, ScopeMatchError> {
                match request.required_scope() {
                    "held" => Ok(true),
                    "broken" => Err(ScopeMatchError::new("test failure")),
                    "panics" => panic!("test matcher panic"),
                    _ => Ok(false),
                }
            }
        }
        let matching = ScopeMatching::host_custom(Rules);
        let subject = AuthSubject::new("u");
        assert_eq!(matching.satisfies(&subject, &[&["held"]]), Ok(true));
        assert_eq!(
            matching.satisfies(&subject, &[&["held", "other"]]),
            Ok(false)
        );
        assert_eq!(
            matching.satisfies(&subject, &[&["broken"], &["held"]]),
            Err(ScopeMatchError::new("test failure"))
        );
        assert!(matching.satisfies(&subject, &[&["panics"]]).is_err());
        // An earlier satisfied alternative decides before a later failure.
        assert_eq!(
            matching.satisfies(&subject, &[&["held"], &["broken"]]),
            Ok(true)
        );
        assert!(scope_decision(matching.satisfies(&subject, &[&["broken"]])).is_err());
    }

    #[test]
    fn scope_matching_identity_and_modes() {
        let exact = ScopeMatching::exact();
        let host = ScopeMatching::host_custom(GrantsEverything(Default::default()));
        let other = ScopeMatching::host_custom(GrantsEverything(Default::default()));
        assert_eq!(exact.mode(), GraphqlScopeMatchingMode::Exact);
        assert_eq!(host.mode(), GraphqlScopeMatchingMode::HostCustom);
        assert!(exact.is_same(&ScopeMatching::default()));
        assert!(host.is_same(&host.clone()));
        assert!(!host.is_same(&other));
        assert!(!host.is_same(&exact));
        assert!(format!("{host:?}").contains("HostCustom"));
    }

    #[test]
    fn scope_template_rendering_is_one_pass_and_fails_closed() {
        assert_eq!(
            render_scope_template("record.{id}.read", &[("id", "record-1")]),
            Some("record.record-1.read".to_string())
        );
        assert_eq!(
            render_scope_template(
                "record.{id}.{permission}",
                &[("id", "{permission}"), ("permission", "read")],
            ),
            Some("record.{permission}.read".to_string()),
            "argument data must not be reinterpreted as template syntax"
        );
        assert_eq!(render_scope_template("record.{missing}", &[]), None);
        assert_eq!(
            render_scope_template("record.{id", &[("id", "record-1")]),
            None
        );
        assert_eq!(
            render_scope_template("record.}.read", &[("id", "record-1")]),
            None
        );
    }
}

#[cfg(test)]
mod hook_request_authority_tests {
    use super::*;

    fn authority() -> HookRequestAuthority {
        HookRequestAuthority {
            subject: Some(AuthSubject::new("user-1")),
            #[cfg(feature = "auth-agql")]
            agql_accepted: None,
            live: std::sync::atomic::AtomicBool::new(true),
        }
    }

    /// A value obtained before revocation yields nothing afterwards: every
    /// read checks liveness, so a callback that suspends across the end of
    /// the hook invocation cannot keep using the authority.
    #[test]
    fn revocation_is_checked_at_every_use() {
        let request = authority();
        let presented = PolicyAuthority::new(None, Some(&request));
        let held = presented.hook_request().expect("live");
        assert_eq!(
            held.subject().map(|subject| subject.id.as_str()),
            Some("user-1")
        );
        assert!(!presented.is_none());

        request.revoke();
        // The copy made before revocation, and the reference taken from it.
        assert!(presented.hook_request().is_none());
        assert!(presented.is_none());
        assert!(held.subject().is_none());
        // A system access is unaffected by a hook's revocation.
        let system = SystemAccess::new("worker");
        let both = PolicyAuthority::new(Some(&system), Some(&request));
        assert!(both.hook_request().is_none());
        assert_eq!(
            both.system().map(|access| access.name.as_str()),
            Some("worker")
        );
    }

    /// `Debug` prints the subject only while the hook invocation is running.
    #[test]
    fn debug_prints_no_identity_after_revocation() {
        let request = authority();
        assert!(format!("{request:?}").contains("user-1"));
        request.revoke();
        let printed = format!("{request:?}");
        assert!(!printed.contains("user-1"), "{printed}");
        assert!(printed.contains("[revoked]"), "{printed}");
    }

    /// A previously live accepted agql-auth identity yields nothing through
    /// the accessors once the hook invocation has ended.
    #[cfg(feature = "auth-agql")]
    #[test]
    fn an_accepted_agql_identity_is_not_readable_after_revocation() {
        use crate::graphql::auth_agql::AgqlAcceptedRequest;
        let principal = agql_auth::AuthPrincipal::from(
            agql_auth::AuthUser::new("user-1", uuid::Uuid::from_u128(1))
                .with_scopes(["shop.write"]),
        );
        let accepted = AgqlAcceptedRequest::new(principal);
        let request = HookRequestAuthority {
            subject: Some(accepted.subject().clone()),
            agql_accepted: Some(accepted.clone()),
            live: std::sync::atomic::AtomicBool::new(true),
        };
        let presented = PolicyAuthority::new(None, Some(&request));
        let held = presented.hook_request().expect("live");
        assert_eq!(held.agql_accepted_request(), Some(&accepted));

        request.revoke();
        assert!(held.agql_accepted_request().is_none());
        assert!(held.subject().is_none());
        assert!(
            presented
                .hook_request()
                .and_then(HookRequestAuthority::agql_accepted_request)
                .is_none()
        );
        assert!(!format!("{request:?}").contains("user-1"));
    }

    #[test]
    fn policy_clock_never_grants_authority() {
        let t1 = crate::graphql::orm::PolicyClock::from_unix_seconds(1_750_000_000).unwrap();
        let plain = PolicyAuthority::none().with_policy_clock(t1);
        assert!(plain.is_none());
        assert_eq!(plain.policy_clock(), Some(t1));
        assert_eq!(plain.cursor_policy_clock(), None);

        let suppressed = PolicyAuthority::none().without_policy_clock();
        assert!(suppressed.is_none());
        assert_eq!(suppressed.policy_clock(), None);
        assert_eq!(suppressed.cursor_policy_clock(), None);
        // Suppressed clock must not inherit a request/scoped clock.
        assert_eq!(suppressed.resolve_policy_clock(None).policy_clock(), None);
    }
}
