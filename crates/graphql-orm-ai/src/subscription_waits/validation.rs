use sha2::{Digest, Sha256};

use crate::GraphqlExecutionTargetId;

const MAXIMUM_SOURCE_ID_BYTES: usize = 128;
const MAXIMUM_SOURCE_VERSION_BYTES: usize = 128;
pub(super) const MAXIMUM_EVENT_ID_BYTES: usize = 1_024;
pub(super) const MAXIMUM_POSITION_BYTES: usize = 256 * 1024;
pub(super) const ABSOLUTE_MAXIMUM_SOURCE_EVENT_BYTES: usize = 64 * 1024 * 1024;

pub(super) fn source_descriptor_fingerprint(
    source_id: &str,
    source_version: &str,
    target_id: &GraphqlExecutionTargetId,
    operation_fingerprint: &str,
) -> String {
    let mut digest = Sha256::new();
    digest.update(b"graphql-orm-ai/replayable-subscription-source/v1\0");
    for value in [
        source_id,
        source_version,
        target_id.as_str(),
        operation_fingerprint,
    ] {
        digest.update((value.len() as u64).to_be_bytes());
        digest.update(value.as_bytes());
    }
    hex::encode(digest.finalize())
}

pub(super) fn valid_source_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAXIMUM_SOURCE_ID_BYTES
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        })
}

pub(super) fn valid_safe_version(value: &str) -> bool {
    valid_safe_reference(value, MAXIMUM_SOURCE_VERSION_BYTES)
}

pub(super) fn valid_safe_reference(value: &str, maximum: usize) -> bool {
    !value.is_empty()
        && value.len() <= maximum
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\\'))
}
