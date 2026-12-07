use agql_auth::PrincipalReference;
use futures::StreamExt;
use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use super::service::OrmAiSubscriptionWaitService;
use super::support::{
    ProtectedProviderResult, ProtectedWaitRequest, condition_matches, enforce_size, map_source,
    source_state_is_invalid, valid_provider_snapshot,
};
use super::types::{AiSubscriptionWaitClaim, AiSubscriptionWaitWorkerOutcome};
use crate::orm_support::{content_context, map_orm, record_scope};
use crate::orm_tools::canonical_json_hash;
use crate::persistence::{
    AiRunCheckpointRecord, AiRunRecord, AiSessionRecord, AiSubscriptionWaiterRecord,
    AiToolCallRecord,
};
use crate::{
    AiDisclosureSchema, AiEgressManifest, AiError, AiGraphqlSubscriptionCondition,
    AiReplayableSubscriptionOpenRequest, AiReplayableSubscriptionSourceItem, AiRuleRunUsage,
    AiRunState, AiSubscriptionReplayPosition, AiToolCallId, AiToolDescriptor, AiToolId,
    AiToolResultEgressRoute, GraphqlInvocationContext, ModelContinuation, ToolGraphqlRequest,
};

pub(super) struct OpenedWait {
    pub(super) waiter: AiSubscriptionWaiterRecord,
    pub(super) principal_reference: PrincipalReference,
    pub(super) descriptor: AiToolDescriptor,
    pub(super) disclosure_schema: AiDisclosureSchema,
    pub(super) condition: Option<AiGraphqlSubscriptionCondition>,
    pub(super) request: ToolGraphqlRequest,
    pub(super) route: AiToolResultEgressRoute,
    pub(super) continuation: ModelContinuation,
    pub(super) replay_transfers: Vec<AiEgressManifest>,
    pub(super) provider_kind: String,
    pub(super) provider_model: String,
    pub(super) budget_reservation_id: Uuid,
    pub(super) provider_call_id: String,
    pub(super) tool_id: String,
    pub(super) rule_fingerprint: String,
    pub(super) rule_usage: AiRuleRunUsage,
    pub(super) provider_turns: u32,
    pub(super) total_tool_calls: u32,
    pub(super) position: AiSubscriptionReplayPosition,
}

impl OrmAiSubscriptionWaitService {
    /// Processes at most one durable waiter through replay-then-live.
    ///
    /// One pass opens the replay source and consumes at most one item. The
    /// source timeout is strictly shorter than the waiter-worker claim, so a
    /// stream is always dropped before another worker can reclaim the row.
    /// The suspended run owns no run/coordinator/provider lease.
    ///
    /// # Errors
    ///
    /// Returns only safe service errors. Source unavailability releases the
    /// waiter for replay; retention reset is durably recovery-required.
    pub async fn process_next(
        &self,
        worker_id: impl Into<String>,
    ) -> Result<AiSubscriptionWaitWorkerOutcome, AiError> {
        let Some(claim) = self.claim_next(worker_id).await? else {
            return Ok(AiSubscriptionWaitWorkerOutcome::Idle);
        };
        self.process_claim(claim).await
    }

    pub(super) async fn process_claim(
        &self,
        claim: AiSubscriptionWaitClaim,
    ) -> Result<AiSubscriptionWaitWorkerOutcome, AiError> {
        let opened = match self.open_claim(&claim).await {
            Ok(opened) => opened,
            Err(AiError::Forbidden | AiError::NotFound | AiError::ReauthorizationFailed) => {
                self.close_claim(&claim, AiRunState::Failed, "subscription_authority_revoked")
                    .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Closed {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            Err(error) => return Err(error),
        };
        if opened.waiter.expires_at <= self.clock.now().unix_timestamp() {
            self.queue_limit_outcome(&claim, &opened, "timeout", None, None)
                .await?;
            return Ok(AiSubscriptionWaitWorkerOutcome::Queued {
                waiter_id: claim.waiter_id,
                run_id: claim.run_id,
            });
        }
        let principal = self
            .runtime
            .resolve_current_principal(&opened.principal_reference)
            .await?;
        self.ensure_fresh(&principal, &opened.principal_reference)?;
        let resolved = self.sources.resolve_compiled(&opened.descriptor)?;
        let remaining_claim_seconds = claim
            .claim_expires_at
            .unix_timestamp()
            .saturating_sub(self.clock.now().unix_timestamp())
            .saturating_sub(1);
        if remaining_claim_seconds <= 0 {
            self.release_claim(&claim).await?;
            return Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                waiter_id: claim.waiter_id,
            });
        }
        let open_timeout = std::time::Duration::from_secs(
            u64::try_from(remaining_claim_seconds).map_err(|_| AiError::Conflict)?,
        );
        let stream = tokio::time::timeout(
            open_timeout,
            resolved.source.open(
                &principal,
                AiReplayableSubscriptionOpenRequest::new(
                    opened.request.clone(),
                    opened.position.clone(),
                ),
            ),
        )
        .await;
        let mut stream = match stream {
            Err(_) => {
                self.release_claim(&claim).await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                    waiter_id: claim.waiter_id,
                });
            }
            Ok(Ok(stream)) => stream,
            Ok(Err(crate::AiSubscriptionSourceError::Authorization)) => {
                self.close_claim(&claim, AiRunState::Failed, "subscription_authority_revoked")
                    .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Closed {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            Ok(Err(crate::AiSubscriptionSourceError::ResetRequired)) => {
                self.close_claim(
                    &claim,
                    AiRunState::RecoveryRequired,
                    "subscription_reset_required",
                )
                .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            Ok(Err(crate::AiSubscriptionSourceError::Unavailable)) => {
                self.release_claim(&claim).await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                    waiter_id: claim.waiter_id,
                });
            }
            Ok(Err(error)) if source_state_is_invalid(&error) => {
                self.close_claim(
                    &claim,
                    AiRunState::RecoveryRequired,
                    "subscription_source_state_invalid",
                )
                .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            Ok(Err(error)) => return Err(map_source(error)),
        };
        let waiter_remaining = opened
            .waiter
            .expires_at
            .saturating_sub(self.clock.now().unix_timestamp());
        let claim_remaining = claim
            .claim_expires_at
            .unix_timestamp()
            .saturating_sub(self.clock.now().unix_timestamp())
            .saturating_sub(1);
        let item_seconds = waiter_remaining.min(claim_remaining);
        if item_seconds <= 0 {
            drop(stream);
            if waiter_remaining <= 0 {
                self.queue_limit_outcome(&claim, &opened, "timeout", None, None)
                    .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Queued {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            self.release_claim(&claim).await?;
            return Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                waiter_id: claim.waiter_id,
            });
        }
        let next = tokio::time::timeout(
            std::time::Duration::from_secs(
                u64::try_from(item_seconds).map_err(|_| AiError::Conflict)?,
            ),
            stream.next(),
        )
        .await;
        let event = match next {
            Err(_) => {
                drop(stream);
                if self.clock.now().unix_timestamp() >= opened.waiter.expires_at {
                    self.queue_limit_outcome(&claim, &opened, "timeout", None, None)
                        .await?;
                    return Ok(AiSubscriptionWaitWorkerOutcome::Queued {
                        waiter_id: claim.waiter_id,
                        run_id: claim.run_id,
                    });
                }
                self.release_claim(&claim).await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                    waiter_id: claim.waiter_id,
                });
            }
            Ok(None) | Ok(Some(Err(crate::AiSubscriptionSourceError::Unavailable))) => {
                self.release_claim(&claim).await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                    waiter_id: claim.waiter_id,
                });
            }
            Ok(Some(Ok(AiReplayableSubscriptionSourceItem::ResetRequired)))
            | Ok(Some(Err(crate::AiSubscriptionSourceError::ResetRequired))) => {
                self.close_claim(
                    &claim,
                    AiRunState::RecoveryRequired,
                    "subscription_reset_required",
                )
                .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            Ok(Some(Err(crate::AiSubscriptionSourceError::Authorization))) => {
                self.close_claim(&claim, AiRunState::Failed, "subscription_authority_revoked")
                    .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Closed {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            Ok(Some(Err(error))) if source_state_is_invalid(&error) => {
                self.close_claim(
                    &claim,
                    AiRunState::RecoveryRequired,
                    "subscription_source_state_invalid",
                )
                .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            Ok(Some(Err(error))) => return Err(map_source(error)),
            Ok(Some(Ok(AiReplayableSubscriptionSourceItem::Event(event)))) => event,
        };
        drop(stream);
        let remaining = claim
            .claim_expires_at
            .unix_timestamp()
            .saturating_sub(self.clock.now().unix_timestamp());
        let post_event_seconds = remaining / 2;
        if post_event_seconds <= 0 {
            self.release_claim(&claim).await?;
            return Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                waiter_id: claim.waiter_id,
            });
        }
        let post_event = async {
            let principal = self
                .runtime
                .resolve_current_principal(&opened.principal_reference)
                .await?;
            self.ensure_fresh(&principal, &opened.principal_reference)?;
            let preauthorization = self
                .runtime
                .preauthorize_compiled_subscription(
                    &opened.principal_reference,
                    &opened.descriptor,
                    &opened.request,
                )
                .await?;
            self.ensure_fresh(preauthorization.principal(), &opened.principal_reference)?;
            let response = resolved
                .source
                .authorize_event(preauthorization.principal(), &opened.request, &event)
                .await;
            let response = match response {
                Ok(response) => response,
                Err(crate::AiSubscriptionSourceError::Authorization) => {
                    self.close_claim(&claim, AiRunState::Failed, "subscription_authority_revoked")
                        .await?;
                    return Ok(AiSubscriptionWaitWorkerOutcome::Closed {
                        waiter_id: claim.waiter_id,
                        run_id: claim.run_id,
                    });
                }
                Err(error) if source_state_is_invalid(&error) => {
                    self.close_claim(
                        &claim,
                        AiRunState::RecoveryRequired,
                        "subscription_source_state_invalid",
                    )
                    .await?;
                    return Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                        waiter_id: claim.waiter_id,
                        run_id: claim.run_id,
                    });
                }
                Err(error) => return Err(map_source(error)),
            };
            let validated = self.runtime.validate_compiled_subscription_event(
                &opened.descriptor,
                &opened.disclosure_schema,
                response,
                &preauthorization,
            )?;
            let model_output = validated.model_output();
            enforce_size(&model_output, self.limits.maximum_event_bytes)?;
            let matches = condition_matches(
                opened
                    .request
                    .contract
                    .semantic_operation()
                    .ok_or(AiError::Conflict)?
                    .field_name(),
                opened.condition.as_ref(),
                &validated.response().data,
            )?;
            let examined = opened
                .waiter
                .events_examined
                .checked_add(1)
                .ok_or(AiError::PersistenceFailed)?;
            if matches {
                self.queue_event_outcome(&claim, &opened, &event, validated)
                    .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Queued {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            if examined >= opened.waiter.maximum_events {
                self.queue_limit_outcome(
                    &claim,
                    &opened,
                    "event_limit",
                    Some(&event),
                    Some(&validated),
                )
                .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Queued {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            self.advance_cursor_and_release(&claim, &opened, &event)
                .await?;
            Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                waiter_id: claim.waiter_id,
            })
        };
        match tokio::time::timeout(
            std::time::Duration::from_secs(
                u64::try_from(post_event_seconds).map_err(|_| AiError::Conflict)?,
            ),
            post_event,
        )
        .await
        {
            Ok(Ok(outcome)) => Ok(outcome),
            Ok(Err(AiError::Forbidden | AiError::NotFound | AiError::ReauthorizationFailed)) => {
                self.close_claim(&claim, AiRunState::Failed, "subscription_authority_revoked")
                    .await?;
                Ok(AiSubscriptionWaitWorkerOutcome::Closed {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                })
            }
            Ok(Err(
                AiError::InvalidInput(_)
                | AiError::ToolExecutionFailed
                | AiError::PersistenceFailed,
            )) => {
                self.close_claim(
                    &claim,
                    AiRunState::RecoveryRequired,
                    "subscription_event_validation_failed",
                )
                .await?;
                Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                })
            }
            Ok(Err(error)) => Err(error),
            Err(_) => {
                self.close_claim(
                    &claim,
                    AiRunState::RecoveryRequired,
                    "subscription_claim_deadline_exceeded",
                )
                .await?;
                Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                })
            }
        }
    }

    async fn open_claim(&self, claim: &AiSubscriptionWaitClaim) -> Result<OpenedWait, AiError> {
        let waiter =
            AiSubscriptionWaiterRecord::find_by_id(self.custody_database(), &claim.waiter_id.0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let now = self.clock.now().unix_timestamp();
        if waiter.run_id != claim.run_id.0
            || waiter.state != "claimed"
            || waiter.claim_owner.as_deref() != Some(claim.worker_id.as_str())
            || waiter.claim_generation != claim.claim_generation
            || waiter.claim_expires_at != Some(claim.claim_expires_at.unix_timestamp())
            || waiter.claim_expires_at.is_none_or(|expires| expires <= now)
            || waiter.row_version != claim.row_version
        {
            return Err(AiError::Conflict);
        }
        let session = AiSessionRecord::find_by_id(self.custody_database(), &waiter.session_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let run = AiRunRecord::find_by_id(self.custody_database(), &waiter.run_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let call = AiToolCallRecord::find_by_id(self.custody_database(), &waiter.tool_call_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let source_checkpoint = AiRunCheckpointRecord::find_by_id(
            self.custody_database(),
            &waiter.source_checkpoint_id,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::NotFound)?;
        let parked_checkpoint = AiRunCheckpointRecord::find_by_id(
            self.custody_database(),
            &waiter.parked_checkpoint_id,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::NotFound)?;
        if run.session_id != waiter.session_id
            || run.state != AiRunState::WaitingSubscription.as_str()
            || run.attempt_id.is_some()
            || run.lease_owner.is_some()
            || run.latest_checkpoint_id != Some(waiter.parked_checkpoint_id)
            || call.run_id != run.id
            || call.state != "waiting_subscription"
            || call.id != waiter.tool_call_id
            || call.completed_at.is_some()
            || source_checkpoint.id != waiter.source_checkpoint_id
            || source_checkpoint.run_id != waiter.run_id
            || source_checkpoint.attempt_id != waiter.source_attempt_id
            || source_checkpoint.lease_generation != waiter.source_lease_generation
            || source_checkpoint.checkpoint_kind != "provider_turn_persisted"
            || source_checkpoint.checkpoint_hash != waiter.source_checkpoint_fingerprint
            || parked_checkpoint.id != waiter.parked_checkpoint_id
            || parked_checkpoint.run_id != waiter.run_id
            || parked_checkpoint.attempt_id != waiter.source_attempt_id
            || parked_checkpoint.lease_generation != waiter.source_lease_generation
            || parked_checkpoint.checkpoint_kind != "subscription_wait_parked"
            || parked_checkpoint.checkpoint_hash != waiter.parked_checkpoint_fingerprint
            || parked_checkpoint.protected_state.is_none()
        {
            return Err(AiError::Conflict);
        }
        let principal_reference: PrincipalReference =
            serde_json::from_value(waiter.principal_reference.clone())
                .map_err(|_| AiError::PersistenceFailed)?;
        if canonical_json_hash(&waiter.principal_reference)?
            != waiter.principal_reference_fingerprint
            || principal_reference.subject != waiter.owner_subject
        {
            return Err(AiError::Conflict);
        }
        let principal = self
            .runtime
            .resolve_current_principal(&principal_reference)
            .await?;
        self.ensure_fresh(&principal, &principal_reference)?;
        let scope = record_scope(&session);
        self.authorize_waiter_session(&principal, &session, &waiter, &scope)
            .await?;
        let policy = self.current_protection_policy(&principal, &scope).await?;
        let protected_request = waiter
            .protected_request
            .as_ref()
            .ok_or(AiError::PersistenceFailed)?;
        let request_value = self
            .open(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_waiters",
                    waiter.id,
                    "protected_request",
                    &scope,
                ),
                protected_request,
            )
            .await?;
        enforce_size(&request_value, self.limits.maximum_protected_request_bytes)?;
        let payload: ProtectedWaitRequest = serde_json::from_value(request_value.clone())
            .map_err(|_| AiError::PersistenceFailed)?;
        let cursor_value = self
            .open(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_waiters",
                    waiter.id,
                    "protected_cursor",
                    &scope,
                ),
                waiter
                    .protected_cursor
                    .as_ref()
                    .ok_or(AiError::PersistenceFailed)?,
            )
            .await?;
        let position: AiSubscriptionReplayPosition =
            serde_json::from_value(cursor_value).map_err(|_| AiError::PersistenceFailed)?;
        if !position.has_valid_fingerprint() || position.fingerprint() != waiter.cursor_fingerprint
        {
            return Err(AiError::Conflict);
        }
        let provider: ProtectedProviderResult =
            serde_json::from_value(payload.provider_result.clone())
                .map_err(|_| AiError::PersistenceFailed)?;
        let provider_tool = provider.tool_calls.first().ok_or(AiError::Conflict)?;
        if payload.format_version != 1
            || payload.scope != scope
            || payload.source_id != waiter.source_id
            || payload.source_registration_fingerprint != waiter.source_registration_fingerprint
            || payload.capability_fingerprint != waiter.capability_fingerprint
            || payload.plan_fingerprint != waiter.plan_fingerprint
            || payload.provider_turns == 0
            || payload.total_tool_calls == 0
            || !(1..=2).contains(&provider.format_version)
            || provider.session_id != waiter.session_id
            || provider.run_id != waiter.run_id
            || provider.attempt_id != waiter.source_attempt_id
            || provider.lease_generation != waiter.source_lease_generation
            || provider.tool_calls.len() != 1
            || !valid_provider_snapshot(&provider, &payload.pending_continuation)
            || provider.budget_reservation_id
                != call.budget_reservation_id.ok_or(AiError::Conflict)?
            || provider.provider_response_id != call.provider_response_id
            || provider.provider_kind.as_str()
                != call.provider_kind.as_deref().ok_or(AiError::Conflict)?
            || provider.provider_model != call.provider_model.as_deref().ok_or(AiError::Conflict)?
            || provider_tool.call_id != call.provider_call_id
            || provider_tool.tool_id != call.tool_id
            || provider_tool.tool_fingerprint != call.tool_fingerprint
            || canonical_json_hash(&provider_tool.arguments)? != call.argument_hash
            || canonical_json_hash(&payload.variables)? != waiter.variables_fingerprint
            || canonical_json_hash(
                &serde_json::to_value(&payload.condition)
                    .map_err(|_| AiError::PersistenceFailed)?,
            )? != waiter.condition_fingerprint
        {
            return Err(AiError::Conflict);
        }
        let tool_id = AiToolId::parse(provider_tool.tool_id.clone())?;
        let provider_definition = self
            .runtime
            .tool_catalog()
            .subscription_capability_model_definition(
                &tool_id,
                provider_tool.provider_name.clone(),
            )?;
        if provider_definition.provider_name != provider_tool.provider_name
            || provider_definition.fingerprint != provider_tool.tool_fingerprint
        {
            return Err(AiError::Conflict);
        }
        let compiled = self
            .runtime
            .tool_catalog()
            .compile_subscription_capability(
                &tool_id,
                &payload.capability_fingerprint,
                provider_tool.arguments.clone(),
            )?;
        let (
            descriptor,
            disclosure_schema,
            variables,
            condition,
            _timeout_seconds,
            maximum_events,
            capability_fingerprint,
            plan_fingerprint,
        ) = compiled.into_parts();
        if descriptor != payload.descriptor
            || disclosure_schema != payload.disclosure_schema
            || variables != payload.variables
            || condition != payload.condition
            || i64::from(maximum_events) != waiter.maximum_events
            || capability_fingerprint != waiter.capability_fingerprint
            || plan_fingerprint != waiter.plan_fingerprint
            || descriptor.fingerprint != waiter.compiled_descriptor_fingerprint
        {
            return Err(AiError::Conflict);
        }
        let contract = descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Conflict)?;
        let semantic = contract.semantic_operation().ok_or(AiError::Conflict)?;
        if contract.target_id.as_str() != waiter.target_id
            || contract.schema_fingerprint != waiter.target_schema_fingerprint
            || contract.operation_name != waiter.operation_name
            || contract.document_hash != waiter.operation_document_hash
            || contract.result_projection_fingerprint != waiter.result_projection_fingerprint
            || contract.disclosure_schema_fingerprint != waiter.disclosure_schema_fingerprint
            || semantic.catalog_fingerprint() != waiter.semantic_catalog_fingerprint
            || semantic.operation_fingerprint() != waiter.operation_fingerprint
        {
            return Err(AiError::Conflict);
        }
        let request = ToolGraphqlRequest {
            document: descriptor.document.clone(),
            operation_name: contract.operation_name.clone(),
            contract,
            variables,
            invocation: GraphqlInvocationContext {
                run_id: crate::AiRunId(waiter.run_id),
                tool_call_id: AiToolCallId(waiter.tool_call_id),
                scope: scope.clone(),
                correlation_id: payload.correlation_id.clone(),
                causation_id: provider.budget_reservation_id.to_string(),
                delegation_reference: None,
                idempotency_key: None,
            },
        };
        let preauthorization = self
            .runtime
            .preauthorize_compiled_subscription(&principal_reference, &descriptor, &request)
            .await?;
        self.ensure_fresh(preauthorization.principal(), &principal_reference)?;
        self.authorize_rules(
            preauthorization.principal(),
            &scope,
            &payload.rule_fingerprint,
            payload.rule_usage,
            &capability_fingerprint,
        )
        .await?;
        let source = self.sources.resolve_compiled(&descriptor)?;
        if source.descriptor.source_id() != waiter.source_id
            || source.descriptor.fingerprint() != waiter.source_registration_fingerprint
        {
            return Err(AiError::Conflict);
        }
        let route = AiToolResultEgressRoute::from_checkpoint_value(payload.result_egress_route)?;
        Ok(OpenedWait {
            waiter,
            principal_reference,
            descriptor,
            disclosure_schema,
            condition,
            request,
            route,
            continuation: payload.pending_continuation,
            replay_transfers: payload.replay_tool_transfers,
            provider_kind: provider.provider_kind.as_str().to_owned(),
            provider_model: provider.provider_model,
            budget_reservation_id: provider.budget_reservation_id,
            provider_call_id: provider_tool.call_id.clone(),
            tool_id: provider_tool.tool_id.clone(),
            rule_fingerprint: payload.rule_fingerprint,
            rule_usage: payload.rule_usage,
            provider_turns: payload.provider_turns,
            total_tool_calls: payload.total_tool_calls,
            position,
        })
    }
}
