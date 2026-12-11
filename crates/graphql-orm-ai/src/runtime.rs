//! Runtime construction, hard boundaries, and startup readiness.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use agql_auth::{CurrentPrincipalResolver, PrincipalReference, ResolvedPrincipal};

use crate::{
    AiAccessPolicy, AiApprovalBinding, AiApprovalRule, AiContentProtectionPolicyResolver,
    AiContentProtector, AiDeploymentEgressBoundary, AiDisclosureEvaluation, AiEgressDecision,
    AiEgressManifest, AiEgressPolicy, AiError, AiGeneratedGraphqlTargetPolicySet,
    AiProposalCatalog, AiProvider, AiRegisteredToolExecutionBinding, AiSchemaModule, AiSecretStore,
    AiToolAuthorizationDecision, AiToolAuthorizationPolicy, AiToolCatalog, AiToolDescriptor,
    AiToolId, AiToolOperationDomain, AiToolOperationKind, AuthenticatedGraphqlExecutor,
    AuthenticatedToolBridge, ConsumedAiApproval, GraphqlExecutionTargetRegistry,
    GraphqlInvocationContext, GraphqlRequestContextFactory, ModelRequest,
    ProviderBackgroundBinding, ProviderBackgroundObservation, ProviderBackgroundRetrievalBinding,
    ProviderBackgroundRetrievalContext, ProviderBackgroundSubmission, ProviderError,
    ProviderEventStream, ProviderKind, ProviderRequestContext, ToolExecutionError,
    ToolGraphqlRequest, ToolGraphqlResponse, ToolMaturity,
};
use graphql_orm::graphql::orm::{AiMutationExecutionPolicy, OrmSchemaModule, SchemaModuleCatalog};

/// Host-built readiness summary used for operational telemetry.
///
/// This report cannot open [`AiRuntimeStartGate`]. Opening requires an
/// [`AiRuntimeReadinessProof`] minted by the crate from the recovery epoch
/// ledger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiRuntimeReadinessReport {
    /// Compiled module fingerprint validated against managed schema/restore.
    pub module_fingerprint: String,
    /// Finished application schema/executor is bound.
    pub executor_bound: bool,
    /// Restore/reconciliation completed or was not required for a new store.
    pub restore_reconciled: bool,
    /// Fatal validation/recovery issue count.
    pub fatal_issue_count: u64,
}

/// Crate-minted authority to open one runtime start gate.
///
/// Only `OrmAiRuntimeRecoveryService` creates this value, and only
/// after it has read or recorded a live recovery epoch for the exact compiled
/// module fingerprint in one store. An epoch row restored from a portable
/// backup is never live. A file-level or physical database restore carries
/// the deployment-local marker with the rows, so the crate cannot detect it;
/// run `OrmAiRuntimeRecoveryService::reconcile_restore` after any
/// such restore.
///
/// The proof is bound to its store through its epoch: leases record the
/// epoch they were granted under, fenced writes require that epoch to be the
/// store's current live epoch, and gate-guarded services refuse a lease whose
/// epoch differs from the gate's. Mint the proof from the store the runtime's
/// workers use. The proof does not prove that restore integrity audits ran;
/// after a restore it exists only once an operator has acknowledged the
/// reviewed closure.
#[derive(Debug, PartialEq, Eq)]
pub struct AiRuntimeReadinessProof {
    module_fingerprint: String,
    epoch_id: uuid::Uuid,
}

impl AiRuntimeReadinessProof {
    pub(crate) fn new(module_fingerprint: String, epoch_id: uuid::Uuid) -> Self {
        Self {
            module_fingerprint,
            epoch_id,
        }
    }

    /// Compiled module fingerprint the live epoch was recorded for.
    pub fn module_fingerprint(&self) -> &str {
        &self.module_fingerprint
    }

    /// Live recovery epoch this proof was minted from.
    pub const fn epoch_id(&self) -> uuid::Uuid {
        self.epoch_id
    }
}

/// Runtime start gate that stays closed until the crate mints a readiness
/// proof from a live recovery epoch.
#[derive(Debug)]
pub struct AiRuntimeStartGate {
    expected_module_fingerprint: String,
    ready: AtomicBool,
    epoch_id: std::sync::Mutex<Option<uuid::Uuid>>,
}

impl AiRuntimeStartGate {
    pub(crate) fn new(expected_module_fingerprint: String) -> Self {
        Self {
            expected_module_fingerprint,
            ready: AtomicBool::new(false),
            epoch_id: std::sync::Mutex::new(None),
        }
    }

    /// Opens the gate for a crate-minted proof of a live recovery epoch.
    ///
    /// Obtain the proof from
    /// `OrmAiRuntimeRecoveryService::readiness_proof` for the store
    /// this runtime's workers use, or call
    /// `OrmAiRuntimeRecoveryService::open_start_gate`. A host-built
    /// [`AiRuntimeReadinessReport`] is not accepted.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::RuntimeNotReady`] when the proof was minted for a
    /// different compiled module fingerprint.
    pub fn open(&self, proof: &AiRuntimeReadinessProof) -> Result<(), AiError> {
        if proof.module_fingerprint != self.expected_module_fingerprint {
            return Err(AiError::RuntimeNotReady);
        }
        let mut epoch = self.epoch_id.lock().map_err(|_| AiError::RuntimeNotReady)?;
        *epoch = Some(proof.epoch_id);
        self.ready.store(true, Ordering::Release);
        Ok(())
    }

    /// Closes the gate immediately, for restore, shutdown, or fatal drift.
    pub fn close(&self) {
        self.ready.store(false, Ordering::Release);
        if let Ok(mut epoch) = self.epoch_id.lock() {
            *epoch = None;
        }
    }

    /// Returns whether workers/provider calls may start.
    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    /// Recovery epoch the gate was opened for, while it is open.
    pub fn epoch_id(&self) -> Option<uuid::Uuid> {
        if !self.is_ready() {
            return None;
        }
        self.epoch_id.lock().ok().and_then(|epoch| *epoch)
    }

    /// Returns the compiled module fingerprint.
    pub fn expected_module_fingerprint(&self) -> &str {
        &self.expected_module_fingerprint
    }
}

struct CompactionProviderAdmission {
    profile_id: String,
    resolver: Arc<dyn crate::AiSessionExecutionSelectionResolver>,
}

#[derive(Clone)]
pub(crate) struct CompactionDispatchAdmission {
    pub(crate) provider: Arc<dyn AiProvider>,
    pub(crate) reader: Arc<dyn crate::AiRunExecutionSelectionReader>,
    pub(crate) clock: Arc<dyn agql_auth::Clock>,
    pub(crate) lease: crate::AiRunLease,
    pub(crate) selection: crate::AiSessionExecutionSelection,
}

impl std::fmt::Debug for CompactionDispatchAdmission {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CompactionDispatchAdmission")
            .finish_non_exhaustive()
    }
}

impl CompactionDispatchAdmission {
    pub(crate) async fn verify(self, provider: &Arc<dyn AiProvider>) -> Result<(), ProviderError> {
        if !Arc::ptr_eq(provider, &self.provider) {
            return Err(ProviderError::EgressDenied);
        }
        let expires_at = self.lease.lease_expires_at();
        let clock = self.clock;
        self.reader
            .verify_compaction_fence(&self.lease, &self.selection)
            .await
            .map_err(|_| ProviderError::EgressDenied)?;
        if clock.now() >= expires_at {
            return Err(ProviderError::EgressDenied);
        }
        Ok(())
    }
}

/// Built project-agnostic runtime.
pub struct AiRuntime {
    principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    access_policy: Arc<dyn AiAccessPolicy>,
    tool_bridge: AuthenticatedToolBridge,
    egress_policy: Arc<dyn AiEgressPolicy>,
    deployment_egress: AiDeploymentEgressBoundary,
    tool_result_egress_boundaries: Vec<crate::AiToolResultEgressBoundary>,
    tool_result_media_resolvers: BTreeMap<String, Arc<dyn crate::AiToolResultMediaResolver>>,
    maximum_tool_maturity: ToolMaturity,
    generated_graphql_target_policy: AiGeneratedGraphqlTargetPolicySet,
    dependent_effect_policy: Option<crate::AiDependentEffectPolicy>,
    tool_catalog: AiToolCatalog,
    active_capability_targets: Arc<crate::capability_delivery::ActiveCapabilityTargets>,
    proposal_catalog: AiProposalCatalog,
    secret_store: Arc<dyn AiSecretStore>,
    content_protection_policy_resolver: Arc<dyn AiContentProtectionPolicyResolver>,
    content_protector: Arc<dyn AiContentProtector>,
    providers: BTreeMap<ProviderKind, Arc<dyn AiProvider>>,
    compaction_admission: BTreeMap<ProviderKind, CompactionProviderAdmission>,
    entity_references: Option<crate::AiEntityReferenceRegistry>,
    start_gate: AiRuntimeStartGate,
}

/// Registered, freshly authorized, and statically disclosure-validated tool result.
#[derive(Clone, Debug)]
pub struct AiToolExecutionResult {
    response: ToolGraphqlResponse,
    disclosure: AiDisclosureEvaluation,
    tool_fingerprint: String,
    policy_version: String,
    authorization_state_digest: String,
}

/// Fresh current-principal host tool-policy proof for one exact registered
/// request.
///
/// This proof is intentionally weaker than resolver authorization and does
/// not prove approval, unchanged application resources, or execution. A
/// consequential workflow binds its version/digest into the canonical action
/// envelope, then recomputes and compares both immediately before invoking the
/// resolver.
#[derive(Clone, Debug)]
pub struct AiToolPreauthorization {
    principal: ResolvedPrincipal,
    tool_fingerprint: String,
    policy_version: String,
    authorization_state_digest: String,
    approval_requirement: AiApprovalRule,
}

/// Exact compiled mutation plan admitted by deployment target policy.
///
/// This value is crate-constructed and is neither current-user authority nor
/// one-shot approval. A durable coordinator may reconstruct it from the
/// protected provider plan and exact capability fingerprint before each
/// preauthorization or execution boundary.
#[derive(Clone, Debug)]
pub struct AiPreparedGraphqlMutation {
    execution_policy: AiMutationExecutionPolicy,
    capability_fingerprint: String,
    plan_fingerprint: String,
    argument_hash: String,
    descriptor: AiToolDescriptor,
    disclosure_schema: crate::AiDisclosureSchema,
    request: ToolGraphqlRequest,
}

impl AiPreparedGraphqlMutation {
    /// Returns the semantic execution classification.
    pub const fn execution_policy(&self) -> AiMutationExecutionPolicy {
        self.execution_policy
    }

    /// Returns the provider-visible capability fingerprint.
    pub fn capability_fingerprint(&self) -> &str {
        &self.capability_fingerprint
    }

    /// Returns the exact closed-plan fingerprint.
    pub fn plan_fingerprint(&self) -> &str {
        &self.plan_fingerprint
    }

    /// Returns the canonical SHA-256 digest of the complete provider plan that
    /// produced this mutation, as defined by [`crate::canonical_json_hash`].
    ///
    /// Use this digest as [`AiApprovalBinding::argument_hash`]. The approval
    /// also binds the exact compiled operation contract, capability and
    /// principal. The runtime derives the variables from the plan during
    /// preparation and exposes the compiled request through a shared reference.
    pub fn argument_hash(&self) -> &str {
        &self.argument_hash
    }

    /// Returns the compiled execution descriptor.
    pub fn descriptor(&self) -> &AiToolDescriptor {
        &self.descriptor
    }

    /// Returns the compiled exact GraphQL request.
    pub fn request(&self) -> &ToolGraphqlRequest {
        &self.request
    }
}

impl AiToolPreauthorization {
    /// Freshly resolved principal used by a server-owned preview builder.
    pub fn principal(&self) -> &ResolvedPrincipal {
        &self.principal
    }

    /// Exact registered descriptor fingerprint that was authorized.
    pub fn tool_fingerprint(&self) -> &str {
        &self.tool_fingerprint
    }

    /// Effective immutable-descriptor and exact current host approval requirement.
    /// This is a routing constraint, not approval authority.
    pub const fn approval_requirement(&self) -> AiApprovalRule {
        self.approval_requirement
    }

    /// Current host tool-policy version.
    pub fn policy_version(&self) -> &str {
        &self.policy_version
    }

    /// Safe current authorization-state digest.
    pub fn authorization_state_digest(&self) -> &str {
        &self.authorization_state_digest
    }
}

impl AiToolExecutionResult {
    /// Returns the bounded projected GraphQL response.
    pub fn response(&self) -> &ToolGraphqlResponse {
        &self.response
    }

    /// Returns the static disclosure evaluation required for egress planning.
    pub const fn disclosure(&self) -> AiDisclosureEvaluation {
        self.disclosure
    }

    /// Returns the exact registered tool fingerprint used for execution.
    pub fn tool_fingerprint(&self) -> &str {
        &self.tool_fingerprint
    }

    /// Returns the current host tool-policy version used for authorization.
    pub fn policy_version(&self) -> &str {
        &self.policy_version
    }

    /// Returns the safe current authorization-state digest for approval binding.
    pub fn authorization_state_digest(&self) -> &str {
        &self.authorization_state_digest
    }

    /// Builds the bounded provider-facing result. Host audit references remain
    /// local and are deliberately excluded.
    pub fn model_output(&self) -> serde_json::Value {
        serde_json::json!({
            "data": self.response.data,
            "errorCodes": self.response.error_codes,
        })
    }
}

impl AiRuntime {
    /// Returns the declared capabilities of one exact registered provider.
    ///
    /// This is negotiation metadata only. It grants no runtime readiness,
    /// egress, budget, rule, tool, or provider-call authority. A host can use
    /// it to omit optional features such as visible reasoning summaries when
    /// the selected adapter does not support them.
    pub fn provider_capabilities(
        &self,
        provider_kind: &ProviderKind,
    ) -> Option<crate::ProviderCapabilities> {
        self.providers.get(provider_kind).and_then(|provider| {
            (provider.provider_kind() == *provider_kind).then(|| provider.capabilities())
        })
    }

    /// Whether the exact registered provider freezes its retained-session tool surface.
    pub(crate) fn provider_freezes_session_tool_surface(
        &self,
        provider_kind: &ProviderKind,
    ) -> bool {
        self.providers.get(provider_kind).is_some_and(|provider| {
            provider.provider_kind() == *provider_kind && provider.freezes_session_tool_surface()
        })
    }

    /// Starts constructing a runtime.
    pub fn builder() -> AiRuntimeBuilder {
        AiRuntimeBuilder::default()
    }

    /// Returns the runtime start gate.
    pub fn start_gate(&self) -> &AiRuntimeStartGate {
        &self.start_gate
    }

    /// Returns registered tool metadata. Exposure still requires a separate
    /// scope policy and the deployment maturity cap.
    pub fn tool_catalog(&self) -> &AiToolCatalog {
        &self.tool_catalog
    }

    pub(crate) fn bind_capability_broker(
        &self,
        broker: &crate::AiCapabilityDiscoveryBroker,
    ) -> crate::AiCapabilityDiscoveryBroker {
        broker
            .clone()
            .with_active_targets(self.tool_bridge.targets().clone())
            .with_active_capability_targets(self.active_capability_targets.clone())
    }

    /// Returns the installed dependent-effect policy for generated deletes,
    /// when the host installed one.
    pub fn dependent_effect_policy(&self) -> Option<&crate::AiDependentEffectPolicy> {
        self.dependent_effect_policy.as_ref()
    }

    /// Applies the installed dependent-effect policy to one registered
    /// generated mutation. Without an installed policy every mutation passes,
    /// as before the policy existed.
    fn permit_dependent_effects(
        &self,
        capability_id: &AiToolId,
        execution_policy: AiMutationExecutionPolicy,
    ) -> Result<(), AiError> {
        crate::dependent_effects::permit_generated_mutation(
            self.dependent_effect_policy.as_ref(),
            &self.tool_catalog,
            &self.generated_graphql_target_policy,
            capability_id,
            execution_policy,
        )
    }

    /// Returns registered proposal contracts.
    pub fn proposal_catalog(&self) -> &AiProposalCatalog {
        &self.proposal_catalog
    }

    /// Returns the immutable deployment maturity ceiling.
    pub fn maximum_tool_maturity(&self) -> ToolMaturity {
        self.maximum_tool_maturity
    }

    /// Returns the host application access policy used by session/service
    /// implementations.
    pub fn access_policy(&self) -> &Arc<dyn AiAccessPolicy> {
        &self.access_policy
    }

    /// Returns the configured credential/key indirection store.
    pub fn secret_store(&self) -> &Arc<dyn AiSecretStore> {
        &self.secret_store
    }

    /// Returns the configured conversational content protector.
    pub fn content_protector(&self) -> &Arc<dyn AiContentProtector> {
        &self.content_protector
    }

    /// Returns the current per-scope content-protection policy resolver.
    pub fn content_protection_policy_resolver(
        &self,
    ) -> &Arc<dyn AiContentProtectionPolicyResolver> {
        &self.content_protection_policy_resolver
    }

    pub(crate) async fn resolve_current_principal(
        &self,
        reference: &PrincipalReference,
    ) -> Result<agql_auth::ResolvedPrincipal, AiError> {
        crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            reference,
        )
        .await
        .map_err(|_| AiError::ReauthorizationFailed)
    }

    pub(crate) fn tool_media_resolver(
        &self,
        id: &str,
    ) -> Result<&Arc<dyn crate::AiToolResultMediaResolver>, AiError> {
        self.tool_result_media_resolvers
            .get(id)
            .ok_or(AiError::Forbidden)
    }

    pub(crate) fn preflight_tool_result_media(
        &self,
        descriptor: &AiToolDescriptor,
        kind: &ProviderKind,
    ) -> Result<(), AiError> {
        if (descriptor.result_media.is_some()
            || descriptor.maximum_classification >= crate::DataClassification::Restricted)
            && !self
                .providers
                .get(kind)
                .is_some_and(|provider| provider.supports_tool_result_source_delivery())
        {
            return Err(AiError::Forbidden);
        }
        if let Some(policy) = &descriptor.result_media {
            if !cfg!(feature = "tool-media-image") {
                return Err(AiError::Forbidden);
            }
            self.tool_media_resolver(policy.resolver_id())?;
            if !self.providers.get(kind).is_some_and(|provider| {
                provider.capabilities().image_input
                    && provider.supports_tool_result_image_policy(descriptor)
            }) {
                return Err(AiError::Forbidden);
            }
        }
        Ok(())
    }

    /// Hard deployment maximum classification for outbound egress.
    pub(crate) const fn deployment_egress_maximum_classification(
        &self,
    ) -> crate::DataClassification {
        self.deployment_egress.maximum_classification
    }

    /// Clamps a broker session's Changed predicate ceiling to the runtime's
    /// deployment egress boundary and never permits `Secret`.
    pub(crate) fn effective_changed_where_ceiling(
        &self,
        requested: crate::DataClassification,
    ) -> crate::DataClassification {
        let deployment = self
            .deployment_egress
            .maximum_classification
            .min(crate::DataClassification::Restricted);
        requested.min(deployment)
    }

    /// Applies deployment hard limits and scope policy to an exact egress
    /// manifest after current-principal rehydration.
    pub async fn authorize_egress(
        &self,
        principal_reference: &PrincipalReference,
        manifest: &AiEgressManifest,
    ) -> Result<AiEgressDecision, AiError> {
        if let Err(reason) = self.deployment_egress.evaluate(manifest) {
            return Ok(AiEgressDecision::deny(
                manifest,
                reason,
                "deployment-boundary",
                &principal_reference.subject,
            ));
        }
        let principal = crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            principal_reference,
        )
        .await
        .map_err(|_| AiError::ReauthorizationFailed)?;
        Ok(self.egress_policy.authorize(&principal, manifest).await)
    }

    pub(crate) async fn authorize_tool_source_egress(
        &self,
        principal_reference: &PrincipalReference,
        manifest: &AiEgressManifest,
        sources: &[crate::AiToolResultDisclosureContext],
    ) -> Result<AiEgressDecision, AiError> {
        if sources.iter().any(|source| {
            source.current_principal_reference() != principal_reference
                || !self.tool_catalog.descriptors().any(|descriptor| {
                    descriptor.fingerprint == source.execution_provenance().tool_fingerprint()
                })
        }) {
            return Err(AiError::EgressDenied);
        }
        if let Err(reason) = crate::tool_media::evaluate_tool_source_boundaries(
            &self.deployment_egress,
            &self.tool_result_egress_boundaries,
            manifest,
            sources,
        ) {
            return Ok(AiEgressDecision::deny(
                manifest,
                reason,
                "deployment-tool-source-boundary",
                &principal_reference.subject,
            ));
        }
        let principal = crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            principal_reference,
        )
        .await
        .map_err(|_| AiError::ReauthorizationFailed)?;
        Ok(self
            .egress_policy
            .authorize_tool_sources(&principal, manifest, sources)
            .await)
    }

    /// Executes an exact registered application tool through fresh host tool
    /// policy and the canonical current-principal request-context path.
    ///
    /// The returned result has passed the tool's static disclosure schema, but
    /// still requires a separate egress decision before external disclosure.
    ///
    /// # Errors
    ///
    /// Fails closed when the runtime is not ready, registration/arguments/
    /// maturity are stale, current tool policy denies, resolver execution
    /// fails, output limits are exceeded, or static disclosure validation
    /// fails.
    ///
    /// A mutation without approval must be explicitly classified as an automatic
    /// application write. Approval `None` alone never permits a mutation whose
    /// maturity or risk contradicts that classification.
    pub async fn execute_tool(
        &self,
        principal_reference: &PrincipalReference,
        tool_id: &AiToolId,
        request: ToolGraphqlRequest,
    ) -> Result<AiToolExecutionResult, AiError> {
        self.execute_tool_with_provenance(principal_reference, tool_id, request, None)
            .await
    }

    pub(crate) async fn execute_tool_with_provenance(
        &self,
        principal_reference: &PrincipalReference,
        tool_id: &AiToolId,
        request: ToolGraphqlRequest,
        provenance: Option<crate::AiToolExecutionProvenance>,
    ) -> Result<AiToolExecutionResult, AiError> {
        if !self.start_gate.is_ready() {
            return Err(AiError::RuntimeNotReady);
        }
        let (descriptor, disclosure_schema) = self.tool_catalog.validate_execution_request(
            tool_id,
            &request,
            self.maximum_tool_maturity,
        )?;
        if descriptor.approval != AiApprovalRule::None
            || (descriptor.operation_kind == AiToolOperationKind::Mutation
                && !is_automatic_application_mutation(descriptor))
        {
            return Err(AiError::Forbidden);
        }
        let mut registered =
            AiRegisteredToolExecutionBinding::static_operation(descriptor, &request)
                .map_err(Self::map_tool_execution_error)?;
        if let Some(provenance) = provenance {
            registered = registered
                .with_provenance(provenance, &request)
                .map_err(Self::map_tool_execution_error)?;
        }
        let (response, authorization) = self
            .tool_bridge
            .execute_with_binding(principal_reference, descriptor, request, registered)
            .await
            .map_err(Self::map_tool_execution_error)?;
        self.finish_tool_execution(descriptor, disclosure_schema, response, authorization)
    }

    /// Compiles and executes one registered automatic GraphQL query plan.
    ///
    /// The plan is closed and typed by the registered semantic capability.
    /// Compilation produces the exact server-authored document, variables,
    /// projection, disclosure contract, and fingerprints before the ordinary
    /// bridge rehydrates the principal and invokes current host policy. Merely
    /// registering the capability never makes this method succeed.
    ///
    /// # Errors
    ///
    /// Fails closed when readiness, capability/plan validation, target/schema
    /// binding, current host policy, ordinary resolver authorization, output
    /// limits, or disclosure evaluation fails.
    pub async fn execute_query_capability(
        &self,
        principal_reference: &PrincipalReference,
        capability_id: &AiToolId,
        capability_fingerprint: &str,
        plan: serde_json::Value,
        invocation: GraphqlInvocationContext,
    ) -> Result<AiToolExecutionResult, AiError> {
        if !self.start_gate.is_ready() {
            return Err(AiError::RuntimeNotReady);
        }
        let compiled = self.tool_catalog.compile_query_capability(
            capability_id,
            capability_fingerprint,
            plan,
        )?;
        let (descriptor, disclosure_schema, variables) = compiled.into_parts();
        if !self
            .generated_graphql_target_policy
            .allows_query(&descriptor)
            || descriptor.maturity > self.maximum_tool_maturity
            || descriptor.operation_kind != AiToolOperationKind::Query
            || descriptor.operation_domain != AiToolOperationDomain::Application
            || descriptor.approval != AiApprovalRule::None
            || !descriptor.idempotent
        {
            return Err(AiError::Forbidden);
        }
        let contract = descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Forbidden)?;
        let request = ToolGraphqlRequest {
            document: descriptor.document.clone(),
            operation_name: contract.operation_name.clone(),
            contract,
            variables,
            invocation,
        };
        let (response, authorization) = self
            .tool_bridge
            .execute_generated_query(
                principal_reference,
                capability_id,
                capability_fingerprint,
                &descriptor,
                request,
            )
            .await
            .map_err(Self::map_tool_execution_error)?;
        self.finish_tool_execution(&descriptor, &disclosure_schema, response, authorization)
    }

    /// Compiles and executes one registered automatic GraphQL query plan as a
    /// continuable keyset page.
    ///
    /// This is [`Self::execute_query_capability`] for a root that
    /// [`AiToolCatalog::query_capability_supports_continuation`] reports,
    /// with the same readiness, target-policy, host-policy, resolver
    /// authorization, output-limit and disclosure checks. The document also
    /// selects the connection's page info, which is removed from the response
    /// before disclosure and returned separately: the cursor it carries is
    /// server state and never part of the model-facing result. `after` is a
    /// cursor a previous page of the same plan returned; it only moves the
    /// position, and the resolver applies its authorization and row policy
    /// to every page.
    ///
    /// `final_admission`, when given, runs after host tool policy and the
    /// request context are built, immediately before the executor; a
    /// refusal fails the call before execution. The broker passes
    /// [`crate::AiCapabilityDiscoveryBroker::continuation_admission`] so a
    /// continuation that expired or was evicted meanwhile never executes.
    ///
    /// # Errors
    ///
    /// Fails closed as [`Self::execute_query_capability`] does, for a root
    /// without continuation, and for a response without its page info.
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_query_capability_page(
        &self,
        principal_reference: &PrincipalReference,
        capability_id: &AiToolId,
        capability_fingerprint: &str,
        plan: serde_json::Value,
        after: Option<&str>,
        invocation: GraphqlInvocationContext,
        final_admission: Option<&(dyn Fn() -> bool + Send + Sync)>,
    ) -> Result<(AiToolExecutionResult, crate::AiGraphqlQueryPageInfo), AiError> {
        if !self.start_gate.is_ready() {
            return Err(AiError::RuntimeNotReady);
        }
        let compiled = self.tool_catalog.compile_query_capability_page(
            capability_id,
            capability_fingerprint,
            plan,
            after,
        )?;
        if !compiled.is_page() {
            return Err(AiError::Forbidden);
        }
        let page = compiled.clone();
        let (descriptor, disclosure_schema, variables) = compiled.into_parts();
        if !self
            .generated_graphql_target_policy
            .allows_query(&descriptor)
            || descriptor.maturity > self.maximum_tool_maturity
            || descriptor.operation_kind != AiToolOperationKind::Query
            || descriptor.operation_domain != AiToolOperationDomain::Application
            || descriptor.approval != AiApprovalRule::None
            || !descriptor.idempotent
        {
            return Err(AiError::Forbidden);
        }
        let contract = descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Forbidden)?;
        let request = ToolGraphqlRequest {
            document: descriptor.document.clone(),
            operation_name: contract.operation_name.clone(),
            contract,
            variables,
            invocation,
        };
        let (mut response, authorization) = self
            .tool_bridge
            .execute_generated_query_admitted(
                principal_reference,
                capability_id,
                capability_fingerprint,
                &descriptor,
                request,
                final_admission,
            )
            .await
            .map_err(Self::map_tool_execution_error)?;
        let page_info = page
            .take_page_info(&mut response.data)
            .map_err(|_| AiError::ToolExecutionFailed)?
            .ok_or(AiError::ToolExecutionFailed)?;
        let result =
            self.finish_tool_execution(&descriptor, &disclosure_schema, response, authorization)?;
        Ok((result, page_info))
    }

    pub(crate) async fn preauthorize_query_capability(
        &self,
        principal_reference: &PrincipalReference,
        capability_id: &AiToolId,
        capability_fingerprint: &str,
        plan: serde_json::Value,
        invocation: GraphqlInvocationContext,
    ) -> Result<(), AiError> {
        if !self.start_gate.is_ready() {
            return Err(AiError::RuntimeNotReady);
        }
        let compiled = self.tool_catalog.compile_query_capability(
            capability_id,
            capability_fingerprint,
            plan,
        )?;
        let (descriptor, _, variables) = compiled.into_parts();
        if !self
            .generated_graphql_target_policy
            .allows_query(&descriptor)
            || descriptor.maturity > self.maximum_tool_maturity
            || descriptor.operation_kind != AiToolOperationKind::Query
            || descriptor.operation_domain != AiToolOperationDomain::Application
            || descriptor.approval != AiApprovalRule::None
            || !descriptor.idempotent
        {
            return Err(AiError::Forbidden);
        }
        let contract = descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Forbidden)?;
        let request = ToolGraphqlRequest {
            document: descriptor.document.clone(),
            operation_name: contract.operation_name.clone(),
            contract,
            variables,
            invocation,
        };
        let (_, authorization) = self
            .tool_bridge
            .preauthorize(principal_reference, &descriptor, &request)
            .await
            .map_err(Self::map_tool_execution_error)?;
        if authorization.approval_requirement() != AiApprovalRule::None {
            return Err(AiError::Forbidden);
        }
        Ok(())
    }

    /// Compiles and target-policy admits one registered classified mutation.
    ///
    /// The returned value is not authority and cannot execute by itself. It
    /// binds the exact provider capability, closed plan, target, active
    /// finished SDL, semantic catalogue, document, variables, and disclosure
    /// contract for subsequent durable automatic or supervised handling.
    ///
    /// # Errors
    ///
    /// Fails closed for readiness, capability/plan drift, a disabled exact
    /// target binding, prohibited classification, or maturity mismatch.
    pub fn prepare_mutation_capability(
        &self,
        capability_id: &AiToolId,
        capability_fingerprint: &str,
        plan: serde_json::Value,
        invocation: GraphqlInvocationContext,
    ) -> Result<AiPreparedGraphqlMutation, AiError> {
        if !self.start_gate.is_ready() {
            return Err(AiError::RuntimeNotReady);
        }
        let argument_hash = crate::canonical_json_hash(&plan);
        let compiled = self.tool_catalog.compile_mutation_capability(
            capability_id,
            capability_fingerprint,
            plan,
        )?;
        let execution_policy = compiled.execution_policy();
        let plan_fingerprint = compiled.plan_fingerprint().to_owned();
        let compiled_capability_fingerprint = compiled.capability_fingerprint().to_owned();
        let (compiled_policy, descriptor, disclosure_schema, variables) = compiled.into_parts();
        if execution_policy != compiled_policy
            || compiled_capability_fingerprint != capability_fingerprint
            || descriptor.maturity > self.maximum_tool_maturity
            || !self
                .generated_graphql_target_policy
                .allows_mutation(&descriptor, execution_policy)
        {
            return Err(AiError::Forbidden);
        }
        // Refuse a delete with a prohibited or unproven dependent effect
        // before any approval is requested for it.
        self.permit_dependent_effects(capability_id, execution_policy)?;
        let contract = descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Forbidden)?;
        let request = ToolGraphqlRequest {
            document: descriptor.document.clone(),
            operation_name: contract.operation_name.clone(),
            contract,
            variables,
            invocation,
        };
        Ok(AiPreparedGraphqlMutation {
            execution_policy,
            capability_fingerprint: compiled_capability_fingerprint,
            plan_fingerprint,
            argument_hash,
            descriptor,
            disclosure_schema,
            request,
        })
    }

    /// Rehydrates and evaluates current host policy for one exact prepared
    /// mutation without executing it.
    ///
    /// # Errors
    ///
    /// Fails closed for target-policy drift or fresh-principal/policy denial.
    pub async fn preauthorize_prepared_mutation(
        &self,
        principal_reference: &PrincipalReference,
        prepared: &AiPreparedGraphqlMutation,
    ) -> Result<AiToolPreauthorization, AiError> {
        self.validate_prepared_mutation(prepared)?;
        let (principal, authorization) = self
            .tool_bridge
            .preauthorize(principal_reference, &prepared.descriptor, &prepared.request)
            .await
            .map_err(|_| AiError::Forbidden)?;
        Ok(AiToolPreauthorization {
            principal,
            approval_requirement: effective_approval_requirement(
                &prepared.descriptor,
                &authorization,
            ),
            tool_fingerprint: prepared.descriptor.fingerprint.clone(),
            policy_version: authorization.policy_version,
            authorization_state_digest: authorization.authorization_state_digest,
        })
    }

    pub(crate) async fn preauthorize_compiled_subscription(
        &self,
        principal_reference: &PrincipalReference,
        descriptor: &AiToolDescriptor,
        request: &ToolGraphqlRequest,
    ) -> Result<AiToolPreauthorization, AiError> {
        if !self.start_gate.is_ready()
            || !self
                .generated_graphql_target_policy
                .allows_subscription(descriptor)
            || descriptor.maturity > self.maximum_tool_maturity
            || descriptor.graphql_contract.as_ref() != Some(&request.contract)
        {
            return Err(AiError::Forbidden);
        }
        let (principal, authorization) = self
            .tool_bridge
            .preauthorize(principal_reference, descriptor, request)
            .await
            .map_err(|_| AiError::Forbidden)?;
        Ok(AiToolPreauthorization {
            principal,
            approval_requirement: effective_approval_requirement(descriptor, &authorization),
            tool_fingerprint: descriptor.fingerprint.clone(),
            policy_version: authorization.policy_version,
            authorization_state_digest: authorization.authorization_state_digest,
        })
    }

    pub(crate) fn validate_compiled_subscription_event(
        &self,
        descriptor: &AiToolDescriptor,
        disclosure_schema: &crate::AiDisclosureSchema,
        response: ToolGraphqlResponse,
        authorization: &AiToolPreauthorization,
    ) -> Result<AiToolExecutionResult, AiError> {
        if !self
            .generated_graphql_target_policy
            .allows_subscription(descriptor)
            || descriptor.maturity > self.maximum_tool_maturity
            || authorization.tool_fingerprint != descriptor.fingerprint
            || response.error_codes.len() > 32
            || response.error_codes.iter().any(|code| {
                code.is_empty()
                    || code.len() > 100
                    || !code.bytes().all(|byte| {
                        byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_'
                    })
            })
            || response
                .application_audit_ref
                .as_ref()
                .is_some_and(|reference| {
                    reference.is_empty()
                        || reference.len() > 1_024
                        || !reference.bytes().all(|byte| byte.is_ascii_graphic())
                })
        {
            return Err(AiError::ToolExecutionFailed);
        }
        let response_bytes = serde_json::to_vec(&response.data)
            .map_err(|_| AiError::ToolExecutionFailed)?
            .len() as u64;
        if response_bytes > descriptor.maximum_result_bytes {
            return Err(AiError::ResultBudgetExceeded);
        }
        let mut disclosure = disclosure_schema
            .evaluate_graphql_with_record_limit(&response.data, descriptor.maximum_result_records)
            .map_err(Self::map_disclosure_error)?;
        if let Some(media) = &descriptor.result_media {
            disclosure.maximum_classification = disclosure
                .maximum_classification
                .max(media.classification());
        }
        Ok(AiToolExecutionResult {
            response,
            disclosure,
            tool_fingerprint: descriptor.fingerprint.clone(),
            policy_version: authorization.policy_version.clone(),
            authorization_state_digest: authorization.authorization_state_digest.clone(),
        })
    }

    /// Executes one exact classified automatic mutation under fresh authority.
    ///
    /// Durable callers must persist a pre-effect checkpoint before invoking
    /// this method. Any timeout, execution error, or post-call persistence
    /// ambiguity must converge the owning run to `RecoveryRequired` and must
    /// never automatically replay the mutation.
    ///
    /// # Errors
    ///
    /// Fails closed for a non-automatic classification, target drift, current
    /// policy/resolver denial, or bounded disclosure failure.
    pub async fn execute_prepared_automatic_mutation(
        &self,
        principal_reference: &PrincipalReference,
        prepared: AiPreparedGraphqlMutation,
    ) -> Result<AiToolExecutionResult, AiError> {
        self.execute_prepared_automatic_mutation_admitted(principal_reference, prepared, None)
            .await
    }

    /// [`Self::execute_prepared_automatic_mutation`] with a final admission
    /// checked after principal rehydration, host tool policy and request
    /// context construction, immediately before the executor.
    pub(crate) async fn execute_prepared_automatic_mutation_admitted(
        &self,
        principal_reference: &PrincipalReference,
        prepared: AiPreparedGraphqlMutation,
        final_admission: Option<&dyn crate::execution::AiFinalAdmission>,
    ) -> Result<AiToolExecutionResult, AiError> {
        self.validate_prepared_mutation(&prepared)?;
        if prepared.execution_policy != AiMutationExecutionPolicy::Automatic {
            return Err(AiError::Forbidden);
        }
        let effect_guard = self.mutation_effect_guard(&prepared)?;
        let (response, authorization) = self
            .tool_bridge
            .execute_generated_mutation(
                principal_reference,
                &prepared.descriptor.id,
                &prepared.capability_fingerprint,
                &prepared.descriptor,
                prepared.request,
                effect_guard,
                final_admission,
            )
            .await
            .map_err(Self::map_tool_execution_error)?;
        self.finish_tool_execution(
            &prepared.descriptor,
            &prepared.disclosure_schema,
            response,
            authorization,
        )
    }

    /// Executes one exact prepared mutation after one-shot approval consumption.
    ///
    /// # Errors
    ///
    /// Fails closed for a changed compiled plan/target, stale approval binding,
    /// non-supervised classification, changed fresh authority, resolver
    /// ambiguity, or disclosure failure.
    pub async fn execute_approved_prepared_mutation(
        &self,
        principal_reference: &PrincipalReference,
        prepared: AiPreparedGraphqlMutation,
        approval: &ConsumedAiApproval,
        binding: &AiApprovalBinding,
    ) -> Result<AiToolExecutionResult, AiError> {
        self.execute_approved_prepared_mutation_admitted(
            principal_reference,
            prepared,
            approval,
            binding,
            None,
        )
        .await
    }

    /// [`Self::execute_approved_prepared_mutation`] with a final admission
    /// checked after principal rehydration, bound host tool policy and
    /// request context construction, immediately before the executor.
    pub(crate) async fn execute_approved_prepared_mutation_admitted(
        &self,
        principal_reference: &PrincipalReference,
        prepared: AiPreparedGraphqlMutation,
        approval: &ConsumedAiApproval,
        binding: &AiApprovalBinding,
        final_admission: Option<&dyn crate::execution::AiFinalAdmission>,
    ) -> Result<AiToolExecutionResult, AiError> {
        self.validate_prepared_mutation(&prepared)?;
        if !approved_prepared_mutation_matches(principal_reference, &prepared, approval, binding) {
            return Err(AiError::Forbidden);
        }
        let effect_guard = self.mutation_effect_guard(&prepared)?;
        approval.claim_execution()?;
        let registered = AiRegisteredToolExecutionBinding::generated_mutation(
            &prepared.descriptor.id,
            &prepared.capability_fingerprint,
            &prepared.descriptor,
            &prepared.request,
        )
        .map_err(|_| AiError::Forbidden)?;
        let (response, authorization) = self
            .tool_bridge
            .execute_registered_bound(
                principal_reference,
                &prepared.descriptor,
                prepared.request,
                registered,
                &binding.policy_version,
                &binding.authorization_state_digest,
                effect_guard,
                final_admission,
            )
            .await
            .map_err(Self::map_tool_execution_error)?;
        self.finish_tool_execution(
            &prepared.descriptor,
            &prepared.disclosure_schema,
            response,
            authorization,
        )
    }

    /// Builds the ORM effect guard for one prepared generated delete.
    ///
    /// Returns `None` when no dependent-effect policy is installed or the
    /// mutation is not a generated delete. With a policy installed, a delete
    /// whose capability, root entity or declaration cannot be found fails
    /// closed rather than executing unguarded.
    fn mutation_effect_guard(
        &self,
        prepared: &AiPreparedGraphqlMutation,
    ) -> Result<Option<graphql_orm::graphql::orm::DependentDeleteGuard>, AiError> {
        use graphql_orm::graphql::orm::{DependentDeleteEffect, DependentDeleteGuard};
        use graphql_orm_operation_catalog::GeneratedGraphqlOperationCategory as Category;

        let Some(policy) = self.dependent_effect_policy.as_ref() else {
            return Ok(None);
        };
        let capability = self
            .tool_catalog
            .mutation_capability(&prepared.descriptor.id)
            .ok_or(AiError::Forbidden)?;
        let is_delete = matches!(
            capability.generated_category(),
            Some(Category::Delete | Category::DeleteMany)
        );
        if !is_delete {
            return Ok(None);
        }
        let root = capability
            .generated_entity_name()
            .ok_or(AiError::Forbidden)?;
        let declared = policy
            .declared_effects(capability.target_id(), root)
            .ok_or(AiError::Forbidden)?;
        let effects = declared
            .iter()
            .map(|effect| {
                let entity = effect.entity().to_owned();
                let kind = match effect.effect() {
                    crate::AiDependentEffectKind::Delete => DependentDeleteEffect::Delete(entity),
                    crate::AiDependentEffectKind::SetNull { field } => {
                        DependentDeleteEffect::SetNull(entity, field.clone())
                    }
                };
                (kind, effect.maximum_rows())
            })
            .collect();
        Ok(Some(DependentDeleteGuard::new(root.to_owned(), effects)))
    }

    fn validate_prepared_mutation(
        &self,
        prepared: &AiPreparedGraphqlMutation,
    ) -> Result<(), AiError> {
        if !self.start_gate.is_ready()
            || prepared.descriptor.maturity > self.maximum_tool_maturity
            || !self
                .generated_graphql_target_policy
                .allows_mutation(&prepared.descriptor, prepared.execution_policy)
        {
            return Err(AiError::Forbidden);
        }
        // Checked again immediately before execution, so an approval granted
        // earlier cannot carry a delete past the current policy.
        self.permit_dependent_effects(&prepared.descriptor.id, prepared.execution_policy)
    }

    /// Rehydrates and evaluates current host tool policy for an exact
    /// registered request without invoking its resolver.
    ///
    /// The returned proof is suitable for canonical approval binding only. It
    /// does not replace ordinary resolver authorization or one-shot approval.
    ///
    /// # Errors
    ///
    /// Fails closed when the runtime is not ready, the descriptor/request is
    /// stale or above the deployment maturity cap, arguments are invalid, or
    /// current host tool policy denies the request.
    pub async fn preauthorize_tool(
        &self,
        principal_reference: &PrincipalReference,
        tool_id: &AiToolId,
        request: &ToolGraphqlRequest,
    ) -> Result<AiToolPreauthorization, AiError> {
        if !self.start_gate.is_ready() {
            return Err(AiError::RuntimeNotReady);
        }
        let (descriptor, _) = self.tool_catalog.validate_execution_request(
            tool_id,
            request,
            self.maximum_tool_maturity,
        )?;
        let (principal, authorization) = self
            .tool_bridge
            .preauthorize(principal_reference, descriptor, request)
            .await
            .map_err(Self::map_tool_execution_error)?;
        Ok(AiToolPreauthorization {
            principal,
            approval_requirement: effective_approval_requirement(descriptor, &authorization),
            tool_fingerprint: descriptor.fingerprint.clone(),
            policy_version: authorization.policy_version,
            authorization_state_digest: authorization.authorization_state_digest,
        })
    }

    /// Executes one exact application mutation after atomic consumption of its
    /// complete one-shot approval envelope. An originally automatic descriptor
    /// is accepted only while fresh host policy still requires one-shot approval.
    ///
    /// The bridge rehydrates and authorizes again, compares the newly computed
    /// policy version and authorization-state digest before invoking the
    /// resolver, then applies the same bounded static disclosure validation as
    /// an ordinary tool result. Approval never substitutes for the resolver's
    /// normal row/field/domain authorization.
    ///
    /// # Errors
    ///
    /// Fails closed for a stale consumption/binding, a non-supervised or
    /// non-one-shot descriptor, changed current policy/authorization state,
    /// resolver ambiguity, output-limit violations, or static disclosure
    /// failure.
    pub async fn execute_approved_tool(
        &self,
        principal_reference: &PrincipalReference,
        tool_id: &AiToolId,
        request: ToolGraphqlRequest,
        approval: &ConsumedAiApproval,
        binding: &AiApprovalBinding,
    ) -> Result<AiToolExecutionResult, AiError> {
        self.execute_approved_tool_with_provenance(
            principal_reference,
            tool_id,
            request,
            approval,
            binding,
            None,
        )
        .await
    }

    pub(crate) async fn execute_approved_tool_with_provenance(
        &self,
        principal_reference: &PrincipalReference,
        tool_id: &AiToolId,
        request: ToolGraphqlRequest,
        approval: &ConsumedAiApproval,
        binding: &AiApprovalBinding,
        provenance: Option<crate::AiToolExecutionProvenance>,
    ) -> Result<AiToolExecutionResult, AiError> {
        if !self.start_gate.is_ready()
            || approval.binding_hash() != binding.stable_hash()
            || approval.approval_id().0.is_nil()
        {
            return Err(AiError::Forbidden);
        }
        let (descriptor, disclosure_schema) = self.tool_catalog.validate_execution_request(
            tool_id,
            &request,
            self.maximum_tool_maturity,
        )?;
        let escalated_automatic = is_automatic_application_mutation(descriptor);
        if !(is_supervised_one_shot_mutation(descriptor) || escalated_automatic)
            || descriptor.fingerprint != binding.tool_fingerprint
            || descriptor.graphql_contract.as_ref() != Some(&binding.operation)
            || !approved_static_request_matches(principal_reference, &request, binding)
        {
            return Err(AiError::Forbidden);
        }
        let mut registered =
            AiRegisteredToolExecutionBinding::static_operation(descriptor, &request)
                .map_err(Self::map_tool_execution_error)?;
        if let Some(provenance) = provenance {
            let provenance = provenance
                .with_consumed_approval(approval, binding)
                .map_err(Self::map_tool_execution_error)?;
            registered = registered
                .with_provenance(provenance, &request)
                .map_err(Self::map_tool_execution_error)?;
        }
        approval.claim_execution()?;
        let (response, authorization) = self
            .tool_bridge
            .execute_registered_bound_requiring(
                principal_reference,
                descriptor,
                request,
                registered,
                &binding.policy_version,
                &binding.authorization_state_digest,
                escalated_automatic.then_some(AiApprovalRule::OneShot),
                None,
                None,
            )
            .await
            .map_err(Self::map_tool_execution_error)?;
        self.finish_tool_execution(descriptor, disclosure_schema, response, authorization)
    }

    fn finish_tool_execution(
        &self,
        descriptor: &AiToolDescriptor,
        disclosure_schema: &crate::AiDisclosureSchema,
        response: ToolGraphqlResponse,
        authorization: AiToolAuthorizationDecision,
    ) -> Result<AiToolExecutionResult, AiError> {
        if response.error_codes.len() > 32
            || response.error_codes.iter().any(|code| {
                code.is_empty()
                    || code.len() > 100
                    || !code.bytes().all(|byte| {
                        byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_'
                    })
            })
            || response
                .application_audit_ref
                .as_ref()
                .is_some_and(|reference| {
                    reference.is_empty()
                        || reference.len() > 1_024
                        || !reference.bytes().all(|byte| byte.is_ascii_graphic())
                })
        {
            return Err(AiError::ToolExecutionFailed);
        }
        let response_bytes = serde_json::to_vec(&response.data)
            .map_err(|_| AiError::ToolExecutionFailed)?
            .len() as u64;
        if response_bytes > descriptor.maximum_result_bytes {
            return Err(AiError::ResultBudgetExceeded);
        }
        let mut disclosure = disclosure_schema
            .evaluate_graphql_with_record_limit(&response.data, descriptor.maximum_result_records)
            .map_err(Self::map_disclosure_error)?;
        if let Some(media) = &descriptor.result_media {
            disclosure.maximum_classification = disclosure
                .maximum_classification
                .max(media.classification());
        }
        Ok(AiToolExecutionResult {
            response,
            disclosure,
            tool_fingerprint: descriptor.fingerprint.clone(),
            policy_version: authorization.policy_version,
            authorization_state_digest: authorization.authorization_state_digest,
        })
    }

    fn map_disclosure_error(error: crate::AiDisclosureError) -> AiError {
        match error {
            crate::AiDisclosureError::ListLimitExceeded
            | crate::AiDisclosureError::RecordLimitExceeded => AiError::ResultBudgetExceeded,
            _ => AiError::ToolExecutionFailed,
        }
    }

    fn map_tool_execution_error(error: ToolExecutionError) -> AiError {
        match error {
            ToolExecutionError::RejectedBeforeExecution(proof) => {
                AiError::ToolRejectedBeforeExecution(proof)
            }
            ToolExecutionError::Reauthorization => AiError::ReauthorizationFailed,
            ToolExecutionError::Authorization => AiError::Forbidden,
            ToolExecutionError::ResultBudgetExceeded => AiError::ResultBudgetExceeded,
            _ => AiError::ToolExecutionFailed,
        }
    }

    /// Calls a registered provider only after start readiness and exact egress
    /// authorization. Entity references permanently use unavailable markers,
    /// as in [`Self::dispatch_provider`].
    pub async fn stream_provider(
        &self,
        provider_kind: &ProviderKind,
        request: ModelRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        match self
            .dispatch_provider(provider_kind, request, context)
            .await
        {
            crate::AiProviderDispatchOutcome::Dispatched(stream) => Ok(stream),
            crate::AiProviderDispatchOutcome::RejectedBeforeDispatch(error)
            | crate::AiProviderDispatchOutcome::FailedAfterPossibleDispatch(error) => Err(error),
        }
    }

    /// Dispatches a provider request while preserving whether failure occurred
    /// before or after the transport uncertainty boundary.
    ///
    /// Entity references permanently use unavailable markers on this direct
    /// path because it has no rehydrated run principal. Use
    /// [`crate::AiProviderCallExecutor`] for current-principal resolution.
    pub async fn dispatch_provider(
        &self,
        provider_kind: &ProviderKind,
        request: ModelRequest,
        context: ProviderRequestContext,
    ) -> crate::AiProviderDispatchOutcome {
        self.dispatch_provider_request(provider_kind, request.into(), context)
            .await
    }

    /// Returns the registry that resolves per-message entity references, if
    /// the deployment installed one.
    pub const fn entity_reference_registry(&self) -> Option<&crate::AiEntityReferenceRegistry> {
        self.entity_references.as_ref()
    }

    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn install_entity_references_for_test(
        &mut self,
        registry: crate::AiEntityReferenceRegistry,
    ) {
        self.entity_references = Some(registry);
    }

    /// Builds the one value that may carry resolved reference data to a
    /// provider, for `principal`, now. Without a registry every reference
    /// becomes the unavailable marker.
    pub(crate) async fn resolve_dispatch_request(
        &self,
        principal: &agql_auth::AuthPrincipal,
        scope: &crate::AiScope,
        request: ModelRequest,
    ) -> crate::ModelDispatchRequest {
        crate::ModelDispatchRequest::resolve(
            self.entity_references.as_ref(),
            principal,
            scope,
            request,
        )
        .await
    }

    pub(crate) async fn admit_context_compaction(
        &self,
        principal: &agql_auth::AuthPrincipal,
        selection: &crate::AiSessionExecutionSelection,
        manifest: &crate::AiEgressManifest,
        request: &ModelRequest,
    ) -> Result<Arc<dyn AiProvider>, AiError> {
        let kind = selection.provider_kind();
        let admission = self
            .compaction_admission
            .get(&kind)
            .ok_or(AiError::SessionExecutionUnavailable)?;
        if admission.profile_id != selection.profile_id()
            || manifest.provider_profile_id != selection.profile_id()
            || manifest.provider_kind != kind.as_str()
            || request.model != selection.model()
            || request.reasoning_effort != selection.reasoning_effort()
        {
            return Err(AiError::SessionExecutionUnavailable);
        }
        crate::session_execution::resolve_exact(
            admission.resolver.as_ref(),
            principal,
            &manifest.scope,
            Some(&selection.as_input()),
        )
        .await?;
        let provider = self
            .providers
            .get(&kind)
            .ok_or(AiError::SessionExecutionUnavailable)?;
        let approved = admission
            .resolver
            .compaction_provider(selection)
            .ok_or(AiError::SessionExecutionUnavailable)?;
        if !Arc::ptr_eq(provider, &approved) {
            return Err(AiError::SessionExecutionUnavailable);
        }
        provider
            .capabilities()
            .validate_reasoning_effort(selection.model(), selection.reasoning_effort())
            .map_err(|_| AiError::SessionExecutionUnavailable)?;
        Ok(approved)
    }

    fn validate_provider_tool_bindings(&self, request: &ModelRequest) -> Result<(), ProviderError> {
        for definition in &request.tools {
            self.tool_catalog
                .validate_offered_tool_binding(definition, self.tool_bridge.targets())
                .map_err(|_| ProviderError::Rejected)?;
        }
        Ok(())
    }

    pub(crate) async fn dispatch_provider_request(
        &self,
        provider_kind: &ProviderKind,
        dispatch: crate::ModelDispatchRequest,
        mut context: ProviderRequestContext,
    ) -> crate::AiProviderDispatchOutcome {
        let request = dispatch.request();
        let local = || {
            if !self.start_gate.is_ready() {
                return Err(ProviderError::InvalidConfiguration(
                    "AI runtime is not ready".to_owned(),
                ));
            }
            context.validate_request(provider_kind, request)?;
            self.validate_provider_tool_bindings(request)?;
            let provider = self
                .providers
                .get(provider_kind)
                .ok_or(ProviderError::Unsupported)?;
            if provider.provider_kind() != *provider_kind {
                return Err(ProviderError::InvalidConfiguration(
                    "provider registry kind mismatch".to_owned(),
                ));
            }
            if !context.retained_tool_result_images().is_empty()
                && (!provider.capabilities().image_input || !provider.supports_tool_result_images())
            {
                return Err(ProviderError::ToolSourceUnavailable);
            }
            if context.tool_source_delivery_check().is_some()
                && !provider.supports_tool_result_source_delivery()
            {
                return Err(ProviderError::ToolSourceUnavailable);
            }
            provider
                .capabilities()
                .validate_reasoning_effort(&request.model, request.reasoning_effort)?;
            Ok(provider)
        };
        match local() {
            Ok(provider) => {
                if let Err(error) = context.authorize_runtime_dispatch(provider).await {
                    return crate::AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
                }
                provider.dispatch(dispatch, context).await
            }
            Err(error) => crate::AiProviderDispatchOutcome::RejectedBeforeDispatch(error),
        }
    }

    /// Calls a registered provider with a coordinator-owned in-flight dynamic
    /// application-tool responder.
    ///
    /// The responder is authority only for the exact current tool request and
    /// remains outside the provider process. Ordinary providers fail closed
    /// through their default implementation. Entity references permanently
    /// use unavailable markers, as in [`Self::dispatch_provider`].
    ///
    /// # Errors
    ///
    /// Returns a provider error for readiness, registration, egress, request,
    /// capability, or adapter failure.
    pub async fn stream_provider_with_dynamic_tools(
        &self,
        provider_kind: &ProviderKind,
        request: ModelRequest,
        context: ProviderRequestContext,
        responder: Arc<dyn crate::ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        match self
            .dispatch_provider_with_dynamic_tools(provider_kind, request, context, responder)
            .await
        {
            crate::AiProviderDispatchOutcome::Dispatched(stream) => Ok(stream),
            crate::AiProviderDispatchOutcome::RejectedBeforeDispatch(error)
            | crate::AiProviderDispatchOutcome::FailedAfterPossibleDispatch(error) => Err(error),
        }
    }

    /// Dynamic-tool counterpart of [`Self::dispatch_provider`]. Entity
    /// references permanently use unavailable markers because the responder
    /// grants no run principal for inference.
    pub async fn dispatch_provider_with_dynamic_tools(
        &self,
        provider_kind: &ProviderKind,
        request: ModelRequest,
        context: ProviderRequestContext,
        responder: Arc<dyn crate::ProviderDynamicToolResponder>,
    ) -> crate::AiProviderDispatchOutcome {
        self.dispatch_provider_request_with_dynamic_tools(
            provider_kind,
            request.into(),
            context,
            responder,
        )
        .await
    }

    pub(crate) async fn dispatch_provider_request_with_dynamic_tools(
        &self,
        provider_kind: &ProviderKind,
        dispatch: crate::ModelDispatchRequest,
        mut context: ProviderRequestContext,
        responder: Arc<dyn crate::ProviderDynamicToolResponder>,
    ) -> crate::AiProviderDispatchOutcome {
        let request = dispatch.request();
        let local = || {
            if !self.start_gate.is_ready() {
                return Err(ProviderError::InvalidConfiguration(
                    "AI runtime is not ready".to_owned(),
                ));
            }
            context.validate_request(provider_kind, request)?;
            self.validate_provider_tool_bindings(request)?;
            let provider = self
                .providers
                .get(provider_kind)
                .ok_or(ProviderError::Unsupported)?;
            if provider.provider_kind() != *provider_kind {
                return Err(ProviderError::InvalidConfiguration(
                    "provider registry kind mismatch".to_owned(),
                ));
            }
            for definition in &request.tools {
                let id = AiToolId::parse(definition.tool_id.clone())
                    .map_err(|_| ProviderError::Rejected)?;
                if let Some(descriptor) = self.tool_catalog.descriptor(&id) {
                    // Admission of a declared protected result requires the actual adapter's
                    // final source guards before launch. The owning callback repeats this
                    // check before any effect; ordinary definitions need no media capability.
                    self.preflight_tool_result_media(descriptor, provider_kind)
                        .map_err(|_| ProviderError::Unsupported)?;
                }
            }
            if !context.retained_tool_result_images().is_empty()
                && (!provider.capabilities().image_input || !provider.supports_tool_result_images())
            {
                return Err(ProviderError::ToolSourceUnavailable);
            }
            if context.tool_source_delivery_check().is_some()
                && !provider.supports_tool_result_source_delivery()
            {
                return Err(ProviderError::ToolSourceUnavailable);
            }
            provider
                .capabilities()
                .validate_reasoning_effort(&request.model, request.reasoning_effort)?;
            Ok(provider)
        };
        match local() {
            Ok(provider) => {
                if let Err(error) = context.authorize_runtime_dispatch(provider).await {
                    return crate::AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
                }
                provider
                    .dispatch_with_dynamic_tools(dispatch, context, responder)
                    .await
            }
            Err(error) => crate::AiProviderDispatchOutcome::RejectedBeforeDispatch(error),
        }
    }

    pub(crate) async fn create_empty_provider_session(
        &self,
        provider_kind: &ProviderKind,
        binding: &crate::AiProviderRunBinding,
        descriptor: &crate::AiProviderSessionDescriptor,
        request: &ModelRequest,
    ) -> Result<crate::AiProviderSessionCursor, ProviderError> {
        if !self.start_gate.is_ready() || descriptor.provider_kind() != provider_kind {
            return Err(ProviderError::Rejected);
        }
        self.validate_provider_tool_bindings(request)?;
        let provider = self
            .providers
            .get(provider_kind)
            .ok_or(ProviderError::Unsupported)?;
        if provider.provider_kind() != *provider_kind {
            return Err(ProviderError::InvalidConfiguration(
                "provider registry kind mismatch".to_owned(),
            ));
        }
        provider
            .capabilities()
            .validate_reasoning_effort(&request.model, request.reasoning_effort)?;
        provider
            .create_empty_session(binding, descriptor, request)
            .await
    }

    pub(crate) async fn discard_empty_provider_session(
        &self,
        provider_kind: &ProviderKind,
        binding: &crate::AiProviderRunBinding,
        descriptor: &crate::AiProviderSessionDescriptor,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        let provider = self
            .providers
            .get(provider_kind)
            .ok_or(ProviderError::Unsupported)?;
        if provider.provider_kind() != *provider_kind || descriptor.provider_kind() != provider_kind
        {
            return Err(ProviderError::Rejected);
        }
        provider
            .discard_empty_session(binding, descriptor, cursor)
            .await
    }

    /// Interrupts one exact run-scoped provider resource after the caller has
    /// observed authoritative durable cancellation or lease loss.
    ///
    /// Ordinary stateless providers return an inert `NotActive` outcome. This
    /// method deliberately remains available while the runtime start gate is
    /// closing so managed shutdown can still terminate local process trees.
    ///
    /// # Errors
    ///
    /// Returns a provider error when the registered kind is absent/mismatched
    /// or bounded interruption fails.
    pub async fn interrupt_provider_run(
        &self,
        provider_kind: &ProviderKind,
        binding: &crate::AiProviderRunBinding,
    ) -> Result<crate::AiProviderRunInterruptOutcome, ProviderError> {
        let provider = self
            .providers
            .get(provider_kind)
            .ok_or(ProviderError::Unsupported)?;
        if provider.provider_kind() != *provider_kind {
            return Err(ProviderError::InvalidConfiguration(
                "provider registry kind mismatch".to_owned(),
            ));
        }
        provider.interrupt_run(binding).await
    }

    /// Closes one exact run-scoped provider resource.
    ///
    /// The reason is process lifecycle metadata and cannot alter the durable
    /// run state. Close remains callable after the runtime start gate closes.
    ///
    /// # Errors
    ///
    /// Returns a provider error when the registered kind is absent/mismatched
    /// or bounded resource shutdown cannot be confirmed.
    pub async fn close_provider_run(
        &self,
        provider_kind: &ProviderKind,
        binding: &crate::AiProviderRunBinding,
        reason: crate::AiProviderRunCloseReason,
    ) -> Result<crate::AiProviderRunCloseOutcome, ProviderError> {
        let provider = self
            .providers
            .get(provider_kind)
            .ok_or(ProviderError::Unsupported)?;
        if provider.provider_kind() != *provider_kind {
            return Err(ProviderError::InvalidConfiguration(
                "provider registry kind mismatch".to_owned(),
            ));
        }
        provider.close_run(binding, reason).await
    }

    /// Requests interruption from every registered adapter for one exact run.
    ///
    /// Request-scoped adapters return `NotActive`; a stateful adapter may own
    /// an exact process or provider thread for the binding. Every adapter is
    /// visited even if an earlier adapter reports an error, so a configuration
    /// fault cannot suppress cleanup of a later local process.
    ///
    /// # Errors
    ///
    /// Returns the first non-sensitive provider error after attempting every
    /// registered adapter.
    pub async fn interrupt_all_provider_runs(
        &self,
        binding: &crate::AiProviderRunBinding,
    ) -> Result<u64, ProviderError> {
        self.interrupt_provider_runs(binding)
            .await
            .map(|(requested, _)| requested)
    }

    /// Requests interruption and reports the aggregate settlement proof.
    ///
    /// This is the proof-carrying counterpart to
    /// [`Self::interrupt_all_provider_runs`]. It visits the same complete
    /// adapter set, but returns what those adapters proved rather than the
    /// count that accepted the request. Aggregation is fail-closed: one adapter
    /// that merely acknowledged keeps the whole result
    /// [`crate::AiRunInterruptSettlement::RequestedUnsettled`], and settlement
    /// still needs the caller's durable evidence through
    /// [`crate::AiRunInterruptSettlement::with_durable_turn_evidence`].
    ///
    /// # Errors
    ///
    /// Returns the first non-sensitive provider error after attempting every
    /// registered adapter.
    pub async fn interrupt_all_provider_runs_with_settlement(
        &self,
        binding: &crate::AiProviderRunBinding,
    ) -> Result<crate::AiRunInterruptSettlement, ProviderError> {
        self.interrupt_provider_runs(binding)
            .await
            .map(|(_, settlement)| settlement)
    }

    async fn interrupt_provider_runs(
        &self,
        binding: &crate::AiProviderRunBinding,
    ) -> Result<(u64, crate::AiRunInterruptSettlement), ProviderError> {
        let mut requested = 0_u64;
        let mut settlement = crate::AiRunInterruptSettlement::NotActive;
        let mut first_error = None;
        for (kind, provider) in &self.providers {
            if provider.provider_kind() != *kind {
                first_error.get_or_insert_with(|| {
                    ProviderError::InvalidConfiguration(
                        "provider registry kind mismatch".to_owned(),
                    )
                });
                continue;
            }
            match provider.interrupt_run(binding).await {
                Ok(outcome) => {
                    if matches!(
                        outcome,
                        crate::AiProviderRunInterruptOutcome::Requested
                            | crate::AiProviderRunInterruptOutcome::RequestedSettled
                    ) {
                        requested = requested.saturating_add(1);
                    }
                    settlement = settlement.fold_provider_outcome(outcome);
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        first_error.map_or(Ok((requested, settlement)), Err)
    }

    /// Closes every registered adapter resource for one exact run binding.
    ///
    /// This is the terminal cleanup counterpart to
    /// [`Self::interrupt_all_provider_runs`]. Every adapter is visited and a
    /// stateful adapter must retain its synchronous kill-on-drop fallback.
    ///
    /// # Errors
    ///
    /// Returns the first non-sensitive provider error after attempting every
    /// registered adapter.
    pub async fn close_all_provider_runs(
        &self,
        binding: &crate::AiProviderRunBinding,
        reason: crate::AiProviderRunCloseReason,
    ) -> Result<u64, ProviderError> {
        let mut closed = 0_u64;
        let mut first_error = None;
        for (kind, provider) in &self.providers {
            if provider.provider_kind() != *kind {
                first_error.get_or_insert_with(|| {
                    ProviderError::InvalidConfiguration(
                        "provider registry kind mismatch".to_owned(),
                    )
                });
                continue;
            }
            match provider.close_run(binding, reason).await {
                Ok(crate::AiProviderRunCloseOutcome::Closed) => {
                    closed = closed.saturating_add(1);
                }
                Ok(crate::AiProviderRunCloseOutcome::NotActive) => {}
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        first_error.map_or(Ok(closed), Err)
    }

    /// Starts a registered provider background response after runtime,
    /// capability, budget, and exact egress validation.
    ///
    /// Entity references permanently use unavailable markers because this
    /// API has no rehydrated run principal. The ORM background-submission
    /// service resolves references after rehydrating and authorizing the run.
    ///
    /// # Errors
    ///
    /// Returns a provider error when the runtime is closed, the provider is
    /// absent or mismatched, background processing is unsupported, or any
    /// request proof fails closed.
    pub async fn submit_provider_background(
        &self,
        provider_kind: &ProviderKind,
        request: ModelRequest,
        context: ProviderRequestContext,
        binding: ProviderBackgroundBinding,
    ) -> Result<ProviderBackgroundSubmission, ProviderError> {
        self.submit_provider_background_request(provider_kind, request.into(), context, binding)
            .await
    }

    pub(crate) async fn submit_provider_background_request(
        &self,
        provider_kind: &ProviderKind,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        binding: ProviderBackgroundBinding,
    ) -> Result<ProviderBackgroundSubmission, ProviderError> {
        let request = dispatch.request();
        if !self.start_gate.is_ready() {
            return Err(ProviderError::InvalidConfiguration(
                "AI runtime is not ready".to_owned(),
            ));
        }
        context.validate_request(provider_kind, request)?;
        self.validate_provider_tool_bindings(request)?;
        let provider = self
            .providers
            .get(provider_kind)
            .ok_or(ProviderError::Unsupported)?;
        if provider.provider_kind() != *provider_kind {
            return Err(ProviderError::InvalidConfiguration(
                "provider registry kind mismatch".to_owned(),
            ));
        }
        let capabilities = provider.capabilities();
        capabilities.validate_reasoning_effort(&request.model, request.reasoning_effort)?;
        if !capabilities.background {
            return Err(ProviderError::Unsupported);
        }
        provider.submit_background(dispatch, context, binding).await
    }

    /// Retrieves one exactly bound provider background response after runtime,
    /// capability, and current egress validation.
    ///
    /// # Errors
    ///
    /// Returns a provider error when the runtime is closed, the provider is
    /// absent or mismatched, background processing is unsupported, or the
    /// exact retrieval proof fails closed.
    pub async fn retrieve_provider_background(
        &self,
        provider_kind: &ProviderKind,
        binding: ProviderBackgroundRetrievalBinding,
        context: ProviderBackgroundRetrievalContext,
    ) -> Result<ProviderBackgroundObservation, ProviderError> {
        if !self.start_gate.is_ready() {
            return Err(ProviderError::InvalidConfiguration(
                "AI runtime is not ready".to_owned(),
            ));
        }
        let provider = self
            .providers
            .get(provider_kind)
            .ok_or(ProviderError::Unsupported)?;
        if provider.provider_kind() != *provider_kind {
            return Err(ProviderError::InvalidConfiguration(
                "provider registry kind mismatch".to_owned(),
            ));
        }
        if !provider.capabilities().background {
            return Err(ProviderError::Unsupported);
        }
        provider.retrieve_background(binding, context).await
    }
}

fn approved_prepared_mutation_matches(
    principal_reference: &PrincipalReference,
    prepared: &AiPreparedGraphqlMutation,
    approval: &ConsumedAiApproval,
    binding: &AiApprovalBinding,
) -> bool {
    approved_request_binding_matches(principal_reference, &prepared.request, binding)
        && prepared.argument_hash() == binding.argument_hash
        && prepared.execution_policy == AiMutationExecutionPolicy::ApprovalRequired
        && approval.binding_hash() == binding.stable_hash()
        && !approval.approval_id().0.is_nil()
        && prepared.capability_fingerprint == binding.tool_fingerprint
        && prepared.descriptor.graphql_contract.as_ref() == Some(&binding.operation)
}

fn effective_approval_requirement(
    descriptor: &AiToolDescriptor,
    authorization: &AiToolAuthorizationDecision,
) -> AiApprovalRule {
    if descriptor.approval == AiApprovalRule::None {
        authorization.approval_requirement()
    } else {
        descriptor.approval
    }
}

fn approved_static_request_matches(
    principal_reference: &PrincipalReference,
    request: &ToolGraphqlRequest,
    binding: &AiApprovalBinding,
) -> bool {
    approved_request_binding_matches(principal_reference, request, binding)
        && crate::tools::canonical_json_digest(&request.variables) == binding.argument_hash
}

fn approved_request_binding_matches(
    principal_reference: &PrincipalReference,
    request: &ToolGraphqlRequest,
    binding: &AiApprovalBinding,
) -> bool {
    request.invocation.tool_call_id == binding.tool_call_id
        && request.invocation.scope == binding.scope
        && request.invocation.delegation_reference == binding.delegation_reference
        && principal_reference.actor_subject == binding.delegated_actor_subject
        && AiApprovalBinding::principal_fingerprint(principal_reference)
            == binding.principal_reference_fingerprint
}

pub(crate) fn is_automatic_application_mutation(descriptor: &AiToolDescriptor) -> bool {
    descriptor.operation_kind == AiToolOperationKind::Mutation
        && descriptor.operation_domain == AiToolOperationDomain::Application
        && descriptor.maturity == ToolMaturity::AutonomousWrite
        && descriptor.approval == AiApprovalRule::None
        && matches!(
            descriptor.risk,
            crate::AiToolRisk::LowRiskWrite | crate::AiToolRisk::NonIdempotentWrite
        )
}

fn is_supervised_one_shot_mutation(descriptor: &AiToolDescriptor) -> bool {
    descriptor.operation_kind == crate::AiToolOperationKind::Mutation
        && descriptor.operation_domain == crate::AiToolOperationDomain::Application
        && descriptor.maturity == ToolMaturity::SupervisedWrite
        && descriptor.approval == AiApprovalRule::OneShot
        && matches!(
            descriptor.risk,
            crate::AiToolRisk::LowRiskWrite
                | crate::AiToolRisk::NonIdempotentWrite
                | crate::AiToolRisk::HighImpact
        )
}

#[cfg(all(test, feature = "sqlite"))]
mod dependent_effect_guard_tests;

#[cfg(test)]
mod mutation_binding_tests {
    use serde_json::json;
    use time::{Duration, OffsetDateTime};
    use uuid::Uuid;

    use super::*;
    use crate::{
        AiDisclosureRule, AiDisclosureSchema, AiDisclosureShape, AiRunId, AiScope, AiSessionId,
        AiToolCallId, AiToolRisk, DataClassification, GraphqlExecutionTargetId,
        GraphqlOperationContract,
    };

    use crate::{AiApprovalGrant, AiApprovalId, AiApprovalState};

    const CAPABILITY_FINGERPRINT: &str =
        "1111111111111111111111111111111111111111111111111111111111111111";

    fn operation(field: &str) -> GraphqlOperationContract {
        let document = format!("mutation {field} {{ {field} }}");
        GraphqlOperationContract::new(
            GraphqlExecutionTargetId::parse("inventory.graphql")
                .expect("test target should validate"),
            "2222222222222222222222222222222222222222222222222222222222222222",
            field,
            &document,
            "projection-v1",
            "disclosure-v1",
        )
        .expect("test operation should validate")
    }

    fn prepared(operation: GraphqlOperationContract) -> AiPreparedGraphqlMutation {
        let document = format!(
            "mutation {} {{ {} }}",
            operation.operation_name, operation.operation_name
        );
        let descriptor = AiToolDescriptor::new(
            "inventory.mutation.update",
            "Update one inventory record.",
            AiToolOperationKind::Mutation,
            document.clone(),
            json!({"type": "object", "additionalProperties": false}),
        )
        .expect("test descriptor should validate")
        .with_graphql_contract(operation.clone())
        .with_maturity(ToolMaturity::SupervisedWrite)
        .with_risk(AiToolRisk::NonIdempotentWrite, AiApprovalRule::OneShot)
        .with_idempotent(false);
        let request = ToolGraphqlRequest {
            document,
            operation_name: operation.operation_name.clone(),
            contract: operation,
            variables: json!({}),
            invocation: GraphqlInvocationContext {
                run_id: AiRunId(Uuid::new_v4()),
                tool_call_id: AiToolCallId::new(),
                scope: AiScope::new("tenant", "runtime-mutation-binding"),
                correlation_id: "runtime-mutation-binding".to_owned(),
                causation_id: "runtime-mutation-binding".to_owned(),
                delegation_reference: None,
                idempotency_key: None,
            },
        };
        AiPreparedGraphqlMutation {
            execution_policy: AiMutationExecutionPolicy::ApprovalRequired,
            capability_fingerprint: CAPABILITY_FINGERPRINT.to_owned(),
            plan_fingerprint: "3333333333333333333333333333333333333333333333333333333333333333"
                .to_owned(),
            argument_hash: crate::canonical_json_hash(&json!({"plan": "test"})),
            descriptor,
            disclosure_schema: AiDisclosureSchema::new(
                "test-v1",
                AiDisclosureShape::scalar(AiDisclosureRule::exportable(DataClassification::Public)),
            )
            .expect("test disclosure should validate"),
            request,
        }
    }

    fn binding(operation: GraphqlOperationContract) -> AiApprovalBinding {
        AiApprovalBinding {
            tool_call_id: AiToolCallId::new(),
            session_id: AiSessionId(Uuid::new_v4()),
            scope: AiScope::new("tenant", "runtime-mutation-binding"),
            tool_fingerprint: CAPABILITY_FINGERPRINT.to_owned(),
            argument_hash: "4444444444444444444444444444444444444444444444444444444444444444"
                .to_owned(),
            operation,
            principal_reference_fingerprint:
                "5555555555555555555555555555555555555555555555555555555555555555".to_owned(),
            delegated_actor_subject: None,
            delegation_reference: None,
            policy_version: "policy-v1".to_owned(),
            authorization_state_digest: "authority-v1".to_owned(),
            resources: Vec::new(),
            preview_hash: "6666666666666666666666666666666666666666666666666666666666666666"
                .to_owned(),
            broker_origin: None,
        }
    }

    fn consumed(binding: &AiApprovalBinding) -> ConsumedAiApproval {
        let now = OffsetDateTime::now_utc();
        let grant = AiApprovalGrant {
            id: AiApprovalId::new(),
            binding_hash: binding.stable_hash(),
            approver_subject: "approver".to_owned(),
            state: AiApprovalState::Approved,
            approved_at: now - Duration::seconds(1),
            expires_at: now + Duration::minutes(5),
        };
        ConsumedAiApproval::new(
            grant
                .authorize(binding, now)
                .expect("test approval should authorize"),
            now,
        )
    }

    #[test]
    fn static_approval_binds_exact_variables_principal_scope_and_call() {
        let reference: PrincipalReference = serde_json::from_value(json!({
            "kind": {"kind": "user_session"}, "subject": "owner", "session_id": "session-1"
        }))
        .expect("principal reference");
        let request = prepared(operation("UpdateInventory")).request;
        let mut exact = binding(request.contract.clone());
        exact.tool_call_id = request.invocation.tool_call_id;
        exact.argument_hash = crate::tools::canonical_json_digest(&request.variables);
        exact.principal_reference_fingerprint =
            AiApprovalBinding::principal_fingerprint(&reference);
        assert!(approved_static_request_matches(
            &reference, &request, &exact
        ));
        for change in 0..5 {
            let mut changed = request.clone();
            match change {
                0 => changed.variables = json!({"impact": "different"}),
                1 => changed.invocation.tool_call_id = AiToolCallId::new(),
                2 => changed.invocation.scope = AiScope::new("tenant", "different"),
                3 => changed.invocation.delegation_reference = Some("different-grant".to_owned()),
                _ => {
                    let mut other = reference.clone();
                    other.subject = "other-user".to_owned();
                    assert!(!approved_static_request_matches(&other, &request, &exact));
                    continue;
                }
            }
            assert!(
                !approved_static_request_matches(&reference, &changed, &exact),
                "change {change}"
            );
        }
    }

    #[test]
    fn dynamic_approval_binds_exact_plan_capability_operation_and_principal() {
        let compiled_operation = operation("UpdateInventory");
        let prepared = prepared(compiled_operation.clone());
        let reference: PrincipalReference = serde_json::from_value(json!({
            "kind": {"kind": "user_session"}, "subject": "owner", "session_id": "session-1"
        }))
        .unwrap();
        let mut binding = binding(compiled_operation);
        binding.tool_call_id = prepared.request.invocation.tool_call_id;
        binding.argument_hash = prepared.argument_hash().to_owned();
        binding.principal_reference_fingerprint =
            AiApprovalBinding::principal_fingerprint(&reference);
        let approval = consumed(&binding);
        assert!(approved_prepared_mutation_matches(
            &reference, &prepared, &approval, &binding
        ));

        for change in 0..6 {
            let mut changed = self::prepared(operation("UpdateInventory"));
            changed.request = prepared.request.clone();
            let mut principal = reference.clone();
            match change {
                0 => {
                    changed.argument_hash = crate::canonical_json_hash(&json!({"plan": "changed"}))
                }
                1 => changed.request.invocation.tool_call_id = AiToolCallId::new(),
                2 => changed.request.invocation.scope = AiScope::new("tenant", "other"),
                3 => principal.subject = "other".to_owned(),
                4 => changed.request.invocation.delegation_reference = Some("other".to_owned()),
                _ => principal.actor_subject = Some("other".to_owned()),
            }
            assert!(
                !approved_prepared_mutation_matches(&principal, &changed, &approval, &binding),
                "change {change}"
            );
        }

        let mut swapped_capability = binding.clone();
        swapped_capability.tool_fingerprint =
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned();
        let swapped_approval = consumed(&swapped_capability);
        assert!(!approved_prepared_mutation_matches(
            &reference,
            &prepared,
            &swapped_approval,
            &swapped_capability,
        ));

        let mut swapped_operation = binding.clone();
        swapped_operation.operation = operation("DeleteInventory");
        let swapped_approval = consumed(&swapped_operation);
        assert!(!approved_prepared_mutation_matches(
            &reference,
            &prepared,
            &swapped_approval,
            &swapped_operation,
        ));
    }
}

/// Runtime builder with fail-closed required dependencies.
#[derive(Default)]
#[must_use]
pub struct AiRuntimeBuilder {
    principal_resolver: Option<Arc<dyn CurrentPrincipalResolver>>,
    tool_authorization_policy: Option<Arc<dyn AiToolAuthorizationPolicy>>,
    access_policy: Option<Arc<dyn AiAccessPolicy>>,
    context_factory: Option<Arc<dyn GraphqlRequestContextFactory>>,
    graphql_executor: Option<Arc<dyn AuthenticatedGraphqlExecutor>>,
    graphql_targets: Option<GraphqlExecutionTargetRegistry>,
    egress_policy: Option<Arc<dyn AiEgressPolicy>>,
    deployment_egress: Option<AiDeploymentEgressBoundary>,
    tool_result_egress_boundaries: Vec<crate::AiToolResultEgressBoundary>,
    tool_result_media_resolvers: BTreeMap<String, Arc<dyn crate::AiToolResultMediaResolver>>,
    maximum_tool_maturity: Option<ToolMaturity>,
    generated_graphql_target_policy: AiGeneratedGraphqlTargetPolicySet,
    dependent_effect_policy: Option<crate::AiDependentEffectPolicy>,
    tool_catalog: AiToolCatalog,
    proposal_catalog: AiProposalCatalog,
    secret_store: Option<Arc<dyn AiSecretStore>>,
    content_protection_policy_resolver: Option<Arc<dyn AiContentProtectionPolicyResolver>>,
    content_protector: Option<Arc<dyn AiContentProtector>>,
    providers: BTreeMap<ProviderKind, Arc<dyn AiProvider>>,
    compaction_admission: BTreeMap<ProviderKind, CompactionProviderAdmission>,
    entity_references: Option<crate::AiEntityReferenceRegistry>,
}

impl AiRuntimeBuilder {
    /// Installs the registry that resolves per-message entity references at
    /// provider dispatch.
    ///
    /// The provider-call executor and the background-submission service use
    /// it to resolve every reference of a request for the run's rehydrated
    /// principal, immediately before each provider call. Without it every
    /// reference is sent as the unavailable marker. Install the same registry
    /// on the session service
    /// (`OrmAiSessionService::with_entity_references`) so that messages may
    /// carry references at all.
    pub fn entity_references(mut self, registry: crate::AiEntityReferenceRegistry) -> Self {
        self.entity_references = Some(registry);
        self
    }

    /// Sets current-principal rehydration.
    pub fn principal_resolver(mut self, resolver: Arc<dyn CurrentPrincipalResolver>) -> Self {
        self.principal_resolver = Some(resolver);
        self
    }

    /// Sets host application scope/session access policy.
    pub fn access_policy(mut self, policy: Arc<dyn AiAccessPolicy>) -> Self {
        self.access_policy = Some(policy);
        self
    }

    /// Sets fresh current-principal authorization for registered application tools.
    pub fn tool_authorization_policy(mut self, policy: Arc<dyn AiToolAuthorizationPolicy>) -> Self {
        self.tool_authorization_policy = Some(policy);
        self
    }

    /// Sets the canonical host request-context factory.
    pub fn request_context_factory(
        mut self,
        factory: Arc<dyn GraphqlRequestContextFactory>,
    ) -> Self {
        self.context_factory = Some(factory);
        self
    }

    /// Sets composed host GraphQL execution.
    pub fn graphql_executor(mut self, executor: Arc<dyn AuthenticatedGraphqlExecutor>) -> Self {
        self.graphql_executor = Some(executor);
        self
    }

    /// Sets immutable deployment registration for local/remote GraphQL targets.
    ///
    /// Provision schema fingerprints from the mounted owners or authenticated
    /// deployment pins independently of the tool manifests being registered.
    pub fn graphql_targets(mut self, targets: GraphqlExecutionTargetRegistry) -> Self {
        self.graphql_targets = Some(targets);
        self
    }

    /// Sets scope/application egress policy.
    pub fn egress_policy(mut self, policy: Arc<dyn AiEgressPolicy>) -> Self {
        self.egress_policy = Some(policy);
        self
    }

    /// Sets immutable deployment egress limits.
    pub fn deployment_egress(mut self, boundary: AiDeploymentEgressBoundary) -> Self {
        self.deployment_egress = Some(boundary);
        self
    }

    /// Admits one immutable registered-tool/provider-profile disclosure boundary. It grants no
    /// current principal/resource/grant permission and leaves general/user egress unchanged.
    /// Aggregate request byte/image budgets remain intersected; per-source policies cannot add
    /// together their ceilings. Build rejects unknown fingerprints and duplicate bindings.
    pub fn tool_result_egress_boundary(
        mut self,
        boundary: crate::AiToolResultEgressBoundary,
    ) -> Self {
        self.tool_result_egress_boundaries.push(boundary);
        self
    }

    /// Registers a trusted owning opener under one immutable logical resolver identity.
    /// Output JSON cannot select a resolver; only the registered fingerprint-bound profile can.
    ///
    /// Note that [`Self::build`] requires the opt-in `tool-media-image` Cargo feature whenever a
    /// tool-result media resolver or a tool declaring `result_media` is configured.
    ///
    /// # Errors
    /// Returns a safe configuration error for duplicate or unsafe logical identities.
    pub fn tool_result_media_resolver(
        mut self,
        id: impl Into<String>,
        resolver: Arc<dyn crate::AiToolResultMediaResolver>,
    ) -> Result<Self, AiError> {
        let id = id.into();
        if id.is_empty()
            || id.len() > 128
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            || self.tool_result_media_resolvers.contains_key(&id)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid or duplicate tool-result media resolver".into(),
            ));
        }
        self.tool_result_media_resolvers.insert(id, resolver);
        Ok(self)
    }

    /// Sets immutable deployment tool-maturity cap.
    pub fn maximum_tool_maturity(mut self, maturity: ToolMaturity) -> Self {
        self.maximum_tool_maturity = Some(maturity);
        self
    }

    /// Sets explicit exact-target policy for generated GraphQL capabilities.
    ///
    /// An omitted or empty policy denies every generated query and mutation;
    /// static application tools retain their existing independent policy.
    pub fn generated_graphql_target_policy(
        mut self,
        policy: AiGeneratedGraphqlTargetPolicySet,
    ) -> Self {
        self.generated_graphql_target_policy = policy;
        self
    }

    /// Installs the effect-aware AI policy for generated delete roots.
    ///
    /// Without one, a generated delete is decided by its own classification
    /// alone, as before. With one, every generated `Delete` or `DeleteMany`
    /// capability is refused unless the policy declares its dependent effects
    /// and each dependent entity's own AI policy allows them. See
    /// [`crate::AiDependentEffectPolicy`].
    pub fn dependent_effect_policy(mut self, policy: crate::AiDependentEffectPolicy) -> Self {
        self.dependent_effect_policy = Some(policy);
        self
    }

    /// Sets registered tool metadata.
    pub fn tool_catalog(mut self, catalog: AiToolCatalog) -> Self {
        self.tool_catalog = catalog;
        self
    }

    /// Sets registered proposal contracts.
    pub fn proposal_catalog(mut self, catalog: AiProposalCatalog) -> Self {
        self.proposal_catalog = catalog;
        self
    }

    /// Sets provider credential/key indirection.
    pub fn secret_store(mut self, store: Arc<dyn AiSecretStore>) -> Self {
        self.secret_store = Some(store);
        self
    }

    /// Sets per-scope conversational content protection.
    pub fn content_protector(mut self, protector: Arc<dyn AiContentProtector>) -> Self {
        self.content_protector = Some(protector);
        self
    }

    /// Sets authorized GraphQL-managed per-scope protection-policy lookup.
    pub fn content_protection_policy_resolver(
        mut self,
        resolver: Arc<dyn AiContentProtectionPolicyResolver>,
    ) -> Self {
        self.content_protection_policy_resolver = Some(resolver);
        self
    }

    /// Registers a provider adapter.
    pub fn provider(mut self, provider: Arc<dyn AiProvider>) -> Result<Self, AiError> {
        let kind = provider.provider_kind();
        provider.capabilities().validate().map_err(|_| {
            AiError::InvalidConfiguration("invalid provider capabilities".to_owned())
        })?;
        if self.providers.insert(kind.clone(), provider).is_some() {
            return Err(AiError::AlreadyExists(format!("provider {kind:?}")));
        }
        Ok(self)
    }

    /// Registers the exact provider adapter and host profile used for context compaction.
    ///
    /// The resolver must approve the pinned selection and return the same adapter
    /// instance through its compaction provider method on every compaction dispatch.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid profile ID or provider registration.
    pub fn provider_with_compaction_admission(
        self,
        provider: Arc<dyn AiProvider>,
        profile_id: impl Into<String>,
        resolver: Arc<dyn crate::AiSessionExecutionSelectionResolver>,
    ) -> Result<Self, AiError> {
        let profile_id = profile_id.into();
        if profile_id.is_empty()
            || profile_id.len() > 200
            || profile_id.trim() != profile_id
            || profile_id.chars().any(char::is_control)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid compaction provider profile".into(),
            ));
        }
        let kind = provider.provider_kind();
        let mut builder = self.provider(provider)?;
        builder.compaction_admission.insert(
            kind,
            CompactionProviderAdmission {
                profile_id,
                resolver,
            },
        );
        Ok(builder)
    }

    /// Validates required security seams and builds a closed runtime.
    ///
    /// # Errors
    ///
    /// Returns an error for a missing or invalid security dependency or
    /// schema-module contract, a registered GraphQL tool or typed
    /// capability with a missing or mismatched target schema pin, or
    /// tool-result media configuration (tools declaring `result_media` or
    /// registered `tool_result_media_resolver` entries) when the
    /// `tool-media-image` feature is disabled.
    pub fn build(self) -> Result<AiRuntime, AiError> {
        let principal_resolver = self.principal_resolver.ok_or_else(|| {
            AiError::InvalidConfiguration("current-principal resolver is required".to_owned())
        })?;
        let access_policy = self.access_policy.ok_or_else(|| {
            AiError::InvalidConfiguration("AI access policy is required".to_owned())
        })?;
        let tool_authorization_policy = self.tool_authorization_policy.ok_or_else(|| {
            AiError::InvalidConfiguration("AI tool authorization policy is required".to_owned())
        })?;
        let context_factory = self.context_factory.ok_or_else(|| {
            AiError::InvalidConfiguration("GraphQL request-context factory is required".to_owned())
        })?;
        let graphql_executor = self.graphql_executor.ok_or_else(|| {
            AiError::InvalidConfiguration("authenticated GraphQL executor is required".to_owned())
        })?;
        let graphql_targets = self.graphql_targets.ok_or_else(|| {
            AiError::InvalidConfiguration("GraphQL target registry is required".to_owned())
        })?;
        let egress_policy = self.egress_policy.ok_or_else(|| {
            AiError::InvalidConfiguration("explicit egress policy is required".to_owned())
        })?;
        let deployment_egress = self.deployment_egress.ok_or_else(|| {
            AiError::InvalidConfiguration("deployment egress boundary is required".to_owned())
        })?;
        let maximum_tool_maturity = self.maximum_tool_maturity.ok_or_else(|| {
            AiError::InvalidConfiguration("deployment tool-maturity cap is required".to_owned())
        })?;
        let secret_store = self.secret_store.ok_or_else(|| {
            AiError::InvalidConfiguration("AI secret store is required".to_owned())
        })?;
        let content_protector = self.content_protector.ok_or_else(|| {
            AiError::InvalidConfiguration("AI content protector is required".to_owned())
        })?;
        let content_protection_policy_resolver =
            self.content_protection_policy_resolver.ok_or_else(|| {
                AiError::InvalidConfiguration(
                    "AI content-protection policy resolver is required".to_owned(),
                )
            })?;

        for descriptor in self.tool_catalog.descriptors() {
            if let Some(contract) = &descriptor.graphql_contract
                && !graphql_targets
                    .matches_schema(&contract.target_id, &contract.schema_fingerprint)
            {
                return Err(AiError::InvalidConfiguration(
                    "GraphQL tool schema binding does not match its active target".to_owned(),
                ));
            }
        }

        self.tool_catalog
            .validate_typed_target_bindings(&graphql_targets)?;

        let fingerprint = ai_schema_module_fingerprint()?;
        let tool_bridge = AuthenticatedToolBridge::new(
            principal_resolver.clone(),
            tool_authorization_policy,
            context_factory,
            graphql_executor,
            graphql_targets,
        );

        {
            let mut bindings = std::collections::BTreeSet::new();
            for boundary in &self.tool_result_egress_boundaries {
                if !self
                    .tool_catalog
                    .descriptors()
                    .any(|descriptor| descriptor.fingerprint == boundary.tool_fingerprint())
                    || !bindings.insert((
                        boundary.tool_fingerprint(),
                        boundary.provider_profile_id(),
                        boundary.destination(),
                    ))
                {
                    return Err(AiError::InvalidConfiguration(
                        "unknown or duplicate tool-result egress boundary".into(),
                    ));
                }
            }
            if !cfg!(feature = "tool-media-image")
                && (self
                    .tool_catalog
                    .descriptors()
                    .any(|descriptor| descriptor.result_media.is_some())
                    || !self.tool_result_media_resolvers.is_empty())
            {
                return Err(AiError::InvalidConfiguration(
                    "tool-result media requires the graphql-orm-ai `tool-media-image` feature"
                        .into(),
                ));
            }
            if self
                .tool_catalog
                .descriptors()
                .filter_map(|descriptor| descriptor.result_media.as_ref())
                .any(|policy| {
                    !self
                        .tool_result_media_resolvers
                        .contains_key(policy.resolver_id())
                })
            {
                return Err(AiError::InvalidConfiguration(
                    "declared tool-result media resolver is unavailable".into(),
                ));
            }
        }

        let active_capability_targets = Arc::new(
            crate::capability_delivery::ActiveCapabilityTargets::from_catalog(&self.tool_catalog),
        );

        Ok(AiRuntime {
            principal_resolver: principal_resolver.into(),
            access_policy,
            tool_bridge,
            egress_policy,
            deployment_egress,
            tool_result_egress_boundaries: self.tool_result_egress_boundaries,
            tool_result_media_resolvers: self.tool_result_media_resolvers,
            maximum_tool_maturity,
            generated_graphql_target_policy: self.generated_graphql_target_policy,
            dependent_effect_policy: self.dependent_effect_policy,
            tool_catalog: self.tool_catalog,
            active_capability_targets,
            proposal_catalog: self.proposal_catalog,
            secret_store,
            content_protection_policy_resolver,
            content_protector,
            providers: self.providers,
            compaction_admission: self.compaction_admission,
            entity_references: self.entity_references,
            start_gate: AiRuntimeStartGate::new(fingerprint),
        })
    }
}

/// Compiled fingerprint of [`AiSchemaModule`], shared by the start gate and
/// the recovery epoch ledger.
pub(crate) fn ai_schema_module_fingerprint() -> Result<String, AiError> {
    let schema_module = AiSchemaModule;
    let catalog = SchemaModuleCatalog::compose(&[&schema_module as &dyn OrmSchemaModule])
        .map_err(|error| AiError::InvalidConfiguration(error.to_string()))?;
    Ok(catalog
        .modules()
        .first()
        .ok_or_else(|| AiError::InvalidConfiguration("AI schema module is empty".to_owned()))?
        .fingerprint
        .clone())
}
