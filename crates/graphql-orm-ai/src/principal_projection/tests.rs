use super::admission::admission_reference;
use super::{
    AiCurrentPrincipalResolver, AiPrincipalNamespace, AiPrincipalProjection, AiPrincipalProjector,
    MAX_AI_PRINCIPAL_NAMESPACE_BYTES, is_delegated_reference, refuse_delegated_request,
    resolve_current_reference,
};
use crate::AiError;
use agql_auth::{
    AccessTokenGrantKind, AccessTokenMetadata, ApiTokenPrincipal, AuthPrincipal, AuthUser,
    PrincipalReference, SessionContext,
};
use std::sync::Arc;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

/// Legacy stored references a pre-0.130.0 release could persist, derived from
/// an ordinary user-session reference: a session-bound delegation, a
/// sessionless grant, and a reference with no grant kind but an actor.
pub(crate) fn test_delegated_references(
    base: &PrincipalReference,
) -> Vec<(&'static str, PrincipalReference)> {
    let mut delegation = base.clone();
    delegation.grant_kind = Some(agql_auth::AccessTokenGrantKind::SessionBoundDelegation);
    delegation.actor_subject = Some("delegated-agent".to_owned());
    let mut sessionless = base.clone();
    sessionless.grant_kind = Some(agql_auth::AccessTokenGrantKind::Sessionless);
    let mut actor_only = base.clone();
    actor_only.grant_kind = None;
    actor_only.actor_subject = Some("delegated-agent".to_owned());
    let mut operation_only = base.clone();
    operation_only.grant_kind = None;
    operation_only.operation = Some(agql_auth::ExactOperationBinding::new(
        "RecordsCount",
        "sha256:reviewed-document",
    ));
    vec![
        ("session_bound_delegation", delegation),
        ("sessionless", sessionless),
        ("no_grant_kind_with_actor", actor_only),
        ("no_grant_kind_with_operation", operation_only),
    ]
}

fn user(audience_like_tenant: &str) -> AuthPrincipal {
    AuthPrincipal::User(AuthUser {
        user_id: "owner".into(),
        session_id: Uuid::from_u128(1),
        roles: vec!["admin".into()],
        scopes: vec!["records.read".into()],
        session: SessionContext::default(),
        token_claims: AccessTokenMetadata {
            jti: Some("token-1".into()),
            session_family_id: Some("family-1".into()),
            grant_kind: Some(AccessTokenGrantKind::UserSession),
            session_version: Some("v3".into()),
            tenant_id: Some(audience_like_tenant.into()),
            resource_type: Some("project".into()),
            resource_id: Some("p1".into()),
            expires_at: Some(OffsetDateTime::UNIX_EPOCH + Duration::days(20_000)),
            correlation_id: Some("corr".into()),
            ..Default::default()
        },
    })
}

fn namespace(value: &str) -> AiPrincipalNamespace {
    AiPrincipalNamespace::new(value).unwrap()
}

#[test]
fn namespace_validation_is_bounded_and_does_not_echo_input() {
    for invalid in [
        String::new(),
        " padded".to_owned(),
        "padded ".to_owned(),
        "line\nbreak".to_owned(),
        "x".repeat(MAX_AI_PRINCIPAL_NAMESPACE_BYTES + 1),
    ] {
        let error = AiPrincipalNamespace::new(invalid.clone()).unwrap_err();
        assert!(!error.to_string().contains(invalid.trim()) || invalid.trim().is_empty());
    }
    assert!(AiPrincipalNamespace::new("x".repeat(MAX_AI_PRINCIPAL_NAMESPACE_BYTES)).is_ok());
    assert_eq!(namespace("host:admin").as_str(), "host:admin");
    assert_eq!(
        format!("{:?}", namespace("host:admin")),
        "AiPrincipalNamespace(<10 bytes>)"
    );
}

#[test]
fn projection_changes_only_the_user_audience() {
    let principal = user("tenant");
    let original = principal.reference();
    let projected = AiPrincipalProjection::fixed(namespace("host:admin"))
        .project(&principal)
        .unwrap();
    assert_eq!(projected.audience.as_deref(), Some("host:admin"));
    let mut unstamped = projected.clone();
    unstamped.audience = None;
    assert_eq!(unstamped, original);
    assert_eq!(projected.expires_at, original.expires_at);
    assert_eq!(principal.reference(), original);
}

#[test]
fn api_tokens_keep_their_audience_and_are_never_rebound() {
    let token = |audience: Option<&str>| {
        AuthPrincipal::ApiToken(ApiTokenPrincipal {
            token_id: Uuid::from_u128(9),
            subject: "service".into(),
            principal_kind: agql_auth::ApiTokenPrincipalKind::service(),
            scopes: vec![],
            audience: audience.map(str::to_owned),
            resource_type: None,
            resource_id: None,
            expires_at: OffsetDateTime::UNIX_EPOCH + Duration::days(20_000),
        })
    };
    let projection = AiPrincipalProjection::fixed(namespace("host:api"));
    let same = token(Some("host:api"));
    assert_eq!(projection.project(&same).unwrap(), same.reference());
    for other in [token(Some("host:other")), token(None)] {
        assert!(matches!(
            projection.project(&other),
            Err(AiError::ReauthorizationFailed)
        ));
    }
}

#[test]
fn projector_refusal_is_reported_without_detail() {
    struct Refuse;
    impl AiPrincipalProjector for Refuse {
        fn namespace(&self, _: &AuthPrincipal) -> Result<AiPrincipalNamespace, AiError> {
            Err(AiError::InvalidInput("host detail: secret-ish".into()))
        }
    }
    let error = AiPrincipalProjection::new(Arc::new(Refuse))
        .project(&user("tenant"))
        .unwrap_err();
    assert!(matches!(error, AiError::ReauthorizationFailed));
    assert!(!error.to_string().contains("secret-ish"));
}

#[test]
fn default_admission_is_the_unprojected_reference() {
    let principal = user("tenant");
    assert_eq!(
        admission_reference(None, &principal).unwrap(),
        principal.reference()
    );
}

#[test]
fn delegated_or_narrowed_request_credentials_are_refused() {
    let refused = |principal: &AuthPrincipal| {
        matches!(
            refuse_delegated_request(principal),
            Err(AiError::ReauthorizationFailed)
        )
    };
    let with_claims = |edit: &dyn Fn(&mut AccessTokenMetadata)| {
        let AuthPrincipal::User(mut user) = user("tenant-a") else {
            unreachable!()
        };
        edit(&mut user.token_claims);
        AuthPrincipal::User(user)
    };
    let actor = || agql_auth::ActorIdentity {
        sub: "ai-coordinator".into(),
        amr: vec!["service".into()],
    };
    let operation =
        || agql_auth::ExactOperationBinding::new("RecordsCount", "sha256:reviewed-document");

    // Ordinary sessions, with or without a grant kind or a resource binding.
    assert!(!refused(&user("tenant-a")));
    assert!(!refused(&with_claims(&|claims| claims.grant_kind = None)));
    assert!(!refused(&with_claims(&|claims| {
        claims.grant_kind = None;
        claims.resource_type = Some("record".into());
        claims.resource_id = Some("record-1".into());
    })));
    assert!(!refused(&with_claims(&|claims| {
        claims.resource_type = Some("record".into());
        claims.resource_id = Some("record-1".into());
    })));

    // Delegated and sessionless grants.
    for kind in [
        AccessTokenGrantKind::SessionBoundDelegation,
        AccessTokenGrantKind::Sessionless,
    ] {
        assert!(refused(&with_claims(
            &|claims| claims.grant_kind = Some(kind)
        )));
    }

    // No grant kind, but narrowed by an actor or an exact operation.
    assert!(refused(&with_claims(&|claims| {
        claims.grant_kind = None;
        claims.actor = Some(actor());
    })));
    assert!(refused(&with_claims(&|claims| {
        claims.grant_kind = None;
        claims.operation = Some(operation());
    })));
    assert!(refused(&with_claims(&|claims| {
        claims.grant_kind = None;
        claims.actor = Some(actor());
        claims.operation = Some(operation());
        claims.resource_type = Some("graphql_operation".into());
        claims.resource_id = Some("records_count".into());
    })));
}

#[test]
fn stored_reference_predicate_matches_the_request_refusal() {
    let base = user("tenant").reference();
    assert!(!is_delegated_reference(&base));
    let mut unclassified = base.clone();
    unclassified.grant_kind = None;
    assert!(!is_delegated_reference(&unclassified));
    unclassified.resource_type = Some("project".into());
    unclassified.resource_id = Some("p1".into());
    assert!(
        !is_delegated_reference(&unclassified),
        "a resource binding alone is an ordinary user session"
    );
    for (_, reference) in test_delegated_references(&base) {
        assert!(is_delegated_reference(&reference));
    }
    let mut operation_only = base.clone();
    operation_only.grant_kind = None;
    operation_only.operation = Some(agql_auth::ExactOperationBinding::new(
        "RecordsCount",
        "sha256:reviewed-document",
    ));
    assert!(is_delegated_reference(&operation_only));
    // API-token references carry no grant kind and are never refused here.
    let token = AuthPrincipal::ApiToken(ApiTokenPrincipal {
        token_id: Uuid::from_u128(9),
        subject: "service".into(),
        principal_kind: agql_auth::ApiTokenPrincipalKind::service(),
        scopes: vec![],
        audience: None,
        resource_type: None,
        resource_id: None,
        expires_at: OffsetDateTime::UNIX_EPOCH + Duration::days(20_000),
    });
    assert!(!is_delegated_reference(&token.reference()));
}

#[tokio::test]
async fn resolution_refuses_wrong_reference_and_expiry() {
    struct Fixed(agql_auth::ResolvedPrincipal);
    #[async_trait::async_trait]
    impl agql_auth::CurrentPrincipalResolver for Fixed {
        async fn resolve(
            &self,
            _: &PrincipalReference,
        ) -> agql_auth::AuthResult<agql_auth::ResolvedPrincipal> {
            Ok(self.0.clone())
        }
    }
    let principal = user("tenant");
    let reference = principal.reference();
    let expired = agql_auth::ResolvedPrincipal::new(
        reference.clone(),
        principal.clone(),
        reference.expires_at.unwrap(),
    )
    .unwrap();
    assert!(
        resolve_current_reference(
            &(Arc::new(Fixed(expired)) as Arc<dyn agql_auth::CurrentPrincipalResolver>).into(),
            &reference
        )
        .await
        .is_err()
    );
    let current = agql_auth::ResolvedPrincipal::new(
        reference.clone(),
        principal.clone(),
        OffsetDateTime::UNIX_EPOCH,
    )
    .unwrap();
    let cached =
        agql_auth::ResolvedPrincipal::new(reference.clone(), principal, OffsetDateTime::UNIX_EPOCH)
            .unwrap();
    let cached: AiCurrentPrincipalResolver =
        (Arc::new(Fixed(cached)) as Arc<dyn agql_auth::CurrentPrincipalResolver>).into();
    assert!(
        resolve_current_reference(&cached, &reference)
            .await
            .is_err(),
        "expired now even when the resolver timestamp predates expiry"
    );
    let mut wrong = reference.clone();
    wrong.subject = "other".into();
    assert!(
        resolve_current_reference(
            &(Arc::new(Fixed(current)) as Arc<dyn agql_auth::CurrentPrincipalResolver>).into(),
            &wrong
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn stored_reference_resolution_refuses_before_the_host_resolver() {
    struct Counting(std::sync::atomic::AtomicUsize);
    #[async_trait::async_trait]
    impl agql_auth::CurrentPrincipalResolver for Counting {
        async fn resolve(
            &self,
            _: &PrincipalReference,
        ) -> agql_auth::AuthResult<agql_auth::ResolvedPrincipal> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(agql_auth::AuthError::AuthServiceUnavailable)
        }
    }
    let resolver = Arc::new(Counting(std::sync::atomic::AtomicUsize::new(0)));
    let guarded: AiCurrentPrincipalResolver =
        (resolver.clone() as Arc<dyn agql_auth::CurrentPrincipalResolver>).into();
    let base = user("tenant").reference();
    for (_, reference) in test_delegated_references(&base) {
        assert!(matches!(
            resolve_current_reference(&guarded, &reference).await,
            Err(agql_auth::AuthError::Forbidden)
        ));
    }
    assert_eq!(resolver.0.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(resolve_current_reference(&guarded, &base).await.is_err());
    assert_eq!(resolver.0.load(std::sync::atomic::Ordering::SeqCst), 1);
}
