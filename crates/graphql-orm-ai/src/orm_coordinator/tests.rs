//! SQLite-gated unit tests for the read-only coordinator.
//!
//! This file holds the turn-plan validation and pre-transport refusal tests.
//! The imports below are shared by every test submodule through
//! `use super::*;`, including the included heartbeat regression file.

mod adoption;
mod chat;
mod dynamic_tools;
mod fixtures;
mod planners;
mod providers;
mod retained_sessions;
mod services;
mod temporary_failures;
mod tool_loop;

mod heartbeat_writer_tests {
    include!("../orm_coordinator_heartbeat_tests.rs");
}

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agql_auth::{AccessTokenMetadata, AuthPrincipal, AuthUser, PrincipalReference, SessionContext};
use async_trait::async_trait;
use serde_json::json;
use time::Duration;
use uuid::Uuid;

use super::admission::apply_subscription_admission;
use super::dynamic_tools::ReadOnlyDynamicToolExecution;
use super::plan::AiReadOnlyAgentTurnMode;
use crate::AiReadOnlyAgentRunOutcome::{Cancelled, Completed, Deferred, Failed, RecoveryRequired};
use crate::{
    AiAdoptedReadOnlyToolBatch, AiAgentCheckpointAdopter, AiAgentCheckpointWriter,
    AiAgentContinuation, AiAgentLoopGuard, AiAgentLoopLimits, AiAgentLoopTurn,
    AiAgentProviderOutputWriter, AiAgentProviderTurnExecutor, AiAgentReadOnlyToolExecutor,
    AiAgentRecoveryPhase, AiAgentRuleResolution, AiAgentRuleResolver, AiAgentRunControl,
    AiApplicationToolCallContext, AiDataSourceRef, AiDestinationTrust, AiEgressCapability,
    AiEgressManifest, AiError, AiPersistedApplicationToolCall, AiPersistedProviderOutput,
    AiProviderCallPlan, AiProviderCallResult, AiProviderDynamicToolExecution,
    AiProviderSessionDeferralReason, AiReadOnlyAgentCoordinator, AiReadOnlyAgentCoordinatorLimits,
    AiReadOnlyAgentTurnPlan, AiReadOnlyAgentTurnPlanner, AiResolvedRuleSet, AiRuleRunUsage,
    AiRunCancellation, AiRunCompletion, AiRunLease, AiRunState, AiScope, AiSourceTrust,
    AiToolResultEgressRoute, DataClassification, ModelContinuation, ModelConversationMessage,
    ModelConversationToolCall, ModelInputBlock,
};
#[cfg(feature = "provider-codex-app-server")]
use fixtures::canonical_dynamic_plan;
use fixtures::{
    ChangingRuleResolver, TestRuleResolver, adopted_read_only_checkpoint, coordinator, limits,
    limits_with_provider_turns, principal_reference, retained_claim, retained_descriptor,
    test_manifest, test_route, test_rules, test_scope,
};
#[cfg(feature = "provider-codex-app-server")]
use planners::CanonicalDynamicPlanner;
use planners::{
    AdoptionOnlyPlanner, InvalidContinuationPlanner, TestChatPlanner, TestDynamicPlanner,
    TestPlanner, TestRetainedChatPlanner,
};
#[cfg(feature = "provider-codex-app-server")]
use providers::CanonicalDynamicProviderExecutor;
use providers::{
    CheckpointClearedProvider, DeferringRetainedProviderExecutor, GatedTestProviderExecutor,
    InterruptSessionService, PendingRetainedProviderExecutor, RetainedTestProviderExecutor,
    TestProviderExecutor, TestProviderSessionService,
};
use services::{
    CancellingOutputWriter, ChatForbiddenBoundaries, RejectProviderCheckpoint,
    TestCheckpointAdopter, TestCheckpointWriter, TestOutputWriter, TestRunControl,
    TestToolExecutor,
};

#[test]
fn chat_turn_factory_accepts_only_exact_initial_tool_free_plans() {
    let lease = AiRunLease::test_running(principal_reference());
    let scope = test_scope();
    let plan = AiReadOnlyAgentTurnPlan::new_chat(
        AiProviderCallPlan::test_chat_plan(&lease, scope.clone()),
        test_rules(scope.clone()),
        false,
    )
    .expect("an exact initial tool-free plan should validate");
    let (_, _, _, mode, _, _, _, _) = plan.into_parts();
    assert!(matches!(mode, AiReadOnlyAgentTurnMode::ChatOnly));

    assert!(matches!(
        AiReadOnlyAgentTurnPlan::new_chat(
            AiProviderCallPlan::test_plan(&lease, scope.clone(), false),
            test_rules(scope.clone()),
            false,
        ),
        Err(AiError::InvalidInput(_))
    ));
    assert!(matches!(
        AiReadOnlyAgentTurnPlan::new_chat(
            AiProviderCallPlan::test_builtin_plan(&lease, scope.clone()),
            test_rules(scope.clone()),
            false,
        ),
        Err(AiError::InvalidInput(_))
    ));
    assert!(matches!(
        AiReadOnlyAgentTurnPlan::new_chat(
            AiProviderCallPlan::test_chat_continuation_plan(&lease, scope.clone()),
            test_rules(scope.clone()),
            false,
        ),
        Err(AiError::InvalidInput(_))
    ));
    assert!(matches!(
        AiReadOnlyAgentTurnPlan::new_chat(
            AiProviderCallPlan::test_chat_plan(&lease, scope),
            test_rules(AiScope::new("test", "different-scope")),
            false,
        ),
        Err(AiError::InvalidInput(_))
    ));
}

#[test]
fn retained_dynamic_tool_factory_accepts_validated_provider_builtins() {
    let lease = AiRunLease::test_running(principal_reference());
    let scope = test_scope();
    let provider_call = AiProviderCallPlan::test_dynamic_builtin_plan(&lease, scope.clone());

    let plan = AiReadOnlyAgentTurnPlan::new_experimental_dynamic_tools(
        provider_call,
        test_route(),
        test_rules(scope),
        false,
    )
    .expect("a validated hosted built-in may coexist with retained dynamic tools");
    let (_, _, _, mode, _, _, _, _) = plan.into_parts();
    assert!(matches!(
        mode,
        AiReadOnlyAgentTurnMode::ExperimentalDynamicTools(_)
    ));
}

struct BudgetDeniedChatPlanner;

#[async_trait]
impl AiReadOnlyAgentTurnPlanner for BudgetDeniedChatPlanner {
    async fn initial_plan(&self, _: &AiRunLease) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        Err(AiError::BudgetDenied)
    }

    async fn continuation_plan(
        &self,
        _: &AiRunLease,
        _: u32,
        _: AiAgentContinuation,
    ) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        Err(AiError::BudgetDenied)
    }
}

#[tokio::test]
async fn initial_planner_error_records_its_variant_and_admits_retry() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::new()),
        delay: None,
    });
    let forbidden = Arc::new(ChatForbiddenBoundaries::default());
    let coordinator = AiReadOnlyAgentCoordinator::new(
        run.clone(),
        provider.clone(),
        forbidden.clone(),
        Arc::new(TestOutputWriter),
        forbidden.clone(),
        Arc::new(TestCheckpointWriter),
        Arc::new(TestRuleResolver),
        Arc::new(BudgetDeniedChatPlanner),
        limits(50),
    );

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("a planner refusal is a clean terminal failure");

    assert!(matches!(
        outcome,
        Failed {
            provider_turns: 0,
            total_tool_calls: 0,
        }
    ));
    let code = "initial_plan_failed:budget_denied";
    assert_eq!(run.final_codes(), vec![code.to_owned()]);
    assert_eq!(provider.remaining_responses(), 0);
    assert_eq!(
        crate::classify_run_retry(
            crate::AiRunRetryEvidence {
                terminal: crate::AiRunTerminalEvent::Failed,
                produced_assistant_output: false,
                provider_dispatch_possible: false,
                consequential_tool_dispatch_possible: false,
            },
            Some(code),
        ),
        crate::AiRunRetryAdmission::Allowed
    );
}

#[tokio::test]
async fn pre_transport_budget_denial_fails_cleanly_instead_of_requiring_recovery() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Err(AiError::PreTransportBudgetDenied)])),
        delay: None,
    });
    let planner = Arc::new(TestChatPlanner {
        scope: test_scope(),
        continuation_count: AtomicUsize::new(0),
    });
    let forbidden = Arc::new(ChatForbiddenBoundaries::default());
    let coordinator = AiReadOnlyAgentCoordinator::new(
        run.clone(),
        provider.clone(),
        forbidden.clone(),
        Arc::new(TestOutputWriter),
        forbidden.clone(),
        Arc::new(TestCheckpointWriter),
        Arc::new(TestRuleResolver),
        planner,
        limits(50),
    );

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("a budget denial is a clean terminal failure");

    assert!(matches!(
        outcome,
        Failed {
            provider_turns: 0,
            total_tool_calls: 0,
        }
    ));
    assert_eq!(run.final_states(), vec![AiRunState::Failed]);
    assert_eq!(run.final_codes(), vec!["provider_budget_denied".to_owned()]);
    assert!(run.scheduled_retry_codes().is_empty());
    assert_eq!(provider.remaining_responses(), 0);
    assert_eq!(forbidden.tool_calls.load(Ordering::SeqCst), 0);
    assert_eq!(forbidden.provider_checkpoints.load(Ordering::SeqCst), 0);
    // A certain pre-transport refusal is safe to author again once
    // capacity exists, so the terminal-event failure record admits retry.
    assert_eq!(
        crate::classify_run_retry(
            crate::AiRunRetryEvidence {
                terminal: crate::AiRunTerminalEvent::Failed,
                produced_assistant_output: false,
                provider_dispatch_possible: false,
                consequential_tool_dispatch_possible: false,
            },
            Some("provider_budget_denied"),
        ),
        crate::AiRunRetryAdmission::Allowed
    );
}

#[tokio::test]
async fn pre_transport_provider_rejection_fails_cleanly_and_is_retryable() {
    for error in [
        AiError::PreTransportProviderFailed,
        AiError::PreTransportToolSourceUnavailable,
    ] {
        let lease = AiRunLease::test_running(principal_reference());
        let run = Arc::new(TestRunControl::new());
        let provider = Arc::new(TestProviderExecutor {
            responses: Mutex::new(VecDeque::from([Err(error)])),
            delay: None,
        });
        let planner = Arc::new(TestChatPlanner {
            scope: test_scope(),
            continuation_count: AtomicUsize::new(0),
        });
        let forbidden = Arc::new(ChatForbiddenBoundaries::default());
        let coordinator = AiReadOnlyAgentCoordinator::new(
            run.clone(),
            provider.clone(),
            forbidden.clone(),
            Arc::new(TestOutputWriter),
            forbidden.clone(),
            Arc::new(TestCheckpointWriter),
            Arc::new(TestRuleResolver),
            planner,
            limits(50),
        );

        let outcome = coordinator
            .execute_claimed(&lease)
            .await
            .expect("a proven pre-transport rejection is a clean terminal failure");

        assert_eq!(
            outcome,
            Failed {
                provider_turns: 0,
                total_tool_calls: 0,
            }
        );
        assert_eq!(run.final_states(), vec![AiRunState::Failed]);
        assert_eq!(
            run.final_codes(),
            vec!["provider_pre_transport_failed".to_owned()]
        );
        assert!(run.scheduled_retry_codes().is_empty());
        assert_eq!(provider.remaining_responses(), 0);
        assert_eq!(forbidden.tool_calls.load(Ordering::SeqCst), 0);
        assert_eq!(forbidden.provider_checkpoints.load(Ordering::SeqCst), 0);
        assert_eq!(
            crate::classify_run_retry(
                crate::AiRunRetryEvidence {
                    terminal: crate::AiRunTerminalEvent::Failed,
                    produced_assistant_output: false,
                    provider_dispatch_possible: false,
                    consequential_tool_dispatch_possible: false,
                },
                Some("provider_pre_transport_failed"),
            ),
            crate::AiRunRetryAdmission::Allowed
        );
    }
}

#[tokio::test]
async fn metered_stateless_native_item_refusal_is_failed_and_retryable() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Err(AiError::StatelessNativeItemRejected)])),
        delay: None,
    });
    let planner = Arc::new(TestChatPlanner {
        scope: test_scope(),
        continuation_count: AtomicUsize::new(0),
    });
    let forbidden = Arc::new(ChatForbiddenBoundaries::default());
    let coordinator = AiReadOnlyAgentCoordinator::new(
        run.clone(),
        provider.clone(),
        forbidden.clone(),
        Arc::new(TestOutputWriter),
        forbidden.clone(),
        Arc::new(TestCheckpointWriter),
        Arc::new(TestRuleResolver),
        planner,
        limits(50),
    );

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("a proof-bearing native-item refusal should fail cleanly");

    assert_eq!(
        outcome,
        Failed {
            provider_turns: 0,
            total_tool_calls: 0,
        }
    );
    assert_eq!(run.final_states(), vec![AiRunState::Failed]);
    assert_eq!(
        run.final_codes(),
        vec!["provider_native_item_rejected".to_owned()]
    );
    assert_eq!(provider.remaining_responses(), 0);
    assert_eq!(forbidden.tool_calls.load(Ordering::SeqCst), 0);
    assert_eq!(forbidden.provider_checkpoints.load(Ordering::SeqCst), 0);
    assert_eq!(
        crate::classify_run_retry(
            crate::AiRunRetryEvidence {
                terminal: crate::AiRunTerminalEvent::Failed,
                produced_assistant_output: false,
                provider_dispatch_possible: false,
                consequential_tool_dispatch_possible: false,
            },
            Some("provider_native_item_rejected"),
        ),
        crate::AiRunRetryAdmission::Allowed
    );
}

#[tokio::test]
async fn generic_budget_denial_cannot_claim_pre_transport_certainty() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Err(AiError::BudgetDenied)])),
        delay: None,
    });
    let planner = Arc::new(TestChatPlanner {
        scope: test_scope(),
        continuation_count: AtomicUsize::new(0),
    });
    let forbidden = Arc::new(ChatForbiddenBoundaries::default());
    let coordinator = AiReadOnlyAgentCoordinator::new(
        run.clone(),
        provider,
        forbidden.clone(),
        Arc::new(TestOutputWriter),
        forbidden.clone(),
        Arc::new(TestCheckpointWriter),
        Arc::new(TestRuleResolver),
        planner,
        limits(50),
    );

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("a generic denial must preserve possible transport uncertainty");

    assert!(matches!(
        outcome,
        RecoveryRequired {
            phase: AiAgentRecoveryPhase::ProviderTurn,
            provider_turns: 0,
            total_tool_calls: 0,
        }
    ));
    assert_eq!(run.final_states(), vec![AiRunState::RecoveryRequired]);
    assert_eq!(
        run.final_codes(),
        vec!["provider_turn_uncertain".to_owned()]
    );
}
