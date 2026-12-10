//! Bounded UTF-8 preview prefixing and deterministic message content hashing.

use sha2::{Digest, Sha256};
use uuid::Uuid;

pub(super) fn bounded_prefix(value: &str, maximum_bytes: usize) -> &str {
    if value.len() <= maximum_bytes {
        return value;
    }
    let mut end = maximum_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

pub(super) fn message_content_hash(
    text: &str,
    attachment_ids: &[Uuid],
    references: &[crate::AiEntityReferenceInput],
) -> String {
    let mut hash = Sha256::new();
    hash.update(b"graphql-orm-ai/message/v1\0");
    hash.update((text.len() as u64).to_be_bytes());
    hash.update(text.as_bytes());
    for id in attachment_ids {
        hash.update(id.as_bytes());
    }
    // A message without references keeps its original hash, so stored
    // idempotency records stay valid. References bind in submission order.
    if !references.is_empty() {
        hash.update(b"\0graphql-orm-ai/message-references/v1\0");
        hash.update((references.len() as u64).to_be_bytes());
        for reference in references {
            for part in [&reference.kind, &reference.id] {
                hash.update((part.len() as u64).to_be_bytes());
                hash.update(part.as_bytes());
            }
        }
    }
    hex::encode(hash.finalize())
}
