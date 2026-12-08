//! Frozen capability-broker tool dispatch, metadata projection, and brokered static tool execution.

use graphql_orm::graphql::errors::OrmPublicError;
use serde_json::json;
use uuid::Uuid;

use crate::orm_runs::{PreparedToolCallFinish, PreparedToolCallStart, PreparedToolLifecycleEvent};
use crate::orm_support::map_orm;
use crate::persistence::AiSessionRecord;
use crate::{
    AiApprovalRule, AiDataSourceRef, AiEgressCapability, AiEgressManifest, AiError,
    AiProviderCallResult, AiRunLease, AiSourceTrust, AiToolCallId, AiToolId, AiToolOperationDomain,
    AiToolOperationKind, AiToolRisk, DataClassification, GraphqlInvocationContext, ModelInputBlock,
    ToolGraphqlRequest, ToolMaturity,
};

use super::application::OrmAiApplicationToolCallService;
use super::broker_support::{
    BrokerCallFailure, BrokerCallOutput, broker_disclosure_fingerprint, brokered_static_plan_schema,
};
use super::support::{
    canonical_json_hash, classification_value, protection_context, provider_call_key,
    safe_failure_disclosure_fingerprint, validate_session_binding,
};
use super::types::{
    AiApplicationToolCallContext, AiApplicationToolCallState, AiPersistedApplicationToolCall,
    AiToolResultEgressRoute, BrokerToolOutcome, ToolExecutionOutcome,
};

impl OrmAiApplicationToolCallService {
    /// Executes one frozen capability-broker call as an ordinary durable
    /// application tool call.
    ///
    /// `graphql.capabilities.discover` and `graphql.capabilities.describe`
    /// return bounded authority-neutral metadata and never reach a resolver;
    /// only `graphql.capabilities.execute` does, through the exact loaded
    /// binding and [`AiRuntime::execute_query_capability`](crate::AiRuntime::execute_query_capability). The call follows
    /// the same order as every other read: validate, rehydrate, current
    /// policy, fenced row, exact capability, resolver authorization,
    /// disclosure/protection, durable outcome, one model result.
    ///
    /// The offered definition must be exactly the crate-minted broker
    /// definition for the current compact index, so a host cannot widen,
    /// rename, or re-fingerprint the broker surface, and a model cannot call a
    /// broker tool that was not offered for the current index.
    ///
    /// # Errors
    ///
    /// Returns an error for a stale result/lease/context binding, a
    /// non-broker or unoffered tool, oversized arguments, unavailable
    /// protection, a stale fence, or persistence failure. The ordinary and
    /// dynamic coordinator loops classify pre-start unknown, stale, expired,
    /// unauthorized, and over-budget selections and persist one bounded safe
    /// failure through their shared failure boundary; this method never starts
    /// a second row for the same call.
    pub async fn execute_capability_broker_call(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
        delivery: &crate::AiCapabilityDeliveryTurn,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        self.dispatch_capability_broker(lease, provider_result, context, route, delivery)
            .await
    }

    /// Projects the exact provider definitions for the capabilities currently
    /// loaded by one client-deferred broker run.
    ///
    /// The definitions are minted from the registered capability catalogue,
    /// never from model output, and are the only definitions the internal
    /// deferred-definition installer accepts.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when a loaded capability is no longer a
    /// registered generated read capability, and a safe error when its
    /// provider projection is invalid.
    pub async fn loaded_capability_definitions(
        &self,
        lease: &AiRunLease,
        provider_kind: &crate::ProviderKind,
        delivery: &crate::AiCapabilityDeliveryTurn,
    ) -> Result<Vec<crate::ModelToolDefinition>, AiError> {
        let run = crate::AiCapabilityRunBinding::from_lease(
            lease,
            provider_kind.clone(),
            delivery.session_binding(),
        );
        let mut definitions = Vec::new();
        for binding in delivery.session().loaded_bindings() {
            delivery
                .broker()
                .authorize_execution(lease.principal_reference(), &run, &binding)
                .await?;
            let definition = self
                .runtime
                .tool_catalog()
                .query_capability_model_definition(
                    binding.capability_id(),
                    crate::capability_provider_alias(binding.capability_id()),
                )?;
            if definition.fingerprint != binding.capability_fingerprint() {
                return Err(AiError::Forbidden);
            }
            definitions.push(definition);
        }
        Ok(definitions)
    }

    async fn dispatch_capability_broker(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
        delivery: &crate::AiCapabilityDeliveryTurn,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        self.validate_outer_binding(lease, provider_result, &context, &route)?;
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or_else(|| AiError::InvalidInput("tool call index is out of bounds".to_owned()))?;
        let operation = crate::AiCapabilityBrokerOperation::from_tool_id(provider_call.tool_id())
            .ok_or(AiError::Forbidden)?;
        let expected = delivery
            .broker_definition(operation)
            .ok_or(AiError::Forbidden)?;
        let offered = provider_result
            .request_snapshot()
            .tools
            .iter()
            .filter(|definition| definition.tool_id == operation.tool_id())
            .collect::<Vec<_>>();
        if offered.len() != 1
            || *offered[0] != expected
            || provider_call.tool_fingerprint() != expected.fingerprint
        {
            return Err(AiError::Forbidden);
        }
        let argument_bytes = serde_json::to_vec(provider_call.arguments())
            .map_err(|_| AiError::InvalidInput("invalid tool arguments".to_owned()))?;
        if argument_bytes.len() > self.limits.maximum_argument_bytes {
            return Err(AiError::InvalidInput(
                "tool arguments exceed deployment limit".to_owned(),
            ));
        }

        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, &context.scope)?;
        let principal = self.current_access(lease, &context.scope).await?;
        let policy = self
            .runtime
            .content_protection_policy_resolver()
            .resolve(principal.principal(), &context.scope)
            .await?;
        if !policy.ready || policy.scope != context.scope {
            return Err(AiError::RuntimeNotReady);
        }

        let id = AiToolCallId::new();
        let provider_call_key = provider_call_key(lease, provider_call.call_id());
        let argument_hash = canonical_json_hash(provider_call.arguments())?;
        let protected_arguments = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_arguments",
                    &context.scope,
                ),
                provider_call.arguments().clone(),
            )
            .await?;
        let started_event_id = Uuid::new_v4();
        let started_inbox_event_id = Uuid::new_v4();
        let started_payload = json!({
            "toolCallId": id.0,
            "runId": lease.run_id().0,
            "toolId": provider_call.tool_id().as_str(),
        });
        let protected_started_event = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_session_events",
                    started_event_id,
                    "protected_payload",
                    &context.scope,
                ),
                started_payload.clone(),
            )
            .await?;
        let protected_started_inbox_event = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_inbox_events",
                    started_inbox_event_id,
                    "protected_payload",
                    &context.scope,
                ),
                started_payload,
            )
            .await?;
        let active_lease = self
            .run_service
            .begin_tool_call(
                lease,
                PreparedToolCallStart {
                    execution_provenance: None,
                    native_preflight_refusal: None,
                    id: id.0,
                    provider_call_key: provider_call_key.clone(),
                    provider_call_id: provider_call.call_id().to_owned(),
                    provider_kind: provider_result.provider_kind().as_str().to_owned(),
                    provider_model: provider_result.provider_model().to_owned(),
                    provider_response_id: provider_result.provider_response_id().map(str::to_owned),
                    budget_reservation_id: provider_result.budget_reservation_id().0,
                    provider_turn_index: i64::from(context.provider_turn_index),
                    tool_call_index: i64::try_from(context.tool_call_index)
                        .map_err(|_| AiError::InvalidInput("invalid tool index".to_owned()))?,
                    tool_id: provider_call.tool_id().as_str().to_owned(),
                    tool_fingerprint: provider_call.tool_fingerprint().to_owned(),
                    protected_arguments,
                    argument_hash,
                    risk: "read_only".to_owned(),
                    idempotency_key: Some(format!("ai-tool:{provider_call_key}")),
                    correlation_id: context.correlation_id.clone(),
                    causation_id: context.causation_id.clone(),
                    delegation_reference: context.delegation_reference.clone(),
                    started_event: Some(PreparedToolLifecycleEvent {
                        event_id: started_event_id,
                        inbox_event_id: started_inbox_event_id,
                        protected_event: protected_started_event,
                        protected_inbox_event: protected_started_inbox_event,
                    }),
                    expected_owner_principal_kind: session.owner_principal_kind.clone(),
                    expected_owner_subject: session.owner_subject.clone(),
                    expected_scope_kind: context.scope.kind.clone(),
                    expected_scope_id: context.scope.id.clone(),
                    expected_tenant_id: context.scope.tenant_id.clone(),
                },
            )
            .await?;
        let lease = &active_lease;
        let outcome = self
            .run_capability_broker(lease, &context, id, provider_result, delivery, operation)
            .await;
        let BrokerToolOutcome {
            execution:
                ToolExecutionOutcome {
                    mut state,
                    mut model_output,
                    mut classification,
                    mut source_trust,
                    mut authorization_code,
                    mut policy_version,
                    mut authorization_state_digest,
                    mut application_audit_ref,
                    mut failure_code,
                },
            mut disclosure_fingerprint,
        } = match outcome {
            Ok(success) => BrokerToolOutcome {
                execution: ToolExecutionOutcome {
                    state: AiApplicationToolCallState::Completed,
                    model_output: success.output,
                    classification: success.classification,
                    source_trust: success.source_trust,
                    authorization_code: "allowed".to_owned(),
                    policy_version: success.policy_version,
                    authorization_state_digest: success.authorization_state_digest,
                    application_audit_ref: success.application_audit_ref,
                    failure_code: None,
                },
                disclosure_fingerprint: success.disclosure_fingerprint,
            },
            Err(error) => {
                let code = crate::classify_safe_application_tool_error(&error.error)
                    .unwrap_or(crate::AiApplicationToolFailureCode::ToolUnavailable);
                let (output, fingerprint) = error.model_failure(code);
                BrokerToolOutcome {
                    execution: ToolExecutionOutcome {
                        state: AiApplicationToolCallState::ExecutionFailed,
                        model_output: output,
                        classification: DataClassification::Public,
                        source_trust: AiSourceTrust::TrustedRuntime,
                        authorization_code: code.as_str().to_owned(),
                        policy_version: None,
                        authorization_state_digest: None,
                        application_audit_ref: None,
                        failure_code: Some(code),
                    },
                    disclosure_fingerprint: fingerprint,
                }
            }
        };
        let mut output_bytes =
            serde_json::to_vec(&model_output).map_err(|_| AiError::ToolExecutionFailed)?;
        if output_bytes.len() > self.limits.maximum_model_output_bytes {
            let code = crate::AiApplicationToolFailureCode::ResultBudgetExceeded;
            state = AiApplicationToolCallState::ExecutionFailed;
            model_output = crate::AiApplicationToolFailureEnvelope::new(code).to_json();
            classification = DataClassification::Public;
            source_trust = AiSourceTrust::TrustedRuntime;
            authorization_code = code.as_str().to_owned();
            policy_version = None;
            authorization_state_digest = None;
            application_audit_ref = None;
            failure_code = Some(code);
            disclosure_fingerprint = safe_failure_disclosure_fingerprint();
            output_bytes =
                serde_json::to_vec(&model_output).map_err(|_| AiError::ToolExecutionFailed)?;
        }
        let outbound_bytes = output_bytes
            .len()
            .checked_add(provider_call.call_id().len())
            .and_then(|bytes| bytes.checked_add(provider_call.tool_id().as_str().len()))
            .ok_or_else(|| AiError::InvalidInput("tool result is too large".to_owned()))?;
        self.current_access(lease, &context.scope).await?;
        let manifest = AiEgressManifest {
            provider_profile_id: route.provider_profile_id,
            provider_kind: provider_result.provider_kind().as_str().to_owned(),
            model: provider_result.provider_model().to_owned(),
            destination: route.destination,
            destination_trust: route.destination_trust,
            capability: AiEgressCapability::ToolResult,
            scope: context.scope.clone(),
            session_id: Some(lease.session_id()),
            run_id: Some(lease.run_id()),
            sources: vec![AiDataSourceRef {
                kind: "application_tool_result".to_owned(),
                reference: id.0.to_string(),
                classification,
                trust: source_trust,
            }],
            estimated_bytes: u64::try_from(outbound_bytes)
                .map_err(|_| AiError::InvalidInput("tool result is too large".to_owned()))?,
            estimated_tokens: 0,
            attachment_count: 0,
            purpose: route.purpose,
            retention: route.retention,
            residency: route.residency,
            policy_version: route.policy_version,
            consent_reference: route.consent_reference,
        };
        let decision = self
            .runtime
            .authorize_egress(lease.principal_reference(), &manifest)
            .await?;
        let audit_result = self.egress_audit.record(&manifest, &decision).await;
        let (final_state, model_input, decision_id, manifest_hash, final_authorization_code) =
            if audit_result.is_err() {
                (
                    AiApplicationToolCallState::EgressAuditFailed,
                    None,
                    None,
                    None,
                    "egress_audit_failed".to_owned(),
                )
            } else if decision.authorize(&manifest).is_err() {
                (
                    AiApplicationToolCallState::EgressDenied,
                    None,
                    Some(decision.id.0),
                    Some(decision.manifest_hash.clone()),
                    "egress_denied".to_owned(),
                )
            } else {
                (
                    state,
                    Some(ModelInputBlock::ToolResult {
                        call_id: provider_call.call_id().to_owned(),
                        tool_id: provider_call.tool_id().as_str().to_owned(),
                        output: model_output.clone(),
                    }),
                    Some(decision.id.0),
                    Some(decision.manifest_hash.clone()),
                    authorization_code,
                )
            };
        let protected_result = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_result",
                    &context.scope,
                ),
                model_output,
            )
            .await?;
        let event_id = Uuid::new_v4();
        let inbox_event_id = Uuid::new_v4();
        let terminal_payload = json!({
            "toolCallId": id.0,
            "runId": lease.run_id().0,
            "toolId": provider_call.tool_id().as_str(),
            "state": final_state.as_str(),
        });
        let protected_event = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    &context.scope,
                ),
                terminal_payload.clone(),
            )
            .await?;
        let protected_inbox_event = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_inbox_events",
                    inbox_event_id,
                    "protected_payload",
                    &context.scope,
                ),
                terminal_payload,
            )
            .await?;
        let renewed = self
            .run_service
            .finish_tool_call(
                lease,
                PreparedToolCallFinish {
                    id: id.0,
                    state: final_state.as_str().to_owned(),
                    protected_result,
                    authorization_code: final_authorization_code,
                    authorization_policy_version: policy_version,
                    authorization_state_digest,
                    disclosure_schema_fingerprint: disclosure_fingerprint,
                    result_classification: classification_value(classification).to_owned(),
                    result_egress_decision_id: decision_id,
                    result_egress_manifest_hash: manifest_hash,
                    application_audit_ref,
                    event_id,
                    inbox_event_id,
                    protected_event,
                    protected_inbox_event,
                    correlation_id: context.correlation_id,
                    expected_provider_call_key: provider_call_key,
                    expected_tool_fingerprint: provider_call.tool_fingerprint().to_owned(),
                    expected_owner_principal_kind: session.owner_principal_kind,
                    expected_owner_subject: session.owner_subject,
                    expected_scope_kind: context.scope.kind,
                    expected_scope_id: context.scope.id,
                    expected_tenant_id: context.scope.tenant_id,
                },
            )
            .await?;
        Ok(AiPersistedApplicationToolCall {
            id,
            provider_call_id: provider_call.call_id().to_owned(),
            state: final_state,
            model_input,
            egress_manifest: decision_id.map(|_| manifest),
            failure_code,
            lease: renewed,
        })
    }

    async fn run_capability_broker(
        &self,
        lease: &AiRunLease,
        context: &AiApplicationToolCallContext,
        tool_call_id: AiToolCallId,
        provider_result: &AiProviderCallResult,
        delivery: &crate::AiCapabilityDeliveryTurn,
        operation: crate::AiCapabilityBrokerOperation,
    ) -> Result<BrokerCallOutput, BrokerCallFailure> {
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or(AiError::Conflict)?;
        let arguments = provider_call.arguments();
        let run = crate::AiCapabilityRunBinding::from_lease(
            lease,
            provider_result.provider_kind().clone(),
            delivery.session_binding(),
        );
        let broker = delivery.broker();
        let session = delivery.session();
        match operation {
            crate::AiCapabilityBrokerOperation::Discover => {
                let output = if delivery.mode() == crate::AiCapabilityDeliveryMode::ClientDeferred {
                    broker
                        .dispatch_client_deferred_discover(
                            lease.principal_reference(),
                            &run,
                            session,
                            arguments,
                        )
                        .await?
                } else {
                    broker
                        .dispatch_discover(lease.principal_reference(), &run, session, arguments)
                        .await?
                };
                BrokerCallOutput::metadata(output, broker_disclosure_fingerprint(operation))
                    .map_err(Into::into)
            }
            crate::AiCapabilityBrokerOperation::Describe => {
                let description = broker
                    .dispatch_describe(lease.principal_reference(), &run, session, arguments)
                    .await?;
                let maximum_bytes = session.limits().maximum_describe_bytes;
                let mut summaries = Vec::with_capacity(description.operations().len());
                for operation in description.operations() {
                    let (signature, inline_schema) =
                        self.operation_signature(operation, session.uses_inline_describe_schema())?;
                    let mut summary = signature.summary();
                    if let (Some(object), Some(schema)) = (summary.as_object_mut(), inline_schema) {
                        object.insert("planSchema".to_owned(), schema);
                    }
                    summaries.push(summary);
                }
                let description =
                    description.with_operation_signatures(summaries, maximum_bytes)?;
                BrokerCallOutput::metadata(
                    description.into_model_result(),
                    broker_disclosure_fingerprint(operation),
                )
                .map_err(Into::into)
            }
            crate::AiCapabilityBrokerOperation::DescribeType => {
                let request = broker
                    .dispatch_describe_type(lease.principal_reference(), &run, session, arguments)
                    .await?;
                let (signature, _) = self.operation_signature(request.operation(), false)?;
                let page = request.render(&signature)?;
                let maximum_bytes = session.limits().maximum_describe_bytes as usize;
                if serde_json::to_vec(&page).map_or(true, |encoded| encoded.len() > maximum_bytes) {
                    return Err(AiError::InvalidInput(
                        "broker capability type page exceeds its bound; request a smaller limit"
                            .to_owned(),
                    )
                    .into());
                }
                BrokerCallOutput::metadata(page, broker_disclosure_fingerprint(operation))
                    .map_err(Into::into)
            }
            crate::AiCapabilityBrokerOperation::Execute => {
                let execution = broker
                    .authorize_broker_execution(
                        lease.principal_reference(),
                        &run,
                        session,
                        arguments,
                    )
                    .await?;
                if execution.capability_kind() == crate::AiCapabilityKind::ReviewedStatic {
                    return self
                        .run_brokered_static_tool(
                            lease,
                            context,
                            tool_call_id,
                            provider_result,
                            execution,
                        )
                        .await;
                }
                let definition = self
                    .runtime
                    .tool_catalog()
                    .query_capability_model_definition(
                        execution.capability_id(),
                        crate::capability_provider_alias(execution.capability_id()),
                    )?;
                if definition.fingerprint != execution.capability_fingerprint() {
                    return Err(AiError::Forbidden.into());
                }
                let compiled = self
                    .runtime
                    .tool_catalog()
                    .compile_query_capability(
                        execution.capability_id(),
                        execution.capability_fingerprint(),
                        execution.plan().clone(),
                    )
                    .map_err(|error| {
                        BrokerCallFailure::query_plan(
                            error,
                            &definition.parameters,
                            execution.plan(),
                        )
                    })?;
                let (_, disclosure, _) = compiled.into_parts();
                let disclosure_fingerprint = disclosure.fingerprint.clone();
                let invocation = GraphqlInvocationContext {
                    run_id: lease.run_id(),
                    tool_call_id,
                    scope: context.scope.clone(),
                    correlation_id: context.correlation_id.clone(),
                    causation_id: context.causation_id.clone(),
                    delegation_reference: context.delegation_reference.clone(),
                    idempotency_key: Some(format!(
                        "ai-tool:{}",
                        provider_call_key(lease, provider_call.call_id())
                    )),
                };
                let capability_id = execution.capability_id().clone();
                let capability_fingerprint = execution.capability_fingerprint().to_owned();
                let plan = execution.into_plan();
                let result = tokio::time::timeout(
                    self.limits.maximum_execution_time.unsigned_abs(),
                    async {
                        self.runtime
                            .execute_query_capability(
                                lease.principal_reference(),
                                &capability_id,
                                &capability_fingerprint,
                                plan,
                                invocation,
                            )
                            .await
                    },
                )
                .await
                .unwrap_or(Err(AiError::ToolExecutionFailed))?;
                Ok(BrokerCallOutput {
                    output: result.model_output(),
                    classification: result.disclosure().maximum_classification,
                    source_trust: AiSourceTrust::ResolverResult,
                    disclosure_fingerprint,
                    policy_version: Some(result.policy_version().to_owned()),
                    authorization_state_digest: Some(
                        result.authorization_state_digest().to_owned(),
                    ),
                    application_audit_ref: result.response().application_audit_ref.clone(),
                })
            }
        }
    }

    /// Compact signature of one described operation, from its exact
    /// registered capability, and its inline plan schema when requested.
    ///
    /// The registered capability must still carry the fingerprint the broker
    /// loaded; anything else fails closed.
    fn operation_signature(
        &self,
        operation: &crate::AiCapabilityDescribedOperation,
        inline_schema: bool,
    ) -> Result<(crate::AiCapabilitySignature, Option<serde_json::Value>), AiError> {
        if operation.capability_kind() == crate::AiCapabilityKind::ReviewedStatic {
            let descriptor = self.brokered_static_descriptor(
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
        let catalog = self.runtime.tool_catalog();
        let definition = catalog.query_capability_model_definition(
            operation.capability_id(),
            crate::capability_provider_alias(operation.capability_id()),
        )?;
        if definition.fingerprint != operation.capability_fingerprint() {
            return Err(AiError::Forbidden);
        }
        let signature = catalog.query_capability_signature(operation.capability_id())?;
        Ok((signature, inline_schema.then_some(definition.parameters)))
    }

    /// Resolves the registered descriptor of one brokered static tool.
    ///
    /// The descriptor must still carry the exact fingerprint the broker
    /// loaded, and must be an approval-free, read-only, idempotent
    /// application query without result media and below `Restricted`. Those
    /// are the tools whose ordinary read path needs neither a retained
    /// disclosure source nor a media resolver, so the broker path applies the
    /// same controls as offering the tool directly.
    fn brokered_static_descriptor(
        &self,
        tool_id: &AiToolId,
        expected_fingerprint: &str,
    ) -> Result<&crate::AiToolDescriptor, AiError> {
        let descriptor = self
            .runtime
            .tool_catalog()
            .descriptor(tool_id)
            .ok_or(AiError::Forbidden)?;
        if descriptor.fingerprint != expected_fingerprint
            || descriptor.operation_kind != AiToolOperationKind::Query
            || descriptor.operation_domain != AiToolOperationDomain::Application
            || descriptor.maturity != ToolMaturity::ReadOnly
            || descriptor.risk != AiToolRisk::ReadOnly
            || descriptor.approval != AiApprovalRule::None
            || !descriptor.idempotent
            || descriptor.result_media.is_some()
            || descriptor.maximum_classification >= DataClassification::Restricted
        {
            return Err(AiError::Forbidden);
        }
        Ok(descriptor)
    }

    /// Executes one reviewed static read tool reached through the fixed
    /// broker, with the same registration, argument-schema, current tool
    /// policy, resolver and static disclosure checks as a direct call.
    async fn run_brokered_static_tool(
        &self,
        lease: &AiRunLease,
        context: &AiApplicationToolCallContext,
        tool_call_id: AiToolCallId,
        provider_result: &AiProviderCallResult,
        execution: crate::AiCapabilityExecution,
    ) -> Result<BrokerCallOutput, BrokerCallFailure> {
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or(AiError::Conflict)?;
        let descriptor = self
            .brokered_static_descriptor(
                execution.capability_id(),
                execution.capability_fingerprint(),
            )?
            .clone();
        let disclosure_fingerprint = self
            .runtime
            .tool_catalog()
            .disclosure_schema(&descriptor.id)
            .map(|schema| schema.fingerprint.clone())
            .ok_or(AiError::Forbidden)?;
        let contract = descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Forbidden)?;
        let request = ToolGraphqlRequest {
            document: descriptor.document.clone(),
            operation_name: contract.operation_name.clone(),
            contract,
            variables: execution.into_plan(),
            invocation: GraphqlInvocationContext {
                run_id: lease.run_id(),
                tool_call_id,
                scope: context.scope.clone(),
                correlation_id: context.correlation_id.clone(),
                causation_id: context.causation_id.clone(),
                delegation_reference: context.delegation_reference.clone(),
                idempotency_key: Some(format!(
                    "ai-tool:{}",
                    provider_call_key(lease, provider_call.call_id())
                )),
            },
        };
        // Validates the arguments against the registered schema and applies
        // current host tool policy before the resolver is reached.
        let authorization = self
            .runtime
            .preauthorize_tool(lease.principal_reference(), &descriptor.id, &request)
            .await?;
        if authorization.approval_requirement() != AiApprovalRule::None {
            return Err(AiError::Forbidden.into());
        }
        let result =
            tokio::time::timeout(self.limits.maximum_execution_time.unsigned_abs(), async {
                self.runtime
                    .execute_tool(lease.principal_reference(), &descriptor.id, request)
                    .await
            })
            .await
            .unwrap_or(Err(AiError::ToolExecutionFailed))?;
        if result.disclosure().maximum_classification >= DataClassification::Restricted {
            // Runtime classification can only tighten the static result. A
            // result this sensitive needs the retained-source path, which the
            // broker does not have.
            return Err(AiError::Forbidden.into());
        }
        Ok(BrokerCallOutput {
            output: result.model_output(),
            classification: result.disclosure().maximum_classification,
            source_trust: AiSourceTrust::ResolverResult,
            disclosure_fingerprint,
            policy_version: Some(result.policy_version().to_owned()),
            authorization_state_digest: Some(result.authorization_state_digest().to_owned()),
            application_audit_ref: result.response().application_audit_ref.clone(),
        })
    }
}
