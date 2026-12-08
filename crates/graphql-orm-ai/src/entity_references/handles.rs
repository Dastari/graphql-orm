//! Stored entity-reference handle persistence and user-message block inspection.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::types::{
    AI_ENTITY_REFERENCE_BLOCK_KIND, AiEntityReferenceInput, MAXIMUM_USER_MESSAGE_BLOCKS,
};

/// The only content persisted for a reference: its handle.
///
/// Resolved data is deliberately absent. Storing it would keep disclosing
/// what the sender could read at submission after that access is revoked.
pub(crate) fn stored_handle_content(reference: &AiEntityReferenceInput) -> Value {
    json!({"reference": {"kind": reference.kind, "id": reference.id}})
}

/// Reads a handle back from stored block content.
///
/// Only the kind and identifier are taken. Any other member of the stored
/// value is ignored, so nothing but a handle can leave a stored block.
pub(crate) fn stored_handle(content: &Value) -> Option<AiEntityReferenceInput> {
    let reference = content.get("reference")?.as_object()?;
    Some(AiEntityReferenceInput {
        kind: reference.get("kind")?.as_str()?.to_owned(),
        id: reference.get("id")?.as_str()?.to_owned(),
    })
}

/// Returns the text block of a stored user message.
///
/// A user message is exactly one `text` block at index 0, followed only by
/// entity-reference blocks at indices `1..block_count`. Anything else is
/// malformed and yields `None`, so callers keep failing closed.
pub(crate) fn user_message_text_block(
    blocks: &[crate::persistence::AiMessageBlockRecord],
    block_count: i64,
) -> Option<&crate::persistence::AiMessageBlockRecord> {
    if !(1..=MAXIMUM_USER_MESSAGE_BLOCKS).contains(&block_count)
        || i64::try_from(blocks.len()).ok() != Some(block_count)
    {
        return None;
    }
    let mut indices = BTreeSet::new();
    let mut text = None;
    for block in blocks {
        if !(0..block_count).contains(&block.block_index) || !indices.insert(block.block_index) {
            return None;
        }
        match (block.block_index, block.block_kind.as_str()) {
            (0, "text") => text = Some(block),
            (index, kind) if index > 0 && is_entity_reference_block_kind(kind) => {}
            _ => return None,
        }
    }
    text
}

/// Returns whether `kind` is the entity-reference block kind.
pub fn is_entity_reference_block_kind(kind: &str) -> bool {
    kind == AI_ENTITY_REFERENCE_BLOCK_KIND
}
