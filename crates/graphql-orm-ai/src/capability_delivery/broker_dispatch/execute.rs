//! Frozen broker capability execution authorization and plan assembly (`graphql.capabilities.execute`).

use std::collections::BTreeSet;

use agql_auth::PrincipalReference;
use serde_json::json;

use crate::{AiCapabilityKind, AiError};

use super::super::arguments::{
    BrokerExecuteArguments, insert_broker_argument, malformed_broker_arguments, stale_selection,
    valid_broker_selection_path, valid_graphql_name,
};
use super::super::binding::AiCapabilityRunBinding;
use super::super::broker::AiCapabilityDiscoveryBroker;
use super::super::contracts::AiCapabilityExecution;
use super::super::session::AiCapabilityBrokerSession;
#[cfg(doc)]
use super::super::{AI_CAPABILITY_SELECTION_STALE, AI_CAPABILITY_STALE};

impl AiCapabilityDiscoveryBroker {
    /// Dispatches one frozen `graphql.capabilities.execute` call up to, but
    /// not including, the resolver.
    ///
    /// Only a generated read capability is executable through the frozen
    /// broker; reviewed static tools, mutations, and subscriptions retain
    /// their own exact delivery and approval contracts and fail closed here.
    /// The returned closed plan contains public names and finite typed values
    /// only and is compiled by the authoritative schema-derived compiler.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for malformed arguments, for an
    /// unknown loaded reference or an expired binding
    /// ([`AI_CAPABILITY_SELECTION_STALE`]), and for a loaded capability whose
    /// index, schema, catalogue, entry or policy fingerprint has drifted
    /// ([`AI_CAPABILITY_STALE`]). Returns [`AiError::Forbidden`] for a non-read
    /// capability or any revocation or substitution.
    pub async fn authorize_broker_execution(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
    ) -> Result<AiCapabilityExecution, AiError> {
        let parsed: BrokerExecuteArguments =
            serde_json::from_value(arguments.clone()).map_err(|_| malformed_broker_arguments())?;
        if !crate::valid_sha256(&parsed.loaded_reference) {
            return Err(malformed_broker_arguments());
        }
        let loaded = session
            .loaded(&parsed.loaded_reference)
            .ok_or_else(stale_selection)?;
        if self.clock.now() > loaded.expires_at {
            return Err(stale_selection());
        }
        let static_tool = match loaded.capability_kind {
            AiCapabilityKind::GeneratedQuery | AiCapabilityKind::GeneratedEntity => false,
            AiCapabilityKind::ReviewedStatic
                if session
                    .brokered_static_tools
                    .contains(&loaded.capability_fingerprint) =>
            {
                true
            }
            _ => return Err(AiError::Forbidden),
        };
        if parsed
            .operation
            .as_ref()
            .is_some_and(|operation| !valid_graphql_name(operation))
        {
            return Err(malformed_broker_arguments());
        }
        let target = self
            .authorize_loaded_operation(
                principal_reference,
                run,
                &loaded,
                parsed.operation.as_deref(),
            )
            .await?;
        if static_tool {
            let indexes = self.current_indexes.current_index_set(run)?;
            if !indexes
                .entry(&loaded.capability_id)
                .is_some_and(|(_, entry)| session.brokers_static_entry(entry))
            {
                return Err(AiError::Forbidden);
            }
        }
        if parsed.arguments.len() > 64
            || parsed.selections.len() > 256
            || parsed
                .selections
                .iter()
                .any(|selection| !valid_broker_selection_path(selection))
            || parsed.relationship_arguments.len() > 64
            || parsed.relationship_maximum_items.len() > 64
            || parsed
                .maximum_items
                .is_some_and(|maximum| !(1..=10_000).contains(&maximum))
        {
            return Err(malformed_broker_arguments());
        }
        let mut plan_arguments = serde_json::Value::Object(serde_json::Map::new());
        let mut seen_arguments = BTreeSet::new();
        for argument in parsed.arguments {
            insert_broker_argument(
                &mut plan_arguments,
                &argument.name,
                argument.value,
                &mut seen_arguments,
            )?;
        }
        let mut selections = parsed.selections;
        selections.sort_unstable();
        if selections.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(malformed_broker_arguments());
        }
        let mut relationship_arguments = serde_json::Map::new();
        for relationship in parsed.relationship_arguments {
            if !valid_broker_selection_path(&relationship.path)
                || relationship.arguments.len() > 64
                || relationship_arguments.contains_key(&relationship.path)
            {
                return Err(malformed_broker_arguments());
            }
            let mut arguments = serde_json::Value::Object(serde_json::Map::new());
            let mut seen = BTreeSet::new();
            for argument in relationship.arguments {
                insert_broker_argument(&mut arguments, &argument.name, argument.value, &mut seen)?;
            }
            relationship_arguments.insert(relationship.path, arguments);
        }
        let mut relationship_maximum_items = serde_json::Map::new();
        for relationship in parsed.relationship_maximum_items {
            if !valid_broker_selection_path(&relationship.path)
                || !(1..=10_000).contains(&relationship.maximum_items)
                || relationship_maximum_items
                    .insert(relationship.path, json!(relationship.maximum_items))
                    .is_some()
            {
                return Err(malformed_broker_arguments());
            }
        }
        if static_tool {
            // A static tool has a fixed server-authored document: it takes
            // arguments only.
            if !selections.is_empty()
                || !relationship_arguments.is_empty()
                || !relationship_maximum_items.is_empty()
                || parsed.maximum_items.is_some()
            {
                return Err(malformed_broker_arguments());
            }
            session.record_execute();
            return Ok(AiCapabilityExecution {
                capability_id: target.capability_id,
                capability_kind: target.capability_kind,
                capability_fingerprint: target.capability_fingerprint,
                audit_reference: loaded.audit_reference(),
                plan: plan_arguments,
            });
        }
        let mut plan = serde_json::Map::from_iter([
            ("arguments".to_owned(), plan_arguments),
            ("selections".to_owned(), json!(selections)),
            (
                "relationshipArguments".to_owned(),
                serde_json::Value::Object(relationship_arguments),
            ),
            (
                "relationshipMaximumItems".to_owned(),
                serde_json::Value::Object(relationship_maximum_items),
            ),
        ]);
        if let Some(maximum_items) = parsed.maximum_items {
            plan.insert("maximumItems".to_owned(), json!(maximum_items));
        }
        session.record_execute();
        Ok(AiCapabilityExecution {
            capability_id: target.capability_id,
            capability_kind: target.capability_kind,
            capability_fingerprint: target.capability_fingerprint,
            audit_reference: loaded.audit_reference(),
            plan: serde_json::Value::Object(plan),
        })
    }
}
