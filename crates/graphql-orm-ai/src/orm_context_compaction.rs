//! Protected, exact-source context compaction for active run workers.

mod load;
mod payloads;
mod persist;
mod prepare;
mod service;
mod store;
mod types;
mod validation;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_support;

pub use service::OrmAiContextCompactionService;
#[cfg(test)]
pub(crate) use store::map_protection;
pub use types::{
    AiContextCompactionLimits, AiContextSourceMessage, AiLoadedContextCheckpoint,
    AiPersistedContextCheckpoint, AiPreparedContextCompaction,
};
pub(crate) use validation::validate_compaction_route;
