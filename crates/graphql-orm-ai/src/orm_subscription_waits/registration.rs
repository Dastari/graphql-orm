use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use serde_json::json;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::service::OrmAiSubscriptionWaitService;
use super::support::{enforce_size, map_source, valid_fingerprint};
use super::types::{AiRegisteredSubscriptionWait, AiSubscriptionWaitRegistrationContext};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{
    canonical_second, coordinator_checkpoint_hash, exact_state, load_and_validate_active_lease,
    retry_transaction,
};
use crate::orm_support::{content_context, map_orm, map_transaction, record_scope};
use crate::orm_tools::{canonical_json_hash, provider_call_key};
use crate::persistence::{
    AiAuditEventRecord, AiRunAttemptOutcomeRecord, AiRunCheckpointRecord,
    AiRunCheckpointRecordWhereInput, AiRunRecord, AiRunStepRecord, AiSessionRecord,
    AiSubscriptionWaiterRecord, AiToolCallRecord, CreateAiAuditEventRecordInput,
    CreateAiRunAttemptOutcomeRecordInput, CreateAiRunCheckpointRecordInput,
    CreateAiRunStepRecordInput, CreateAiSubscriptionWaiterRecordInput, CreateAiToolCallRecordInput,
    UpdateAiRunRecordInput,
};
use crate::{
    AiError, AiProviderCallResult, AiRunLease, AiRunState, AiScope, AiSubscriptionWaiterId,
    AiToolCallId, AiToolOperationDomain, AiToolOperationKind, GraphqlInvocationContext,
    ToolGraphqlRequest, ToolMaturity, ai_scope_key,
};

impl OrmAiSubscriptionWaitService {
    /// Compiles, freshly authorizes and durably suspends one exact provider
    /// subscription-capability call.
    ///
    /// Exactly one subscription call must be present in the completed provider
    /// turn. The compiled document/variables/selection/condition are protected;
    /// only fixed hashes and logical IDs remain in safe columns. A semantic
    /// ReplayThenLive descriptor without a matching source registration fails
    /// closed.
    ///
    /// # Errors
    ///
    /// Returns an error for stale capability/source/schema/lease/rule/session
    /// bindings, denied current principal/access/tool/source authorization,
    /// unavailable protection, unsafe cursor capture or persistence conflict.
    pub async fn register_wait(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiSubscriptionWaitRegistrationContext,
    ) -> Result<AiRegisteredSubscriptionWait, AiError> {
        if lease.state() != AiRunState::Running
            || provider_result.session_id() != lease.session_id()
            || provider_result.run_id() != lease.run_id()
            || provider_result.attempt_id() != lease.attempt_id()
            || provider_result.lease_generation() != lease.lease_generation()
            || provider_result.tool_calls().len() != 1
            || context.rules.rules().target_scope() != &context.scope
            || context.rule_usage.validate(&context.rules).is_err()
        {
            return Err(AiError::Conflict);
        }
        context.result_egress_route.validate()?;
        let provider_call = &provider_result.tool_calls()[0];
        let compiled = self
            .runtime
            .tool_catalog()
            .compile_subscription_capability(
                provider_call.tool_id(),
                provider_call.tool_fingerprint(),
                provider_call.arguments().clone(),
            )?;
        let (
            descriptor,
            disclosure_schema,
            variables,
            condition,
            timeout_seconds,
            maximum_events,
            capability_fingerprint,
            plan_fingerprint,
        ) = compiled.into_parts();
        if descriptor.operation_kind != AiToolOperationKind::Subscription
            || descriptor.operation_domain != AiToolOperationDomain::Application
            || descriptor.maturity != ToolMaturity::ReadOnly
            || descriptor.id != *provider_call.tool_id()
            || capability_fingerprint != provider_call.tool_fingerprint()
            || !valid_fingerprint(&plan_fingerprint)
            || maximum_events == 0
            || timeout_seconds == 0
        {
            return Err(AiError::Forbidden);
        }
        let resolved_source = self.sources.resolve_compiled(&descriptor)?;
        let contract = descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Forbidden)?;
        let semantic = contract
            .semantic_operation()
            .cloned()
            .ok_or(AiError::Forbidden)?;
        let waiter_id = AiSubscriptionWaiterId::new();
        let tool_call_id = AiToolCallId::new();
        let request = ToolGraphqlRequest {
            document: descriptor.document.clone(),
            operation_name: contract.operation_name.clone(),
            contract: contract.clone(),
            variables: variables.clone(),
            invocation: GraphqlInvocationContext {
                run_id: lease.run_id(),
                tool_call_id,
                scope: context.scope.clone(),
                correlation_id: context.correlation_id.clone(),
                causation_id: provider_result.budget_reservation_id().0.to_string(),
                delegation_reference: None,
                idempotency_key: None,
            },
        };
        let preauthorization = self
            .runtime
            .preauthorize_compiled_subscription(lease.principal_reference(), &descriptor, &request)
            .await?;
        self.ensure_fresh(preauthorization.principal(), lease.principal_reference())?;
        let session = AiSessionRecord::find_by_id(self.custody_database(), &lease.session_id().0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        self.authorize_session(
            preauthorization.principal(),
            &session,
            lease,
            &context.scope,
        )
        .await?;
        self.authorize_rules(
            preauthorization.principal(),
            &context.scope,
            context.rules.rules().fingerprint(),
            context.rule_usage,
            &capability_fingerprint,
        )
        .await?;
        let protection_policy = self
            .current_protection_policy(preauthorization.principal(), &context.scope)
            .await?;
        let position = resolved_source
            .source
            .capture_position(preauthorization.principal(), &request)
            .await
            .map_err(map_source)?;
        if !position.has_valid_fingerprint() {
            return Err(AiError::PersistenceFailed);
        }
        let now = canonical_second(self.clock.now());
        let expires_at = now
            .checked_add(Duration::seconds(i64::from(timeout_seconds)))
            .ok_or(AiError::PersistenceFailed)?;
        let principal_reference = serde_json::to_value(lease.principal_reference())
            .map_err(|_| AiError::PersistenceFailed)?;
        let principal_reference_fingerprint = canonical_json_hash(&principal_reference)?;
        let variables_fingerprint = canonical_json_hash(&variables)?;
        let condition_value =
            serde_json::to_value(&condition).map_err(|_| AiError::PersistenceFailed)?;
        let condition_fingerprint = canonical_json_hash(&condition_value)?;
        let provider_result_value = provider_result.checkpoint_value();
        let continuation = provider_result.next_continuation()?;
        let protected_request_plaintext = json!({
            "formatVersion": 1,
            "descriptor": descriptor,
            "disclosureSchema": disclosure_schema,
            "variables": variables,
            "condition": condition,
            "scope": context.scope,
            "correlationId": context.correlation_id,
            "resultEgressRoute": context.result_egress_route.checkpoint_value(),
            "ruleFingerprint": context.rules.rules().fingerprint(),
            "ruleUsage": context.rule_usage,
            "providerTurns": context.provider_turns,
            "totalToolCalls": context.total_tool_calls,
            "providerResult": provider_result_value,
            "pendingContinuation": continuation,
            "replayToolTransfers": provider_result.replay_tool_transfers(),
            "sourceId": resolved_source.descriptor.source_id(),
            "sourceRegistrationFingerprint": resolved_source.descriptor.fingerprint(),
            "capabilityFingerprint": capability_fingerprint,
            "planFingerprint": plan_fingerprint,
        });
        enforce_size(
            &protected_request_plaintext,
            self.limits.maximum_protected_request_bytes,
        )?;
        let protected_request_fingerprint = canonical_json_hash(&protected_request_plaintext)?;
        let protected_request = self
            .protect(
                &protection_policy,
                content_context(
                    "graphql_orm_ai_subscription_waiters",
                    waiter_id.0,
                    "protected_request",
                    &record_scope(&session),
                ),
                protected_request_plaintext,
            )
            .await?;
        let protected_cursor = self
            .protect(
                &protection_policy,
                content_context(
                    "graphql_orm_ai_subscription_waiters",
                    waiter_id.0,
                    "protected_cursor",
                    &record_scope(&session),
                ),
                serde_json::to_value(&position).map_err(|_| AiError::PersistenceFailed)?,
            )
            .await?;
        let protected_arguments = self
            .protect(
                &protection_policy,
                content_context(
                    "graphql_orm_ai_tool_calls",
                    tool_call_id.0,
                    "protected_arguments",
                    &record_scope(&session),
                ),
                provider_call.arguments().clone(),
            )
            .await?;
        let source_checkpoint_id = lease.latest_checkpoint_id().ok_or(AiError::Conflict)?;
        let source_checkpoint =
            AiRunCheckpointRecord::find_by_id(self.custody_database(), &source_checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::Conflict)?;
        if source_checkpoint.run_id != lease.run_id().0
            || source_checkpoint.attempt_id != lease.attempt_id()
            || source_checkpoint.lease_generation != lease.lease_generation()
            || source_checkpoint.checkpoint_kind != "provider_turn_persisted"
            || source_checkpoint.provider_response_id
                != provider_result.provider_response_id().map(str::to_owned)
            || source_checkpoint.budget_reservation_id
                != Some(provider_result.budget_reservation_id().0)
            || !valid_fingerprint(&source_checkpoint.checkpoint_hash)
        {
            return Err(AiError::Conflict);
        }
        let parked_checkpoint_id = Uuid::new_v4();
        let parked_checkpoint_plaintext = json!({
            "formatVersion": 1,
            "kind": "subscription_wait_parked",
            "sourceCheckpointId": source_checkpoint.id,
            "sourceCheckpointFingerprint": source_checkpoint.checkpoint_hash,
            "waiterId": waiter_id.0,
            "toolCallId": tool_call_id.0,
            "protectedRequestFingerprint": protected_request_fingerprint,
            "cursorFingerprint": position.fingerprint(),
            "capabilityFingerprint": capability_fingerprint,
            "planFingerprint": plan_fingerprint,
        });
        let protected_parked_checkpoint = self
            .protect(
                &protection_policy,
                content_context(
                    "graphql_orm_ai_run_checkpoints",
                    parked_checkpoint_id,
                    "protected_state",
                    &record_scope(&session),
                ),
                parked_checkpoint_plaintext,
            )
            .await?;
        let parked_checkpoint_fingerprint = coordinator_checkpoint_hash(
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            parked_checkpoint_id,
            "subscription_wait_parked",
            provider_result.provider_kind().as_str(),
            provider_result.provider_model(),
            provider_result.provider_response_id(),
            provider_result.budget_reservation_id().0,
            &protected_parked_checkpoint,
        )?;

        let current = self
            .runtime
            .resolve_current_principal(lease.principal_reference())
            .await?;
        self.ensure_fresh(&current, lease.principal_reference())?;
        self.authorize_session(&current, &session, lease, &record_scope(&session))
            .await?;
        self.authorize_rules(
            &current,
            &record_scope(&session),
            context.rules.rules().fingerprint(),
            context.rule_usage,
            &capability_fingerprint,
        )
        .await?;
        let current_policy = self
            .current_protection_policy(&current, &record_scope(&session))
            .await?;
        if current_policy != protection_policy {
            return Err(AiError::ReauthorizationFailed);
        }
        let compiled_descriptor_fingerprint = descriptor.fingerprint.clone();
        let waiter_fingerprint = canonical_json_hash(&json!({
            "format": "graphql-orm-ai/subscription-waiter/v1",
            "id": waiter_id.0,
            "runId": lease.run_id().0,
            "sessionId": lease.session_id().0,
            "toolCallId": tool_call_id.0,
            "sourceAttemptId": lease.attempt_id(),
            "sourceLeaseGeneration": lease.lease_generation(),
            "sourceCheckpointId": source_checkpoint.id,
            "sourceCheckpointFingerprint": source_checkpoint.checkpoint_hash,
            "parkedCheckpointId": parked_checkpoint_id,
            "parkedCheckpointFingerprint": parked_checkpoint_fingerprint,
            "principalReferenceFingerprint": principal_reference_fingerprint,
            "scopeKey": ai_scope_key(&record_scope(&session)),
            "targetId": contract.target_id.as_str(),
            "sourceRegistrationFingerprint": resolved_source.descriptor.fingerprint(),
            "semanticCatalogFingerprint": semantic.catalog_fingerprint(),
            "operationFingerprint": semantic.operation_fingerprint(),
            "schemaFingerprint": contract.schema_fingerprint,
            "capabilityFingerprint": capability_fingerprint,
            "planFingerprint": plan_fingerprint,
            "compiledDescriptorFingerprint": compiled_descriptor_fingerprint,
            "variablesFingerprint": variables_fingerprint,
            "conditionFingerprint": condition_fingerprint,
            "cursorFingerprint": position.fingerprint(),
            "expiresAt": expires_at.unix_timestamp(),
            "maximumEvents": maximum_events,
        }))?;
        let prepared = PreparedWaitRegistration {
            waiter_id: waiter_id.0,
            tool_call_id: tool_call_id.0,
            source_id: resolved_source.descriptor.source_id().to_owned(),
            source_registration_fingerprint: resolved_source.descriptor.fingerprint().to_owned(),
            principal_reference,
            principal_reference_fingerprint,
            source_checkpoint_id: source_checkpoint.id,
            source_checkpoint_fingerprint: source_checkpoint.checkpoint_hash.clone(),
            parked_checkpoint_id,
            parked_checkpoint_fingerprint,
            protected_parked_checkpoint,
            scope: record_scope(&session),
            target_id: contract.target_id.as_str().to_owned(),
            semantic_catalog_fingerprint: semantic.catalog_fingerprint().to_owned(),
            operation_fingerprint: semantic.operation_fingerprint().to_owned(),
            target_schema_fingerprint: contract.schema_fingerprint,
            capability_fingerprint,
            plan_fingerprint,
            compiled_descriptor_fingerprint,
            operation_name: contract.operation_name,
            operation_document_hash: contract.document_hash,
            result_projection_fingerprint: contract.result_projection_fingerprint,
            disclosure_schema_fingerprint: contract.disclosure_schema_fingerprint,
            variables_fingerprint,
            condition_fingerprint,
            waiter_fingerprint: waiter_fingerprint.clone(),
            protected_request,
            cursor_fingerprint: position.fingerprint().to_owned(),
            protected_cursor,
            maximum_events: i64::from(maximum_events),
            expires_at: expires_at.unix_timestamp(),
            provider_call_key: provider_call_key(lease, provider_call.call_id()),
            provider_call_id: provider_call.call_id().to_owned(),
            provider_kind: provider_result.provider_kind().as_str().to_owned(),
            provider_model: provider_result.provider_model().to_owned(),
            provider_response_id: provider_result.provider_response_id().map(str::to_owned),
            budget_reservation_id: provider_result.budget_reservation_id().0,
            tool_id: provider_call.tool_id().as_str().to_owned(),
            tool_fingerprint: provider_call.tool_fingerprint().to_owned(),
            protected_arguments,
            argument_hash: canonical_json_hash(provider_call.arguments())?,
            correlation_id: request.invocation.correlation_id,
            causation_id: request.invocation.causation_id,
            authorization_policy_version: preauthorization.policy_version().to_owned(),
            authorization_state_digest: preauthorization.authorization_state_digest().to_owned(),
            provider_turn_index: i64::from(
                context
                    .provider_turns
                    .checked_sub(1)
                    .ok_or(AiError::Conflict)?,
            ),
            tool_step_index: i64::from(
                context
                    .provider_turns
                    .checked_sub(1)
                    .and_then(|turn| turn.checked_mul(64))
                    .ok_or(AiError::Conflict)?,
            ),
            expected_owner_principal_kind: session.owner_principal_kind,
            expected_owner_subject: session.owner_subject,
        };
        let parked_provider_session = if provider_result.provider_session_claim().is_some() {
            let service = self
                .provider_session_service
                .as_ref()
                .ok_or(AiError::RuntimeNotReady)?
                .clone();
            let identity = crate::AiProviderSessionWaitIdentity::subscription(waiter_id.0)?;
            let request = provider_result.provider_session_wait_park_request(
                lease,
                identity,
                source_checkpoint.id,
                source_checkpoint.checkpoint_hash.clone(),
            )?;
            let parked = match service.park_for_wait(lease, request.clone()).await {
                Ok(parked) => parked,
                Err(error) => {
                    let _ = service
                        .require_wait_handoff_cleanup(
                            &request,
                            "provider_session_subscription_park_failed",
                        )
                        .await;
                    return Err(error);
                }
            };
            Some((service, parked))
        } else {
            None
        };
        if let Err(error) = self.persist_registration(lease, prepared, now).await {
            if let Some((service, parked)) = &parked_provider_session {
                let _ = service
                    .require_parked_wait_cleanup(
                        parked,
                        "provider_session_subscription_registration_failed",
                    )
                    .await;
            }
            return Err(error);
        }
        if let Some((service, parked)) = parked_provider_session {
            // The durable waiter graph is authoritative after registration.
            // Confirmation is idempotent, and provider-session maintenance
            // converges an indeterminate response from the same graph. Never
            // return an ordinary registration error after the run lease was
            // released, because that could replay the provider tool request.
            let _ = service.confirm_parked_wait(&parked).await;
        }
        Ok(AiRegisteredSubscriptionWait {
            waiter_id,
            tool_call_id,
            run_id: lease.run_id(),
            expires_at,
            waiter_fingerprint,
        })
    }

    async fn persist_registration(
        &self,
        lease: &AiRunLease,
        registration: PreparedWaitRegistration,
        now: OffsetDateTime,
    ) -> Result<(), AiError> {
        let lease = lease.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let lease = lease.clone();
            let registration = registration.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let run = load_and_validate_active_lease(tx, &lease, now).await?;
                        if run.state != AiRunState::Running.as_str() {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let session = tx
                            .find_by_id::<AiSessionRecord>(&lease.session_id().0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if session.state != "active"
                            || session.deleted_at.is_some()
                            || session.owner_principal_kind
                                != registration.expected_owner_principal_kind
                            || session.owner_subject != registration.expected_owner_subject
                            || record_scope(&session) != registration.scope
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let checkpoint_id = run
                            .latest_checkpoint_id
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        let checkpoint = tx
                            .query::<AiRunCheckpointRecord>()
                            .filter(AiRunCheckpointRecordWhereInput {
                                id: Some(UuidFilter {
                                    eq: Some(checkpoint_id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(1)
                            .fetch_one()
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if checkpoint.id != registration.source_checkpoint_id
                            || checkpoint.checkpoint_hash
                                != registration.source_checkpoint_fingerprint
                            || checkpoint.run_id != run.id
                            || checkpoint.attempt_id != lease.attempt_id()
                            || checkpoint.lease_generation != lease.lease_generation()
                            || checkpoint.checkpoint_kind != "provider_turn_persisted"
                            || checkpoint.provider_response_id != registration.provider_response_id
                            || checkpoint.budget_reservation_id
                                != Some(registration.budget_reservation_id)
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let expected_parked_checkpoint_fingerprint = coordinator_checkpoint_hash(
                            lease.run_id(),
                            lease.attempt_id(),
                            lease.lease_generation(),
                            registration.parked_checkpoint_id,
                            "subscription_wait_parked",
                            &registration.provider_kind,
                            &registration.provider_model,
                            registration.provider_response_id.as_deref(),
                            registration.budget_reservation_id,
                            &registration.protected_parked_checkpoint,
                        )
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        if expected_parked_checkpoint_fingerprint
                            != registration.parked_checkpoint_fingerprint
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiRunRecord>(
                                &run.id,
                                run.row_version,
                                exact_state(AiRunState::Running.as_str()),
                                UpdateAiRunRecordInput {
                                    state: Some(
                                        AiRunState::WaitingSubscription.as_str().to_owned()
                                    ),
                                    attempt_id: Some(None),
                                    lease_owner: Some(None),
                                    lease_expires_at: Some(None),
                                    lease_heartbeat_at: Some(None),
                                    next_attempt_at: Some(None),
                                    latest_checkpoint_id: Some(Some(
                                        registration.parked_checkpoint_id,
                                    )),
                                    error_code: Some(Some(
                                        "subscription_wait_registered".to_owned()
                                    )),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        tx.insert::<AiRunCheckpointRecord>(CreateAiRunCheckpointRecordInput {
                            id: registration.parked_checkpoint_id,
                            run_id: run.id,
                            attempt_id: lease.attempt_id(),
                            lease_generation: lease.lease_generation(),
                            checkpoint_kind: "subscription_wait_parked".to_owned(),
                            provider_response_id: registration.provider_response_id.clone(),
                            budget_reservation_id: Some(registration.budget_reservation_id),
                            assistant_message_id: None,
                            protected_state: Some(registration.protected_parked_checkpoint),
                            checkpoint_hash: registration.parked_checkpoint_fingerprint.clone(),
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.insert::<AiRunStepRecord>(CreateAiRunStepRecordInput {
                            id: registration.tool_call_id,
                            run_id: run.id,
                            step_index: registration.tool_step_index,
                            step_kind: "subscription_wait".to_owned(),
                            state: "waiting_subscription".to_owned(),
                            lease_generation: lease.lease_generation(),
                            started_at: Some(now.unix_timestamp()),
                            finished_at: None,
                            error_code: None,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.insert::<AiToolCallRecord>(CreateAiToolCallRecordInput {
                            id: registration.tool_call_id,
                            run_id: run.id,
                            provider_call_key: registration.provider_call_key,
                            provider_call_id: registration.provider_call_id,
                            provider_kind: Some(registration.provider_kind),
                            provider_model: Some(registration.provider_model),
                            provider_response_id: registration.provider_response_id,
                            budget_reservation_id: Some(registration.budget_reservation_id),
                            provider_turn_index: registration.provider_turn_index,
                            tool_call_index: 0,
                            tool_id: registration.tool_id,
                            tool_fingerprint: registration.tool_fingerprint,
                            execution_provenance: None,
                            protected_arguments: Some(registration.protected_arguments),
                            argument_hash: registration.argument_hash,
                            protected_result: None,
                            protected_result_source: None,
                            payload_purged_at: None,
                            risk: "read_only".to_owned(),
                            authorization_code: Some("waiting_subscription".to_owned()),
                            authorization_policy_version: Some(
                                registration.authorization_policy_version,
                            ),
                            authorization_state_digest: Some(
                                registration.authorization_state_digest,
                            ),
                            disclosure_schema_fingerprint: Some(
                                registration.disclosure_schema_fingerprint.clone(),
                            ),
                            result_classification: None,
                            result_egress_decision_id: None,
                            result_egress_manifest_hash: None,
                            application_audit_ref: None,
                            approval_id: None,
                            idempotency_key: None,
                            correlation_id: Some(registration.correlation_id.clone()),
                            causation_id: Some(registration.causation_id),
                            delegation_reference: None,
                            lease_generation: lease.lease_generation(),
                            state: "waiting_subscription".to_owned(),
                            completed_at: None,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.insert::<AiSubscriptionWaiterRecord>(
                            CreateAiSubscriptionWaiterRecordInput {
                                id: registration.waiter_id,
                                run_id: run.id,
                                session_id: session.id,
                                tool_call_id: registration.tool_call_id,
                                source_attempt_id: lease.attempt_id(),
                                source_lease_generation: lease.lease_generation(),
                                source_checkpoint_id: registration.source_checkpoint_id,
                                source_checkpoint_fingerprint: registration
                                    .source_checkpoint_fingerprint,
                                parked_checkpoint_id: registration.parked_checkpoint_id,
                                parked_checkpoint_fingerprint: registration
                                    .parked_checkpoint_fingerprint,
                                owner_principal_kind: registration
                                    .expected_owner_principal_kind
                                    .clone(),
                                owner_subject: registration.expected_owner_subject.clone(),
                                principal_reference: registration.principal_reference,
                                principal_reference_fingerprint: registration
                                    .principal_reference_fingerprint,
                                scope_key: ai_scope_key(&registration.scope),
                                scope_kind: registration.scope.kind,
                                scope_id: registration.scope.id,
                                tenant_id: registration.scope.tenant_id,
                                target_id: registration.target_id,
                                source_id: registration.source_id,
                                source_registration_fingerprint: registration
                                    .source_registration_fingerprint,
                                semantic_catalog_fingerprint: registration
                                    .semantic_catalog_fingerprint,
                                operation_fingerprint: registration.operation_fingerprint,
                                target_schema_fingerprint: registration.target_schema_fingerprint,
                                capability_fingerprint: registration.capability_fingerprint,
                                plan_fingerprint: registration.plan_fingerprint,
                                compiled_descriptor_fingerprint: registration
                                    .compiled_descriptor_fingerprint,
                                operation_name: registration.operation_name,
                                operation_document_hash: registration.operation_document_hash,
                                result_projection_fingerprint: registration
                                    .result_projection_fingerprint,
                                disclosure_schema_fingerprint: registration
                                    .disclosure_schema_fingerprint,
                                variables_fingerprint: registration.variables_fingerprint,
                                condition_fingerprint: registration.condition_fingerprint,
                                waiter_fingerprint: registration.waiter_fingerprint,
                                protected_request: Some(registration.protected_request),
                                cursor_fingerprint: registration.cursor_fingerprint,
                                protected_cursor: Some(registration.protected_cursor),
                                events_examined: 0,
                                maximum_events: registration.maximum_events,
                                expires_at: registration.expires_at,
                                state: "waiting".to_owned(),
                                claim_owner: None,
                                claim_generation: 0,
                                claim_expires_at: None,
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.insert::<AiRunAttemptOutcomeRecord>(
                            CreateAiRunAttemptOutcomeRecordInput {
                                attempt_id: lease.attempt_id(),
                                run_id: run.id,
                                lease_generation: lease.lease_generation(),
                                worker_id: lease.worker_id().to_owned(),
                                final_state: AiRunState::WaitingSubscription.as_str().to_owned(),
                                outcome_code: "subscription_wait_registered".to_owned(),
                                provider_response_id: checkpoint.provider_response_id,
                                finished_at: now.unix_timestamp(),
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                            actor_principal_kind: registration.expected_owner_principal_kind,
                            actor_subject: registration.expected_owner_subject,
                            action: "ai.subscription_wait.register".to_owned(),
                            resource_kind: "ai_subscription_waiter".to_owned(),
                            resource_reference: registration.waiter_id.to_string(),
                            outcome: "waiting".to_owned(),
                            reason_code: "replay_then_live_registered".to_owned(),
                            correlation_id: registration.correlation_id,
                            causation_id: Some(registration.tool_call_id.to_string()),
                            policy_version: None,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        Ok(())
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}

#[derive(Clone)]
struct PreparedWaitRegistration {
    waiter_id: Uuid,
    tool_call_id: Uuid,
    source_id: String,
    source_registration_fingerprint: String,
    principal_reference: serde_json::Value,
    principal_reference_fingerprint: String,
    source_checkpoint_id: Uuid,
    source_checkpoint_fingerprint: String,
    parked_checkpoint_id: Uuid,
    parked_checkpoint_fingerprint: String,
    protected_parked_checkpoint: serde_json::Value,
    scope: AiScope,
    target_id: String,
    semantic_catalog_fingerprint: String,
    operation_fingerprint: String,
    target_schema_fingerprint: String,
    capability_fingerprint: String,
    plan_fingerprint: String,
    compiled_descriptor_fingerprint: String,
    operation_name: String,
    operation_document_hash: String,
    result_projection_fingerprint: String,
    disclosure_schema_fingerprint: String,
    variables_fingerprint: String,
    condition_fingerprint: String,
    waiter_fingerprint: String,
    protected_request: serde_json::Value,
    cursor_fingerprint: String,
    protected_cursor: serde_json::Value,
    maximum_events: i64,
    expires_at: i64,
    provider_call_key: String,
    provider_call_id: String,
    provider_kind: String,
    provider_model: String,
    provider_response_id: Option<String>,
    budget_reservation_id: Uuid,
    tool_id: String,
    tool_fingerprint: String,
    protected_arguments: serde_json::Value,
    argument_hash: String,
    correlation_id: String,
    causation_id: String,
    authorization_policy_version: String,
    authorization_state_digest: String,
    provider_turn_index: i64,
    tool_step_index: i64,
    expected_owner_principal_kind: String,
    expected_owner_subject: String,
}
