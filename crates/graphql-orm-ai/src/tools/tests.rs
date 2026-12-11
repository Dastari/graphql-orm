use agql_auth::{AccessTokenMetadata, AuthPrincipal, AuthUser, ResolvedPrincipal, SessionContext};
use serde_json::json;
use time::OffsetDateTime;
use uuid::Uuid;

use super::registration::JSON_SCHEMA_2020_12;
use super::*;
use crate::{
    AiApprovalRule, AiDisclosureSchema, AiError, AiScope, AiToolDescriptor, AiToolOperationKind,
    AiToolRisk, GraphqlExecutionTargetId, GraphqlOperationContract, ToolGraphqlRequest,
    ToolMaturity,
};

/// Approval bindings hash arguments with [`canonical_json_digest`], and
/// receiver-purpose claims hash the same arguments with the operation
/// catalogue's `canonical_json_hash`. The two must stay byte-identical or
/// an approved call stops matching its claim.
#[test]
fn canonical_digest_matches_the_tool_profiles_canonical_hash() {
    let values = [
        serde_json::json!(null),
        serde_json::json!({}),
        serde_json::json!([]),
        serde_json::json!("plain"),
        serde_json::json!({"b": 2, "a": 1}),
        serde_json::json!({"z": {"y": [3, {"b": null, "a": true}], "x": "\u{e9}\u{1F600}"}}),
        serde_json::json!({"float": 1.5, "negative": -7, "large": 18_446_744_073_709_551_615_u64}),
        serde_json::json!({"": "", "a\"b": "line\nbreak", "A": 1, "a": 2}),
        serde_json::json!([{"k": [[], {}]}, [1, [2, [3]]]]),
    ];
    for value in values {
        assert_eq!(
            canonical_json_digest(&value),
            graphql_orm_ai_tool_profiles::canonical_json_hash(&value),
            "canonical JSON diverged for {value}"
        );
    }
    assert_eq!(
        canonical_json_digest(&serde_json::json!({"b": [1, {"d": 4, "c": 3}], "a": 1})),
        canonical_json_digest(&serde_json::json!({"a": 1, "b": [1, {"c": 3, "d": 4}]})),
    );
    for (left, right) in [
        (
            r#"{"z":{"é":"😀","n":[1.5,0.0]},"a":true}"#,
            r#"{"a":true,"z":{"n":[15e-1,0e0],"\u00e9":"\ud83d\ude00"}}"#,
        ),
        (
            r#"[{"z":18446744073709551615,"a":[[1],-0.0]}]"#,
            r#"[{"a":[[1],-0e0],"z":18446744073709551615}]"#,
        ),
    ] {
        let left = serde_json::from_str(left).unwrap();
        let right = serde_json::from_str(right).unwrap();
        assert_eq!(
            canonical_json_digest(&left),
            graphql_orm_ai_tool_profiles::canonical_json_hash(&right),
        );
    }
    // Integer and float representations remain distinct in the approval digest.
    for (json, encoded) in [("1", "1"), ("1.0", "1.0"), ("-0.0", "-0.0")] {
        use sha2::Digest;
        let value = serde_json::from_str(json).unwrap();
        let expected = hex::encode(sha2::Sha256::digest(encoded.as_bytes()));
        assert_eq!(canonical_json_digest(&value), expected);
        assert_eq!(
            graphql_orm_ai_tool_profiles::canonical_json_hash(&value),
            expected
        );
    }
    // Compact encoding with no added whitespace.
    assert_eq!(canonical_json_digest(&serde_json::json!({})), {
        use sha2::Digest;
        hex::encode(sha2::Sha256::digest(b"{}"))
    });
}

#[test]
fn catalog_retains_its_unwind_traits() {
    fn assert_unwind_safe<T: std::panic::UnwindSafe + std::panic::RefUnwindSafe>() {}
    assert_unwind_safe::<AiToolCatalog>();
}

const SCHEMA_FINGERPRINT: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const CATALOG_FINGERPRINT: &str =
    "2222222222222222222222222222222222222222222222222222222222222222";

fn generated_query_descriptor(field: &str) -> AiToolDescriptor {
    let target =
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("test target should validate");
    let document = format!("query {field} {{ {field} }}");
    let contract = GraphqlOperationContract::new(
        target,
        SCHEMA_FINGERPRINT,
        field,
        &document,
        "projection-v1",
        "disclosure-v1",
    )
    .expect("test contract should validate");
    let mut value = serde_json::to_value(contract).expect("test contract should serialize");
    value["semantic_operation"] = json!({
        "fingerprint_algorithm": "graphql-orm-semantic-canonical-json-sha256-v2",
        "catalog_fingerprint": CATALOG_FINGERPRINT,
        "operation_fingerprint": "3333333333333333333333333333333333333333333333333333333333333333",
        "kind": "query",
        "field_name": field,
    });
    let contract = serde_json::from_value(value).expect("semantic contract should decode");
    AiToolDescriptor::new(
        format!("inventory.query.{}", field.to_ascii_lowercase()),
        format!("Read {field}."),
        AiToolOperationKind::Query,
        document,
        json!({
            "$schema": JSON_SCHEMA_2020_12,
            "type": "object",
            "additionalProperties": false,
        }),
    )
    .expect("test descriptor should validate")
    .with_graphql_contract(contract)
    .with_result_projection(field)
}

fn principal() -> ResolvedPrincipal {
    let principal = AuthPrincipal::from(
        AuthUser::new("generated-query-user".to_owned(), Uuid::new_v4())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some("generated-query-tenant".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    );
    ResolvedPrincipal::new(principal.reference(), principal, OffsetDateTime::now_utc())
        .expect("test principal should resolve")
}

fn target_policy(schema: &str, catalog: &str) -> AiGeneratedGraphqlTargetPolicySet {
    let mut policy = AiGeneratedGraphqlTargetPolicySet::new();
    policy
        .bind(
            AiGeneratedGraphqlTargetPolicyBinding::new(
                GraphqlExecutionTargetId::parse("inventory.graphql")
                    .expect("test target should validate"),
                schema,
                catalog,
            )
            .expect("test target binding should validate")
            .allow_queries(),
        )
        .expect("test target should bind once");
    policy
}

#[tokio::test]
async fn one_exact_target_policy_admits_new_query_roots_without_tool_ids() {
    let policy = AiGeneratedGraphqlAuthorizationPolicy::generated_only(target_policy(
        SCHEMA_FINGERPRINT,
        CATALOG_FINGERPRINT,
    ));
    let principal = principal();
    let scope = AiScope::new("tenant", "generated-query").with_tenant_id("generated-query-tenant");

    for descriptor in [
        generated_query_descriptor("ReadInventory"),
        generated_query_descriptor("ReadNewPublicRoot"),
    ] {
        let decision = policy
            .authorize(&principal, &scope, &descriptor, &json!({}))
            .await;
        assert!(decision.is_allowed());
        assert!(decision.is_complete_allow());
    }
}

#[tokio::test]
async fn registration_alone_and_stale_target_contracts_remain_denied() {
    let descriptor = generated_query_descriptor("ReadInventory");
    let principal = principal();
    let scope = AiScope::new("tenant", "generated-query").with_tenant_id("generated-query-tenant");
    let unbound = AiGeneratedGraphqlAuthorizationPolicy::generated_only(
        AiGeneratedGraphqlTargetPolicySet::new(),
    );
    assert!(
        !unbound
            .authorize(&principal, &scope, &descriptor, &json!({}))
            .await
            .is_allowed()
    );
    let stale = AiGeneratedGraphqlAuthorizationPolicy::generated_only(target_policy(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        CATALOG_FINGERPRINT,
    ));
    assert!(
        !stale
            .authorize(&principal, &scope, &descriptor, &json!({}))
            .await
            .is_allowed()
    );
    let stale = AiGeneratedGraphqlAuthorizationPolicy::generated_only(target_policy(
        SCHEMA_FINGERPRINT,
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    ));
    assert!(
        !stale
            .authorize(&principal, &scope, &descriptor, &json!({}))
            .await
            .is_allowed()
    );
}

#[test]
fn registration_and_execution_refuse_tampered_disclosure_schema() {
    const FINISHED_SDL: &str = r#"
        type Query {
            records: [Record!]!
        }
        type Record {
            id: ID!
            secret: String!
        }
    "#;
    let schema_fingerprint =
        graphql_orm_ai_tool_profiles::finished_schema_fingerprint(FINISHED_SDL);
    let exportable = crate::AiDisclosureRule::exportable(crate::DataClassification::Internal);
    let never_export = crate::AiDisclosureRule::never_export(crate::DataClassification::Secret);
    let valid_disclosure = AiDisclosureSchema::new(
        "records-v1",
        crate::AiDisclosureShape::object(
            exportable,
            [(
                "records".to_owned(),
                crate::AiDisclosureShape::object(
                    exportable,
                    [
                        (
                            "id".to_owned(),
                            crate::AiDisclosureShape::scalar(exportable),
                        ),
                        (
                            "secret".to_owned(),
                            crate::AiDisclosureShape::scalar(never_export),
                        ),
                    ],
                ),
            )],
        ),
    )
    .expect("valid disclosure");

    let document = "query ReadRecord { records { id } }";
    let contract = GraphqlOperationContract::new(
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        &schema_fingerprint,
        "ReadRecord",
        document,
        "projection-v1",
        valid_disclosure.fingerprint().to_owned(),
    )
    .expect("contract");
    let descriptor = AiToolDescriptor::new(
        "records.read",
        "Read record id",
        AiToolOperationKind::Query,
        document,
        json!({
            "$schema": JSON_SCHEMA_2020_12,
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }),
    )
    .expect("descriptor")
    .with_result_projection("projection-v1")
    .with_graphql_contract(contract.clone())
    .with_output_limits(4096, 10)
    .with_maximum_classification(crate::DataClassification::Internal)
    .with_maturity(ToolMaturity::ReadOnly)
    .with_risk(AiToolRisk::ReadOnly, AiApprovalRule::None)
    .with_idempotent(true);

    // 1. Tampered serialized schema cannot even be deserialized.
    let mut tampered_json = serde_json::to_value(&valid_disclosure).expect("serialize");
    tampered_json["root"]["fields"]["records"]["fields"]["secret"] = json!({
        "shape": "scalar",
        "rule": { "classification": "internal", "disposition": "exportable" }
    });
    assert!(
        serde_json::from_value::<crate::AiDisclosureSchema>(tampered_json).is_err(),
        "tampered disclosure schema JSON must fail deserialization"
    );

    // 2. Registration boundary: mismatched disclosure schema is refused.
    let alternate_disclosure = crate::AiDisclosureSchema::new(
        "records-v2",
        crate::AiDisclosureShape::object(
            exportable,
            [(
                "records".to_owned(),
                crate::AiDisclosureShape::object(
                    exportable,
                    [
                        (
                            "id".to_owned(),
                            crate::AiDisclosureShape::scalar(exportable),
                        ),
                        (
                            "secret".to_owned(),
                            crate::AiDisclosureShape::scalar(exportable),
                        ),
                    ],
                ),
            )],
        ),
    )
    .expect("valid alternate disclosure");
    assert_ne!(
        alternate_disclosure.fingerprint(),
        contract.disclosure_schema_fingerprint
    );
    let mut catalog = AiToolCatalog::new();
    assert!(
        matches!(
            catalog.register_with_disclosure(
                FINISHED_SDL,
                descriptor.clone(),
                alternate_disclosure.clone(),
            ),
            Err(AiError::InvalidConfiguration(_))
        ),
        "register_with_disclosure must refuse a mismatched disclosure schema"
    );

    // 3. Execution boundary: replacing a registered tool's disclosure schema
    // with one whose fingerprint does not match the contract is refused.
    catalog
        .register_with_disclosure(FINISHED_SDL, descriptor.clone(), valid_disclosure)
        .expect("valid disclosure registers");
    let tool_id = descriptor.id.clone();
    if let Some(registered) = catalog.tools.get_mut(&tool_id) {
        registered.disclosure_schema = Some(alternate_disclosure);
    }
    let request = ToolGraphqlRequest {
        document: document.to_owned(),
        operation_name: "ReadRecord".to_owned(),
        variables: json!({}),
        contract,
        invocation: crate::GraphqlInvocationContext {
            run_id: crate::AiRunId::new(),
            tool_call_id: crate::AiToolCallId::new(),
            scope: AiScope::new("tenant", "disclosure-test"),
            correlation_id: "corr-1".to_owned(),
            causation_id: "cause-1".to_owned(),
            delegation_reference: None,
            idempotency_key: None,
        },
    };
    assert!(
        matches!(
            catalog.validate_execution_request(&tool_id, &request, ToolMaturity::ReadOnly),
            Err(AiError::Forbidden)
        ),
        "validate_execution_request must refuse a tampered disclosure schema"
    );
}
