//! Typed harness model and option catalog contracts.

mod entry;
mod option_descriptor;
mod option_types;
mod service;

pub use entry::{
    AiHarnessModelCapabilitiesView, AiHarnessModelCatalogEntry, AiHarnessModelCatalogEntryView,
};
pub use option_descriptor::{AiProviderOptionDescriptor, AiProviderOptionDescriptorView};
pub use option_types::{AiProviderOptionChoice, AiProviderOptionKind, AiProviderOptionRole};
pub use service::AiHarnessModelCatalogService;
