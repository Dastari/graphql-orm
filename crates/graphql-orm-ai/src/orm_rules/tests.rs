use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use agql_auth::{
    AccessTokenMetadata, AuthError, AuthPrincipal, AuthUser, CurrentPrincipalResolver, FixedClock,
    PrincipalReference, ResolvedPrincipal, SessionContext,
};
use async_trait::async_trait;
use time::OffsetDateTime;
use uuid::Uuid;

use super::{
    AiCurrentRuleResolverLimits, DeploymentAiCurrentRuleResolver, OrmAiCurrentRuleResolver,
};
use crate::{
    AiAgentRuleResolver, AiError, AiResolvedRuleSet, AiRuleApprovalRequirement,
    AiRuleBudgetCeilings, AiRuleConstraints, AiRuleDeploymentLimits, AiRulePolicyService,
    AiRulePolicyView, AiRuleProviderCapability, AiRunLease, AiScope, DataClassification,
    ProviderKind, SetAiRulePolicyInput, ToolMaturity,
};

struct CountingPrincipalResolver {
    principal: AuthPrincipal,
    now: OffsetDateTime,
    calls: AtomicUsize,
}

#[async_trait]
impl CurrentPrincipalResolver for CountingPrincipalResolver {
    async fn resolve(
        &self,
        reference: &PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        ResolvedPrincipal::new(reference.clone(), self.principal.clone(), self.now)
    }
}

#[derive(Clone, Copy)]
enum BoundaryMode {
    Current,
    RevokeOnSecond,
    MismatchOnSecond,
    Stale,
    Future,
}

struct BoundaryPrincipalResolver {
    principal: AuthPrincipal,
    alternate_principal: AuthPrincipal,
    now: OffsetDateTime,
    mode: BoundaryMode,
    calls: AtomicUsize,
}

#[async_trait]
impl CurrentPrincipalResolver for BoundaryPrincipalResolver {
    async fn resolve(
        &self,
        reference: &PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if matches!(self.mode, BoundaryMode::RevokeOnSecond) && call == 1 {
            return Err(AuthError::TokenRevoked);
        }
        if matches!(self.mode, BoundaryMode::MismatchOnSecond) && call == 1 {
            let principal = self.alternate_principal.clone();
            return ResolvedPrincipal::new(principal.reference(), principal, self.now);
        }
        let resolved_at = match self.mode {
            BoundaryMode::Stale => self.now - time::Duration::minutes(5),
            BoundaryMode::Future => self.now + time::Duration::seconds(1),
            BoundaryMode::Current
            | BoundaryMode::RevokeOnSecond
            | BoundaryMode::MismatchOnSecond => self.now,
        };
        ResolvedPrincipal::new(reference.clone(), self.principal.clone(), resolved_at)
    }
}

fn current_rule_principal(expires_at: Option<OffsetDateTime>) -> AuthPrincipal {
    AuthPrincipal::User(AuthUser {
        user_id: "current-rule-user".to_owned(),
        session_id: Uuid::new_v4(),
        roles: Vec::new(),
        scopes: Vec::new(),
        session: SessionContext::default(),
        token_claims: AccessTokenMetadata {
            expires_at,
            tenant_id: Some("current-rule-tenant".to_owned()),
            ..AccessTokenMetadata::default()
        },
    })
}

fn alternate_principal() -> AuthPrincipal {
    AuthPrincipal::User(AuthUser {
        user_id: "other-rule-user".to_owned(),
        session_id: Uuid::new_v4(),
        roles: Vec::new(),
        scopes: Vec::new(),
        session: SessionContext::default(),
        token_claims: AccessTokenMetadata {
            tenant_id: Some("current-rule-tenant".to_owned()),
            ..AccessTokenMetadata::default()
        },
    })
}

fn deployment_constraints(maximum_steps: u64) -> AiRuleConstraints {
    AiRuleConstraints {
        enabled: true,
        maximum_classification: DataClassification::Internal,
        maximum_tool_maturity: ToolMaturity::ReadOnly,
        approval_requirement: AiRuleApprovalRequirement::DescriptorPolicy,
        allowed_tool_fingerprints: Some(BTreeSet::from(["a".repeat(64)])),
        allowed_provider_kinds: Some(BTreeSet::from([ProviderKind::OpenAi])),
        allowed_provider_capabilities: Some(BTreeSet::from([
            AiRuleProviderCapability::Streaming,
            AiRuleProviderCapability::CustomTools,
            AiRuleProviderCapability::ParallelToolCalls,
        ])),
        allow_provider_retention: false,
        allow_byok: false,
        budget: AiRuleBudgetCeilings {
            maximum_steps: Some(maximum_steps),
            maximum_duration_seconds: Some(300),
            maximum_output_tokens: Some(4_096),
            maximum_cost_microunits: Some(1_000_000),
            maximum_provider_calls: Some(4),
            maximum_tool_units: Some(4),
            maximum_web_search_calls: Some(4),
            maximum_image_units: Some(0),
        },
    }
}

fn deployment_resolver(
    principal_resolver: Arc<dyn CurrentPrincipalResolver>,
    now: OffsetDateTime,
    maximum_steps: u64,
) -> DeploymentAiCurrentRuleResolver {
    DeploymentAiCurrentRuleResolver::new(
        principal_resolver,
        Arc::new(FixedClock::new(now)),
        AiCurrentRuleResolverLimits::new(time::Duration::minutes(2))
            .expect("current-principal limits should validate"),
        AiRuleDeploymentLimits::new(1, deployment_constraints(maximum_steps))
            .expect("deployment limits should validate"),
    )
}

struct FixedRuleService;

#[async_trait]
impl AiRulePolicyService for FixedRuleService {
    async fn policy(
        &self,
        _principal: &AuthPrincipal,
        _scope: AiScope,
    ) -> Result<Option<AiRulePolicyView>, AiError> {
        Err(AiError::Forbidden)
    }

    async fn set_policy(
        &self,
        _principal: &AuthPrincipal,
        _input: SetAiRulePolicyInput,
    ) -> Result<AiRulePolicyView, AiError> {
        Err(AiError::Forbidden)
    }

    async fn resolve_for_run(
        &self,
        _principal: &AuthPrincipal,
        target_scope: AiScope,
    ) -> Result<AiResolvedRuleSet, AiError> {
        AiResolvedRuleSet::new(
            target_scope,
            AiRuleConstraints {
                enabled: true,
                maximum_classification: DataClassification::Internal,
                maximum_tool_maturity: ToolMaturity::ReadOnly,
                approval_requirement: AiRuleApprovalRequirement::DescriptorPolicy,
                allowed_tool_fingerprints: None,
                allowed_provider_kinds: None,
                allowed_provider_capabilities: None,
                allow_provider_retention: false,
                allow_byok: false,
                budget: AiRuleBudgetCeilings::default(),
            },
            Vec::new(),
        )
    }
}

#[tokio::test]
async fn durable_rule_resolution_rehydrates_around_the_exact_hierarchy() {
    let now = OffsetDateTime::from_unix_timestamp(1_800_000_000)
        .expect("fixed rule time should validate");
    let principal = AuthPrincipal::User(AuthUser {
        user_id: "current-rule-user".to_owned(),
        session_id: Uuid::new_v4(),
        roles: Vec::new(),
        scopes: Vec::new(),
        session: SessionContext::default(),
        token_claims: AccessTokenMetadata::default(),
    });
    let lease = AiRunLease::test_running(principal.reference());
    let principal_resolver = Arc::new(CountingPrincipalResolver {
        principal,
        now,
        calls: AtomicUsize::new(0),
    });
    let resolver = OrmAiCurrentRuleResolver::new(
        principal_resolver.clone(),
        Arc::new(FixedRuleService),
        Arc::new(FixedClock::new(now)),
        AiCurrentRuleResolverLimits::new(time::Duration::minutes(5))
            .expect("current-rule limits should validate"),
    );
    let scope = AiScope::new("test", "durable-rule");

    let resolved = resolver
        .resolve_rules(&lease, &scope)
        .await
        .expect("fresh exact rules should resolve");

    assert_eq!(resolved.rules().target_scope(), &scope);
    assert_eq!(resolved.rules().fingerprint().len(), 64);
    assert_eq!(principal_resolver.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn deployment_rules_are_deterministic_scope_bound_and_authority_neutral() {
    let now = OffsetDateTime::from_unix_timestamp(1_800_000_000)
        .expect("fixed rule time should validate");
    let principal = current_rule_principal(None);
    let lease = AiRunLease::test_running(principal.reference());
    let principal_resolver = Arc::new(BoundaryPrincipalResolver {
        principal,
        alternate_principal: alternate_principal(),
        now,
        mode: BoundaryMode::Current,
        calls: AtomicUsize::new(0),
    });
    let resolver = deployment_resolver(principal_resolver, now, 8);
    let first_scope =
        AiScope::new("fame-endpoint", "endpoint-1").with_tenant_id("current-rule-tenant");
    let second_scope =
        AiScope::new("fame-endpoint", "endpoint-2").with_tenant_id("current-rule-tenant");

    let first = resolver
        .resolve_rules(&lease, &first_scope)
        .await
        .expect("deployment rules should resolve");
    let repeated = resolver
        .resolve_rules(&lease, &first_scope)
        .await
        .expect("identical deployment rules should resolve");
    let other_scope = resolver
        .resolve_rules(&lease, &second_scope)
        .await
        .expect("a second exact scope should resolve");

    assert_eq!(first.rules().target_scope(), &first_scope);
    assert_eq!(first.rules().constraints(), &deployment_constraints(8));
    assert!(first.rules().applied_layers().is_empty());
    assert_eq!(first.rules().fingerprint(), repeated.rules().fingerprint());
    assert_ne!(
        first.rules().fingerprint(),
        other_scope.rules().fingerprint()
    );
    assert_eq!(
        first.rules().constrain_tool(
            &"b".repeat(64),
            ToolMaturity::ReadOnly,
            crate::AiApprovalRule::None,
        ),
        None
    );
    assert!(!first.rules().permits_provider_request(
        &ProviderKind::Ollama,
        &BTreeSet::from([AiRuleProviderCapability::Streaming]),
        DataClassification::Internal,
        false,
        false,
    ));

    let changed_principal = current_rule_principal(None);
    let changed_lease = AiRunLease::test_running(changed_principal.reference());
    let changed_resolver = deployment_resolver(
        Arc::new(BoundaryPrincipalResolver {
            principal: changed_principal,
            alternate_principal: alternate_principal(),
            now,
            mode: BoundaryMode::Current,
            calls: AtomicUsize::new(0),
        }),
        now,
        7,
    );
    let changed = changed_resolver
        .resolve_rules(&changed_lease, &first_scope)
        .await
        .expect("changed deployment rules should resolve");
    assert_ne!(first.rules().fingerprint(), changed.rules().fingerprint());
}

#[tokio::test]
async fn deployment_rule_resolution_fails_on_revocation_or_reference_change() {
    let now = OffsetDateTime::from_unix_timestamp(1_800_000_000)
        .expect("fixed rule time should validate");
    let scope = AiScope::new("workspace", "default");
    for mode in [BoundaryMode::RevokeOnSecond, BoundaryMode::MismatchOnSecond] {
        let principal = current_rule_principal(None);
        let lease = AiRunLease::test_running(principal.reference());
        let resolver = deployment_resolver(
            Arc::new(BoundaryPrincipalResolver {
                principal,
                alternate_principal: alternate_principal(),
                now,
                mode,
                calls: AtomicUsize::new(0),
            }),
            now,
            8,
        );
        assert!(matches!(
            resolver.resolve_rules(&lease, &scope).await,
            Err(AiError::ReauthorizationFailed)
        ));
    }
}

#[tokio::test]
async fn shared_current_rule_boundary_rejects_stale_future_and_expired_principals() {
    let now = OffsetDateTime::from_unix_timestamp(1_800_000_000)
        .expect("fixed rule time should validate");
    let scope = AiScope::new("workspace", "default");
    for mode in [BoundaryMode::Stale, BoundaryMode::Future] {
        let principal = current_rule_principal(None);
        let lease = AiRunLease::test_running(principal.reference());
        let resolver = deployment_resolver(
            Arc::new(BoundaryPrincipalResolver {
                principal,
                alternate_principal: alternate_principal(),
                now,
                mode,
                calls: AtomicUsize::new(0),
            }),
            now,
            8,
        );
        assert!(matches!(
            resolver.resolve_rules(&lease, &scope).await,
            Err(AiError::ReauthorizationFailed)
        ));
    }

    let principal = current_rule_principal(Some(now));
    let lease = AiRunLease::test_running(principal.reference());
    let resolver = deployment_resolver(
        Arc::new(BoundaryPrincipalResolver {
            principal,
            alternate_principal: alternate_principal(),
            now,
            mode: BoundaryMode::Current,
            calls: AtomicUsize::new(0),
        }),
        now,
        8,
    );
    assert!(matches!(
        resolver.resolve_rules(&lease, &scope).await,
        Err(AiError::ReauthorizationFailed)
    ));
}

#[tokio::test]
async fn deployment_rule_resolution_rejects_malformed_target_scope() {
    let now = OffsetDateTime::from_unix_timestamp(1_800_000_000)
        .expect("fixed rule time should validate");
    let principal = current_rule_principal(None);
    let lease = AiRunLease::test_running(principal.reference());
    let resolver = deployment_resolver(
        Arc::new(BoundaryPrincipalResolver {
            principal,
            alternate_principal: alternate_principal(),
            now,
            mode: BoundaryMode::Current,
            calls: AtomicUsize::new(0),
        }),
        now,
        8,
    );
    assert!(matches!(
        resolver
            .resolve_rules(&lease, &AiScope::new(" ", "invalid"))
            .await,
        Err(AiError::InvalidConfiguration(_))
    ));
}
