//! ORM-backed immutable pricing catalog and authoritative token accounting.

mod accounting;
mod limits;
mod service;
mod validation;

#[cfg(all(test, feature = "sqlite"))]
mod tests;

pub(crate) use accounting::compute_cache_savings_microunits;
pub use limits::AiPricingCatalogManagementLimits;
pub use service::OrmAiPricingService;
pub(crate) use validation::validate_restored_pricing_record;
