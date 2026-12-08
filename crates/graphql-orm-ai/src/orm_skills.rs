//! ORM-backed protected skill publication and resolution.

mod legacy_schemas;
mod mutations;
mod resolution;
mod service;
mod support;
mod types;
mod validation;
mod views;

#[cfg(test)]
mod protection_diagnostic_tests;
#[cfg(test)]
mod schema_bound_tests;

pub use service::OrmAiSkillCatalogService;
pub use types::AiLegacySkillSchema;
