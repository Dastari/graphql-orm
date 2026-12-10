use std::sync::Arc;

use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use serde_json::Value;

use crate::{AiError, AiScope, ModelRequest};

use super::super::registry::AiEntityReferenceRegistry;
use super::super::types::{
    AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE, AiEntityReferenceInput, AiEntityReferenceResolver,
    AiResolvedEntityReference,
};
use super::request::ModelDispatchRequest;

impl ModelDispatchRequest {
    pub(crate) fn expire_for_test(&mut self) {
        self.references_mut().set_resolved_at_for_test(
            std::time::Instant::now()
                .checked_sub(
                    AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE + std::time::Duration::from_secs(1),
                )
                .expect("monotonic clock can step back for expired deadline test"),
        );
    }

    pub(crate) async fn resolved_for_test(
        mut request: ModelRequest,
        reference: AiEntityReferenceInput,
        data: Value,
    ) -> Self {
        struct SingleResolved(AiEntityReferenceInput, Value);

        #[async_trait]
        impl AiEntityReferenceResolver for SingleResolved {
            async fn resolve(
                &self,
                _principal: &AuthPrincipal,
                _scope: &AiScope,
                reference: &AiEntityReferenceInput,
            ) -> Result<Option<AiResolvedEntityReference>, AiError> {
                if reference == &self.0 {
                    Ok(Some(AiResolvedEntityReference::new(self.1.clone())))
                } else {
                    Ok(None)
                }
            }
        }

        let registry = AiEntityReferenceRegistry::new(
            [reference.kind.clone()],
            Arc::new(SingleResolved(reference.clone(), data)),
        )
        .expect("test entity-reference registry should build");
        request.input.push(registry.model_input_block(&reference));
        let principal = AuthPrincipal::User(agql_auth::AuthUser {
            user_id: "reference-test-user".to_owned(),
            session_id: uuid::Uuid::new_v4(),
            roles: vec![],
            scopes: vec![],
            session: agql_auth::SessionContext::default(),
            token_claims: agql_auth::AccessTokenMetadata::default(),
        });
        Self::resolve(
            Some(&registry),
            &principal,
            &AiScope::new("project", "test"),
            request,
        )
        .await
    }
}
