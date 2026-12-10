use std::{
    collections::BTreeMap,
    fmt,
    panic::AssertUnwindSafe,
    sync::{Arc, OnceLock},
};

use super::descriptor::{
    AiProposalDraft, AiProposalTypeDescriptor, AiProposalTypeId, ValidatedAiProposal,
};
use crate::{AiError, AiProposalId};

#[derive(Clone)]
struct RegisteredProposalType {
    descriptor: AiProposalTypeDescriptor,
    // A descriptor and its schema are immutable once registered. Compile on
    // first validation so malformed legacy descriptors still fail at the
    // same boundary. Built-in validation preserves the catalog's unwind traits.
    validator: Arc<OnceLock<Option<AssertUnwindSafe<jsonschema::Validator>>>>,
}

impl fmt::Debug for RegisteredProposalType {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.descriptor, formatter)
    }
}

/// Proposal registry. Registration never grants application mutation access.
#[derive(Clone, Debug, Default)]
pub struct AiProposalCatalog {
    descriptors: BTreeMap<AiProposalTypeId, RegisteredProposalType>,
}

impl AiProposalCatalog {
    /// Creates an empty catalog.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a proposal contract.
    pub fn register(&mut self, descriptor: AiProposalTypeDescriptor) -> Result<(), AiError> {
        if self.descriptors.contains_key(&descriptor.id) {
            return Err(AiError::AlreadyExists(descriptor.id.as_str().to_owned()));
        }
        if descriptor.maximum_payload_bytes == 0
            || descriptor.maximum_payload_bytes > 16 * 1024 * 1024
            || descriptor.maximum_items > 10_000
            || descriptor
                .required_source_kinds
                .iter()
                .any(|kind| kind.is_empty() || kind.len() > 200)
        {
            return Err(AiError::InvalidConfiguration(
                "proposal descriptor limits are invalid".to_owned(),
            ));
        }
        self.descriptors.insert(
            descriptor.id.clone(),
            RegisteredProposalType {
                descriptor,
                validator: Arc::default(),
            },
        );
        Ok(())
    }

    /// Returns one registered proposal descriptor.
    pub fn descriptor(&self, id: &AiProposalTypeId) -> Option<&AiProposalTypeDescriptor> {
        self.descriptors.get(id).map(|entry| &entry.descriptor)
    }

    /// Validates model output and provenance against a registered contract.
    pub fn validate(&self, draft: AiProposalDraft) -> Result<ValidatedAiProposal, AiError> {
        let entry = self
            .descriptors
            .get(&draft.proposal_type)
            .ok_or(AiError::NotFound)?;
        let descriptor = &entry.descriptor;
        let payload_bytes = serde_json::to_vec(&draft.payload).map_err(|_| {
            AiError::InvalidInput("proposal payload is not serializable".to_owned())
        })?;
        if payload_bytes.len() as u64 > descriptor.maximum_payload_bytes
            || draft.item_count > descriptor.maximum_items
        {
            return Err(AiError::InvalidInput(
                "proposal payload exceeds configured limits".to_owned(),
            ));
        }

        let validator = entry
            .validator
            .get_or_init(|| {
                jsonschema::validator_for(&descriptor.schema)
                    .ok()
                    .map(AssertUnwindSafe)
            })
            .as_ref()
            .map(|validator| &validator.0)
            .ok_or_else(|| {
                AiError::InvalidConfiguration("registered proposal schema is invalid".to_owned())
            })?;
        if !validator.is_valid(&draft.payload) {
            return Err(AiError::InvalidInput(
                "proposal payload does not match the registered schema".to_owned(),
            ));
        }

        for required_kind in &descriptor.required_source_kinds {
            if !draft
                .sources
                .iter()
                .any(|source| source.kind == *required_kind)
            {
                return Err(AiError::InvalidInput(
                    "proposal is missing required provenance".to_owned(),
                ));
            }
        }

        Ok(ValidatedAiProposal {
            id: AiProposalId::new(),
            descriptor: descriptor.clone(),
            draft,
        })
    }

    #[cfg(test)]
    pub(super) fn validator_slot(
        &self,
        id: &AiProposalTypeId,
    ) -> &OnceLock<Option<AssertUnwindSafe<jsonschema::Validator>>> {
        &self.descriptors[id].validator
    }
}
