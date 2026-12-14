//! Disabled-feature (`not(feature = "tool-media-image")`) fail-closed regression tests
//! covering startup validation, media preflight, and retained-image reopening.

use super::*;
use crate::{
    AiToolImageFieldBindings, AiToolImageReference, AiToolResultDisclosureContext,
    AiToolResultDisclosurePurpose, AiToolResultMediaLimits, AiToolResultMediaPolicy,
};

struct NoopMediaResolver;

#[async_trait]
impl crate::AiToolResultMediaResolver for NoopMediaResolver {
    async fn resolve_for_provider(
        &self,
        _principal: &ResolvedPrincipal,
        _descriptor: &AiToolDescriptor,
        _context: &AiToolResultDisclosureContext,
        _reference: &AiToolImageReference,
    ) -> Result<crate::AiResolvedToolImage, AiError> {
        Err(AiError::Forbidden)
    }
}

struct MediaCapableProvider;

#[async_trait]
impl crate::AiProvider for MediaCapableProvider {
    fn adapter_id(&self) -> crate::ProviderAdapterId {
        crate::ProviderAdapterId::for_kind(ProviderKind::OpenAiCompatible)
    }

    fn capabilities(&self) -> crate::ProviderCapabilities {
        crate::ProviderCapabilities {
            image_input: true,
            provider_retained_continuation: true,
            ..MockProvider::new(Vec::new()).capabilities()
        }
    }

    fn supports_tool_result_images(&self) -> bool {
        true
    }

    fn supports_tool_result_source_delivery(&self) -> bool {
        true
    }

    fn supports_tool_result_image_policy(&self, _descriptor: &AiToolDescriptor) -> bool {
        true
    }

    async fn stream(
        &self,
        _request: crate::ModelDispatchRequest,
        _context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        Err(ProviderError::Unavailable)
    }
}

const PREVIEW_TOOL_SDL: &str = r#"
type Query { Preview: Preview! }
type Preview { Reference: String, Sha256: String, Mime: String, Width: Int, Height: Int, CapturedAtMs: Int, RetainedUntilMs: Int }
"#;

fn preview_disclosure() -> AiDisclosureSchema {
    let rule = AiDisclosureRule::exportable(DataClassification::Restricted);
    let fields = [
        "Reference",
        "Sha256",
        "Mime",
        "Width",
        "Height",
        "CapturedAtMs",
        "RetainedUntilMs",
    ];
    AiDisclosureSchema::new(
        "preview-disclosure-v1",
        AiDisclosureShape::object(
            rule,
            [(
                "Preview".into(),
                AiDisclosureShape::object(
                    rule,
                    fields
                        .into_iter()
                        .map(|name| (name.into(), AiDisclosureShape::scalar(rule))),
                ),
            )],
        ),
    )
    .expect("preview disclosure should validate")
}

fn preview_descriptor(with_media: bool) -> (AiToolDescriptor, AiDisclosureSchema) {
    let disclosure = preview_disclosure();
    let document = "query Preview { Preview { Reference Sha256 Mime Width Height CapturedAtMs RetainedUntilMs } }";
    let contract = GraphqlOperationContract::new(
        GraphqlExecutionTargetId::parse("local-application").expect("target ID should validate"),
        crate::finished_schema_fingerprint(PREVIEW_TOOL_SDL),
        "Preview",
        document,
        "preview-projection-v1",
        disclosure.fingerprint().to_owned(),
    )
    .expect("GraphQL contract should validate");
    let descriptor = AiToolDescriptor::new(
        "records.preview",
        "Read one preview record",
        AiToolOperationKind::Query,
        document,
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }),
    )
    .expect("tool descriptor should validate")
    .with_result_projection("preview-projection-v1")
    .with_graphql_contract(contract);
    let descriptor = if with_media {
        let policy = AiToolResultMediaPolicy::new(
            "preview-v1",
            vec![vec!["Preview".into()]],
            AiToolImageFieldBindings::new(
                "Reference",
                "Sha256",
                "Mime",
                "Width",
                "Height",
                "CapturedAtMs",
                "RetainedUntilMs",
            )
            .expect("field bindings should validate"),
            AiToolResultMediaLimits::new(1, 4 * 1024 * 1024, 1536, 4_000_000, 300_000, 5_000)
                .expect("media limits should validate"),
            DataClassification::Restricted,
        )
        .expect("media policy should validate");
        descriptor
            .with_result_media(policy)
            .expect("media descriptor should validate")
    } else {
        descriptor
    };
    (descriptor, disclosure)
}

fn base_runtime_builder(
    principal: AuthPrincipal,
    catalog: AiToolCatalog,
    target_sdl: &str,
) -> AiRuntimeBuilder {
    let mut targets = GraphqlExecutionTargetRegistry::new();
    targets
        .register(GraphqlExecutionTarget {
            id: GraphqlExecutionTargetId::parse("local-application")
                .expect("target ID should validate"),
            class: GraphqlExecutionTargetClass::Local,
            audience: None,
            resource_type: None,
            resource_id: None,
            schema_fingerprint: crate::finished_schema_fingerprint(target_sdl),
        })
        .expect("target registration should succeed");
    AiRuntime::builder()
        .maximum_tool_maturity(ToolMaturity::ReadOnly)
        .principal_resolver(Arc::new(Resolver(principal)))
        .access_policy(Arc::new(AllowAccess))
        .tool_authorization_policy(Arc::new(AllowTools(Arc::new(AtomicUsize::new(1)))))
        .request_context_factory(Arc::new(ContextFactory))
        .graphql_executor(Arc::new(Executor {
            fail: Arc::new(AtomicBool::new(false)),
            refusal: Arc::new(AtomicUsize::new(0)),
            completed: Arc::new(AtomicUsize::new(0)),
        }))
        .graphql_targets(targets)
        .egress_policy(Arc::new(AllowEgress))
        .deployment_egress(AiDeploymentEgressBoundary {
            allowed_destination_trust: [AiDestinationTrust::ManagedProvider].into_iter().collect(),
            allowed_capabilities: [
                AiEgressCapability::ModelInference,
                AiEgressCapability::ToolResult,
                AiEgressCapability::ImageAnalysis,
            ]
            .into_iter()
            .collect(),
            maximum_classification: DataClassification::Restricted,
            maximum_bytes: 16 * 1024 * 1024,
            maximum_attachments: 4,
        })
        .tool_catalog(catalog)
        .secret_store(Arc::new(EnvironmentSecretStore::new()))
        .content_protection_policy_resolver(Arc::new(ProtectionPolicy))
        .content_protector(Arc::new(DatabaseManagedContentProtector))
}

fn test_principal() -> AuthPrincipal {
    AuthPrincipal::from(
        AuthUser::new("disabled-media-user".to_owned(), Uuid::new_v4())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some("provider-tenant".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    )
}

#[test]
fn runtime_builder_rejects_result_media_tool_without_feature() {
    let (descriptor, disclosure) = preview_descriptor(true);
    let mut catalog = AiToolCatalog::new();
    catalog
        .register_with_disclosure(PREVIEW_TOOL_SDL, descriptor, disclosure)
        .expect("media tool should register into catalog");

    // Both with and without a registered resolver, startup must fail fast naming `tool-media-image`.
    for register_resolver in [false, true] {
        let mut builder = base_runtime_builder(test_principal(), catalog.clone(), PREVIEW_TOOL_SDL);
        if register_resolver {
            builder = builder
                .tool_result_media_resolver("preview-v1", Arc::new(NoopMediaResolver))
                .expect("resolver registration syntax should validate");
        }
        let Err(error) = builder.build() else {
            panic!("runtime build must reject result_media tools without tool-media-image");
        };
        match error {
            AiError::InvalidConfiguration(message) => {
                assert!(
                    message.contains("tool-media-image"),
                    "expected configuration error naming tool-media-image, got: {message}"
                );
            }
            other => panic!("expected AiError::InvalidConfiguration, got: {other:?}"),
        }
    }
}

#[test]
fn runtime_builder_rejects_media_resolver_without_feature_and_accepts_plain_runtime() {
    let (plain_descriptor, disclosure) = preview_descriptor(false);
    let mut plain_catalog = AiToolCatalog::new();
    plain_catalog
        .register_with_disclosure(PREVIEW_TOOL_SDL, plain_descriptor, disclosure)
        .expect("plain tool should register into catalog");

    let Err(error) =
        base_runtime_builder(test_principal(), plain_catalog.clone(), PREVIEW_TOOL_SDL)
            .tool_result_media_resolver("preview-v1", Arc::new(NoopMediaResolver))
            .expect("resolver registration syntax should validate")
            .build()
    else {
        panic!("runtime build must reject tool_result_media_resolver without tool-media-image");
    };
    match error {
        AiError::InvalidConfiguration(message) => {
            assert!(
                message.contains("tool-media-image"),
                "expected configuration error naming tool-media-image, got: {message}"
            );
        }
        other => panic!("expected AiError::InvalidConfiguration, got: {other:?}"),
    }

    // Legitimate non-media hosts with neither result_media tools nor resolvers still build cleanly.
    assert!(
        base_runtime_builder(test_principal(), plain_catalog, PREVIEW_TOOL_SDL)
            .build()
            .is_ok(),
        "non-media runtime should build without tool-media-image"
    );
}

#[test]
fn preflight_tool_result_media_fails_closed_for_media_descriptor_and_allows_plain_descriptor() {
    let (plain_descriptor, disclosure) = preview_descriptor(false);
    let (media_descriptor, _) = preview_descriptor(true);
    let mut plain_catalog = AiToolCatalog::new();
    plain_catalog
        .register_with_disclosure(PREVIEW_TOOL_SDL, plain_descriptor.clone(), disclosure)
        .expect("plain tool should register into catalog");

    let Ok(runtime) = base_runtime_builder(test_principal(), plain_catalog, PREVIEW_TOOL_SDL)
        .provider(Arc::new(MediaCapableProvider))
        .expect("provider should register")
        .build()
    else {
        panic!("non-media runtime should build");
    };
    let adapter = crate::ProviderAdapterId::for_kind(ProviderKind::OpenAiCompatible);

    assert!(matches!(
        runtime.preflight_tool_result_media(&media_descriptor, Some(&adapter)),
        Err(AiError::Forbidden)
    ));
    runtime
        .preflight_tool_result_media(&plain_descriptor, Some(&adapter))
        .expect("descriptor without result_media should pass preflight");
}

#[tokio::test]
async fn reopen_tool_images_fails_closed_with_retained_images_and_allows_empty_list() {
    let fixture = fixture(Vec::new()).await;
    let service = OrmAiApplicationToolCallService::new(
        fixture.run_service.clone(),
        fixture.runtime.clone(),
        fixture.audit.clone(),
        Arc::new(SystemClock),
        AiApplicationToolCallLimits::new(
            8192,
            16384,
            4,
            4,
            Duration::seconds(30),
            Duration::seconds(10),
        )
        .expect("tool call limits should validate"),
    );

    let registered_descriptor = fixture
        .runtime
        .tool_catalog()
        .descriptors()
        .next()
        .expect("default fixture should register at least one non-media tool");
    let provenance: crate::AiToolExecutionProvenance = serde_json::from_value(json!({
        "session_id": fixture.lease.session_id().0,
        "run_id": fixture.lease.run_id().0,
        "tool_call_id": Uuid::new_v4(),
        "attempt_id": fixture.lease.attempt_id(),
        "lease_generation": fixture.lease.lease_generation(),
        "effect_attempt_id": fixture.lease.attempt_id(),
        "effect_lease_generation": fixture.lease.lease_generation(),
        "provider_kind": ProviderKind::OpenAi,
        "provider_model": "mock-model",
        "provider_profile_id": "mock-profile",
        "provider_call_id": "call-1",
        "provider_response_id": null,
        "budget_reservation_id": Uuid::new_v4(),
        "execution_selection": null,
        "provider_registration_fingerprint": null,
        "tool_fingerprint": registered_descriptor.fingerprint,
        "argument_hash": "a".repeat(64),
        "approval_id": null,
        "approval_binding_hash": null
    }))
    .expect("test execution provenance should deserialize");

    let empty_source = crate::tool_media::RetainedToolResultSource {
        format_version: 1,
        execution: provenance.clone(),
        principal: fixture.lease.principal_reference().clone(),
        scope: fixture.scope.clone(),
        result_sha256: "b".repeat(64),
        disclosure_fingerprint: "c".repeat(64),
        classification: DataClassification::Internal,
        trust: AiSourceTrust::ResolverResult,
        delegation_reference: None,
        images: Vec::new(),
        provider_cursor_fingerprint: None,
        effect_attempt_id: fixture.lease.attempt_id(),
        effect_lease_generation: fixture.lease.lease_generation(),
    };
    let empty_context = AiToolResultDisclosureContext::from_retained(
        empty_source,
        &fixture.lease,
        AiToolResultDisclosurePurpose::Continuation,
    )
    .expect("empty-image disclosure context should validate");

    let reopened = service
        .reopen_tool_images(&fixture.lease, &empty_context)
        .await
        .expect("empty image list should succeed without tool-media-image");
    assert!(reopened.is_empty());

    let image_ref: AiToolImageReference = serde_json::from_value(json!({
        "reference": Uuid::new_v4(),
        "sha256": "d".repeat(64),
        "mime": "image/png",
        "width": 2,
        "height": 3,
        "captured_at_ms": 1_000,
        "action_expires_at_ms": 1_010,
        "retained_until_ms": 2_000
    }))
    .expect("image reference should deserialize");
    let media_source = crate::tool_media::RetainedToolResultSource {
        format_version: 1,
        execution: provenance,
        principal: fixture.lease.principal_reference().clone(),
        scope: fixture.scope.clone(),
        result_sha256: "b".repeat(64),
        disclosure_fingerprint: "c".repeat(64),
        classification: DataClassification::Restricted,
        trust: AiSourceTrust::ResolverResult,
        delegation_reference: None,
        images: vec![image_ref],
        provider_cursor_fingerprint: None,
        effect_attempt_id: fixture.lease.attempt_id(),
        effect_lease_generation: fixture.lease.lease_generation(),
    };
    let media_context = AiToolResultDisclosureContext::from_retained(
        media_source,
        &fixture.lease,
        AiToolResultDisclosurePurpose::Continuation,
    )
    .expect("media disclosure context should validate");

    assert!(matches!(
        service
            .reopen_tool_images(&fixture.lease, &media_context)
            .await,
        Err(AiError::Forbidden)
    ));
}
