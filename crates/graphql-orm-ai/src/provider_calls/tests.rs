//! SQLite unit tests for provider-call planning, egress, dispatch and settlement.

mod adapter_identity_tests;
#[cfg(feature = "provider-openai-core")]
mod background_fixtures;
#[cfg(feature = "provider-openai-core")]
mod background_reconciliation_tests;
#[cfg(feature = "provider-openai-core")]
mod background_retrieval_tests;
#[cfg(feature = "provider-openai-core")]
mod background_submission_tests;
#[cfg(feature = "provider-openai-core")]
mod background_terminal_tests;
mod broker_count_description_tests;
mod broker_tests;
mod brokered_mutation_tests;
mod classified_mutations_tests;
mod compaction_dispatch_tests;
mod continuation_tests;
#[cfg(any(feature = "provider-codex-app-server", feature = "provider-grok-acp"))]
mod dynamic_tool_wire_tests;
mod entity_reference_tests;
mod execution_lifecycle_tests;
mod fixtures;
mod mocks;
mod native_approval_tests;
mod native_coordinator_tests;
mod plan_fixtures;
mod pre_execution_rejection_tests;
mod read_capabilities_tests;
mod retained_session_tests;
mod stream_accounting_tests;
mod supervised_mutation_tests;
#[cfg(not(feature = "tool-media-image"))]
mod tool_media_disabled_tests;
#[cfg(feature = "tool-media-image")]
mod tool_media_tests;
mod withheld_replay_tests;

use std::collections::BTreeSet;
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use agql_auth::{
    AccessTokenMetadata, AuthPrincipal, AuthUser, Clock, CurrentPrincipalResolver, FixedClock,
    ResolvedPrincipal, SessionContext, SystemClock,
};
use async_trait::async_trait;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
#[cfg(feature = "provider-openai-core")]
use graphql_orm::graphql::orm::Entity;
use graphql_orm::graphql::orm::{
    AiMutationExecutionPolicy, ApplyOptions, ConditionalUpdateOutcome,
    GraphqlEntitySemanticMetadata, GraphqlOperationCatalog, GraphqlOperationKind,
    GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog, GraphqlSemanticClassification,
    GraphqlSemanticExport, GraphqlSemanticFieldMetadata, GraphqlSemanticOperationDescriptor,
    GraphqlSemanticTypeKind, GraphqlSemanticTypeRef, GraphqlSubscriptionConditionField,
    GraphqlSubscriptionConditionOperator, GraphqlSubscriptionObservationDescriptor,
    GraphqlSubscriptionReplayMode, OrmSchemaModule, TransactionMode,
};
use graphql_orm::graphql::pagination::KeysetConnectionInput;
use graphql_orm::prelude::{Database, SqliteBackend};
#[cfg(feature = "provider-openai-core")]
use graphql_orm::prelude::{GraphQLEntity, GraphQLOperations};
use serde_json::json;
use sha2::Digest;
use time::{Duration, OffsetDateTime};
use tokio::sync::Mutex;
use uuid::Uuid;

use super::dispatch::{
    LiveProviderPoll, lease_after_delay, next_live_provider_event, retain_provider_event,
};
#[cfg(any(feature = "provider-codex-app-server", feature = "provider-grok-acp"))]
use super::dynamic_tools::DynamicToolResponder;
#[cfg(feature = "tool-media-image")]
use super::tool_media::validate_combined_media_batch;
use super::*;
use crate::orm_runs::{
    PreparedCoordinatorCheckpoint, PreparedCoordinatorCheckpointTool, coordinator_checkpoint_hash,
};
use crate::orm_tools::AutomaticMutationTestFault;
use crate::persistence::*;
#[cfg(feature = "provider-openai-core")]
use crate::providers::MockBackgroundRetrievalFailure;
use crate::*;
#[cfg(feature = "provider-openai-core")]
use background_fixtures::*;
use broker_tests::{broker_output, broker_provider_result, commit_broker_provider_budget};
#[cfg(any(feature = "provider-codex-app-server", feature = "provider-grok-acp"))]
use dynamic_tool_wire_tests::PersistingDynamicToolExecution;
use fixtures::*;
use mocks::*;
use native_approval_tests::{NativeTestRuleResolver, native_test_rules};
use plan_fixtures::*;
