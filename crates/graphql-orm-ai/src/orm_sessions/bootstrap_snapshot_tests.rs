//! Unit tests for bootstrap snapshot stability checks.

use super::bootstrap::bootstrap_snapshot_is_stable;
use crate::persistence::AiSessionRecord;

fn record() -> AiSessionRecord {
    AiSessionRecord {
        execution_selection: None,
        id: uuid::Uuid::from_u128(1),
        owner_principal_kind: "user".to_owned(),
        owner_subject: "bootstrap-owner".to_owned(),
        tenant_id: Some("tenant".to_owned()),
        scope_kind: "workspace".to_owned(),
        scope_id: "scope".to_owned(),
        title: "Research".to_owned(),
        title_revision: 4,
        title_source: "user".to_owned(),
        state: "active".to_owned(),
        stream_head: 12,
        message_head: 3,
        last_activity_at: 1_700_000_000,
        archived_at: None,
        deleted_at: None,
        row_version: 9,
    }
}

#[test]
fn live_delta_churn_admits_the_snapshot() {
    let first = record();
    // Exactly what a coalesced live delta advances: the stream head, the
    // activity timestamp, and the CAS version. Nothing the bootstrap
    // returns depends on any of them.
    let second = AiSessionRecord {
        stream_head: first.stream_head + 41,
        last_activity_at: first.last_activity_at + 7,
        row_version: first.row_version + 41,
        ..record()
    };
    assert!(bootstrap_snapshot_is_stable(&first, &second));
}

#[test]
fn every_returned_field_forces_a_retry() {
    let first = record();
    let mutations: Vec<(&str, AiSessionRecord)> = vec![
        (
            "id",
            AiSessionRecord {
                id: uuid::Uuid::from_u128(2),
                ..record()
            },
        ),
        (
            "message_head",
            AiSessionRecord {
                message_head: 4,
                ..record()
            },
        ),
        (
            "state",
            AiSessionRecord {
                state: "archived".to_owned(),
                ..record()
            },
        ),
        (
            "archived_at",
            AiSessionRecord {
                archived_at: Some(1_700_000_100),
                ..record()
            },
        ),
        (
            "deleted_at",
            AiSessionRecord {
                deleted_at: Some(1_700_000_100),
                ..record()
            },
        ),
        (
            "title",
            AiSessionRecord {
                title: "Renamed".to_owned(),
                ..record()
            },
        ),
        (
            "title_revision",
            AiSessionRecord {
                title_revision: 5,
                ..record()
            },
        ),
        (
            "owner_principal_kind",
            AiSessionRecord {
                owner_principal_kind: "api_token:service".to_owned(),
                ..record()
            },
        ),
        (
            "owner_subject",
            AiSessionRecord {
                owner_subject: "someone-else".to_owned(),
                ..record()
            },
        ),
        (
            "tenant_id",
            AiSessionRecord {
                tenant_id: Some("other-tenant".to_owned()),
                ..record()
            },
        ),
        (
            "scope_kind",
            AiSessionRecord {
                scope_kind: "project".to_owned(),
                ..record()
            },
        ),
        (
            "scope_id",
            AiSessionRecord {
                scope_id: "other-scope".to_owned(),
                ..record()
            },
        ),
    ];
    for (field, second) in mutations {
        assert!(
            !bootstrap_snapshot_is_stable(&first, &second),
            "an unstable {field} must reject the assembled snapshot"
        );
    }
}
