//! Stream retention, live polling and usage settlement.

use super::*;

#[tokio::test]
async fn claim_heartbeat_wait_keeps_inline_turn_polled_and_holds_the_fence() {
    let fixture = fixture(Vec::new()).await;
    let lease = Arc::new(Mutex::new(fixture.lease.clone()));
    let inline_lease = lease.clone();
    let turn = async move {
        let guard = inline_lease.lock().await;
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        drop(guard);
        std::future::pending::<()>().await;
    };
    tokio::pin!(turn);
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::select! {
            () = &mut turn => panic!("provider must still be active at renewal"),
            guard = lease_after_delay(&lease, std::time::Duration::from_millis(1)) => {
                assert_eq!(guard.run_id(), fixture.lease.run_id());
                assert!(lease.try_lock().is_err(), "renewal must retain the fence");
            }
        }
    })
    .await
    .expect("claim heartbeat must keep polling the inline lease owner");
    assert!(lease.try_lock().is_ok());
}

#[tokio::test]
async fn live_flush_keeps_inline_lease_owner_polled_and_drops_waiter_on_completion() {
    let fixture = fixture(Vec::new()).await;
    let lease = Arc::new(Mutex::new(fixture.lease.clone()));
    let inline_lease = lease.clone();
    let mut stream: crate::ProviderEventStream = Box::pin(async_stream::stream! {
        let guard = inline_lease.lock().await;
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        drop(guard);
        yield Ok(ProviderEvent::ResponseCompleted { response_id: None });
    });
    let poll = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            match next_live_provider_event(&mut stream, &lease, std::time::Duration::from_millis(1))
                .await
            {
                LiveProviderPoll::Event(event) => break event,
                LiveProviderPoll::Flush(_) => {}
            }
        }
    })
    .await
    .expect("flush timer must keep polling its inline lease owner");
    assert!(matches!(
        poll,
        Some(Ok(ProviderEvent::ResponseCompleted { .. }))
    ));
    assert!(
        lease.try_lock().is_ok(),
        "losing maintenance waiter must be dropped"
    );
    // Once the provider is idle, maintenance must still run normally.
    let mut pending: crate::ProviderEventStream = Box::pin(futures::stream::pending());
    assert!(matches!(
        next_live_provider_event(&mut pending, &lease, std::time::Duration::from_millis(1)).await,
        LiveProviderPoll::Flush(_)
    ));
}

#[tokio::test]
async fn completed_builtins_are_counted_but_requested_unused_tools_are_not() {
    let completed_fixture = fixture(vec![
        ProviderEvent::BuiltinToolStarted {
            call_id: "web-call-1".to_owned(),
            kind: "web_search".to_owned(),
        },
        ProviderEvent::BuiltinToolCompleted {
            call_id: "web-call-1".to_owned(),
            result: serde_json::json!({"status": "completed"}),
        },
        ProviderEvent::Usage {
            input_tokens: 3,
            output_tokens: 2,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("builtin-response".to_owned()),
        },
    ])
    .await;
    let completed_executor = AiProviderCallExecutor::new(
        completed_fixture.runtime.clone(),
        completed_fixture.budget_service.clone(),
        completed_fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
            .expect("test provider limits should validate")
            .with_maximum_builtin_tool_calls(2)
            .expect("test tool limit should validate"),
    );
    let completed = completed_executor
        .execute(
            &completed_fixture.lease,
            web_search_plan(&completed_fixture, 2),
        )
        .await
        .expect("exact completed built-in pair should settle");
    assert_eq!(completed.usage().tool_units, 1);
    assert_eq!(completed.builtin_usage().web_search_calls(), 1);
    assert_eq!(completed.builtin_usage().total_calls(), 1);
    assert_eq!(
        reservation_state(&completed_fixture.database).await,
        "committed"
    );

    let unused_fixture = fixture(vec![
        ProviderEvent::Usage {
            input_tokens: 3,
            output_tokens: 2,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("unused-builtin-response".to_owned()),
        },
    ])
    .await;
    let unused_executor = AiProviderCallExecutor::new(
        unused_fixture.runtime.clone(),
        unused_fixture.budget_service.clone(),
        unused_fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
            .expect("test provider limits should validate")
            .with_maximum_builtin_tool_calls(2)
            .expect("test tool limit should validate"),
    );
    let unused = unused_executor
        .execute(&unused_fixture.lease, web_search_plan(&unused_fixture, 2))
        .await
        .expect("unused advertised built-in should not create usage");
    assert_eq!(unused.usage().tool_units, 0);
    assert_eq!(unused.builtin_usage().web_search_calls(), 0);
    assert_eq!(unused.builtin_usage().total_calls(), 0);
    assert_eq!(
        reservation_state(&unused_fixture.database).await,
        "committed"
    );
}

#[tokio::test]
async fn malformed_builtin_completion_keeps_the_reservation_uncertain() {
    let fixture = fixture(vec![
        ProviderEvent::BuiltinToolCompleted {
            call_id: "never-started".to_owned(),
            result: serde_json::json!({"status": "completed"}),
        },
        ProviderEvent::Usage {
            input_tokens: 1,
            output_tokens: 1,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("malformed-builtin-response".to_owned()),
        },
    ])
    .await;
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
            .expect("test provider limits should validate")
            .with_maximum_builtin_tool_calls(2)
            .expect("test tool limit should validate"),
    );
    assert!(matches!(
        executor
            .execute(&fixture.lease, web_search_plan(&fixture, 2))
            .await,
        Err(AiError::ProviderFailed)
    ));
    assert_eq!(reservation_state(&fixture.database).await, "uncertain");
}

#[tokio::test]
async fn live_delta_persistence_failure_keeps_provider_usage_uncertain() {
    let fixture = fixture(vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("live-failure-response".to_owned()),
        },
        ProviderEvent::TextDelta {
            text: "must persist before delivery".to_owned(),
        },
        ProviderEvent::Usage {
            input_tokens: 3,
            output_tokens: 2,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("live-failure-response".to_owned()),
        },
    ])
    .await;
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
            .expect("test provider limits should validate"),
    )
    .with_live_delta_sink(
        Arc::new(RejectLiveSink),
        AiLiveDeltaCoalescerLimits::default(),
    );

    assert!(matches!(
        executor.execute(&fixture.lease, plan(&fixture)).await,
        Err(AiError::PersistenceFailed)
    ));
    assert_eq!(reservation_state(&fixture.database).await, "uncertain");
}

#[tokio::test]
async fn fragmented_text_retention_preserves_content_and_settles_usage() {
    let fragment = "🙂\n\"";
    let mut events = vec![ProviderEvent::ResponseStarted {
        response_id: Some("fragmented-response".to_owned()),
    }];
    events.extend((0..6_000).map(|_| ProviderEvent::TextDelta {
        text: fragment.to_owned(),
    }));
    events.extend([
        ProviderEvent::Usage {
            input_tokens: 3,
            output_tokens: 6_000,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("fragmented-response".to_owned()),
        },
    ]);
    let fixture = fixture(events).await;
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(4_096, 64 * 1_024, 8 * 1_024 * 1_024).unwrap(),
    );
    let result = executor
        .execute(&fixture.lease, plan(&fixture))
        .await
        .unwrap();
    let text: String = result
        .events()
        .iter()
        .filter_map(|event| match event {
            ProviderEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, fragment.repeat(6_000));
    assert!(result.events().len() < 10);
    assert_eq!(result.usage().output_tokens, 6_000);
    assert_eq!(fixture.mock.request_count(), 1);
    assert_eq!(reservation_state(&fixture.database).await, "committed");
}

#[test]
fn stream_retention_preserves_order_and_serialized_bounds() {
    let limits = AiProviderCallLimits::new(64, 128, 8_192).unwrap();
    let mut events = Vec::new();
    let mut last_bytes = 0;
    let fragment = "🙂\n\"";
    for _ in 0..100 {
        let event = ProviderEvent::TextDelta {
            text: fragment.into(),
        };
        let bytes = serde_json::to_vec(&event).unwrap().len();
        retain_provider_event(&mut events, &mut last_bytes, &event, bytes, limits).unwrap();
        assert_eq!(
            last_bytes,
            serde_json::to_vec(events.last().unwrap()).unwrap().len()
        );
    }
    assert!(events.len() > 1);
    assert!(
        events
            .iter()
            .all(|e| serde_json::to_vec(e).unwrap().len() <= 128)
    );
    let text: String = events
        .iter()
        .filter_map(|e| match e {
            ProviderEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, fragment.repeat(100));
    let boundary = events.len();
    for event in [
        ProviderEvent::ReasoningSummaryDelta {
            text: "summary".into(),
        },
        ProviderEvent::ReasoningSummaryDelta {
            text: " continuation".into(),
        },
        ProviderEvent::TextDelta {
            text: "after summary".into(),
        },
        ProviderEvent::ToolArgumentsDelta {
            call_id: "one".into(),
            delta: "{".into(),
        },
        ProviderEvent::ToolArgumentsDelta {
            call_id: "one".into(),
            delta: "}".into(),
        },
        ProviderEvent::ToolArgumentsDelta {
            call_id: "two".into(),
            delta: "{}".into(),
        },
    ] {
        let bytes = serde_json::to_vec(&event).unwrap().len();
        retain_provider_event(&mut events, &mut last_bytes, &event, bytes, limits).unwrap();
    }
    assert_eq!(
        &events[boundary..],
        &[
            ProviderEvent::ReasoningSummaryDelta {
                text: "summary continuation".into()
            },
            ProviderEvent::TextDelta {
                text: "after summary".into()
            },
            ProviderEvent::ToolArgumentsDelta {
                call_id: "one".into(),
                delta: "{}".into()
            },
            ProviderEvent::ToolArgumentsDelta {
                call_id: "two".into(),
                delta: "{}".into()
            },
        ]
    );
    let one_event = AiProviderCallLimits::new(1, 128, 128).unwrap();
    let event = ProviderEvent::ResponseCompleted { response_id: None };
    let bytes = serde_json::to_vec(&event).unwrap().len();
    assert!(retain_provider_event(&mut events, &mut last_bytes, &event, bytes, one_event).is_err());
    let event = ProviderEvent::TextDelta {
        text: "x".repeat(129),
    };
    let bytes = serde_json::to_vec(&event).unwrap().len();
    assert!(retain_provider_event(&mut Vec::new(), &mut 0, &event, bytes, limits).is_err());
}

#[tokio::test]
async fn stream_retention_still_enforces_cumulative_incoming_bytes() {
    let fixture = fixture(
        (0..100)
            .map(|_| ProviderEvent::TextDelta { text: "x".into() })
            .collect(),
    )
    .await;
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 128, 256).unwrap(),
    );
    assert!(matches!(
        executor.execute(&fixture.lease, plan(&fixture)).await,
        Err(AiError::ProviderFailed)
    ));
    assert_eq!(reservation_state(&fixture.database).await, "uncertain");
}

#[tokio::test]
async fn complete_provider_actual_usage_above_estimate_is_committed_in_full() {
    let fixture = fixture(vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("actual-over-estimate".into()),
        },
        ProviderEvent::Usage {
            input_tokens: 29390,
            output_tokens: 3000,
            cached_input_tokens: 17152,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("actual-over-estimate".into()),
        },
    ])
    .await;
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
    );
    let result = executor
        .execute(&fixture.lease, plan(&fixture))
        .await
        .unwrap();
    assert_eq!(result.usage().input_tokens, 29390);
    assert_eq!(result.usage().output_tokens, 3000);
    assert_eq!(result.cached_input_tokens(), 17152);
    assert_eq!(reservation_state(&fixture.database).await, "committed");
}

#[tokio::test]
async fn metered_incomplete_provider_turn_still_requires_uncertain_recovery() {
    let fixture = fixture(vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("metered-incomplete".into()),
        },
        ProviderEvent::Usage {
            input_tokens: 29390,
            output_tokens: 3000,
            cached_input_tokens: 17152,
        },
    ])
    .await;
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
    );
    assert!(matches!(
        executor.execute(&fixture.lease, plan(&fixture)).await,
        Err(AiError::ProviderFailed)
    ));
    assert_eq!(reservation_state(&fixture.database).await, "uncertain");
}

#[tokio::test]
async fn incomplete_provider_stream_leaves_budget_uncertain_for_recovery() {
    let fixture = fixture(vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("ambiguous-response".to_owned()),
        },
        ProviderEvent::TextDelta {
            text: "partial".to_owned(),
        },
    ])
    .await;
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
            .expect("test provider limits should validate"),
    );
    assert!(matches!(
        executor.execute(&fixture.lease, plan(&fixture)).await,
        Err(AiError::ProviderFailed)
    ));
    assert_eq!(fixture.mock.request_count(), 1);
    assert_eq!(reservation_state(&fixture.database).await, "uncertain");
}
