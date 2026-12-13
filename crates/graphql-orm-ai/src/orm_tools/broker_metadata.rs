//! Capability-broker call output and metadata request dispatch.
use super::*;

#[derive(Debug)]
pub(crate) struct BrokerCallOutput {
    pub(crate) output: serde_json::Value,
    pub(super) classification: DataClassification,
    pub(super) source_trust: AiSourceTrust,
    pub(super) disclosure_fingerprint: String,
    pub(super) policy_version: Option<String>,
    pub(super) authorization_state_digest: Option<String>,
    pub(super) application_audit_ref: Option<String>,
}

impl BrokerCallOutput {
    fn metadata(
        output: serde_json::Value,
        disclosure_fingerprint: String,
    ) -> Result<Self, AiError> {
        let authorization_state_digest = canonical_json_hash(&json!({
            "contract": "graphql-orm-ai/capability-broker-metadata-authorization/v1",
            "disclosureFingerprint": &disclosure_fingerprint,
            "output": &output,
        }))?;
        Ok(Self {
            output,
            classification: DataClassification::Public,
            source_trust: AiSourceTrust::TrustedRuntime,
            disclosure_fingerprint,
            policy_version: Some("capability-broker-metadata-v1".to_owned()),
            authorization_state_digest: Some(authorization_state_digest),
            application_audit_ref: None,
        })
    }
}

pub(super) fn broker_metadata_maximum_bytes(
    session: &crate::AiCapabilityBrokerSession,
    maximum_output_bytes: usize,
) -> u32 {
    maximum_output_bytes.min(session.limits().maximum_describe_bytes as usize) as u32
}

pub(crate) struct BrokerMetadataRequest<'a> {
    pub(crate) broker: &'a crate::AiCapabilityDiscoveryBroker,
    pub(crate) principal: &'a agql_auth::PrincipalReference,
    pub(crate) run: &'a crate::AiCapabilityRunBinding,
    pub(crate) session: &'a crate::AiCapabilityBrokerSession,
    pub(crate) catalog: &'a crate::AiToolCatalog,
    pub(crate) deployment_egress_ceiling: DataClassification,
    pub(crate) maximum_output_bytes: usize,
}

impl BrokerMetadataRequest<'_> {
    pub(crate) async fn dispatch(
        &self,
        operation: crate::AiCapabilityBrokerOperation,
        mode: crate::AiCapabilityDeliveryMode,
        arguments: &serde_json::Value,
    ) -> Result<BrokerCallOutput, BrokerCallFailure> {
        use crate::AiCapabilityBrokerOperation::*;
        use crate::capability_delivery::{
            DESCRIBE_BYTES_EXCEEDED, DESCRIPTION_SIGNATURES_BYTES_EXCEEDED,
            DISCOVERY_BYTES_EXCEEDED, bound_metadata,
        };

        let maximum_bytes = broker_metadata_maximum_bytes(self.session, self.maximum_output_bytes);
        let limit = maximum_bytes as usize;
        let bound_broker;
        let broker =
            if self.broker.has_active_targets() && !self.broker.has_active_capability_targets() {
                bound_broker = self.broker.clone().with_active_tool_catalog(self.catalog);
                &bound_broker
            } else {
                self.broker
            };
        match operation {
            Discover => {
                let deferred = mode == crate::AiCapabilityDeliveryMode::ClientDeferred;
                let output = if deferred {
                    broker
                        .dispatch_client_deferred_discover(
                            self.principal, self.run, self.session, arguments, limit,
                        )
                        .await
                        .map_err(|error| {
                            if matches!(&error, AiError::InvalidInput(message) if message == DISCOVERY_BYTES_EXCEEDED) {
                                BrokerCallFailure {
                                    error,
                                    correction: Some(DEFERRED_DISCOVERY_BYTES_CORRECTION),
                                }
                            } else {
                                error.into()
                            }
                        })?
                } else {
                    Box::pin(broker.dispatch_discover_with_catalog(
                        self.principal,
                        self.run,
                        self.session,
                        arguments,
                        self.catalog,
                        limit,
                    ))
                    .await?
                };
                let fingerprint = if deferred {
                    client_deferred_discovery_disclosure_fingerprint()
                } else if output["candidates"][0]["inlineDescription"].is_object() {
                    hex::encode(Sha256::digest(
                        b"graphql-orm-ai/capability-broker-discover-inline/v1",
                    ))
                } else {
                    broker_disclosure_fingerprint(operation)
                };
                Ok(BrokerCallOutput::metadata(output, fingerprint)?)
            }
            Browse => {
                let output = Box::pin(broker.dispatch_bounded_browse(
                    self.principal,
                    self.run,
                    self.session,
                    arguments,
                    limit,
                ))
                .await?;
                Ok(BrokerCallOutput::metadata(
                    output,
                    broker_disclosure_fingerprint(operation),
                )?)
            }
            Describe => {
                let changed_where_ceiling = self
                    .session
                    .changed_where_ceiling()
                    .min(self.deployment_egress_ceiling)
                    .min(DataClassification::Restricted);
                Ok(broker
                    .dispatch_rendered_describe(
                        self.principal,
                        self.run,
                        self.session,
                        arguments,
                        |description| {
                            bound_metadata(description.contract(), limit, DESCRIBE_BYTES_EXCEEDED)?;
                            let mut summaries = Vec::with_capacity(description.operations().len());
                            for operation in description.operations() {
                                let (signature, inline_schema) = operation_signature(
                                    self.catalog,
                                    operation,
                                    self.session.uses_inline_describe_schema(),
                                    changed_where_ceiling,
                                )?;
                                let mut summary = signature.summary();
                                if let Some(object) = summary.as_object_mut() {
                                    if let Some(schema) = inline_schema {
                                        object.insert("planSchema".to_owned(), schema);
                                    }
                                    if operation.capability_kind()
                                        == crate::AiCapabilityKind::GeneratedSubscription
                                        && let Some(capability) = self
                                            .catalog
                                            .subscription_capability(operation.capability_id())
                                    {
                                        object.insert(
                                            "observation".to_owned(),
                                            capability.observation_summary(),
                                        );
                                    }
                                    if operation.capability_kind()
                                        == crate::AiCapabilityKind::GeneratedQuery
                                        && self.catalog.query_capability_supports_continuation(
                                            operation.capability_id(),
                                        )
                                    {
                                        object.insert("continuation".to_owned(), json!(true));
                                    }
                                }
                                summaries.push(summary);
                            }
                            let mut description = description
                                .with_operation_signatures(summaries, maximum_bytes)
                                .map_err(|error| match &error {
                                    AiError::InvalidConfiguration(message)
                                        if message == DESCRIPTION_SIGNATURES_BYTES_EXCEEDED =>
                                    {
                                        AiError::InvalidInput(DESCRIBE_BYTES_EXCEEDED.to_owned())
                                    }
                                    _ => error,
                                })?;
                            // An unsigned entity reply cannot guide operation
                            // selection. Offer the exact-root retry before the
                            // broker retains the entity's loaded reference.
                            if description.capability_kind()
                                == crate::AiCapabilityKind::GeneratedEntity
                                && description.contract()["signaturesAvailable"] == false
                            {
                                return Err(AiError::InvalidInput(
                                    DESCRIBE_BYTES_EXCEEDED.to_owned(),
                                ));
                            }
                            let fingerprint = if description.add_ungrouped_count_example(
                                self.catalog,
                                maximum_bytes,
                                limit,
                            ) {
                                hex::encode(Sha256::digest(
                                    b"graphql-orm-ai/capability-broker-describe-count/v1",
                                ))
                            } else {
                                broker_disclosure_fingerprint(operation)
                            };
                            let value = description.into_model_result();
                            bound_metadata(&value, limit, DESCRIBE_BYTES_EXCEEDED)?;
                            BrokerCallOutput::metadata(value, fingerprint)
                        },
                    )
                    .await?)
            }
            DescribeType => {
                let changed_where_ceiling = self
                    .session
                    .changed_where_ceiling()
                    .min(self.deployment_egress_ceiling)
                    .min(DataClassification::Restricted);
                Ok(broker
                    .dispatch_rendered_describe_type(
                        self.principal,
                        self.run,
                        self.session,
                        arguments,
                        maximum_bytes,
                        |request| {
                            let (signature, _) = operation_signature(
                                self.catalog,
                                request.operation(),
                                false,
                                changed_where_ceiling,
                            )?;
                            let page = request.render(&signature)?;
                            BrokerCallOutput::metadata(
                                page,
                                broker_disclosure_fingerprint(operation),
                            )
                        },
                    )
                    .await?)
            }
            Execute => Err(AiError::Forbidden.into()),
        }
    }
}

/// Compact signature of one described operation, from its exact
/// registered capability, and its inline plan schema when requested.
///
/// The registered capability must still carry the fingerprint the broker
/// loaded; anything else fails closed.
fn operation_signature(
    catalog: &crate::AiToolCatalog,
    operation: &crate::AiCapabilityDescribedOperation,
    inline_schema: bool,
    changed_where_ceiling: DataClassification,
) -> Result<(crate::AiCapabilitySignature, Option<serde_json::Value>), AiError> {
    if operation.capability_kind() == crate::AiCapabilityKind::ReviewedStatic {
        let descriptor = brokered_static_descriptor(
            catalog,
            operation.capability_id(),
            operation.capability_fingerprint(),
        )?;
        let schema = brokered_static_plan_schema(descriptor);
        let signature = crate::AiCapabilitySignature::compile(
            operation.operation_name(),
            crate::AiSharedTypePlanSchema::compile_named(
                &schema,
                &std::collections::BTreeMap::new(),
            )?,
        )?;
        return Ok((signature, inline_schema.then_some(schema)));
    }
    if operation.capability_kind() == crate::AiCapabilityKind::GeneratedSubscription {
        let capability = catalog
            .subscription_capability(operation.capability_id())
            .ok_or(AiError::Forbidden)?;
        if capability.fingerprint() != operation.capability_fingerprint() {
            return Err(AiError::Forbidden);
        }
        let (signature, schema) = capability.broker_projection(changed_where_ceiling)?;
        return Ok((signature, inline_schema.then_some(schema)));
    }
    let mutation = operation.capability_kind() == crate::AiCapabilityKind::GeneratedMutation;
    let definition = if mutation {
        catalog.mutation_capability_model_definition(
            operation.capability_id(),
            crate::capability_provider_alias(operation.capability_id()),
        )?
    } else {
        catalog.query_capability_model_definition(
            operation.capability_id(),
            crate::capability_provider_alias(operation.capability_id()),
        )?
    };
    if definition.fingerprint != operation.capability_fingerprint() {
        return Err(AiError::Forbidden);
    }
    let signature = if mutation {
        catalog.mutation_capability_signature(operation.capability_id())?
    } else {
        catalog.query_capability_signature(operation.capability_id())?
    };
    Ok((signature, inline_schema.then_some(definition.parameters)))
}
