//! Continuation handle and chain budget tests.

use std::sync::atomic::Ordering;

use serde_json::json;
use uuid::Uuid;

use super::tests::{
    DiscoveryCacheFixture, EntityBrokerFixture, assert_input_error, first_page,
    generated_index_with_schema, more, two_root_entity_index,
};
use super::{
    AI_CAPABILITY_MAXIMUM_CONTINUATION_PAGES, AI_CAPABILITY_MAXIMUM_CONTINUATIONS,
    AI_CAPABILITY_OPERATION_INVALID, AI_CAPABILITY_SELECTION_STALE, AI_CAPABILITY_STALE,
    AiCapabilityExecution,
};
use crate::AiError;

#[tokio::test]
async fn continuation_replays_the_exact_query_with_a_server_held_cursor() {
    let fixture = EntityBrokerFixture::new();
    let (described, first) = first_page(&fixture, "GeneratedRecord").await;
    assert_eq!(first.continuation_cursor(), None);
    assert_eq!(first.page_number(), 1);
    // No further page, or no cursor, retains nothing.
    for page_info in [
        crate::AiGraphqlQueryPageInfo {
            has_next_page: false,
            end_cursor: Some("cursor-1".to_owned()),
        },
        crate::AiGraphqlQueryPageInfo {
            has_next_page: true,
            end_cursor: None,
        },
    ] {
        assert!(
            fixture
                .broker
                .record_continuation(&fixture.session, &first, &page_info)
                .is_none()
        );
    }
    assert_eq!(fixture.session.continuation_count(), 0);
    let continuation = fixture
        .broker
        .record_continuation(&fixture.session, &first, &more("cursor-1"))
        .expect("continuation");
    assert!(crate::valid_sha256(continuation.handle()));
    assert_eq!(continuation.expires_in_seconds(), 30);
    let model = continuation.to_model_value();
    assert!(!model.to_string().contains("cursor-1"), "{model}");

    let second = fixture
        .execute(json!({
            "loadedReference": described.loaded_reference(),
            "operation": "GeneratedRecord",
            "continuation": continuation.handle(),
        }))
        .await
        .expect("continued page");
    assert_eq!(second.continuation_cursor(), Some("cursor-1"));
    assert_eq!(second.page_number(), 2);
    assert_eq!(second.plan(), first.plan());
    assert_eq!(second.capability_id(), first.capability_id());
    assert_eq!(
        second.capability_fingerprint(),
        first.capability_fingerprint()
    );
    // The operation may be omitted: the handle names it.
    let omitted = fixture
        .execute(json!({
            "loadedReference": described.loaded_reference(),
            "continuation": continuation.handle(),
        }))
        .await
        .expect("continued page without operation");
    assert_eq!(omitted.plan(), first.plan());
    let third = fixture
        .broker
        .record_continuation(&fixture.session, &second, &more("cursor-2"))
        .expect("chained continuation");
    let third = fixture
        .execute(json!({
            "loadedReference": described.loaded_reference(),
            "continuation": third.handle(),
        }))
        .await
        .expect("third page");
    assert_eq!(third.page_number(), 3);
    assert_eq!(third.continuation_cursor(), Some("cursor-2"));
    assert_eq!(fixture.session.amplification().execute_calls, 4);
}

#[tokio::test]
async fn continuation_handles_are_bound_tamper_evident_and_closed() {
    let fixture = EntityBrokerFixture::new();
    let (described, first) = first_page(&fixture, "GeneratedRecord").await;
    let continuation = fixture
        .broker
        .record_continuation(&fixture.session, &first, &more("cursor-1"))
        .expect("continuation");
    let loaded = described.loaded_reference().to_owned();
    let continue_with = |arguments: serde_json::Value| fixture.execute(arguments);

    // An unknown or altered handle is a stale selection.
    let mut altered = continuation.handle().to_owned();
    let last = altered.pop().expect("handle");
    altered.push(if last == '0' { '1' } else { '0' });
    let error = continue_with(json!({"loadedReference": loaded, "continuation": altered}))
        .await
        .expect_err("altered handle");
    assert_input_error(&error, AI_CAPABILITY_SELECTION_STALE);
    let error = continue_with(json!({"loadedReference": loaded, "continuation": "not-a-handle"}))
        .await
        .expect_err("malformed handle");
    assert!(matches!(error, AiError::InvalidInput(_)), "{error:?}");

    // The retained query cannot be varied.
    for extra in [
        json!({"arguments": [{"name": "recordId", "value": "record-2"}]}),
        json!({"selections": ["recordId"]}),
        json!({"maximumItems": 5}),
        json!({"relationshipArguments": [{"path": "subject", "arguments": []}]}),
        json!({"relationshipMaximumItems": [{"path": "subject", "maximumItems": 1}]}),
    ] {
        let mut arguments =
            json!({"loadedReference": loaded, "continuation": continuation.handle()});
        for (key, value) in extra.as_object().expect("extra") {
            arguments[key] = value.clone();
        }
        let error = continue_with(arguments.clone())
            .await
            .expect_err("varied query");
        assert!(
            matches!(&error, AiError::InvalidInput(message) if message != AI_CAPABILITY_SELECTION_STALE),
            "{arguments}: {error:?}"
        );
    }
    let error = continue_with(json!({
        "loadedReference": loaded,
        "operation": "RecordBySubject",
        "continuation": continuation.handle(),
    }))
    .await
    .expect_err("other operation");
    assert_input_error(&error, AI_CAPABILITY_OPERATION_INVALID);

    // A handle belongs to the loaded reference that produced it: a new
    // description of the same capability cannot use it.
    let again = fixture.describe().await.expect("describe again");
    assert_ne!(again.loaded_reference(), loaded);
    let error = continue_with(json!({
        "loadedReference": again.loaded_reference(),
        "continuation": continuation.handle(),
    }))
    .await
    .expect_err("foreign loaded reference");
    assert_input_error(&error, AI_CAPABILITY_SELECTION_STALE);

    // Another session of the same principal and run holds nothing.
    let other_session = DiscoveryCacheFixture::session();
    let error = fixture
        .broker
        .authorize_broker_execution(
            &fixture.principal,
            &fixture.run,
            &other_session,
            &json!({"loadedReference": loaded, "continuation": continuation.handle()}),
        )
        .await
        .expect_err("other session");
    assert_input_error(&error, AI_CAPABILITY_SELECTION_STALE);

    // Another run attempt is refused by the loaded binding itself.
    let mut other_run = fixture.run.clone();
    other_run.attempt_id = Uuid::new_v4();
    let error = fixture
        .broker
        .authorize_broker_execution(
            &fixture.principal,
            &other_run,
            &fixture.session,
            &json!({"loadedReference": loaded, "continuation": continuation.handle()}),
        )
        .await
        .expect_err("other attempt");
    assert!(matches!(error, AiError::Forbidden), "{error:?}");
}

#[tokio::test]
async fn continued_pages_reapply_current_policy_and_expire_with_the_binding() {
    let fixture = EntityBrokerFixture::new();
    let (described, first) = first_page(&fixture, "GeneratedRecord").await;
    let continuation = fixture
        .broker
        .record_continuation(&fixture.session, &first, &more("cursor-1"))
        .expect("continuation");
    let arguments = json!({
        "loadedReference": described.loaded_reference(),
        "continuation": continuation.handle(),
    });

    // Revoking the root after the first page refuses the next one.
    fixture.deny("GeneratedRecord");
    let error = fixture
        .execute(arguments.clone())
        .await
        .expect_err("revoked");
    assert!(matches!(error, AiError::Forbidden), "{error:?}");
    fixture.authority.denied.write().expect("policy").clear();
    fixture
        .execute(arguments.clone())
        .await
        .expect("readmitted");

    // A changed policy fingerprint that admits the same view refreshes
    // the binding, and the page runs.
    *fixture
        .authority
        .policy_fingerprint
        .write()
        .expect("policy") = "current-policy-v2".to_owned();
    fixture
        .execute(arguments.clone())
        .await
        .expect("refreshed under the new policy fingerprint");
    *fixture
        .authority
        .policy_fingerprint
        .write()
        .expect("policy") = "current-policy-v1".to_owned();

    // A schema change is drift too.
    *fixture.index.0.write().expect("index") = generated_index_with_schema(
        "generated-read-application",
        "generated-read",
        "target-policy-v1",
        Some("addedField"),
        true,
    );
    let error = fixture
        .execute(arguments.clone())
        .await
        .expect_err("schema drift");
    assert_input_error(&error, AI_CAPABILITY_STALE);
    *fixture.index.0.write().expect("index") = two_root_entity_index("target-policy-v1");
    fixture
        .execute(arguments.clone())
        .await
        .expect("index restored");

    // The handle lives no longer than its loaded binding, and an
    // expired binding records no new handle.
    // The exact expiry instant is already expired, as at issuance.
    fixture.clock.advance_seconds(30);
    let error = fixture.execute(arguments).await.expect_err("expired");
    assert_input_error(&error, AI_CAPABILITY_SELECTION_STALE);
    assert!(
        fixture
            .broker
            .record_continuation(&fixture.session, &first, &more("cursor-9"))
            .is_none()
    );
}

#[tokio::test]
async fn continuation_state_is_bounded_in_count_pages_and_size() {
    let fixture = EntityBrokerFixture::new();
    let (described, first) = first_page(&fixture, "GeneratedRecord").await;
    let oldest = fixture
        .broker
        .record_continuation(&fixture.session, &first, &more("cursor-0"))
        .expect("continuation");
    for page in 1..=AI_CAPABILITY_MAXIMUM_CONTINUATIONS {
        fixture
            .broker
            .record_continuation(&fixture.session, &first, &more(&format!("cursor-{page}")))
            .expect("continuation");
    }
    assert_eq!(
        fixture.session.continuation_count(),
        AI_CAPABILITY_MAXIMUM_CONTINUATIONS
    );
    let error = fixture
        .execute(json!({
            "loadedReference": described.loaded_reference(),
            "continuation": oldest.handle(),
        }))
        .await
        .expect_err("evicted");
    assert_input_error(&error, AI_CAPABILITY_SELECTION_STALE);

    // An oversized cursor ends the chain.
    let oversized = "c".repeat(crate::AI_GRAPHQL_QUERY_MAXIMUM_CURSOR_BYTES + 1);
    assert!(
        fixture
            .broker
            .record_continuation(&fixture.session, &first, &more(&oversized))
            .is_none()
    );

    // The chain stops at its page bound.
    let mut execution = first;
    while let Some(next) =
        fixture
            .broker
            .record_continuation(&fixture.session, &execution, &more("cursor"))
    {
        execution = fixture
            .execute(json!({
                "loadedReference": described.loaded_reference(),
                "continuation": next.handle(),
            }))
            .await
            .expect("continued page");
    }
    assert_eq!(
        execution.page_number(),
        AI_CAPABILITY_MAXIMUM_CONTINUATION_PAGES
    );
}

#[tokio::test]
async fn every_handle_of_a_chain_draws_on_one_execution_budget() {
    let fixture = EntityBrokerFixture::new();
    let (described, first) = first_page(&fixture, "GeneratedRecord").await;
    let continuation = fixture
        .broker
        .record_continuation(&fixture.session, &first, &more("cursor-1"))
        .expect("continuation");
    let arguments = json!({
        "loadedReference": described.loaded_reference(),
        "continuation": continuation.handle(),
    });
    // Reusing one handle spends the chain's budget, which counts the
    // first page too.
    let mut redeemed = 0;
    let mut last = None;
    while let Ok(execution) = fixture.execute(arguments.clone()).await {
        redeemed += 1;
        last = Some(execution);
    }
    assert_eq!(redeemed, AI_CAPABILITY_MAXIMUM_CONTINUATION_PAGES - 1);
    let error = fixture.execute(arguments).await.expect_err("spent");
    assert_input_error(&error, AI_CAPABILITY_SELECTION_STALE);
    // A spent chain issues no new handle, from any of its pages.
    assert!(
        fixture
            .broker
            .record_continuation(&fixture.session, &last.expect("page"), &more("cursor-2"))
            .is_none()
    );
    // A new first page starts a new chain.
    let (_, fresh) = first_page(&fixture, "GeneratedRecord").await;
    assert!(
        fixture
            .broker
            .record_continuation(&fixture.session, &fresh, &more("cursor-3"))
            .is_some()
    );
}

#[tokio::test]
async fn debug_output_never_carries_a_server_held_cursor() {
    let fixture = EntityBrokerFixture::new();
    let (described, first) = first_page(&fixture, "GeneratedRecord").await;
    let cursor = "server-held-cursor-7f3a";
    let continuation = fixture
        .broker
        .record_continuation(&fixture.session, &first, &more(cursor))
        .expect("continuation");
    let continued = fixture
        .execute(json!({
            "loadedReference": described.loaded_reference(),
            "continuation": continuation.handle(),
        }))
        .await
        .expect("continued page");
    assert_eq!(continued.continuation_cursor(), Some(cursor));
    for debug in [
        format!("{:?}", fixture.session),
        format!("{continued:?}"),
        format!("{:?}", more(cursor)),
    ] {
        assert!(!debug.contains(cursor), "{debug}");
    }
    assert!(format!("{continued:?}").contains("redacted"));
}

#[tokio::test]
async fn executor_admission_refuses_an_evicted_or_expired_page_and_returns_its_budget() {
    let fixture = EntityBrokerFixture::new();
    let (described, first) = first_page(&fixture, "GeneratedRecord").await;
    // A first page is always admitted.
    assert!(fixture
        .broker
        .continuation_admission(&fixture.session, &first)());
    let continuation = fixture
        .broker
        .record_continuation(&fixture.session, &first, &more("cursor-1"))
        .expect("continuation");
    let arguments = json!({
        "loadedReference": described.loaded_reference(),
        "continuation": continuation.handle(),
    });
    let admitted = fixture
        .execute(arguments.clone())
        .await
        .expect("authorized");
    assert!(fixture
        .broker
        .continuation_admission(&fixture.session, &admitted)(
    ));
    assert!(!admitted.continuation_refused());

    // Evicted after authorization: refused at admission, once.
    let evicting = fixture
        .execute(arguments.clone())
        .await
        .expect("authorized");
    let chain_used = |execution: &AiCapabilityExecution| {
        execution
            .chain
            .as_ref()
            .expect("chain")
            .0
            .load(Ordering::SeqCst)
    };
    let before = chain_used(&evicting);
    for page in 0..AI_CAPABILITY_MAXIMUM_CONTINUATIONS {
        fixture
            .broker
            .record_continuation(&fixture.session, &first, &more(&format!("evict-{page}")))
            .expect("continuation");
    }
    let admission = fixture
        .broker
        .continuation_admission(&fixture.session, &evicting);
    assert!(!admission());
    assert!(!admission());
    assert!(evicting.continuation_refused());
    // The refused execution's reservation was returned, exactly once.
    assert_eq!(chain_used(&evicting), before - 1);

    // Expired after authorization: refused at admission too.
    let (described, first) = first_page(&fixture, "GeneratedRecord").await;
    let continuation = fixture
        .broker
        .record_continuation(&fixture.session, &first, &more("cursor-2"))
        .expect("continuation");
    let expiring = fixture
        .execute(json!({
            "loadedReference": described.loaded_reference(),
            "continuation": continuation.handle(),
        }))
        .await
        .expect("authorized");
    fixture.clock.advance_seconds(30);
    assert!(!fixture
        .broker
        .continuation_admission(&fixture.session, &expiring)(
    ));
    assert!(expiring.continuation_refused());
}

#[tokio::test]
async fn recording_one_first_page_twice_shares_one_chain_budget() {
    let fixture = EntityBrokerFixture::new();
    let (described, first) = first_page(&fixture, "GeneratedRecord").await;
    let handles = (0..2)
        .map(|page| {
            fixture
                .broker
                .record_continuation(&fixture.session, &first, &more(&format!("cursor-{page}")))
                .expect("continuation")
        })
        .collect::<Vec<_>>();
    let mut redeemed = 0;
    'redeem: loop {
        for handle in &handles {
            let execute = json!({
                "loadedReference": described.loaded_reference(),
                "continuation": handle.handle(),
            });
            if fixture.execute(execute).await.is_err() {
                break 'redeem;
            }
            redeemed += 1;
        }
    }
    assert_eq!(redeemed, AI_CAPABILITY_MAXIMUM_CONTINUATION_PAGES - 1);
}
