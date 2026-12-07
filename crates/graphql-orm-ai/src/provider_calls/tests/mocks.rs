use super::*;

#[cfg(feature = "provider-openai-core")]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[graphql_entity(
    table = "graphql_orm_ai_provider_background_submissions",
    plural = "LegacyGraphqlOrmAiProviderBackgroundSubmissions",
    default_sort = "created_at ASC"
)]
pub(super) struct LegacyProviderBackgroundSubmissionRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub(super) id: graphql_orm::uuid::Uuid,
    #[unique]
    pub(super) submission_key: String,
    #[filterable(type = "uuid")]
    pub(super) session_id: graphql_orm::uuid::Uuid,
    #[filterable(type = "uuid")]
    pub(super) run_id: graphql_orm::uuid::Uuid,
    #[unique]
    #[filterable(type = "uuid")]
    pub(super) attempt_id: graphql_orm::uuid::Uuid,
    pub(super) lease_generation: i64,
    pub(super) provider_kind: String,
    pub(super) provider_profile_id: String,
    pub(super) provider_model: String,
    pub(super) maximum_output_tokens: i64,
    pub(super) provider_store: Option<bool>,
    pub(super) request_hash: String,
    #[unique]
    pub(super) budget_reservation_id: graphql_orm::uuid::Uuid,
    pub(super) egress_decision_id: graphql_orm::uuid::Uuid,
    pub(super) egress_manifest_hash: String,
    #[unique]
    pub(super) provider_response_id: Option<String>,
    pub(super) provider_status: Option<String>,
    #[filterable(type = "string")]
    pub(super) state: String,
    pub(super) safe_error_code: Option<String>,
    #[sortable]
    pub(super) created_at: i64,
    pub(super) provider_created_at: Option<i64>,
    pub(super) submitted_at: Option<i64>,
    #[graphql_orm(version, default = "0")]
    pub(super) row_version: i64,
}

pub(super) struct Resolver(pub(super) AuthPrincipal);

pub(super) struct BrokerCurrentIndex(pub(super) Arc<AiCapabilityIndex>);

impl AiCurrentCapabilityIndex for BrokerCurrentIndex {
    fn current_index(
        &self,
        _run: &AiCapabilityRunBinding,
    ) -> Result<Arc<AiCapabilityIndex>, AiError> {
        Ok(Arc::clone(&self.0))
    }
}

pub(super) struct BrokerAuthority {
    pub(super) allowed: AtomicBool,
    pub(super) policy_fingerprint: RwLock<String>,
}

#[async_trait]
impl AiCapabilityAuthorityPolicy for BrokerAuthority {
    async fn authorize(
        &self,
        _principal: &ResolvedPrincipal,
        _owning_index: &AiCapabilityIndex,
        _entry: &AiCapabilityIndexEntry,
        _run: &AiCapabilityRunBinding,
    ) -> Result<AiCapabilityAuthorityDecision, AiError> {
        Ok(AiCapabilityAuthorityDecision {
            allowed: self.allowed.load(Ordering::SeqCst),
            policy_fingerprint: self
                .policy_fingerprint
                .read()
                .map_err(|_| AiError::PersistenceFailed)?
                .clone(),
        })
    }
}

pub(super) struct CountingResolver {
    pub(super) principal: AuthPrincipal,
    pub(super) resolutions: Arc<AtomicUsize>,
}

#[async_trait]
impl CurrentPrincipalResolver for CountingResolver {
    async fn resolve(
        &self,
        reference: &agql_auth::PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        self.resolutions.fetch_add(1, Ordering::SeqCst);
        ResolvedPrincipal::new(
            reference.clone(),
            self.principal.clone(),
            OffsetDateTime::now_utc(),
        )
    }
}

#[async_trait]
impl CurrentPrincipalResolver for Resolver {
    async fn resolve(
        &self,
        reference: &agql_auth::PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        ResolvedPrincipal::new(reference.clone(), self.0.clone(), OffsetDateTime::now_utc())
    }
}

pub(super) struct AllowAccess;

#[async_trait]
impl AiAccessPolicy for AllowAccess {
    async fn can_access_scope(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("provider_test", "access-v1")
    }

    async fn can_access_session(
        &self,
        _principal: &AuthPrincipal,
        _session_id: AiSessionId,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("provider_test", "access-v1")
    }
}

#[cfg(feature = "provider-openai-core")]
pub(super) struct RevocableAccess(pub(super) Arc<AtomicBool>);

#[cfg(feature = "provider-openai-core")]
#[async_trait]
impl AiAccessPolicy for RevocableAccess {
    async fn can_access_scope(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        if self.0.load(Ordering::SeqCst) {
            AiAccessDecision::allow("provider_test", "access-v1")
        } else {
            AiAccessDecision::deny("provider_test_revoked", "access-v2")
        }
    }

    async fn can_access_session(
        &self,
        _principal: &AuthPrincipal,
        _session_id: AiSessionId,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        if self.0.load(Ordering::SeqCst) {
            AiAccessDecision::allow("provider_test", "access-v1")
        } else {
            AiAccessDecision::deny("provider_test_revoked", "access-v2")
        }
    }
}

pub(super) struct AllowEgress;

#[async_trait]
impl AiEgressPolicy for AllowEgress {
    async fn authorize(
        &self,
        principal: &ResolvedPrincipal,
        manifest: &AiEgressManifest,
    ) -> AiEgressDecision {
        AiEgressDecision::allow(manifest, "egress-v1", principal.principal().subject())
    }
}

pub(super) struct ContextFactory;

#[async_trait]
impl GraphqlRequestContextFactory for ContextFactory {
    async fn build(
        &self,
        principal: &ResolvedPrincipal,
        _target: &GraphqlExecutionTarget,
        _request: &ToolGraphqlRequest,
    ) -> Result<GraphqlRequestContext, ToolExecutionError> {
        Ok(GraphqlRequestContext::new(
            principal.principal().subject().to_owned(),
        ))
    }
}

pub(super) struct Executor {
    pub(super) refusal: Arc<AtomicUsize>,
    pub(super) fail: Arc<AtomicBool>,
    pub(super) completed: Arc<AtomicUsize>,
}

#[async_trait]
impl AuthenticatedGraphqlExecutor for Executor {
    async fn execute_registered(
        &self,
        context: GraphqlRequestContext,
        binding: &crate::AiRegisteredToolExecutionBinding,
        request: ToolGraphqlRequest,
    ) -> Result<ToolGraphqlResponse, ToolExecutionError> {
        use crate::ToolPreExecutionRejectionReason as Reason;
        match if binding.operation_kind() == crate::AiToolOperationKind::Mutation {
            self.refusal.load(Ordering::SeqCst)
        } else {
            0
        } {
            1 => {
                return Err(ToolExecutionError::RejectedBeforeExecution(
                    binding.reject_before_execution(&request, Reason::AuthenticationRequired)?,
                ));
            }
            2 => {
                return Err(ToolExecutionError::RejectedBeforeExecution(
                    crate::ToolPreExecutionRejection::attest_trusted(
                        "a".repeat(64),
                        Reason::ConsentRequired,
                    )?,
                ));
            }
            3 => {
                return Ok(ToolGraphqlResponse {
                    data: json!(null),
                    error_codes: vec!["NOT_STARTED_AUTHENTICATION_REQUIRED".to_owned()],
                    application_audit_ref: None,
                });
            }
            _ => {}
        }
        self.execute(context, request).await
    }
    async fn execute(
        &self,
        context: GraphqlRequestContext,
        request: ToolGraphqlRequest,
    ) -> Result<ToolGraphqlResponse, ToolExecutionError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(ToolExecutionError::Execution);
        }
        let subject = context
            .downcast_ref::<String>()
            .ok_or(ToolExecutionError::RequestContext)?;
        if request.document.contains(" CreateRecord(") {
            self.completed.fetch_add(1, Ordering::SeqCst);
            return Ok(ToolGraphqlResponse {
                data: json!({"CreateRecord": {
                    "recordId": "generated-record-1",
                    "subject": subject,
                }}),
                error_codes: Vec::new(),
                application_audit_ref: Some("application-audit-automatic-1".to_owned()),
            });
        }
        if request.document.contains(" GeneratedRecord(") {
            self.completed.fetch_add(1, Ordering::SeqCst);
            return Ok(ToolGraphqlResponse {
                data: json!({"GeneratedRecord": {
                    "recordId": request.variables.get("v0"),
                    "subject": subject,
                }}),
                error_codes: Vec::new(),
                application_audit_ref: Some("application-audit-generated-read-1".to_owned()),
            });
        }
        let data = if request.document.contains(" updateRecord(") {
            self.completed.fetch_add(1, Ordering::SeqCst);
            json!({"updateRecord": {
                "subject": subject,
                "recordId": request.variables.get("recordId"),
            }})
        } else {
            json!({"record": {
                "subject": subject,
                "recordId": request.variables.get("recordId"),
            }})
        };
        Ok(ToolGraphqlResponse {
            data,
            error_codes: Vec::new(),
            application_audit_ref: Some("application-audit-1".to_owned()),
        })
    }
}

pub(super) struct AllowTools(pub(super) Arc<AtomicUsize>);

pub(super) struct RecordIdPreviewAuthorizer(pub(super) Arc<AtomicBool>);

pub(super) struct ResultOnlyPreviewAuthorizer;

pub(super) fn project_record_id(
    request: &ToolGraphqlRequest,
    result: &serde_json::Value,
) -> Option<serde_json::Value> {
    let result_id = result
        .get("record")
        .and_then(|record| record.get("recordId"));
    (result_id == request.variables.get("recordId")).then(|| {
        json!({"record": {
            "recordId": result_id.cloned().unwrap_or_default(),
        }})
    })
}

#[async_trait]
impl AiToolResultPreviewAuthorizer for RecordIdPreviewAuthorizer {
    async fn authorize_and_project_arguments(
        &self,
        _principal: &ResolvedPrincipal,
        _scope: &AiScope,
        _descriptor: &AiToolDescriptor,
        arguments: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, AiError> {
        Ok(self.0.load(Ordering::SeqCst).then(|| arguments.clone()))
    }

    async fn authorize_and_project(
        &self,
        _principal: &ResolvedPrincipal,
        _scope: &AiScope,
        _descriptor: &AiToolDescriptor,
        request: &ToolGraphqlRequest,
        result: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, AiError> {
        if !self.0.load(Ordering::SeqCst) {
            return Ok(None);
        }
        Ok(project_record_id(request, result))
    }
}

#[async_trait]
impl AiToolResultPreviewAuthorizer for ResultOnlyPreviewAuthorizer {
    async fn authorize_and_project(
        &self,
        _principal: &ResolvedPrincipal,
        _scope: &AiScope,
        _descriptor: &AiToolDescriptor,
        request: &ToolGraphqlRequest,
        result: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, AiError> {
        Ok(project_record_id(request, result))
    }
}

#[async_trait]
impl AiToolAuthorizationPolicy for AllowTools {
    async fn authorize(
        &self,
        principal: &ResolvedPrincipal,
        _scope: &AiScope,
        _descriptor: &AiToolDescriptor,
        _variables: &serde_json::Value,
    ) -> AiToolAuthorizationDecision {
        if _variables["recordId"] == "preflight-denied" {
            return AiToolAuthorizationDecision::deny("test_permission_denied", "tool-policy-v1");
        }
        if _variables["recordId"] == "mfa" {
            return AiToolAuthorizationDecision::require_authentication(
                "fresh_mfa_required",
                "tool-policy-v1",
            );
        }
        if self.0.load(Ordering::SeqCst) == 0 {
            return AiToolAuthorizationDecision::deny("test_read_denied", "tool-policy-v0");
        }
        if _descriptor.id.as_str() == "records.automatic" && _variables["recordId"] == "review" {
            return AiToolAuthorizationDecision::require_one_shot(
                "test_review_required",
                format!("tool-policy-v{}", self.0.load(Ordering::SeqCst)),
                format!(
                    "auth-state:{}:v{}",
                    principal.principal().subject(),
                    self.0.load(Ordering::SeqCst)
                ),
            );
        }
        AiToolAuthorizationDecision::allow(
            "test_read_allowed",
            format!("tool-policy-v{}", self.0.load(Ordering::SeqCst)),
            format!(
                "auth-state:{}:v{}",
                principal.principal().subject(),
                self.0.load(Ordering::SeqCst)
            ),
        )
    }
}

pub(super) struct AllowApprovals;

#[async_trait]
impl AiApprovalAccessPolicy for AllowApprovals {
    async fn can_access_approval(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _session_id: AiSessionId,
        _action: AiApprovalAction,
    ) -> bool {
        true
    }
}

pub(super) struct PreviewBuilder;

#[async_trait]
impl AiCanonicalActionPreviewBuilder for PreviewBuilder {
    async fn build_preview(
        &self,
        _principal: &ResolvedPrincipal,
        _descriptor: &AiToolDescriptor,
        request: &ToolGraphqlRequest,
    ) -> Result<AiCanonicalActionPreview, AiError> {
        let record_id = request
            .variables
            .get("recordId")
            .or_else(|| request.variables.pointer("/v0/subject"))
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| AiError::InvalidInput("record ID is missing".to_owned()))?;
        Ok(AiCanonicalActionPreview {
            action_kind: "record_update".to_owned(),
            title: "Update one authorized record".to_owned(),
            targets: vec![AiApprovalResourceBinding {
                resource_type: "record".to_owned(),
                resource_id: record_id.to_owned(),
                expected_version: "record-version-1".to_owned(),
            }],
            details: json!({"recordId": record_id, "change": "test_update"}),
        })
    }
}

pub(super) struct ProtectionPolicy;

#[async_trait]
impl AiContentProtectionPolicyResolver for ProtectionPolicy {
    async fn resolve(
        &self,
        _principal: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        Ok(AiContentProtectionPolicy {
            scope: scope.clone(),
            mode: AiContentProtectionMode::DatabaseManaged,
            key_policy_reference: None,
            version: 1,
            ready: true,
        })
    }
}

pub(super) struct FailAudit;

#[async_trait]
impl AiEgressDecisionAudit for FailAudit {
    async fn record(
        &self,
        _manifest: &AiEgressManifest,
        _decision: &AiEgressDecision,
    ) -> Result<(), AiError> {
        Err(AiError::PersistenceFailed)
    }
}

pub(super) struct PreflightAuditFailure(pub(super) fn() -> AiError);

#[async_trait]
impl AiEgressDecisionAudit for PreflightAuditFailure {
    async fn record(
        &self,
        _manifest: &AiEgressManifest,
        _decision: &AiEgressDecision,
    ) -> Result<(), AiError> {
        Err((self.0)())
    }
}

#[cfg(feature = "provider-openai-core")]
pub(super) struct RevokeAccessAfterAudit {
    pub(super) audit: Arc<OrmAiEgressDecisionAudit>,
    pub(super) access_allowed: Arc<AtomicBool>,
}

#[cfg(feature = "provider-openai-core")]
#[async_trait]
impl AiEgressDecisionAudit for RevokeAccessAfterAudit {
    async fn record(
        &self,
        manifest: &AiEgressManifest,
        decision: &AiEgressDecision,
    ) -> Result<(), AiError> {
        self.audit.record(manifest, decision).await?;
        self.access_allowed.store(false, Ordering::SeqCst);
        Ok(())
    }
}

pub(super) struct RejectLiveSink;

#[async_trait]
impl AiLiveDeltaSink for RejectLiveSink {
    async fn persist_batch(
        &self,
        _lease: &AiRunLease,
        _context: &AiLiveDeltaPersistenceContext,
        _batch: &AiLiveDeltaBatch,
    ) -> Result<(), AiError> {
        Err(AiError::PersistenceFailed)
    }
}

#[derive(Default)]
pub(super) struct RecordingFailureSink(pub(super) std::sync::Mutex<Vec<AiProviderFailureCategory>>);

impl AiProviderFailureDiagnosticSink for RecordingFailureSink {
    fn record(&self, category: AiProviderFailureCategory) {
        self.0
            .lock()
            .expect("failure diagnostic test lock should remain available")
            .push(category);
    }
}

pub(super) struct RejectingRebindService(
    pub(super) std::sync::Mutex<Option<AiProviderSessionRebindAuthorization>>,
);

#[async_trait]
impl AiProviderSessionService for RejectingRebindService {
    async fn inspect_for_run(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Option<AiProviderSessionBindingView>, AiError> {
        Ok(None)
    }

    async fn disposition_for_run(
        &self,
        _lease: &AiRunLease,
        _planned: &AiProviderSessionTurnPlan,
    ) -> Result<AiProviderSessionRunDisposition, AiError> {
        self.0
            .lock()
            .map_err(|_| AiError::PersistenceFailed)?
            .take()
            .map(Box::new)
            .map(AiProviderSessionRunDisposition::RebindAllowed)
            .ok_or(AiError::Conflict)
    }

    async fn bind_for_run(
        &self,
        _lease: &AiRunLease,
        _request: AiProviderSessionBindRequest,
    ) -> Result<AiProviderSessionClaim, AiError> {
        Err(AiError::Conflict)
    }

    async fn rebind_for_run(
        &self,
        _lease: &AiRunLease,
        _authorization: AiProviderSessionRebindAuthorization,
        _request: AiProviderSessionBindRequest,
    ) -> Result<AiProviderSessionClaim, AiError> {
        Err(AiError::Conflict)
    }

    async fn claim_for_run(
        &self,
        _lease: &AiRunLease,
        _expected: &AiProviderSessionDescriptor,
        _expected_transcript_fingerprint: &str,
    ) -> Result<AiProviderSessionClaim, AiError> {
        Err(AiError::Conflict)
    }

    async fn open_for_run(
        &self,
        _lease: &AiRunLease,
        _claim: &AiProviderSessionClaim,
    ) -> Result<AiOpenedProviderSession, AiError> {
        Err(AiError::Conflict)
    }

    async fn heartbeat(
        &self,
        _lease: &AiRunLease,
        _claim: &AiProviderSessionClaim,
    ) -> Result<AiProviderSessionClaim, AiError> {
        Err(AiError::Conflict)
    }

    async fn commit_turn(
        &self,
        _lease: &AiRunLease,
        _claim: &AiProviderSessionClaim,
        _commit: AiProviderSessionCommit,
    ) -> Result<AiProviderSessionBindingView, AiError> {
        Err(AiError::Conflict)
    }

    async fn require_cleanup(
        &self,
        _claim: &AiProviderSessionClaim,
        _reason_code: &str,
    ) -> Result<(), AiError> {
        Err(AiError::Conflict)
    }

    async fn claim_cleanup(
        &self,
        _worker_id: &str,
    ) -> Result<Option<AiProviderSessionCleanupClaim>, AiError> {
        Ok(None)
    }

    async fn open_for_cleanup(
        &self,
        _claim: &AiProviderSessionCleanupClaim,
        _policy: &AiContentProtectionPolicy,
    ) -> Result<AiProviderSessionDeletionRequest, AiError> {
        Err(AiError::Conflict)
    }

    async fn complete_cleanup(
        &self,
        _claim: &AiProviderSessionCleanupClaim,
        _proof: AiProviderSessionAbsenceProof,
    ) -> Result<(), AiError> {
        Err(AiError::Conflict)
    }

    async fn schedule_cleanup_retry(
        &self,
        _claim: &AiProviderSessionCleanupClaim,
        _delay: Duration,
        _reason_code: &str,
    ) -> Result<(), AiError> {
        Err(AiError::Conflict)
    }
}

pub(super) struct ExactAttachmentResolver {
    pub(super) bytes: Arc<[u8]>,
    pub(super) calls: Arc<AtomicUsize>,
}

#[async_trait]
impl AiProviderAttachmentResolver for ExactAttachmentResolver {
    async fn resolve_for_provider(
        &self,
        _principal: &ResolvedPrincipal,
        _session_id: AiSessionId,
        _scope: &AiScope,
        request: &AiProviderAttachmentRequest,
    ) -> Result<AiResolvedProviderAttachment, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        AiResolvedProviderAttachment::new(request.clone(), "provider-test.png", self.bytes.clone())
    }
}

pub(super) struct TestUsageAccounting;

#[async_trait]
impl AiProviderUsageAccounting for TestUsageAccounting {
    async fn settle(
        &self,
        observation: &AiProviderUsageObservation,
    ) -> Result<AiBudgetAmounts, AiError> {
        if observation.pricing_policy_version() != "test-pricing-v1" {
            return Err(AiError::InvalidConfiguration(
                "unknown test pricing version".to_owned(),
            ));
        }
        Ok(AiBudgetAmounts {
            input_tokens: observation.input_tokens(),
            output_tokens: observation.output_tokens(),
            tool_units: observation
                .builtin_usage()
                .web_search_calls()
                .checked_add(observation.builtin_usage().file_search_calls())
                .ok_or_else(|| {
                    AiError::InvalidConfiguration("test tool-unit overflow".to_owned())
                })?,
            image_units: 0,
            cost_microunits: 42,
            runs: 1,
        })
    }
}

pub(super) fn test_rules(scope: AiScope) -> AiResolvedRuleSet {
    test_rules_with_fingerprint(scope, '2')
}

pub(super) fn test_rules_with_fingerprint(scope: AiScope, fingerprint: char) -> AiResolvedRuleSet {
    let applied_layers = vec![AiAppliedRuleLayer {
        scope: scope.clone(),
        row_version: i64::from(
            fingerprint
                .to_digit(16)
                .expect("test fingerprint marker should be hexadecimal"),
        ),
    }];
    AiResolvedRuleSet::new(
        scope,
        AiRuleConstraints {
            enabled: true,
            maximum_classification: DataClassification::Restricted,
            maximum_tool_maturity: ToolMaturity::SupervisedWrite,
            approval_requirement: AiRuleApprovalRequirement::DescriptorPolicy,
            allowed_tool_fingerprints: None,
            allowed_provider_kinds: None,
            allowed_provider_capabilities: None,
            allow_provider_retention: true,
            allow_byok: true,
            budget: AiRuleBudgetCeilings {
                maximum_steps: Some(32),
                maximum_duration_seconds: Some(3_600),
                maximum_output_tokens: Some(100_000),
                maximum_cost_microunits: Some(100_000_000),
                maximum_provider_calls: Some(16),
                maximum_tool_units: Some(1_000),
                maximum_web_search_calls: Some(4),
                maximum_image_units: Some(1_000),
            },
        },
        applied_layers,
    )
    .expect("test rules should validate")
}

pub(super) fn test_rule_checkpoint(
    scope: &AiScope,
    results: &[&AiProviderCallResult],
    total_tool_calls: usize,
) -> (AiResolvedRuleSet, AiRuleRunUsage) {
    let resolution =
        AiAgentRuleResolution::new(test_rules(scope.clone()), OffsetDateTime::now_utc())
            .expect("test rules should resolve");
    let mut usage = AiRuleRunUsage::default();
    for result in results {
        usage = usage
            .accept_provider_with_web_searches(result.usage(), 0, &resolution)
            .expect("provider usage should fit test rules");
    }
    usage = usage
        .accept_tool_calls(total_tool_calls, &resolution)
        .expect("tool steps should fit test rules");
    (resolution.rules().clone(), usage)
}

#[derive(Default)]
pub(super) struct TestRuleResolver {
    pub(super) fingerprint_version: AtomicUsize,
    pub(super) renew_during_adoption: std::sync::Mutex<Option<OrmAiRunService>>,
    pub(super) renewed_lease: std::sync::Mutex<Option<AiRunLease>>,
}

#[async_trait]
impl AiAgentRuleResolver for TestRuleResolver {
    async fn resolve_rules(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
    ) -> Result<AiAgentRuleResolution, AiError> {
        let service = self.renew_during_adoption.lock().unwrap().take();
        if let Some(service) = service {
            let renewed = service.heartbeat(lease).await?;
            *self.renewed_lease.lock().unwrap() = Some(renewed);
        }
        let rules = test_rules_with_fingerprint(
            scope.clone(),
            if self.fingerprint_version.load(Ordering::SeqCst) == 0 {
                '2'
            } else {
                '3'
            },
        );
        AiAgentRuleResolution::new(rules, OffsetDateTime::now_utc())
    }
}

pub(super) struct CompactionAdmissionResolver {
    pub(super) admitted: AtomicBool,
    pub(super) provider: std::sync::Mutex<Arc<dyn crate::AiProvider>>,
    pub(super) expire_during_admission: std::sync::Mutex<Option<FixedClock>>,
}

#[async_trait]
impl crate::AiSessionExecutionSelectionResolver for CompactionAdmissionResolver {
    async fn resolve(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        requested: Option<&crate::AiSessionExecutionSelectionInput>,
    ) -> Result<crate::AiSessionExecutionSelection, AiError> {
        let requested = requested.ok_or(AiError::SessionExecutionUnavailable)?;
        if !self.admitted.load(Ordering::SeqCst) {
            return Err(AiError::SessionExecutionUnavailable);
        }
        let clock = self.expire_during_admission.lock().unwrap().take();
        if let Some(clock) = clock {
            tokio::task::yield_now().await;
            clock.advance_seconds(3600);
        }
        crate::AiSessionExecutionSelection::new(
            requested.provider.into(),
            requested.profile_id.clone(),
            requested.model.clone(),
            requested.reasoning_effort,
        )
    }

    fn compaction_provider(
        &self,
        _: &crate::AiSessionExecutionSelection,
    ) -> Option<Arc<dyn crate::AiProvider>> {
        Some(self.provider.lock().unwrap().clone())
    }
}

pub(super) struct CompactionSelectionReader {
    pub(super) selection: crate::AiSessionExecutionSelection,
    pub(super) durable: crate::OrmAiRunExecutionSelectionReader,
}

#[async_trait]
impl crate::AiRunExecutionSelectionReader for CompactionSelectionReader {
    async fn selection_for_run(
        &self,
        _: &AiRunLease,
    ) -> Result<crate::AiSessionExecutionSelection, AiError> {
        Ok(self.selection.clone())
    }

    async fn verify_compaction_fence(
        &self,
        lease: &AiRunLease,
        selection: &crate::AiSessionExecutionSelection,
    ) -> Result<(), AiError> {
        crate::AiRunExecutionSelectionReader::verify_compaction_fence(
            &self.durable,
            lease,
            selection,
        )
        .await
    }
}

pub(super) struct Fixture {
    pub(super) database: Database<SqliteBackend>,
    pub(super) runtime: Arc<AiRuntime>,
    pub(super) run_service: OrmAiRunService,
    pub(super) budget_service: Arc<OrmAiBudgetService>,
    pub(super) audit: Arc<OrmAiEgressDecisionAudit>,
    pub(super) principal: AuthPrincipal,
    pub(super) mock: MockProvider,
    pub(super) lease: AiRunLease,
    pub(super) scope: AiScope,
    pub(super) tool_policy_version: Arc<AtomicUsize>,
    pub(super) fail_execution: Arc<AtomicBool>,
    pub(super) refusal: Arc<AtomicUsize>,
    pub(super) completed_executions: Arc<AtomicUsize>,
    pub(super) principal_resolutions: Arc<AtomicUsize>,
    pub(super) compaction_admission: Arc<CompactionAdmissionResolver>,
    pub(super) generated_query_id: Option<AiToolId>,
    pub(super) generated_query_fingerprint: Option<String>,
    pub(super) generated_target_policy: AiGeneratedGraphqlTargetPolicySet,
    pub(super) automatic_mutation_id: Option<AiToolId>,
    pub(super) automatic_mutation_fingerprint: Option<String>,
}

pub(super) const GENERATED_QUERY_SDL: &str = r#"
    schema { query: Query }
    type Query { GeneratedRecord(recordId: ID!): Record! }
    type Record { recordId: ID!, subject: String! }
"#;

pub(super) const GENERATED_MUTATION_SDL: &str = r#"
    schema { query: Query, mutation: Mutation }
    type Query { health: Boolean! }
    type Mutation { CreateRecord(input: RecordInput!): Record! }
    input RecordInput { subject: String! }
    type Record { recordId: ID!, subject: String! }
"#;

pub(super) fn generated_mutation_catalog(
    execution_policy: AiMutationExecutionPolicy,
) -> (GraphqlSemanticCatalog, AiGraphqlMutationCapabilityCatalog) {
    let scalar = |field_name: &str, scalar_name: &str| GraphqlSemanticFieldMetadata {
        field_name: field_name.to_owned(),
        description: format!("Reviewed public {field_name}."),
        type_ref: GraphqlSemanticTypeRef::named(
            scalar_name,
            GraphqlSemanticTypeKind::Scalar,
            false,
        ),
        selectable: true,
        filter_operators: Vec::new(),
        filter_input: None,
        sortable: false,
        groupable: false,
        aggregate_operators: Vec::new(),
        aggregate_value_kind: None,
        relationship: None,
        classification: GraphqlSemanticClassification::Internal,
        export: GraphqlSemanticExport::Exportable,
        has_field_policy: false,
    };
    let entity = GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "Record".to_owned(),
        description: "A reviewed application record.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![scalar("recordId", "ID"), scalar("subject", "String")].into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    };
    let operation = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Mutation,
        "CreateRecord",
        "Create one reviewed application record.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "input".to_owned(),
            description: "Reviewed record input.".to_owned(),
            type_ref: GraphqlSemanticTypeRef::named(
                "RecordInput",
                GraphqlSemanticTypeKind::Object,
                false,
            ),
        }],
        GraphqlSemanticTypeRef::named("Record", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("test mutation semantics should validate")
    .with_ai_mutation_execution(execution_policy)
    .expect("mutation classification should validate");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [entity],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [operation],
    )
    .expect("test mutation catalogue should validate");
    let catalog = AiGraphqlMutationCapabilityCatalog::compile_with_options(
        "generated",
        GraphqlExecutionTargetId::parse("generated-application")
            .expect("generated target should validate"),
        GENERATED_MUTATION_SDL,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
        crate::AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
            crate::AiCustomInputDisclosure::new()
                .with_exportable_field("RecordInput", "subject")
                .expect("handwritten input field should be declared"),
        ),
    )
    .expect("automatic mutation capabilities should compile");
    (semantics, catalog)
}

pub(super) fn generated_query_catalog() -> (GraphqlSemanticCatalog, AiGraphqlQueryCapabilityCatalog)
{
    let scalar = |field_name: &str, scalar_name: &str| GraphqlSemanticFieldMetadata {
        field_name: field_name.to_owned(),
        description: format!("Reviewed public {field_name}."),
        type_ref: GraphqlSemanticTypeRef::named(
            scalar_name,
            GraphqlSemanticTypeKind::Scalar,
            false,
        ),
        selectable: true,
        filter_operators: Vec::new(),
        filter_input: None,
        sortable: false,
        groupable: false,
        aggregate_operators: Vec::new(),
        aggregate_value_kind: None,
        relationship: None,
        classification: GraphqlSemanticClassification::Internal,
        export: GraphqlSemanticExport::Exportable,
        has_field_policy: false,
    };
    let entity = GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "Record".to_owned(),
        description: "A reviewed application record.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![scalar("recordId", "ID"), scalar("subject", "String")].into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    };
    let operation = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "GeneratedRecord",
        "Read one reviewed application record.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "recordId".to_owned(),
            description: "Reviewed record identifier.".to_owned(),
            type_ref: GraphqlSemanticTypeRef::named("ID", GraphqlSemanticTypeKind::Scalar, false),
        }],
        GraphqlSemanticTypeRef::named("Record", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("test query semantics should validate");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [entity],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [operation],
    )
    .expect("test query catalogue should validate");
    let catalog = AiGraphqlQueryCapabilityCatalog::compile(
        "generated-read",
        GraphqlExecutionTargetId::parse("generated-read-application")
            .expect("generated read target should validate"),
        GENERATED_QUERY_SDL,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("generated query capabilities should compile");
    (semantics, catalog)
}

pub(super) fn generated_subscription_catalog() -> AiGraphqlSubscriptionCapabilityCatalog {
    let scalar = |field_name: &str| GraphqlSemanticFieldMetadata {
        field_name: field_name.to_owned(),
        description: format!("Reviewed public {field_name}."),
        type_ref: GraphqlSemanticTypeRef::named("String", GraphqlSemanticTypeKind::Scalar, false),
        selectable: true,
        filter_operators: Vec::new(),
        filter_input: None,
        sortable: false,
        groupable: false,
        aggregate_operators: Vec::new(),
        aggregate_value_kind: None,
        relationship: None,
        classification: GraphqlSemanticClassification::Internal,
        export: GraphqlSemanticExport::Exportable,
        has_field_policy: true,
    };
    let entity = GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "Record".to_owned(),
        description: "A reviewed replayable record event.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![scalar("recordId"), scalar("subject")].into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    };
    let operation = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Subscription,
        "RecordChanged",
        "Observe reviewed record changes.",
        Vec::new(),
        GraphqlSemanticTypeRef::named("Record", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("test subscription semantics should validate")
    .with_subscription_observation(GraphqlSubscriptionObservationDescriptor {
        replay_mode: GraphqlSubscriptionReplayMode::ReplayThenLive,
        maximum_duration_seconds: Some(120),
        maximum_events: Some(20),
        condition_fields: vec![GraphqlSubscriptionConditionField {
            field_name: "recordId".to_owned(),
            operators: vec![GraphqlSubscriptionConditionOperator::Equal],
        }],
    })
    .expect("test replayable subscription should validate");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [entity],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [operation],
    )
    .expect("test subscription catalogue should validate");
    AiGraphqlSubscriptionCapabilityCatalog::compile(
        "generated-subscription",
        GraphqlExecutionTargetId::parse("generated-subscription-application")
            .expect("subscription target should validate"),
        "schema { query: Query, subscription: Subscription }\n\
         type Query { health: Boolean! }\n\
         type Subscription { RecordChanged: Record! }\n\
         type Record { recordId: String!, subject: String! }",
        &semantics,
        AiGraphqlSubscriptionCapabilityLimits::default(),
    )
    .expect("test subscription capabilities should compile")
}
