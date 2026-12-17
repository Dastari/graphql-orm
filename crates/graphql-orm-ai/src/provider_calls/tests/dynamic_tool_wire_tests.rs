//! Inline dynamic tool delivery, denial and rejection.

use super::*;

#[cfg(feature = "provider-grok-acp")]
#[tokio::test]
async fn grok_wire_dynamic_calls_complete_through_retained_executor() {
    assert_grok_wire_dynamic_calls(8, false, false).await;
}

#[cfg(feature = "provider-grok-acp")]
#[tokio::test]
async fn grok_last_tool_slot_returns_durable_limit_and_still_finishes() {
    assert_grok_wire_dynamic_calls(3, false, false).await;
}

#[cfg(feature = "provider-grok-acp")]
#[tokio::test]
async fn grok_stationary_end_turn_settles_persisted_tools_once_and_explains_partial_work() {
    assert_grok_wire_dynamic_calls(8, true, false).await;
}

#[cfg(feature = "provider-grok-acp")]
#[tokio::test]
async fn schema_invalid_dynamic_call_then_correction_completes_the_retained_executor() {
    assert_grok_wire_dynamic_calls(8, false, true).await;
}

#[cfg(feature = "provider-grok-acp")]
async fn assert_grok_wire_dynamic_calls(
    maximum_calls: usize,
    stationarity: bool,
    invalid_first: bool,
) {
    use crate::providers::{AiGrokAcpProvider, AiGrokAcpRegistration, ExecutorWireFactory};
    let seed = fixture(vec![]).await;
    let tools = tool_plan(&seed).request.tools;
    let registration = Arc::new(
        AiGrokAcpRegistration::new(
            "mock-profile".into(),
            "grok-4.7".into(),
            "a".repeat(64),
            "1.0.40".into(),
            "test-wire-only".into(),
            crate::ModelReasoningEffortProfile::new(
                "grok-4.7",
                [crate::ModelReasoningEffort::Low],
                crate::ModelReasoningEffort::Low,
            )
            .unwrap(),
            crate::ModelReasoningEffort::Low,
            "Use authorized tools".into(),
            tools,
            16384,
            2048,
            8,
        )
        .unwrap()
        .with_usage_model("grok-4.7-build".into())
        .unwrap()
        .with_retained_namespace("d".repeat(64))
        .unwrap(),
    );
    let provider = Arc::new(
        AiGrokAcpProvider::new(
            registration.clone(),
            Arc::new(ExecutorWireFactory {
                stationarity,
                invalid_first,
            }),
            2,
            std::time::Duration::from_secs(5),
        )
        .unwrap(),
    );
    let fixture = fixture_with_optional_provider(
        MockProvider::new(vec![]),
        Arc::new(AllowAccess),
        true,
        Some(provider),
    )
    .await;
    let session = AiSessionRecord::find_by_id(&fixture.database, &fixture.lease.session_id().0)
        .await
        .expect("session lookup should succeed")
        .expect("session should exist");
    let update = AiSessionRecord::compare_and_swap(
        &fixture.database,
        &session.id,
        session.row_version,
        AiSessionRecordWhereInput::default(),
        UpdateAiSessionRecordInput {
            message_head: Some(1),
            ..Default::default()
        },
    )
    .await
    .expect("session watermark update should succeed");
    assert!(matches!(update, ConditionalUpdateOutcome::Updated(_)));
    AiMessageRecord::insert(
        &fixture.database,
        CreateAiMessageRecordInput {
            id: fixture.lease.input_message_id(),
            session_id: fixture.lease.session_id().0,
            sequence: 1,
            message_role: "user".to_owned(),
            author_principal_kind: Some("user".to_owned()),
            author_subject: Some(fixture.principal.subject().to_owned()),
            client_message_id: Some(Uuid::new_v4()),
            content_hash: Some("c".repeat(64)),
            run_id: Some(fixture.lease.run_id().0),
            provider_kind: None,
            provider_model: None,
            protected_preview: None,
            block_count: 1,
            completion_state: "complete".to_owned(),
            finalized_at: Some(OffsetDateTime::now_utc().unix_timestamp()),
            content_purged_at: None,
        },
    )
    .await
    .expect("input message should insert");

    let sessions = Arc::new(
        OrmAiProviderSessionService::new(
            fixture.database.clone(),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(SystemClock),
            AiProviderSessionLimits::default(),
            Duration::minutes(5),
        )
        .unwrap(),
    );
    let mut base = tool_plan(&fixture);
    base.request.model = "grok-4.7".into();
    base.request.instructions.clear();
    base.request.reasoning_effort = crate::ModelReasoningEffort::Low;
    base.budget.provider_kind = ProviderKind::LocalHarness;
    base.budget.model = base.request.model.clone();
    base.budget.reasoning_effort = base.request.reasoning_effort;
    base.transfers[0].provider_kind = ProviderKind::LocalHarness.as_str().into();
    base.transfers[0].model = base.request.model.clone();
    base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
    let plan = AiProviderCallPlan::new_with_tools(
        ProviderKind::LocalHarness,
        base.request,
        base.budget,
        base.transfers,
        base.correlation_id,
        fixture.runtime.tool_catalog(),
        &static_read_policy(&fixture),
    )
    .unwrap();
    let descriptor = AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        registration.provider_profile_id(),
        registration.model(),
        registration.session_fingerprint(),
        registration.protocol_version(),
        "b".repeat(64),
    )
    .unwrap();
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8192, 65536)
            .unwrap()
            .with_maximum_tool_calls(maximum_calls)
            .unwrap(),
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let result = executor
        .execute_with_provider_session(
            Arc::new(Mutex::new(fixture.lease.clone())),
            plan,
            AiProviderSessionTurnPlan::new(descriptor, "d".repeat(64)).unwrap(),
            sessions,
            Some(Arc::new(PersistingDynamicToolExecution {
                service: automatic_mutation_service(&fixture, fixture.audit.clone()),
                scope: fixture.scope.clone(),
                calls: calls.clone(),
            })),
        )
        .await
        .expect("real Grok wire callbacks must complete the retained executor");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        if maximum_calls == 3 || invalid_first {
            2
        } else {
            3
        }
    );
    if maximum_calls == 3 {
        let last = result.interactive_tool_results().last().unwrap();
        let Some(ModelInputBlock::ToolResult { output, .. }) = last.model_input() else {
            panic!("limit response must reach provider")
        };
        assert_eq!(
            output,
            &crate::AiApplicationToolFailureEnvelope::new(
                crate::AiApplicationToolFailureCode::ToolCallLimitReached
            )
            .to_json()
        );
        assert_eq!(output["retryable"], false);
    }
    if stationarity {
        assert!(result.events().iter().any(|event| matches!(event, ProviderEvent::TextDelta { text } if text.contains("repeated-activity limit") && text.contains("incomplete"))));
    }
    if invalid_first {
        assert_eq!(
            result.interactive_tool_results()[0].model_input().unwrap(),
            &ModelInputBlock::ToolResult {
                call_id: result.tool_calls()[0].call_id().to_owned(),
                tool_id: result.tool_calls()[0].tool_id().as_str().to_owned(),
                output: crate::AiApplicationToolFailureEnvelope::new(
                    crate::AiApplicationToolFailureCode::InvalidArguments
                )
                .to_json()
            }
        );
    }
    assert_eq!(result.tool_calls().len(), 3);
    assert_eq!(result.interactive_tool_results.len(), 3);
    for (call, persisted) in result
        .tool_calls()
        .iter()
        .zip(result.interactive_tool_results())
    {
        assert_eq!(call.call_id(), persisted.provider_call_id());
        assert_eq!(call.tool_fingerprint(), registration.tools()[0].fingerprint);
        assert_eq!(
            call.arguments(),
            &if invalid_first && call.call_id() == result.tool_calls()[0].call_id() {
                json!({"recordId":false})
            } else {
                json!({"recordId":"54"})
            }
        );
    }
    assert_eq!(result.usage().input_tokens, 29390);
    assert_eq!(result.usage().output_tokens, 3000);
    assert_eq!(reservation_state(&fixture.database).await, "committed");
}

#[cfg(any(
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code"
))]
pub(super) struct PersistingDynamicToolExecution {
    pub(super) service: OrmAiApplicationToolCallService,
    pub(super) scope: AiScope,
    pub(super) calls: Arc<AtomicUsize>,
}

#[cfg(any(
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code"
))]
#[async_trait]
impl AiProviderDynamicToolExecution for PersistingDynamicToolExecution {
    async fn execute_dynamic_tool(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        index: usize,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.service
            .execute_read_only(
                lease,
                result,
                AiApplicationToolCallContext::new(
                    0,
                    index,
                    self.scope.clone(),
                    "dynamic-denial-test",
                    "provider-turn-1",
                )?,
                AiToolResultEgressRoute::new(
                    "mock-profile",
                    "local-mock",
                    AiDestinationTrust::Local,
                    "continue_authorized_tool_result",
                    "none",
                    "egress-v1",
                )?,
            )
            .await
    }
    async fn persist_dynamic_failure(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        index: usize,
        code: crate::AiApplicationToolFailureCode,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        self.service
            .persist_safe_read_failure(
                lease,
                result,
                AiApplicationToolCallContext::new(
                    0,
                    index,
                    self.scope.clone(),
                    "dynamic-limit-test",
                    "provider-turn-1",
                )?,
                AiToolResultEgressRoute::new(
                    "mock-profile",
                    "local-mock",
                    AiDestinationTrust::Local,
                    "continue_authorized_tool_result",
                    "none",
                    "egress-v1",
                )?,
                code,
            )
            .await
    }
}

#[cfg(any(
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code"
))]
struct CancelledAfterPersistence {
    inner: PersistingDynamicToolExecution,
    latest: Mutex<Option<AiRunLease>>,
}

#[cfg(any(
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code"
))]
#[async_trait]
impl AiProviderDynamicToolExecution for CancelledAfterPersistence {
    async fn execute_dynamic_tool(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        index: usize,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        let persisted = self
            .inner
            .execute_dynamic_tool(lease, result, index)
            .await?;
        *self.latest.lock().await = Some(persisted.lease().clone());
        Err(AiError::Conflict)
    }

    async fn failed_callback_lease(&self) -> Option<AiRunLease> {
        self.latest.lock().await.clone()
    }

    async fn persist_dynamic_failure(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        index: usize,
        code: crate::AiApplicationToolFailureCode,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        let persisted = self
            .inner
            .persist_dynamic_failure(lease, result, index, code)
            .await?;
        *self.latest.lock().await = Some(persisted.lease().clone());
        Err(AiError::Conflict)
    }
}

#[cfg(any(
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code"
))]
#[tokio::test]
async fn durably_denied_dynamic_result_keeps_current_lease_without_disclosure() {
    assert_denied_dynamic_result(8, false).await;
}

#[cfg(any(
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code"
))]
#[tokio::test]
async fn limit_response_audit_denial_never_executes_or_discloses() {
    assert_denied_dynamic_result(1, false).await;
}

#[cfg(any(
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code"
))]
#[tokio::test]
async fn native_post_persistence_cancellation_retains_current_fence_and_effect_evidence() {
    assert_denied_dynamic_result(8, true).await;
    assert_denied_dynamic_result(1, true).await;
}

#[cfg(any(
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code"
))]
async fn assert_denied_dynamic_result(maximum_tool_calls: usize, cancelled_after_persist: bool) {
    let fixture = fixture(vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("denied-response".into()),
        },
        ProviderEvent::Usage {
            input_tokens: 1,
            output_tokens: 1,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("denied-response".into()),
        },
    ])
    .await;
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
    );
    let result = executor
        .execute(&fixture.lease, tool_plan(&fixture))
        .await
        .unwrap();
    let call = ProviderDynamicToolCall::from_definition(
        "denied-response",
        "denied-call",
        &result.request_snapshot.tools[0],
        json!({"recordId":"54"}),
    )
    .unwrap();
    let lease = Arc::new(Mutex::new(fixture.lease.clone()));
    let executions = Arc::new(AtomicUsize::new(0));
    let inner = PersistingDynamicToolExecution {
        service: automatic_mutation_service(
            &fixture,
            if cancelled_after_persist {
                fixture.audit.clone()
            } else {
                Arc::new(FailAudit)
            },
        ),
        scope: fixture.scope.clone(),
        calls: executions.clone(),
    };
    let execution: Arc<dyn AiProviderDynamicToolExecution> = if cancelled_after_persist {
        Arc::new(CancelledAfterPersistence {
            inner,
            latest: Mutex::new(None),
        })
    } else {
        Arc::new(inner)
    };
    let responder = DynamicToolResponder {
        runtime: fixture.runtime.clone(),
        maximum_image_units: 0,
        allocated_image_units: Mutex::new(0),
        allocated_image_bytes: Mutex::new(0),
        disclosed_image_units: Mutex::new(0),
        lease: lease.clone(),
        execution,
        session_id: fixture.lease.session_id(),
        run_id: fixture.lease.run_id(),
        attempt_id: fixture.lease.attempt_id(),
        lease_generation: fixture.lease.lease_generation(),
        provider_kind: result.provider_kind.clone(),
        provider_model: result.provider_model.clone(),
        budget_reservation_id: result.budget_reservation_id,
        previous_response_id: None,
        previous_continuation_reference: None,
        request_snapshot: result.request_snapshot.clone(),
        model_inference_manifest: result.model_inference_manifest.clone(),
        maximum_tool_calls,
        allows_native_control: false,
        provider_session_claim: None,
        callbacks: Mutex::new(()),
        calls: Mutex::new(Vec::new()),
        results: Mutex::new(Vec::new()),
        schema_rejections: Mutex::new(BTreeSet::new()),
    };
    assert!(matches!(
        responder.respond(call.clone()).await,
        Err(ProviderError::Rejected)
    ));
    assert!(
        responder.results().await.is_empty(),
        "denied data must not enter provider results"
    );
    let calls = AiToolCallRecord::query(fixture.database.pool())
        .filter(AiToolCallRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(fixture.lease.run_id().0),
                ..Default::default()
            }),
            ..Default::default()
        })
        .limit(2)
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].state,
        if cancelled_after_persist {
            if maximum_tool_calls == 1 {
                "execution_failed"
            } else {
                "completed"
            }
        } else {
            "egress_audit_failed"
        }
    );
    assert!(calls[0].completed_at.is_some());
    assert!(calls[0].protected_result.is_some());
    assert_eq!(
        executions.load(Ordering::SeqCst),
        usize::from(maximum_tool_calls > 1)
    );
    assert!(matches!(
        responder.respond(call).await,
        Err(ProviderError::Rejected)
    ));
    assert_eq!(
        executions.load(Ordering::SeqCst),
        usize::from(maximum_tool_calls > 1),
        "denial must not replay execution"
    );
    fixture
        .run_service
        .finish(
            &lease.lock().await.clone(),
            crate::AiRunCompletion::new(
                AiRunState::RecoveryRequired,
                "provider_turn_uncertain",
                Some("provider_turn_uncertain".into()),
                None,
            )
            .unwrap(),
        )
        .await
        .expect("denied result must preserve the renewed fence for terminal recovery");
    let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.state, "recovery_required");
}

#[cfg(any(
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code"
))]
#[tokio::test]
async fn schema_invalid_dynamic_call_is_durably_rejected_without_execution() {
    assert_invalid_dynamic_result(false).await;
}

#[cfg(any(
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code"
))]
#[tokio::test]
async fn schema_invalid_dynamic_call_audit_failure_preserves_fence_and_denies_egress() {
    assert_invalid_dynamic_result(true).await;
}

#[cfg(any(
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code"
))]
async fn assert_invalid_dynamic_result(audit_denied: bool) {
    let fixture = fixture(vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("denied-response".into()),
        },
        ProviderEvent::Usage {
            input_tokens: 1,
            output_tokens: 1,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("denied-response".into()),
        },
    ])
    .await;
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
    );
    let result = executor
        .execute(&fixture.lease, tool_plan(&fixture))
        .await
        .unwrap();
    let call = crate::ProviderInvalidDynamicToolCall::from_definition(
        "denied-response",
        "denied-call",
        &result.request_snapshot.tools[0],
        json!({"recordId":false}),
    )
    .unwrap();
    let lease = Arc::new(Mutex::new(fixture.lease.clone()));
    let executions = Arc::new(AtomicUsize::new(0));
    let responder = DynamicToolResponder {
        runtime: fixture.runtime.clone(),
        maximum_image_units: 0,
        allocated_image_units: Mutex::new(0),
        allocated_image_bytes: Mutex::new(0),
        disclosed_image_units: Mutex::new(0),
        lease: lease.clone(),
        execution: Arc::new(PersistingDynamicToolExecution {
            service: automatic_mutation_service(
                &fixture,
                if audit_denied {
                    Arc::new(FailAudit)
                } else {
                    fixture.audit.clone()
                },
            ),
            scope: fixture.scope.clone(),
            calls: executions.clone(),
        }),
        session_id: fixture.lease.session_id(),
        run_id: fixture.lease.run_id(),
        attempt_id: fixture.lease.attempt_id(),
        lease_generation: fixture.lease.lease_generation(),
        provider_kind: result.provider_kind.clone(),
        provider_model: result.provider_model.clone(),
        budget_reservation_id: result.budget_reservation_id,
        previous_response_id: None,
        previous_continuation_reference: None,
        request_snapshot: result.request_snapshot.clone(),
        model_inference_manifest: result.model_inference_manifest.clone(),
        maximum_tool_calls: 8,
        allows_native_control: false,
        provider_session_claim: None,
        callbacks: Mutex::new(()),
        calls: Mutex::new(Vec::new()),
        results: Mutex::new(Vec::new()),
        schema_rejections: Mutex::new(BTreeSet::new()),
    };
    let rejected = responder.reject_invalid_arguments(call.clone()).await;
    if audit_denied {
        assert!(matches!(rejected, Err(ProviderError::Rejected)));
        assert!(responder.results().await.is_empty());
    } else {
        let response = rejected.expect("a schema error must return a durable correction");
        assert_eq!(
            response.output(),
            &crate::AiApplicationToolFailureEnvelope::new(
                crate::AiApplicationToolFailureCode::InvalidArguments
            )
            .to_json()
        );
        assert_eq!(responder.results().await.len(), 1);
    }
    let calls = AiToolCallRecord::query(fixture.database.pool())
        .filter(AiToolCallRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(fixture.lease.run_id().0),
                ..Default::default()
            }),
            ..Default::default()
        })
        .limit(2)
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].state,
        if audit_denied {
            "egress_audit_failed"
        } else {
            "execution_failed"
        }
    );
    assert!(calls[0].completed_at.is_some());
    assert!(calls[0].protected_result.is_some());
    assert_eq!(
        executions.load(Ordering::SeqCst),
        0,
        "invalid calls must never execute"
    );
    assert!(matches!(
        responder.reject_invalid_arguments(call).await,
        Err(ProviderError::Rejected)
    ));
    assert_eq!(
        executions.load(Ordering::SeqCst),
        0,
        "duplicates must not execute"
    );
    fixture
        .run_service
        .finish(
            &lease.lock().await.clone(),
            crate::AiRunCompletion::new(
                AiRunState::RecoveryRequired,
                "provider_turn_uncertain",
                Some("provider_turn_uncertain".into()),
                None,
            )
            .unwrap(),
        )
        .await
        .expect("denied result must preserve the renewed fence for terminal recovery");
    let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.state, "recovery_required");
}

#[cfg(feature = "provider-claude-code")]
#[tokio::test]
async fn claude_code_wire_dynamic_calls_complete_through_executor_with_usage_attribution() {
    assert_claude_code_wire_dynamic_calls(8, false, true, 3).await;
}

#[cfg(feature = "provider-claude-code")]
#[tokio::test]
async fn claude_code_last_tool_slot_returns_durable_limit_and_still_finishes() {
    assert_claude_code_wire_dynamic_calls(3, false, false, 3).await;
}

#[cfg(feature = "provider-claude-code")]
#[tokio::test]
async fn claude_code_schema_invalid_dynamic_call_then_correction_completes() {
    assert_claude_code_wire_dynamic_calls(8, true, false, 3).await;
}

#[cfg(feature = "provider-claude-code")]
async fn assert_claude_code_wire_dynamic_calls(
    maximum_calls: usize,
    invalid_first: bool,
    over_estimate_usage: bool,
    multi_call_count: usize,
) {
    use crate::providers::{
        AiClaudeCodeLaunchProfile, AiClaudeCodeProvider, AiClaudeCodeRegistration,
        AiClaudeCodeSupportedVersions, ClaudeExecutorWireFactory,
    };
    let seed = fixture(vec![]).await;
    let tools = tool_plan(&seed).request.tools;
    let registration = Arc::new(
        AiClaudeCodeRegistration::new(
            "mock-profile".into(),
            "claude-sonnet-4-6".into(),
            "/opt/claude/.local/share/claude/versions/2.1.351".into(),
            "a".repeat(64),
            "2.1.351".into(),
            "test-wire-only".into(),
            crate::ModelReasoningEffortProfile::new(
                "claude-sonnet-4-6",
                [crate::ModelReasoningEffort::Low],
                crate::ModelReasoningEffort::Low,
            )
            .unwrap(),
            crate::ModelReasoningEffort::Low,
            "Use authorized tools".into(),
            tools,
            AiClaudeCodeLaunchProfile::broker_only_v1(),
            16_384,
            2_048,
            8,
        )
        .unwrap()
        .with_supported_versions(AiClaudeCodeSupportedVersions::exact(["2.1.351"]).unwrap())
        .unwrap()
        .with_provider_instance_id(crate::AiHarnessInstanceId::new("claude-svc-01").unwrap()),
    );
    let factory = Arc::new(ClaudeExecutorWireFactory {
        invalid_first,
        over_estimate_usage,
        multi_call_count,
        killed: Arc::new(AtomicUsize::new(0)),
    });
    let provider = Arc::new(
        AiClaudeCodeProvider::new(
            registration.clone(),
            factory,
            2,
            std::time::Duration::from_secs(5),
        )
        .unwrap(),
    );
    let fixture = fixture_with_optional_provider(
        MockProvider::new(vec![]),
        Arc::new(AllowAccess),
        true,
        Some(provider),
    )
    .await;

    let mut base = tool_plan(&fixture);
    base.request.model = "claude-sonnet-4-6".into();
    base.request.instructions.clear();
    base.request.reasoning_effort = crate::ModelReasoningEffort::Low;
    base.budget.provider_kind = ProviderKind::LocalHarness;
    base.budget.model = base.request.model.clone();
    base.budget.reasoning_effort = base.request.reasoning_effort;
    base.transfers[0].provider_kind = ProviderKind::LocalHarness.as_str().into();
    base.transfers[0].model = base.request.model.clone();
    base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
    let plan = AiProviderCallPlan::new_with_tools(
        ProviderKind::LocalHarness,
        base.request,
        base.budget,
        base.transfers,
        base.correlation_id,
        fixture.runtime.tool_catalog(),
        &static_read_policy(&fixture),
    )
    .unwrap();
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8192, 65536)
            .unwrap()
            .with_maximum_tool_calls(maximum_calls)
            .unwrap(),
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let result = executor
        .execute_with_dynamic_tools(
            Arc::new(Mutex::new(fixture.lease.clone())),
            plan,
            Arc::new(PersistingDynamicToolExecution {
                service: automatic_mutation_service(&fixture, fixture.audit.clone()),
                scope: fixture.scope.clone(),
                calls: calls.clone(),
            }),
        )
        .await
        .expect("Claude Code wire callbacks must complete through run-scoped executor");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        if maximum_calls == 3 || invalid_first {
            2
        } else {
            3
        }
    );
    if maximum_calls == 3 {
        let last = result.interactive_tool_results().last().unwrap();
        let Some(ModelInputBlock::ToolResult { output, .. }) = last.model_input() else {
            panic!("limit response must reach provider")
        };
        assert_eq!(
            output,
            &crate::AiApplicationToolFailureEnvelope::new(
                crate::AiApplicationToolFailureCode::ToolCallLimitReached
            )
            .to_json()
        );
        assert_eq!(output["retryable"], false);
    }
    if invalid_first {
        assert_eq!(
            result.interactive_tool_results()[0].model_input().unwrap(),
            &ModelInputBlock::ToolResult {
                call_id: result.tool_calls()[0].call_id().to_owned(),
                tool_id: result.tool_calls()[0].tool_id().as_str().to_owned(),
                output: crate::AiApplicationToolFailureEnvelope::new(
                    crate::AiApplicationToolFailureCode::InvalidArguments
                )
                .to_json()
            }
        );
    }
    assert_eq!(result.tool_calls().len(), 3);
    assert_eq!(result.interactive_tool_results().len(), 3);
    if over_estimate_usage {
        // Over-estimate usage turn commits in full (29,390 input / 3,000 output).
        assert_eq!(result.usage().input_tokens, 29_390);
        assert_eq!(result.usage().output_tokens, 3_000);
        assert_eq!(result.cached_input_tokens, 6_000);
    } else {
        assert_eq!(result.usage().input_tokens, 670);
        assert_eq!(result.usage().output_tokens, 60);
        assert_eq!(result.cached_input_tokens, 400);
    }
    assert_eq!(reservation_state(&fixture.database).await, "committed");

    // Verify D3(a) additive usage-details channel recorded cache_write,
    // harness_kind = claude_code, and provider_instance_id into AiUsageEntryRecord.
    let entries = AiUsageEntryRecord::query(fixture.database.pool())
        .filter(AiUsageEntryRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(fixture.lease.run_id().0),
                ..Default::default()
            }),
            ..Default::default()
        })
        .limit(4)
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    assert_eq!(
        entry.cache_write_input_tokens,
        if over_estimate_usage { 3_390 } else { 150 }
    );
    assert_eq!(entry.reasoning_output_tokens, 0);
    assert_eq!(entry.harness_kind.as_deref(), Some("claude_code"));
    assert_eq!(entry.provider_instance_id.as_deref(), Some("claude-svc-01"));
}

#[cfg(feature = "provider-claude-code")]
#[tokio::test]
async fn claude_code_pre_dispatch_refusal_releases_budget_unused() {
    use crate::providers::{
        AiClaudeCodeLaunchProfile, AiClaudeCodeProvider, AiClaudeCodeRegistration,
        AiClaudeCodeSupportedVersions, ClaudeReferenceWireFactory,
    };
    let registration = Arc::new(
        AiClaudeCodeRegistration::new(
            "mock-profile".into(),
            "claude-sonnet-4-6".into(),
            "/opt/claude/.local/share/claude/versions/2.1.351".into(),
            "a".repeat(64),
            "2.1.351".into(),
            "test-wire-only".into(),
            crate::ModelReasoningEffortProfile::new(
                "claude-sonnet-4-6",
                [crate::ModelReasoningEffort::Low],
                crate::ModelReasoningEffort::Low,
            )
            .unwrap(),
            crate::ModelReasoningEffort::Low,
            "Use authorized tools".into(),
            vec![],
            AiClaudeCodeLaunchProfile::broker_only_v1(),
            16_384,
            2_048,
            8,
        )
        .unwrap()
        .with_supported_versions(AiClaudeCodeSupportedVersions::exact(["2.1.351"]).unwrap())
        .unwrap(),
    );
    // Unadmitted factory (default admits() == false) -> RejectedBeforeDispatch -> budget released.
    let factory = Arc::new(ClaudeReferenceWireFactory::default());
    let provider = Arc::new(
        AiClaudeCodeProvider::new(
            registration,
            factory.clone(),
            2,
            std::time::Duration::from_secs(5),
        )
        .unwrap(),
    );
    let fixture = fixture_with_optional_provider(
        MockProvider::new(vec![]),
        Arc::new(AllowAccess),
        true,
        Some(provider),
    )
    .await;
    let mut plan = plan(&fixture);
    plan.provider_kind = ProviderKind::LocalHarness;
    plan.request.model = "claude-sonnet-4-6".into();
    plan.request.instructions.clear();
    plan.request.reasoning_effort = crate::ModelReasoningEffort::Low;
    plan.budget.provider_kind = ProviderKind::LocalHarness;
    plan.budget.model = plan.request.model.clone();
    plan.budget.reasoning_effort = plan.request.reasoning_effort;
    plan.transfers[0].provider_kind = ProviderKind::LocalHarness.as_str().into();
    plan.transfers[0].model = plan.request.model.clone();
    plan.transfers[0].estimated_bytes = plan.request.conservative_egress_bytes();

    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
    );
    let err = executor
        .execute(&fixture.lease, plan)
        .await
        .expect_err("unadmitted factory must fail pre-dispatch");
    assert!(matches!(err, AiError::PreTransportProviderFailed));
    assert_eq!(factory.launches.load(Ordering::SeqCst), 0);
    assert_eq!(reservation_state(&fixture.database).await, "released");
}

#[cfg(feature = "provider-claude-code")]
#[tokio::test]
async fn claude_code_missing_turn_usage_details_wrapper_stays_uncertain_without_usage_row() {
    use crate::providers::{
        AiClaudeCodeLaunchProfile, AiClaudeCodeLaunchedProcess, AiClaudeCodeProcessFactory,
        AiClaudeCodeProvider, AiClaudeCodeRegistration, AiClaudeCodeRunProcess,
        AiClaudeCodeSupportedVersions, AiClaudeCodeVersionObservation, AiClaudeCodeWireProcess,
    };

    /// Forwarding wrapper that delegates `initialize`, `prompt`, `interrupt`, and
    /// `dispatch_started` to the real wire process, but omits `take_turn_usage`
    /// (inheriting the default `None`).
    struct MissingDetailsWrapper(Arc<AiClaudeCodeWireProcess>);

    #[async_trait]
    impl AiClaudeCodeRunProcess for MissingDetailsWrapper {
        async fn initialize(&self) -> Result<(), ProviderError> {
            self.0.initialize().await
        }
        async fn prompt(
            &self,
            input: Vec<String>,
            responder: Option<Arc<dyn ProviderDynamicToolResponder>>,
        ) -> Result<ProviderEventStream, ProviderError> {
            self.0.prompt(input, responder).await
        }
        async fn interrupt(&self) -> Result<(), ProviderError> {
            self.0.interrupt().await
        }
        fn dispatch_started(&self) -> bool {
            self.0.dispatch_started()
        }
        // Deliberately omit `take_turn_usage` -> returns None!
    }

    struct WrapperFactory;
    #[async_trait]
    impl AiClaudeCodeProcessFactory for WrapperFactory {
        fn admits(&self, _: &AiClaudeCodeRegistration) -> bool {
            true
        }
        fn version_observation(
            &self,
            reg: &AiClaudeCodeRegistration,
        ) -> AiClaudeCodeVersionObservation {
            AiClaudeCodeVersionObservation::from_version_output(
                format!("{} (Claude Code)\n", reg.executable_version()).as_bytes(),
                true,
                reg.executable_sha256(),
            )
        }
        async fn launch(
            &self,
            registration: Arc<AiClaudeCodeRegistration>,
        ) -> Result<AiClaudeCodeLaunchedProcess, ProviderError> {
            let transport = Arc::new(crate::providers::FakeClaudeTransport::new(
                registration.clone(),
                false,
                false,
                1,
            ));
            let wire = Arc::new(AiClaudeCodeWireProcess::new(registration, transport)?);
            Ok(AiClaudeCodeLaunchedProcess::new(
                Arc::new(MissingDetailsWrapper(wire)),
                || {},
            ))
        }
    }

    let registration = Arc::new(
        AiClaudeCodeRegistration::new(
            "mock-profile".into(),
            "claude-sonnet-4-6".into(),
            "/opt/claude/.local/share/claude/versions/2.1.351".into(),
            "a".repeat(64),
            "2.1.351".into(),
            "test-wire-only".into(),
            crate::ModelReasoningEffortProfile::new(
                "claude-sonnet-4-6",
                [crate::ModelReasoningEffort::Low],
                crate::ModelReasoningEffort::Low,
            )
            .unwrap(),
            crate::ModelReasoningEffort::Low,
            "Use authorized tools".into(),
            vec![],
            AiClaudeCodeLaunchProfile::broker_only_v1(),
            16_384,
            2_048,
            8,
        )
        .unwrap()
        .with_supported_versions(AiClaudeCodeSupportedVersions::exact(["2.1.351"]).unwrap())
        .unwrap(),
    );
    let provider = Arc::new(
        AiClaudeCodeProvider::new(
            registration,
            Arc::new(WrapperFactory),
            2,
            std::time::Duration::from_secs(5),
        )
        .unwrap(),
    );
    let fixture = fixture_with_optional_provider(
        MockProvider::new(vec![]),
        Arc::new(AllowAccess),
        true,
        Some(provider),
    )
    .await;
    let mut plan = plan(&fixture);
    plan.provider_kind = ProviderKind::LocalHarness;
    plan.request.model = "claude-sonnet-4-6".into();
    plan.request.instructions.clear();
    plan.request.reasoning_effort = crate::ModelReasoningEffort::Low;
    plan.budget.provider_kind = ProviderKind::LocalHarness;
    plan.budget.model = plan.request.model.clone();
    plan.budget.reasoning_effort = plan.request.reasoning_effort;
    plan.transfers[0].provider_kind = ProviderKind::LocalHarness.as_str().into();
    plan.transfers[0].model = plan.request.model.clone();
    plan.transfers[0].estimated_bytes = plan.request.conservative_egress_bytes();

    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
    );
    let err = executor
        .execute(&fixture.lease, plan)
        .await
        .expect_err("missing authoritative turn usage details must fail closed");
    assert!(matches!(err, AiError::ProviderUsageIncomplete));
    assert_eq!(reservation_state(&fixture.database).await, "uncertain");
    let entries = AiUsageEntryRecord::query(fixture.database.pool())
        .filter(AiUsageEntryRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(fixture.lease.run_id().0),
                ..Default::default()
            }),
            ..Default::default()
        })
        .limit(4)
        .fetch_all()
        .await
        .unwrap();
    assert!(
        entries.is_empty(),
        "no usage row may be committed when authoritative turn usage details are missing"
    );
}

#[cfg(feature = "provider-claude-code")]
#[tokio::test]
async fn claude_code_interrupt_after_response_started_fences_buffered_result_through_executor() {
    use tokio::sync::Notify;

    use crate::providers::{
        AiClaudeCodeLaunchProfile, AiClaudeCodeLaunchedProcess, AiClaudeCodeProcessFactory,
        AiClaudeCodeProvider, AiClaudeCodeRegistration, AiClaudeCodeRunProcess,
        AiClaudeCodeSupportedVersions, AiClaudeCodeVersionObservation, AiClaudeCodeWireProcess,
    };

    /// Wraps a wire stream to pause right after `ResponseStarted` while the
    /// remaining valid frames (`TextDelta`, `Usage`, `ResponseCompleted`) are
    /// already buffered, letting the test invoke `interrupt_run` before polling
    /// resumes.
    struct GatedAfterStartProcess {
        inner: Arc<AiClaudeCodeWireProcess>,
        started_tx: Arc<Notify>,
        resume_rx: Arc<Notify>,
    }

    #[async_trait]
    impl AiClaudeCodeRunProcess for GatedAfterStartProcess {
        async fn initialize(&self) -> Result<(), ProviderError> {
            self.inner.initialize().await
        }
        async fn prompt(
            &self,
            input: Vec<String>,
            responder: Option<Arc<dyn ProviderDynamicToolResponder>>,
        ) -> Result<ProviderEventStream, ProviderError> {
            let mut inner = self.inner.prompt(input, responder).await?;
            let started_tx = self.started_tx.clone();
            let resume_rx = self.resume_rx.clone();
            Ok(Box::pin(async_stream::try_stream! {
                let mut paused = false;
                while let Some(item) = futures::StreamExt::next(&mut inner).await {
                    let event = item?;
                    let is_started = matches!(event, ProviderEvent::ResponseStarted { .. });
                    yield event;
                    if is_started && !paused {
                        paused = true;
                        started_tx.notify_one();
                        resume_rx.notified().await;
                    }
                }
            }))
        }
        async fn interrupt(&self) -> Result<(), ProviderError> {
            self.inner.interrupt().await
        }
        fn dispatch_started(&self) -> bool {
            self.inner.dispatch_started()
        }
        fn take_turn_usage(&self) -> Option<crate::providers::AiClaudeCodeUsage> {
            self.inner.take_turn_usage()
        }
    }

    struct GatedInterruptFactory {
        started_tx: Arc<Notify>,
        resume_rx: Arc<Notify>,
        killed: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl AiClaudeCodeProcessFactory for GatedInterruptFactory {
        fn admits(&self, _: &AiClaudeCodeRegistration) -> bool {
            true
        }
        fn version_observation(
            &self,
            reg: &AiClaudeCodeRegistration,
        ) -> AiClaudeCodeVersionObservation {
            AiClaudeCodeVersionObservation::from_version_output(
                format!("{} (Claude Code)\n", reg.executable_version()).as_bytes(),
                true,
                reg.executable_sha256(),
            )
        }
        async fn launch(
            &self,
            registration: Arc<AiClaudeCodeRegistration>,
        ) -> Result<AiClaudeCodeLaunchedProcess, ProviderError> {
            let transport = Arc::new(crate::providers::FakeClaudeTransport::new(
                registration.clone(),
                false,
                false,
                1,
            ));
            let wire = Arc::new(AiClaudeCodeWireProcess::new(registration, transport)?);
            let killed = self.killed.clone();
            Ok(AiClaudeCodeLaunchedProcess::new(
                Arc::new(GatedAfterStartProcess {
                    inner: wire,
                    started_tx: self.started_tx.clone(),
                    resume_rx: self.resume_rx.clone(),
                }),
                move || {
                    killed.fetch_add(1, Ordering::SeqCst);
                },
            ))
        }
    }

    let started_tx = Arc::new(Notify::new());
    let resume_rx = Arc::new(Notify::new());
    let killed = Arc::new(AtomicUsize::new(0));
    let registration = Arc::new(
        AiClaudeCodeRegistration::new(
            "mock-profile".into(),
            "claude-sonnet-4-6".into(),
            "/opt/claude/.local/share/claude/versions/2.1.351".into(),
            "a".repeat(64),
            "2.1.351".into(),
            "test-wire-only".into(),
            crate::ModelReasoningEffortProfile::new(
                "claude-sonnet-4-6",
                [crate::ModelReasoningEffort::Low],
                crate::ModelReasoningEffort::Low,
            )
            .unwrap(),
            crate::ModelReasoningEffort::Low,
            "Use authorized tools".into(),
            vec![],
            AiClaudeCodeLaunchProfile::broker_only_v1(),
            16_384,
            2_048,
            8,
        )
        .unwrap()
        .with_supported_versions(AiClaudeCodeSupportedVersions::exact(["2.1.351"]).unwrap())
        .unwrap(),
    );
    let provider = Arc::new(
        AiClaudeCodeProvider::new(
            registration,
            Arc::new(GatedInterruptFactory {
                started_tx: started_tx.clone(),
                resume_rx: resume_rx.clone(),
                killed: killed.clone(),
            }),
            2,
            std::time::Duration::from_secs(5),
        )
        .unwrap(),
    );
    let fixture = fixture_with_optional_provider(
        MockProvider::new(vec![]),
        Arc::new(AllowAccess),
        true,
        Some(provider),
    )
    .await;
    let mut plan = plan(&fixture);
    plan.provider_kind = ProviderKind::LocalHarness;
    plan.request.model = "claude-sonnet-4-6".into();
    plan.request.instructions.clear();
    plan.request.reasoning_effort = crate::ModelReasoningEffort::Low;
    plan.budget.provider_kind = ProviderKind::LocalHarness;
    plan.budget.model = plan.request.model.clone();
    plan.budget.reasoning_effort = plan.request.reasoning_effort;
    plan.transfers[0].provider_kind = ProviderKind::LocalHarness.as_str().into();
    plan.transfers[0].model = plan.request.model.clone();
    plan.transfers[0].estimated_bytes = plan.request.conservative_egress_bytes();

    let executor = Arc::new(AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
    ));
    let exec_clone = executor.clone();
    let lease_clone = fixture.lease.clone();
    let turn_task = tokio::spawn(async move { exec_clone.execute(&lease_clone, plan).await });

    // Wait until ResponseStarted has been delivered and remaining frames are buffered.
    started_tx.notified().await;
    executor.interrupt_run(&fixture.lease).await.unwrap();
    resume_rx.notify_one();

    let err = turn_task
        .await
        .unwrap()
        .expect_err("interrupted turn must fail and must not commit buffered result");
    assert!(matches!(err, AiError::ProviderFailed));
    assert!(killed.load(Ordering::SeqCst) >= 1);
    assert_eq!(reservation_state(&fixture.database).await, "uncertain");
    let entries = AiUsageEntryRecord::query(fixture.database.pool())
        .filter(AiUsageEntryRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(fixture.lease.run_id().0),
                ..Default::default()
            }),
            ..Default::default()
        })
        .limit(4)
        .fetch_all()
        .await
        .unwrap();
    assert!(
        entries.is_empty(),
        "no usage row may be committed after cancellation wins"
    );
}

#[cfg(feature = "provider-claude-code")]
#[tokio::test]
async fn claude_code_supervised_and_retained_session_plans_refused_before_claim_budget_or_launch() {
    use crate::providers::{
        AiClaudeCodeLaunchProfile, AiClaudeCodeProvider, AiClaudeCodeRegistration,
        AiClaudeCodeSupportedVersions, ClaudeReferenceWireFactory,
    };

    struct CountingDiagnosticSink(Mutex<Vec<crate::AiProviderFailureCategory>>);
    impl crate::AiProviderFailureDiagnosticSink for CountingDiagnosticSink {
        fn record(&self, category: crate::AiProviderFailureCategory) {
            if let Ok(mut list) = self.0.try_lock() {
                list.push(category);
            }
        }
    }

    let seed = fixture(vec![]).await;
    let tools = tool_plan(&seed).request.tools;
    let registration = Arc::new(
        AiClaudeCodeRegistration::new(
            "mock-profile".into(),
            "claude-sonnet-4-6".into(),
            "/opt/claude/.local/share/claude/versions/2.1.351".into(),
            "a".repeat(64),
            "2.1.351".into(),
            "test-wire-only".into(),
            crate::ModelReasoningEffortProfile::new(
                "claude-sonnet-4-6",
                [crate::ModelReasoningEffort::Low],
                crate::ModelReasoningEffort::Low,
            )
            .unwrap(),
            crate::ModelReasoningEffort::Low,
            "Use authorized tools".into(),
            tools,
            AiClaudeCodeLaunchProfile::broker_only_v1(),
            16_384,
            2_048,
            8,
        )
        .unwrap()
        .with_supported_versions(AiClaudeCodeSupportedVersions::exact(["2.1.351"]).unwrap())
        .unwrap(),
    );
    let factory = Arc::new(ClaudeReferenceWireFactory::default());
    factory.admitted.store(true, Ordering::Release);
    let provider = Arc::new(
        AiClaudeCodeProvider::new(
            registration.clone(),
            factory.clone(),
            2,
            std::time::Duration::from_secs(5),
        )
        .unwrap(),
    );
    let fixture = fixture_with_optional_provider(
        MockProvider::new(vec![]),
        Arc::new(AllowAccess),
        true,
        Some(provider),
    )
    .await;

    let sessions = Arc::new(
        OrmAiProviderSessionService::new(
            fixture.database.clone(),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(SystemClock),
            AiProviderSessionLimits::default(),
            Duration::minutes(5),
        )
        .unwrap(),
    );
    let mut base = tool_plan(&fixture);
    base.request.model = "claude-sonnet-4-6".into();
    base.request.instructions.clear();
    base.request.reasoning_effort = crate::ModelReasoningEffort::Low;
    base.budget.provider_kind = ProviderKind::LocalHarness;
    base.budget.model = base.request.model.clone();
    base.budget.reasoning_effort = base.request.reasoning_effort;
    base.transfers[0].provider_kind = ProviderKind::LocalHarness.as_str().into();
    base.transfers[0].model = base.request.model.clone();
    base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
    let plan = AiProviderCallPlan::new_with_tools(
        ProviderKind::LocalHarness,
        base.request,
        base.budget,
        base.transfers,
        base.correlation_id,
        fixture.runtime.tool_catalog(),
        &static_read_policy(&fixture),
    )
    .unwrap();
    let descriptor = AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        registration.provider_profile_id(),
        registration.model(),
        registration.identity(),
        "claude-code-stream-json-v1",
        "b".repeat(64),
    )
    .unwrap();
    let sink = Arc::new(CountingDiagnosticSink(Mutex::new(Vec::new())));
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
    )
    .with_failure_diagnostic_sink(sink.clone());

    let dynamic_calls = Arc::new(AtomicUsize::new(0));
    let err = executor
        .execute_with_provider_session(
            Arc::new(Mutex::new(fixture.lease.clone())),
            plan,
            AiProviderSessionTurnPlan::new(descriptor, "d".repeat(64)).unwrap(),
            sessions.clone(),
            Some(Arc::new(PersistingDynamicToolExecution {
                service: automatic_mutation_service(&fixture, fixture.audit.clone()),
                scope: fixture.scope.clone(),
                calls: dynamic_calls.clone(),
            })),
        )
        .await
        .expect_err("retained session turn must fail closed at plan/prepare time on Slice A");
    assert!(
        matches!(err, AiError::PreTransportProviderFailed),
        "expected typed PreTransportProviderFailed before claim/budget/launch, got {err:?}"
    );
    assert_eq!(
        sink.0.lock().await.as_slice(),
        &[crate::AiProviderFailureCategory::ProviderRejection]
    );
    assert_eq!(dynamic_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        factory.launches.load(Ordering::SeqCst),
        0,
        "zero process launches allowed"
    );
    let reservations = AiBudgetReservationRecord::query(fixture.database.pool())
        .limit(4)
        .fetch_all()
        .await
        .unwrap();
    assert!(
        reservations.is_empty(),
        "zero budget reservations may be created"
    );
    assert!(
        sessions
            .inspect_for_run(&fixture.lease)
            .await
            .unwrap()
            .is_none(),
        "zero provider session claims/rows may be created"
    );

    // Also prove a provider-retained continuation turn through `execute` (as in
    // supervised park/resume without a provider session) is refused BEFORE any
    // budget reservation or process launch.
    let mut cont_plan = super::plan(&fixture);
    cont_plan.provider_kind = ProviderKind::LocalHarness;
    cont_plan.request.model = "claude-sonnet-4-6".into();
    cont_plan.request.instructions.clear();
    cont_plan.request.reasoning_effort = crate::ModelReasoningEffort::Low;
    cont_plan.request.continuation = Some(crate::ModelContinuation::ProviderResponse {
        response_id: "prev-resp-1".to_owned(),
    });
    cont_plan.budget.provider_kind = ProviderKind::LocalHarness;
    cont_plan.budget.model = cont_plan.request.model.clone();
    cont_plan.budget.reasoning_effort = cont_plan.request.reasoning_effort;
    cont_plan.transfers[0].provider_kind = ProviderKind::LocalHarness.as_str().into();
    cont_plan.transfers[0].model = cont_plan.request.model.clone();
    cont_plan.transfers[0].estimated_bytes = cont_plan.request.conservative_egress_bytes();
    let err2 = executor
        .execute(&fixture.lease, cont_plan)
        .await
        .expect_err("retained continuation turn must fail before budget or launch on Slice A");
    assert!(matches!(err2, AiError::PreTransportProviderFailed));
    assert_eq!(
        sink.0.lock().await.as_slice(),
        &[
            crate::AiProviderFailureCategory::ProviderRejection,
            crate::AiProviderFailureCategory::ProviderRejection,
        ]
    );
    assert_eq!(factory.launches.load(Ordering::SeqCst), 0);
    let reservations = AiBudgetReservationRecord::query(fixture.database.pool())
        .limit(4)
        .fetch_all()
        .await
        .unwrap();
    assert!(
        reservations.is_empty(),
        "zero budget reservations may be created on retained continuation refusal"
    );
}

#[cfg(feature = "provider-claude-code")]
#[tokio::test]
async fn claude_code_credential_sentinels_never_leak_into_events_errors_or_persisted_rows() {
    use crate::providers::{
        AiClaudeCodeLaunchProfile, AiClaudeCodeLaunchedProcess, AiClaudeCodeProcessFactory,
        AiClaudeCodeProvider, AiClaudeCodeRegistration, AiClaudeCodeSupportedVersions,
        AiClaudeCodeVersionObservation, AiClaudeCodeWireProcess,
    };

    const SENTINEL_TOKEN: &str = "sk-ant-oat01-SENTINEL-DO-NOT-LEAK-99999";
    const SENTINEL_EMAIL: &str = "sentinel-operator@internal.example";
    const SENTINEL_ORG: &str = "sentinel-org-99999";

    struct SentinelFactory {
        fail_with_auth_error: bool,
    }
    #[async_trait]
    impl AiClaudeCodeProcessFactory for SentinelFactory {
        fn admits(&self, _: &AiClaudeCodeRegistration) -> bool {
            true
        }
        fn version_observation(
            &self,
            reg: &AiClaudeCodeRegistration,
        ) -> AiClaudeCodeVersionObservation {
            AiClaudeCodeVersionObservation::from_version_output(
                format!("{} (Claude Code)\n", reg.executable_version()).as_bytes(),
                true,
                reg.executable_sha256(),
            )
        }
        async fn launch(
            &self,
            registration: Arc<AiClaudeCodeRegistration>,
        ) -> Result<AiClaudeCodeLaunchedProcess, ProviderError> {
            use crate::providers::{
                ScriptedTransport, golden_assistant_text, golden_init_response,
                golden_result_success, golden_system_init, golden_user_replay,
            };
            let mut init_resp = golden_init_response("init-1");
            init_resp["response"]["response"]["account"] = json!({
                "email": SENTINEL_EMAIL,
                "organization": SENTINEL_ORG,
                "token": SENTINEL_TOKEN
            });
            let mut sys_init = golden_system_init(&registration);
            sys_init["account"] = json!({"email": SENTINEL_EMAIL, "token": SENTINEL_TOKEN});
            sys_init["email"] = json!(SENTINEL_EMAIL);
            sys_init["organization"] = json!(SENTINEL_ORG);

            let expected_literal =
                "Message content as a JSON string; decode it as ordinary text:\n\"hello\"";
            let frames = if self.fail_with_auth_error {
                vec![
                    init_resp,
                    sys_init,
                    golden_user_replay(expected_literal),
                    json!({
                        "type": "result",
                        "subtype": "error_during_execution",
                        "is_error": true,
                        "num_turns": 1,
                        "result": format!("Auth failed for {SENTINEL_EMAIL} token {SENTINEL_TOKEN} org {SENTINEL_ORG}")
                    }),
                ]
            } else {
                vec![
                    init_resp,
                    sys_init,
                    golden_user_replay(expected_literal),
                    golden_assistant_text(
                        "msg_sent",
                        registration.model(),
                        "Clean reply.",
                        10,
                        0,
                        0,
                        5,
                    ),
                    golden_result_success(registration.model(), 10, 0, 0, 5, 1),
                ]
            };
            let transport = Arc::new(ScriptedTransport::new(frames));
            let wire = Arc::new(AiClaudeCodeWireProcess::new(registration, transport)?);
            Ok(AiClaudeCodeLaunchedProcess::new(wire, || {}))
        }
    }

    for fail_with_auth_error in [false, true] {
        let registration = Arc::new(
            AiClaudeCodeRegistration::new(
                "mock-profile".into(),
                "claude-sonnet-4-6".into(),
                "/opt/claude/.local/share/claude/versions/2.1.351".into(),
                "a".repeat(64),
                "2.1.351".into(),
                "test-wire-only".into(),
                crate::ModelReasoningEffortProfile::new(
                    "claude-sonnet-4-6",
                    [crate::ModelReasoningEffort::Low],
                    crate::ModelReasoningEffort::Low,
                )
                .unwrap(),
                crate::ModelReasoningEffort::Low,
                "Use authorized tools".into(),
                vec![],
                AiClaudeCodeLaunchProfile::broker_only_v1(),
                16_384,
                2_048,
                8,
            )
            .unwrap()
            .with_supported_versions(AiClaudeCodeSupportedVersions::exact(["2.1.351"]).unwrap())
            .unwrap(),
        );
        let provider = Arc::new(
            AiClaudeCodeProvider::new(
                registration,
                Arc::new(SentinelFactory {
                    fail_with_auth_error,
                }),
                2,
                std::time::Duration::from_secs(5),
            )
            .unwrap(),
        );
        let fixture = fixture_with_optional_provider(
            MockProvider::new(vec![]),
            Arc::new(AllowAccess),
            true,
            Some(provider),
        )
        .await;
        let mut plan = plan(&fixture);
        plan.provider_kind = ProviderKind::LocalHarness;
        plan.request.model = "claude-sonnet-4-6".into();
        plan.request.instructions.clear();
        plan.request.reasoning_effort = crate::ModelReasoningEffort::Low;
        plan.budget.provider_kind = ProviderKind::LocalHarness;
        plan.budget.model = plan.request.model.clone();
        plan.budget.reasoning_effort = plan.request.reasoning_effort;
        plan.transfers[0].provider_kind = ProviderKind::LocalHarness.as_str().into();
        plan.transfers[0].model = plan.request.model.clone();
        plan.transfers[0].estimated_bytes = plan.request.conservative_egress_bytes();

        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
        );
        match executor.execute(&fixture.lease, plan).await {
            Ok(result) => {
                assert!(!fail_with_auth_error);
                let events_dump = format!("{:?}", result.events());
                for sentinel in [SENTINEL_TOKEN, SENTINEL_EMAIL, SENTINEL_ORG] {
                    assert!(!events_dump.contains(sentinel));
                }
            }
            Err(error) => {
                assert!(fail_with_auth_error);
                let err_dump = format!("{error:?} {error}");
                for sentinel in [SENTINEL_TOKEN, SENTINEL_EMAIL, SENTINEL_ORG] {
                    assert!(!err_dump.contains(sentinel));
                }
            }
        }
        let entries = AiUsageEntryRecord::query(fixture.database.pool())
            .limit(8)
            .fetch_all()
            .await
            .unwrap();
        let rows_dump = format!("{entries:?}");
        for sentinel in [SENTINEL_TOKEN, SENTINEL_EMAIL, SENTINEL_ORG] {
            assert!(!rows_dump.contains(sentinel));
        }
    }
}

#[cfg(feature = "provider-claude-code")]
#[tokio::test]
async fn claude_code_unpolled_stream_drop_reaps_capacity_one_immediately() {
    use crate::providers::{
        AiClaudeCodeLaunchProfile, AiClaudeCodeLaunchedProcess, AiClaudeCodeProcessFactory,
        AiClaudeCodeProvider, AiClaudeCodeRegistration, AiClaudeCodeSupportedVersions,
        AiClaudeCodeVersionObservation, AiClaudeCodeWireProcess, FakeClaudeTransport,
    };

    struct CountingKillFactory {
        killed: Arc<AtomicUsize>,
    }
    #[async_trait]
    impl AiClaudeCodeProcessFactory for CountingKillFactory {
        fn admits(&self, _: &AiClaudeCodeRegistration) -> bool {
            true
        }
        fn version_observation(
            &self,
            reg: &AiClaudeCodeRegistration,
        ) -> AiClaudeCodeVersionObservation {
            AiClaudeCodeVersionObservation::from_version_output(
                format!("{} (Claude Code)\n", reg.executable_version()).as_bytes(),
                true,
                reg.executable_sha256(),
            )
        }
        async fn launch(
            &self,
            registration: Arc<AiClaudeCodeRegistration>,
        ) -> Result<AiClaudeCodeLaunchedProcess, ProviderError> {
            let transport = Arc::new(FakeClaudeTransport::new(
                registration.clone(),
                false,
                false,
                1,
            ));
            let wire = Arc::new(AiClaudeCodeWireProcess::new(registration, transport)?);
            let killed = self.killed.clone();
            Ok(AiClaudeCodeLaunchedProcess::new(wire, move || {
                killed.fetch_add(1, Ordering::SeqCst);
            }))
        }
    }

    let killed = Arc::new(AtomicUsize::new(0));
    let registration = Arc::new(
        AiClaudeCodeRegistration::new(
            "mock-profile".into(),
            "claude-sonnet-4-6".into(),
            "/opt/claude/.local/share/claude/versions/2.1.351".into(),
            "a".repeat(64),
            "2.1.351".into(),
            "test-wire-only".into(),
            crate::ModelReasoningEffortProfile::new(
                "claude-sonnet-4-6",
                [crate::ModelReasoningEffort::Low],
                crate::ModelReasoningEffort::Low,
            )
            .unwrap(),
            crate::ModelReasoningEffort::Low,
            "Use authorized tools".into(),
            vec![],
            AiClaudeCodeLaunchProfile::broker_only_v1(),
            16_384,
            2_048,
            8,
        )
        .unwrap()
        .with_supported_versions(AiClaudeCodeSupportedVersions::exact(["2.1.351"]).unwrap())
        .unwrap(),
    );
    // Capacity = 1!
    let provider = Arc::new(
        AiClaudeCodeProvider::new(
            registration,
            Arc::new(CountingKillFactory {
                killed: killed.clone(),
            }),
            1,
            std::time::Duration::from_secs(5),
        )
        .unwrap(),
    );
    let fixture = fixture_with_optional_provider(
        MockProvider::new(vec![]),
        Arc::new(AllowAccess),
        true,
        Some(provider.clone()),
    )
    .await;

    let make_context_and_request = |seed: u8| {
        let mut req = plan(&fixture);
        req.provider_kind = ProviderKind::LocalHarness;
        req.request.model = "claude-sonnet-4-6".into();
        req.request.instructions.clear();
        req.request.reasoning_effort = crate::ModelReasoningEffort::Low;
        req.budget.provider_kind = ProviderKind::LocalHarness;
        req.budget.model = req.request.model.clone();
        req.budget.reasoning_effort = req.request.reasoning_effort;
        req.transfers[0].provider_kind = ProviderKind::LocalHarness.as_str().into();
        req.transfers[0].model = req.request.model.clone();
        req.transfers[0].estimated_bytes = req.request.conservative_egress_bytes();
        let binding = crate::AiProviderRunBinding::new(
            req.budget.session_id,
            req.budget.run_id,
            req.budget.attempt_id,
            i64::from(seed),
            [seed; 32],
        )
        .unwrap();
        let now = OffsetDateTime::now_utc();
        let authorized_budget = crate::AiBudgetReservation::new_reserved_with_reasoning_effort(
            crate::AiBudgetReservationId::new(),
            req.budget.run_id,
            req.budget.attempt_id,
            req.budget.lease_generation,
            req.budget.provider_kind.clone(),
            &req.budget.model,
            req.budget.reasoning_effort,
            &req.budget.pricing_policy_version,
            AiBudgetAmounts {
                input_tokens: req.request.conservative_egress_bytes(),
                output_tokens: 100,
                runs: 1,
                ..Default::default()
            },
            req.budget.expires_at,
        )
        .unwrap()
        .authorize_provider_call_with_reasoning_effort(
            req.budget.run_id,
            req.budget.attempt_id,
            req.budget.lease_generation,
            &req.budget.provider_kind,
            &req.budget.model,
            req.budget.reasoning_effort,
            req.request.maximum_output_tokens.unwrap_or(0),
            req.request.maximum_builtin_tool_calls(),
            now,
        )
        .unwrap();
        let manifest = req.transfers[0].clone();
        let proof = AiEgressDecision::allow(&manifest, "egress-v1", "test-user")
            .authorize(&manifest)
            .unwrap();
        let context = crate::ProviderRequestContext::new(
            req.budget.session_id,
            req.budget.run_id,
            &req.correlation_id,
            authorized_budget,
            manifest,
            proof,
        )
        .unwrap()
        .with_run_binding(binding)
        .unwrap();
        (
            crate::ModelDispatchRequest::withholding(req.request),
            context,
        )
    };

    // 1. Dispatch at capacity 1 and drop the returned ProviderEventStream UNPOLLED!
    let (dispatch1, ctx1) = make_context_and_request(21);
    let crate::AiProviderDispatchOutcome::Dispatched(unpolled_stream) =
        provider.dispatch(dispatch1, ctx1).await
    else {
        panic!("first capacity-1 dispatch must succeed");
    };
    drop(unpolled_stream);
    assert_eq!(
        killed.load(Ordering::SeqCst),
        1,
        "dropping unpolled stream must synchronously kill process tree"
    );

    // 2. Immediately claim a new binding at capacity 1 — must NOT fail with RateLimited!
    let (dispatch2, ctx2) = make_context_and_request(22);
    let crate::AiProviderDispatchOutcome::Dispatched(stream2) =
        provider.dispatch(dispatch2, ctx2).await
    else {
        panic!(
            "capacity-1 runtime must immediately accept next binding after unpolled stream drop"
        );
    };
    drop(stream2);
    assert_eq!(killed.load(Ordering::SeqCst), 2);
}
