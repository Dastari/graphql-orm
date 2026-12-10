use std::any::Any;

use graphql_orm::db::Database;
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::auth::{AccessContext, PolicyAuthority};
use graphql_orm::graphql::orm::FieldPolicy;

use crate::AiOrmBackend;

/// A host policy that refuses every field decision on every surface.
pub(crate) struct DenyEverything;

impl FieldPolicy<AiOrmBackend> for DenyEverything {
    fn can_read_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database<AiOrmBackend>,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }

    fn can_write_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database<AiOrmBackend>,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }

    fn can_read_repository_field<'a>(
        &'a self,
        _: Option<AccessContext<'a>>,
        _: &'a Database<AiOrmBackend>,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }

    fn can_write_repository_field<'a>(
        &'a self,
        _: Option<AccessContext<'a>>,
        _: &'a Database<AiOrmBackend>,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
}

/// A host policy whose repository refusals are written only in the
/// authority-aware methods; the legacy methods would allow.
pub(super) struct RefusesInAuthorityAwareMethods;

impl FieldPolicy<AiOrmBackend> for RefusesInAuthorityAwareMethods {
    fn can_read_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database<AiOrmBackend>,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_write_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database<AiOrmBackend>,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_read_repository_field<'a>(
        &'a self,
        _: Option<AccessContext<'a>>,
        _: &'a Database<AiOrmBackend>,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_write_repository_field<'a>(
        &'a self,
        _: Option<AccessContext<'a>>,
        _: &'a Database<AiOrmBackend>,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_read_repository_field_with_authority<'a>(
        &'a self,
        authority: PolicyAuthority<'a>,
        _: Option<AccessContext<'a>>,
        _: &'a Database<AiOrmBackend>,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        // Admits the named worker only; a call with no authority is refused.
        Box::pin(async move { Ok(authority.system().is_some_and(|a| a.name == "worker")) })
    }

    fn can_write_repository_field_with_authority<'a>(
        &'a self,
        authority: PolicyAuthority<'a>,
        _: Option<AccessContext<'a>>,
        _: &'a Database<AiOrmBackend>,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move { Ok(authority.system().is_some_and(|a| a.name == "worker")) })
    }
}

/// A host policy that marks only a single host field as row-independent.
pub(super) struct SelectiveRowIndependentPolicy;

impl FieldPolicy<AiOrmBackend> for SelectiveRowIndependentPolicy {
    fn is_read_field_row_independent(
        &self,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
    ) -> bool {
        entity_name == "HostEntity"
            && field_name == "title"
            && policy_key == Some("host.title.read")
    }

    fn can_read_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database<AiOrmBackend>,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_write_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database<AiOrmBackend>,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

pub(super) async fn host() -> Database<AiOrmBackend> {
    let mut database = Database::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    database.set_field_policy(DenyEverything);
    database
}
