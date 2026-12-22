//! ORM-backed protected provider-session binding lifecycle.

mod audit;
mod cleanup;
mod cursor;
mod lifecycle;
mod parked_wait;
mod record;
mod service;
mod static_offering;
mod turns;
mod validation;

#[cfg(all(test, feature = "sqlite"))]
mod tests_cleanup_and_binding;
#[cfg(test)]
mod tests_lapsed_approval_claims;
#[cfg(all(test, feature = "sqlite"))]
mod tests_parked_wait;
#[cfg(all(test, not(feature = "_mssql")))]
mod tests_resumed_run_retention;
#[cfg(test)]
#[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
mod tests_support;
#[cfg(test)]
mod tests_unreadable_parks;
#[cfg(test)]
mod tests_unused_release;

pub(crate) use record::AiProviderSessionBindingRecord;
pub use record::{
    AiProviderSessionBindingRecordAggregateField, AiProviderSessionBindingRecordChangedEvent,
    AiProviderSessionBindingRecordConnection, AiProviderSessionBindingRecordEdge,
    AiProviderSessionBindingRecordKey, AiProviderSessionBindingRecordMutations,
    AiProviderSessionBindingRecordOrderByInput, AiProviderSessionBindingRecordOrderField,
    AiProviderSessionBindingRecordQueries, AiProviderSessionBindingRecordResult,
    AiProviderSessionBindingRecordSubscriptions, AiProviderSessionBindingRecordWhereInput,
    CreateAiProviderSessionBindingRecordInput, DeleteGraphqlOrmAiProviderSessionBindingsResult,
    UpdateAiProviderSessionBindingRecordInput, UpdateGraphqlOrmAiProviderSessionBindingsResult,
};
pub use service::OrmAiProviderSessionService;
