#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use super::super::query::{Entity, FromSqlRow};
use super::super::{DefaultBackend, OrmBackend};
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use super::super::{DefaultWriteBackend, WriteBackend};
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use super::mutation_context::MutationContext;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use super::mutation_query::{MutationQuery, ReadScope, WriteInputContext};
use crate::graphql::auth::AuthExt;

/// Safe client-visible failure of one post-commit notification.
/// A notification failure never changes the committed bulk row count.
#[derive(Debug, Clone, async_graphql::SimpleObject)]
#[graphql(shareable)]
pub struct NotificationError {
    /// Authored message, or a masked internal error category.
    pub message: String,
    /// Optional authored code, or a safe internal error code.
    pub code: Option<String>,
}

impl NotificationError {
    /// Convert an already-sanitized GraphQL error to the additive bulk payload.
    pub fn from_graphql_error(error: async_graphql::Error) -> Self {
        let code = error
            .extensions
            .as_ref()
            .and_then(|ext| ext.get("code"))
            .and_then(|value| match value {
                async_graphql::Value::String(code) => Some(code.clone()),
                _ => None,
            });
        Self {
            message: error.message,
            code,
        }
    }
}

/// Receives errors from work performed after a successful database commit.
pub trait PostCommitErrorHandler<B: OrmBackend = DefaultBackend>: Send + Sync {
    /// Handle the text of one failed post-commit action.
    ///
    /// The transaction has already committed, so the error cannot change the committed
    /// result, and a failing action does not stop the actions after it. `db` is the
    /// database the transaction ran on and `error` is the failure's display text. The
    /// text can quote driver or host callback messages: do not return it to a client.
    fn on_post_commit_error<'a>(
        &'a self,
        db: &'a crate::db::Database<B>,
        error: &'a str,
    ) -> futures::future::BoxFuture<'a, ()>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Whether an entity access check is for reading or writing.
///
/// A policy receives the kind together with the entity's matching policy key: the read
/// policy for [`Read`](Self::Read) and the write policy for [`Write`](Self::Write).
pub enum EntityAccessKind {
    /// Reading rows of the entity.
    Read,
    /// Creating, updating or deleting rows of the entity.
    Write,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// The entry point through which an entity is being accessed.
///
/// Policies receive the surface so one provider can treat GraphQL requests, relation
/// loads and Rust repository calls differently. Which surface a call uses is decided by
/// the ORM, never by a client.
pub enum EntityAccessSurface {
    /// A generated GraphQL query root.
    GraphqlQuery,
    /// A generated GraphQL mutation.
    GraphqlMutation,
    /// A generated GraphQL subscription.
    GraphqlSubscription,
    /// A relation field resolved while serving a GraphQL request.
    GraphqlRelation,
    /// A Rust repository or transaction call with no GraphQL request, such as a
    /// `MutationContext` query or a repository helper.
    Repository,
    /// Host-only bounded retention maintenance. This surface is never used by
    /// generated GraphQL roots or ordinary repository transactions.
    RetentionMaintenance,
}

/// Static description of the generated GraphQL relation being resolved,
/// filtered, or count-ordered when [`RowPolicy::relation_read_predicate`] is
/// called.
///
/// Both the exposed GraphQL field name ([`Self::relation_name`]) and the
/// case-invariant Rust struct field name ([`Self::relation_rust_name`]) are
/// provided so policies can match relations cleanly across `camelCase`,
/// `PascalCase`, `snake_case`, and explicit `#[graphql(name = "...")]`
/// configurations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelationReadScope {
    parent_entity: &'static str,
    parent_policy_key: Option<&'static str>,
    relation_name: &'static str,
    relation_rust_name: &'static str,
    relation_policy_key: Option<&'static str>,
    target_entity: &'static str,
    target_policy_key: Option<&'static str>,
    is_multiple: bool,
    surface: EntityAccessSurface,
}

impl RelationReadScope {
    /// Construct a relation read scope descriptor.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub const fn new(
        parent_entity: &'static str,
        parent_policy_key: Option<&'static str>,
        relation_name: &'static str,
        relation_rust_name: &'static str,
        relation_policy_key: Option<&'static str>,
        target_entity: &'static str,
        target_policy_key: Option<&'static str>,
        is_multiple: bool,
        surface: EntityAccessSurface,
    ) -> Self {
        Self {
            parent_entity,
            parent_policy_key,
            relation_name,
            relation_rust_name,
            relation_policy_key,
            target_entity,
            target_policy_key,
            is_multiple,
            surface,
        }
    }

    /// Generated-only helper that populates target entity metadata from
    /// `T::metadata()`.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn __for_target<T: super::super::Entity>(
        parent_entity: &'static str,
        parent_policy_key: Option<&'static str>,
        relation_name: &'static str,
        relation_rust_name: &'static str,
        relation_policy_key: Option<&'static str>,
        is_multiple: bool,
        surface: EntityAccessSurface,
    ) -> Self {
        let target = T::metadata();
        Self::new(
            parent_entity,
            parent_policy_key,
            relation_name,
            relation_rust_name,
            relation_policy_key,
            target.entity_name,
            target.read_policy,
            is_multiple,
            surface,
        )
    }

    /// Name of the parent entity declaring the relation.
    pub const fn parent_entity(&self) -> &'static str {
        self.parent_entity
    }

    /// Declared read policy key on the parent entity, if any.
    pub const fn parent_policy_key(&self) -> Option<&'static str> {
        self.parent_policy_key
    }

    /// Exposed GraphQL field name of the relation (follows the active naming
    /// mode or explicit `#[graphql(name = "...")]`).
    pub const fn relation_name(&self) -> &'static str {
        self.relation_name
    }

    /// Case-invariant Rust struct field name of the relation.
    pub const fn relation_rust_name(&self) -> &'static str {
        self.relation_rust_name
    }

    /// Declared `#[read_policy = "..."]` key on the relation field, if any.
    pub const fn relation_policy_key(&self) -> Option<&'static str> {
        self.relation_policy_key
    }

    /// Name of the target (child) entity loaded by the relation.
    pub const fn target_entity(&self) -> &'static str {
        self.target_entity
    }

    /// Declared read policy key on the target (child) entity, if any.
    pub const fn target_policy_key(&self) -> Option<&'static str> {
        self.target_policy_key
    }

    /// `true` for collection (to-many) relations, `false` for single (to-one)
    /// relations.
    pub const fn is_multiple(&self) -> bool {
        self.is_multiple
    }

    /// Access surface on which the relation is being evaluated.
    pub const fn surface(&self) -> EntityAccessSurface {
        self.surface
    }
}

/// Which authenticated subjects a [`ScopeEntityPolicy`] admits for one access kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeRequirement {
    /// Admit any authenticated subject, whatever scopes it holds.
    AnyAuthenticated,
    /// Admit a subject holding at least one of these scopes. An empty list
    /// admits no subject. Scopes match exactly unless the database installs
    /// a host [`ScopeMatching`](crate::graphql::auth::ScopeMatching).
    AnyOf(&'static [&'static str]),
}

impl ScopeRequirement {
    fn admits(
        self,
        subject: &crate::graphql::auth::AuthSubject,
        matching: &crate::graphql::auth::ScopeMatching,
    ) -> async_graphql::Result<bool> {
        match self {
            Self::AnyAuthenticated => Ok(true),
            Self::AnyOf(scopes) => {
                for scope in scopes {
                    match matching.holds(subject, scope) {
                        Ok(true) => return Ok(true),
                        Ok(false) => {}
                        Err(error) => {
                            return crate::graphql::auth::scope_decision(Err(error))
                                .map(|()| false);
                        }
                    }
                }
                Ok(false)
            }
        }
    }
}

/// Entity policy helper that gates generated access by scope strings.
///
/// `ScopeEntityPolicy` is intentionally backend- and auth-crate agnostic. It
/// reads [`AuthSubject`](crate::graphql::auth::AuthSubject) from the
/// `async-graphql` context through [`AuthExt`](crate::graphql::auth::AuthExt)
/// and matches scopes exactly, or with the host
/// [`ScopeMatching`](crate::graphql::auth::ScopeMatching) the request is
/// served with (the database's, for a call without a request). Database RLS
/// stays exact.
///
/// An empty scope list denies that access kind. Admitting any authenticated
/// subject is explicit: [`ScopeEntityPolicy::authenticated`], or
/// [`ScopeRequirement::AnyAuthenticated`] through
/// [`ScopeEntityPolicy::with_read`] and [`ScopeEntityPolicy::with_write`]. A
/// request without a subject is never admitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScopeEntityPolicy {
    /// Subjects admitted for read access.
    pub read: ScopeRequirement,
    /// Subjects admitted for write access.
    pub write: ScopeRequirement,
    /// Return an unauthenticated error when no subject is present. Otherwise
    /// the policy denies the request and host policies decide the response.
    pub require_auth: bool,
}

impl ScopeEntityPolicy {
    /// Create a policy that requires auth and exact scope matches. An empty
    /// list denies that access kind.
    pub const fn new(
        read_scopes: &'static [&'static str],
        write_scopes: &'static [&'static str],
    ) -> Self {
        Self {
            read: ScopeRequirement::AnyOf(read_scopes),
            write: ScopeRequirement::AnyOf(write_scopes),
            require_auth: true,
        }
    }

    /// Create a policy that admits any authenticated subject for reads and
    /// writes, whatever scopes it holds.
    pub const fn authenticated() -> Self {
        Self {
            read: ScopeRequirement::AnyAuthenticated,
            write: ScopeRequirement::AnyAuthenticated,
            require_auth: true,
        }
    }

    /// Create a policy that denies, rather than fails, when auth is absent,
    /// so host policies decide the response. An empty list denies that access
    /// kind.
    pub const fn optional(
        read_scopes: &'static [&'static str],
        write_scopes: &'static [&'static str],
    ) -> Self {
        Self {
            read: ScopeRequirement::AnyOf(read_scopes),
            write: ScopeRequirement::AnyOf(write_scopes),
            require_auth: false,
        }
    }

    /// Replace the read requirement.
    pub const fn with_read(mut self, read: ScopeRequirement) -> Self {
        self.read = read;
        self
    }

    /// Replace the write requirement.
    pub const fn with_write(mut self, write: ScopeRequirement) -> Self {
        self.write = write;
        self
    }

    fn decide(
        &self,
        subject: Option<&crate::graphql::auth::AuthSubject>,
        matching: &crate::graphql::auth::ScopeMatching,
        kind: EntityAccessKind,
    ) -> async_graphql::Result<bool> {
        let requirement = match kind {
            EntityAccessKind::Read => self.read,
            EntityAccessKind::Write => self.write,
        };
        let Some(subject) = subject else {
            if self.require_auth {
                return Err(
                    crate::graphql::errors::OrmPublicError::unauthenticated().into_graphql_error()
                );
            }
            return Ok(false);
        };
        requirement.admits(subject, matching)
    }
}

impl<B: OrmBackend> EntityPolicy<B> for ScopeEntityPolicy {
    fn can_access_entity<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        kind: EntityAccessKind,
        _surface: EntityAccessSurface,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            match ctx {
                Some(ctx) => self.decide(
                    ctx.auth_subject_opt().as_ref(),
                    crate::graphql::auth::ScopeMatching::of_request(ctx),
                    kind,
                ),
                None => self.decide(None, db.scope_matching(), kind),
            }
        })
    }

    /// With a GraphQL request the decision is the one above. A mutation
    /// hook's nested operation has no request; when the host opted in to
    /// propagating the originating request, its subject is held to the same
    /// requirement. Nothing else is read from `authority`: a named system
    /// access is not a subject.
    fn can_access_entity_with_authority<'a>(
        &'a self,
        authority: crate::graphql::auth::PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        kind: EntityAccessKind,
        _surface: EntityAccessSurface,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            match ctx {
                Some(ctx) => self.decide(
                    ctx.auth_subject_opt().as_ref(),
                    crate::graphql::auth::ScopeMatching::of_request(ctx),
                    kind,
                ),
                None => self.decide(
                    authority
                        .hook_request()
                        .and_then(crate::graphql::auth::HookRequestAuthority::subject),
                    db.scope_matching(),
                    kind,
                ),
            }
        })
    }
}

/// Decides whether a caller may reach an entity at all, before any row is read or
/// written.
///
/// Register an implementation on the database builder. Generated GraphQL roots,
/// relations and repository helpers ask it before they touch the table. It is the
/// coarsest of the three policy layers: [`RowPolicy`] then decides per row and
/// [`FieldPolicy`] per field, and a grant at one layer never overrides a denial at
/// another. [`ScopeEntityPolicy`] is a ready-made scope-based implementation.
///
/// When no entity policy is registered, the database's `AuthorizationMode` decides: an
/// entity that declares a policy key fails closed except in the legacy permissive mode.
pub trait EntityPolicy<B: OrmBackend = DefaultBackend>: Send + Sync {
    /// Whether the caller may access the entity for `kind` on `surface`.
    ///
    /// `Ok(true)` admits the access. `Ok(false)` denies it and the ORM refuses with a
    /// public `FORBIDDEN` error. An `Err` fails the request closed and reaches the client
    /// as the error you return, so keep its message safe to show.
    ///
    /// `ctx` is the GraphQL request, or `None` for a call with no request such as a
    /// repository call. `policy_key` is the entity's declared read or write policy key
    /// for `kind`, or `None` when it declares none. `None` for `ctx` is not authority: do
    /// not treat it as a trusted internal caller.
    fn can_access_entity<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>>;

    /// [`Self::can_access_entity`] with the explicit authority the call is
    /// made under. The ORM always calls this method.
    ///
    /// The default ignores `authority` and calls [`Self::can_access_entity`]
    /// with the same arguments, so a policy that does not override it decides
    /// exactly as before. Override it to decide on a named
    /// [`SystemAccess`](crate::graphql::auth::SystemAccess), to honour a
    /// mutation hook's originating request
    /// ([`PolicyAuthority::hook_request`](crate::graphql::auth::PolicyAuthority::hook_request)),
    /// or to refuse a call that presents no authority at all (`ctx` is `None`
    /// and [`PolicyAuthority::is_none`](crate::graphql::auth::PolicyAuthority::is_none)).
    /// A policy that wraps another forwards `authority` to the inner policy's
    /// `*_with_authority` method.
    #[allow(clippy::too_many_arguments)]
    fn can_access_entity_with_authority<'a>(
        &'a self,
        authority: crate::graphql::auth::PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        let _ = authority;
        self.can_access_entity(ctx, db, entity_name, policy_key, kind, surface)
    }
}

/// Decides whether a caller may read or write one field of an entity.
///
/// Field policies run in addition to [`EntityPolicy`] and [`RowPolicy`]. A field
/// declares a policy key with the entity derive. The two repository decisions default to
/// denying a field that declares a key, so a policy written for GraphQL does not
/// silently grant access to Rust callers.
pub trait FieldPolicy<B: OrmBackend = DefaultBackend>: Send + Sync {
    /// Restore legacy omission of policy-denied generated mutation inputs.
    ///
    /// Return `true` for selected GraphQL entity/field names, or unconditionally
    /// for a global opt-out. Defaults to `false`: denial fails the mutation.
    /// Applies to optional create/upsert fields and supplied update fields;
    /// required create/upsert fields and repository checks remain strict.
    /// A denied conflict field on the insert branch of an upsert returns
    /// `FORBIDDEN` even if the field is optional and this method returns `true`.
    /// Policy errors always propagate, regardless of this setting.
    fn ignore_denied_field_write(
        &self,
        _entity_name: &'static str,
        _field_name: &'static str,
    ) -> bool {
        false
    }

    /// Declare that read decisions for this field depend only on request or
    /// authority context and never inspect `record`.
    ///
    /// Defaults to `false`: generated full-text searches re-check each
    /// matching hit against every indexed source field policy so row-dependent
    /// read policies cannot surface hidden hits or totals. For entities with
    /// `search_relation` sources, any copied target field that returns `false`
    /// causes an observed batched target-table lookup (`WHERE key IN (…)`) per
    /// relation per candidate batch — falling back to per-key `WHERE key = ?`
    /// rechecks only for chunks that contain a denied target row so the
    /// database's own equality decides attribution (reusing chunk-local
    /// field-policy results cached by target primary key, with one transaction
    /// per query on PostgreSQL when a `DbAuthContext` is active) — to evaluate
    /// the field policy against each matching target row; target rows hidden
    /// from the caller by database RLS are not returned to that check. Returning
    /// `true` for every local and relation search source of an entity avoids
    /// those target lookups and allows generated GraphQL search to use the
    /// single-query native connection fast path after the upfront source
    /// preflight check.
    fn is_read_field_row_independent(
        &self,
        _entity_name: &'static str,
        _field_name: &'static str,
        _policy_key: Option<&'static str>,
    ) -> bool {
        false
    }

    /// Whether the GraphQL request may read `field_name` of the entity.
    ///
    /// `record` is the row being resolved as `&dyn Any`, to be downcast to the entity type,
    /// or `None` when the decision is made without a row. `Ok(false)` denies the field and
    /// an `Err` fails the request closed. The decision runs only for a GraphQL request;
    /// Rust callers go through [`Self::can_read_repository_field`].
    fn can_read_field<'a>(
        &'a self,
        ctx: &'a async_graphql::Context<'_>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
        record: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>>;

    #[expect(
        clippy::too_many_arguments,
        reason = "maintain the implemented field policy trait signature"
    )]
    /// Whether the GraphQL request may write `value` to `field_name` of the entity.
    ///
    /// `record` is the existing row for an update, or `None` for a create, and `value` is
    /// the supplied input as `&dyn Any`, or `None` when no value is available. `Ok(false)`
    /// refuses the mutation with a field-write-denied error unless
    /// [`Self::ignore_denied_field_write`] opts that field into omission. An `Err` always
    /// fails the request closed.
    fn can_write_field<'a>(
        &'a self,
        ctx: &'a async_graphql::Context<'_>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
        record: Option<&'a (dyn std::any::Any + Send + Sync)>,
        value: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>>;

    /// Authorize one field selected through a repository-only/full-entity read.
    ///
    /// Existing GraphQL-only policy implementations remain source compatible,
    /// but declared repository field policies fail closed until this method is
    /// implemented deliberately.
    fn can_read_repository_field<'a>(
        &'a self,
        _access: Option<crate::graphql::auth::AccessContext<'a>>,
        _db: &'a crate::db::Database<B>,
        _entity_name: &'static str,
        _field_name: &'static str,
        policy_key: Option<&'static str>,
        _record: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move { Ok(policy_key.is_none()) })
    }

    /// Authorize one field supplied through an ordinary Rust repository input.
    ///
    /// The default denies fields with declared policy keys, preventing the
    /// absence of a GraphQL request context from becoming implicit authority.
    #[expect(
        clippy::too_many_arguments,
        reason = "maintain the implemented field policy trait signature"
    )]
    fn can_write_repository_field<'a>(
        &'a self,
        _access: Option<crate::graphql::auth::AccessContext<'a>>,
        _db: &'a crate::db::Database<B>,
        _entity_name: &'static str,
        _field_name: &'static str,
        policy_key: Option<&'static str>,
        _record: Option<&'a (dyn std::any::Any + Send + Sync)>,
        _value: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move { Ok(policy_key.is_none()) })
    }

    /// [`Self::can_read_repository_field`] with the explicit authority the
    /// call is made under. The ORM always calls this method; the default
    /// ignores `authority` and calls [`Self::can_read_repository_field`].
    ///
    /// `access` keeps its meaning: a named system access arrives there as
    /// `AccessContext::System` and also as
    /// [`PolicyAuthority::system`](crate::graphql::auth::PolicyAuthority::system).
    /// A mutation hook's originating request is not presented to repository
    /// field decisions: `hook_request()` is always `None` here.
    #[allow(clippy::too_many_arguments)]
    fn can_read_repository_field_with_authority<'a>(
        &'a self,
        authority: crate::graphql::auth::PolicyAuthority<'a>,
        access: Option<crate::graphql::auth::AccessContext<'a>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
        record: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        let _ = authority;
        self.can_read_repository_field(access, db, entity_name, field_name, policy_key, record)
    }

    /// [`Self::can_write_repository_field`] with the explicit authority the
    /// call is made under. The ORM always calls this method; the default
    /// ignores `authority` and calls [`Self::can_write_repository_field`].
    #[allow(clippy::too_many_arguments)]
    fn can_write_repository_field_with_authority<'a>(
        &'a self,
        authority: crate::graphql::auth::PolicyAuthority<'a>,
        access: Option<crate::graphql::auth::AccessContext<'a>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
        record: Option<&'a (dyn std::any::Any + Send + Sync)>,
        value: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        let _ = authority;
        self.can_write_repository_field(
            access,
            db,
            entity_name,
            field_name,
            policy_key,
            record,
            value,
        )
    }
}

/// Reads issued on the connection that wrote the post-image.
///
/// The reader borrows that transaction and decides every read for the write
/// being checked: entity, row and field policies receive the same request
/// context, surface and authority as [`RowPolicy::can_write_post_image`]. A
/// generated GraphQL write's reads are decided for its GraphQL caller (field
/// decisions use [`FieldPolicy::can_read_field`]); a repository write's reads
/// use the repository surface under the transaction's own authority.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub struct PostImageReader<'a, 'tx, B: WriteBackend = DefaultWriteBackend> {
    pub(super) transaction: &'a mut MutationContext<'tx, B>,
    pub(super) scope: ReadScope<'a>,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl<'tx, B: WriteBackend> PostImageReader<'_, 'tx, B> {
    /// Start a policy-aware query on the active write transaction, decided
    /// for the write's caller.
    pub fn query<T>(&mut self) -> MutationQuery<'_, 'tx, T, B>
    where
        T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    {
        MutationQuery::with_scope(self.transaction, self.scope)
    }
}

/// Decides whether a caller may read or write one particular row.
///
/// Row policies run after [`EntityPolicy`] has admitted the entity. Each row is
/// passed as `&dyn Any` and downcasts to the entity type. A row the caller can neither
/// read nor write is treated as missing, so a policy never confirms that a hidden row
/// exists. Override [`Self::read_visibility`] and [`Self::write_target_prefilter`] to move
/// the decision into SQL where the contract allows it; the row callbacks are the
/// authority and are asked for every selected row.
pub trait RowPolicy<B: OrmBackend = DefaultBackend>: Send + Sync {
    /// Declare what `read_visibility` can return for this entity and policy key.
    ///
    /// Keyset pagination serves a GraphQL request only with `Complete` or
    /// `Unrestricted` visibility. Generated schema builders refuse an exposed
    /// Keyset root for an entity declared
    /// [`super::super::ReadVisibilityCapability::ResidualOnly`], a contradiction the
    /// host wrote. The default, `Unknown`, keeps the root registered;
    /// `Database::keyset_read_policy_diagnostics` reports it. Return `Complete`
    /// when `read_visibility` returns `Complete` or `Unrestricted` for this
    /// entity on at least some GraphQL requests. The declaration never grants
    /// access or bypasses runtime checks: a GraphQL Keyset request that still
    /// gets residual visibility is refused with `AUTHORIZATION_MISCONFIGURED`.
    fn read_visibility_capability(
        &self,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
    ) -> super::super::ReadVisibilityCapability {
        super::super::ReadVisibilityCapability::Unknown
    }

    /// Describe read visibility for this request, entity, and access surface.
    /// The default preserves callback-only authorization. A complete predicate
    /// (or `Unrestricted`) replaces row callbacks only on read paths that
    /// explicitly support this contract (including typed projections and group pages). Errors fail the request closed.
    ///
    /// With [`DatabaseBuilder::narrow_bulk_writes_to_read_visibility`](crate::db::DatabaseBuilder::narrow_bulk_writes_to_read_visibility)
    /// on, which is the default since the breaking release (pass `false` to
    /// opt out), generated GraphQL `updateMany` and
    /// `deleteMany` also ask, on the `GraphqlMutation` surface, when
    /// [`Self::write_target_prefilter`] returns `None`. A `Prefilter` or
    /// `Complete` predicate then narrows their locking read: rows outside it
    /// are never passed to a row callback, and are never locked on PostgreSQL.
    /// An error returned here on that surface then refuses the bulk write, so
    /// return `CallbackOnly` for callers whose bulk writes must keep working.
    /// On SQL Server they are not locked only with the separate opt-in
    /// [`DatabaseBuilder::mssql_snapshot_bulk_write_targets`](crate::db::DatabaseBuilder::mssql_snapshot_bulk_write_targets),
    /// which gives up a serializable bulk-write transaction for it.
    /// Every selected row is still classified by the row callbacks. A row outside the predicate is left out even if
    /// [`Self::can_write_row`] would allow it; return a write-target
    /// prefilter that selects such rows if callers may bulk-write rows they
    /// cannot read. An error then refuses the bulk write.
    fn read_visibility<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a crate::db::Database<B>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<super::super::ReadVisibility>> {
        Box::pin(async { Ok(super::super::ReadVisibility::CallbackOnly) })
    }

    /// Whether the caller may read `row` of `entity_name` on `surface`.
    ///
    /// `Ok(false)` hides the row as if it did not exist and an `Err` fails the request
    /// closed. `row` is the loaded row as `&dyn Any`, to be downcast to the entity type.
    /// `policy_key` is the entity's declared read policy key, or `None`.
    fn can_read_row<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>>;

    /// Explicitly authorize release of a trusted generated deleted preimage.
    ///
    /// The default denies. Ordinary `can_read_row` or `Unrestricted` visibility
    /// does not prove visibility under database RLS after a row disappears.
    /// Implementations must independently enforce every applicable tenant/owner
    /// and database-session condition. A hidden-source propagation edge also
    /// asks before retaining the deleted row. Repository enqueue has no GraphQL
    /// context. Deny if the available authority cannot prove access. Live and
    /// replay delivery check again with the subscription context.
    /// Entity and selected-field checks remain independent. Generated subscriptions
    /// suppress preimages under Complete/Prefilter SQL visibility regardless.
    fn can_read_deleted_preimage<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a crate::db::Database<B>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
        _row: &'a (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }

    /// Explicitly authorize disclosure of a committed relation transition to
    /// its former target.
    ///
    /// When a generated update moves a source row away from a relation
    /// target, a generated `Changed` subscription on that former target may
    /// receive one propagated invalidation for it, after commit. The ORM asks
    /// this method only once the transition's commit receipt is sealed, the
    /// subscriber holds the source's `Changed` operation authority and
    /// assurance, and the current source row and former target are each
    /// readable under entity, read-visibility (including SQL and RLS) and row
    /// policies, with their keys, mapped relation fields and the source's
    /// relation field passing the field policy. Every later hop, the former
    /// target's own `Changed` operation and selected fields are still checked
    /// afterwards, and the whole release, including this method, runs again
    /// after the payload is prepared.
    ///
    /// The default denies, so no former target learns of a historical
    /// association unless the host opts in. Reading the current rows is not
    /// enough on its own: a past tuple can disclose an association that the
    /// subscriber's current authority over either row no longer covers (a
    /// moved tenant or owner, a field policy that depends on record values,
    /// or database RLS). Implementations decide with the current request
    /// context. `transition` is issued only by the committing transaction;
    /// `source_row` is the current source row and `former_target_row` the
    /// current former target, each as `&dyn Any` of its entity type.
    /// `Ok(false)` or an error suppresses that invalidation only; the new
    /// target's invalidation is authorized independently.
    fn can_read_relation_transition<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a crate::db::Database<B>,
        _surface: EntityAccessSurface,
        _transition: &'a super::relation_transition::RelationTransition,
        _source_row: &'a (dyn std::any::Any + Send + Sync),
        _former_target_row: &'a (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }

    /// Whether the caller may write `row` of `entity_name` on `surface`.
    ///
    /// For an update or delete `row` is the existing row. The ORM also checks the
    /// persisted post-image through [`Self::can_write_post_image`] before commit, whose
    /// default calls this method. `Ok(false)` refuses the write with `FORBIDDEN` and an `Err`
    /// fails it closed. `policy_key` is the entity's declared write policy key, or `None`.
    fn can_write_row<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>>;

    /// [`Self::read_visibility`] with the explicit authority the call is made
    /// under. The ORM always calls this method; the default ignores
    /// `authority` and calls [`Self::read_visibility`]. See
    /// [`EntityPolicy::can_access_entity_with_authority`].
    ///
    /// During a clock-bound authorized page
    /// ([`EntityQuery::fetch_authorized_page_with_clock`](super::super::EntityQuery::fetch_authorized_page_with_clock)
    /// or [`EntityQuery::fetch_authorized_page`](super::super::EntityQuery::fetch_authorized_page)
    /// with `with_pinned_clock` / `with_exact_clock`), `authority.cursor_policy_clock()`
    /// and `authority.policy_clock()` carry the verified page-1 or
    /// cursor-authenticated [`PolicyClock`](super::super::PolicyClock) (resolved
    /// after authenticating the `gomp2` cursor). On other reads,
    /// `authority.policy_clock()` carries any bound query, scoped, or GraphQL
    /// request `PolicyClock`. Always re-evaluate current tenant/principal
    /// authorization fresh on every page: a pinned cutoff clock is never frozen
    /// authority.
    fn read_visibility_with_authority<'a>(
        &'a self,
        authority: crate::graphql::auth::PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<super::super::ReadVisibility>> {
        let _ = authority;
        self.read_visibility(ctx, db, entity_name, policy_key, surface)
    }

    /// [`Self::can_read_row`] with the explicit authority the call is made
    /// under. The ORM always calls this method; the default ignores
    /// `authority` and calls [`Self::can_read_row`].
    ///
    /// During a clock-bound authorized page, `authority.cursor_policy_clock()`
    /// and `authority.policy_clock()` carry the exact same verified
    /// [`PolicyClock`](super::super::PolicyClock) delivered to
    /// [`Self::read_visibility_with_authority`].
    #[allow(clippy::too_many_arguments)]
    fn can_read_row_with_authority<'a>(
        &'a self,
        authority: crate::graphql::auth::PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        let _ = authority;
        self.can_read_row(ctx, db, entity_name, policy_key, surface, row)
    }

    /// [`Self::can_write_row`] with the explicit authority the call is made
    /// under. The default ignores `authority` and calls [`Self::can_write_row`].
    /// The default post-image check also calls this method.
    ///
    /// [`Self::can_read_deleted_preimage`] has no authority variant and may
    /// receive no context for repository enqueue. The callbacks
    /// [`Self::can_read_relation_transition`] and [`Self::write_target_prefilter`]
    /// receive the GraphQL request or subscription context.
    #[allow(clippy::too_many_arguments)]
    fn can_write_row_with_authority<'a>(
        &'a self,
        authority: crate::graphql::auth::PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        let _ = authority;
        self.can_write_row(ctx, db, entity_name, policy_key, surface, row)
    }

    /// Authorize a persisted row before commit, using `reader` for any reads
    /// that need the write transaction's state. The default delegates to
    /// [`Self::can_write_row_with_authority`], preserving existing policies.
    ///
    /// A read through `db.pool()` uses a separate connection. It can see stale
    /// data, miss the uncommitted row, or wait on the write's own locks.
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    #[allow(clippy::too_many_arguments)]
    fn can_write_post_image<'a>(
        &'a self,
        authority: crate::graphql::auth::PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
        _reader: PostImageReader<'a, '_, B>,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>>
    where
        B: WriteBackend,
    {
        self.can_write_row_with_authority(authority, ctx, db, entity_name, policy_key, surface, row)
    }

    /// Optionally narrow, in SQL, the rows a generated GraphQL write selects
    /// as its targets.
    ///
    /// Generated GraphQL `update`, `delete`, `updateMany` and `deleteMany`
    /// lock the rows their key or filter selects and then classify each with
    /// [`Self::can_write_row`] and [`Self::can_read_row`]; a row the caller
    /// can neither write nor read is treated as missing. Return a predicate
    /// that selects the rows this caller can read **or** write, and rows
    /// outside it are never selected or passed to a callback, and on
    /// PostgreSQL never locked, which removes the timing and lock-contention
    /// difference between a hidden row and a missing one. On SQL Server a
    /// scan of the single `UPDLOCK, HOLDLOCK` read can still lock rows outside
    /// it, unless a bulk write uses
    /// [`mssql_snapshot_bulk_write_targets`](crate::db::DatabaseBuilder::mssql_snapshot_bulk_write_targets).
    /// It also keeps hidden rows out of
    /// [`PaginationConfig::max_bulk_write_rows`](super::super::PaginationConfig::max_bulk_write_rows).
    ///
    /// The predicate only narrows. Every selected row still goes through the
    /// row callbacks, so it can never grant a write. A row it leaves out is
    /// treated exactly like a missing row, including a row the callbacks
    /// would have allowed, so it must not exclude rows the caller can write.
    /// The default, `None`, declares no prefilter. A bulk write then narrows
    /// by the SQL predicate of [`Self::read_visibility`], when it has one,
    /// unless the database opted out with
    /// [`narrow_bulk_writes_to_read_visibility(false)`](crate::db::DatabaseBuilder::narrow_bulk_writes_to_read_visibility),
    /// which keeps the callback-only behaviour. A returned predicate takes precedence over read visibility in
    /// both modes. `policy_key` is the
    /// entity's write policy key. Errors fail the write closed. Repository
    /// writes do not ask.
    fn write_target_prefilter<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a crate::db::Database<B>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<Option<super::super::ReadPredicate>>>
    {
        Box::pin(async { Ok(None) })
    }

    /// Optionally return a relation-scoped [`ReadPredicate`](super::super::ReadPredicate)
    /// that narrows a generated static GraphQL relation without altering the
    /// target entity's global [`Self::read_visibility`] or root-query audience.
    ///
    /// The default returns `Ok(None)`, preserving existing behavior identically
    /// for all relations that do not opt in.
    ///
    /// When `Ok(Some(predicate))` is returned, the ORM validates that
    /// `predicate` belongs to the target entity and backend, checks all
    /// [`ReadPredicate`](super::super::ReadPredicate) composition budgets, and
    /// combines it via logical conjunction (`AND`) with the target entity's own
    /// [`Self::read_visibility`] and any validated caller `where` filter before
    /// per-parent pagination, authorized scans, and total counts. The same
    /// relation-scoped predicate also applies to generated `#[relation(filter)]`
    /// predicates and `#[relation(order_aggregate = ...)]` count orderings for
    /// that relation.
    ///
    /// This hook only narrows: it never broadens visibility, never suppresses
    /// residual [`Self::can_read_row`] checks when the target's own visibility
    /// is `CallbackOnly` or `Prefilter`, and never grants entity, operation, or
    /// field access. Returning an `Err` fails the relation closed before any
    /// child SQL executes.
    fn relation_read_predicate<'a>(
        &'a self,
        _authority: crate::graphql::auth::PolicyAuthority<'a>,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a crate::db::Database<B>,
        _scope: RelationReadScope,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<Option<super::super::ReadPredicate>>>
    {
        Box::pin(async { Ok(None) })
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// Shapes or validates generated write inputs once per row, before mutation hooks.
/// Bulk updates receive each locked existing row and an independent copy of the
/// original input; different rows may produce different values. A refusal aborts
/// the transaction. External side effects must be deferred until after commit.
///
/// Each `before_*` method receives the generated input as `&mut dyn Any`, to be downcast
/// to the entity's input type. Its default does nothing. Returning an error aborts the
/// write. The `*_with_context` forms receive the whole [`WriteInputContext`] and by
/// default forward to the plain forms, so override only one of each pair.
pub trait WriteInputTransform<B: WriteBackend = DefaultWriteBackend>: Send + Sync {
    /// [`Self::before_create`] with the write's [`WriteInputContext`]. The default forwards
    /// the request context, database and entity name to [`Self::before_create`].
    ///
    /// # Errors
    ///
    /// The default fails when the write context refuses its database handle, as a
    /// read snapshot does, and otherwise returns whatever [`Self::before_create`] returns.
    fn before_create_with_context<'a>(
        &'a self,
        write_ctx: &'a mut WriteInputContext<'_, '_, B>,
        input: &'a mut (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            let db = write_ctx
                .database()
                .map_err(crate::graphql::errors::graphql_error_from_sqlx)?;
            self.before_create(write_ctx.graphql_ctx(), db, write_ctx.entity_name(), input)
                .await
        })
    }

    /// [`Self::before_update`] with the write's [`WriteInputContext`]. The default forwards
    /// the request context, database, entity name and existing row to
    /// [`Self::before_update`].
    ///
    /// # Errors
    ///
    /// The default fails when the write context refuses its database handle, as a
    /// read snapshot does, and otherwise returns whatever [`Self::before_update`] returns.
    fn before_update_with_context<'a>(
        &'a self,
        write_ctx: &'a mut WriteInputContext<'_, '_, B>,
        existing_row: Option<&'a (dyn std::any::Any + Send + Sync)>,
        input: &'a mut (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            let db = write_ctx
                .database()
                .map_err(crate::graphql::errors::graphql_error_from_sqlx)?;
            self.before_update(
                write_ctx.graphql_ctx(),
                db,
                write_ctx.entity_name(),
                existing_row,
                input,
            )
            .await
        })
    }

    /// [`Self::before_upsert`] with the write's [`WriteInputContext`]. The default forwards
    /// the request context, database and entity name to [`Self::before_upsert`].
    ///
    /// # Errors
    ///
    /// The default fails when the write context refuses its database handle, as a
    /// read snapshot does, and otherwise returns whatever [`Self::before_upsert`] returns.
    fn before_upsert_with_context<'a>(
        &'a self,
        write_ctx: &'a mut WriteInputContext<'_, '_, B>,
        input: &'a mut (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            let db = write_ctx
                .database()
                .map_err(crate::graphql::errors::graphql_error_from_sqlx)?;
            self.before_upsert(write_ctx.graphql_ctx(), db, write_ctx.entity_name(), input)
                .await
        })
    }

    /// Shape or validate a create input before mutation hooks run. The default does nothing.
    ///
    /// `input` is the generated create input, to be downcast to the entity's input type.
    /// `ctx` is the GraphQL request, or `None` for a write with no request. An error aborts
    /// the transaction.
    fn before_create<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        input: &'a mut (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<()>> {
        let _ = (ctx, db, entity_name, input);
        Box::pin(async { Ok(()) })
    }

    /// Shape or validate an update input before mutation hooks run. The default does
    /// nothing.
    ///
    /// `existing_row` is the locked row being updated as `&dyn Any`, when the write has
    /// one. A bulk update calls this once per locked row with an independent copy of the
    /// input. An error aborts the transaction.
    fn before_update<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        existing_row: Option<&'a (dyn std::any::Any + Send + Sync)>,
        input: &'a mut (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<()>> {
        let _ = (ctx, db, entity_name, existing_row, input);
        Box::pin(async { Ok(()) })
    }

    /// Shape or validate an upsert input before mutation hooks run. The default calls
    /// [`Self::before_create`], so an implementation that only overrides create covers
    /// upserts too.
    fn before_upsert<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a crate::db::Database<B>,
        entity_name: &'static str,
        input: &'a mut (dyn std::any::Any + Send + Sync),
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<()>> {
        self.before_create(ctx, db, entity_name, input)
    }
}
