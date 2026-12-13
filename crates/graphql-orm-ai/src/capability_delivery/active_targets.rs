//! Registered capability-to-target snapshot.

use std::collections::BTreeMap;

use crate::{AiCapabilityIndex, AiToolCatalog, AiToolId, GraphqlExecutionTargetId};

/// Snapshot of registered capability-to-target mappings from an
/// [`AiToolCatalog`], used by [`AiCapabilityDiscoveryBroker`](super::AiCapabilityDiscoveryBroker) as defence in
/// depth to ensure every entry and grouped operation in a capability index
/// belongs to that index's declared logical target.
#[derive(Clone, Debug, Default)]
pub(crate) struct ActiveCapabilityTargets {
    query: BTreeMap<AiToolId, GraphqlExecutionTargetId>,
    mutation: BTreeMap<AiToolId, GraphqlExecutionTargetId>,
    subscription: BTreeMap<AiToolId, GraphqlExecutionTargetId>,
    static_graphql: BTreeMap<AiToolId, GraphqlExecutionTargetId>,
}

impl ActiveCapabilityTargets {
    pub(crate) fn from_catalog(catalog: &AiToolCatalog) -> Self {
        let mut query = BTreeMap::new();
        for capability in catalog.query_capabilities() {
            query.insert(capability.id().clone(), capability.target_id().clone());
        }
        let mut mutation = BTreeMap::new();
        for capability in catalog.mutation_capabilities() {
            mutation.insert(capability.id().clone(), capability.target_id().clone());
        }
        let mut subscription = BTreeMap::new();
        for capability in catalog.subscription_capabilities() {
            subscription.insert(capability.id().clone(), capability.target_id().clone());
        }
        let mut static_graphql = BTreeMap::new();
        for descriptor in catalog.descriptors() {
            if let Some(contract) = &descriptor.graphql_contract {
                static_graphql.insert(descriptor.id.clone(), contract.target_id.clone());
            }
        }
        Self {
            query,
            mutation,
            subscription,
            static_graphql,
        }
    }

    fn matches_capability(
        &self,
        id: &AiToolId,
        expected_target: &GraphqlExecutionTargetId,
    ) -> bool {
        [
            &self.query,
            &self.mutation,
            &self.subscription,
            &self.static_graphql,
        ]
        .into_iter()
        .all(|map| map.get(id).is_none_or(|target| target == expected_target))
    }

    pub(crate) fn matches_index(&self, index: &AiCapabilityIndex) -> bool {
        let expected_target = index.target_id();
        index.entries().all(|entry| {
            self.matches_capability(&entry.id, expected_target)
                && entry
                    .operations
                    .iter()
                    .all(|member| self.matches_capability(&member.capability_id, expected_target))
        })
    }
}
