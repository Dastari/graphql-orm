//! Subscription capabilities: projection options, broker resolution and re-admission.

use agql_auth::PrincipalReference;
use graphql_orm::db::Database;
use serde_json::Value;

use crate::orm_tools::{ResolvedApplicationCall, canonical_json_hash, offered_broker_operation};
use crate::persistence::AiSubscriptionWaiterRecord;
use crate::{AiError, AiProviderCallResult, AiRunLease, AiToolId};

use super::protected::{ProtectedProviderToolCall, ProtectedResolvedCall, ProtectedWaitRequest};
use super::service::OrmAiSubscriptionWaitService;
use super::types::AiSubscriptionWaitRegistrationContext;

/// Derives Changed predicate projection options from the ORM database and
/// generated entity metadata of the exact GraphQL target.
///
/// Call this with the database used to build the target schema, and rebuild
/// the catalogue after any change to its authorization configuration.
/// Registered entity, row and field callbacks may need a resolver context
/// or a row, so their presence closes predicate projection for this target.
/// Entity metadata omitted by the host also leaves its predicates closed.
pub fn orm_subscription_capability_options<B: graphql_orm::graphql::orm::OrmBackend>(
    database: &Database<B>,
    entities: &[&graphql_orm::graphql::orm::EntityMetadata],
    options: crate::AiGraphqlQueryCapabilityOptions,
) -> crate::AiGraphqlQueryCapabilityOptions {
    use graphql_orm::graphql::auth::AuthorizationMode;

    let guarded = database.entity_policy().is_some()
        || database.row_policy().is_some()
        || database.field_policy().is_some()
        || database.authorization_mode()
            == AuthorizationMode::ExplicitPolicyForAllExposedOperations;
    options.with_unguarded_changed_entities(
        entities
            .iter()
            .filter(|entity| !guarded && entity.read_policy.is_none())
            .map(|entity| entity.entity_name.to_owned()),
    )
}

/// Whether `error` reports a removed or replaced subscription capability.
pub(super) fn capability_is_stale(error: &AiError) -> bool {
    matches!(error, AiError::InvalidInput(message) if message == crate::AI_CAPABILITY_STALE)
}

impl OrmAiSubscriptionWaitService {
    /// Resolves the one provider call of a registration to the subscription
    /// it registers.
    ///
    /// A direct call is its own subscription. A broker call must be the
    /// exact offered `graphql.capabilities.execute` definition of the
    /// attached delivery, on a session that brokers subscriptions, and must
    /// resolve (loaded binding, current index, host capability policy) to a
    /// generated subscription that is still the registered one. A broker
    /// call of any other kind, or without the delivery or the opt-in, is
    /// refused. Resolution is not authorization: the caller classifies and
    /// authorizes the resolved subscription.
    pub(super) async fn resolve_registration_call(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: &AiSubscriptionWaitRegistrationContext,
    ) -> Result<
        (
            ResolvedApplicationCall,
            Option<crate::AiCapabilityRunBinding>,
        ),
        AiError,
    > {
        let call = provider_result
            .tool_calls()
            .first()
            .ok_or(AiError::Conflict)?;
        let Some(operation) = crate::AiCapabilityBrokerOperation::from_tool_id(call.tool_id())
        else {
            return Ok((ResolvedApplicationCall::direct(call), None));
        };
        let delivery = context.delivery.as_ref().ok_or(AiError::Forbidden)?;
        let broker = self.capability_broker.as_ref().ok_or(AiError::Forbidden)?;
        // Final admission compares the broker's revocation version; a broker
        // without one could never prove a delivery current.
        if !broker.has_revocation_version() {
            return Err(AiError::Forbidden);
        }
        let session = delivery.session();
        if operation != crate::AiCapabilityBrokerOperation::Execute
            || !session.brokers_subscriptions()
        {
            return Err(AiError::Forbidden);
        }
        offered_broker_operation(provider_result, call, delivery)?;
        let run = crate::AiCapabilityRunBinding::from_lease(
            lease,
            provider_result.provider_kind().clone(),
            delivery.session_binding(),
        );
        let delivery_broker = self.runtime.bind_capability_broker(delivery.broker());
        let execution = Box::pin(delivery_broker.authorize_broker_execution(
            lease.principal_reference(),
            &run,
            session,
            call.arguments(),
        ))
        .await?;
        if !execution.is_subscription_wait() {
            return Err(AiError::Forbidden);
        }
        self.current_subscription_capability(
            execution.capability_id(),
            execution.capability_fingerprint(),
        )?;
        // The service's own broker, which later claims re-admit through,
        // must admit the resolution now.
        Box::pin(broker.readmit_brokered_subscription(
            lease.principal_reference(),
            &run,
            execution.capability_id(),
            execution.capability_fingerprint(),
        ))
        .await?;
        let resolved = ResolvedApplicationCall {
            provider_call_id: call.call_id().to_owned(),
            provider_tool_id: call.tool_id().clone(),
            provider_tool_fingerprint: call.tool_fingerprint().to_owned(),
            provider_argument_hash: canonical_json_hash(call.arguments())?,
            tool_id: execution.capability_id().clone(),
            tool_fingerprint: execution.capability_fingerprint().to_owned(),
            arguments: execution.into_plan(),
            rule_fingerprint: Some(context.rules.rules().fingerprint().to_owned()),
        }
        .bind_provider_call(call)?;
        Ok((resolved, Some(run)))
    }

    /// Re-runs broker admission for one broker-routed wait: the service's
    /// broker must still hold and admit the exact resolved subscription for
    /// the registering run. A direct wait has nothing to re-admit.
    pub(super) async fn readmit_stored_broker_call(
        &self,
        resolved: Option<&ProtectedResolvedCall>,
        principal_reference: &PrincipalReference,
        waiter: &AiSubscriptionWaiterRecord,
    ) -> Result<Option<(crate::AiCapabilityRunBinding, String)>, AiError> {
        let Some(resolved) = resolved else {
            return Ok(None);
        };
        let broker = self.capability_broker.as_ref().ok_or(AiError::Forbidden)?;
        let run = resolved.broker_run.binding(waiter)?;
        let index_fingerprint = Box::pin(broker.readmit_brokered_subscription(
            principal_reference,
            &run,
            &AiToolId::parse(resolved.tool_id.clone())?,
            &resolved.tool_fingerprint,
        ))
        .await?;
        Ok(Some((run, index_fingerprint)))
    }

    /// Proves the registered subscription capability `id` still carries the
    /// exact fingerprint a wait was registered against.
    ///
    /// A capability that was removed or replaced is
    /// [`crate::AI_CAPABILITY_STALE`]: the wait closes as `capability_stale`
    /// rather than observing or delivering under a different contract.
    pub(super) fn current_subscription_capability(
        &self,
        id: &AiToolId,
        expected_fingerprint: &str,
    ) -> Result<(), AiError> {
        match self.runtime.tool_catalog().subscription_capability(id) {
            Some(capability) if capability.fingerprint() == expected_fingerprint => Ok(()),
            _ => Err(AiError::InvalidInput(crate::AI_CAPABILITY_STALE.to_owned())),
        }
    }

    /// The subscription one stored wait observes: its resolved identity and
    /// closed plan.
    ///
    /// A direct wait (`formatVersion` 1) observes its provider call. A
    /// broker-routed wait (`formatVersion` 2) observes the resolved call it
    /// stored, and its provider call must be the exact fixed-broker execute
    /// definition with the arguments the resolution recorded. Anything else
    /// is a conflict.
    pub(super) fn stored_subscription_call(
        payload: &ProtectedWaitRequest,
        provider_tool: &ProtectedProviderToolCall,
    ) -> Result<(AiToolId, Value), AiError> {
        match (payload.format_version, payload.resolved_call.as_ref()) {
            (1, None) => {
                if crate::AiCapabilityBrokerOperation::from_tool_id(&AiToolId::parse(
                    provider_tool.tool_id.clone(),
                )?)
                .is_some()
                {
                    return Err(AiError::Conflict);
                }
                Ok((
                    AiToolId::parse(provider_tool.tool_id.clone())?,
                    provider_tool.arguments.clone(),
                ))
            }
            (2, Some(resolved)) => {
                if provider_tool.tool_id != crate::AI_CAPABILITY_EXECUTE_TOOL_ID
                    || provider_tool.tool_fingerprint
                        != crate::capability_delivery::fixed_broker_execute_fingerprint()
                    || resolved.tool_id == provider_tool.tool_id
                    || resolved.tool_fingerprint != payload.capability_fingerprint
                    || resolved.rule_fingerprint != payload.rule_fingerprint
                    || resolved.provider_argument_hash
                        != canonical_json_hash(&provider_tool.arguments)?
                {
                    return Err(AiError::Conflict);
                }
                Ok((
                    AiToolId::parse(resolved.tool_id.clone())?,
                    resolved.plan.clone(),
                ))
            }
            _ => Err(AiError::Conflict),
        }
    }
}
