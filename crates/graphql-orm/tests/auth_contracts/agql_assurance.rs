#![cfg(feature = "auth-agql")]

use std::sync::Arc;

use agql_auth::{
    AccessTokenMetadata, ApiTokenPrincipal, ApiTokenPrincipalKind, AssuranceMatchMode,
    AssurancePolicyId, AssurancePolicySet, AuthMethod, AuthPrincipal, AuthUser, Clock, FixedClock,
    MfaAcceptance, RecentMfaPolicy, SessionAssurance, SessionContext, SystemClock,
};
use graphql_orm::prelude::*;
use time::{Duration, OffsetDateTime};

struct Query;

#[graphql_orm::async_graphql::Object]
impl Query {
    async fn health(&self) -> bool {
        true
    }
}

struct Mutation;

#[graphql_orm::async_graphql::Object]
impl Mutation {
    #[graphql(guard = "DeclaredAssuranceGuard::new(GraphqlOperationKind::Mutation)")]
    async fn protected_change(&self) -> bool {
        true
    }

    #[graphql(guard = "DeclaredAssuranceGuard::new(GraphqlOperationKind::Mutation)")]
    async fn machine_change(&self) -> bool {
        true
    }

    #[graphql(guard = "DeclaredAssuranceGuard::new(GraphqlOperationKind::Mutation)")]
    async fn revoke_session(&self) -> bool {
        true
    }
}

fn registry() -> OperationAssuranceRegistry {
    let catalog = GraphqlOperationCatalog::compose(std::iter::empty::<(
        &'static [GeneratedGraphqlOperationDescriptor],
        bool,
        bool,
    )>());
    let config = AssuranceSchemaConfig::legacy().with_strict_mutation_classification(true);
    let mut builder = OperationAssuranceRegistry::builder(&catalog, config);
    builder
        .register_custom(
            "custom:protected-change:v1",
            GraphqlOperationKind::Mutation,
            "protectedChange",
            AssuranceActorClass::Interactive,
        )
        .unwrap()
        .require(
            GraphqlOperationKind::Mutation,
            "protectedChange",
            "interactive.recent-auth",
        )
        .unwrap()
        .register_custom(
            "custom:machine-change:v1",
            GraphqlOperationKind::Mutation,
            "machineChange",
            AssuranceActorClass::Machine,
        )
        .unwrap()
        .require(
            GraphqlOperationKind::Mutation,
            "machineChange",
            "interactive.recent-auth",
        )
        .unwrap()
        .register_custom(
            "custom:revoke-session:v1",
            GraphqlOperationKind::Mutation,
            "revokeSession",
            AssuranceActorClass::SafetyTeardown,
        )
        .unwrap()
        .exempt(
            GraphqlOperationKind::Mutation,
            "revokeSession",
            "session revocation must remain available",
        )
        .unwrap();
    builder.build().unwrap()
}

fn enforcement(now: OffsetDateTime) -> AssuranceEnforcement {
    let mut policies = AssurancePolicySet::new();
    policies.insert(
        AssurancePolicyId::new("interactive.recent-auth").unwrap(),
        RecentMfaPolicy {
            maximum_age: Duration::minutes(5),
            clock_skew: Duration::ZERO,
            allowed_amr: vec!["totp".to_string()],
            allowed_acr: vec![],
            required_amr: Vec::new(),
            required_context: None,
            match_mode: AssuranceMatchMode::All,
        },
    );
    AssuranceEnforcement::new(
        Arc::new(registry()),
        Arc::new(AgqlAssuranceEvaluator::new(
            Arc::new(policies),
            Arc::new(FixedClock::new(now)),
        )),
    )
}

fn assured_user(now: OffsetDateTime) -> AuthPrincipal {
    let assurance = SessionAssurance::new(
        now,
        ["pwd", "totp"],
        None,
        Some("host-defined".to_string()),
        MfaAcceptance::Satisfied,
    )
    .unwrap();
    AuthPrincipal::from(
        AuthUser::new("user-1", graphql_orm::uuid::Uuid::nil())
            .with_session(
                SessionContext::for_auth_method(AuthMethod::Password)
                    .with_assurance(assurance.clone()),
            )
            .with_token_claims(AccessTokenMetadata {
                auth_time: Some(assurance.auth_time()),
                amr: Some(assurance.methods.clone()),
                acr: assurance.acr.clone(),
                ..AccessTokenMetadata::default()
            }),
    )
}

fn machine_principal(now: OffsetDateTime) -> AuthPrincipal {
    AuthPrincipal::ApiToken(ApiTokenPrincipal::new(
        graphql_orm::uuid::Uuid::nil(),
        "machine-1",
        ApiTokenPrincipalKind::machine(),
        now + std::time::Duration::from_secs(300),
    ))
}

fn extension_code(response: &graphql_orm::async_graphql::Response) -> Option<String> {
    response
        .errors
        .first()?
        .extensions
        .as_ref()?
        .get("code")
        .map(ToString::to_string)
}

#[tokio::test]
async fn agql_guard_emits_stable_lowercase_code_extension_for_all_denial_categories()
-> Result<(), Box<dyn std::error::Error>> {
    let now = OffsetDateTime::from_unix_timestamp(SystemClock.now().unix_timestamp())?;
    let schema = graphql_orm::async_graphql::Schema::build(
        Query,
        Mutation,
        graphql_orm::async_graphql::EmptySubscription,
    )
    .data(enforcement(now))
    .finish();

    let unauthenticated = schema.execute("mutation { protectedChange }").await;
    assert_eq!(
        extension_code(&unauthenticated).as_deref(),
        Some("\"UNAUTHENTICATED\"")
    );
    assert!(
        unauthenticated.errors[0]
            .extensions
            .as_ref()
            .unwrap()
            .get("CODE")
            .is_none()
    );

    let weak_user = AuthPrincipal::from(AuthUser::new("user-1", graphql_orm::uuid::Uuid::nil()));
    let step_up = schema
        .execute(
            graphql_orm::async_graphql::Request::new("mutation { protectedChange }")
                .data(weak_user),
        )
        .await;
    assert_eq!(
        extension_code(&step_up).as_deref(),
        Some("\"STEP_UP_REQUIRED\"")
    );

    let machine = machine_principal(now);
    let forbidden = schema
        .execute(
            graphql_orm::async_graphql::Request::new("mutation { machineChange }")
                .data(machine.clone()),
        )
        .await;
    assert_eq!(extension_code(&forbidden).as_deref(), Some("\"FORBIDDEN\""));

    let teardown = schema
        .execute(
            graphql_orm::async_graphql::Request::new("mutation { revokeSession }").data(machine),
        )
        .await;
    assert!(teardown.errors.is_empty(), "{:?}", teardown.errors);
    assert_eq!(teardown.data.into_json()?["revokeSession"], true);
    Ok(())
}

#[tokio::test]
async fn agql_guard_accepts_current_host_verified_assurance()
-> Result<(), Box<dyn std::error::Error>> {
    let now = OffsetDateTime::from_unix_timestamp(SystemClock.now().unix_timestamp())?;
    let schema = graphql_orm::async_graphql::Schema::build(
        Query,
        Mutation,
        graphql_orm::async_graphql::EmptySubscription,
    )
    .data(enforcement(now))
    .finish();
    let response = schema
        .execute(
            graphql_orm::async_graphql::Request::new("mutation { protectedChange }")
                .data(assured_user(now)),
        )
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(response.data.into_json()?["protectedChange"], true);
    Ok(())
}

fn assured_user_with(
    now: OffsetDateTime,
    methods: &[&str],
    acr: Option<&str>,
    context: Option<&str>,
) -> AuthPrincipal {
    let assurance = SessionAssurance::new(
        now,
        methods.iter().copied(),
        acr.map(str::to_string),
        context.map(str::to_string),
        MfaAcceptance::Satisfied,
    )
    .unwrap();
    AuthPrincipal::from(
        AuthUser::new("user-1", graphql_orm::uuid::Uuid::nil())
            .with_session(
                SessionContext::for_auth_method(AuthMethod::Password)
                    .with_assurance(assurance.clone()),
            )
            .with_token_claims(AccessTokenMetadata {
                auth_time: Some(assurance.auth_time()),
                amr: Some(assurance.methods.clone()),
                acr: assurance.acr.clone(),
                ..AccessTokenMetadata::default()
            }),
    )
}

#[tokio::test]
async fn agql_guard_accepts_acr_and_context_assurance_without_amr_and_fails_closed_on_empty_evidence()
-> Result<(), Box<dyn std::error::Error>> {
    let now = OffsetDateTime::from_unix_timestamp(SystemClock.now().unix_timestamp())?;

    let mut acr_policies = AssurancePolicySet::new();
    acr_policies.insert(
        AssurancePolicyId::new("interactive.recent-auth").unwrap(),
        RecentMfaPolicy {
            maximum_age: Duration::minutes(5),
            clock_skew: Duration::ZERO,
            allowed_amr: vec![],
            allowed_acr: vec!["urn:example:aal2".to_string()],
            required_amr: Vec::new(),
            required_context: None,
            match_mode: AssuranceMatchMode::All,
        },
    );
    let acr_schema = graphql_orm::async_graphql::Schema::build(
        Query,
        Mutation,
        graphql_orm::async_graphql::EmptySubscription,
    )
    .data(AssuranceEnforcement::new(
        Arc::new(registry()),
        Arc::new(AgqlAssuranceEvaluator::new(
            Arc::new(acr_policies),
            Arc::new(FixedClock::new(now)),
        )),
    ))
    .finish();
    let acr_response = acr_schema
        .execute(
            graphql_orm::async_graphql::Request::new("mutation { protectedChange }")
                .data(assured_user_with(now, &[], Some("urn:example:aal2"), None)),
        )
        .await;
    assert!(acr_response.errors.is_empty(), "{:?}", acr_response.errors);
    assert_eq!(acr_response.data.into_json()?["protectedChange"], true);

    let mut context_policies = AssurancePolicySet::new();
    context_policies.insert(
        AssurancePolicyId::new("interactive.recent-auth").unwrap(),
        RecentMfaPolicy {
            maximum_age: Duration::minutes(5),
            clock_skew: Duration::ZERO,
            allowed_amr: vec![],
            allowed_acr: vec![],
            required_amr: Vec::new(),
            required_context: Some("host-mfa-step-up".to_string()),
            match_mode: AssuranceMatchMode::All,
        },
    );
    let context_schema = graphql_orm::async_graphql::Schema::build(
        Query,
        Mutation,
        graphql_orm::async_graphql::EmptySubscription,
    )
    .data(AssuranceEnforcement::new(
        Arc::new(registry()),
        Arc::new(AgqlAssuranceEvaluator::new(
            Arc::new(context_policies),
            Arc::new(FixedClock::new(now)),
        )),
    ))
    .finish();
    let context_response = context_schema
        .execute(
            graphql_orm::async_graphql::Request::new("mutation { protectedChange }")
                .data(assured_user_with(now, &[], None, Some("host-mfa-step-up"))),
        )
        .await;
    assert!(
        context_response.errors.is_empty(),
        "{:?}",
        context_response.errors
    );
    assert_eq!(context_response.data.into_json()?["protectedChange"], true);

    let mut open_policies = AssurancePolicySet::new();
    open_policies.insert(
        AssurancePolicyId::new("interactive.recent-auth").unwrap(),
        RecentMfaPolicy {
            maximum_age: Duration::minutes(5),
            clock_skew: Duration::ZERO,
            allowed_amr: vec![],
            allowed_acr: vec![],
            required_amr: Vec::new(),
            required_context: None,
            match_mode: AssuranceMatchMode::All,
        },
    );
    let open_schema = graphql_orm::async_graphql::Schema::build(
        Query,
        Mutation,
        graphql_orm::async_graphql::EmptySubscription,
    )
    .data(AssuranceEnforcement::new(
        Arc::new(registry()),
        Arc::new(AgqlAssuranceEvaluator::new(
            Arc::new(open_policies),
            Arc::new(FixedClock::new(now)),
        )),
    ))
    .finish();
    let empty_evidence = open_schema
        .execute(
            graphql_orm::async_graphql::Request::new("mutation { protectedChange }")
                .data(assured_user_with(now, &[], None, None)),
        )
        .await;
    assert_eq!(
        extension_code(&empty_evidence).as_deref(),
        Some("\"STEP_UP_REQUIRED\"")
    );

    Ok(())
}
