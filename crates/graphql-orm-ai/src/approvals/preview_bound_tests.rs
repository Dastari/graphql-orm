use time::OffsetDateTime;

use super::*;
use crate::AiApprovalId;

fn preview(details: serde_json::Value) -> AiCanonicalActionPreview {
    AiCanonicalActionPreview {
        action_kind: "bounded.action".to_owned(),
        title: "Exact action".to_owned(),
        targets: vec![],
        details,
    }
}

#[test]
fn consumed_approval_clones_share_one_execution_claim() {
    let proof = ConsumedAiApproval::new(
        AuthorizedAiApproval {
            approval_id: AiApprovalId::new(),
            binding_hash: "binding".into(),
        },
        OffsetDateTime::UNIX_EPOCH,
    );
    let copy = proof.clone();
    assert!(proof.claim_execution().is_ok());
    assert!(copy.claim_execution().is_err());
    assert!(proof.claim_execution().is_err());
}

#[test]
fn canonical_preview_allows_escape_heavy_quarter_megabyte_source() {
    let preview = preview(serde_json::json!({"source": "\0".repeat(256 * 1024)}));
    let bytes = serde_json::to_vec(&preview.details).unwrap();
    assert!(bytes.len() > 6 * 256 * 1024);
    assert!(validate_preview_resources(&preview, &[], &preview.stable_hash()).is_ok());
}

#[test]
fn canonical_preview_details_has_exact_two_megabyte_json_ceiling() {
    let mut preview = preview(serde_json::Value::String(
        "x".repeat(AI_APPROVAL_PREVIEW_DETAILS_MAX_BYTES - 2),
    ));
    assert_eq!(
        serde_json::to_vec(&preview.details).unwrap().len(),
        AI_APPROVAL_PREVIEW_DETAILS_MAX_BYTES
    );
    assert!(validate_preview_resources(&preview, &[], &preview.stable_hash()).is_ok());
    preview.details =
        serde_json::Value::String("x".repeat(AI_APPROVAL_PREVIEW_DETAILS_MAX_BYTES - 1));
    assert!(validate_preview_resources(&preview, &[], &preview.stable_hash()).is_err());
}
