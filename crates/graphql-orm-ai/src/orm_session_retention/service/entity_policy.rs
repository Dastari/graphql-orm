use std::sync::Arc;

use graphql_orm::db::Database;
use graphql_orm::graphql::orm::{EntityAccessKind, EntityAccessSurface, EntityPolicy};

use super::super::support::RUN_CHECKPOINT_RETENTION_POLICY;
use crate::AiOrmBackend;

#[derive(Clone)]
pub(super) struct SessionRetentionEntityPolicy {
    pub(super) delegate: Option<Arc<dyn EntityPolicy<AiOrmBackend>>>,
}

impl EntityPolicy<AiOrmBackend> for SessionRetentionEntityPolicy {
    fn can_access_entity<'a>(
        &'a self,
        context: Option<&'a async_graphql::Context<'_>>,
        database: &'a Database<AiOrmBackend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        if surface == EntityAccessSurface::RetentionMaintenance {
            let allowed = entity_name == "AiRunCheckpointRecord"
                && policy_key == Some(RUN_CHECKPOINT_RETENTION_POLICY)
                && kind == EntityAccessKind::Write;
            return Box::pin(async move { Ok(allowed) });
        }
        if let Some(delegate) = &self.delegate {
            return delegate.can_access_entity(
                context,
                database,
                entity_name,
                policy_key,
                kind,
                surface,
            );
        }
        // Without a host policy the worker keeps the repository access it
        // uses; GraphQL surfaces through this handle stay refused.
        let allowed = surface == EntityAccessSurface::Repository;
        Box::pin(async move { Ok(allowed) })
    }
}
