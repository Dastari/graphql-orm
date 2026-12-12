//! Delivery mode, surface, broker definition and session binding tests.

use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};

use agql_auth::FixedClock;
use serde_json::json;
use time::{Duration, OffsetDateTime};

use super::arguments::{BrokerDiscoverArguments, BrokerExecuteArguments, insert_broker_argument};
use super::definitions::{discovery_definition, fixed_broker_definitions};
use super::tests::{Authority, CurrentIndex, Resolver, definition, index, principal};
use super::{
    AI_CAPABILITY_DISCOVER_TOOL_ID, AI_CAPABILITY_EXECUTE_TOOL_ID, AiCapabilityBrokerSession,
    AiCapabilityDeliveryDecision, AiCapabilityDeliveryLimits, AiCapabilityDeliveryMode,
    AiCapabilityDeliveryTurn, AiCapabilityDiscoveryBroker, AiProviderCapabilitySessionBinding,
    prepare_capability_delivery_surface, select_capability_delivery_mode,
};
use crate::{AiCapabilityIndexSet, AiError, ModelReasoningEffort, ProviderCapabilities};

#[test]
fn discovery_optional_filters_match_the_broker_contract() {
    let definition = discovery_definition(Some("index"));
    let validator = jsonschema::validator_for(&definition.parameters).unwrap();
    for arguments in [
        json!({"text":"reviewed record", "maximumResults":8}),
        json!({"text":"reviewed record", "maximumResults":8, "namespace":null, "kind":null, "entityOrClass":null}),
    ] {
        assert!(validator.is_valid(&arguments));
        let parsed: BrokerDiscoverArguments = serde_json::from_value(arguments).unwrap();
        assert!(
            parsed.namespace.is_none() && parsed.kind.is_none() && parsed.entity_or_class.is_none()
        );
        assert_eq!(parsed.maximum_results, 8);
    }
    for arguments in [
        json!({"text":"record"}),
        json!({"text":"record", "maximumResults":0}),
        json!({"text":"record", "maximumResults":33}),
        json!({"text":"record", "maximumResults":8, "kind":"mutation"}),
        json!({"text":"record", "maximumResults":8, "unknown":true}),
    ] {
        assert!(!validator.is_valid(&arguments));
    }
}

#[test]
fn large_surfaces_default_to_the_fixed_broker_and_hosts_can_opt_out() {
    let provider = ProviderCapabilities {
        capability_delivery_modes: BTreeSet::from([
            AiCapabilityDeliveryMode::ProviderDeferred,
            AiCapabilityDeliveryMode::FixedBroker,
        ]),
        ..ProviderCapabilities::default()
    };
    let select = |limits| {
        select_capability_delivery_mode(&provider, 55, 4_917_706, false, limits)
            .unwrap()
            .mode()
    };
    // Default: no mode whose request size grows with the catalogue.
    assert!(AiCapabilityDeliveryLimits::default().prefer_fixed_broker_for_large_surfaces);
    assert_eq!(
        select(AiCapabilityDeliveryLimits::default()),
        AiCapabilityDeliveryMode::FixedBroker
    );
    // Opt-out: native deferred loading as before, with the same binding
    // fingerprint a host that never opted in had.
    let opted_out =
        AiCapabilityDeliveryLimits::default().with_provider_deferred_for_large_surfaces();
    assert_eq!(
        select(opted_out),
        AiCapabilityDeliveryMode::ProviderDeferred
    );
    let binding = |mode| {
        AiProviderCapabilitySessionBinding::new(
            mode,
            "a".repeat(64),
            BTreeSet::new(),
            "v1",
            "model",
            ModelReasoningEffort::default(),
            "b".repeat(64),
        )
        .unwrap()
    };
    assert_eq!(
        binding(select(opted_out)).fingerprint(),
        "525f9e792f18b8e566073f853724cd03161da7535a59dd5d9d9c1420e501f9dc"
    );
    // A small surface stays eager, and a provider without the fixed
    // broker keeps native deferred loading.
    let eager = ProviderCapabilities {
        capability_delivery_modes: BTreeSet::from([
            AiCapabilityDeliveryMode::EagerExact,
            AiCapabilityDeliveryMode::ProviderDeferred,
            AiCapabilityDeliveryMode::FixedBroker,
        ]),
        ..ProviderCapabilities::default()
    };
    assert_eq!(
        select_capability_delivery_mode(
            &eager,
            2,
            1_024,
            false,
            AiCapabilityDeliveryLimits::default()
        )
        .unwrap()
        .mode(),
        AiCapabilityDeliveryMode::EagerExact
    );
    let native_only = ProviderCapabilities {
        capability_delivery_modes: BTreeSet::from([AiCapabilityDeliveryMode::ProviderDeferred]),
        ..ProviderCapabilities::default()
    };
    assert_eq!(
        select_capability_delivery_mode(
            &native_only,
            55,
            4_917_706,
            false,
            AiCapabilityDeliveryLimits::default()
        )
        .unwrap()
        .mode(),
        AiCapabilityDeliveryMode::ProviderDeferred
    );
    // The default serializes without the field and a configuration
    // stored without it reads as the new default; an explicit opt-out
    // round-trips.
    let default_value = serde_json::to_value(AiCapabilityDeliveryLimits::default()).unwrap();
    assert!(
        default_value
            .get("prefer_fixed_broker_for_large_surfaces")
            .is_none()
    );
    let stored: AiCapabilityDeliveryLimits = serde_json::from_value(json!({
        "maximum_eager_definitions": 16,
        "maximum_eager_definition_bytes": 262_144,
        "maximum_deferred_definitions": 8
    }))
    .unwrap();
    assert!(stored.prefer_fixed_broker_for_large_surfaces);
    let opted_out_value = serde_json::to_value(opted_out).unwrap();
    assert_eq!(
        opted_out_value["prefer_fixed_broker_for_large_surfaces"],
        false
    );
    assert_eq!(
        serde_json::from_value::<AiCapabilityDeliveryLimits>(opted_out_value).unwrap(),
        opted_out
    );
}

#[test]
fn frozen_retained_and_large_native_surfaces_select_distinct_modes() {
    let mut capabilities = ProviderCapabilities {
        custom_tools: true,
        ..ProviderCapabilities::default()
    };
    capabilities.capability_delivery_modes = BTreeSet::from([
        AiCapabilityDeliveryMode::EagerExact,
        AiCapabilityDeliveryMode::ProviderDeferred,
        AiCapabilityDeliveryMode::FixedBroker,
    ]);
    let limits = AiCapabilityDeliveryLimits::default();
    assert_eq!(
        select_capability_delivery_mode(&capabilities, 2, 1_024, false, limits)
            .expect("small surface should select")
            .mode(),
        AiCapabilityDeliveryMode::EagerExact
    );
    let limits = AiCapabilityDeliveryLimits {
        prefer_fixed_broker_for_large_surfaces: true,
        ..limits
    };
    // A surface above the eager limits never selects the mode that sends
    // every definition while the provider also offers the fixed broker.
    assert_eq!(
        select_capability_delivery_mode(&capabilities, 55, 4_917_706, false, limits)
            .expect("large surface should select")
            .mode(),
        AiCapabilityDeliveryMode::FixedBroker
    );
    assert_eq!(
        select_capability_delivery_mode(
            &capabilities,
            usize::from(limits.maximum_eager_definitions) + 1,
            1_024,
            false,
            limits
        )
        .expect("count above the eager limit should select")
        .mode(),
        AiCapabilityDeliveryMode::FixedBroker
    );
    // Without a declared fixed broker, native deferred loading remains
    // the only admissible mode for the same surface.
    let mut native_only = capabilities.clone();
    native_only
        .capability_delivery_modes
        .remove(&AiCapabilityDeliveryMode::FixedBroker);
    assert_eq!(
        select_capability_delivery_mode(&native_only, 55, 4_917_706, false, limits)
            .expect("native-only surface should select")
            .mode(),
        AiCapabilityDeliveryMode::ProviderDeferred
    );
    // A surface within the eager limits keeps native deferred loading
    // when the provider declares no eager mode.
    let mut no_eager = capabilities.clone();
    no_eager
        .capability_delivery_modes
        .remove(&AiCapabilityDeliveryMode::EagerExact);
    assert_eq!(
        select_capability_delivery_mode(&no_eager, 2, 1_024, false, limits)
            .expect("small deferred surface should select")
            .mode(),
        AiCapabilityDeliveryMode::ProviderDeferred
    );
    assert_eq!(
        select_capability_delivery_mode(&capabilities, 55, 4_917_706, true, limits)
            .expect("frozen surface should select")
            .mode(),
        AiCapabilityDeliveryMode::FixedBroker
    );

    capabilities.capability_delivery_modes =
        BTreeSet::from([AiCapabilityDeliveryMode::ClientDeferred]);
    assert!(matches!(
        select_capability_delivery_mode(&capabilities, 55, 4_917_706, true, limits),
        Err(AiError::InvalidConfiguration(_))
    ));
}

#[test]
fn deferred_and_fixed_surfaces_remain_small_and_mode_exact() {
    let fingerprint = "a".repeat(64);
    let definitions = (0..55)
        .map(|index| {
            let mut definition = definition(&format!("jim.generated.{index:02}"));
            definition.parameters["properties"]["id"]["description"] = json!("x".repeat(90_000));
            definition
        })
        .collect::<Vec<_>>();
    assert!(
        definitions
            .iter()
            .map(|definition| serde_json::to_vec(definition).expect("definition").len())
            .sum::<usize>()
            >= 4_900_000
    );
    let provider_deferred = prepare_capability_delivery_surface(
        AiCapabilityDeliveryDecision {
            mode: AiCapabilityDeliveryMode::ProviderDeferred,
        },
        &fingerprint,
        definitions.clone(),
    )
    .expect("native deferred surface should project");
    assert!(
        provider_deferred
            .tools()
            .iter()
            .all(|tool| tool.defer_loading)
    );

    let client = prepare_capability_delivery_surface(
        AiCapabilityDeliveryDecision {
            mode: AiCapabilityDeliveryMode::ClientDeferred,
        },
        &fingerprint,
        definitions.clone(),
    )
    .expect("client discovery surface should project");
    assert_eq!(client.tools().len(), 1);
    assert_eq!(client.tools()[0].tool_id, "graphql.capabilities.discover");
    assert!(
        serde_json::to_vec(client.tools())
            .expect("client surface")
            .len()
            < 4_096
    );

    let fixed = prepare_capability_delivery_surface(
        AiCapabilityDeliveryDecision {
            mode: AiCapabilityDeliveryMode::FixedBroker,
        },
        &fingerprint,
        definitions,
    )
    .expect("fixed broker should project");
    assert_eq!(fixed.tools().len(), 5);
    assert!(
        serde_json::to_vec(fixed.tools())
            .expect("fixed surface")
            .len()
            < 12_288
    );
    assert!(
        fixed
            .tools()
            .iter()
            .all(|tool| serde_json::to_vec(tool).is_ok_and(|bytes| bytes.len() < 4_096)),
        "{:?}",
        fixed
            .tools()
            .iter()
            .map(|tool| (
                tool.tool_id.clone(),
                serde_json::to_vec(tool).unwrap().len()
            ))
            .collect::<Vec<_>>()
    );
}

#[test]
fn run_delivery_keeps_exact_static_bootstrap_while_generated_reads_defer() {
    let principal = principal();
    let index = index("target-policy-v1");
    let index_set =
        AiCapabilityIndexSet::compile([Arc::clone(&index)]).expect("capability index set");
    let broker = Arc::new(
        AiCapabilityDiscoveryBroker::new(
            Arc::new(Resolver(principal)),
            Arc::new(CurrentIndex(RwLock::new(index.clone()))),
            Arc::new(Authority {
                allowed: AtomicBool::new(true),
                policy_fingerprint: RwLock::new("current-policy-v1".to_owned()),
            }),
            Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH)),
            Duration::seconds(30),
        )
        .expect("broker"),
    );
    let static_tool = definition("jim.jobs_list");
    let binding = AiProviderCapabilitySessionBinding::new(
        AiCapabilityDeliveryMode::FixedBroker,
        index_set.fingerprint(),
        BTreeSet::from([static_tool.fingerprint.clone()]),
        "provider-projection-v1",
        "gpt-test",
        ModelReasoningEffort::Unspecified,
        "f".repeat(64),
    )
    .expect("session binding");
    let capabilities = ProviderCapabilities {
        custom_tools: true,
        capability_delivery_modes: BTreeSet::from([AiCapabilityDeliveryMode::FixedBroker]),
        ..ProviderCapabilities::default()
    };
    let delivery = AiCapabilityDeliveryTurn::select(
        &capabilities,
        index_set.fingerprint(),
        vec![static_tool.clone()],
        true,
        binding,
        broker,
        AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default())
            .expect("broker session"),
    )
    .expect("fixed delivery");
    let surface = delivery.current_surface();
    assert_eq!(surface.mode(), AiCapabilityDeliveryMode::FixedBroker);
    assert_eq!(surface.tools().len(), 6);
    assert!(surface.tools().contains(&static_tool));
    #[cfg(feature = "provider-grok-acp")]
    {
        let registration = crate::providers::AiGrokAcpRegistration::new(
            "grok-binding-test".into(),
            "grok-4.7".into(),
            "a".repeat(64),
            "1.0.40".into(),
            "isolated-test".into(),
            crate::ModelReasoningEffortProfile::new(
                "grok-4.7",
                [ModelReasoningEffort::Low],
                ModelReasoningEffort::Low,
            )
            .unwrap(),
            ModelReasoningEffort::Low,
            "Authorized reads only.".into(),
            delivery.current_tools(),
            16_384,
            2_048,
            8,
        )
        .unwrap();
        let binding = AiProviderCapabilitySessionBinding::new(
            AiCapabilityDeliveryMode::FixedBroker,
            index_set.fingerprint(),
            BTreeSet::from([static_tool.fingerprint.clone()]),
            "grok-acp-v1",
            registration.model(),
            registration.reasoning_effort(),
            registration.identity(),
        )
        .unwrap();
        assert!(
            registration
                .clone()
                .with_capability_binding(binding.clone())
                .is_ok()
        );
        let wrong_static = AiProviderCapabilitySessionBinding::new(
            AiCapabilityDeliveryMode::FixedBroker,
            index_set.fingerprint(),
            BTreeSet::new(),
            "grok-acp-v1",
            registration.model(),
            registration.reasoning_effort(),
            registration.identity(),
        )
        .unwrap();
        assert!(
            registration
                .clone()
                .with_capability_binding(wrong_static)
                .is_err()
        );
        let wrong_index = AiProviderCapabilitySessionBinding::new(
            AiCapabilityDeliveryMode::FixedBroker,
            "d".repeat(64),
            BTreeSet::from([static_tool.fingerprint.clone()]),
            "grok-acp-v1",
            registration.model(),
            registration.reasoning_effort(),
            registration.identity(),
        )
        .unwrap();
        // 6A: a FixedBroker binding is catalogue-independent. A different
        // index fingerprint is validated and dropped, so the binding is
        // identical and still admitted; describe/execute revalidate drift.
        assert_eq!(wrong_index.fingerprint(), binding.fingerprint());
        assert_eq!(wrong_index.capability_index_fingerprint(), None);
        assert!(registration.with_capability_binding(wrong_index).is_ok());
    }
    assert!(
        surface
            .tools()
            .iter()
            .any(|definition| { definition.tool_id == AI_CAPABILITY_DISCOVER_TOOL_ID })
    );
    let clone = delivery.clone();
    assert!(delivery.shares_run_state(&clone));
    assert!(matches!(
        clone.set_static_bootstrap_offering(&BTreeSet::from(["0".repeat(64)])),
        Err(AiError::Forbidden)
    ));
    assert!(delivery.matches_offered_tools(surface.tools()));
    let frozen = surface.freeze_offering().unwrap().unwrap();
    let frozen_clone = frozen.clone();
    assert!(matches!(
        clone.set_static_bootstrap_offering(&BTreeSet::new()),
        Err(AiError::Conflict)
    ));
    drop(frozen);
    assert!(
        clone
            .set_static_bootstrap_offering(&BTreeSet::new())
            .is_err()
    );
    drop(frozen_clone);
    clone
        .set_static_bootstrap_offering(&BTreeSet::new())
        .unwrap();
    assert_eq!(delivery.current_tools().len(), 5);
    assert!(delivery.shares_run_state(&clone));
    assert!(matches!(surface.freeze_offering(), Err(AiError::Conflict)));
    delivery
        .set_static_bootstrap_offering(&BTreeSet::from([static_tool.fingerprint.clone()]))
        .unwrap();
    assert_eq!(delivery.current_tools(), surface.tools());
    // Restoring the same definitions does not revive a stale snapshot generation.
    assert!(matches!(surface.freeze_offering(), Err(AiError::Conflict)));
}

#[test]
fn application_definition_cannot_claim_a_reserved_broker_id() {
    let mut reserved = definition(AI_CAPABILITY_EXECUTE_TOOL_ID);
    reserved.provider_name = "application_execute".to_owned();
    assert!(matches!(
        prepare_capability_delivery_surface(
            AiCapabilityDeliveryDecision {
                mode: AiCapabilityDeliveryMode::EagerExact,
            },
            &"a".repeat(64),
            vec![reserved],
        ),
        Err(AiError::InvalidConfiguration(_))
    ));
}

#[test]
fn provider_binding_accepts_large_exact_bootstrap_and_keeps_a_finite_limit() {
    let make = |count: usize| {
        AiProviderCapabilitySessionBinding::new(
            AiCapabilityDeliveryMode::FixedBroker,
            "a".repeat(64),
            (0..count).map(|index| format!("{index:064x}")).collect(),
            "test-projection/v1",
            "test-model",
            ModelReasoningEffort::Low,
            "b".repeat(64),
        )
    };
    for count in [64, 65, 86, 128] {
        let binding = make(count).expect("bounded larger host bootstrap should be admitted");
        assert_eq!(binding.static_bootstrap_tool_fingerprints().len(), count);
    }
    assert!(make(129).is_err());
    assert_ne!(
        make(85).unwrap().fingerprint(),
        make(86).unwrap().fingerprint()
    );
}

#[test]
fn retained_binding_changes_for_every_execution_relevant_dimension() {
    let make = |mode, effort, model: &str| {
        AiProviderCapabilitySessionBinding::new(
            mode,
            "a".repeat(64),
            BTreeSet::from(["b".repeat(64)]),
            "openai-strict/v1",
            model,
            effort,
            "c".repeat(64),
        )
        .expect("binding should validate")
    };
    let base = make(
        AiCapabilityDeliveryMode::FixedBroker,
        ModelReasoningEffort::Unspecified,
        "gpt-test",
    );
    assert_ne!(
        base.fingerprint(),
        make(
            AiCapabilityDeliveryMode::ProviderDeferred,
            ModelReasoningEffort::Unspecified,
            "gpt-test"
        )
        .fingerprint()
    );
    assert_ne!(
        base.fingerprint(),
        make(
            AiCapabilityDeliveryMode::FixedBroker,
            ModelReasoningEffort::High,
            "gpt-test"
        )
        .fingerprint()
    );
    assert_ne!(
        base.fingerprint(),
        make(
            AiCapabilityDeliveryMode::FixedBroker,
            ModelReasoningEffort::Unspecified,
            "gpt-next"
        )
        .fingerprint()
    );
}

#[test]
fn fixed_broker_argument_paths_build_closed_nested_inputs() {
    let mut value = serde_json::Value::Object(serde_json::Map::new());
    let mut seen = BTreeSet::new();
    insert_broker_argument(
        &mut value,
        "filter.and.0.status.eq",
        json!("open"),
        &mut seen,
    )
    .expect("nested filter should be representable");
    insert_broker_argument(&mut value, "filter.and.1.priority.gte", json!(2), &mut seen)
        .expect("second bounded list item should be representable");
    assert_eq!(
        value,
        json!({
            "filter": {
                "and": [
                    {"status": {"eq": "open"}},
                    {"priority": {"gte": 2}}
                ]
            }
        })
    );

    assert!(matches!(
        insert_broker_argument(
            &mut value,
            "filter.and.0.status.eq",
            json!("closed"),
            &mut seen,
        ),
        Err(AiError::InvalidInput(_))
    ));
    assert!(matches!(
        insert_broker_argument(
            &mut value,
            "filter.and.64.status.eq",
            json!("closed"),
            &mut seen,
        ),
        Err(AiError::InvalidInput(_))
    ));
    assert!(matches!(
        insert_broker_argument(&mut value, "filter.raw", json!({"sql": "never"}), &mut seen,),
        Err(AiError::InvalidInput(_))
    ));
}

#[test]
fn fixed_broker_execute_admits_the_minimal_schema_aligned_wrapper() {
    let definitions = fixed_broker_definitions();
    let execute = definitions
        .iter()
        .find(|definition| definition.tool_id == AI_CAPABILITY_EXECUTE_TOOL_ID)
        .expect("fixed execute definition");
    let validator = jsonschema::validator_for(&execute.parameters)
        .expect("fixed execute parameters should be valid JSON Schema");
    let minimal = json!({
        "loadedReference": "b".repeat(64),
        "selections": ["records.id"]
    });
    assert!(validator.is_valid(&minimal));
    let parsed: BrokerExecuteArguments =
        serde_json::from_value(minimal).expect("minimal execute wrapper should decode");
    assert!(parsed.arguments.is_empty());
    assert!(parsed.relationship_arguments.is_empty());
    assert!(parsed.relationship_maximum_items.is_empty());
    assert_eq!(parsed.maximum_items, None);
    assert_eq!(parsed.continuation, None);
    // A continued page names only its loaded reference and handle.
    let continued = json!({
        "loadedReference": "b".repeat(64),
        "continuation": "c".repeat(64),
    });
    assert!(validator.is_valid(&continued));
    let parsed: BrokerExecuteArguments =
        serde_json::from_value(continued).expect("continued execute wrapper should decode");
    assert!(parsed.selections.is_empty());
    assert_eq!(
        parsed.continuation.as_deref(),
        Some("c".repeat(64).as_str())
    );
    assert!(!validator.is_valid(&json!({
        "loadedReference": "b".repeat(64),
        "continuation": "short",
    })));

    assert_eq!(execute.parameters["required"], json!(["loadedReference"]));
    assert!(
        execute
            .description
            .contains("signature and expanded types admit")
    );
    assert!(
        execute.parameters["properties"]["maximumItems"]["description"]
            .as_str()
            .is_some_and(|description| description.contains("lists maximumItems"))
    );
}
