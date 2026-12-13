//! Byte-limit refusals and the metadata size check.

use crate::AiError;

pub(crate) const DISCOVERY_BYTES_EXCEEDED: &str =
    "capability discovery response exceeds its byte limit";

pub(crate) const BROWSE_BYTES_EXCEEDED: &str = "capability browse page exceeds its byte limit";

pub(crate) const DESCRIBE_BYTES_EXCEEDED: &str = "capability description exceeds its byte limit";

pub(crate) const DESCRIPTION_SIGNATURES_BYTES_EXCEEDED: &str =
    "capability planning contract exceeds its deployment bound";

pub(crate) const TYPE_PAGE_BYTES_EXCEEDED: &str =
    "broker capability type page exceeds its bound; request a smaller limit";

pub(crate) fn bound_metadata(
    value: &serde_json::Value,
    limit: usize,
    error: &str,
) -> Result<(), AiError> {
    if serde_json::to_vec(value).is_ok_and(|encoded| encoded.len() <= limit) {
        Ok(())
    } else {
        Err(AiError::InvalidInput(error.to_owned()))
    }
}
