//! Capability-broker call dispatch and brokered tool execution.
use super::*;

impl OrmAiApplicationToolCallService {
    /// Executes one frozen capability-broker call as an ordinary durable
    /// application tool call.
    ///
    /// Discover, browse, describe and describe_type return metadata within
    /// the lower of the session and application-tool output limits.
    /// `graphql.capabilities.execute` reaches the resolver through the
    /// exact loaded binding and [`AiRuntime::execute_query_capability`]. The call follows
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
        let broker = self.runtime.bind_capability_broker(delivery.broker());
        let mut definitions = Vec::new();
        for binding in delivery.session().loaded_bindings() {
            broker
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
        let operation =
            brokered::offered_broker_operation(provider_result, provider_call, delivery)?;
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
                    awaits_approval: false,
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
                    provider_tool_id: None,
                    provider_tool_fingerprint: None,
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
        let metadata = operation != crate::AiCapabilityBrokerOperation::Execute;
        let maximum_output_bytes = if metadata {
            broker_metadata_maximum_bytes(
                delivery.session(),
                self.limits.maximum_model_output_bytes,
            ) as usize
        } else {
            self.limits.maximum_model_output_bytes
        };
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
                let (code, output, fingerprint) = error.provider_failure(maximum_output_bytes);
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
        if output_bytes.len() > maximum_output_bytes {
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
        // Persist a budget failure even if the configured cap cannot carry
        // the smallest provider failure envelope.
        let send_output = !metadata || output_bytes.len() <= maximum_output_bytes;
        let outbound_bytes = if send_output {
            output_bytes
                .len()
                .checked_add(provider_call.call_id().len())
                .and_then(|bytes| bytes.checked_add(provider_call.tool_id().as_str().len()))
                .ok_or_else(|| AiError::InvalidInput("tool result is too large".to_owned()))?
        } else {
            0
        };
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
                    send_output.then(|| ModelInputBlock::ToolResult {
                        call_id: provider_call.call_id().to_owned(),
                        tool_id: provider_call.tool_id().as_str().to_owned(),
                        output: model_output.clone(),
                    }),
                    send_output.then_some(decision.id.0),
                    send_output.then(|| decision.manifest_hash.clone()),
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
        let broker = self.runtime.bind_capability_broker(delivery.broker());
        if operation != crate::AiCapabilityBrokerOperation::Execute {
            return Box::pin(
                BrokerMetadataRequest {
                    broker: &broker,
                    principal: lease.principal_reference(),
                    run: &run,
                    session: delivery.session(),
                    catalog: self.runtime.tool_catalog(),
                    deployment_egress_ceiling: self
                        .runtime
                        .deployment_egress_maximum_classification(),
                    maximum_output_bytes: self.limits.maximum_model_output_bytes,
                }
                .dispatch(operation, delivery.mode(), arguments),
            )
            .await;
        }
        let session = delivery.session();
        let execution = Box::pin(broker.authorize_broker_execution(
            lease.principal_reference(),
            &run,
            session,
            arguments,
        ))
        .await?;
        // A mutation is only ever resolved here; the classified
        // coordinator routes it before this read path is reached.
        if execution.is_consequential() {
            return Err(AiError::InvalidInput(
                crate::AI_CAPABILITY_CONSEQUENTIAL_UNROUTED.to_owned(),
            )
            .into());
        }
        // A subscription only becomes a durable wait through the
        // wait service the host routes it to; it never runs here.
        if execution.is_subscription_wait() {
            return Err(AiError::InvalidInput(
                crate::AI_CAPABILITY_SUBSCRIPTION_UNROUTED.to_owned(),
            )
            .into());
        }
        if execution.capability_kind() == crate::AiCapabilityKind::ReviewedStatic {
            return self
                .run_brokered_static_tool(lease, context, tool_call_id, provider_result, execution)
                .await;
        }
        Box::pin(self.run_broker_generated_query(
            lease,
            context,
            tool_call_id,
            provider_result,
            delivery,
            execution,
        ))
        .await
    }

    /// Executes one authorized generated query root reached through the
    /// broker: a plain result, or a continuable keyset page with its
    /// server-held continuation.
    async fn run_broker_generated_query(
        &self,
        lease: &AiRunLease,
        context: &AiApplicationToolCallContext,
        tool_call_id: AiToolCallId,
        provider_result: &AiProviderCallResult,
        delivery: &crate::AiCapabilityDeliveryTurn,
        execution: crate::AiCapabilityExecution,
    ) -> Result<BrokerCallOutput, BrokerCallFailure> {
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or(AiError::Conflict)?;
        let broker = self.runtime.bind_capability_broker(delivery.broker());
        let session = delivery.session();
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
        let catalog = self.runtime.tool_catalog();
        let paged = catalog.query_capability_supports_continuation(execution.capability_id());
        if execution.continuation_cursor().is_some() && !paged {
            return Err(AiError::Forbidden.into());
        }
        let compiled = if paged {
            catalog.compile_query_capability_page(
                execution.capability_id(),
                execution.capability_fingerprint(),
                execution.plan().clone(),
                execution.continuation_cursor(),
            )
        } else {
            catalog.compile_query_capability(
                execution.capability_id(),
                execution.capability_fingerprint(),
                execution.plan().clone(),
            )
        }
        .map_err(|error| {
            BrokerCallFailure::query_plan(error, &definition.parameters, execution.plan())
        })?;
        let (_, disclosure, _) = compiled.into_parts();
        // A continuable result also carries the server-authored
        // continuation member, so it has its own contract.
        let disclosure_fingerprint = if paged {
            continuation_disclosure_fingerprint(disclosure.fingerprint())
        } else {
            disclosure.fingerprint().to_owned()
        };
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
        let (result, continuation) = if paged {
            let admission = broker.continuation_admission(session, &execution);
            let executed = tokio::time::timeout(
                self.limits.maximum_execution_time.unsigned_abs(),
                Box::pin(self.runtime.execute_query_capability_page(
                    lease.principal_reference(),
                    &capability_id,
                    &capability_fingerprint,
                    execution.plan().clone(),
                    execution.continuation_cursor(),
                    invocation,
                    Some(&admission),
                )),
            )
            .await
            .unwrap_or(Err(AiError::ToolExecutionFailed));
            // A continuation that expired or was evicted while the page was
            // being admitted never executed: it is a stale selection.
            if execution.continuation_refused() {
                return Err(
                    AiError::InvalidInput(crate::AI_CAPABILITY_SELECTION_STALE.to_owned()).into(),
                );
            }
            let (result, page_info) = executed?;
            let continuation = broker
                .record_continuation(session, &execution, &page_info)
                .map_or(serde_json::Value::Null, |continuation| {
                    continuation.to_model_value()
                });
            (result, Some(continuation))
        } else {
            let plan = execution.into_plan();
            let result =
                tokio::time::timeout(self.limits.maximum_execution_time.unsigned_abs(), async {
                    self.runtime
                        .execute_query_capability(
                            lease.principal_reference(),
                            &capability_id,
                            &capability_fingerprint,
                            plan,
                            invocation,
                        )
                        .await
                })
                .await
                .unwrap_or(Err(AiError::ToolExecutionFailed))?;
            (result, None)
        };
        let mut output = result.model_output();
        if let (Some(continuation), Some(object)) = (continuation, output.as_object_mut()) {
            object.insert("continuation".to_owned(), continuation);
        }
        Ok(BrokerCallOutput {
            output,
            classification: result.disclosure().maximum_classification,
            source_trust: AiSourceTrust::ResolverResult,
            disclosure_fingerprint,
            policy_version: Some(result.policy_version().to_owned()),
            authorization_state_digest: Some(result.authorization_state_digest().to_owned()),
            application_audit_ref: result.response().application_audit_ref.clone(),
        })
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
        let descriptor = brokered_static_descriptor(
            self.runtime.tool_catalog(),
            execution.capability_id(),
            execution.capability_fingerprint(),
        )?
        .clone();
        let disclosure_fingerprint = self
            .runtime
            .tool_catalog()
            .disclosure_schema(&descriptor.id)
            .map(|schema| schema.fingerprint().to_owned())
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
