use std::sync::Arc;

use agql_auth::{
    AccessTokenMetadata, AssuranceMatchMode, AuthPrincipal, AuthUser, FixedClock, MfaAcceptance,
    RecentMfaPolicy, SessionAssurance, SessionContext,
};
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::{ApplyOptions, OrmSchemaModule, TransactionMode};
use graphql_orm::prelude::SqliteBackend;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::{AiPricingCatalogManagementLimits, OrmAiPricingService};
use crate::persistence::AiAuditEventRecord;
use crate::{
    AiConfigurationAccessPolicy, AiConfigurationAction, AiError, AiPricedBuiltinToolKind,
    AiPricingCatalogService, AiPricingQuoteRequest, AiPricingQuoteService, AiProviderBuiltinUsage,
    AiProviderKindInput, AiProviderUsageAccounting, AiProviderUsageObservation, AiScope,
    CreateAiPricingPolicyInput, ProviderKind,
};

struct AllowConfiguration;

#[async_trait]
impl AiConfigurationAccessPolicy for AllowConfiguration {
    async fn can_configure(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: AiConfigurationAction,
    ) -> bool {
        true
    }
}

fn now() -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("fixed time should validate")
}

fn principal(recent_mfa: bool) -> AuthPrincipal {
    let now = now();
    let session = if recent_mfa {
        let assurance = SessionAssurance::new(
            now,
            ["otp", "pwd"],
            Some("urn:test:loa:2".to_owned()),
            Some("test".to_owned()),
            MfaAcceptance::Satisfied,
        )
        .expect("test assurance should validate");
        SessionContext::default().with_assurance(assurance)
    } else {
        SessionContext::default()
    };
    AuthPrincipal::User(AuthUser {
        user_id: "pricing-admin".to_owned(),
        session_id: Uuid::new_v4(),
        roles: vec!["admin".to_owned()],
        scopes: vec![],
        session,
        token_claims: AccessTokenMetadata {
            auth_time: recent_mfa.then_some(now.unix_timestamp()),
            amr: recent_mfa.then(|| vec!["otp".to_owned(), "pwd".to_owned()]),
            acr: recent_mfa.then(|| "urn:test:loa:2".to_owned()),
            tenant_id: Some("tenant-a".to_owned()),
            ..AccessTokenMetadata::default()
        },
    })
}

fn scope() -> AiScope {
    AiScope::new("tenant", "tenant-a").with_tenant_id("tenant-a")
}

fn input() -> CreateAiPricingPolicyInput {
    CreateAiPricingPolicyInput {
        scope: crate::AiScopeInput {
            kind: "tenant".to_owned(),
            id: "tenant-a".to_owned(),
            tenant_id: Some("tenant-a".to_owned()),
        },
        provider_kind: AiProviderKindInput::OpenAi,
        provider_model: "model-a".to_owned(),
        fixed_call_microunits: 5,
        input_microunits_per_million: 2_000_000,
        cached_input_microunits_per_million: 1_000_000,
        output_microunits_per_million: 3_000_000,
        web_search_microunits_per_call: 7,
        file_search_microunits_per_call: 11,
    }
}

async fn service(maximum_versions: usize) -> OrmAiPricingService {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let module = crate::AiSchemaModule;
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-pricing-test-v1",
            "AI immutable pricing test",
            module.entities(),
        )
        .await
        .expect("pricing schema should plan");
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("pricing schema should apply");
    crate::orm_runtime_recovery::open_test_epoch(&database).await;
    OrmAiPricingService::new(
        database,
        Arc::new(AllowConfiguration),
        RecentMfaPolicy {
            maximum_age: Duration::minutes(5),
            clock_skew: Duration::seconds(30),
            allowed_amr: vec!["otp".to_owned()],
            allowed_acr: vec!["urn:test:loa:2".to_owned()],
            required_amr: Vec::new(),
            required_context: None,
            match_mode: AssuranceMatchMode::All,
        },
        Arc::new(FixedClock::new(now())),
        AiPricingCatalogManagementLimits::new(10_000_000, 10_000_000, maximum_versions)
            .expect("test pricing limits should validate")
            .with_maximum_builtin_tool_microunits_per_call(1_000_000),
    )
}

#[tokio::test]
async fn immutable_version_is_mfa_scope_audit_and_cardinality_bound() {
    let service = service(1).await;
    assert!(matches!(
        service
            .create_pricing_policy(&principal(false), input())
            .await,
        Err(AiError::RecentMfaRequired)
    ));
    let created = service
        .create_pricing_policy(&principal(true), input())
        .await
        .expect("recent MFA should permit one authorized pricing version");
    assert!(created.version_reference.starts_with("pricing:"));
    let listed = service
        .pricing_policies(
            &principal(true),
            scope(),
            AiProviderKindInput::OpenAi,
            "model-a".to_owned(),
        )
        .await
        .expect("exact route should be readable");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].version_reference, created.version_reference);
    assert!(matches!(
        service
            .pricing_policies(
                &principal(true),
                AiScope::new("tenant", "tenant-b").with_tenant_id("tenant-b"),
                AiProviderKindInput::OpenAi,
                "model-a".to_owned(),
            )
            .await,
        Err(AiError::Forbidden)
    ));
    assert!(matches!(
        service
            .create_pricing_policy(&principal(true), input())
            .await,
        Err(AiError::InvalidInput(_))
    ));

    let audits = service
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiAuditEventRecord>()
                    .limit(10)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("pricing audit should load");
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].action, "ai.pricing_policy.create");
    assert_eq!(audits[0].resource_reference, created.version_reference);
}

#[tokio::test]
async fn quote_and_authoritative_accounting_use_only_the_exact_version() {
    let service = service(2).await;
    let created = service
        .create_pricing_policy(&principal(true), input())
        .await
        .expect("pricing version should be created");
    let quote = service
        .quote(AiPricingQuoteRequest {
            scope: scope(),
            provider_kind: ProviderKind::OpenAi,
            provider_model: "model-a".to_owned(),
            version_reference: created.version_reference.clone(),
            input_tokens: 10,
            output_tokens: 4,
            builtin_tools: vec![],
            maximum_builtin_tool_calls: 0,
        })
        .await
        .expect("exact pricing quote should succeed");
    assert_eq!(quote.cost_microunits, 37);
    assert_eq!(quote.runs, 1);

    let observation = AiProviderUsageObservation::test_observation(
        scope(),
        ProviderKind::OpenAi,
        "model-a",
        created.version_reference.clone(),
        10,
        4,
        4,
        AiProviderBuiltinUsage::default(),
    );
    let actual = service
        .settle(&observation)
        .await
        .expect("exact authoritative token accounting should succeed");
    assert_eq!(actual.cost_microunits, 33);
    assert_eq!(actual.input_tokens, 10);
    assert_eq!(actual.output_tokens, 4);

    let wrong_scope = AiPricingQuoteRequest {
        scope: AiScope::new("tenant", "tenant-b").with_tenant_id("tenant-b"),
        provider_kind: ProviderKind::OpenAi,
        provider_model: "model-a".to_owned(),
        version_reference: created.version_reference.clone(),
        input_tokens: 1,
        output_tokens: 1,
        builtin_tools: vec![],
        maximum_builtin_tool_calls: 0,
    };
    assert!(matches!(
        service.quote(wrong_scope).await,
        Err(AiError::NotFound)
    ));
    let wrong_scope_observation = AiProviderUsageObservation::test_observation(
        AiScope::new("tenant", "tenant-b").with_tenant_id("tenant-b"),
        ProviderKind::OpenAi,
        "model-a",
        created.version_reference.clone(),
        1,
        1,
        0,
        AiProviderBuiltinUsage::default(),
    );
    assert!(matches!(
        service.settle(&wrong_scope_observation).await,
        Err(AiError::NotFound)
    ));
    let builtin_quote = service
        .quote(AiPricingQuoteRequest {
            scope: scope(),
            provider_kind: ProviderKind::OpenAi,
            provider_model: "model-a".to_owned(),
            version_reference: created.version_reference.clone(),
            input_tokens: 1,
            output_tokens: 1,
            builtin_tools: vec![
                AiPricedBuiltinToolKind::WebSearch,
                AiPricedBuiltinToolKind::FileSearch,
            ],
            maximum_builtin_tool_calls: 3,
        })
        .await
        .expect("supported built-ins should quote conservatively");
    assert_eq!(builtin_quote.tool_units, 3);
    assert_eq!(builtin_quote.cost_microunits, 43);
    assert!(matches!(
        service
            .quote(AiPricingQuoteRequest {
                scope: scope(),
                provider_kind: ProviderKind::OpenAi,
                provider_model: "model-a".to_owned(),
                version_reference: created.version_reference.clone(),
                input_tokens: 1,
                output_tokens: 1,
                builtin_tools: vec![
                    AiPricedBuiltinToolKind::WebSearch,
                    AiPricedBuiltinToolKind::WebSearch,
                ],
                maximum_builtin_tool_calls: 2,
            })
            .await,
        Err(AiError::InvalidInput(_))
    ));

    let builtin = AiProviderUsageObservation::test_observation(
        scope(),
        ProviderKind::OpenAi,
        "model-a",
        created.version_reference.clone(),
        1,
        1,
        0,
        AiProviderBuiltinUsage::test_usage(2, 1, 0, 0),
    );
    let actual = service
        .settle(&builtin)
        .await
        .expect("completed supported built-ins should settle exactly");
    assert_eq!(actual.tool_units, 3);
    assert_eq!(actual.cost_microunits, 35);

    let unsupported = AiProviderUsageObservation::test_observation(
        scope(),
        ProviderKind::OpenAi,
        "model-a",
        created.version_reference,
        1,
        1,
        0,
        AiProviderBuiltinUsage::test_usage(0, 0, 1, 0),
    );
    assert!(matches!(
        service.settle(&unsupported).await,
        Err(AiError::InvalidConfiguration(_))
    ));
}
