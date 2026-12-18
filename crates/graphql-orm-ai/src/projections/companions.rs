//! Pure same-table projections for commit-time change tracking.

use super::entities::*;
use crate::AiOrmBackend;
use crate::persistence::{
    AiApprovalRecord, AiAttachmentRecord, AiMessageRecord, AiRunRecord, AiSessionRecord,
};
use graphql_orm::prelude::ChangedCompanion;

impl ChangedCompanion<AiSessionRecord, AiOrmBackend> for AiSessionSummary {
    fn project(source: &AiSessionRecord) -> Self {
        Self {
            id: source.id,
            owner_principal_kind: source.owner_principal_kind.clone(),
            owner_subject: source.owner_subject.clone(),
            tenant_id: source.tenant_id.clone(),
            scope_kind: source.scope_kind.clone(),
            scope_id: source.scope_id.clone(),
            title: source.title.clone(),
            state: source.state.clone(),
            last_activity_at: source.last_activity_at,
            archived_at: source.archived_at,
            deleted_at: source.deleted_at,
            runs: Vec::new(),
            messages: Vec::new(),
            attachments: Vec::new(),
            approvals: Vec::new(),
        }
    }
}

impl ChangedCompanion<AiRunRecord, AiOrmBackend> for AiRunSummary {
    fn project(source: &AiRunRecord) -> Self {
        Self {
            id: source.id,
            session_id: source.session_id,
            input_message_id: source.input_message_id,
            state: source.state.clone(),
            cancellation_requested_at: source.cancellation_requested_at,
            created_at: source.created_at,
            session: None,
            messages: Vec::new(),
        }
    }
}

impl ChangedCompanion<AiMessageRecord, AiOrmBackend> for AiMessageSummary {
    fn project(source: &AiMessageRecord) -> Self {
        Self {
            id: source.id,
            session_id: source.session_id,
            sequence: source.sequence,
            message_role: source.message_role.clone(),
            run_id: source.run_id,
            block_count: source.block_count,
            completion_state: source.completion_state.clone(),
            created_at: source.created_at,
            finalized_at: source.finalized_at,
            content_purged_at: source.content_purged_at,
            session: None,
            run: None,
            attachments: Vec::new(),
        }
    }
}

impl ChangedCompanion<AiAttachmentRecord, AiOrmBackend> for AiAttachmentSummary {
    fn project(source: &AiAttachmentRecord) -> Self {
        Self {
            id: source.id,
            owner_principal_kind: source.owner_principal_kind.clone(),
            owner_subject: source.owner_subject.clone(),
            session_id: source.session_id,
            message_id: source.message_id,
            safe_filename: source.safe_filename.clone(),
            declared_mime: source.declared_mime.clone(),
            detected_mime: source.detected_mime.clone(),
            expected_byte_count: source.expected_byte_count,
            byte_count: source.byte_count,
            quarantine_state: source.quarantine_state.clone(),
            scan_state: source.scan_state.clone(),
            rejection_code: source.rejection_code.clone(),
            created_at: source.created_at,
            finalized_at: source.finalized_at,
            deleted_at: source.deleted_at,
            session: None,
            message: None,
        }
    }
}

impl ChangedCompanion<AiApprovalRecord, AiOrmBackend> for AiApprovalSummary {
    fn project(source: &AiApprovalRecord) -> Self {
        Self {
            id: source.id,
            session_id: source.session_id,
            tool_call_id: source.tool_call_id,
            state: source.state.clone(),
            created_at: source.created_at,
            expires_at: source.expires_at,
            decided_at: source.decided_at,
            consumed_at: source.consumed_at,
            payload_purged_at: source.payload_purged_at,
            session: None,
        }
    }
}

#[test]
fn companion_columns_match_custody_tables() {
    use graphql_orm::graphql::orm::Entity;
    fn check<S: Entity, P: ChangedCompanion<S, AiOrmBackend>>() {
        assert_eq!(P::metadata().table_name, S::metadata().table_name);
        assert!(P::columns().len() < S::columns().len());
        for column in P::columns() {
            assert!(
                S::columns()
                    .iter()
                    .any(|source| source.name == column.name && source.sql_type == column.sql_type),
                "{}.{}",
                P::metadata().entity_name,
                column.name
            );
        }
    }
    check::<AiSessionRecord, AiSessionSummary>();
    check::<AiRunRecord, AiRunSummary>();
    check::<AiMessageRecord, AiMessageSummary>();
    check::<AiAttachmentRecord, AiAttachmentSummary>();
    check::<AiApprovalRecord, AiApprovalSummary>();
}
