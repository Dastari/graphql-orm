//! Execute dispatch for first pages.

use std::collections::BTreeSet;

use agql_auth::PrincipalReference;
use graphql_orm_ai_tool_profiles::AI_FIXED_BROKER_MAXIMUM_ARGUMENT_LEAVES;
use serde_json::json;

use super::arguments::{
    BrokerExecuteArguments, insert_broker_argument, valid_broker_selection_path, valid_graphql_name,
};
use super::broker::AiCapabilityDiscoveryBroker;
use super::continuation::ContinuationChain;
use super::execution::AiCapabilityExecution;
use super::refusals::malformed_broker_arguments;
use super::session::AiCapabilityBrokerSession;
use super::session_binding::AiCapabilityRunBinding;
use crate::{AiCapabilityKind, AiError};

impl AiCapabilityDiscoveryBroker {
    /// Dispatches one frozen `graphql.capabilities.execute` call up to, but
    /// not including, the resolver.
    ///
    /// A generated read, a brokered reviewed static tool and, for a session
    /// [`AiCapabilityBrokerSession::with_brokered_mutations`] whose bound
    /// rules admit it, a generated mutation resolve here. A mutation is only
    /// resolved ([`AiCapabilityExecution::is_consequential`]): the classified
    /// coordinator classifies, approves and runs it. For a session
    /// [`AiCapabilityBrokerSession::with_brokered_subscriptions`], a generated
    /// subscription of an index compiled in process from a typed catalogue
    /// resolves here too, with its observation, and only resolves
    /// ([`AiCapabilityExecution::is_subscription_wait`]): the wait service
    /// registers it.
    /// The returned closed plan contains public names and finite typed values
    /// only and is compiled by the authoritative schema-derived compiler.
    ///
    /// With `continuation`, the call names a handle
    /// [`Self::record_continuation`] returned for this loaded reference and
    /// must carry no other plan field. The retained plan of the first page is
    /// returned with the server-held cursor
    /// ([`AiCapabilityExecution::continuation_cursor`]), after the same
    /// loaded-binding, index and host-policy checks as a first page. An
    /// unknown, expired or foreign handle is a stale selection.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for malformed arguments, for an
    /// unknown loaded reference or an expired binding
    /// ([`AI_CAPABILITY_SELECTION_STALE`](super::AI_CAPABILITY_SELECTION_STALE)), and for a loaded capability of
    /// which something this principal is shown has changed
    /// ([`AI_CAPABILITY_STALE`](super::AI_CAPABILITY_STALE)). Drift only in state the principal cannot see
    /// refreshes the binding under the same reference instead. Returns [`AiError::Forbidden`] for a non-read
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
        if !crate::valid_sha256(&parsed.loaded_reference)
            || parsed
                .continuation
                .as_ref()
                .is_some_and(|handle| !crate::valid_sha256(handle))
        {
            return Err(malformed_broker_arguments());
        }
        let snapshot = self.loaded_operation_snapshot(run, session, &parsed.loaded_reference)?;
        let loaded = &snapshot.loaded;
        if let Some(handle) = parsed.continuation.clone() {
            return Box::pin(self.authorize_continuation(
                principal_reference,
                run,
                session,
                &snapshot,
                parsed,
                &handle,
            ))
            .await;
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
            AiCapabilityKind::GeneratedMutation if session.brokers_mutations() => false,
            AiCapabilityKind::GeneratedSubscription if session.brokers_subscriptions() => false,
            _ => return Err(AiError::Forbidden),
        };
        let target = self
            .authorize_loaded_operation(
                principal_reference,
                run,
                session,
                &snapshot,
                parsed.operation.as_deref(),
            )
            .await?;
        // Call shape is validated only once the session is proven to still
        // reach the capability, so a held reference it no longer reaches
        // answers as an unknown one whatever the call carries.
        // Only a subscription takes an observation, and it always does.
        let subscription = loaded.capability_kind == AiCapabilityKind::GeneratedSubscription;
        if subscription != parsed.observation.is_some()
            || (subscription && parsed.maximum_items.is_some())
            || parsed
                .operation
                .as_ref()
                .is_some_and(|operation| !valid_graphql_name(operation))
        {
            return Err(malformed_broker_arguments());
        }
        if parsed.arguments.len() > AI_FIXED_BROKER_MAXIMUM_ARGUMENT_LEAVES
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
                || relationship.arguments.len() > AI_FIXED_BROKER_MAXIMUM_ARGUMENT_LEAVES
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
                contract_fingerprint: target.contract_fingerprint,
                audit_reference: loaded.audit_reference(),
                plan: plan_arguments,
                operation_name: target.operation_name,
                loaded_expires_at: loaded.expires_at,
                chain: None,
                continued: None,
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
        if let Some(observation) = parsed.observation {
            if observation.timeout_seconds == 0 || observation.maximum_events == 0 {
                return Err(malformed_broker_arguments());
            }
            plan.insert(
                "timeoutSeconds".to_owned(),
                json!(observation.timeout_seconds),
            );
            plan.insert(
                "maximumEvents".to_owned(),
                json!(observation.maximum_events),
            );
            if let Some(condition) = observation.condition {
                plan.insert(
                    "condition".to_owned(),
                    json!({
                        "field": condition.field,
                        "operator": condition.operator,
                        "value": condition.value,
                    }),
                );
            }
        }
        // A subscription resolves to one wait and is never continued.
        let chain = (!subscription).then(ContinuationChain::first_page);
        session.record_execute();
        Ok(AiCapabilityExecution {
            capability_id: target.capability_id,
            capability_kind: target.capability_kind,
            capability_fingerprint: target.capability_fingerprint,
            contract_fingerprint: target.contract_fingerprint,
            audit_reference: loaded.audit_reference(),
            plan: serde_json::Value::Object(plan),
            operation_name: target.operation_name,
            loaded_expires_at: loaded.expires_at,
            chain,
            continued: None,
        })
    }
}
