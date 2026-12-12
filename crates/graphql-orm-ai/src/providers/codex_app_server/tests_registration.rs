//! Registration identity and launch profile tests.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::constants::{CODE_MODE_HOST_FEATURE, DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES};
use super::tests::{
    Counters, capability_session_binding, capability_session_binding_with_mode,
    dynamic_registration, pool, reasoning_registration, registration, trusted_bootstrap,
};
use super::{
    AiCodexAppServerLaunchProfile, AiCodexAppServerModelToolMode, AiCodexAppServerProvider,
    AiCodexAppServerRegistration,
};
use crate::{
    AiProvider, AiProviderCapabilitySessionBinding, ModelReasoningEffort,
    ModelReasoningEffortProfile, ProviderError,
};

#[test]
fn registration_binds_supported_protocol_and_all_immutable_identity_members() {
    let first = registration("1.0.0");
    let same = registration("1.0.0");
    let changed = registration("2.0.0");
    assert_eq!(first.identity(), same.identity());
    assert_ne!(first.identity(), changed.identity());
    assert_ne!(first.identity(), dynamic_registration("1.0.0").identity());
    assert!(matches!(
        AiCodexAppServerRegistration::new(
            "profile-1",
            "model-1",
            "a".repeat(64),
            "1.0.0",
            "sandbox-empty",
            "future-protocol",
        ),
        Err(ProviderError::InvalidConfiguration(_))
    ));
}

#[test]
fn reasoning_effort_profile_and_session_fingerprints_are_registration_frozen() {
    let baseline = registration("1.0.0");
    let reviewed = reasoning_registration("1.0.0", false);
    assert_ne!(baseline.identity(), reviewed.identity());
    let profile = reviewed
        .reasoning_effort_profile()
        .expect("reasoning-effort profile should be registered");
    assert_eq!(profile.model(), "model-1");
    assert_eq!(profile.default(), ModelReasoningEffort::Medium);
    assert_eq!(profile.supported().len(), 6);

    let efforts = [
        ModelReasoningEffort::Unspecified,
        ModelReasoningEffort::None,
        ModelReasoningEffort::Low,
        ModelReasoningEffort::Medium,
        ModelReasoningEffort::High,
        ModelReasoningEffort::XHigh,
        ModelReasoningEffort::Max,
    ];
    let fingerprints = efforts
        .into_iter()
        .map(|effort| {
            reviewed
                .provider_session_fingerprint(effort)
                .expect("every reviewed effort should fingerprint")
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(fingerprints.len(), efforts.len());
    let subset = ModelReasoningEffortProfile::new(
        "model-1",
        [ModelReasoningEffort::Low, ModelReasoningEffort::Medium],
        ModelReasoningEffort::Medium,
    )
    .expect("Codex subset should validate");
    let subset_registration = (*registration("1.0.0"))
        .clone()
        .with_reasoning_effort_profile(subset)
        .expect("exact-model subset should bind");
    assert!(
        subset_registration
            .provider_session_fingerprint(ModelReasoningEffort::Low)
            .is_ok()
    );
    assert!(matches!(
        subset_registration.provider_session_fingerprint(ModelReasoningEffort::High),
        Err(ProviderError::Unsupported)
    ));
    let wrong_model = ModelReasoningEffortProfile::new(
        "other-model",
        [ModelReasoningEffort::Medium],
        ModelReasoningEffort::Medium,
    )
    .expect("standalone profile should validate");
    assert!(matches!(
        (*registration("1.0.0"))
            .clone()
            .with_reasoning_effort_profile(wrong_model),
        Err(ProviderError::InvalidConfiguration(_))
    ));
}

#[test]
fn guarded_source_delivery_changes_identity_and_invalidates_old_capability_binding() {
    let base = dynamic_registration("1.0.0");
    let legacy_identity = base.identity().to_owned();
    let legacy_binding = capability_session_binding(&base, ModelReasoningEffort::Unspecified);
    let admitted = (*base)
        .clone()
        .with_capability_session_binding(legacy_binding.clone())
        .unwrap();
    assert_eq!(admitted.identity(), legacy_identity);
    let guarded = admitted.with_guarded_tool_result_source_delivery();
    assert_ne!(guarded.identity(), legacy_identity);
    assert!(!guarded.admits_provider_session_fingerprint(legacy_binding.fingerprint()));
    assert!(
        guarded
            .clone()
            .with_capability_session_binding(legacy_binding)
            .is_err()
    );
    let new_binding = capability_session_binding(&guarded, ModelReasoningEffort::Unspecified);
    assert!(guarded.with_capability_session_binding(new_binding).is_ok());
}

#[test]
fn legacy_dynamic_factory_refuses_protected_source_capability() {
    let counters = Arc::new(Counters::new());
    let reviewed = (*dynamic_registration("1.0.0"))
        .clone()
        .with_guarded_tool_result_source_delivery();
    let provider = Arc::new(AiCodexAppServerProvider::new(
        Arc::new(reviewed),
        pool(counters.clone(), 1, 2),
    ));
    assert!(provider.capabilities().custom_tools);
    assert!(!provider.supports_tool_result_source_delivery());
    assert!(!provider.supports_tool_result_images());
    assert_eq!(counters.launches.load(Ordering::SeqCst), 0);
    assert_eq!(counters.turns.load(Ordering::SeqCst), 0);
}

#[test]
fn capability_session_admission_validates_the_embedded_registration_identity() {
    let base = dynamic_registration("1.0.0");
    let identity = base.identity().to_owned();
    let binding = capability_session_binding(&base, ModelReasoningEffort::Unspecified);
    let admitted = (*base)
        .clone()
        .with_capability_session_binding(binding.clone())
        .expect("exact binding should be admitted");
    assert_eq!(admitted.identity(), identity);
    assert!(admitted.admits_provider_session_fingerprint(binding.fingerprint()));
    assert!(
        admitted.admits_provider_session_effort(
            binding.fingerprint(),
            ModelReasoningEffort::Unspecified,
        )
    );
    let changed = admitted.with_bootstrap_instructions(trusted_bootstrap());
    assert!(!changed.admits_provider_session_fingerprint(binding.fingerprint()));

    let eager = capability_session_binding_with_mode(
        &base,
        ModelReasoningEffort::Unspecified,
        crate::AiCapabilityDeliveryMode::EagerExact,
    );
    let eager_registration = (*base)
        .clone()
        .with_capability_session_binding(eager.clone())
        .expect("a frozen eager direct-tool binding should be admitted");
    assert!(eager_registration.admits_provider_session_effort(
        eager.fingerprint(),
        ModelReasoningEffort::Unspecified,
    ));

    let wrong_identity = AiProviderCapabilitySessionBinding::new(
        crate::AiCapabilityDeliveryMode::FixedBroker,
        "c".repeat(64),
        binding.static_bootstrap_tool_fingerprints().clone(),
        binding.provider_projection_version(),
        binding.model(),
        binding.reasoning_effort(),
        "f".repeat(64),
    )
    .expect("synthetic mismatched binding should be structurally valid");
    assert!(matches!(
        (*base)
            .clone()
            .with_capability_session_binding(wrong_identity),
        Err(ProviderError::InvalidConfiguration(_))
    ));

    let wrong_model = AiProviderCapabilitySessionBinding::new(
        crate::AiCapabilityDeliveryMode::FixedBroker,
        "c".repeat(64),
        binding.static_bootstrap_tool_fingerprints().clone(),
        binding.provider_projection_version(),
        "other-model",
        binding.reasoning_effort(),
        binding.registration_identity(),
    )
    .expect("synthetic mismatched binding should be structurally valid");
    assert!(matches!(
        (*base).clone().with_capability_session_binding(wrong_model),
        Err(ProviderError::InvalidConfiguration(_))
    ));
}

#[test]
fn dynamic_tools_only_profile_requires_direct_model_and_closes_native_surfaces() {
    for mode in [
        AiCodexAppServerModelToolMode::CodeMode,
        AiCodexAppServerModelToolMode::CodeModeOnly,
    ] {
        assert!(matches!(
            AiCodexAppServerLaunchProfile::experimental_dynamic_tools_only_v1(mode),
            Err(ProviderError::InvalidConfiguration(_))
        ));
    }
    let profile = AiCodexAppServerLaunchProfile::experimental_dynamic_tools_only_v1(
        AiCodexAppServerModelToolMode::Direct,
    )
    .expect("direct-tool profile should validate");
    assert!(profile.supports_experimental_dynamic_tools());
    assert!(profile.requires_isolated_configuration_home());
    let arguments = profile.codex_arguments();
    assert_eq!(
        &arguments[..3],
        ["app-server", "--stdio", "--strict-config"]
    );
    assert!(!arguments.contains(&"--enable"));
    for feature in DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES {
        if *feature == CODE_MODE_HOST_FEATURE {
            assert!(
                !arguments
                    .windows(2)
                    .any(|pair| pair == ["--disable", *feature]),
                "Codex 0.148.0 requires the process-level {feature} gate for direct dynamicToolCall delivery"
            );
            continue;
        }
        assert!(
            arguments
                .windows(2)
                .any(|pair| pair == ["--disable", *feature]),
            "missing disabled feature {feature}"
        );
    }

    let web_profile = profile.with_web_search(true);
    let web_arguments = web_profile.codex_arguments();
    assert!(web_profile.web_search_enabled());
    assert!(
        !web_arguments
            .windows(2)
            .any(|pair| pair == ["--disable", "standalone_web_search"])
    );
    for feature in DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES {
        if matches!(*feature, CODE_MODE_HOST_FEATURE | "standalone_web_search") {
            continue;
        }
        assert!(
            web_arguments
                .windows(2)
                .any(|pair| pair == ["--disable", *feature]),
            "web search must not widen native feature {feature}"
        );
    }
}
