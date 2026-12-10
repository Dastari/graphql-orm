use serde_json::json;
use uuid::Uuid;

use super::{
    AiProposalCatalog, AiProposalDraft, AiProposalTypeDescriptor, AiProposalTypeId,
    descriptor::JSON_SCHEMA_2020_12,
};
use crate::{AiError, AiRunId, AiScope, AiSessionId};

fn draft(proposal_type: AiProposalTypeId, payload: serde_json::Value) -> AiProposalDraft {
    AiProposalDraft {
        proposal_type,
        session_id: AiSessionId(Uuid::nil()),
        run_id: AiRunId(Uuid::nil()),
        scope: AiScope::new("workspace", "inventory"),
        payload,
        sources: Vec::new(),
        item_count: 1,
    }
}

#[test]
fn proposal_validators_are_reused_across_catalog_clones() {
    let descriptor = AiProposalTypeDescriptor::new(
        "inventory.review",
        "1",
        json!({"$schema": JSON_SCHEMA_2020_12, "type": "string"}),
    )
    .unwrap();
    let id = descriptor.id.clone();
    let mut catalog = AiProposalCatalog::new();
    catalog.register(descriptor).unwrap();
    let cloned = catalog.clone();

    let original = catalog.validator_slot(&id);
    assert!(original.get().is_none());
    catalog
        .validate(draft(id.clone(), json!("review")))
        .unwrap();
    assert!(matches!(
        cloned.validate(draft(id.clone(), json!(42))),
        Err(AiError::InvalidInput(message))
            if message == "proposal payload does not match the registered schema"
    ));
    let cached = original.get().and_then(Option::as_ref).unwrap();
    let cloned_cached = cloned
        .validator_slot(&id)
        .get()
        .and_then(Option::as_ref)
        .unwrap();
    assert!(std::ptr::eq(cached, cloned_cached));
}

#[test]
fn malformed_registered_proposal_schema_remains_refused_at_validation() {
    let mut descriptor = AiProposalTypeDescriptor::new(
        "inventory.review",
        "1",
        json!({"$schema": JSON_SCHEMA_2020_12, "type": "string"}),
    )
    .unwrap();
    descriptor.schema["type"] = json!("invalid_type");
    let id = descriptor.id.clone();
    let mut catalog = AiProposalCatalog::new();
    catalog.register(descriptor).unwrap();

    for _ in 0..2 {
        assert!(matches!(
            catalog.validate(draft(id.clone(), json!("review"))),
            Err(AiError::InvalidConfiguration(message))
                if message == "registered proposal schema is invalid"
        ));
    }
    assert!(matches!(catalog.validator_slot(&id).get(), Some(None)));
}
