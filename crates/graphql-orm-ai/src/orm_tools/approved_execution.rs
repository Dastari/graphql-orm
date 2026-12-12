//! Approved consequential execution under a fresh fence and authorization.
use super::*;

impl OrmAiConsequentialToolCallService {
    /// Rebuilds and consumes one exact approval, then executes the ordinary
    /// registered resolver under freshly recomputed authorization.
    ///
    /// An execution/timeout/post-side-effect ambiguity terminally closes the
    /// run as `RecoveryRequired`; the consumed approval and mutation are never
    /// automatically replayed. A successful resolver result is bounded,
    /// statically classified, protected, separately egress-authorized and
    /// atomically fenced exactly like a read-only tool result.
    ///
    /// # Errors
    ///
    /// Fails closed for stale lease/approval/tool/resource/policy bindings,
    /// current access denial before consumption, malformed protected state,
    /// unavailable protection, or persistence failure. Resolver ambiguity is
    /// returned as a durable [`AiConsequentialToolCallOutcome::RecoveryRequired`]
    /// when the current fence can commit that terminal fact.
    pub async fn execute_approved(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        tool_call_id: AiToolCallId,
        route: AiToolResultEgressRoute,
    ) -> Result<AiConsequentialToolCallOutcome, AiError> {
        let prepared = crate::orm_support::heap_future(|| {
            self.prepare_approved_execution(lease, approval_id, tool_call_id, route)
        })
        .await?;
        crate::orm_support::heap_future(|| {
            self.execute_prepared_approval(lease, approval_id, tool_call_id, prepared)
        })
        .await
    }

    fn execute_prepared_approval<'a>(
        &'a self,
        lease: &'a AiRunLease,
        approval_id: AiApprovalId,
        tool_call_id: AiToolCallId,
        execution: PreparedApprovedExecution,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<Output = Result<AiConsequentialToolCallOutcome, AiError>> + 'a,
        >,
    > {
        Box::pin(async move {
            let PreparedApprovedExecution {
                route,
                call,
                scope,
                provider_kind,
                provider_model,
                correlation_id,
                context,
                policy,
                descriptor,
                request,
                binding,
                preview,
                provenance,
                prepared,
                disclosure_schema_fingerprint,
                expected_owner_principal_kind,
                expected_owner_subject,
                brokered,
            } = execution;
            let consumed = crate::orm_support::heap_future(|| {
                self.approval_service
                    .consume_approval(lease, approval_id, &binding, &preview)
            })
            .await?;
            let (approval, running_lease) = consumed.into_parts();
            // Cancellation can win between consumption and dispatch. Re-check it
            // so a cancelled run never starts the resolver it was approved for.
            if !matches!(
                crate::orm_support::heap_future(|| self
                    .application_tools
                    .run_service
                    .cancellation(&running_lease))
                .await,
                Ok(None)
            ) {
                return crate::orm_support::heap_future(|| {
                    self.mark_consequential_recovery(
                        &running_lease,
                        tool_call_id,
                        call.provider_response_id,
                    )
                })
                .await;
            }
            let provenance = provenance
                .map(|origin| origin.with_effect_execution(&running_lease))
                .transpose()?;
            let retained_origin = provenance
                .clone()
                .map(|origin| {
                    origin
                        .with_consumed_approval(&approval, &binding)
                        .map_err(|_| AiError::Conflict)
                })
                .transpose()?;
            // A broker-routed mutation's rules are re-proved inside the
            // bridge, after consumption and every admission await, as the last
            // step before the executor. A refusal is a durable not-started
            // outcome. The resolver was required before consumption.
            let admission = match &brokered {
                Some(resolved) => Some(brokered::BrokeredRuleAdmission {
                    rules: self.rule_resolver.as_deref().ok_or(AiError::Forbidden)?,
                    lease: &running_lease,
                    scope: &scope,
                    resolved,
                    binding: (ToolMaturity::SupervisedWrite, AiApprovalRule::OneShot),
                }),
                None => None,
            };
            let approved_execution = crate::orm_support::heap_future(|| async {
                if let Some(prepared) = prepared {
                    tokio::time::timeout(
                        self.application_tools
                            .limits
                            .maximum_execution_time
                            .unsigned_abs(),
                        crate::orm_support::heap_future(|| {
                            self.application_tools
                                .runtime
                                .execute_approved_prepared_mutation_admitted(
                                    running_lease.principal_reference(),
                                    prepared,
                                    &approval,
                                    &binding,
                                    admission.as_ref().map(|admission| {
                                        admission as &dyn crate::execution::AiFinalAdmission
                                    }),
                                )
                        }),
                    )
                    .await
                } else {
                    tokio::time::timeout(
                        self.application_tools
                            .limits
                            .maximum_execution_time
                            .unsigned_abs(),
                        crate::orm_support::heap_future(|| {
                            self.application_tools
                                .runtime
                                .execute_approved_tool_with_provenance(
                                    running_lease.principal_reference(),
                                    &descriptor.id,
                                    request,
                                    &approval,
                                    &binding,
                                    provenance.clone(),
                                )
                        }),
                    )
                    .await
                }
            });
            let (execution, running_lease) = crate::orm_support::heap_future(|| {
                self.application_tools
                    .run_service
                    .run_with_lease_heartbeat(&running_lease, approved_execution)
            })
            .await;
            let ApprovedExecutionOutcome {
                model_output,
                classification,
                source_trust,
                failure_code,
                policy_version,
                authorization_digest,
                audit_ref,
            } = match execution {
                Ok(Ok(result)) => ApprovedExecutionOutcome {
                    model_output: result.model_output(),
                    classification: result.disclosure().maximum_classification,
                    source_trust: AiSourceTrust::ResolverResult,
                    failure_code: None,
                    policy_version: Some(result.policy_version().to_owned()),
                    authorization_digest: Some(result.authorization_state_digest().to_owned()),
                    audit_ref: result.response().application_audit_ref.clone(),
                },
                Ok(Err(AiError::ToolRejectedBeforeExecution(proof))) => {
                    let code = crate::AiApplicationToolFailureCode::NotStarted(proof.reason());
                    ApprovedExecutionOutcome {
                        model_output: crate::AiApplicationToolFailureEnvelope::new(code).to_json(),
                        classification: DataClassification::Public,
                        source_trust: AiSourceTrust::TrustedRuntime,
                        failure_code: Some(code),
                        policy_version: Some(binding.policy_version.clone()),
                        authorization_digest: Some(binding.authorization_state_digest.clone()),
                        audit_ref: None,
                    }
                }
                Ok(Err(_)) | Err(_) => {
                    return crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            call.provider_response_id,
                        )
                    })
                    .await;
                }
            };
            let provider_response_id = call.provider_response_id.clone();
            let output_bytes = match serde_json::to_vec(&model_output) {
                Ok(output) => output,
                Err(_) => {
                    return crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            provider_response_id,
                        )
                    })
                    .await;
                }
            };
            if output_bytes.len() > self.application_tools.limits.maximum_model_output_bytes {
                return crate::orm_support::heap_future(|| {
                    self.mark_consequential_recovery(
                        &running_lease,
                        tool_call_id,
                        provider_response_id.clone(),
                    )
                })
                .await;
            }
            let retained = if failure_code.is_none()
                && (descriptor.result_media.is_some()
                    || classification >= DataClassification::Restricted)
            {
                let Some(origin) = retained_origin.as_ref() else {
                    return crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            provider_response_id,
                        )
                    })
                    .await;
                };
                let retained = crate::orm_support::heap_future(|| {
                    self.application_tools.retain_disclosure_source(
                        &running_lease,
                        &descriptor,
                        origin,
                        &context,
                        &policy,
                        &model_output,
                        &disclosure_schema_fingerprint,
                        classification,
                        source_trust,
                    )
                })
                .await;
                match retained {
                    Ok(retained) => Some(retained),
                    Err(_) => {
                        return crate::orm_support::heap_future(|| {
                            self.mark_consequential_recovery(
                                &running_lease,
                                tool_call_id,
                                provider_response_id,
                            )
                        })
                        .await;
                    }
                }
            } else {
                None
            };
            if crate::orm_support::heap_future(|| {
                self.application_tools
                    .current_access(&running_lease, &scope)
            })
            .await
            .is_err()
            {
                return crate::orm_support::heap_future(|| {
                    self.mark_consequential_recovery(
                        &running_lease,
                        tool_call_id,
                        provider_response_id.clone(),
                    )
                })
                .await;
            }
            let retained_context = if retained.is_some() {
                let reopened = crate::orm_support::heap_future(|| {
                    self.application_tools.reopen_tool_result_source(
                        &running_lease,
                        tool_call_id,
                        crate::AiToolResultDisclosurePurpose::ToolResult,
                    )
                })
                .await;
                match reopened {
                    Ok(context) => Some(context),
                    Err(_) => {
                        return crate::orm_support::heap_future(|| {
                            self.mark_consequential_recovery(
                                &running_lease,
                                tool_call_id,
                                provider_response_id,
                            )
                        })
                        .await;
                    }
                }
            } else {
                None
            };
            let Some(outbound_bytes) = output_bytes
                .len()
                .checked_add(call.provider_call_id.len())
                .and_then(|bytes| bytes.checked_add(call.provider_facing_tool_id().len()))
            else {
                return crate::orm_support::heap_future(|| {
                    self.mark_consequential_recovery(
                        &running_lease,
                        tool_call_id,
                        provider_response_id,
                    )
                })
                .await;
            };
            let estimated_bytes = match u64::try_from(outbound_bytes) {
                Ok(bytes) => bytes,
                Err(_) => {
                    return crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            provider_response_id,
                        )
                    })
                    .await;
                }
            };
            let manifest = AiEgressManifest {
                provider_profile_id: route.provider_profile_id,
                provider_kind,
                model: provider_model,
                destination: route.destination,
                destination_trust: route.destination_trust,
                capability: AiEgressCapability::ToolResult,
                scope: scope.clone(),
                session_id: Some(running_lease.session_id()),
                run_id: Some(running_lease.run_id()),
                sources: vec![
                    retained_context
                        .as_ref()
                        .map(|source| source.data_source())
                        .unwrap_or_else(|| AiDataSourceRef {
                            kind: "application_tool_result".to_owned(),
                            reference: tool_call_id.0.to_string(),
                            classification,
                            trust: source_trust,
                        }),
                ],
                estimated_bytes,
                estimated_tokens: 0,
                attachment_count: 0,
                purpose: route.purpose,
                retention: route.retention,
                residency: route.residency,
                policy_version: route.policy_version,
                consent_reference: route.consent_reference,
            };
            let decision_result = if let Some(source) = &retained_context {
                crate::orm_support::heap_future(|| {
                    self.application_tools.runtime.authorize_tool_source_egress(
                        running_lease.principal_reference(),
                        &manifest,
                        std::slice::from_ref(source),
                    )
                })
                .await
            } else {
                crate::orm_support::heap_future(|| {
                    self.application_tools
                        .runtime
                        .authorize_egress(running_lease.principal_reference(), &manifest)
                })
                .await
            };
            let decision = match decision_result {
                Ok(decision) => decision,
                Err(_) => {
                    return crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            provider_response_id,
                        )
                    })
                    .await;
                }
            };
            let audit_result = crate::orm_support::heap_future(|| {
                self.application_tools
                    .egress_audit
                    .record(&manifest, &decision)
            })
            .await;
            let (state, model_input, decision_id, manifest_hash, authorization_code) =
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
                        if failure_code.is_some() {
                            AiApplicationToolCallState::ExecutionFailed
                        } else {
                            AiApplicationToolCallState::Completed
                        },
                        // The result answers the provider's own call: for a
                        // broker-routed mutation, the broker execute call.
                        Some(ModelInputBlock::ToolResult {
                            call_id: call.provider_call_id.clone(),
                            tool_id: call.provider_facing_tool_id().to_owned(),
                            output: model_output.clone(),
                        }),
                        Some(decision.id.0),
                        Some(decision.manifest_hash.clone()),
                        failure_code
                            .map_or_else(|| "allowed".to_owned(), |code| code.as_str().to_owned()),
                    )
                };
            let protected_result = if let Some(source) = &retained {
                source.protected_result.clone()
            } else {
                match crate::orm_support::heap_future(|| {
                    self.application_tools.protect(
                        &policy,
                        protection_context(
                            "graphql_orm_ai_tool_calls",
                            tool_call_id.0,
                            "protected_result",
                            &scope,
                        ),
                        model_output,
                    )
                })
                .await
                {
                    Ok(result) => result,
                    Err(_) => {
                        return crate::orm_support::heap_future(|| {
                            self.mark_consequential_recovery(
                                &running_lease,
                                tool_call_id,
                                provider_response_id.clone(),
                            )
                        })
                        .await;
                    }
                }
            };
            let event_id = Uuid::new_v4();
            let inbox_event_id = Uuid::new_v4();
            let protected_event = match crate::orm_support::heap_future(|| {
                self.application_tools.protect(
                    &policy,
                    protection_context(
                        "graphql_orm_ai_session_events",
                        event_id,
                        "protected_payload",
                        &scope,
                    ),
                    json!({
                        "toolCallId": tool_call_id.0,
                        "runId": running_lease.run_id().0,
                        "toolId": descriptor.id.as_str(),
                        "state": state.as_str(),
                        "approvalId": approval_id.0,
                    }),
                )
            })
            .await
            {
                Ok(event) => event,
                Err(_) => {
                    return crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            provider_response_id.clone(),
                        )
                    })
                    .await;
                }
            };
            let protected_inbox_event = match crate::orm_support::heap_future(|| {
                self.application_tools.protect(
                    &policy,
                    protection_context(
                        "graphql_orm_ai_inbox_events",
                        inbox_event_id,
                        "protected_payload",
                        &scope,
                    ),
                    json!({
                        "toolCallId": tool_call_id.0,
                        "runId": running_lease.run_id().0,
                        "toolId": descriptor.id.as_str(),
                        "state": state.as_str(),
                        "approvalId": approval_id.0,
                    }),
                )
            })
            .await
            {
                Ok(event) => event,
                Err(_) => {
                    return crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            provider_response_id.clone(),
                        )
                    })
                    .await;
                }
            };
            let expected_provider_call_key = call.provider_call_key;
            let expected_tool_fingerprint = call.tool_fingerprint;
            let renewed = match crate::orm_support::heap_future(|| {
                self.application_tools
                    .run_service
                    .finish_tool_call_with_source(
                        &running_lease,
                        PreparedToolCallFinish {
                            id: tool_call_id.0,
                            state: state.as_str().to_owned(),
                            protected_result,
                            authorization_code,
                            authorization_policy_version: policy_version,
                            authorization_state_digest: authorization_digest,
                            disclosure_schema_fingerprint: if failure_code.is_some() {
                                safe_failure_disclosure_fingerprint()
                            } else {
                                disclosure_schema_fingerprint
                            },
                            result_classification: classification_value(classification).to_owned(),
                            result_egress_decision_id: decision_id,
                            result_egress_manifest_hash: manifest_hash,
                            application_audit_ref: audit_ref,
                            event_id,
                            inbox_event_id,
                            protected_event,
                            protected_inbox_event,
                            correlation_id,
                            expected_provider_call_key,
                            expected_tool_fingerprint,
                            expected_owner_principal_kind,
                            expected_owner_subject,
                            expected_scope_kind: scope.kind,
                            expected_scope_id: scope.id,
                            expected_tenant_id: scope.tenant_id,
                        },
                        retained.map(|source| source.protected_source),
                    )
            })
            .await
            {
                Ok(lease) => lease,
                Err(error) => {
                    return match crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            provider_response_id,
                        )
                    })
                    .await
                    {
                        Ok(outcome) => Ok(outcome),
                        Err(_) => Err(error),
                    };
                }
            };
            Ok(AiConsequentialToolCallOutcome::Persisted(Box::new(
                AiPersistedApplicationToolCall {
                    id: tool_call_id,
                    provider_call_id: call.provider_call_id,
                    state,
                    model_input,
                    egress_manifest: decision_id.map(|_| manifest),
                    failure_code,
                    lease: renewed,
                },
            )))
        })
    }

    pub(super) async fn mark_consequential_recovery(
        &self,
        lease: &AiRunLease,
        tool_call_id: AiToolCallId,
        provider_response_id: Option<String>,
    ) -> Result<AiConsequentialToolCallOutcome, AiError> {
        self.application_tools
            .run_service
            .finish(
                lease,
                AiRunCompletion::new(
                    AiRunState::RecoveryRequired,
                    "consequential_tool_uncertain",
                    Some("consequential_tool_uncertain".to_owned()),
                    provider_response_id,
                )?,
            )
            .await?;
        Ok(AiConsequentialToolCallOutcome::RecoveryRequired { tool_call_id })
    }
}
