//! Project-neutral, schema-validated frontend intent suggestions.

mod catalog;
mod delivery;
mod descriptor;
mod schema;

pub use catalog::AiUiIntentCatalog;
pub use delivery::{
    AiPersistedUiIntent, AiUiIntentDeliveryService, AiUiIntentDraft, ValidatedAiUiIntent,
};
pub use descriptor::{AiUiIntentTypeBinding, AiUiIntentTypeDescriptor, AiUiIntentTypeId};
