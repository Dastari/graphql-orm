use std::sync::Arc;

use graphql_orm::db::Database;
use graphql_orm::graphql::orm::{EntityAccessKind, EntityAccessSurface, EntityPolicy};

use super::types::AiTrustedWorkerEntityFallback;
use crate::AiOrmBackend;

#[derive(Clone)]
struct ProviderWebhookReceiptEntityPolicy {
    delegate: Option<Arc<dyn EntityPolicy<AiOrmBackend>>>,
    fallback: AiTrustedWorkerEntityFallback,
}

impl EntityPolicy<AiOrmBackend> for ProviderWebhookReceiptEntityPolicy {
    fn can_access_entity<'a>(
        &'a self,
        context: Option<&'a async_graphql::Context<'_>>,
        database: &'a Database<AiOrmBackend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        if entity_name == "AiProviderWebhookReceiptRecord"
            && policy_key.is_none()
            && surface == EntityAccessSurface::Repository
        {
            return Box::pin(async { Ok(true) });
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
        let allowed = self.fallback == AiTrustedWorkerEntityFallback::AllowRepository
            && surface == EntityAccessSurface::Repository;
        Box::pin(async move { Ok(allowed) })
    }
}

pub(crate) fn with_provider_webhook_receipt_policy(
    mut database: Database<AiOrmBackend>,
    fallback: AiTrustedWorkerEntityFallback,
) -> Database<AiOrmBackend> {
    let delegate = database.entity_policy().cloned();
    database.set_entity_policy(ProviderWebhookReceiptEntityPolicy { delegate, fallback });
    database
}
