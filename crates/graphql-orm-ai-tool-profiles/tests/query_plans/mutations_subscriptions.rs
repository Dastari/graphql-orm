//! Black-box tests for mutation capabilities, transient input refusal, subscriptions, and descriptions.

use crate::fixtures::*;
use graphql_orm_ai_tool_profiles::*;
use graphql_orm_operation_catalog::{
    AiMutationExecutionPolicy, GraphqlOperationCatalog, GraphqlOperationKind,
    GraphqlSemanticCatalog, GraphqlSemanticOperationDescriptor, GraphqlSemanticTypeKind,
    GraphqlSemanticTypeRef, GraphqlSubscriptionObservationDescriptor,
    GraphqlSubscriptionReplayMode,
};
use serde_json::json;

/// A mutation that takes a `@transientInput` argument has no typed
/// capability: classifying it for AI execution fails the catalogue.
#[test]
fn mutation_capabilities_refuse_transient_arguments() {
    let semantics = mutation_semantic_catalog();
    let compile = |sdl: &str| {
        AiGraphqlMutationCapabilityCatalog::compile_with_options(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            sdl,
            &semantics,
            AiGraphqlQueryCapabilityLimits::default(),
            AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
                AiCustomInputDisclosure::new()
                    .with_exportable_field("ParentMutationInput", "name")
                    .expect("declared field"),
            ),
        )
    };
    let marked = |root: &str, argument: &str| {
        let plain = format!("{root}({argument})");
        assert!(SDL.contains(&plain), "{plain}");
        SDL.replace(&plain, &format!("{root}({argument} @transientInput)"))
    };
    // Automatic and approval-required roots are both refused.
    for root in ["CreateParent", "UpdateParent"] {
        assert!(matches!(
            compile(&marked(root, "input: ParentMutationInput!")),
            Err(AiError::InvalidConfiguration(message)) if message.contains("transient")
        ));
    }
    // A classified root whose result is not exportable would be left out
    // of the catalogue anyway. With a marked argument it is still an
    // error, not a silent omission.
    assert!(SDL.contains("HiddenMutation: String!"));
    assert!(matches!(
        compile(&SDL.replace(
            "HiddenMutation: String!",
            "HiddenMutation(proof: String @transientInput): String!"
        )),
        Err(AiError::InvalidConfiguration(message)) if message.contains("transient")
    ));
    for (sdl, coordinate) in [
        (marked("children", "page: PageInput"), "Parent.children"),
        (
            SDL.replace(
                "name: String!, credential",
                "name: String! @transientInput, credential",
            ),
            "ParentMutationInput.name",
        ),
    ] {
        assert!(
            matches!(
                compile(&sdl),
                Err(AiError::InvalidConfiguration(message))
                    if message == format!("AI capability maps a transient argument at {coordinate}")
            ),
            "{coordinate}"
        );
    }
    // A prohibited root stays structurally absent, marker or not.
    let catalog = compile(&marked("DeleteParent", "id: ID!")).expect("prohibited root");
    assert_eq!(catalog.capabilities().count(), 2);
    for capability in catalog.capabilities() {
        let schema = serde_json::to_string(capability.argument_schema()).expect("schema");
        assert!(!schema.contains("transient"), "{schema}");
    }
}

#[test]
fn mutation_capabilities_refuse_transient_input_object_fields() {
    let semantics = mutation_semantic_catalog();
    assert!(SDL.contains("name: String!"));
    let marked_sdl = SDL.replace("name: String!", "name: String! @transientInput");
    let result = AiGraphqlMutationCapabilityCatalog::compile_with_options(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        &marked_sdl,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
        AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
            AiCustomInputDisclosure::new()
                .with_exportable_field("ParentMutationInput", "name")
                .expect("declared field"),
        ),
    );
    assert!(
        matches!(
            result,
            Err(AiError::InvalidConfiguration(message)) if message.contains("transient")
        ),
        "mutation capability referencing an input object with an @transientInput field must be refused"
    );
}

#[test]
fn mutation_capabilities_are_typed_classified_and_default_prohibited() {
    let semantics = mutation_semantic_catalog();
    // Handwritten mutation inputs disclose nothing by default, and an
    // undeclared required field cannot be silently omitted.
    assert!(matches!(
        AiGraphqlMutationCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            SDL,
            &semantics,
            AiGraphqlQueryCapabilityLimits::default(),
        ),
        Err(AiError::InvalidConfiguration(message))
            if message.contains("required custom input field ") && message.ends_with(" has no declared disclosure")
    ));
    let catalog = AiGraphqlMutationCapabilityCatalog::compile_with_options(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        SDL,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
        AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
            AiCustomInputDisclosure::new()
                .with_exportable_field("ParentMutationInput", "name")
                .expect("declared field"),
        ),
    )
    .expect("mutation capabilities compile");
    assert_eq!(catalog.capabilities().count(), 2);
    assert!(
        catalog.capabilities().all(|capability| !matches!(
            capability.field_name(),
            "DeleteParent" | "HiddenMutation"
        ))
    );

    let automatic = catalog
        .capabilities()
        .find(|capability| capability.field_name() == "CreateParent")
        .expect("automatic mutation");
    assert_eq!(
        automatic.execution_policy(),
        AiMutationExecutionPolicy::Automatic
    );
    assert_eq!(automatic.target_id().as_str(), "inventory.graphql");
    assert_eq!(
        automatic.semantic_catalog_fingerprint(),
        semantics.fingerprint
    );
    let schema = serde_json::to_string(automatic.argument_schema()).expect("schema");
    assert!(schema.contains("name"));
    assert!(!schema.contains("credential"));
    let compiled = automatic
        .compile(json!({
            "arguments": { "input": { "name": "Reviewed" } },
            "fields": { "id": true, "name": true },
            "relationships": {}
        }))
        .expect("automatic mutation plan compiles");
    assert!(compiled.descriptor().document.starts_with("mutation "));
    assert_eq!(
        compiled.descriptor().maturity,
        ToolMaturity::AutonomousWrite
    );
    assert_eq!(compiled.descriptor().approval, AiApprovalRule::None);
    assert_eq!(compiled.descriptor().risk, AiToolRisk::NonIdempotentWrite);
    assert!(!compiled.descriptor().idempotent);
    assert!(matches!(
        automatic.compile(json!({
            "arguments": { "input": { "name": "Reviewed", "credential": "secret" } },
            "fields": { "id": true },
            "relationships": {}
        })),
        Err(AiError::InvalidInput(_))
    ));

    let supervised = catalog
        .capabilities()
        .find(|capability| capability.field_name() == "UpdateParent")
        .expect("approval-required mutation");
    let compiled = supervised
        .compile(json!({
            "arguments": { "input": { "name": "Changed" } },
            "fields": { "id": true },
            "relationships": {}
        }))
        .expect("supervised mutation plan compiles");
    assert_eq!(
        compiled.execution_policy(),
        AiMutationExecutionPolicy::ApprovalRequired
    );
    assert_eq!(
        compiled.descriptor().maturity,
        ToolMaturity::SupervisedWrite
    );
    assert_eq!(compiled.descriptor().approval, AiApprovalRule::OneShot);
}

/// A replayable subscription renders the broker signature of its root
/// arguments and selections, and summarizes the observation bounds and
/// completion conditions a wait takes, without touching its fingerprint.
#[test]
fn replayable_subscription_has_a_compact_signature_and_observation_summary() {
    let compile = || {
        AiGraphqlSubscriptionCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &subscription_sdl(),
            &subscription_semantic_catalog(GraphqlSubscriptionReplayMode::ReplayThenLive),
            AiGraphqlSubscriptionCapabilityLimits::default(),
        )
        .expect("replayable subscription capabilities")
    };
    let catalog = compile();
    let capability = catalog.capabilities().next().expect("capability");
    let signature = capability.capability_signature().expect("signature");
    assert_eq!(signature.operation(), "ParentChanged");
    let rendered = signature.signature();
    assert!(rendered.starts_with("ParentChanged("), "{rendered}");
    assert!(rendered.contains("id"), "{rendered}");
    assert!(!rendered.contains("maximumItems"), "{rendered}");
    let summary = signature.summary();
    assert!(summary.get("maximumItems").is_none(), "{summary}");
    assert_eq!(
        capability.observation_summary(),
        json!({
            "maximumTimeoutSeconds": 120,
            "maximumEvents": 20,
            "conditions": [{"field": "id", "operators": ["equal"]}],
        })
    );
    assert_eq!(capability.maximum_duration_seconds(), 120);
    assert_eq!(capability.maximum_events(), 20);
    // Rendering is a presentation: the fingerprint is deterministic.
    assert_eq!(
        compile()
            .capabilities()
            .next()
            .expect("capability")
            .fingerprint(),
        capability.fingerprint()
    );
}

#[test]
fn best_effort_subscription_is_not_a_durable_capability() {
    let catalog = AiGraphqlSubscriptionCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        &subscription_sdl(),
        &subscription_semantic_catalog(GraphqlSubscriptionReplayMode::BestEffort),
        AiGraphqlSubscriptionCapabilityLimits::default(),
    )
    .expect("best-effort semantics remain valid but ineligible");
    assert_eq!(catalog.capabilities().count(), 0);
}

#[test]
fn mixed_subscription_schema_compiles_only_replayable_root() {
    let base = subscription_semantic_catalog(GraphqlSubscriptionReplayMode::ReplayThenLive);
    let best_effort = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Subscription,
        "StatusTick",
        "Observe best-effort status ticks.",
        Vec::new(),
        GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("best-effort subscription")
    .with_subscription_observation(GraphqlSubscriptionObservationDescriptor {
        replay_mode: GraphqlSubscriptionReplayMode::BestEffort,
        maximum_duration_seconds: None,
        maximum_events: None,
        condition_fields: Vec::new(),
    })
    .expect("best-effort observation");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        base.entities,
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        base.operations.into_iter().chain([best_effort]),
    )
    .expect("mixed subscription semantics");
    let sdl = subscription_sdl().replace(
            "type Subscription { ParentChanged(id: ID): Parent!, HiddenTick: String! }",
            "type Subscription { ParentChanged(id: ID): Parent!, HiddenTick: String!, StatusTick: Parent! }",
        );
    let catalog = AiGraphqlSubscriptionCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        &sdl,
        &semantics,
        AiGraphqlSubscriptionCapabilityLimits::default(),
    )
    .expect("mixed subscription catalogue");
    let capabilities = catalog.capabilities().collect::<Vec<_>>();
    assert_eq!(capabilities.len(), 1);
    assert_eq!(capabilities[0].field_name(), "ParentChanged");
}

#[test]
fn orm_field_description_flows_into_index_and_changes_fingerprints() {
    let first_semantics = semantic_catalog();
    let mut described_entities = first_semantics.entities.clone();
    described_entities
        .iter_mut()
        .find(|entity| entity.entity_name == "Parent")
        .and_then(|entity| {
            entity
                .fields
                .iter_mut()
                .find(|field| field.field_name == "name")
        })
        .expect("public name field")
        .description = "Customer-facing account display name.".to_owned();
    let second_semantics = GraphqlSemanticCatalog::compose_with_custom(
        described_entities,
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        first_semantics.operations.clone(),
    )
    .expect("described semantics should recompose");
    let sdl = query_sdl();
    let target = GraphqlExecutionTargetId::parse("inventory.graphql").expect("target");
    let first_catalogue = AiGraphqlQueryCapabilityCatalog::compile(
        "inventory",
        target.clone(),
        &sdl,
        &first_semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("first catalogue");
    let second_catalogue = AiGraphqlQueryCapabilityCatalog::compile(
        "inventory",
        target.clone(),
        &sdl,
        &second_semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("second catalogue");
    let first_index = graphql_orm_ai_tool_profiles::AiCapabilityIndex::compile(
        target.clone(),
        first_catalogue.finished_schema_fingerprint(),
        &first_semantics,
        Some(&first_catalogue),
        None,
        None,
        Vec::new(),
        "target-policy-v1",
        graphql_orm_ai_tool_profiles::AiCapabilityIndexLimits::default(),
    )
    .expect("first index");
    let second_index = graphql_orm_ai_tool_profiles::AiCapabilityIndex::compile(
        target,
        second_catalogue.finished_schema_fingerprint(),
        &second_semantics,
        Some(&second_catalogue),
        None,
        None,
        Vec::new(),
        "target-policy-v1",
        graphql_orm_ai_tool_profiles::AiCapabilityIndexLimits::default(),
    )
    .expect("second index");
    assert_ne!(first_semantics.fingerprint, second_semantics.fingerprint);
    assert_ne!(
        first_catalogue.fingerprint(),
        second_catalogue.fingerprint()
    );
    assert_ne!(first_index.fingerprint(), second_index.fingerprint());
    let result = second_index
        .search(&graphql_orm_ai_tool_profiles::AiCapabilitySearchQuery {
            text: "customer-facing display name".to_owned(),
            namespace: Some("inventory".to_owned()),
            kind: Some(graphql_orm_ai_tool_profiles::AiCapabilityKind::GeneratedEntity),
            entity_or_operation: None,
            maximum_results: 3,
        })
        .expect("new field description should be searchable");
    assert!(!result.candidates.is_empty());
    // Roots of one entity are found through their entity capability.
    assert!(
        result
            .candidates
            .iter()
            .all(|candidate| !candidate.operations.is_empty())
    );
}
