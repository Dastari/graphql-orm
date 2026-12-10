use std::collections::BTreeMap;
use std::sync::Arc;

use crate::{
    AiError, AiToolDescriptor, AiToolOperationKind, GraphqlExecutionTargetId,
    GraphqlGeneratedOperationKind,
};

use super::descriptor::AiReplayableSubscriptionSourceDescriptor;
use super::source::AiReplayableSubscriptionSource;

#[derive(Clone)]
struct RegisteredReplaySource {
    descriptor: AiReplayableSubscriptionSourceDescriptor,
    source: Arc<dyn AiReplayableSubscriptionSource>,
}

/// Default-deny registry for authenticated replayable subscription sources.
///
/// A semantic `ReplayThenLive` declaration without an exact source
/// registration remains unavailable. Registration never grants execution or
/// disclosure authority.
#[derive(Clone, Default)]
pub struct AiReplayableSubscriptionSourceRegistry {
    sources: BTreeMap<(GraphqlExecutionTargetId, String), RegisteredReplaySource>,
}

impl AiReplayableSubscriptionSourceRegistry {
    /// Creates an empty, deny-all source registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers one exact target/semantic-operation source.
    ///
    /// # Errors
    ///
    /// Returns an error for a malformed descriptor or duplicate coordinate.
    pub fn register(
        &mut self,
        descriptor: AiReplayableSubscriptionSourceDescriptor,
        source: Arc<dyn AiReplayableSubscriptionSource>,
    ) -> Result<(), AiError> {
        let validated = AiReplayableSubscriptionSourceDescriptor::new(
            descriptor.source_id().to_owned(),
            descriptor.source_version().to_owned(),
            descriptor.target_id().clone(),
            descriptor.semantic_operation_fingerprint().to_owned(),
        )?;
        if validated != descriptor {
            return Err(AiError::InvalidConfiguration(
                "subscription source descriptor fingerprint is stale".to_owned(),
            ));
        }
        let key = (
            descriptor.target_id().clone(),
            descriptor.semantic_operation_fingerprint().to_owned(),
        );
        #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "_mssql")))]
        drop(source);
        let registered = RegisteredReplaySource { descriptor, source };
        if self.sources.insert(key, registered).is_some() {
            return Err(AiError::AlreadyExists(
                "replayable subscription source".to_owned(),
            ));
        }
        Ok(())
    }

    /// Returns whether an exact compiled subscription has a registered source.
    /// Discovery only; this does not authorize opening it.
    pub fn contains_compiled(&self, descriptor: &AiToolDescriptor) -> bool {
        let Some(contract) = descriptor.graphql_contract.as_ref() else {
            return false;
        };
        let Some(semantic) = contract.semantic_operation() else {
            return false;
        };
        let registered = self.sources.get(&(
            contract.target_id.clone(),
            semantic.operation_fingerprint().to_owned(),
        ));
        descriptor.operation_kind == AiToolOperationKind::Subscription
            && semantic.kind() == GraphqlGeneratedOperationKind::Subscription
            && registered.is_some_and(|registered| {
                registered.descriptor.target_id() == &contract.target_id
                    && registered.descriptor.semantic_operation_fingerprint()
                        == semantic.operation_fingerprint()
            })
    }

    pub(crate) fn resolve_compiled(
        &self,
        descriptor: &AiToolDescriptor,
    ) -> Result<AiResolvedReplaySource, AiError> {
        let contract = descriptor
            .graphql_contract
            .as_ref()
            .ok_or(AiError::Forbidden)?;
        let semantic = contract.semantic_operation().ok_or(AiError::Forbidden)?;
        if descriptor.operation_kind != AiToolOperationKind::Subscription
            || semantic.kind() != GraphqlGeneratedOperationKind::Subscription
        {
            return Err(AiError::Forbidden);
        }
        let registered = self
            .sources
            .get(&(
                contract.target_id.clone(),
                semantic.operation_fingerprint().to_owned(),
            ))
            .ok_or(AiError::Forbidden)?;
        Ok(AiResolvedReplaySource {
            descriptor: registered.descriptor.clone(),
            source: registered.source.clone(),
        })
    }
}

#[derive(Clone)]
pub(crate) struct AiResolvedReplaySource {
    pub descriptor: AiReplayableSubscriptionSourceDescriptor,
    pub source: Arc<dyn AiReplayableSubscriptionSource>,
}
