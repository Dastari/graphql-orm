//! Detached thread deletion and absence scan tests.

use serde_json::{Value, json};

use super::AiCodexAppServerInbound;
use super::constants::{
    ALL_THREAD_SOURCE_KINDS, MAXIMUM_THREAD_STATE_INDEX_PAGES, THREAD_STATE_INDEX_PAGE_SIZE,
};
use super::tests::{initialized_protocol_actor, thread_started_notification, turn};
use crate::ProviderError;

#[test]
fn detached_cleanup_deletes_exact_cursor_without_resuming_it_first() {
    let cursor = crate::AiProviderSessionCursor::new(
        "codex.app_server.thread.v2",
        "thread-retained-detached-cleanup",
    )
    .expect("retained cursor should validate");
    let mut cleanup_guard = initialized_protocol_actor();

    let delete = String::from_utf8(
        cleanup_guard
            .delete_thread(&cursor)
            .expect("detached cleanup should encode the exact cursor"),
    )
    .expect("frame should be UTF-8");
    assert!(delete.contains("\"method\":\"thread/delete\""));
    assert!(delete.contains("\"threadId\":\"thread-retained-detached-cleanup\""));

    cleanup_guard
        .accept(br#"{"id":2,"result":{}}"#)
        .expect("correlated detached delete response should prove completion");
    assert!(matches!(
        cleanup_guard.delete_thread(&cursor),
        Err(ProviderError::Rejected)
    ));

    let mut malformed_response = initialized_protocol_actor();
    malformed_response
        .delete_thread(&cursor)
        .expect("detached cleanup should encode the exact cursor");
    assert!(matches!(
        malformed_response.accept(br#"{"id":2,"result":{"deleted":true}}"#),
        Err(ProviderError::Rejected)
    ));

    let mut bound_to_another_thread = initialized_protocol_actor();
    bound_to_another_thread
        .start_fresh_thread(&turn())
        .expect("thread start should encode");
    bound_to_another_thread
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-other"}}}"#)
        .expect("thread response should bind");
    bound_to_another_thread
        .accept(&thread_started_notification("thread-other"))
        .expect("thread notification should bind");
    assert!(matches!(
        bound_to_another_thread.delete_thread(&cursor),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn detached_cleanup_never_interprets_invalid_request_as_absence() {
    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-absent")
            .unwrap();
    for message in [
        "no rollout found",
        "invalid request",
        "secret provider payload",
    ] {
        let mut actor = initialized_protocol_actor();
        actor.delete_thread(&cursor).unwrap();
        let frame = serde_json::to_vec(&json!({
            "id": 2, "error": {"code": -32600, "message": message},
        }))
        .unwrap();
        assert!(actor.accept(&frame).is_err());
        // The failed actor is discarded. A fresh actor must prove absence;
        // an arbitrary error in that scan must also remain fail-closed.
        let mut confirmation = initialized_protocol_actor();
        confirmation
            .begin_thread_absence_confirmation(&cursor)
            .unwrap();
        assert!(confirmation.accept(&frame).is_err());
    }
}

fn absence_scan_outcome(result: Value) -> Result<AiCodexAppServerInbound, ProviderError> {
    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-absent")
            .unwrap();
    let mut actor = initialized_protocol_actor();
    actor.begin_thread_absence_confirmation(&cursor).unwrap();
    actor.accept(&serde_json::to_vec(&json!({"id": 2, "result": result})).unwrap())
}

#[test]
fn absence_scan_admits_the_read_states_real_peers_send() {
    // Real 0.165.0 and 0.166.0 pages carry `readStates`, which the generated
    // schema omits. Refusing it made every absence scan fail on a real peer.
    let read_state = json!({
        "firstUnread": {"turnId": "turn-1", "type": "provider read-marker text"},
        "revision": "1",
    });
    for page in [
        json!({"backwardsCursor": null, "data": [], "nextCursor": null, "readStates": {}}),
        json!({
            "data": [{"id": "another-thread", "turns": []}],
            "nextCursor": null,
            "readStates": {"another-thread": read_state},
        }),
    ] {
        let inbound = absence_scan_outcome(page).expect("a real page should validate");
        assert!(matches!(
            inbound,
            AiCodexAppServerInbound::ThreadAbsenceScanContinue
        ));
        assert!(!format!("{inbound:?}").contains("read-marker"));
    }
}

#[test]
fn absence_scan_keeps_read_states_strict_and_never_proves_absence_from_them() {
    let entry = json!({"revision": "1"});
    let too_many = (0..=THREAD_STATE_INDEX_PAGE_SIZE)
        .map(|index| (format!("thread-{index}"), entry.clone()))
        .collect::<serde_json::Map<_, _>>();
    for read_states in [
        json!([]),
        json!("text"),
        json!(null),
        json!({"": entry}),
        json!({"thread\u{7}control": entry}),
        json!({"another-thread": "not an object"}),
        Value::Object(too_many),
    ] {
        assert!(
            absence_scan_outcome(
                json!({"data": [], "nextCursor": null, "readStates": read_states})
            )
            .is_err(),
            "{read_states} should be refused"
        );
    }
    assert!(
        absence_scan_outcome(json!({"data": [], "nextCursor": null, "other": {}})).is_err(),
        "unknown page keys stay refused"
    );
    // A read state naming the target means the peer still knows the thread.
    assert!(matches!(
        absence_scan_outcome(json!({
            "data": [],
            "nextCursor": null,
            "readStates": {"thread-retained-absent": entry},
        })),
        Ok(AiCodexAppServerInbound::ThreadAbsenceTargetPresent)
    ));
}

#[test]
fn detached_cleanup_confirms_absence_only_after_both_state_index_partitions() {
    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-absent")
            .expect("retained cursor should validate");
    let mut actor = initialized_protocol_actor();

    let first = serde_json::from_slice::<Value>(
        &actor
            .begin_thread_absence_confirmation(&cursor)
            .expect("absence scan should start"),
    )
    .expect("first scan frame should be JSON");
    assert_eq!(first["method"], "thread/list");
    assert_eq!(first["params"]["archived"], false);
    assert_eq!(first["params"]["limit"], THREAD_STATE_INDEX_PAGE_SIZE);
    assert_eq!(first["params"]["sortDirection"], "desc");
    assert_eq!(first["params"]["sortKey"], "created_at");
    assert_eq!(
        first["params"]["sourceKinds"],
        json!(ALL_THREAD_SOURCE_KINDS)
    );
    assert_eq!(first["params"]["useStateDbOnly"], true);
    assert!(first["params"].get("cursor").is_none());

    let first_page = serde_json::to_vec(&json!({
        "id": 2,
        "result": {
            "backwardsCursor": "previous-page",
            "data": [{
                "id": "another-thread",
                "preview": "provider content must be discarded",
                "turns": [],
            }],
            "nextCursor": "next-page",
        }
    }))
    .expect("page should encode");
    let inbound = actor
        .accept(&first_page)
        .expect("first page should validate");
    assert!(matches!(
        inbound,
        AiCodexAppServerInbound::ThreadAbsenceScanContinue
    ));
    assert!(!format!("{inbound:?}").contains("provider content"));

    let second = serde_json::from_slice::<Value>(
        &actor
            .continue_thread_absence_confirmation()
            .expect("next active page should encode"),
    )
    .expect("second scan frame should be JSON");
    assert_eq!(second["params"]["archived"], false);
    assert_eq!(second["params"]["cursor"], "next-page");
    assert!(matches!(
        actor.accept(br#"{"id":3,"result":{"data":[],"nextCursor":null}}"#),
        Ok(AiCodexAppServerInbound::ThreadAbsenceScanContinue)
    ));

    let archived = serde_json::from_slice::<Value>(
        &actor
            .continue_thread_absence_confirmation()
            .expect("archived partition should encode"),
    )
    .expect("archived frame should be JSON");
    assert_eq!(archived["params"]["archived"], true);
    assert!(archived["params"].get("cursor").is_none());
    assert!(matches!(
        actor.accept(br#"{"id":4,"result":{"data":[],"nextCursor":null}}"#),
        Ok(AiCodexAppServerInbound::ThreadAbsenceConfirmed)
    ));
    assert!(matches!(
        actor.continue_thread_absence_confirmation(),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn detached_cleanup_state_index_scan_fails_closed_on_presence_or_bad_pagination() {
    let cursor = crate::AiProviderSessionCursor::new(
        "codex.app_server.thread.v2",
        "thread-retained-present",
    )
    .expect("retained cursor should validate");
    let mut present = initialized_protocol_actor();
    present
        .begin_thread_absence_confirmation(&cursor)
        .expect("presence scan should start");
    assert!(matches!(
        present.accept(
            br#"{"id":2,"result":{"data":[{"id":"thread-retained-present","preview":"secret","turns":[]}]}}"#,
        ),
        Ok(AiCodexAppServerInbound::ThreadAbsenceTargetPresent)
    ));

    let mut turns = initialized_protocol_actor();
    turns
        .begin_thread_absence_confirmation(&cursor)
        .expect("turn-content scan should start");
    assert!(matches!(
        turns.accept(br#"{"id":2,"result":{"data":[{"id":"other","turns":[{"id":"turn-1"}]}]}}"#,),
        Err(ProviderError::Rejected)
    ));

    let mut repeated = initialized_protocol_actor();
    repeated
        .begin_thread_absence_confirmation(&cursor)
        .expect("pagination scan should start");
    assert!(matches!(
        repeated.accept(
            br#"{"id":2,"result":{"data":[{"id":"other","turns":[]}],"nextCursor":"repeat"}}"#,
        ),
        Ok(AiCodexAppServerInbound::ThreadAbsenceScanContinue)
    ));
    repeated
        .continue_thread_absence_confirmation()
        .expect("first repeated cursor use should encode");
    assert!(matches!(
        repeated.accept(
            br#"{"id":3,"result":{"data":[{"id":"other-2","turns":[]}],"nextCursor":"repeat"}}"#,
        ),
        Ok(AiCodexAppServerInbound::ThreadAbsenceScanContinue)
    ));
    assert!(matches!(
        repeated.continue_thread_absence_confirmation(),
        Err(ProviderError::Rejected)
    ));

    let mut empty_page_cursor = initialized_protocol_actor();
    empty_page_cursor
        .begin_thread_absence_confirmation(&cursor)
        .expect("empty-page scan should start");
    assert!(matches!(
        empty_page_cursor.accept(br#"{"id":2,"result":{"data":[],"nextCursor":"impossible"}}"#),
        Err(ProviderError::Rejected)
    ));

    let mut exhausted = initialized_protocol_actor();
    exhausted
        .begin_thread_absence_confirmation(&cursor)
        .expect("bounded scan should start");
    assert!(matches!(
        exhausted.accept(
            br#"{"id":2,"result":{"data":[{"id":"other","turns":[]}],"nextCursor":"bounded"}}"#,
        ),
        Ok(AiCodexAppServerInbound::ThreadAbsenceScanContinue)
    ));
    exhausted
        .thread_absence_scan
        .as_mut()
        .expect("scan should remain active")
        .pages = MAXIMUM_THREAD_STATE_INDEX_PAGES;
    assert!(matches!(
        exhausted.continue_thread_absence_confirmation(),
        Err(ProviderError::Rejected)
    ));
}
