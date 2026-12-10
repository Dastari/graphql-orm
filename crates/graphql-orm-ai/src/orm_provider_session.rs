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
#[cfg(all(test, feature = "sqlite"))]
mod tests_parked_wait;
#[cfg(all(test, feature = "sqlite"))]
mod tests_support;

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
