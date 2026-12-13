//! Shared fixtures for the Codex app-server unit tests.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use agql_auth::{AccessTokenMetadata, AuthPrincipal, AuthUser, PrincipalReference, SessionContext};
use async_trait::async_trait;
use futures::stream;
use graphql_orm::graphql::orm::{
    GraphqlEntitySemanticMetadata, GraphqlOperationCatalog, GraphqlOperationKind,
    GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog, GraphqlSemanticClassification,
    GraphqlSemanticCollectionBound, GraphqlSemanticExport, GraphqlSemanticFieldMetadata,
    GraphqlSemanticOperationDescriptor, GraphqlSemanticRelationshipCardinality,
    GraphqlSemanticRelationshipDescriptor, GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
};
use graphql_orm::prelude::{GeneratedGraphqlOperationCategory, GraphqlResolverOperationDescriptor};
use serde_json::{Value, json};
use uuid::Uuid;

use super::constants::THREAD_TOKEN_USAGE_UPDATED;
use super::{
    AI_CODEX_APP_SERVER_PROTOCOL_V2, AiCodexAppServerBootstrapInstructions,
    AiCodexAppServerInbound, AiCodexAppServerLaunchProfile, AiCodexAppServerLaunchedProcess,
    AiCodexAppServerModelToolMode, AiCodexAppServerProtocolActor, AiCodexAppServerRegistration,
    AiCodexAppServerRunLimits, AiCodexAppServerRunPool, AiCodexAppServerRunProcess,
    AiCodexAppServerRunProcessFactory, AiCodexAppServerTurnDispatch, AiCodexAppServerTurnInput,
};
use crate::{
    AiGraphqlQueryCapabilityCatalog, AiGraphqlQueryCapabilityLimits,
    AiProviderCapabilitySessionBinding, AiProviderRunBinding, AiProviderRunCloseReason, AiRunId,
    AiSessionId, AiToolCatalog, GraphqlExecutionTargetId, ModelBuiltinTool, ModelContinuationMode,
    ModelInputBlock, ModelReasoningEffort, ModelReasoningEffortProfile,
    ModelReasoningSummaryRequest, ModelRequest, ModelToolDefinition, ModelWebSearchDomainPolicy,
    ProviderDynamicToolCall, ProviderDynamicToolResponder, ProviderDynamicToolResult,
    ProviderError, ProviderEvent, ProviderEventStream, ProviderKind, ProviderRequestContext,
};

mod canonical_tool_surface {
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug,
    )]
    #[graphql_entity(
        table = "codex_profile_inventory",
        plural = "CodexProfileInventory",
        description = "Reviewed inventory records available to application workflows"
    )]
    pub struct CodexProfileInventoryRecord {
        #[primary_key]
        #[filterable(type = "string")]
        #[sortable]
        #[graphql_orm(description = "Stable public inventory identity")]
        pub id: String,
        #[graphql_orm(description = "Human-facing inventory label")]
        pub label: String,
        #[graphql_orm(description = "Internal field excluded from the AI projection")]
        pub internal_marker: String,
    }

    schema_roots! {
        entities: [CodexProfileInventoryRecord],
    }
}

struct AdmitCanonicalGeneratedTool;

impl crate::AiGeneratedGraphqlOperationPolicy for AdmitCanonicalGeneratedTool {
    fn is_application_operation(&self, operation: &GraphqlResolverOperationDescriptor) -> bool {
        operation.entity_name() == "CodexProfileInventoryRecord"
    }
}

pub(super) struct Counters {
    pub(super) launches: AtomicUsize,
    pub(super) turns: AtomicUsize,
    pub(super) interrupts: AtomicUsize,
    pub(super) shutdowns: AtomicUsize,
    drops: AtomicUsize,
    pub(super) kills: AtomicUsize,
    pub(super) pending: AtomicBool,
    pub(super) stream_error: AtomicBool,
    pub(super) created_threads: AtomicUsize,
    pub(super) created_dynamic_tools: AtomicUsize,
    pub(super) bound_turns: AtomicUsize,
    pub(super) retained_turns: AtomicUsize,
    pub(super) deleted_threads: AtomicUsize,
    pub(super) absence_confirmations: AtomicUsize,
    pub(super) delete_fails: AtomicBool,
    pub(super) absence_confirmed: AtomicBool,
    pub(super) tool_free: AtomicBool,
    pub(super) dynamic_arguments: StdMutex<Option<Value>>,
    pub(super) reasoning_efforts: StdMutex<Vec<ModelReasoningEffort>>,
}

impl Counters {
    pub(super) fn new() -> Self {
        Self {
            launches: AtomicUsize::new(0),
            turns: AtomicUsize::new(0),
            interrupts: AtomicUsize::new(0),
            shutdowns: AtomicUsize::new(0),
            drops: AtomicUsize::new(0),
            kills: AtomicUsize::new(0),
            pending: AtomicBool::new(false),
            stream_error: AtomicBool::new(false),
            created_threads: AtomicUsize::new(0),
            created_dynamic_tools: AtomicUsize::new(0),
            bound_turns: AtomicUsize::new(0),
            retained_turns: AtomicUsize::new(0),
            deleted_threads: AtomicUsize::new(0),
            absence_confirmations: AtomicUsize::new(0),
            delete_fails: AtomicBool::new(false),
            absence_confirmed: AtomicBool::new(true),
            tool_free: AtomicBool::new(false),
            dynamic_arguments: StdMutex::new(None),
            reasoning_efforts: StdMutex::new(Vec::new()),
        }
    }
}

pub(super) struct FakeFactory {
    pub(super) counters: Arc<Counters>,
}

#[async_trait]
impl AiCodexAppServerRunProcessFactory for FakeFactory {
    fn supports_launch_profile(&self, _profile: AiCodexAppServerLaunchProfile) -> bool {
        true
    }

    async fn launch(
        &self,
        _registration: Arc<AiCodexAppServerRegistration>,
    ) -> Result<AiCodexAppServerLaunchedProcess, ProviderError> {
        self.counters.launches.fetch_add(1, Ordering::SeqCst);
        let process = Arc::new(FakeProcess {
            counters: self.counters.clone(),
        });
        let counters = self.counters.clone();
        Ok(AiCodexAppServerLaunchedProcess::new(
            process,
            Arc::new(move || {
                counters.kills.fetch_add(1, Ordering::SeqCst);
            }),
        ))
    }
}

pub(super) struct TextOnlyFactory;

#[async_trait]
impl AiCodexAppServerRunProcessFactory for TextOnlyFactory {
    async fn launch(
        &self,
        _registration: Arc<AiCodexAppServerRegistration>,
    ) -> Result<AiCodexAppServerLaunchedProcess, ProviderError> {
        Err(ProviderError::Unavailable)
    }
}

struct FakeProcess {
    counters: Arc<Counters>,
}

impl Drop for FakeProcess {
    fn drop(&mut self) {
        self.counters.drops.fetch_add(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl AiCodexAppServerRunProcess for FakeProcess {
    async fn create_empty_thread(
        &self,
        _model: &str,
        reasoning_effort: ModelReasoningEffort,
        _bootstrap: &AiCodexAppServerBootstrapInstructions,
        dynamic_tools: Vec<ModelToolDefinition>,
    ) -> Result<crate::AiProviderSessionCursor, ProviderError> {
        self.counters.created_threads.fetch_add(1, Ordering::SeqCst);
        self.counters
            .reasoning_efforts
            .lock()
            .expect("reasoning-effort fixture should not be poisoned")
            .push(reasoning_effort);
        self.counters
            .created_dynamic_tools
            .fetch_add(dynamic_tools.len(), Ordering::SeqCst);
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-test")
            .map_err(|_| ProviderError::Rejected)
    }

    async fn start_fresh_turn(
        &self,
        dispatch: AiCodexAppServerTurnDispatch,
    ) -> Result<ProviderEventStream, ProviderError> {
        let input = dispatch.turn_input();
        self.counters.turns.fetch_add(1, Ordering::SeqCst);
        self.counters
            .reasoning_efforts
            .lock()
            .expect("reasoning-effort fixture should not be poisoned")
            .push(input.reasoning_effort());
        if self.counters.pending.load(Ordering::SeqCst) {
            return Ok(Box::pin(stream::pending()));
        }
        if self.counters.stream_error.load(Ordering::SeqCst) {
            return Ok(Box::pin(stream::iter([Err(ProviderError::Rejected)])));
        }
        Ok(Box::pin(stream::iter([
            Ok(ProviderEvent::ResponseStarted { response_id: None }),
            Ok(ProviderEvent::TextDelta {
                text: "ok".to_owned(),
            }),
            Ok(ProviderEvent::Usage {
                input_tokens: 1,
                output_tokens: 1,
                cached_input_tokens: 0,
            }),
            Ok(ProviderEvent::ResponseCompleted { response_id: None }),
        ])))
    }

    async fn start_dynamic_turn(
        &self,
        dispatch: AiCodexAppServerTurnDispatch,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let input = dispatch.turn_input();
        self.counters.turns.fetch_add(1, Ordering::SeqCst);
        self.counters
            .reasoning_efforts
            .lock()
            .expect("reasoning-effort fixture should not be poisoned")
            .push(input.reasoning_effort());
        if self.counters.pending.load(Ordering::SeqCst) {
            return Ok(Box::pin(stream::pending()));
        }
        if self.counters.tool_free.load(Ordering::SeqCst) {
            return Ok(Box::pin(stream::iter([
                Ok(ProviderEvent::ResponseStarted { response_id: None }),
                Ok(ProviderEvent::TextDelta {
                    text: "ok".to_owned(),
                }),
                Ok(ProviderEvent::Usage {
                    input_tokens: 1,
                    output_tokens: 1,
                    cached_input_tokens: 0,
                }),
                Ok(ProviderEvent::ResponseCompleted { response_id: None }),
            ])));
        }
        let definition = input
            .tools()
            .iter()
            .find(|tool| tool.provider_name == "inventory_count")
            .or_else(|| input.tools().first())
            .ok_or(ProviderError::Rejected)?;
        let arguments = self
            .counters
            .dynamic_arguments
            .lock()
            .expect("dynamic argument fixture should not be poisoned")
            .clone()
            .unwrap_or_else(|| json!({"Limit": 3}));
        let Ok(call) = ProviderDynamicToolCall::from_definition(
            "turn-dynamic-1",
            "call-dynamic-1",
            definition,
            arguments.clone(),
        ) else {
            return Ok(Box::pin(stream::iter([
                Ok(ProviderEvent::ResponseStarted { response_id: None }),
                Ok(ProviderEvent::TextDelta {
                    text: "ok".to_owned(),
                }),
                Ok(ProviderEvent::Usage {
                    input_tokens: 1,
                    output_tokens: 1,
                    cached_input_tokens: 0,
                }),
                Ok(ProviderEvent::ResponseCompleted { response_id: None }),
            ])));
        };
        let result = responder.respond(call).await?;
        if result.call_id() != "call-dynamic-1" || result.tool_id() != definition.tool_id {
            return Err(ProviderError::Rejected);
        }
        Ok(Box::pin(stream::iter([
            Ok(ProviderEvent::ResponseStarted {
                response_id: Some("turn-dynamic-1".to_owned()),
            }),
            Ok(ProviderEvent::ToolCallStarted {
                call_id: "call-dynamic-1".to_owned(),
                tool_id: definition.tool_id.clone(),
            }),
            Ok(ProviderEvent::ToolArgumentsDelta {
                call_id: "call-dynamic-1".to_owned(),
                delta: arguments.to_string(),
            }),
            Ok(ProviderEvent::ToolCallCompleted {
                call_id: "call-dynamic-1".to_owned(),
                arguments,
            }),
            Ok(ProviderEvent::TextDelta {
                text: "There are three.".to_owned(),
            }),
            Ok(ProviderEvent::Usage {
                input_tokens: 10,
                output_tokens: 4,
                cached_input_tokens: 0,
            }),
            Ok(ProviderEvent::ResponseCompleted {
                response_id: Some("turn-dynamic-1".to_owned()),
            }),
        ])))
    }

    async fn start_retained_turn(
        &self,
        _session: crate::AiOpenedProviderSession,
        dispatch: AiCodexAppServerTurnDispatch,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.counters.retained_turns.fetch_add(1, Ordering::SeqCst);
        self.start_fresh_turn(dispatch).await
    }

    async fn start_bound_turn(
        &self,
        _session: crate::AiOpenedProviderSession,
        dispatch: AiCodexAppServerTurnDispatch,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.counters.bound_turns.fetch_add(1, Ordering::SeqCst);
        self.start_fresh_turn(dispatch).await
    }

    async fn start_bound_dynamic_turn(
        &self,
        _session: crate::AiOpenedProviderSession,
        dispatch: AiCodexAppServerTurnDispatch,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.counters.bound_turns.fetch_add(1, Ordering::SeqCst);
        self.start_dynamic_turn(dispatch, responder).await
    }

    async fn start_retained_dynamic_turn(
        &self,
        _session: crate::AiOpenedProviderSession,
        dispatch: AiCodexAppServerTurnDispatch,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.counters.retained_turns.fetch_add(1, Ordering::SeqCst);
        self.start_dynamic_turn(dispatch, responder).await
    }

    async fn delete_thread(
        &self,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        if cursor.kind() != "codex.app_server.thread.v2"
            || cursor.expose_to_provider_adapter() != "thread-retained-test"
        {
            return Err(ProviderError::Rejected);
        }
        self.counters.deleted_threads.fetch_add(1, Ordering::SeqCst);
        if self.counters.delete_fails.load(Ordering::SeqCst) {
            return Err(ProviderError::Rejected);
        }
        Ok(())
    }

    async fn confirm_thread_absent(
        &self,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        if cursor.kind() != "codex.app_server.thread.v2"
            || cursor.expose_to_provider_adapter() != "thread-retained-test"
        {
            return Err(ProviderError::Rejected);
        }
        self.counters
            .absence_confirmations
            .fetch_add(1, Ordering::SeqCst);
        if self.counters.absence_confirmed.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(ProviderError::Rejected)
        }
    }

    async fn interrupt(&self) -> Result<(), ProviderError> {
        self.counters.interrupts.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn shutdown(&self, _reason: AiProviderRunCloseReason) -> Result<(), ProviderError> {
        self.counters.shutdowns.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

pub(super) fn binding_for_owner(owner: u8) -> AiProviderRunBinding {
    AiProviderRunBinding::new_for_principal_reference(
        AiSessionId::new(),
        AiRunId::new(),
        Uuid::new_v4(),
        1,
        &principal_reference_for_owner(owner),
    )
    .expect("test binding should validate")
}

pub(super) fn binding() -> AiProviderRunBinding {
    binding_for_owner(1)
}

fn principal_reference() -> PrincipalReference {
    principal_reference_for_owner(1)
}

pub(super) fn principal_reference_for_owner(owner: u8) -> PrincipalReference {
    AuthPrincipal::from(
        AuthUser::new(format!("codex-provider-test-{owner}"), Uuid::new_v4())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                ..AccessTokenMetadata::default()
            }),
    )
    .reference()
}

pub(super) fn opened_session_with_effort(
    binding: AiProviderRunBinding,
    registration: &AiCodexAppServerRegistration,
    cursor: crate::AiProviderSessionCursor,
    reasoning_effort: ModelReasoningEffort,
) -> crate::AiOpenedProviderSession {
    let descriptor = crate::AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        registration.provider_profile_id(),
        registration.logical_model(),
        registration
            .provider_session_fingerprint(reasoning_effort)
            .expect("selected effort should be admitted"),
        registration.protocol_version(),
        "d".repeat(64),
    )
    .expect("provider-session descriptor should validate");
    opened_session_with_descriptor(binding, cursor, descriptor)
}

pub(super) fn opened_session_with_descriptor(
    binding: AiProviderRunBinding,
    cursor: crate::AiProviderSessionCursor,
    descriptor: crate::AiProviderSessionDescriptor,
) -> crate::AiOpenedProviderSession {
    let claim = crate::AiProviderSessionClaim {
        binding_id: Uuid::new_v4(),
        session_id: binding.session_id(),
        run_id: binding.run_id(),
        attempt_id: binding.attempt_id(),
        run_lease_generation: binding.lease_generation(),
        binding_claim_generation: 1,
        binding_row_version: 1,
        claim_expires_at: time::OffsetDateTime::now_utc() + time::Duration::minutes(1),
        through_message_sequence: 0,
        transcript_fingerprint: "c".repeat(64),
        principal_reference: principal_reference(),
        descriptor,
    };
    crate::AiOpenedProviderSession::new(claim, cursor)
}

pub(super) fn registration(version: &str) -> Arc<AiCodexAppServerRegistration> {
    Arc::new(
        AiCodexAppServerRegistration::new(
            "profile-1",
            "model-1",
            "a".repeat(64),
            version,
            "sandbox-empty",
            AI_CODEX_APP_SERVER_PROTOCOL_V2,
        )
        .expect("test registration should validate")
        .with_bootstrap_instructions(trusted_bootstrap()),
    )
}

pub(super) fn dynamic_registration(version: &str) -> Arc<AiCodexAppServerRegistration> {
    let profile = AiCodexAppServerLaunchProfile::experimental_dynamic_tools_only_v1(
        AiCodexAppServerModelToolMode::Direct,
    )
    .expect("direct-tool launch profile should validate");
    Arc::new(
        AiCodexAppServerRegistration::new(
            "profile-1",
            "model-1",
            "a".repeat(64),
            version,
            "sandbox-empty",
            AI_CODEX_APP_SERVER_PROTOCOL_V2,
        )
        .expect("test registration should validate")
        .with_launch_profile(profile),
    )
}

pub(super) fn capability_session_binding(
    registration: &AiCodexAppServerRegistration,
    effort: ModelReasoningEffort,
) -> AiProviderCapabilitySessionBinding {
    capability_session_binding_with_mode(
        registration,
        effort,
        crate::AiCapabilityDeliveryMode::FixedBroker,
    )
}

pub(super) fn capability_session_binding_with_mode(
    registration: &AiCodexAppServerRegistration,
    effort: ModelReasoningEffort,
    mode: crate::AiCapabilityDeliveryMode,
) -> AiProviderCapabilitySessionBinding {
    AiProviderCapabilitySessionBinding::new(
        mode,
        "c".repeat(64),
        BTreeSet::from([dynamic_tool().fingerprint]),
        "test-fixed-broker-v1",
        registration.logical_model(),
        effort,
        registration
            .provider_session_fingerprint(effort)
            .expect("selected effort should fingerprint"),
    )
    .expect("capability-session binding should validate")
}

fn reasoning_effort_profile() -> ModelReasoningEffortProfile {
    ModelReasoningEffortProfile::new(
        "model-1",
        [
            ModelReasoningEffort::None,
            ModelReasoningEffort::Low,
            ModelReasoningEffort::Medium,
            ModelReasoningEffort::High,
            ModelReasoningEffort::XHigh,
            ModelReasoningEffort::Max,
        ],
        ModelReasoningEffort::Medium,
    )
    .expect("reviewed Codex reasoning-effort profile should validate")
}

pub(super) fn reasoning_registration(
    version: &str,
    dynamic_tools: bool,
) -> Arc<AiCodexAppServerRegistration> {
    let registration = if dynamic_tools {
        (*dynamic_registration(version)).clone()
    } else {
        (*registration(version)).clone()
    };
    Arc::new(
        registration
            .with_reasoning_effort_profile(reasoning_effort_profile())
            .expect("exact-model reasoning-effort profile should bind"),
    )
}

pub(super) fn bootstrap_instructions() -> AiCodexAppServerBootstrapInstructions {
    AiCodexAppServerBootstrapInstructions::from_static(&[
        "Use the exact registered application tool when it is required to answer the request.",
    ])
    .expect("test bootstrap should validate")
}

pub(super) fn trusted_bootstrap() -> AiCodexAppServerBootstrapInstructions {
    AiCodexAppServerBootstrapInstructions::from_static(&["trusted"])
        .expect("trusted test bootstrap should validate")
}

pub(crate) fn canonical_dynamic_tool_catalog() -> (crate::AiToolCatalog, ModelToolDefinition) {
    let operation_catalog = canonical_tool_surface::graphql_orm_operation_catalog();
    let operation = operation_catalog
        .exposed_operations()
        .find(|operation| {
            operation.category() == GeneratedGraphqlOperationCategory::List
                && operation.entity_name() == "CodexProfileInventoryRecord"
        })
        .expect("generated inventory list operation should exist");
    let arguments = operation
        .arguments()
        .iter()
        .map(|argument| format!("{}: {}", argument.graphql_name(), argument.graphql_type()))
        .collect::<Vec<_>>()
        .join(", ");
    let (page_argument, page_first, page_info, total_count) = if cfg!(graphql_case_pascal) {
        ("Page", "First", "PageInfo", "TotalCount")
    } else {
        ("page", "first", "pageInfo", "totalCount")
    };
    let sdl = format!(
        r#"
            schema {{ query: Query }}
            type Query {{ {}({arguments}): CodexProfileInventoryRecordConnection! }}
            input CodexProfileInventoryRecordWhereInput {{ id: StringFilter }}
            input CodexProfileInventoryRecordOrderByInput {{ id: SortDirection }}
            input PageInput {{ {page_first}: Int }}
            input StringFilter {{ eq: String }}
            enum SortDirection {{ ASC DESC }}
            type CodexProfileInventoryRecordConnection {{
                nodes: [CodexProfileInventoryRecord!]!
                {page_info}: PageInfo!
            }}
            type PageInfo {{ {total_count}: Int! }}
            type CodexProfileInventoryRecord {{ id: String!, label: String!, internalMarker: String! }}
            "#,
        operation.field_name(),
    );
    let disclosure_rule = crate::AiDisclosureRule::exportable(crate::DataClassification::Internal);
    let disclosure = crate::AiDisclosureSchema::new(
        "codex-generated-count-v1",
        crate::AiDisclosureShape::object(
            disclosure_rule,
            [(
                operation.field_name().to_owned(),
                crate::AiDisclosureShape::object(
                    disclosure_rule,
                    [(
                        page_info.to_owned(),
                        crate::AiDisclosureShape::object(
                            disclosure_rule,
                            [(
                                total_count.to_owned(),
                                crate::AiDisclosureShape::scalar(disclosure_rule),
                            )],
                        ),
                    )],
                ),
            )],
        ),
    )
    .expect("generated inventory disclosure should validate");
    let profile = crate::AiGraphqlToolProfile::read_only(
        "bounded-count",
        operation.field_name(),
        "Count a bounded set of visible inventory records",
        vec![crate::AiGraphqlSelection::object(
            page_info,
            [crate::AiGraphqlSelection::scalar(total_count)],
        )],
        disclosure,
        4_096,
        2,
    )
    .with_inputs([crate::AiGraphqlProfileInput::integer(
        "Limit",
        "Maximum records to consider",
        true,
        1,
        25,
    )])
    .with_arguments([crate::AiGraphqlArgumentPlan::new(
        page_argument,
        crate::AiGraphqlArgumentValue::object([(
            page_first,
            crate::AiGraphqlArgumentValue::input("Limit"),
        )]),
    )]);
    let mut builder = crate::AiGraphqlToolManifestBuilder::new(
        "canonical-inventory-service",
        crate::GraphqlExecutionTargetId::parse("canonical-inventory-graph")
            .expect("generated inventory target should validate"),
        &sdl,
    )
    .expect("generated inventory manifest builder should validate");
    builder
        .add_generated_profile(profile, operation_catalog, &AdmitCanonicalGeneratedTool)
        .expect("generated inventory profile should compile");
    let manifest = builder
        .build()
        .expect("generated inventory manifest should build");
    let tool_id = manifest.entries[0].descriptor.id.clone();
    let mut catalog = crate::AiToolCatalog::new();
    manifest
        .register_into(
            &sdl,
            &mut catalog,
            operation_catalog,
            &AdmitCanonicalGeneratedTool,
        )
        .expect("generated inventory manifest should register");
    let definition = catalog
        .read_only_model_definition(&tool_id, "inventory_count")
        .expect("catalog should project the generated definition");
    (catalog, definition)
}

pub(super) fn dynamic_tool() -> ModelToolDefinition {
    canonical_dynamic_tool_catalog().1
}

pub(super) struct FakeDynamicResponder;

#[async_trait]
impl ProviderDynamicToolResponder for FakeDynamicResponder {
    async fn respond(
        &self,
        call: ProviderDynamicToolCall,
    ) -> Result<ProviderDynamicToolResult, ProviderError> {
        let expected = dynamic_tool();
        if call.response_id() != "turn-dynamic-1"
            || call.call_id() != "call-dynamic-1"
            || call.tool_id() != expected.tool_id
            || call.provider_name() != expected.provider_name
            || call.tool_fingerprint() != expected.fingerprint
            || call.arguments() != &json!({"Limit": 3})
        {
            return Err(ProviderError::Rejected);
        }
        ProviderDynamicToolResult::new(&call, json!({"count": 3}))
    }
}

// Wire proof only: the coordinator owns preparation, egress, and approval persistence.
pub(super) fn actor_after_native_control_replies() -> (AiCodexAppServerProtocolActor, String) {
    let tool = dynamic_tool();
    let input =
        AiCodexAppServerTurnInput::try_from_dynamic_request(dynamic_model_request()).unwrap();
    let mut actor = initialized_protocol_actor();
    let thread = start_bound_dynamic_thread(&mut actor, std::slice::from_ref(&tool));
    start_bound_dynamic_turn(&mut actor, &thread, &input, "turn-controls", 3);
    for (index, kind) in [
        crate::AiNativeToolControlKind::ApprovalPending,
        crate::AiNativeToolControlKind::ConsequentialCallsPaused,
    ]
    .into_iter()
    .enumerate()
    {
        let id = 100 + index as u64;
        let call_id = format!("control-{index}");
        let mut item = json!({"type":"dynamicToolCall","id":call_id,
            "arguments":{"Limit":3},"namespace":null,"tool":tool.provider_name,
            "status":"inProgress"});
        actor
            .accept(&lifecycle_notification(
                "item/started",
                json!({
                    "threadId":thread,"turnId":"turn-controls","startedAtMs":1,"item":item
                }),
            ))
            .unwrap();
        let frame = serde_json::to_vec(&json!({"id":id,"method":"item/tool/call","params":{
            "threadId":thread,"turnId":"turn-controls","callId":call_id,
            "namespace":null,"tool":tool.provider_name,"arguments":{"Limit":3}
        }}))
        .unwrap();
        let AiCodexAppServerInbound::DynamicToolCall { call, .. } = actor.accept(&frame).unwrap()
        else {
            panic!("expected the exact offered callback")
        };
        let value = kind.model_value();
        let result = ProviderDynamicToolResult::new(&call, value.clone()).unwrap();
        let response: Value =
            serde_json::from_slice(&actor.dynamic_tool_response(id, &result).unwrap()).unwrap();
        assert_eq!(response["id"], id);
        assert_eq!(response["result"]["success"], true);
        let content = response["result"]["contentItems"].clone();
        let decoded: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(decoded, value);
        assert_eq!(decoded["effectExecuted"], false);
        assert_eq!(decoded["retryAllowed"], false);
        item["status"] = json!("completed");
        item["success"] = json!(true);
        item["contentItems"] = content;
        actor
            .accept(&lifecycle_notification(
                "item/completed",
                json!({
                    "threadId":thread,"turnId":"turn-controls","completedAtMs":2,"item":item
                }),
            ))
            .unwrap();
        assert!(actor.dynamic_tool_response(id, &result).is_err());
        assert!(
            actor.accept(&frame).is_err(),
            "control replies never authorize replay"
        );
    }
    (actor, thread)
}

pub(super) fn sleep_notification(thread: &str, method: &str, duration: Value) -> Vec<u8> {
    let timestamp = if method == "item/started" {
        "startedAtMs"
    } else {
        "completedAtMs"
    };
    let mut params = json!({"threadId":thread,"turnId":"turn-controls",
        "item":{"id":"sleep-one","type":"sleep","durationMs":duration}});
    params[timestamp] = json!(3);
    lifecycle_notification(method, params)
}

pub(super) fn named_semantic_type(name: &str, nullable: bool) -> GraphqlSemanticTypeRef {
    GraphqlSemanticTypeRef::named(name, GraphqlSemanticTypeKind::Scalar, nullable)
}

pub(super) fn exportable_scalar_field(
    name: &str,
    classification: GraphqlSemanticClassification,
) -> GraphqlSemanticFieldMetadata {
    GraphqlSemanticFieldMetadata {
        field_name: name.to_owned(),
        description: format!("Reviewed public {name}."),
        type_ref: named_semantic_type("String", false),
        selectable: true,
        filter_operators: Vec::new(),
        filter_input: None,
        sortable: false,
        groupable: false,
        aggregate_operators: Vec::new(),
        aggregate_value_kind: None,
        relationship: None,
        classification,
        export: GraphqlSemanticExport::Exportable,
        has_field_policy: false,
    }
}

pub(super) fn generated_relational_query_surface() -> (
    crate::AiGraphqlQueryCapabilityCatalog,
    AiToolCatalog,
    ModelToolDefinition,
    Value,
) {
    const SDL: &str = r#"
            schema { query: Query }
            type Query { ReadParent(id: ID!): Parent! }
            type Parent {
              id: String!
              name: String!
              children(page: PageInput): ChildConnection!
            }
            type Child { id: String!, label: String! }
            type ChildConnection { edges: [ChildEdge!]!, pageInfo: PageInfo! }
            type ChildEdge { node: Child!, cursor: String! }
            type PageInfo { totalCount: Int!, hasNextPage: Boolean! }
            input PageInput { limit: Int, offset: Int }
        "#;
    let child = GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "Child".to_owned(),
        description: "A bounded child record.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![
            exportable_scalar_field("id", GraphqlSemanticClassification::Internal),
            exportable_scalar_field("label", GraphqlSemanticClassification::Confidential),
        ]
        .into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    };
    let parent = GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "Parent".to_owned(),
        description: "A reviewed parent record.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![
            exportable_scalar_field("id", GraphqlSemanticClassification::Internal),
            exportable_scalar_field("name", GraphqlSemanticClassification::Confidential),
            GraphqlSemanticFieldMetadata {
                field_name: "children".to_owned(),
                description: "Bounded related child records.".to_owned(),
                type_ref: GraphqlSemanticTypeRef::list(
                    false,
                    Some(10),
                    GraphqlSemanticTypeRef::named("Child", GraphqlSemanticTypeKind::Object, false),
                ),
                selectable: true,
                filter_operators: Vec::new(),
                filter_input: None,
                sortable: false,
                groupable: false,
                aggregate_operators: Vec::new(),
                aggregate_value_kind: None,
                relationship: Some(GraphqlSemanticRelationshipDescriptor {
                    target: "Child".to_owned(),
                    cardinality: GraphqlSemanticRelationshipCardinality::Many,
                    arguments: vec![GraphqlSemanticArgumentDescriptor {
                        graphql_name: "page".to_owned(),
                        description: "Bounded relationship page.".to_owned(),
                        type_ref: GraphqlSemanticTypeRef::named(
                            "PageInput",
                            GraphqlSemanticTypeKind::Object,
                            true,
                        ),
                    }],
                    collection_bound: Some(GraphqlSemanticCollectionBound::pageable("page")),
                }),
                classification: GraphqlSemanticClassification::Confidential,
                export: GraphqlSemanticExport::Exportable,
                has_field_policy: true,
            },
        ]
        .into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    };
    let operation = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "ReadParent",
        "Read one reviewed parent record.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "id".to_owned(),
            description: "Exact public parent identity.".to_owned(),
            type_ref: named_semantic_type("ID", false),
        }],
        GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("relational query semantics should validate");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [parent, child],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [operation],
    )
    .expect("relational semantic catalogue should validate");
    let compiled = AiGraphqlQueryCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql")
            .expect("relational target should validate"),
        SDL,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("relational query capabilities should compile");
    let mut catalog = AiToolCatalog::new();
    catalog
        .register_query_capability_catalog(&compiled)
        .expect("relational query catalogue should register");
    let capability = compiled
        .capabilities()
        .next()
        .expect("relational query capability should exist");
    let definition = catalog
        .query_capability_model_definition(capability.id(), "read_parent")
        .expect("relational query definition should project");
    let plan = json!({
        "arguments": { "id": "parent-1" },
        "selections": ["id", "name", "children.id", "children.label"],
        "relationshipArguments": { "children": {} },
        "relationshipMaximumItems": { "children": 2 }
    });
    (compiled, catalog, definition, plan)
}

pub(super) fn start_bound_dynamic_thread(
    actor: &mut AiCodexAppServerProtocolActor,
    tools: &[ModelToolDefinition],
) -> String {
    actor
        .start_persistent_empty_thread(
            "model-1",
            ModelReasoningEffort::Unspecified,
            &AiCodexAppServerBootstrapInstructions::disabled(),
            tools,
        )
        .expect("generated query definition set should start a persistent empty thread");
    actor
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-generated-1"}}}"#)
        .expect("thread response should bind");
    actor
        .accept(&thread_started_notification("thread-generated-1"))
        .expect("thread notification should bind");
    "thread-generated-1".to_owned()
}

pub(super) fn start_bound_dynamic_turn(
    actor: &mut AiCodexAppServerProtocolActor,
    thread_id: &str,
    input: &AiCodexAppServerTurnInput,
    turn_id: &str,
    request_id: u64,
) {
    actor
        .start_turn(thread_id, input)
        .expect("generated query turn should start");
    let response = serde_json::to_vec(&json!({
        "id": request_id,
        "result": { "turn": { "id": turn_id } }
    }))
    .expect("turn response should encode");
    actor.accept(&response).expect("turn response should bind");
    actor
        .accept(&turn_started_notification(thread_id, turn_id))
        .expect("turn notification should bind");
}

pub(super) fn turn() -> AiCodexAppServerTurnInput {
    AiCodexAppServerTurnInput::new(
        "model-1",
        vec!["trusted".to_owned()],
        vec!["hello".to_owned()],
        ModelReasoningEffort::Unspecified,
        128,
    )
    .expect("test turn should validate")
}

pub(super) fn turn_with_effort(effort: ModelReasoningEffort) -> AiCodexAppServerTurnInput {
    let mut input = turn();
    input.reasoning_effort = effort;
    input
}

pub(super) fn model_request() -> ModelRequest {
    ModelRequest {
        model: "model-1".to_owned(),
        instructions: vec!["trusted".to_owned()],
        input: vec![ModelInputBlock::Text {
            text: "hello".to_owned(),
        }],
        continuation: None,
        continuation_mode: ModelContinuationMode::StatelessReplay,
        tools: Vec::new(),
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        reasoning_summary: ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(128),
    }
}

pub(super) fn dynamic_model_request() -> ModelRequest {
    ModelRequest {
        instructions: Vec::new(),
        continuation_mode: ModelContinuationMode::ProviderRetained,
        tools: vec![dynamic_tool()],
        ..model_request()
    }
}

pub(super) fn web_search_model_request(
    domains: ModelWebSearchDomainPolicy,
    maximum_calls: u64,
) -> ModelRequest {
    ModelRequest {
        builtin_tools: vec![ModelBuiltinTool::WebSearch { domains }],
        maximum_builtin_tool_calls: Some(maximum_calls),
        ..model_request()
    }
}

pub(super) fn web_search_turn(
    domains: ModelWebSearchDomainPolicy,
    maximum_calls: u64,
) -> AiCodexAppServerTurnInput {
    AiCodexAppServerTurnInput::try_from_model_request(web_search_model_request(
        domains,
        maximum_calls,
    ))
    .expect("web-search request should convert")
}

pub(super) fn initialized_protocol_actor() -> AiCodexAppServerProtocolActor {
    let mut actor =
        AiCodexAppServerProtocolActor::new(64 * 1024).expect("test guard should validate");
    actor
        .initialize("test_client", "Test Client", "0.147.0")
        .expect("initialize should encode");
    assert!(matches!(
        actor.accept(br#"{"id":1,"result":{"userAgent":"test"}}"#),
        Ok(AiCodexAppServerInbound::Response {
            method: "initialize",
            ..
        })
    ));
    actor
        .initialized()
        .expect("initialized notification should encode");
    actor
}

pub(super) fn lifecycle_notification(method: &str, params: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "emittedAtMs": 1_786_484_733_705_i64,
        "method": method,
        "params": params,
    }))
    .expect("lifecycle notification should encode")
}

pub(super) fn thread_started_notification(thread_id: &str) -> Vec<u8> {
    lifecycle_notification("thread/started", json!({"thread": {"id": thread_id}}))
}

pub(super) fn thread_status_notification(thread_id: &str, status: Value) -> Vec<u8> {
    lifecycle_notification(
        "thread/status/changed",
        json!({"threadId": thread_id, "status": status}),
    )
}

pub(super) fn turn_started_notification(thread_id: &str, turn_id: &str) -> Vec<u8> {
    lifecycle_notification(
        "turn/started",
        json!({
            "threadId": thread_id,
            "turn": {"id": turn_id, "items": [], "status": "inProgress"},
        }),
    )
}

pub(super) fn turn_completed_notification(thread_id: &str, turn_id: &str) -> Vec<u8> {
    lifecycle_notification(
        "turn/completed",
        json!({
            "threadId": thread_id,
            "turn": {"id": turn_id, "items": [], "status": "completed"},
        }),
    )
}

pub(super) fn token_usage_notification(thread_id: &str, turn_id: &str) -> Vec<u8> {
    lifecycle_notification(
        THREAD_TOKEN_USAGE_UPDATED,
        json!({
            "threadId": thread_id,
            "turnId": turn_id,
            "tokenUsage": {
                "last": {
                    "cacheWriteInputTokens": 0,
                    "cachedInputTokens": 0,
                    "inputTokens": 1,
                    "outputTokens": 1,
                    "reasoningOutputTokens": 0,
                    "totalTokens": 2,
                },
                "total": {
                    "cacheWriteInputTokens": 0,
                    "cachedInputTokens": 0,
                    "inputTokens": 1,
                    "outputTokens": 1,
                    "reasoningOutputTokens": 0,
                    "totalTokens": 2,
                },
                "modelContextWindow": 128000,
            },
        }),
    )
}

pub(super) fn active_protocol_actor() -> AiCodexAppServerProtocolActor {
    let mut actor = initialized_protocol_actor();
    actor
        .start_fresh_thread(&turn())
        .expect("thread start should encode");
    actor
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
        .expect("thread response should bind");
    actor
        .accept(&thread_started_notification("thread-1"))
        .expect("thread notification should bind");
    actor
        .start_turn("thread-1", &turn())
        .expect("turn start should encode");
    actor
        .accept(br#"{"id":3,"result":{"turn":{"id":"turn-1"}}}"#)
        .expect("turn response should bind");
    actor
        .accept(&turn_started_notification("thread-1", "turn-1"))
        .expect("turn notification should bind");
    actor
}

pub(super) fn active_web_search_protocol_actor(
    domains: ModelWebSearchDomainPolicy,
    maximum_calls: u64,
) -> AiCodexAppServerProtocolActor {
    let input = web_search_turn(domains, maximum_calls);
    let mut actor = initialized_protocol_actor();
    actor
        .start_fresh_thread(&input)
        .expect("web-search thread start should encode");
    actor
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
        .expect("thread response should bind");
    actor
        .accept(&thread_started_notification("thread-1"))
        .expect("thread notification should bind");
    actor
        .start_turn("thread-1", &input)
        .expect("web-search turn start should encode");
    actor
        .accept(br#"{"id":3,"result":{"turn":{"id":"turn-1"}}}"#)
        .expect("turn response should bind");
    actor
        .accept(&turn_started_notification("thread-1", "turn-1"))
        .expect("turn notification should bind");
    actor
}

pub(super) fn deleting_protocol_actor() -> AiCodexAppServerProtocolActor {
    let mut actor = initialized_protocol_actor();
    actor
        .start_fresh_thread(&turn())
        .expect("thread start should encode");
    actor
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
        .expect("thread response should bind");
    actor
        .accept(&thread_started_notification("thread-1"))
        .expect("thread notification should bind");
    let cursor = crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-1")
        .expect("cursor should validate");
    actor.delete_thread(&cursor).expect("delete should encode");
    actor
}

pub(super) fn provider_context(profile_id: &str, request: &ModelRequest) -> ProviderRequestContext {
    let session_id = AiSessionId::new();
    let run_id = AiRunId::new();
    let attempt_id = Uuid::new_v4();
    let manifest = crate::AiEgressManifest {
        provider_profile_id: profile_id.to_owned(),
        provider_kind: ProviderKind::LocalHarness.as_str().to_owned(),
        model: request.model.clone(),
        destination: "local-codex".to_owned(),
        destination_trust: crate::AiDestinationTrust::Local,
        capability: crate::AiEgressCapability::ModelInference,
        scope: crate::AiScope::new("project", "test"),
        session_id: Some(session_id),
        run_id: Some(run_id),
        sources: vec![crate::AiDataSourceRef {
            kind: "message".to_owned(),
            reference: "synthetic".to_owned(),
            classification: crate::DataClassification::Public,
            trust: crate::AiSourceTrust::UserProvided,
        }],
        estimated_bytes: request.conservative_egress_bytes(),
        estimated_tokens: 100,
        attachment_count: 0,
        purpose: "test".to_owned(),
        retention: "none".to_owned(),
        residency: None,
        policy_version: "test".to_owned(),
        consent_reference: None,
    };
    let proof = crate::AiEgressDecision::allow(&manifest, "test", "test-user")
        .authorize(&manifest)
        .expect("manifest should authorize");
    let budget = crate::AiBudgetReservation::new_reserved_with_reasoning_effort(
        crate::AiBudgetReservationId::new(),
        run_id,
        attempt_id,
        1,
        ProviderKind::LocalHarness,
        &request.model,
        request.reasoning_effort,
        "test-pricing-v1",
        crate::AiBudgetAmounts {
            input_tokens: 1_000,
            output_tokens: 1_000,
            runs: 1,
            ..crate::AiBudgetAmounts::default()
        },
        time::OffsetDateTime::now_utc() + time::Duration::hours(1),
    )
    .expect("budget should validate")
    .authorize_provider_call_with_reasoning_effort(
        run_id,
        attempt_id,
        1,
        &ProviderKind::LocalHarness,
        &request.model,
        request.reasoning_effort,
        request.maximum_output_tokens.unwrap_or_default(),
        0,
        time::OffsetDateTime::now_utc(),
    )
    .expect("budget should authorize");
    ProviderRequestContext::new(session_id, run_id, "test", budget, manifest, proof)
        .expect("context should validate")
        .with_run_binding(
            AiProviderRunBinding::new_for_principal_reference(
                session_id,
                run_id,
                attempt_id,
                1,
                &principal_reference(),
            )
            .expect("binding should validate"),
        )
        .expect("binding should match context")
}

pub(super) fn pool(
    counters: Arc<Counters>,
    maximum_processes: usize,
    maximum_turns: u32,
) -> AiCodexAppServerRunPool {
    let limits = AiCodexAppServerRunLimits::new(
        maximum_processes,
        maximum_turns,
        Duration::from_secs(1),
        Duration::from_secs(1),
        Duration::from_secs(1),
        Duration::from_secs(1),
    )
    .expect("test limits should validate");
    AiCodexAppServerRunPool::new(Arc::new(FakeFactory { counters }), limits)
}
