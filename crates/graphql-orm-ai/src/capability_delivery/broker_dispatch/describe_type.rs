//! Frozen broker type-page description dispatch (`graphql.capabilities.describe_type`).

use agql_auth::PrincipalReference;

use crate::{AiCapabilityKind, AiError};

use super::super::arguments::{
    BrokerDescribeTypeArguments, malformed_broker_arguments, stale_selection, valid_graphql_name,
};
use super::super::binding::AiCapabilityRunBinding;
use super::super::broker::AiCapabilityDiscoveryBroker;
use super::super::contracts::{AiCapabilityDescribedOperation, AiCapabilityTypeRequest};
use super::super::session::AiCapabilityBrokerSession;
#[cfg(doc)]
use super::super::{
    AI_CAPABILITY_OPERATION_INVALID, AI_CAPABILITY_SELECTION_STALE, AI_CAPABILITY_STALE,
};

impl AiCapabilityDiscoveryBroker {
    /// Dispatches one frozen `graphql.capabilities.describe_type` call up to
    /// the rendering of the page.
    ///
    /// The loaded reference must be one this run holds and has not expired;
    /// the capability and the chosen operation are then checked against the
    /// current index and host policy exactly as at execute. The returned
    /// request names the exact root whose signature the host renders.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for malformed arguments, an unheld
    /// or expired reference ([`AI_CAPABILITY_SELECTION_STALE`]), drift
    /// ([`AI_CAPABILITY_STALE`]) or an operation the description did not
    /// return ([`AI_CAPABILITY_OPERATION_INVALID`]), and
    /// [`AiError::Forbidden`] for revocation or substitution.
    pub async fn dispatch_describe_type(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
    ) -> Result<AiCapabilityTypeRequest, AiError> {
        let parsed: BrokerDescribeTypeArguments =
            serde_json::from_value(arguments.clone()).map_err(|_| malformed_broker_arguments())?;
        if !crate::valid_sha256(&parsed.loaded_reference)
            || parsed.type_name.is_empty()
            || parsed.type_name.len() > 512
            || parsed.type_name.chars().any(char::is_control)
            || parsed
                .operation
                .as_ref()
                .is_some_and(|operation| !valid_graphql_name(operation))
            || parsed.offset.is_some_and(|offset| offset > 1_000_000)
            || parsed
                .limit
                .is_some_and(|limit| !(1..=crate::AI_CAPABILITY_TYPE_PAGE_MAXIMUM).contains(&limit))
        {
            return Err(malformed_broker_arguments());
        }
        let loaded = session
            .loaded(&parsed.loaded_reference)
            .ok_or_else(stale_selection)?;
        if self.clock.now() > loaded.expires_at {
            return Err(stale_selection());
        }
        if loaded.capability_kind == AiCapabilityKind::ReviewedStatic
            && !session
                .brokered_static_tools
                .contains(&loaded.capability_fingerprint)
        {
            return Err(AiError::Forbidden);
        }
        let target = self
            .authorize_loaded_operation(
                principal_reference,
                run,
                &loaded,
                parsed.operation.as_deref(),
            )
            .await?;
        let field_descriptions = self
            .current_indexes
            .current_index_set(run)?
            .entry(&loaded.capability_id)
            .map(|(_, entry)| {
                entry
                    .scalar_fields
                    .iter()
                    .map(|field| (field.name.clone(), field.description.clone()))
                    .chain(entry.relationships.iter().map(|relationship| {
                        (relationship.name.clone(), relationship.description.clone())
                    }))
                    .collect()
            })
            .unwrap_or_default();
        session.record_describe_type();
        Ok(AiCapabilityTypeRequest {
            field_descriptions,
            operation: AiCapabilityDescribedOperation {
                operation_name: target.operation_name,
                capability_id: target.capability_id,
                capability_kind: target.capability_kind,
                capability_fingerprint: target.capability_fingerprint,
            },
            type_name: parsed.type_name,
            offset: parsed.offset.unwrap_or(0),
            limit: parsed
                .limit
                .unwrap_or(crate::AI_CAPABILITY_TYPE_PAGE_DEFAULT),
        })
    }
}
