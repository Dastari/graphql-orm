#![deny(missing_docs)]

use super::super::OrmBackend;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use super::super::query::Entity;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use super::super::{DefaultWriteBackend, WriteBackend};
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use super::mutation_query::ReadScope;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use super::policies::{EntityAccessKind, EntityAccessSurface};

/// An explicit authority and the handle its policy decisions run on.
///
/// Internal to the ORM: a transaction's own checks build one from the
/// transaction, and pool-level repository paths from their `Database`.
pub(crate) struct PolicyView<'a, B: OrmBackend> {
    pub(crate) db: &'a crate::db::Database<B>,
    pub(crate) authority: crate::graphql::auth::PolicyAuthority<'a>,
}

impl<B: OrmBackend> Clone for PolicyView<'_, B> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<B: OrmBackend> Copy for PolicyView<'_, B> {}

impl<'a, B: OrmBackend> PolicyView<'a, B> {
    /// A handle's own authority: its named system access, if any.
    pub(crate) fn of(db: &'a crate::db::Database<B>) -> Self {
        Self {
            db,
            authority: db.policy_authority(),
        }
    }
}

/// The policy checks of one transaction's own operations; see
/// [`MutationContext::__policy`](super::MutationContext::__policy).
///
/// Entity and row decisions made through its methods run under the
/// transaction's authority. Everything else, including repository field
/// decisions and anything that takes a `&Database`, goes through `Deref` to
/// the transaction's plain handle and presents no originating request.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[doc(hidden)]
pub struct TransactionPolicyHandle<'tx, B: WriteBackend = DefaultWriteBackend> {
    pub(super) db: crate::db::Database<B>,
    pub(super) hook_request: Option<std::sync::Arc<crate::graphql::auth::HookRequestAuthority>>,
    /// Ties the handle to the transaction's lifetime, so it is not `'static`.
    pub(super) _transaction: std::marker::PhantomData<&'tx ()>,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl<B: WriteBackend> std::ops::Deref for TransactionPolicyHandle<'_, B> {
    type Target = crate::db::Database<B>;

    fn deref(&self) -> &Self::Target {
        &self.db
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl<B: WriteBackend> TransactionPolicyHandle<'_, B> {
    pub(crate) fn view(&self) -> PolicyView<'_, B> {
        PolicyView {
            db: &self.db,
            authority: crate::graphql::auth::PolicyAuthority::new(
                self.db.system_access(),
                self.hook_request.as_deref(),
            ),
        }
    }

    pub async fn can_access_entity(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> async_graphql::Result<bool> {
        let view = self.view();
        view.db
            .can_access_entity_as(view.authority, ctx, entity_name, policy_key, kind, surface)
            .await
    }

    pub async fn ensure_entity_access(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> async_graphql::Result<()> {
        let view = self.view();
        view.db
            .ensure_entity_access_as(view.authority, ctx, entity_name, policy_key, kind, surface)
            .await
    }

    pub async fn can_read_row(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &(dyn std::any::Any + Send + Sync),
    ) -> async_graphql::Result<bool> {
        let view = self.view();
        view.db
            .can_read_row_as(view.authority, ctx, entity_name, policy_key, surface, row)
            .await
    }

    pub async fn can_write_row(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &(dyn std::any::Any + Send + Sync),
    ) -> async_graphql::Result<bool> {
        let view = self.view();
        view.db
            .can_write_row_as(view.authority, ctx, entity_name, policy_key, surface, row)
            .await
    }

    pub async fn ensure_writable_row(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &(dyn std::any::Any + Send + Sync),
    ) -> async_graphql::Result<()> {
        let view = self.view();
        view.db
            .ensure_writable_row_as(view.authority, ctx, entity_name, policy_key, surface, row)
            .await
    }

    pub async fn read_visibility<T: Entity + 'static>(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        surface: EntityAccessSurface,
    ) -> async_graphql::Result<super::super::ReadVisibility> {
        let view = self.view();
        view.db
            .read_visibility_as::<T>(view.authority, ctx, surface)
            .await
    }

    pub async fn authorize_write_target(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        read_policy: Option<&'static str>,
        write_policy: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &(dyn std::any::Any + Send + Sync),
    ) -> async_graphql::Result<bool> {
        let view = self.view();
        view.db
            .authorize_write_target_as(
                view.authority,
                ctx,
                entity_name,
                read_policy,
                write_policy,
                surface,
                row,
            )
            .await
    }
}

/// Compiles only while [`TransactionPolicyHandle`] is not `Clone`: a second
/// impl would make the trait selection below ambiguous.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[allow(dead_code)]
mod transaction_policy_handle_is_not_clone {
    trait AmbiguousIfClone<A> {
        fn check() {}
    }
    impl<T> AmbiguousIfClone<()> for T {}
    impl<T: Clone> AmbiguousIfClone<u8> for T {}
    fn assert<B: super::WriteBackend>() {
        <super::TransactionPolicyHandle<'static, B> as AmbiguousIfClone<_>>::check();
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(super) async fn authorize_repository_row<T, B>(
    view: PolicyView<'_, B>,
    row: &T,
) -> crate::Result<bool>
where
    T: Entity,
    B: WriteBackend,
{
    if !repository_row_readable::<T, B>(view, ReadScope::repository(), row).await? {
        return Ok(false);
    }
    ensure_repository_row_fields::<T, B>(view.db, ReadScope::repository(), row).await?;
    Ok(true)
}

/// The row half of [`authorize_repository_row`]: whether the row policy lets
/// `scope` read `row`.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(super) async fn repository_row_readable<T, B>(
    view: PolicyView<'_, B>,
    scope: ReadScope<'_>,
    row: &T,
) -> crate::Result<bool>
where
    T: Entity,
    B: WriteBackend,
{
    let metadata = T::metadata();
    let record = row.repository_policy_record();
    let db = view.db;
    if db.row_policy().is_some() {
        let record = record.ok_or_else(|| {
            crate::graphql::errors::sqlx_error_from_public(
                crate::graphql::errors::OrmPublicError::new(
                    crate::graphql::errors::OrmErrorCode::AuthorizationMisconfigured,
                )
                .with_internal(
                    "entity does not expose the generated repository policy-record capability",
                ),
            )
        })?;
        if !db
            .can_read_row_as(
                view.authority,
                scope.ctx,
                metadata.entity_name,
                metadata.read_policy,
                scope.surface,
                record,
            )
            .await
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The field half of [`authorize_repository_row`], for a row already readable.
/// A read made for a GraphQL request asks the field policy's GraphQL read
/// decision with that request; otherwise the repository field decision.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(super) async fn ensure_repository_row_fields<T, B>(
    db: &crate::db::Database<B>,
    scope: ReadScope<'_>,
    row: &T,
) -> crate::Result<()>
where
    T: Entity,
    B: WriteBackend,
{
    let metadata = T::metadata();
    let record = row.repository_policy_record();
    if let Some(ctx) = scope.ctx {
        for field in T::repository_field_policies() {
            db.ensure_readable_field(
                ctx,
                metadata.entity_name,
                field.api_name,
                field.read_policy,
                record,
            )
            .await
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        }
        return Ok(());
    }
    for field in T::repository_field_policies() {
        db.ensure_repository_readable_field(
            None,
            metadata.entity_name,
            field.api_name,
            field.read_policy,
            record,
        )
        .await
        .map_err(crate::graphql::errors::sqlx_error_from_public)?;
    }
    Ok(())
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(in super::super) async fn ensure_transaction_entity_write_access<T: Entity, B: WriteBackend>(
    view: PolicyView<'_, B>,
) -> crate::Result<()> {
    super::super::ensure_sql_write_allowed()?;
    let metadata = T::metadata();
    view.db
        .ensure_entity_access_as(
            view.authority,
            None,
            metadata.entity_name,
            metadata.write_policy,
            EntityAccessKind::Write,
            EntityAccessSurface::Repository,
        )
        .await
        .map_err(crate::graphql::errors::sqlx_error_from_graphql)
}
