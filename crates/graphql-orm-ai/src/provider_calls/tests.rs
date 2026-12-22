//! Unit tests for provider-call planning, egress, dispatch and settlement.
//!
//! They run on SQLite. The fixtures build on every backend, and
//! `run_takeover_tests` runs on all of them.

#[cfg(feature = "sqlite")]
mod adapter_identity_tests;
#[cfg(all(feature = "sqlite", feature = "provider-openai-core"))]
mod background_fixtures;
#[cfg(all(feature = "sqlite", feature = "provider-openai-core"))]
mod background_reconciliation_tests;
#[cfg(all(feature = "sqlite", feature = "provider-openai-core"))]
mod background_retrieval_tests;
#[cfg(all(feature = "sqlite", feature = "provider-openai-core"))]
mod background_submission_tests;
#[cfg(all(feature = "sqlite", feature = "provider-openai-core"))]
mod background_terminal_tests;
#[cfg(feature = "sqlite")]
mod broker_count_description_tests;
#[cfg(feature = "sqlite")]
mod broker_tests;
#[cfg(feature = "sqlite")]
mod brokered_mutation_tests;
#[cfg(feature = "sqlite")]
mod classified_mutations_tests;
#[cfg(feature = "sqlite")]
mod compaction_dispatch_tests;
#[cfg(feature = "sqlite")]
mod continuation_tests;
#[cfg(all(
    feature = "sqlite",
    any(
        feature = "provider-codex-app-server",
        feature = "provider-grok-acp",
        feature = "provider-claude-code"
    )
))]
mod dynamic_tool_wire_tests;
#[cfg(feature = "sqlite")]
mod entity_reference_tests;
#[cfg(feature = "sqlite")]
mod execution_lifecycle_tests;
mod fixtures;
mod mocks;
mod native_approval_tests;
#[cfg(all(unix, feature = "sqlite", feature = "provider-claude-code"))]
mod native_claude_tests;
#[cfg(feature = "sqlite")]
mod native_coordinator_tests;
#[cfg(feature = "sqlite")]
mod parked_supervised_resume_tests;
mod plan_fixtures;
#[cfg(feature = "sqlite")]
mod pre_execution_rejection_tests;
#[cfg(feature = "sqlite")]
mod read_capabilities_tests;
#[cfg(feature = "sqlite")]
mod retained_refusal_tests;
#[cfg(feature = "sqlite")]
mod retained_session_tests;
mod run_takeover_tests;
#[cfg(feature = "sqlite")]
mod stream_accounting_tests;
#[cfg(feature = "sqlite")]
mod supervised_mutation_tests;
#[cfg(all(feature = "sqlite", not(feature = "tool-media-image")))]
mod tool_media_disabled_tests;
#[cfg(all(feature = "sqlite", feature = "tool-media-image"))]
mod tool_media_tests;
#[cfg(feature = "sqlite")]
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
use graphql_orm::prelude::Database;
#[cfg(feature = "sqlite")]
use graphql_orm::prelude::SqliteBackend;
#[cfg(feature = "provider-openai-core")]
use graphql_orm::prelude::{GraphQLEntity, GraphQLOperations};
use serde_json::json;
use sha2::Digest;
use time::{Duration, OffsetDateTime};
use tokio::sync::Mutex;
use uuid::Uuid;

use super::dispatch::lease_after_delay;
#[cfg(feature = "sqlite")]
use super::dispatch::{LiveProviderPoll, next_live_provider_event, retain_provider_event};
#[cfg(any(
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code"
))]
use super::dynamic_tools::DynamicToolResponder;
#[cfg(feature = "tool-media-image")]
use super::tool_media::validate_combined_media_batch;
use super::*;
use crate::orm_runs::{
    PreparedCoordinatorCheckpoint, PreparedCoordinatorCheckpointTool, coordinator_checkpoint_hash,
};
use crate::orm_tools::AutomaticMutationTestFault;
use crate::persistence::*;
#[cfg(all(feature = "sqlite", feature = "provider-openai-core"))]
use crate::providers::MockBackgroundRetrievalFailure;
use crate::*;
#[cfg(all(feature = "sqlite", feature = "provider-openai-core"))]
use background_fixtures::*;
#[cfg(feature = "sqlite")]
use broker_tests::{broker_output, broker_provider_result, commit_broker_provider_budget};
#[cfg(all(
    feature = "sqlite",
    any(feature = "provider-codex-app-server", feature = "provider-grok-acp")
))]
use dynamic_tool_wire_tests::PersistingDynamicToolExecution;
use fixtures::*;
use mocks::*;
use native_approval_tests::{NativeTestRuleResolver, native_test_rules};
use plan_fixtures::*;
