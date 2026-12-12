//! Describe contract, signature and cost bound tests.

use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};

use agql_auth::FixedClock;
use serde_json::json;
use time::{Duration, OffsetDateTime};

use super::tests::{
    Authority, CurrentIndex, EntityBrokerFixture, Resolver, generated_index, principal, run_binding,
};
use super::{
    AI_CAPABILITY_BROKER_VERSION, AiCapabilityBrokerSession, AiCapabilityDeliveryLimits,
    AiCapabilityDescribedOperation, AiCapabilityDescription, AiCapabilityDiscoveryBroker,
};
use crate::{AiCapabilityKind, AiError, AiSharedTypePlanSchema, AiToolId};

#[tokio::test]
async fn describe_exposes_compiler_owned_result_record_cost_bounds() {
    let principal = principal();
    let principal_reference = principal.reference();
    let current_index = Arc::new(CurrentIndex(RwLock::new(generated_index(
        "target-policy-v1",
    ))));
    let broker = AiCapabilityDiscoveryBroker::new(
        Arc::new(Resolver(principal)),
        current_index,
        Arc::new(Authority {
            allowed: AtomicBool::new(true),
            policy_fingerprint: RwLock::new("current-policy-v1".to_owned()),
        }),
        Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH)),
        Duration::seconds(30),
    )
    .expect("broker");
    let session = AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default())
        .expect("broker session");
    let run = run_binding();
    let discovery = broker
        .dispatch_discover(
            &principal_reference,
            &run,
            &session,
            &json!({
                "text": "reviewed application record",
                "kind": "generated_query",
                "maximumResults": 1
            }),
        )
        .await
        .expect("discovery");
    let candidate = &discovery["candidates"][0];
    let description = broker
        .dispatch_describe(
            &principal_reference,
            &run,
            &session,
            &json!({
                "capabilityId": candidate["capabilityId"],
                "candidateReference": candidate["candidateReference"]
            }),
        )
        .await
        .expect("description");
    assert_eq!(
        description.contract()["resultRecordCost"],
        json!({
            "maximumRootRecords": 1,
            "maximumTotalRecords": 100,
            "rootBoundRequired": false
        })
    );
}

#[test]
fn describe_bounds_the_complete_planning_contract_without_truncation() {
    let description = AiCapabilityDescription {
        loaded_reference: "a".repeat(64),
        capability_id: AiToolId::parse("jim.query.records.auto").expect("capability ID"),
        capability_kind: AiCapabilityKind::GeneratedQuery,
        capability_fingerprint: "b".repeat(64),
        operations: Vec::new(),
        contract: json!({"loadedReference": "a".repeat(64)}),
    };
    let bounded = description
        .clone()
        .with_plan_schema(
            json!({
                "type": "object",
                "properties": {},
                "required": [],
                "additionalProperties": false
            }),
            1_024,
        )
        .expect("small complete contract should fit");
    assert_eq!(bounded.contract()["planSchemaAvailable"], true);
    assert!(bounded.contract().get("planSchema").is_some());

    let oversized = description
        .with_plan_schema(json!({"description": "x".repeat(2_048)}), 1_024)
        .expect("oversized schema should become an explicit unavailable contract");
    assert_eq!(oversized.contract()["planSchemaAvailable"], false);
    assert!(oversized.contract().get("planSchema").is_none());
    assert!(serde_json::to_vec(oversized.contract()).is_ok_and(|value| value.len() <= 1_024));

    let oversized_metadata = AiCapabilityDescription {
        loaded_reference: "a".repeat(64),
        capability_id: AiToolId::parse("jim.query.records.auto").expect("capability ID"),
        capability_kind: AiCapabilityKind::GeneratedQuery,
        capability_fingerprint: "b".repeat(64),
        operations: Vec::new(),
        contract: json!({"description": "x".repeat(2_048)}),
    };
    assert!(matches!(
        oversized_metadata.with_plan_schema(json!({"type": "object"}), 1_024),
        Err(AiError::InvalidConfiguration(_))
    ));
}

#[test]
fn describe_attaches_the_shared_type_plan_schema_within_the_same_bound() {
    let filter = json!({
        "type": "object",
        "properties": {
            "eq": {"type": ["string", "null"], "maxLength": 4096},
            "ne": {"type": ["string", "null"], "maxLength": 4096},
            "contains": {"type": ["string", "null"], "maxLength": 4096},
        },
        "required": [],
        "additionalProperties": false,
    });
    let inline = json!({
        "type": "object",
        "properties": {
            "arguments": {
                "type": "object",
                "properties": {
                    "name": filter, "code": filter, "notes": filter, "owner": filter,
                },
                "required": [],
                "additionalProperties": false,
            },
        },
        "required": ["arguments"],
        "additionalProperties": false,
    });
    let shared = AiSharedTypePlanSchema::compile(&inline, &std::collections::BTreeMap::new())
        .expect("shared types");
    assert_eq!(shared.types().len(), 1);
    let description = || AiCapabilityDescription {
        loaded_reference: "a".repeat(64),
        capability_id: AiToolId::parse("records.lookup").expect("id"),
        capability_kind: AiCapabilityKind::GeneratedQuery,
        capability_fingerprint: "b".repeat(64),
        operations: Vec::new(),
        contract: json!({"version": AI_CAPABILITY_BROKER_VERSION}),
    };

    let attached = description()
        .with_shared_type_plan_schema(&shared, 64 * 1_024)
        .expect("shared plan schema")
        .into_model_result();
    assert_eq!(attached["planSchemaAvailable"], true);
    assert_eq!(attached["planSchema"], shared.to_model_schema());
    assert!(
        attached["planSchemaTypeReferences"]
            .as_str()
            .expect("reference note")
            .contains("planSchema.types")
    );
    let shared_bytes = serde_json::to_vec(&attached).expect("shared").len();
    let inline_bytes = serde_json::to_vec(
        &description()
            .with_plan_schema(inline.clone(), 64 * 1_024)
            .expect("inline plan schema")
            .into_model_result(),
    )
    .expect("inline")
    .len();
    assert!(shared_bytes < inline_bytes);

    // A bound the inline schema exceeds can still admit the shared one.
    let bound = u32::try_from((shared_bytes + inline_bytes) / 2).expect("bound");
    assert_eq!(
        description()
            .with_plan_schema(inline, bound)
            .expect("oversized inline schema")
            .into_model_result()["planSchemaAvailable"],
        false
    );
    assert_eq!(
        description()
            .with_shared_type_plan_schema(&shared, bound)
            .expect("shared schema within the bound")
            .into_model_result()["planSchemaAvailable"],
        true
    );

    // A schema with nothing to share is attached unchanged, without a note.
    let plain = json!({"type": "object", "properties": {}, "additionalProperties": false});
    let unshared = AiSharedTypePlanSchema::compile(&plain, &std::collections::BTreeMap::new())
        .expect("no shared types");
    let attached = description()
        .with_shared_type_plan_schema(&unshared, 64 * 1_024)
        .expect("plain plan schema")
        .into_model_result();
    assert_eq!(attached["planSchema"], plain);
    assert!(attached.get("planSchemaTypeReferences").is_none());
}

#[test]
fn operation_signatures_fit_the_bound_or_are_withheld_without_truncation() {
    let description = || AiCapabilityDescription {
        loaded_reference: "a".repeat(64),
        capability_id: AiToolId::parse("records.entity.record").expect("id"),
        capability_kind: AiCapabilityKind::GeneratedEntity,
        capability_fingerprint: "b".repeat(64),
        operations: vec![AiCapabilityDescribedOperation {
            operation_name: "Records".to_owned(),
            capability_id: AiToolId::parse("records.query.records").expect("id"),
            capability_kind: AiCapabilityKind::GeneratedQuery,
            capability_fingerprint: "c".repeat(64),
        }],
        contract: json!({"version": 2, "operations": [{"operation": "Records"}]}),
    };
    let summary = json!({
        "operation": "Records",
        "signature": "Records(where?: RecordWhereInput) -> select",
        "planSchema": {"padding": "x".repeat(4_096)},
    });
    let with_schema = description()
        .with_operation_signatures(vec![summary.clone()], 64 * 1_024)
        .expect("fits");
    assert!(
        with_schema.contract()["operations"][0]
            .get("planSchema")
            .is_some()
    );
    let without_schema = description()
        .with_operation_signatures(vec![summary.clone()], 1_024)
        .expect("signature fits without the inline schema");
    assert_eq!(
        without_schema.contract()["operations"][0]["signature"],
        "Records(where?: RecordWhereInput) -> select"
    );
    assert!(
        without_schema.contract()["operations"][0]
            .get("planSchema")
            .is_none()
    );
    let mut long = summary;
    long["signature"] = json!("y".repeat(4_096));
    let withheld = description()
        .with_operation_signatures(vec![long], 1_024)
        .expect("contract fits without signatures");
    assert_eq!(withheld.contract()["signaturesAvailable"], false);
    assert!(
        withheld.contract()["operations"][0]
            .get("signature")
            .is_none()
    );
    assert!(
        description()
            .with_operation_signatures(Vec::new(), 1_024)
            .is_err(),
        "one summary per operation"
    );
}

#[tokio::test]
async fn describe_shapes_and_cost_count_only_admitted_roots() {
    let fixture = EntityBrokerFixture::new();
    fixture.deny("RecordBySubject");
    let described = fixture.describe().await.expect("describe");
    let index = fixture.index.0.read().expect("index").clone();
    let entity = index
        .entries()
        .find(|entry| entry.kind == AiCapabilityKind::GeneratedEntity)
        .expect("entity")
        .clone();
    let admitted = BTreeSet::from([fixture.root_id("GeneratedRecord")]);
    let contract = described.contract();
    assert_eq!(
        contract["resultDescription"],
        entity.admitted_result_description(&admitted)
    );
    assert_eq!(
        contract["resultRecordCost"],
        json!(entity.admitted_result_record_cost(&admitted))
    );
    assert_eq!(contract["operations"].as_array().map(Vec::len), Some(1));
    assert!(!contract.to_string().contains("RecordBySubject"));
    assert!(!contract.to_string().contains("heading"));
}
