//! Discovery admission, policy batch and authority tests.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use agql_auth::{FixedClock, ResolvedPrincipal};
use async_trait::async_trait;
use serde_json::json;
use time::{Duration, OffsetDateTime};

use super::tests::{
    Authority, CurrentIndex, CurrentIndexes, PermittedSet, Resolver, definition, generated_index,
    generated_index_for, index, large_static_index, principal, run_binding,
};
use super::{
    AI_CAPABILITY_DISCOVER_TOOL_ID, AI_CAPABILITY_DISCOVERY_AUTHORIZATION_CONCURRENCY,
    AI_CAPABILITY_DISCOVERY_TOO_BROAD, AI_CAPABILITY_STALE, AiCapabilityAuthorityDecision,
    AiCapabilityAuthorityPolicy, AiCapabilityBrokerSession, AiCapabilityDeliveryLimits,
    AiCapabilityDeliveryMode, AiCapabilityDeliveryTurn, AiCapabilityDiscoveryBroker,
    AiCapabilityDiscoveryDecision, AiCapabilityRunBinding, AiProviderCapabilitySessionBinding,
};
use crate::{
    AiCapabilityIndex, AiCapabilityIndexEntry, AiCapabilityIndexSet, AiCapabilityKind,
    AiCapabilityRankedMatch, AiCapabilitySearchQuery, AiError, ModelReasoningEffort,
    ProviderCapabilities, ProviderKind,
};

async fn search_with(
    index: &Arc<AiCapabilityIndex>,
    authority: Arc<PermittedSet>,
    maximum_results: u16,
) -> (Vec<String>, usize) {
    let principal = principal();
    let principal_reference = principal.reference();
    let broker = AiCapabilityDiscoveryBroker::new(
        Arc::new(Resolver(principal)),
        Arc::new(CurrentIndex(RwLock::new(Arc::clone(index)))),
        authority.clone(),
        Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH)),
        Duration::seconds(30),
    )
    .expect("broker");
    let result = broker
        .search(
            &principal_reference,
            &run_binding(),
            &AiCapabilitySearchQuery {
                text: "reviewed catalogue record".to_owned(),
                namespace: None,
                kind: Some(AiCapabilityKind::ReviewedStatic),
                entity_or_operation: None,
                maximum_results,
            },
        )
        .await
        .expect("authorized search");
    (
        result
            .candidates
            .iter()
            .map(|candidate| candidate.id.as_str().to_owned())
            .collect(),
        authority.calls.load(Ordering::SeqCst),
    )
}

#[tokio::test]
async fn restricted_search_fills_from_permitted_low_ranked_candidates() {
    const ENTRIES: usize = 1_500;
    let index = large_static_index(ENTRIES);
    let low_ranked = [
        "catalogue.record_1497",
        "catalogue.record_1498",
        "catalogue.record_1499",
    ];

    let (restricted, restricted_calls) =
        search_with(&index, Arc::new(PermittedSet::new(low_ranked)), 8).await;
    assert_eq!(
        restricted, low_ranked,
        "permitted matches below the unfiltered top-k must still be returned in rank order"
    );

    let sparse = (0..ENTRIES)
        .step_by(100)
        .map(|position| format!("catalogue.record_{position:04}"))
        .collect::<Vec<_>>();
    let (sparse_result, sparse_calls) = search_with(
        &index,
        Arc::new(PermittedSet::new(sparse.iter().map(String::as_str))),
        8,
    )
    .await;
    assert_eq!(sparse_result, sparse[..8]);

    let everything = (0..ENTRIES)
        .map(|position| format!("catalogue.record_{position:04}"))
        .collect::<Vec<_>>();
    let (unrestricted, unrestricted_calls) = search_with(
        &index,
        Arc::new(PermittedSet::new(everything.iter().map(String::as_str))),
        8,
    )
    .await;
    assert_eq!(unrestricted, everything[..8]);

    let (denied, denied_calls) = search_with(&index, Arc::new(PermittedSet::new([])), 8).await;
    assert!(denied.is_empty());

    // Policy work depends on the query and catalogue only, never on which
    // candidates the caller may use, so latency cannot reveal hidden ones.
    assert_eq!(restricted_calls, ENTRIES);
    assert_eq!(sparse_calls, ENTRIES);
    assert_eq!(unrestricted_calls, ENTRIES);
    assert_eq!(denied_calls, ENTRIES);
}

#[derive(Clone, Copy, Debug)]
enum BatchShape {
    Aligned,
    Short,
    Reordered,
    Extra,
    Duplicate,
}

struct BatchAuthority {
    shape: BatchShape,
    batches: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl AiCapabilityAuthorityPolicy for BatchAuthority {
    async fn authorize(
        &self,
        _principal: &ResolvedPrincipal,
        _owning_index: &AiCapabilityIndex,
        _entry: &AiCapabilityIndexEntry,
        _run: &AiCapabilityRunBinding,
    ) -> Result<AiCapabilityAuthorityDecision, AiError> {
        panic!("search must use the batch decision");
    }

    async fn authorize_discovery(
        &self,
        _principal: &ResolvedPrincipal,
        matches: &[AiCapabilityRankedMatch<'_>],
        _run: &AiCapabilityRunBinding,
    ) -> Result<Vec<AiCapabilityDiscoveryDecision>, AiError> {
        self.batches.fetch_add(1, Ordering::SeqCst);
        // Every decision is individually correct for the entry it names;
        // only its position relative to the ranking differs.
        let mut decisions = matches
            .iter()
            .map(|candidate| {
                AiCapabilityDiscoveryDecision::for_match(
                    candidate,
                    candidate.entry().id.as_str().ends_with('7'),
                )
            })
            .collect::<Vec<_>>();
        match self.shape {
            BatchShape::Aligned => {}
            BatchShape::Short => {
                decisions.pop();
            }
            BatchShape::Reordered => {
                // Grouped and concatenated out of rank order, same length.
                // Position 0 would otherwise receive record_0007's allow.
                decisions.swap(0, 7);
            }
            BatchShape::Extra => {
                let last = decisions.last().cloned().expect("matches");
                decisions.push(last);
            }
            BatchShape::Duplicate => {
                decisions[1] = decisions[0].clone();
            }
        }
        Ok(decisions)
    }
}

fn batch_broker(
    index: &Arc<AiCapabilityIndex>,
    authority: Arc<dyn AiCapabilityAuthorityPolicy>,
) -> AiCapabilityDiscoveryBroker {
    AiCapabilityDiscoveryBroker::new(
        Arc::new(Resolver(principal())),
        Arc::new(CurrentIndex(RwLock::new(Arc::clone(index)))),
        authority,
        Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH)),
        Duration::seconds(30),
    )
    .expect("broker")
}

fn catalogue_query(maximum_results: u16) -> AiCapabilitySearchQuery {
    AiCapabilitySearchQuery {
        text: "reviewed catalogue record".to_owned(),
        namespace: None,
        kind: Some(AiCapabilityKind::ReviewedStatic),
        entity_or_operation: None,
        maximum_results,
    }
}

#[tokio::test]
async fn batch_discovery_decisions_must_name_each_ranked_entry_in_order() {
    let index = large_static_index(200);
    let principal_reference = principal().reference();
    for shape in [
        BatchShape::Aligned,
        BatchShape::Short,
        BatchShape::Reordered,
        BatchShape::Extra,
        BatchShape::Duplicate,
    ] {
        let authority = Arc::new(BatchAuthority {
            shape,
            batches: std::sync::atomic::AtomicUsize::new(0),
        });
        let result = batch_broker(&index, authority.clone())
            .search(&principal_reference, &run_binding(), &catalogue_query(3))
            .await;
        assert_eq!(authority.batches.load(Ordering::SeqCst), 1);
        match shape {
            BatchShape::Aligned => assert_eq!(
                result
                    .expect("aligned batch search")
                    .candidates
                    .iter()
                    .map(|candidate| candidate.id.as_str())
                    .collect::<Vec<_>>(),
                [
                    "catalogue.record_0007",
                    "catalogue.record_0017",
                    "catalogue.record_0027"
                ]
            ),
            _ => assert!(
                matches!(result, Err(AiError::Forbidden)),
                "{shape:?} batch must be refused"
            ),
        }
    }
}

#[tokio::test]
async fn discovery_authorization_bound_counts_only_the_authorized_view() {
    let index = large_static_index(200);
    let principal_reference = principal().reference();
    // One permitted entry among 200 matches: the hidden matches are
    // decided in policy batches of the bound, never counted against it.
    let authority = Arc::new(PermittedSet::new(["catalogue.record_0199"]));
    let unbounded = batch_broker(&index, authority.clone())
        .search(&principal_reference, &run_binding(), &catalogue_query(8))
        .await
        .expect("unbounded search");
    for bound in [1, 7, 199, 200] {
        let bounded = batch_broker(&index, authority.clone())
            .with_maximum_discovery_authorizations(bound)
            .expect("bound");
        let result = bounded
            .search(&principal_reference, &run_binding(), &catalogue_query(8))
            .await
            .expect("bounded search");
        assert_eq!(result.candidates, unbounded.candidates, "bound {bound}");
    }
    assert_eq!(unbounded.candidates.len(), 1);
    assert_eq!(unbounded.candidates[0].id.as_str(), "catalogue.record_0199");

    // The bound refuses a query whose admitted view exceeds it, whatever
    // the hidden matches.
    let permitted = (0..8)
        .map(|position| format!("catalogue.record_{position:04}"))
        .collect::<Vec<_>>();
    let visible = Arc::new(PermittedSet::new(permitted.iter().map(String::as_str)));
    for size in [8, 200] {
        let broad = batch_broker(&large_static_index(size), visible.clone())
            .with_maximum_discovery_authorizations(7)
            .expect("bound");
        assert!(
            matches!(
                broad
                    .search(&principal_reference, &run_binding(), &catalogue_query(8))
                    .await,
                Err(AiError::InvalidInput(message)) if message == AI_CAPABILITY_DISCOVERY_TOO_BROAD
            ),
            "{size} entries"
        );
        let admitted = batch_broker(&large_static_index(size), visible.clone())
            .with_maximum_discovery_authorizations(8)
            .expect("bound")
            .search(&principal_reference, &run_binding(), &catalogue_query(8))
            .await
            .expect("admitted view within the bound");
        assert_eq!(admitted.candidates.len(), 8, "{size} entries");
    }

    assert!(matches!(
        batch_broker(&index, authority).with_maximum_discovery_authorizations(0),
        Err(AiError::InvalidConfiguration(_))
    ));
}

struct InFlightAuthority {
    current: std::sync::atomic::AtomicUsize,
    peak: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl AiCapabilityAuthorityPolicy for InFlightAuthority {
    async fn authorize(
        &self,
        _principal: &ResolvedPrincipal,
        _owning_index: &AiCapabilityIndex,
        entry: &AiCapabilityIndexEntry,
        _run: &AiCapabilityRunBinding,
    ) -> Result<AiCapabilityAuthorityDecision, AiError> {
        let now = self.current.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        // Later-ranked entries finish first, so ordering cannot rely on
        // completion order.
        let position = entry
            .id
            .as_str()
            .rsplit('_')
            .next()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or_default();
        for _ in 0..(200 - position) % 7 {
            tokio::task::yield_now().await;
        }
        self.current.fetch_sub(1, Ordering::SeqCst);
        Ok(AiCapabilityAuthorityDecision {
            allowed: entry.id.as_str().ends_with('3'),
            policy_fingerprint: "current-policy-v1".to_owned(),
        })
    }
}

#[tokio::test]
async fn default_discovery_policy_is_concurrent_bounded_and_rank_ordered() {
    let index = large_static_index(200);
    let authority = Arc::new(InFlightAuthority {
        current: std::sync::atomic::AtomicUsize::new(0),
        peak: std::sync::atomic::AtomicUsize::new(0),
    });
    let result = batch_broker(&index, authority.clone())
        .search(
            &principal().reference(),
            &run_binding(),
            &catalogue_query(4),
        )
        .await
        .expect("concurrent search");
    assert_eq!(
        result
            .candidates
            .iter()
            .map(|candidate| candidate.id.as_str())
            .collect::<Vec<_>>(),
        [
            "catalogue.record_0003",
            "catalogue.record_0013",
            "catalogue.record_0023",
            "catalogue.record_0033"
        ]
    );
    let peak = authority.peak.load(Ordering::SeqCst);
    assert!(
        peak > 1 && peak <= AI_CAPABILITY_DISCOVERY_AUTHORIZATION_CONCURRENCY,
        "peak in-flight policy calls was {peak}"
    );
}

#[tokio::test]
async fn discovery_handles_fail_closed_on_revocation_drift_and_substitution() {
    let principal = principal();
    let principal_reference = principal.reference();
    let current_index = Arc::new(CurrentIndex(RwLock::new(index("target-policy-v1"))));
    let authority = Arc::new(Authority {
        allowed: AtomicBool::new(true),
        policy_fingerprint: RwLock::new("current-policy-v1".to_owned()),
    });
    let clock = Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH));
    let broker = AiCapabilityDiscoveryBroker::new(
        Arc::new(Resolver(principal)),
        current_index.clone(),
        authority.clone(),
        clock.clone(),
        Duration::seconds(30),
    )
    .expect("broker");
    let run = run_binding();
    let search = broker
        .search(
            &principal_reference,
            &run,
            &AiCapabilitySearchQuery {
                text: "latest Jim jobs".to_owned(),
                namespace: Some("jim".to_owned()),
                kind: Some(AiCapabilityKind::ReviewedStatic),
                entity_or_operation: None,
                maximum_results: 1,
            },
        )
        .await
        .expect("authorized search");
    let id = search.candidates[0].id.clone();
    let loaded = broker
        .load(&principal_reference, &run, &search, &id)
        .await
        .expect("authorized load");
    broker
        .authorize_execution(&principal_reference, &run, &loaded)
        .await
        .expect("current binding");

    let mut renewed_run = run.clone();
    renewed_run.lease_generation += 1;
    broker
        .authorize_execution(&principal_reference, &renewed_run, &loaded)
        .await
        .expect("a monotonic lease renewal must preserve the exact run binding");
    let mut stale_run = run.clone();
    stale_run.lease_generation -= 1;
    assert!(matches!(
        broker
            .authorize_execution(&principal_reference, &stale_run, &loaded)
            .await,
        Err(AiError::Forbidden)
    ));

    let mut substituted_principal = principal_reference.clone();
    substituted_principal.subject = "another-user".to_owned();
    assert!(matches!(
        broker
            .authorize_execution(&substituted_principal, &run, &loaded)
            .await,
        Err(AiError::Forbidden)
    ));

    authority.allowed.store(false, Ordering::SeqCst);
    assert!(matches!(
        broker
            .authorize_execution(&principal_reference, &run, &loaded)
            .await,
        Err(AiError::Forbidden)
    ));
    authority.allowed.store(true, Ordering::SeqCst);

    let mut substituted_run = run_binding();
    substituted_run.provider_kind = ProviderKind::Anthropic;
    assert!(matches!(
        broker
            .authorize_execution(&principal_reference, &substituted_run, &loaded)
            .await,
        Err(AiError::Forbidden)
    ));

    *current_index.0.write().expect("index write") = index("target-policy-v2");
    assert!(matches!(
        broker
            .authorize_execution(&principal_reference, &run, &loaded)
            .await,
        Err(AiError::InvalidInput(message)) if message == AI_CAPABILITY_STALE
    ));

    *current_index.0.write().expect("index write") = index("target-policy-v1");
    *authority.policy_fingerprint.write().expect("policy write") = "current-policy-v2".to_owned();
    assert!(matches!(
        broker
            .authorize_execution(&principal_reference, &run, &loaded)
            .await,
        Err(AiError::InvalidInput(message)) if message == AI_CAPABILITY_STALE
    ));

    *authority.policy_fingerprint.write().expect("policy write") = "current-policy-v1".to_owned();
    clock.advance_seconds(31);
    assert!(matches!(
        broker
            .authorize_execution(&principal_reference, &run, &loaded)
            .await,
        Err(AiError::Forbidden)
    ));

    let mut kind_substitution = search;
    kind_substitution.candidates[0].kind = AiCapabilityKind::GeneratedQuery;
    assert!(matches!(
        broker
            .load(&principal_reference, &run, &kind_substitution, &id)
            .await,
        Err(AiError::Forbidden)
    ));
}

#[tokio::test]
async fn broker_searches_and_reauthorizes_across_exact_owning_indexes() {
    let first = generated_index_for("first-application", "first-read", "first-policy-v1");
    let second = generated_index_for("second-application", "second-read", "second-policy-v1");
    let first_id = first.entries().next().expect("first entry").id.clone();
    let second_id = second.entries().next().expect("second entry").id.clone();
    assert_ne!(first_id, second_id);
    let initial_set = Arc::new(
        AiCapabilityIndexSet::compile([Arc::clone(&first), Arc::clone(&second)])
            .expect("multi-target set"),
    );
    let current_indexes = Arc::new(CurrentIndexes(RwLock::new(initial_set)));
    let principal = principal();
    let principal_reference = principal.reference();
    let broker = AiCapabilityDiscoveryBroker::new(
        Arc::new(Resolver(principal)),
        current_indexes.clone(),
        Arc::new(Authority {
            allowed: AtomicBool::new(true),
            policy_fingerprint: RwLock::new("current-policy-v1".to_owned()),
        }),
        Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH)),
        Duration::seconds(30),
    )
    .expect("broker");
    let run = run_binding();
    let search = broker
        .search(
            &principal_reference,
            &run,
            &AiCapabilitySearchQuery {
                text: "reviewed record".to_owned(),
                namespace: None,
                kind: Some(AiCapabilityKind::GeneratedEntity),
                entity_or_operation: None,
                maximum_results: 2,
            },
        )
        .await
        .expect("cross-target search");
    assert_eq!(search.candidates.len(), 2);
    let loaded = broker
        .load(&principal_reference, &run, &search, &second_id)
        .await
        .expect("second-target load");
    broker
        .authorize_execution(&principal_reference, &run, &loaded)
        .await
        .expect("second-target execution authorization");

    let mut substituted = search.clone();
    let first_fingerprint = substituted
        .candidates
        .iter()
        .find(|candidate| candidate.id == first_id)
        .expect("first candidate")
        .entry_fingerprint
        .clone();
    substituted
        .candidates
        .iter_mut()
        .find(|candidate| candidate.id == second_id)
        .expect("second candidate")
        .entry_fingerprint = first_fingerprint;
    assert!(matches!(
        broker
            .load(&principal_reference, &run, &substituted, &second_id)
            .await,
        Err(AiError::Forbidden)
    ));

    let drifted_second =
        generated_index_for("second-application", "second-read", "second-policy-v2");
    *current_indexes.0.write().expect("set write") =
        Arc::new(AiCapabilityIndexSet::compile([first, drifted_second]).expect("drifted set"));
    assert!(matches!(
        broker
            .authorize_execution(&principal_reference, &run, &loaded)
            .await,
        Err(AiError::InvalidInput(message)) if message == AI_CAPABILITY_STALE
    ));
}

#[tokio::test]
async fn broker_applies_authority_to_each_exact_owning_target() {
    struct TargetAuthority;

    #[async_trait]
    impl AiCapabilityAuthorityPolicy for TargetAuthority {
        async fn authorize(
            &self,
            _principal: &ResolvedPrincipal,
            owning_index: &AiCapabilityIndex,
            _entry: &AiCapabilityIndexEntry,
            _run: &AiCapabilityRunBinding,
        ) -> Result<AiCapabilityAuthorityDecision, AiError> {
            Ok(AiCapabilityAuthorityDecision {
                allowed: owning_index.target_id().as_str() == "second-application",
                policy_fingerprint: format!("{}-current-policy", owning_index.target_id().as_str()),
            })
        }
    }

    let first = generated_index_for("first-application", "first-read", "first-policy-v1");
    let second = generated_index_for("second-application", "second-read", "second-policy-v1");
    let first_id = first.entries().next().expect("first entry").id.clone();
    let second_id = second.entries().next().expect("second entry").id.clone();
    let indexes = Arc::new(CurrentIndexes(RwLock::new(Arc::new(
        AiCapabilityIndexSet::compile([first, second]).expect("multi-target set"),
    ))));
    let principal = principal();
    let principal_reference = principal.reference();
    let broker = AiCapabilityDiscoveryBroker::new(
        Arc::new(Resolver(principal)),
        indexes,
        Arc::new(TargetAuthority),
        Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH)),
        Duration::seconds(30),
    )
    .expect("broker");
    let run = run_binding();
    let search = broker
        .search(
            &principal_reference,
            &run,
            &AiCapabilitySearchQuery {
                text: "reviewed record".to_owned(),
                namespace: None,
                kind: Some(AiCapabilityKind::GeneratedEntity),
                entity_or_operation: None,
                maximum_results: 2,
            },
        )
        .await
        .expect("target-filtered search");
    assert_eq!(search.candidates.len(), 1);
    assert_eq!(search.candidates[0].id, second_id);
    assert_ne!(search.candidates[0].id, first_id);
    let loaded = broker
        .load(
            &principal_reference,
            &run,
            &search,
            &search.candidates[0].id,
        )
        .await
        .expect("authorized owning target should load");
    broker
        .authorize_execution(&principal_reference, &run, &loaded)
        .await
        .expect("authorized owning target should reauthorize");
}

#[tokio::test]
async fn client_deferred_discovery_loads_only_exact_bounded_generated_queries() {
    let principal = principal();
    let principal_reference = principal.reference();
    let current_index = Arc::new(CurrentIndex(RwLock::new(generated_index(
        "target-policy-v1",
    ))));
    let authority = Arc::new(Authority {
        allowed: AtomicBool::new(true),
        policy_fingerprint: RwLock::new("current-policy-v1".to_owned()),
    });
    let broker = Arc::new(
        AiCapabilityDiscoveryBroker::new(
            Arc::new(Resolver(principal)),
            current_index.clone(),
            authority.clone(),
            Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH)),
            Duration::seconds(30),
        )
        .expect("broker"),
    );
    let limits = AiCapabilityDeliveryLimits::default();
    let session = AiCapabilityBrokerSession::new(limits).expect("session");
    let index_fingerprint =
        AiCapabilityIndexSet::compile([current_index.0.read().expect("index read").clone()])
            .expect("index set")
            .fingerprint()
            .to_owned();
    let static_tool = definition("preview.semantic");
    let binding = AiProviderCapabilitySessionBinding::new(
        AiCapabilityDeliveryMode::ClientDeferred,
        &index_fingerprint,
        BTreeSet::from([static_tool.fingerprint.clone()]),
        "provider-projection-v1",
        "gpt-test",
        ModelReasoningEffort::Unspecified,
        "f".repeat(64),
    )
    .expect("session binding");
    let delivery = AiCapabilityDeliveryTurn::select(
        &ProviderCapabilities {
            custom_tools: true,
            capability_delivery_modes: BTreeSet::from([AiCapabilityDeliveryMode::ClientDeferred]),
            ..ProviderCapabilities::default()
        },
        &index_fingerprint,
        vec![static_tool.clone()],
        false,
        binding,
        broker.clone(),
        session.clone(),
    )
    .expect("client-deferred delivery");
    delivery
        .set_static_bootstrap_offering(&BTreeSet::new())
        .unwrap();
    let value = broker
        .dispatch_client_deferred_discover(
            &principal_reference,
            &run_binding(),
            &session,
            &json!({
                "text": "reviewed record",
                "kind": "generated_query",
                "maximumResults": 1
            }),
            session.limits().maximum_describe_bytes as usize,
        )
        .await
        .expect("bounded generated discovery");
    assert_eq!(value["candidates"].as_array().map(Vec::len), Some(1));
    assert_eq!(session.loaded_binding_count(), 1);
    assert_eq!(session.amplification().discover_calls, 1);
    assert_eq!(session.amplification().describe_calls, 0);
    assert!(delivery.requires_deferred_installation());
    let candidate = &value["candidates"][0];
    let mut loaded_definition = definition(
        candidate["capabilityId"]
            .as_str()
            .expect("candidate should expose an ID"),
    );
    loaded_definition.fingerprint = session.loaded_bindings()[0]
        .capability_fingerprint()
        .to_owned();
    delivery
        .install_deferred_definitions(vec![loaded_definition])
        .expect("exact loaded definition should install");
    assert_eq!(delivery.current_tools().len(), 2);
    assert!(!delivery.requires_deferred_installation());
    let loaded_tools = delivery.current_tools();
    delivery
        .set_static_bootstrap_offering(&BTreeSet::from([static_tool.fingerprint.clone()]))
        .unwrap();
    assert_eq!(delivery.current_tools().len(), 3);
    assert!(
        loaded_tools
            .iter()
            .all(|tool| delivery.current_tools().contains(tool))
    );
    delivery
        .set_static_bootstrap_offering(&BTreeSet::new())
        .unwrap();
    assert_eq!(delivery.current_tools(), loaded_tools);

    authority.allowed.store(false, Ordering::SeqCst);
    let empty = broker
        .dispatch_client_deferred_discover(
            &principal_reference,
            &run_binding(),
            &session,
            &json!({
                "text": "reviewed record",
                "kind": "generated_query",
                "maximumResults": 1
            }),
            session.limits().maximum_describe_bytes as usize,
        )
        .await
        .expect("an empty currently-authorized search is valid");
    assert_eq!(empty["candidates"].as_array().map(Vec::len), Some(0));
    assert!(delivery.requires_deferred_installation());
    delivery
        .install_deferred_definitions(Vec::new())
        .expect("empty discovery should clear stale definitions");
    assert_eq!(delivery.current_tools().len(), 1);
    assert_eq!(
        delivery.current_tools()[0].tool_id,
        AI_CAPABILITY_DISCOVER_TOOL_ID
    );
    assert!(!delivery.requires_deferred_installation());
    authority.allowed.store(true, Ordering::SeqCst);

    assert!(matches!(
        broker
            .dispatch_client_deferred_discover(
                &principal_reference,
                &run_binding(),
                &session,
                &json!({
                    "text": "record",
                    "kind": "reviewed_static",
                    "maximumResults": 1
                }),
                session.limits().maximum_describe_bytes as usize,
            )
            .await,
        Err(AiError::InvalidInput(_))
    ));
    assert!(matches!(
        broker
            .dispatch_client_deferred_discover(
                &principal_reference,
                &run_binding(),
                &session,
                &json!({
                    "text": "record",
                    "maximumResults": limits.maximum_deferred_definitions + 1
                }),
                session.limits().maximum_describe_bytes as usize,
            )
            .await,
        Err(AiError::InvalidInput(_))
    ));
}
