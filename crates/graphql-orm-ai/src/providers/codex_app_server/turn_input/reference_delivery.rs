use std::time::Duration;

use serde_json::Value;

use super::super::constants::{MAXIMUM_FRAME_BYTES, MAXIMUM_TEXT_BYTES};
use super::super::protocol_actor::AiCodexAppServerProtocolActor;
use super::types::AiCodexAppServerTurnInput;
use crate::entity_references::is_entity_reference_envelope;
use crate::{ModelInputBlock, ModelRequest, ProviderError};

pub(in super::super) struct CodexReferenceDelivery<'a> {
    pub(in super::super) references: &'a crate::ModelDispatchReferences,
    pub(in super::super) markers: Vec<(usize, Value)>,
    pub(in super::super) deadline: std::time::Instant,
}

impl<'a> CodexReferenceDelivery<'a> {
    pub(in super::super) fn new(
        request: &ModelRequest,
        references: &'a crate::ModelDispatchReferences,
        maximum_age: Option<Duration>,
    ) -> Option<Self> {
        let deadline = references.write_deadline(maximum_age?)?;
        let markers: Vec<_> = request
            .input
            .iter()
            .enumerate()
            .filter_map(|(index, block)| match block {
                ModelInputBlock::Json { value } if is_entity_reference_envelope(value) => {
                    Some((index, value.clone()))
                }
                _ => None,
            })
            .collect();
        (!markers.is_empty()).then_some(Self {
            references,
            markers,
            deadline,
        })
    }

    pub(in super::super) fn encode(
        self,
        actor: &AiCodexAppServerProtocolActor,
        input: &AiCodexAppServerTurnInput,
        marker_frame: &[u8],
    ) -> Result<Vec<u8>, ProviderError> {
        let mut frame: Value =
            serde_json::from_slice(marker_frame).map_err(|_| ProviderError::InvalidRequest)?;
        let mut text_bytes: usize = input
            .instructions
            .iter()
            .chain(&input.input)
            .map(String::len)
            .sum();
        for (index, marker) in self.markers {
            let resolved = serde_json::to_string(self.references.wire_json(&marker))
                .map_err(|_| ProviderError::InvalidRequest)?;
            text_bytes = text_bytes - input.input[index].len() + resolved.len();
            frame["params"]["input"][index]["text"] = Value::String(resolved);
        }
        if text_bytes > MAXIMUM_TEXT_BYTES
            || serde_json::to_vec(&frame["params"]["input"])
                .map_err(|_| ProviderError::InvalidRequest)?
                .len()
                > MAXIMUM_FRAME_BYTES.saturating_sub(4096)
        {
            return Err(ProviderError::InvalidRequest);
        }
        actor.encode(frame)
    }
}
