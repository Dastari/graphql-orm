//! Checkpoint adoption, consumption, and durable-wait admission.

use super::*;

#[tokio::test]
async fn adopted_tool_batch_is_consumed_before_the_next_provider_call() {
    let base_lease = AiRunLease::test_running(principal_reference());
    let mut old_guard = AiAgentLoopGuard::new(
        &base_lease,
        AiAgentLoopLimits::new(4, 8).expect("test limits should validate"),
    );
    let old_result = AiProviderCallResult::test_result(
        &base_lease,
        None,
        "adopted-response",
        vec![("adopted-call", "test.read", json!({}))],
    );
    assert!(matches!(
        old_guard
            .observe_provider_turn(&old_result)
            .expect("old provider turn should bind"),
        AiAgentLoopTurn::ToolCalls { .. }
    ));
    let persisted = AiPersistedApplicationToolCall::test_completed(
        base_lease.clone(),
        "adopted-call",
        "test.read",
        Some(json!({"record": "safe"})),
        Some(test_manifest(&base_lease, AiEgressCapability::ToolResult)),
    );
    old_guard
        .observe_tool_result(&persisted)
        .expect("old tool result should bind");
    let continuation = old_guard
        .continuation()
        .expect("old complete batch should continue");
    let checkpoint_id = Uuid::new_v4();
    let claimed = base_lease.test_with_checkpoint(checkpoint_id);
    let adopter = Arc::new(TestCheckpointAdopter {
        adopted: {
            let resolution = AiAgentRuleResolution::new(
                test_rules(test_scope()),
                time::OffsetDateTime::now_utc(),
            )
            .expect("test rules should resolve");
            let rule_usage = AiRuleRunUsage::default()
                .accept_provider_with_web_searches(old_result.usage(), 0, &resolution)
                .and_then(|usage| usage.accept_tool_calls(1, &resolution))
                .expect("adopted usage should fit test rules");
            Mutex::new(Some(AiAdoptedReadOnlyToolBatch::new(
                checkpoint_id,
                old_guard.provider_turns(),
                old_guard.total_tool_calls(),
                test_scope(),
                continuation,
                resolution.rules().fingerprint().to_owned(),
                rule_usage,
            )))
        },
        consumed: AtomicBool::new(false),
    });
    let planner = Arc::new(AdoptionOnlyPlanner {
        scope: test_scope(),
        route: test_route(),
        continuation_count: AtomicUsize::new(0),
    });
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(CheckpointClearedProvider {
        response: Mutex::new(Some(AiProviderCallResult::test_result(
            &claimed,
            Some("adopted-response".to_owned()),
            "final-response",
            Vec::new(),
        ))),
    });
    let coordinator = AiReadOnlyAgentCoordinator::new(
        run.clone(),
        provider,
        Arc::new(TestToolExecutor {
            expose_result: true,
        }),
        Arc::new(TestOutputWriter),
        Arc::new(TestCheckpointWriter),
        adopter.clone(),
        Arc::new(TestRuleResolver),
        planner.clone(),
        limits(50),
    );

    let outcome = coordinator
        .execute_claimed(&claimed)
        .await
        .expect("adopted continuation should complete");

    assert!(matches!(
        outcome,
        Completed {
            provider_turns: 2,
            total_tool_calls: 1,
            ..
        }
    ));
    assert!(adopter.consumed.load(Ordering::SeqCst));
    assert_eq!(planner.continuation_count.load(Ordering::SeqCst), 1);
    assert_eq!(run.final_states(), vec![AiRunState::Completed]);
}

/// An adopter whose final durable-wait admission refuses `test-call`
/// once `refuse` is set, by the change a post-consumption await made.
struct GatedCheckpointAdopter {
    inner: TestCheckpointAdopter,
    refuse: Arc<AtomicBool>,
    refuse_on_consume: bool,
    refusal: crate::AiSubscriptionResultRefusal,
    admissions: AtomicUsize,
}

#[async_trait]
impl AiAgentCheckpointAdopter for GatedCheckpointAdopter {
    async fn adopt_tool_batch(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedReadOnlyToolBatch>, AiError> {
        self.inner.adopt_tool_batch(lease).await
    }

    async fn consume_before_provider(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<AiRunLease, AiError> {
        let consumed = self
            .inner
            .consume_before_provider(lease, checkpoint_id)
            .await;
        if self.refuse_on_consume {
            self.refuse.store(true, Ordering::SeqCst);
        }
        consumed
    }

    async fn admit_subscription_results(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Vec<crate::AiWithheldSubscriptionResult>, AiError> {
        self.admissions.fetch_add(1, Ordering::SeqCst);
        Ok(if self.refuse.load(Ordering::SeqCst) {
            vec![crate::AiWithheldSubscriptionResult::new(
                "test-call",
                self.refusal,
            )]
        } else {
            Vec::new()
        })
    }

    async fn subscription_adoption_egress_denied_closed(
        &self,
        lease: &AiRunLease,
    ) -> Result<bool, AiError> {
        self.inner
            .subscription_adoption_egress_denied_closed(lease)
            .await
    }
}

/// Rules that resolve as the test rules and set `refuse` while they
/// resolve: a change committed during the post-consumption rule await.
struct RefusingRuleResolver(Arc<AtomicBool>);

#[async_trait]
impl AiAgentRuleResolver for RefusingRuleResolver {
    async fn resolve_rules(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
    ) -> Result<AiAgentRuleResolution, AiError> {
        self.0.store(true, Ordering::SeqCst);
        TestRuleResolver.resolve_rules(lease, scope).await
    }
}

/// The final durable-wait admission runs after consumption and the
/// post-consumption awaits, immediately before provider dispatch: a
/// change committed during consumption or rule resolution refuses the
/// delivery with its code and nothing reaches the provider.
#[tokio::test]
async fn a_change_after_consumption_refuses_the_resumed_delivery() {
    for (during_consumption, refusal) in [
        (true, crate::AiSubscriptionResultRefusal::AuthorityRevoked),
        (false, crate::AiSubscriptionResultRefusal::CapabilityStale),
    ] {
        let base_lease = AiRunLease::test_running(principal_reference());
        let checkpoint_id = Uuid::new_v4();
        let claimed = base_lease.test_with_checkpoint(checkpoint_id);
        let refuse = Arc::new(AtomicBool::new(false));
        let adopter = Arc::new(GatedCheckpointAdopter {
            inner: TestCheckpointAdopter {
                adopted: Mutex::new(Some(adopted_read_only_checkpoint(
                    &base_lease,
                    checkpoint_id,
                ))),
                consumed: AtomicBool::new(false),
            },
            refuse: refuse.clone(),
            refuse_on_consume: during_consumption,
            refusal,
            admissions: AtomicUsize::new(0),
        });
        let rules: Arc<dyn AiAgentRuleResolver> = if during_consumption {
            Arc::new(TestRuleResolver)
        } else {
            Arc::new(RefusingRuleResolver(refuse.clone()))
        };
        let run = Arc::new(TestRunControl::new());
        let provider = Arc::new(CheckpointClearedProvider {
            response: Mutex::new(Some(AiProviderCallResult::test_result(
                &claimed,
                Some("adopted-response".to_owned()),
                "must-not-run",
                Vec::new(),
            ))),
        });
        let coordinator = AiReadOnlyAgentCoordinator::new(
            run.clone(),
            provider.clone(),
            Arc::new(TestToolExecutor {
                expose_result: true,
            }),
            Arc::new(TestOutputWriter),
            Arc::new(TestCheckpointWriter),
            adopter.clone(),
            rules,
            Arc::new(AdoptionOnlyPlanner {
                scope: test_scope(),
                route: test_route(),
                continuation_count: AtomicUsize::new(0),
            }),
            limits(50),
        );
        let outcome = coordinator
            .execute_claimed(&claimed)
            .await
            .expect("a refused delivery closes the run");
        assert!(matches!(outcome, Failed { .. }), "{outcome:?}");
        assert!(adopter.inner.consumed.load(Ordering::SeqCst));
        assert_eq!(adopter.admissions.load(Ordering::SeqCst), 1);
        assert_eq!(run.final_states(), vec![AiRunState::Failed]);
        assert_eq!(run.final_codes(), vec![refusal.code().to_owned()]);
        assert!(
            provider.response.lock().expect("provider lock").is_some(),
            "nothing reached the provider"
        );
    }
}

/// A withheld result in stateless replay history is replaced with the
/// fixed marker, never sent, and the loop guard follows the changed
/// history; one the turn would deliver now refuses the turn.
#[test]
fn stateless_replay_withholds_refused_subscription_results() {
    let lease = AiRunLease::test_running(principal_reference());
    let history = ModelContinuation::StatelessConversation {
        instructions: vec!["Test instructions.".to_owned()],
        messages: vec![
            ModelConversationMessage::User {
                content: vec![ModelInputBlock::Text {
                    text: "wait for the record".to_owned(),
                }],
            },
            ModelConversationMessage::Assistant {
                content: String::new(),
                tool_calls: vec![ModelConversationToolCall {
                    call_id: "replayed-call".to_owned(),
                    tool_id: "graphql.capabilities.execute".to_owned(),
                    provider_name: "graphql_capabilities_execute".to_owned(),
                    tool_fingerprint: "a".repeat(64),
                    arguments: json!({"loadedReference": "b".repeat(64)}),
                }],
            },
            ModelConversationMessage::Tool {
                call_id: "replayed-call".to_owned(),
                tool_id: "graphql.capabilities.execute".to_owned(),
                provider_name: "graphql_capabilities_execute".to_owned(),
                output: json!({"historicalToolContentWithheld": true, "event": {"secret": "payload"}}),
            },
        ],
    };
    let mut plan = AiProviderCallPlan::test_plan(&lease, test_scope(), true)
        .test_with_continuation(&lease, history);
    let before = plan
        .continuation_chain_reference()
        .expect("planned chain reference");
    let mut guard = AiAgentLoopGuard::resume_after_tool_batch(
        &lease,
        AiAgentLoopLimits::new(4, 8).unwrap(),
        1,
        1,
        &before,
    )
    .expect("guard");
    apply_subscription_admission(
        Ok(vec![crate::AiWithheldSubscriptionResult::new(
            "replayed-call",
            crate::AiSubscriptionResultRefusal::AuthorityRevoked,
        )]),
        &mut plan,
        &mut guard,
    )
    .expect("history is withheld, not refused");
    let Some(ModelContinuation::StatelessConversation { messages, .. }) = plan.test_continuation()
    else {
        panic!("stateless history stays");
    };
    let ModelConversationMessage::Tool { output, .. } = &messages[2] else {
        panic!("tool message stays");
    };
    assert_eq!(
        output,
        &crate::provider_calls::withheld_subscription_output(
            crate::AiSubscriptionResultRefusal::AuthorityRevoked,
            json!({"historicalToolContentWithheld": true, "event": {"secret": "payload"}})
                .to_string()
                .len(),
        )
        .expect("a marker no longer than the output fits")
    );
    assert!(!output.to_string().contains("payload"));
    let after = plan
        .continuation_chain_reference()
        .expect("rebound reference");
    assert_ne!(after, before);
    // The guard now expects the changed history and refuses the old one.
    assert!(
        guard
            .rebind_withheld_history(Some(&before), Some(after.clone()))
            .is_err()
    );
    assert!(
        guard
            .rebind_withheld_history(Some(&after), Some(after.clone()))
            .is_ok()
    );
    // Withholding again is idempotent.
    assert_eq!(
        plan.withhold_subscription_results(&[crate::AiWithheldSubscriptionResult::new(
            "replayed-call",
            crate::AiSubscriptionResultRefusal::AuthorityRevoked,
        )]),
        Ok(false)
    );
    // The result the turn delivers now (`test-call`) refuses the turn.
    assert_eq!(
        apply_subscription_admission(
            Ok(vec![crate::AiWithheldSubscriptionResult::new(
                "test-call",
                crate::AiSubscriptionResultRefusal::CapabilityStale,
            )]),
            &mut plan,
            &mut guard,
        ),
        Err("capability_stale")
    );
    // A failed admission fails closed.
    assert_eq!(
        apply_subscription_admission(Err(AiError::PersistenceFailed), &mut plan, &mut guard),
        Err("subscription_result_admission_failed")
    );
}

/// An adopter whose every adoption fails with one fixed error.
struct RefusingCheckpointAdopter {
    stale: bool,
}

#[async_trait]
impl AiAgentCheckpointAdopter for RefusingCheckpointAdopter {
    async fn admit_subscription_results(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Vec<crate::AiWithheldSubscriptionResult>, AiError> {
        Ok(Vec::new())
    }

    async fn subscription_adoption_egress_denied_closed(
        &self,
        _lease: &AiRunLease,
    ) -> Result<bool, AiError> {
        Ok(false)
    }

    async fn adopt_tool_batch(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedReadOnlyToolBatch>, AiError> {
        Err(if self.stale {
            AiError::InvalidInput(crate::AI_CAPABILITY_STALE.to_owned())
        } else {
            AiError::Conflict
        })
    }

    async fn consume_before_provider(
        &self,
        _lease: &AiRunLease,
        _checkpoint_id: Uuid,
    ) -> Result<AiRunLease, AiError> {
        Err(AiError::Conflict)
    }
}

/// A resumption whose capability became stale records `capability_stale`
/// as its durable recovery code; every other adoption failure keeps the
/// generic code.
#[tokio::test]
async fn a_stale_capability_at_adoption_records_capability_stale() {
    for (stale, expected) in [
        (true, "capability_stale"),
        (false, "checkpoint_adoption_failed"),
    ] {
        let base_lease = AiRunLease::test_running(principal_reference());
        let claimed = base_lease.test_with_checkpoint(Uuid::new_v4());
        let run = Arc::new(TestRunControl::new());
        let provider = Arc::new(CheckpointClearedProvider {
            response: Mutex::new(Some(AiProviderCallResult::test_result(
                &claimed,
                None,
                "must-not-run",
                Vec::new(),
            ))),
        });
        let coordinator = AiReadOnlyAgentCoordinator::new(
            run.clone(),
            provider.clone(),
            Arc::new(TestToolExecutor {
                expose_result: true,
            }),
            Arc::new(TestOutputWriter),
            Arc::new(TestCheckpointWriter),
            Arc::new(RefusingCheckpointAdopter { stale }),
            Arc::new(TestRuleResolver),
            Arc::new(AdoptionOnlyPlanner {
                scope: test_scope(),
                route: test_route(),
                continuation_count: AtomicUsize::new(0),
            }),
            limits(50),
        );
        let outcome = coordinator
            .execute_claimed(&claimed)
            .await
            .expect("a refused adoption closes the run");
        assert!(matches!(outcome, RecoveryRequired { .. }), "{outcome:?}");
        assert_eq!(run.final_states(), vec![AiRunState::RecoveryRequired]);
        assert_eq!(run.final_codes(), vec![expected.to_owned()]);
        assert!(
            provider.response.lock().expect("provider lock").is_some(),
            "nothing reached the provider"
        );
    }
}

#[tokio::test]
async fn exhausted_adopted_turn_limit_preserves_the_unconsumed_checkpoint() {
    let base_lease = AiRunLease::test_running(principal_reference());
    let checkpoint_id = Uuid::new_v4();
    let claimed = base_lease.test_with_checkpoint(checkpoint_id);
    let adopter = Arc::new(TestCheckpointAdopter {
        adopted: Mutex::new(Some(adopted_read_only_checkpoint(
            &base_lease,
            checkpoint_id,
        ))),
        consumed: AtomicBool::new(false),
    });
    let planner = Arc::new(AdoptionOnlyPlanner {
        scope: test_scope(),
        route: test_route(),
        continuation_count: AtomicUsize::new(0),
    });
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(CheckpointClearedProvider {
        response: Mutex::new(Some(AiProviderCallResult::test_result(
            &claimed,
            Some("adopted-response".to_owned()),
            "must-not-run",
            Vec::new(),
        ))),
    });
    let coordinator = AiReadOnlyAgentCoordinator::new(
        run.clone(),
        provider.clone(),
        Arc::new(TestToolExecutor {
            expose_result: true,
        }),
        Arc::new(TestOutputWriter),
        Arc::new(TestCheckpointWriter),
        adopter.clone(),
        Arc::new(TestRuleResolver),
        planner.clone(),
        limits_with_provider_turns(50, 1),
    );

    let outcome = coordinator
        .execute_claimed(&claimed)
        .await
        .expect("exhausted loop should close without consuming the checkpoint");

    assert_eq!(
        outcome,
        Failed {
            provider_turns: 1,
            total_tool_calls: 1,
        }
    );
    assert!(!adopter.consumed.load(Ordering::SeqCst));
    assert_eq!(planner.continuation_count.load(Ordering::SeqCst), 0);
    assert!(
        provider
            .response
            .lock()
            .expect("test response lock should not be poisoned")
            .is_some()
    );
    assert_eq!(run.final_states(), vec![AiRunState::Failed]);
}
