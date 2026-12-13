//! Entity capability, per-root authority and grouped discovery tests.

use std::collections::BTreeSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, RwLock};

use agql_auth::{FixedClock, ResolvedPrincipal};
use async_trait::async_trait;
use serde_json::json;
use time::{Duration, OffsetDateTime};

use super::fingerprints::{hash_json, visible_fingerprint};
use super::tests::{
    CurrentIndex, CurrentIndexes, DiscoveryCacheFixture, EntityBrokerFixture, PermittedSet,
    Resolver, assert_input_error, generated_index_for, generated_index_with_schema, principal,
    run_binding, two_root_entity_index,
};
use super::{
    AI_CAPABILITY_BROWSE_TOOL_ID, AI_CAPABILITY_DESCRIBE_TOOL_ID,
    AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID, AI_CAPABILITY_DISCOVER_TOOL_ID,
    AI_CAPABILITY_DISCOVERY_TOO_BROAD, AI_CAPABILITY_EXECUTE_TOOL_ID,
    AI_CAPABILITY_OPERATION_INVALID, AI_CAPABILITY_SELECTION_STALE, AI_CAPABILITY_STALE,
    AiCapabilityAuthorityDecision, AiCapabilityAuthorityPolicy, AiCapabilityBrokerSession,
    AiCapabilityDeliveryLimits, AiCapabilityDeliveryMode, AiCapabilityDeliveryTurn,
    AiCapabilityDescribedOperation, AiCapabilityDiscoveryBroker, AiCapabilityDiscoveryDecision,
    AiCapabilityRunBinding, AiProviderCapabilitySessionBinding, capability_broker_definitions,
};
use crate::{
    AiCapabilityIndex, AiCapabilityIndexEntry, AiCapabilityIndexSet, AiCapabilityKind,
    AiCapabilityRankedMatch, AiCapabilitySearchQuery, AiError, AiToolId, ModelReasoningEffort,
    ProviderCapabilities,
};

#[tokio::test]
async fn one_entity_capability_covers_its_roots_with_per_root_authority() {
    let fixture = EntityBrokerFixture::new();
    let discovered = fixture.discover().await;
    assert_eq!(discovered["version"], 3);
    let candidates = discovered["candidates"].as_array().expect("candidates");
    assert_eq!(
        candidates.len(),
        1,
        "one candidate per entity: {discovered}"
    );
    let candidate = &candidates[0];
    assert_eq!(candidate["kind"], "generated_entity");
    assert_eq!(candidate["entity"], "Record");
    assert_eq!(
        candidate["operations"],
        json!([
            {"operation": "GeneratedRecord", "shape": "custom"},
            {"operation": "RecordBySubject", "shape": "custom"}
        ])
    );

    let described = fixture.describe().await.expect("describe");
    assert_eq!(
        described.capability_kind(),
        AiCapabilityKind::GeneratedEntity
    );
    let operations = described
        .operations()
        .iter()
        .map(|operation| {
            (
                operation.operation_name().to_owned(),
                operation.capability_id().clone(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        operations,
        [
            (
                "GeneratedRecord".to_owned(),
                fixture.root_id("GeneratedRecord")
            ),
            (
                "RecordBySubject".to_owned(),
                fixture.root_id("RecordBySubject")
            ),
        ]
    );
    let contract = described.contract();
    assert_eq!(contract["version"], 3);
    assert!(contract.get("planSchema").is_none());
    assert_eq!(contract["operations"][1]["operation"], "RecordBySubject");
    let loaded_reference = described.loaded_reference().to_owned();

    // Execute resolves the exact root; the plan compiles against it.
    let execution = fixture
        .execute(json!({
            "loadedReference": loaded_reference,
            "operation": "RecordBySubject",
            "arguments": [{"name": "subject", "value": "quarterly"}],
            "selections": ["recordId"]
        }))
        .await
        .expect("execute one operation");
    assert_eq!(
        execution.capability_id(),
        &fixture.root_id("RecordBySubject")
    );
    assert_eq!(
        execution.capability_kind(),
        AiCapabilityKind::GeneratedQuery
    );
    assert_eq!(execution.plan()["arguments"]["subject"], "quarterly");

    // Several operations: the call must name one the description returned.
    for operation in [None, Some("SomethingElse")] {
        let mut arguments =
            json!({"loadedReference": loaded_reference, "selections": ["recordId"]});
        if let Some(operation) = operation {
            arguments["operation"] = json!(operation);
        }
        let error = fixture
            .execute(arguments)
            .await
            .expect_err("operation is required");
        assert_input_error(&error, AI_CAPABILITY_OPERATION_INVALID);
        assert_eq!(
            crate::classify_safe_application_tool_error(&error),
            Some(crate::AiApplicationToolFailureCode::InvalidArguments)
        );
    }

    // describe_type is fenced by the same loaded reference and operation.
    let request = fixture
        .broker
        .dispatch_describe_type(
            &fixture.principal,
            &fixture.run,
            &fixture.session,
            &json!({"loadedReference": loaded_reference, "operation": "GeneratedRecord", "type": "select"}),
        )
        .await
        .expect("describe type");
    assert_eq!(
        request.operation().capability_id(),
        &fixture.root_id("GeneratedRecord")
    );
    assert_eq!(request.type_name(), "select");
    assert_eq!(
        (request.offset(), request.limit()),
        (0, crate::AI_CAPABILITY_TYPE_PAGE_DEFAULT)
    );
    assert_eq!(fixture.session.amplification().describe_type_calls, 1);

    // Host policy decides each root. A root denied at describe is absent
    // from the description and unreachable; one revoked afterwards is
    // refused at execute.
    fixture
        .authority
        .denied
        .write()
        .expect("policy")
        .insert(fixture.root_id("GeneratedRecord").as_str().to_owned());
    let narrowed = fixture.describe().await.expect("narrowed describe");
    assert_eq!(
        narrowed
            .operations()
            .iter()
            .map(AiCapabilityDescribedOperation::operation_name)
            .collect::<Vec<_>>(),
        ["RecordBySubject"]
    );
    assert_eq!(
        narrowed.contract()["operations"].as_array().map(Vec::len),
        Some(1)
    );
    let only = fixture
        .execute(
            json!({"loadedReference": narrowed.loaded_reference(), "selections": ["recordId"]}),
        )
        .await
        .expect("the single admitted operation needs no name");
    assert_eq!(only.capability_id(), &fixture.root_id("RecordBySubject"));
    let denied = fixture
        .execute(json!({
            "loadedReference": narrowed.loaded_reference(),
            "operation": "GeneratedRecord",
            "selections": ["recordId"]
        }))
        .await
        .expect_err("a root denied at describe is not loaded");
    assert_input_error(&denied, AI_CAPABILITY_OPERATION_INVALID);
    assert!(matches!(
        fixture
            .execute(json!({
                "loadedReference": loaded_reference,
                "operation": "GeneratedRecord",
                "selections": ["recordId"]
            }))
            .await,
        Err(AiError::Forbidden)
    ));
    // With every root denied the entity is neither discovered nor, from a
    // candidate the run already holds, loadable.
    let held = fixture.discover().await["candidates"][0].clone();
    fixture
        .authority
        .denied
        .write()
        .expect("policy")
        .insert(fixture.root_id("RecordBySubject").as_str().to_owned());
    assert_eq!(fixture.discover().await["candidates"], json!([]));
    assert!(matches!(
        fixture
            .broker
            .dispatch_describe(
                &fixture.principal,
                &fixture.run,
                &fixture.session,
                &json!({
                    "capabilityId": held["capabilityId"],
                    "candidateReference": held["candidateReference"],
                }),
            )
            .await,
        Err(AiError::Forbidden)
    ));
}

#[tokio::test]
async fn broker_v1_selections_and_bindings_are_refused_and_v2_works() {
    let fixture = EntityBrokerFixture::new();
    let index = fixture.index.0.read().expect("index").clone();
    // A version 1 discovery returned the root itself, with the root
    // entry's fingerprint. Version 2 never returns it, so a retained
    // transcript that replays it holds no selection.
    let root = index
        .entry(&fixture.root_id("GeneratedRecord"))
        .expect("root entry")
        .clone();
    let v1_candidate = json!({
        "capabilityId": root.id.as_str(),
        "candidateFingerprint": root.fingerprint,
    });
    fixture.discover().await;
    let error = fixture
        .broker
        .dispatch_describe(
            &fixture.principal,
            &fixture.run,
            &fixture.session,
            &v1_candidate,
        )
        .await
        .expect_err("a version 1 candidate is not held");
    assert_input_error(&error, AI_CAPABILITY_SELECTION_STALE);
    assert_eq!(
        crate::classify_safe_application_tool_error(&error),
        Some(crate::AiApplicationToolFailureCode::SelectionStale)
    );
    for call in [
        json!({"loadedReference": "e".repeat(64), "selections": ["recordId"]}),
        json!({"loadedReference": "e".repeat(64), "type": "select"}),
    ] {
        let error = if call.get("type").is_some() {
            fixture
                .broker
                .dispatch_describe_type(&fixture.principal, &fixture.run, &fixture.session, &call)
                .await
                .expect_err("an unheld reference is refused")
        } else {
            fixture
                .execute(call)
                .await
                .expect_err("an unheld reference is refused")
        };
        assert_input_error(&error, AI_CAPABILITY_SELECTION_STALE);
    }

    // A retained fixed-broker binding minted under version 1 differs from
    // every version 2 binding, so the provider session rebinds once.
    let fields = (
        BTreeSet::<String>::new(),
        "provider-projection-v1",
        "model-test",
        ModelReasoningEffort::Unspecified,
        "f".repeat(64),
    );
    let v1_binding = hash_json(&json!({
        "version": 2,
        "delivery_mode": AiCapabilityDeliveryMode::FixedBroker,
        "broker_version": 1,
        "static_bootstrap_tool_fingerprints": fields.0,
        "provider_projection_version": fields.1,
        "model": fields.2,
        "reasoning_effort": fields.3,
        "registration_identity": fields.4,
    }));
    let v2_binding = AiProviderCapabilitySessionBinding::new(
        AiCapabilityDeliveryMode::FixedBroker,
        "a".repeat(64),
        fields.0.clone(),
        fields.1,
        fields.2,
        fields.3,
        fields.4.clone(),
    )
    .expect("binding");
    assert_ne!(v2_binding.fingerprint(), v1_binding);

    // The version 1 surface was three definitions; a turn offering it is
    // not the crate-owned version 2 surface and is refused.
    let definitions = capability_broker_definitions();
    assert_eq!(
        definitions
            .iter()
            .map(|definition| definition.tool_id.as_str())
            .collect::<Vec<_>>(),
        [
            AI_CAPABILITY_DISCOVER_TOOL_ID,
            AI_CAPABILITY_BROWSE_TOOL_ID,
            AI_CAPABILITY_DESCRIBE_TOOL_ID,
            AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID,
            AI_CAPABILITY_EXECUTE_TOOL_ID,
        ]
    );
    for definition in &definitions {
        for earlier in [1, 2] {
            let earlier_fingerprint = hash_json(&json!({
                "version": 2,
                "tool_id": definition.tool_id,
                "broker_version": earlier,
                "parameters": definition.parameters,
            }));
            assert_ne!(definition.fingerprint, earlier_fingerprint);
        }
    }
    let capabilities = ProviderCapabilities {
        custom_tools: true,
        capability_delivery_modes: BTreeSet::from([AiCapabilityDeliveryMode::FixedBroker]),
        ..ProviderCapabilities::default()
    };
    let turn = AiCapabilityDeliveryTurn::select(
        &capabilities,
        &"a".repeat(64),
        Vec::new(),
        true,
        v2_binding,
        Arc::new(fixture.broker.clone()),
        DiscoveryCacheFixture::session(),
    )
    .expect("version 2 turn");
    let v1_surface = definitions
        .iter()
        .filter(|definition| definition.tool_id != AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID)
        .cloned()
        .collect::<Vec<_>>();
    assert!(!turn.matches_offered_tools(&v1_surface));
    let mut sorted = definitions.clone();
    sorted.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
    assert!(turn.matches_offered_tools(&sorted));

    // Version 2 discover, describe, describe_type and execute work.
    let described = fixture.describe().await.expect("describe");
    let page = fixture
        .broker
        .dispatch_describe_type(
            &fixture.principal,
            &fixture.run,
            &fixture.session,
            &json!({"loadedReference": described.loaded_reference(), "operation": "GeneratedRecord", "type": "select", "offset": 0, "limit": 8}),
        )
        .await
        .expect("describe type");
    assert_eq!(page.limit(), 8);
    fixture
        .execute(json!({
            "loadedReference": described.loaded_reference(),
            "operation": "GeneratedRecord",
            "arguments": [{"name": "recordId", "value": "record-1"}],
            "selections": ["recordId"]
        }))
        .await
        .expect("execute");
    // After a schema change, the held selection is capability_stale.
    *fixture.index.0.write().expect("index") = generated_index_with_schema(
        "generated-read-application",
        "generated-read",
        "target-policy-v1",
        Some("note"),
        true,
    );
    for error in [
        fixture
            .broker
            .dispatch_describe_type(
                &fixture.principal,
                &fixture.run,
                &fixture.session,
                &json!({"loadedReference": described.loaded_reference(), "operation": "GeneratedRecord", "type": "select"}),
            )
            .await
            .expect_err("stale"),
        fixture
            .execute(json!({
                "loadedReference": described.loaded_reference(),
                "operation": "GeneratedRecord",
                "selections": ["recordId"]
            }))
            .await
            .expect_err("stale"),
    ] {
        assert_input_error(&error, AI_CAPABILITY_STALE);
        assert_eq!(
            crate::classify_safe_application_tool_error(&error),
            Some(crate::AiApplicationToolFailureCode::CapabilityStale)
        );
    }
}

#[tokio::test]
async fn search_matches_legacy_ranking_after_admission() {
    let first = two_root_entity_index("target-policy-v1");
    let second = generated_index_for("other-application", "other", "target-policy-v1");
    let indexes = Arc::new(AiCapabilityIndexSet::compile([first, second]).expect("index set"));
    let principal = principal();
    let reference = principal.reference();
    let run = run_binding();
    let all = indexes.browse_matches(None, None).expect("entries");
    let first_entity = all
        .iter()
        .find(|candidate| candidate.entry().operations.len() == 2)
        .expect("two-root entity");
    let denied_root = first_entity
        .operations()
        .into_iter()
        .find(|root| root.entry().operation_name == "RecordBySubject")
        .expect("root with a unique search term")
        .entry()
        .id
        .as_str();
    let denied_entity = first_entity.entry().id.as_str();
    let admitted_ids = all
        .iter()
        .copied()
        .flat_map(|candidate| std::iter::once(candidate).chain(candidate.operations()))
        .map(|candidate| candidate.entry().id.as_str())
        .collect::<BTreeSet<_>>();
    let current = Arc::new(CurrentIndexes(RwLock::new(indexes.clone())));
    for (text, entity_or_operation, maximum_results, match_count) in [
        ("record", None, 2, 2),
        ("heading", None, 1, 1),
        ("record", Some("RecordBySubject"), 1, 1),
        ("unmatchedword", None, 2, 0),
    ] {
        let query = AiCapabilitySearchQuery {
            text: text.to_owned(),
            namespace: None,
            kind: Some(AiCapabilityKind::GeneratedEntity),
            entity_or_operation: entity_or_operation.map(str::to_owned),
            maximum_results,
        };
        let ranked = indexes.ranked_matches(&query).expect("ranked matches");
        assert_eq!(ranked.len(), match_count);
        let expected_calls: usize = ranked
            .iter()
            .map(|candidate| 1 + candidate.operations().len())
            .sum();
        for scope in [
            admitted_ids.clone(),
            admitted_ids
                .difference(&BTreeSet::from([denied_root]))
                .copied()
                .collect(),
            admitted_ids
                .difference(&BTreeSet::from([denied_entity]))
                .copied()
                .collect(),
            BTreeSet::new(),
        ] {
            let admitted = ranked
                .iter()
                .filter_map(|&candidate| {
                    let roots = candidate
                        .operations()
                        .iter()
                        .filter(|root| scope.contains(root.entry().id.as_str()))
                        .map(|root| root.entry().id.clone())
                        .collect::<BTreeSet<_>>();
                    (scope.contains(candidate.entry().id.as_str()) && !roots.is_empty())
                        .then_some((candidate, roots))
                })
                .collect::<Vec<_>>();
            let legacy = indexes
                .rank_admitted(&query, &admitted)
                .expect("legacy ranking")
                .into_iter()
                .take(usize::from(maximum_results))
                .map(|position| {
                    let (candidate, roots) = &admitted[position];
                    (
                        candidate.admitted_candidate(roots),
                        visible_fingerprint(candidate.entry(), roots),
                    )
                })
                .collect::<Vec<_>>();
            let authority = Arc::new(PermittedSet::new(scope));
            let broker = AiCapabilityDiscoveryBroker::new(
                Arc::new(Resolver(principal.clone())),
                current.clone(),
                authority.clone(),
                Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH)),
                Duration::seconds(30),
            )
            .expect("broker");
            let (result, visible) = broker
                .search_admitted(&reference, &run, &query, false, |_, _| true)
                .await
                .expect("authorized search");
            assert_eq!(
                result
                    .candidates
                    .into_iter()
                    .zip(visible)
                    .collect::<Vec<_>>(),
                legacy
            );
            assert_eq!(authority.calls.load(Ordering::SeqCst), expected_calls);
        }
    }
}

#[derive(Clone, Copy)]
enum LaterBatch {
    Aligned,
    MissingDecision,
    WrongId,
    PolicyError,
}

struct GroupedBatchAuthority {
    allowed: BTreeSet<AiToolId>,
    batches: Mutex<Vec<Vec<AiToolId>>>,
    later_batch: LaterBatch,
}

#[async_trait]
impl AiCapabilityAuthorityPolicy for GroupedBatchAuthority {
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
        for candidate in matches {
            let root = candidate.entry();
            if root.kind == AiCapabilityKind::GeneratedQuery {
                let entity = candidate
                    .index()
                    .entries()
                    .find(|entry| {
                        entry
                            .operations
                            .iter()
                            .any(|operation| operation.capability_id == root.id)
                    })
                    .expect("grouped entity");
                assert!(Arc::ptr_eq(&root.scalar_fields, &entity.scalar_fields));
                assert!(Arc::ptr_eq(&root.relationships, &entity.relationships));
                assert!(Arc::ptr_eq(
                    &root.aggregate_features,
                    &entity.aggregate_features
                ));
            }
        }
        let mut batches = self.batches.lock().expect("batches");
        batches.push(matches.iter().map(|item| item.entry().id.clone()).collect());
        let mut decisions = matches
            .iter()
            .map(|item| {
                AiCapabilityDiscoveryDecision::for_match(
                    item,
                    self.allowed.contains(&item.entry().id),
                )
            })
            .collect::<Vec<_>>();
        if batches.len() == 2 {
            match self.later_batch {
                LaterBatch::Aligned => {}
                LaterBatch::MissingDecision => {
                    decisions.pop();
                }
                LaterBatch::WrongId => decisions.swap(0, 1),
                LaterBatch::PolicyError => {
                    return Err(AiError::InvalidInput("policy unavailable".to_owned()));
                }
            }
        }
        Ok(decisions)
    }
}

#[tokio::test]
async fn grouped_discovery_preserves_policy_batches_before_top_k() {
    let indexes = Arc::new(
        AiCapabilityIndexSet::compile([
            two_root_entity_index("target-policy-v1"),
            generated_index_with_schema(
                "other-application",
                "other",
                "target-policy-v1",
                None,
                true,
            ),
            generated_index_with_schema(
                "third-application",
                "third",
                "target-policy-v1",
                None,
                true,
            ),
        ])
        .expect("index set"),
    );
    let query = AiCapabilitySearchQuery {
        text: "record".to_owned(),
        namespace: None,
        kind: Some(AiCapabilityKind::GeneratedEntity),
        entity_or_operation: None,
        maximum_results: 1,
    };
    let ranked = indexes.ranked_matches(&query).expect("ranking");
    assert_eq!(ranked.len(), 3);
    let grouped_ids = ranked
        .iter()
        .map(|candidate| {
            std::iter::once(candidate.entry().id.clone())
                .chain(
                    candidate
                        .entry()
                        .operations
                        .iter()
                        .map(|root| root.capability_id.clone()),
                )
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    assert!(grouped_ids.iter().all(|group| group.len() == 3));
    let expected_batches = [grouped_ids[..2].concat(), grouped_ids[2].clone()];
    let principal = principal();
    let reference = principal.reference();
    let run = run_binding();
    for (allowed_position, later_batch) in [
        (Some(2), LaterBatch::Aligned),
        (Some(1), LaterBatch::Aligned),
        (None, LaterBatch::Aligned),
        (Some(0), LaterBatch::MissingDecision),
        (Some(0), LaterBatch::WrongId),
        (Some(0), LaterBatch::PolicyError),
    ] {
        let allowed = allowed_position
            .map(|position: usize| {
                BTreeSet::from([
                    grouped_ids[position][0].clone(),
                    grouped_ids[position][2].clone(),
                ])
            })
            .unwrap_or_default();
        let authority = Arc::new(GroupedBatchAuthority {
            allowed,
            batches: Mutex::new(Vec::new()),
            later_batch,
        });
        let broker = AiCapabilityDiscoveryBroker::new(
            Arc::new(Resolver(principal.clone())),
            Arc::new(CurrentIndexes(RwLock::new(indexes.clone()))),
            authority.clone(),
            Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH)),
            Duration::seconds(30),
        )
        .expect("broker")
        .with_maximum_discovery_authorizations(6)
        .expect("bound");

        let result = broker
            .search_admitted(&reference, &run, &query, false, |_, _| true)
            .await;
        assert_eq!(
            *authority.batches.lock().expect("batches"),
            expected_batches
        );
        match later_batch {
            LaterBatch::Aligned => {
                let (result, visible) = result.expect("admitted");
                if let Some(position) = allowed_position {
                    let candidate = ranked[position];
                    let roots = BTreeSet::from([grouped_ids[position][2].clone()]);
                    assert_eq!(result.candidates, [candidate.admitted_candidate(&roots)]);
                    assert_eq!(visible, [visible_fingerprint(candidate.entry(), &roots)]);
                } else {
                    assert!(result.candidates.is_empty());
                    assert!(visible.is_empty());
                }
            }
            LaterBatch::MissingDecision | LaterBatch::WrongId => {
                assert!(matches!(result, Err(AiError::Forbidden)));
            }
            LaterBatch::PolicyError => {
                assert_input_error(&result.expect_err("policy error"), "policy unavailable");
            }
        }
    }
}

#[tokio::test]
async fn discover_lists_and_ranks_only_admitted_roots() {
    let fixture = EntityBrokerFixture::new();
    // `heading` appears only in RecordBySubject's description.
    let found = fixture.discover_text("subject heading").await;
    assert_eq!(found["candidates"].as_array().map(Vec::len), Some(1));
    let only_heading = fixture.discover_text("heading").await;
    assert_eq!(only_heading["candidates"].as_array().map(Vec::len), Some(1));

    fixture.deny("RecordBySubject");
    // The denied root is not listed.
    let discovered = fixture.discover_text("reviewed application record").await;
    assert_eq!(
        discovered["candidates"][0]["operations"],
        json!([{"operation": "GeneratedRecord", "shape": "custom"}]),
        "{discovered}"
    );
    // A term only the denied root's description holds no longer surfaces
    // the entity.
    let hidden = fixture.discover_text("heading").await;
    assert_eq!(hidden["candidates"], json!([]), "{hidden}");
    // Nor does the denied root's operation name.
    let by_name = fixture
        .broker
        .dispatch_discover(
            &fixture.principal,
            &fixture.run,
            &fixture.session,
            &json!({"text": "record", "entityOrClass": "RecordBySubject", "maximumResults": 4}),
        )
        .await
        .expect("discovery");
    assert_eq!(by_name["candidates"], json!([]), "{by_name}");

    // An entity whose roots are all denied is not listed at all.
    fixture.deny("GeneratedRecord");
    let none = fixture.discover_text("reviewed application record").await;
    assert_eq!(none["candidates"], json!([]), "{none}");

    // An entity the policy denies hides its admitted roots too.
    fixture.authority.denied.write().expect("policy").clear();
    let entity = fixture.entity_id();
    fixture
        .authority
        .denied
        .write()
        .expect("policy")
        .insert(entity.as_str().to_owned());
    let denied_entity = fixture.discover_text("reviewed application record").await;
    assert_eq!(denied_entity["candidates"], json!([]), "{denied_entity}");
}

#[tokio::test]
async fn client_deferred_roots_need_their_entity_admitted() {
    let fixture = EntityBrokerFixture::new();
    let session =
        AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default()).expect("session");
    let discover = |session: AiCapabilityBrokerSession| {
        let fixture = &fixture;
        async move {
            fixture
                .broker
                .dispatch_client_deferred_discover(
                    &fixture.principal,
                    &fixture.run,
                    &session,
                    &json!({"text": "reviewed application record", "maximumResults": 4}),
                    session.limits().maximum_describe_bytes as usize,
                )
                .await
                .map(|value| (value, session))
        }
    };
    let (allowed, session) = discover(session).await.expect("discover");
    let roots = allowed["candidates"].as_array().expect("roots");
    assert_eq!(roots.len(), 2, "{allowed}");
    assert!(roots.iter().all(|root| root["kind"] == "generated_query"));
    let loaded = session.loaded_bindings();
    assert_eq!(loaded.len(), 2);

    // Denying the entity hides its roots from per-root discovery and
    // refuses execution of a root already loaded.
    let entity = fixture.entity_id();
    fixture
        .authority
        .denied
        .write()
        .expect("policy")
        .insert(entity.as_str().to_owned());
    for binding in &loaded {
        assert!(matches!(
            fixture
                .broker
                .authorize_execution(&fixture.principal, &fixture.run, binding)
                .await,
            Err(AiError::Forbidden)
        ));
    }
    let fresh =
        AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default()).expect("session");
    let (hidden, _) = discover(fresh).await.expect("discover");
    assert_eq!(hidden["candidates"], json!([]), "{hidden}");

    // A denied root is not discovered; its sibling still is.
    fixture.authority.denied.write().expect("policy").clear();
    fixture.deny("RecordBySubject");
    let fresh =
        AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default()).expect("session");
    let (narrowed, _) = discover(fresh).await.expect("discover");
    assert_eq!(narrowed["candidates"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        narrowed["candidates"][0]["capabilityId"],
        fixture.root_id("GeneratedRecord").as_str()
    );
}

/// Allows everything and records the largest policy batch it receives.
struct PeakBatchAuthority(std::sync::atomic::AtomicUsize);

#[async_trait]
impl AiCapabilityAuthorityPolicy for PeakBatchAuthority {
    async fn authorize(
        &self,
        _principal: &ResolvedPrincipal,
        _owning_index: &AiCapabilityIndex,
        _entry: &AiCapabilityIndexEntry,
        _run: &AiCapabilityRunBinding,
    ) -> Result<AiCapabilityAuthorityDecision, AiError> {
        Ok(AiCapabilityAuthorityDecision {
            allowed: true,
            policy_fingerprint: "current-policy-v1".to_owned(),
        })
    }

    async fn authorize_discovery(
        &self,
        _principal: &ResolvedPrincipal,
        matches: &[AiCapabilityRankedMatch<'_>],
        _run: &AiCapabilityRunBinding,
    ) -> Result<Vec<AiCapabilityDiscoveryDecision>, AiError> {
        self.0.fetch_max(matches.len(), Ordering::SeqCst);
        Ok(matches
            .iter()
            .map(|candidate| AiCapabilityDiscoveryDecision::for_match(candidate, true))
            .collect())
    }
}

#[tokio::test]
async fn an_entity_larger_than_a_policy_batch_is_split_across_calls() {
    // The entity and its two roots are three decisions; the bound is two.
    let authority = Arc::new(PeakBatchAuthority(std::sync::atomic::AtomicUsize::new(0)));
    let principal = principal();
    let principal_reference = principal.reference();
    let broker = |bound: u32| {
        AiCapabilityDiscoveryBroker::new(
            Arc::new(Resolver(principal.clone())),
            Arc::new(CurrentIndex(RwLock::new(two_root_entity_index(
                "target-policy-v1",
            )))),
            authority.clone(),
            Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH)),
            Duration::seconds(30),
        )
        .expect("broker")
        .with_maximum_discovery_authorizations(bound)
        .expect("bound")
    };
    let run = run_binding();
    let session = DiscoveryCacheFixture::session();
    let namespace = broker(2)
        .dispatch_browse(
            &principal_reference,
            &run,
            &session,
            &json!({"level": "namespaces"}),
        )
        .await
        .expect("namespaces")["namespaces"][0]["namespace"]
        .clone();
    let listed = broker(2)
        .dispatch_browse(
            &principal_reference,
            &run,
            &session,
            &json!({"level": "capabilities", "namespace": namespace}),
        )
        .await
        .expect("capabilities");
    assert_eq!(
        listed["capabilities"][0]["operations"]
            .as_array()
            .map(Vec::len),
        Some(2),
        "{listed}"
    );
    assert!(authority.0.load(Ordering::SeqCst) <= 2);
    // Discover splits the same way; its view of three decisions then
    // exceeds a ceiling of two, and fits one of three.
    let search = json!({"text": "reviewed application record", "maximumResults": 4});
    let error = broker(2)
        .dispatch_discover(&principal_reference, &run, &session, &search)
        .await
        .expect_err("view above the ceiling");
    assert_input_error(&error, AI_CAPABILITY_DISCOVERY_TOO_BROAD);
    assert!(authority.0.load(Ordering::SeqCst) <= 2);
    let found = broker(3)
        .dispatch_discover(&principal_reference, &run, &session, &search)
        .await
        .expect("view within the ceiling");
    assert_eq!(
        found["candidates"][0]["operations"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    assert!(authority.0.load(Ordering::SeqCst) <= 3);
}
