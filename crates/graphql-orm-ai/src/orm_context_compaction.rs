//! Protected, exact-source context compaction for active run workers.

mod prepare;
mod service;
mod storage;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
mod types;
mod validation;

pub use service::OrmAiContextCompactionService;
#[cfg(test)]
pub(super) use storage::map_protection;
pub use types::{
    AiContextCompactionLimits, AiContextSourceMessage, AiLoadedContextCheckpoint,
    AiPersistedContextCheckpoint, AiPreparedContextCompaction,
};
pub(crate) use validation::validate_compaction_route;
