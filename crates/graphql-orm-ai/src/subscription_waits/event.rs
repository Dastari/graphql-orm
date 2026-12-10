use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::source::AiSubscriptionSourceError;
use super::validation::{
    ABSOLUTE_MAXIMUM_SOURCE_EVENT_BYTES, MAXIMUM_EVENT_ID_BYTES, MAXIMUM_POSITION_BYTES,
    valid_safe_reference,
};

/// Opaque replay cursor plus captured watermark.
///
/// Values are meaningful only to the registered source. Durable services
/// protect this value before persistence and never expose it through browser
/// or GraphQL output.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiSubscriptionReplayPosition {
    cursor: serde_json::Value,
    watermark: serde_json::Value,
    fingerprint: String,
}

impl AiSubscriptionReplayPosition {
    /// Creates a bounded opaque replay position.
    ///
    /// # Errors
    ///
    /// Returns an error when either value is missing or the canonical pair is
    /// larger than the protected persistence ceiling.
    pub fn new(
        cursor: serde_json::Value,
        watermark: serde_json::Value,
    ) -> Result<Self, AiSubscriptionSourceError> {
        if cursor.is_null() || watermark.is_null() {
            return Err(AiSubscriptionSourceError::InvalidPosition);
        }
        let encoded = serde_json::to_vec(&(&cursor, &watermark))
            .map_err(|_| AiSubscriptionSourceError::InvalidPosition)?;
        if encoded.len() > MAXIMUM_POSITION_BYTES {
            return Err(AiSubscriptionSourceError::LimitExceeded);
        }
        let fingerprint = hex::encode(Sha256::digest(encoded));
        Ok(Self {
            cursor,
            watermark,
            fingerprint,
        })
    }

    /// Source-owned opaque cursor.
    pub fn cursor(&self) -> &serde_json::Value {
        &self.cursor
    }

    /// Source-owned captured replay/live watermark.
    pub fn watermark(&self) -> &serde_json::Value {
        &self.watermark
    }

    /// Stable fingerprint of the complete protected position.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub(crate) fn has_valid_fingerprint(&self) -> bool {
        Self::new(self.cursor.clone(), self.watermark.clone())
            .is_ok_and(|candidate| candidate.fingerprint == self.fingerprint)
    }
}

/// One source event with the replay position committed after that event.
#[derive(Clone, Debug, PartialEq)]
pub struct AiReplayableSubscriptionEvent {
    event_id: String,
    position: AiSubscriptionReplayPosition,
    // Keep the source-item enum compact even with serde_json/preserve_order.
    data: Box<serde_json::Value>,
}

impl AiReplayableSubscriptionEvent {
    /// Creates a bounded event emitted by a registered source.
    ///
    /// # Errors
    ///
    /// Returns an error for an unsafe event ID, invalid replay position or a
    /// missing event payload. Static disclosure/result-byte limits are applied
    /// separately after fresh source authorization.
    pub fn new(
        event_id: impl Into<String>,
        position: AiSubscriptionReplayPosition,
        data: serde_json::Value,
    ) -> Result<Self, AiSubscriptionSourceError> {
        let event_id = event_id.into();
        let event_bytes = serde_json::to_vec(&data)
            .map_err(|_| AiSubscriptionSourceError::InvalidEvent)?
            .len();
        if !valid_safe_reference(&event_id, MAXIMUM_EVENT_ID_BYTES)
            || !position.has_valid_fingerprint()
            || data.is_null()
            || event_bytes > ABSOLUTE_MAXIMUM_SOURCE_EVENT_BYTES
        {
            return Err(AiSubscriptionSourceError::InvalidEvent);
        }
        Ok(Self {
            event_id,
            position,
            data: Box::new(data),
        })
    }

    /// Stable source-owned event identity.
    pub fn event_id(&self) -> &str {
        &self.event_id
    }

    /// Replay position immediately after this event.
    pub fn position(&self) -> &AiSubscriptionReplayPosition {
        &self.position
    }

    /// Source-projected event payload pending fresh authorization/disclosure.
    pub fn data(&self) -> &serde_json::Value {
        &self.data
    }

    pub(crate) fn checkpoint_value(&self) -> serde_json::Value {
        serde_json::json!({
            "eventId": self.event_id,
            "position": self.position,
            "data": self.data,
        })
    }

    pub(crate) fn from_checkpoint_value(
        value: serde_json::Value,
    ) -> Result<Self, AiSubscriptionSourceError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Snapshot {
            event_id: String,
            position: AiSubscriptionReplayPosition,
            data: serde_json::Value,
        }
        let snapshot = serde_json::from_value::<Snapshot>(value)
            .map_err(|_| AiSubscriptionSourceError::InvalidEvent)?;
        Self::new(snapshot.event_id, snapshot.position, snapshot.data)
    }
}
