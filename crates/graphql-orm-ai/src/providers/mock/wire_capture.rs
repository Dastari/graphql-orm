#[cfg(all(test, feature = "sqlite"))]
use std::sync::Arc;
#[cfg(test)]
use std::sync::Mutex;

use super::types::MockProvider;

/// Captured wire content. `Debug` prints a count, never the content.
#[cfg(test)]
pub(super) struct WireCapture(Mutex<Vec<String>>);

#[cfg(test)]
impl std::fmt::Debug for WireCapture {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let entries = self.0.lock().map_or(0, |entries| entries.len());
        write!(formatter, "WireCapture({entries} requests)")
    }
}

impl MockProvider {
    /// Records, for every accepted request, the user content exactly as an
    /// adapter would send it: each JSON input value of the replayed history
    /// and the current input after
    /// [`crate::ModelDispatchReferences::wire_json`]. Crate tests only: the
    /// capture holds whatever entity references resolved to.
    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn with_wire_capture(mut self) -> Self {
        self.wire_capture = Some(Arc::new(WireCapture(Mutex::new(Vec::new()))));
        self
    }

    /// The captured wire content, one entry per accepted request.
    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn captured_wire(&self) -> Vec<String> {
        self.wire_capture
            .as_ref()
            .and_then(|capture| capture.0.lock().ok().map(|entries| entries.clone()))
            .unwrap_or_default()
    }

    #[cfg(not(test))]
    pub(super) fn capture_wire(&self, _dispatch: &crate::ModelDispatchRequest) {}

    #[cfg(test)]
    pub(super) fn capture_wire(&self, dispatch: &crate::ModelDispatchRequest) {
        let Some(capture) = &self.wire_capture else {
            return;
        };
        let request = dispatch.request();
        let history = match &request.continuation {
            Some(crate::ModelContinuation::StatelessConversation { messages, .. }) => {
                messages.as_slice()
            }
            _ => &[],
        };
        let wire = history
            .iter()
            .filter_map(|message| match message {
                crate::ModelConversationMessage::User { content } => Some(content.as_slice()),
                _ => None,
            })
            .flatten()
            .chain(&request.input)
            .map(|block| match block {
                crate::ModelInputBlock::Json { value } => {
                    dispatch.references().wire_json(value).to_string()
                }
                other => serde_json::to_string(other).unwrap_or_default(),
            })
            .collect::<Vec<_>>()
            .join("\n");
        if let Ok(mut entries) = capture.0.lock() {
            entries.push(wire);
        }
    }
}
