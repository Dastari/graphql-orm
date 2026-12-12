//! Brokered generated subscription tests.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use agql_auth::{CurrentPrincipalResolver, FixedClock, PrincipalReference, ResolvedPrincipal};
use async_trait::async_trait;
use graphql_orm::graphql::orm::{
    GraphqlEntitySemanticMetadata, GraphqlOperationCatalog, GraphqlOperationKind,
    GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog, GraphqlSemanticClassification,
    GraphqlSemanticExport, GraphqlSemanticFieldMetadata, GraphqlSemanticOperationDescriptor,
    GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
};
use serde_json::json;
use time::{Duration, OffsetDateTime};

use super::tests::{
    Authority, CurrentIndexes, Resolver, candidate_kinds, describe_type_matches_unknown, principal,
    run_binding,
};
use super::{
    AI_CAPABILITY_SELECTION_STALE, AiCapabilityBrokerSession, AiCapabilityDeliveryLimits,
    AiCapabilityDiscoveryBroker, AiCapabilityRunBinding, AiCurrentCapabilityIndexSet,
};
use crate::{AiCapabilityIndex, AiCapabilityIndexSet, AiCapabilityKind, AiError};

/// An index over one replayable `ParentChanged` subscription, compiled in
/// process from its typed catalogue. With `transient_argument` the root's
/// argument is marked `@transientInput`.
fn compile_subscription_index(transient_argument: bool) -> Result<Arc<AiCapabilityIndex>, AiError> {
    let sdl = "schema { query: Query, subscription: Subscription }
            type Query { health: Boolean! }
            type Subscription { ParentChanged(id: ID): Parent! }
            type Parent { id: String!, name: String! }";
    let marked_sdl;
    let sdl = if transient_argument {
        marked_sdl = format!(
            "directive @transientInput on ARGUMENT_DEFINITION\n{}",
            sdl.replace("(id: ID)", "(id: ID @transientInput)")
        );
        marked_sdl.as_str()
    } else {
        sdl
    };
    let scalar = |name: &str| GraphqlSemanticFieldMetadata {
        field_name: name.to_owned(),
        description: format!("Reviewed public {name}."),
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
        entity_name: "Parent".to_owned(),
        description: "One reviewed parent event.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![scalar("id"), scalar("name")].into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    };
    let operation = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Subscription,
        "ParentChanged",
        "Observe reviewed parent changes.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "id".to_owned(),
            description: "Optional parent identity.".to_owned(),
            type_ref: GraphqlSemanticTypeRef::named("ID", GraphqlSemanticTypeKind::Scalar, true),
        }],
        GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("subscription semantics")
    .with_subscription_observation(
        graphql_orm::graphql::orm::GraphqlSubscriptionObservationDescriptor {
            replay_mode: graphql_orm::graphql::orm::GraphqlSubscriptionReplayMode::ReplayThenLive,
            maximum_duration_seconds: Some(120),
            maximum_events: Some(20),
            condition_fields: vec![
                graphql_orm::graphql::orm::GraphqlSubscriptionConditionField {
                    field_name: "id".to_owned(),
                    operators: vec![
                        graphql_orm::graphql::orm::GraphqlSubscriptionConditionOperator::Equal,
                    ],
                },
            ],
        },
    )
    .expect("replayable subscription semantics");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [entity],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [operation],
    )
    .expect("subscription semantic catalogue");
    let target =
        crate::GraphqlExecutionTargetId::parse("generated-events").expect("generated target");
    let catalogue = crate::AiGraphqlSubscriptionCapabilityCatalog::compile(
        "events",
        target.clone(),
        sdl,
        &semantics,
        crate::AiGraphqlSubscriptionCapabilityLimits::default(),
    )?;
    AiCapabilityIndex::compile(
        target,
        catalogue.finished_schema_fingerprint(),
        &semantics,
        None,
        None,
        Some(&catalogue),
        [],
        "target-policy-v1",
        crate::AiCapabilityIndexLimits::default(),
    )
    .map(Arc::new)
}

#[tokio::test]
async fn generated_subscriptions_reach_the_broker_only_when_opted_in_and_are_only_resolved() {
    // The typed subscription compiler refuses a root that takes a
    // transient argument, so such a root is never in an index.
    assert!(matches!(
        compile_subscription_index(true),
        Err(AiError::InvalidConfiguration(message)) if message.contains("transient")
    ));
    let principal = principal();
    let principal_reference = principal.reference();
    let index = compile_subscription_index(false).expect("subscription index");
    assert!(index.subscriptions_checked_against_finished_schema());
    assert!(!index.mutations_checked_against_finished_schema());
    let entry = index
        .entries()
        .find(|entry| entry.kind == AiCapabilityKind::GeneratedSubscription)
        .expect("subscription entry")
        .clone();
    let decoded: AiCapabilityIndex =
        serde_json::from_value(serde_json::to_value(index.as_ref()).unwrap()).unwrap();
    assert!(!decoded.subscriptions_checked_against_finished_schema());
    let indexes = |index| Arc::new(AiCapabilityIndexSet::compile([index]).expect("index set"));
    let current = Arc::new(CurrentIndexes(RwLock::new(indexes(index.clone()))));
    let authority = Arc::new(Authority {
        allowed: AtomicBool::new(true),
        policy_fingerprint: RwLock::new("current-policy-v1".to_owned()),
    });
    let broker = AiCapabilityDiscoveryBroker::new(
        Arc::new(Resolver(principal)),
        current.clone(),
        authority.clone(),
        Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH)),
        Duration::seconds(30),
    )
    .expect("broker");
    let run = run_binding();
    let search = json!({"text": "parent changed", "maximumResults": 8});
    let subscription_search =
        json!({"text": "parent changed", "kind": "generated_subscription", "maximumResults": 8});

    // Default session: subscriptions stay outside the broker.
    let default =
        AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default()).expect("session");
    let discovery = broker
        .dispatch_discover(&principal_reference, &run, &default, &search)
        .await
        .expect("default discovery");
    assert!(!candidate_kinds(&discovery).contains("generated_subscription"));
    assert!(matches!(
        broker
            .dispatch_discover(&principal_reference, &run, &default, &subscription_search)
            .await,
        Err(AiError::InvalidInput(_))
    ));

    // Opted in: discover, browse and describe it.
    let session = AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default())
        .expect("session")
        .with_brokered_subscriptions();
    assert!(session.brokers_subscriptions() && !default.brokers_subscriptions());
    let discovery = broker
        .dispatch_discover(&principal_reference, &run, &session, &subscription_search)
        .await
        .expect("subscription discovery");
    let candidates = discovery["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1, "{discovery}");
    assert_eq!(candidates[0]["capabilityId"], entry.id.as_str());
    assert_eq!(candidates[0]["kind"], "generated_subscription");
    let mixed = broker
        .dispatch_discover(&principal_reference, &run, &session, &search)
        .await
        .expect("unfiltered discovery");
    assert!(candidate_kinds(&mixed).contains("generated_subscription"));
    let browsed = broker
        .dispatch_browse(
            &principal_reference,
            &run,
            &session,
            &json!({"level": "capabilities", "namespace": entry.namespace}),
        )
        .await
        .expect("browse");
    assert!(browsed.to_string().contains(entry.id.as_str()), "{browsed}");
    let browsed_default = broker
        .dispatch_browse(
            &principal_reference,
            &run,
            &default,
            &json!({"level": "capabilities", "namespace": entry.namespace}),
        )
        .await
        .expect("default browse");
    assert!(!browsed_default.to_string().contains(entry.id.as_str()));
    let describe = json!({
        "capabilityId": candidates[0]["capabilityId"],
        "candidateReference": candidates[0]["candidateReference"],
    });
    // A session that did not opt in cannot load the candidate even with
    // its reference at hand.
    default.record_search(session.issued_search_holding(&entry.id));
    assert!(matches!(
        broker
            .dispatch_describe(&principal_reference, &run, &default, &describe)
            .await,
        Err(AiError::InvalidInput(message)) if message == AI_CAPABILITY_SELECTION_STALE
    ));
    let description = broker
        .dispatch_describe(&principal_reference, &run, &session, &describe)
        .await
        .expect("subscription description");
    assert_eq!(
        description.capability_kind(),
        AiCapabilityKind::GeneratedSubscription
    );
    assert_eq!(description.contract()["effect"], "wait");
    let loaded_reference = description.loaded_reference().to_owned();
    let loaded = json!({"loadedReference": loaded_reference});
    assert!(session.holds_loaded_subscription(&loaded));
    assert!(!session.holds_loaded_mutation(&loaded));
    assert!(!default.holds_loaded_subscription(&loaded));

    // Execute only resolves, and only with an observation.
    let observation = json!({
        "timeoutSeconds": 60,
        "maximumEvents": 2,
        "condition": {"field": "id", "operator": "equal", "value": "wanted"}
    });
    let execute = json!({
        "loadedReference": loaded_reference,
        "arguments": [{"name": "id", "value": "wanted"}],
        "selections": ["id", "name"],
        "observation": observation,
    });
    for malformed in [
        json!({"loadedReference": loaded_reference, "selections": ["id"]}),
        json!({
            "loadedReference": loaded_reference,
            "selections": ["id"],
            "maximumItems": 5,
            "observation": observation,
        }),
        json!({
            "loadedReference": loaded_reference,
            "selections": ["id"],
            "observation": {"timeoutSeconds": 0, "maximumEvents": 2},
        }),
    ] {
        assert!(matches!(
            broker
                .authorize_broker_execution(&principal_reference, &run, &session, &malformed)
                .await,
            Err(AiError::InvalidInput(_))
        ));
    }
    let execution = broker
        .authorize_broker_execution(&principal_reference, &run, &session, &execute)
        .await
        .expect("subscription resolution");
    assert!(execution.is_subscription_wait());
    assert!(!execution.is_consequential());
    assert_eq!(execution.capability_id(), &entry.id);
    assert_eq!(
        execution.capability_fingerprint(),
        entry.capability_fingerprint
    );
    assert_eq!(
        execution.plan(),
        &json!({
            "arguments": {"id": "wanted"},
            "selections": ["id", "name"],
            "relationshipArguments": {},
            "relationshipMaximumItems": {},
            "timeoutSeconds": 60,
            "maximumEvents": 2,
            "condition": {"field": "id", "operator": "equal", "value": "wanted"},
        })
    );
    // A subscription resolution has no continuation chain, and a
    // continuation is never issued or redeemed for it.
    assert!(execution.chain.is_none());
    for continued in [
        json!({"loadedReference": loaded_reference, "continuation": "a".repeat(64)}),
        json!({
            "loadedReference": loaded_reference,
            "continuation": "a".repeat(64),
            "observation": observation,
        }),
    ] {
        assert!(
            broker
                .authorize_broker_execution(&principal_reference, &run, &session, &continued)
                .await
                .is_err()
        );
    }
    // The loaded reference does not resolve for a session that did not
    // opt in, even when it shares this run's broker state.
    // A clone that did not opt in shares this run's loaded state, but a
    // subscription reference it holds is exactly an unknown reference to
    // it, with or without a continuation or an observation.
    let closed = AiCapabilityBrokerSession {
        brokered_subscriptions: false,
        ..session.clone()
    };
    let unknown = "f".repeat(64);
    assert_ne!(unknown, loaded_reference);
    for (reference, arguments) in [
        (&loaded_reference, execute.clone()),
        (
            &loaded_reference,
            json!({"loadedReference": loaded_reference, "continuation": "a".repeat(64)}),
        ),
        (
            &loaded_reference,
            json!({"loadedReference": loaded_reference, "selections": ["id"]}),
        ),
        (
            &unknown,
            json!({"loadedReference": unknown, "selections": ["id"], "observation": observation}),
        ),
    ] {
        let refused = broker
            .authorize_broker_execution(&principal_reference, &run, &closed, &arguments)
            .await;
        assert!(
            matches!(&refused, Err(AiError::InvalidInput(message)) if message == AI_CAPABILITY_SELECTION_STALE),
            "{reference}: {refused:?}"
        );
    }
    describe_type_matches_unknown(
        &broker,
        &principal_reference,
        &run,
        &closed,
        &loaded_reference,
        "subscription in a closed clone",
    )
    .await;
    // Host policy revoked between describe and execute refuses.
    authority.allowed.store(false, Ordering::SeqCst);
    assert!(matches!(
        broker
            .authorize_broker_execution(&principal_reference, &run, &session, &execute)
            .await,
        Err(AiError::Forbidden)
    ));
    let hidden = broker
        .dispatch_discover(&principal_reference, &run, &session, &subscription_search)
        .await
        .expect("discovery under revoked policy");
    assert!(hidden["candidates"].as_array().unwrap().is_empty());
    authority.allowed.store(true, Ordering::SeqCst);

    // Serialized index metadata cannot prove the subscription compiler
    // checked @transientInput: nothing is admitted from it.
    *current.0.write().unwrap() = indexes(Arc::new(decoded));
    let discovery = broker
        .dispatch_discover(&principal_reference, &run, &session, &subscription_search)
        .await
        .expect("discovery using serialized metadata");
    assert!(discovery["candidates"].as_array().unwrap().is_empty());
    // A held reference the session no longer reaches there is exactly an
    // unknown reference.
    let held = broker
        .authorize_broker_execution(&principal_reference, &run, &session, &execute)
        .await;
    let unknown = broker
        .authorize_broker_execution(
            &principal_reference,
            &run,
            &session,
            &json!({"loadedReference": "f".repeat(64), "selections": ["id"], "observation": observation}),
        )
        .await;
    assert!(
        matches!(&held, Err(AiError::InvalidInput(message)) if message == AI_CAPABILITY_SELECTION_STALE),
        "{held:?}"
    );
    assert_eq!(format!("{:?}", held.err()), format!("{:?}", unknown.err()));
    // A continuation of that reference consults the current index first
    // and answers the same, never a distinguishable refusal.
    let continued =
        |reference: &str| json!({"loadedReference": reference, "continuation": "a".repeat(64)});
    let held = broker
        .authorize_broker_execution(
            &principal_reference,
            &run,
            &session,
            &continued(&loaded_reference),
        )
        .await;
    let unknown = broker
        .authorize_broker_execution(
            &principal_reference,
            &run,
            &session,
            &continued(&"f".repeat(64)),
        )
        .await;
    assert!(
        matches!(&held, Err(AiError::InvalidInput(message)) if message == AI_CAPABILITY_SELECTION_STALE),
        "{held:?}"
    );
    assert_eq!(format!("{:?}", held.err()), format!("{:?}", unknown.err()));
    describe_type_matches_unknown(
        &broker,
        &principal_reference,
        &run,
        &session,
        &loaded_reference,
        "subscription whose index lost its proof",
    )
    .await;
    // Shape is validated only after reachability: a continuation that
    // also carries plan fields answers as an unknown reference.
    let malformed = |reference: &str| {
        json!({
            "loadedReference": reference,
            "continuation": "a".repeat(64),
            "arguments": [{"name": "id", "value": "wanted"}],
            "selections": ["id"],
            "observation": observation,
        })
    };
    let held = broker
        .authorize_broker_execution(
            &principal_reference,
            &run,
            &session,
            &malformed(&loaded_reference),
        )
        .await;
    let unknown = broker
        .authorize_broker_execution(
            &principal_reference,
            &run,
            &session,
            &malformed(&"f".repeat(64)),
        )
        .await;
    assert!(
        matches!(&held, Err(AiError::InvalidInput(message)) if message == AI_CAPABILITY_SELECTION_STALE),
        "{held:?}"
    );
    assert_eq!(format!("{:?}", held.err()), format!("{:?}", unknown.err()));
    // Reachability is decided before the principal is resolved: with a
    // principal that no longer resolves, the held reference still
    // answers exactly as an unknown one, never with its own
    // reauthorization outcome.
    let unresolvable = AiCapabilityDiscoveryBroker::new(
        Arc::new(UnresolvablePrincipal),
        current.clone(),
        authority.clone(),
        Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH)),
        Duration::seconds(30),
    )
    .expect("broker");
    for call in [
        execute.clone(),
        json!({"loadedReference": loaded_reference, "continuation": "a".repeat(64)}),
    ] {
        let unknown_call = {
            let mut call = call.clone();
            call["loadedReference"] = json!("f".repeat(64));
            call
        };
        let held = unresolvable
            .authorize_broker_execution(&principal_reference, &run, &session, &call)
            .await;
        let unknown = unresolvable
            .authorize_broker_execution(&principal_reference, &run, &session, &unknown_call)
            .await;
        assert!(
            matches!(&held, Err(AiError::InvalidInput(message)) if message == AI_CAPABILITY_SELECTION_STALE),
            "{held:?}"
        );
        assert_eq!(format!("{:?}", held.err()), format!("{:?}", unknown.err()));
    }
    describe_type_matches_unknown(
        &unresolvable,
        &principal_reference,
        &run,
        &session,
        &loaded_reference,
        "unresolvable principal",
    )
    .await;

    let failing = Arc::new(FailingIndex::default());
    let broker_with_failed_index = AiCapabilityDiscoveryBroker::new(
        Arc::new(UnresolvablePrincipal),
        failing.clone(),
        authority,
        Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH)),
        Duration::seconds(30),
    )
    .expect("broker");
    for reference in [&loaded_reference, &"f".repeat(64)] {
        for call in [
            json!({"loadedReference": reference, "operation": "noSuchOperation"}),
            json!({"loadedReference": reference, "continuation": "a".repeat(64)}),
        ] {
            let before = failing.0.load(Ordering::SeqCst);
            assert!(matches!(
                broker_with_failed_index
                    .authorize_broker_execution(&principal_reference, &run, &session, &call)
                    .await,
                Err(AiError::InvalidInput(message)) if message == AI_CAPABILITY_SELECTION_STALE
            ));
            assert_eq!(failing.0.load(Ordering::SeqCst), before + 1);
        }
        let before = failing.0.load(Ordering::SeqCst);
        assert!(matches!(
            broker_with_failed_index
                .dispatch_describe_type(
                    &principal_reference, &run, &session,
                    &json!({"loadedReference": reference, "type": "Parent", "operation": "noSuchOperation"}),
                )
                .await,
            Err(AiError::InvalidInput(message)) if message == AI_CAPABILITY_SELECTION_STALE
        ));
        assert_eq!(failing.0.load(Ordering::SeqCst), before + 1);
    }
}

/// An index source that makes host calls observable and always fails.
#[derive(Default)]
struct FailingIndex(std::sync::atomic::AtomicUsize);

impl AiCurrentCapabilityIndexSet for FailingIndex {
    fn current_index_set(
        &self,
        _run: &AiCapabilityRunBinding,
    ) -> Result<Arc<AiCapabilityIndexSet>, AiError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(AiError::PersistenceFailed)
    }
}

/// A principal resolver that no longer resolves anyone.
struct UnresolvablePrincipal;

#[async_trait]
impl CurrentPrincipalResolver for UnresolvablePrincipal {
    async fn resolve(
        &self,
        _reference: &PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        Err(agql_auth::AuthError::Forbidden)
    }
}
