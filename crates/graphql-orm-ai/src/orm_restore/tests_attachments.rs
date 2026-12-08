//! Unit tests for database-only attachment metadata graph restore audits.

use uuid::Uuid;

use super::attachment_audit::ORM_BACKUP_REDACTED_VALUE;
use super::tests_support::{
    attachment_metadata_audit_limits, database, seed_active_artifact, seed_attachment_session,
    seed_released_attachment,
};
use super::{AiRestoreAttachmentMetadataAuditLimits, OrmAiRestoreFactCollector};
use crate::persistence::{
    AiAttachmentArtifactRecord, AiAttachmentRecord, AiMessageRecord, AiSessionRecord,
};
use crate::{AiAttachmentServiceLimits, AiRestoreAuditKind, AiRestoreAuditStatus};

#[tokio::test]
async fn attachment_metadata_graph_completes_without_claiming_object_bytes() {
    let database = database().await;
    let (session_id, message_id) = seed_attachment_session(&database).await;
    let attachment_id = seed_released_attachment(
        &database,
        session_id,
        Some(message_id),
        "ai-attachments/objects/test/attachment",
    )
    .await;
    seed_active_artifact(
        &database,
        attachment_id,
        "ai-attachments/objects/test/artifact",
    )
    .await;
    let limits = attachment_metadata_audit_limits(10, 10);
    let first = OrmAiRestoreFactCollector::new(database.clone())
        .with_attachment_metadata_audit(limits)
        .collect("module-fingerprint")
        .await
        .expect("valid attachment metadata graph should collect");
    let repeated = OrmAiRestoreFactCollector::new(database.clone())
        .with_attachment_metadata_audit(limits)
        .collect("module-fingerprint")
        .await
        .expect("attachment metadata collection should be deterministic");

    assert_eq!(first.digest(), repeated.digest());
    assert_eq!(first.facts().invalid_attachment_metadata_count, 0);
    assert_eq!(first.facts().invalid_attachment_object_count, 0);
    assert_eq!(
        first
            .audit_statuses()
            .get(&AiRestoreAuditKind::AttachmentMetadataGraph),
        Some(&AiRestoreAuditStatus::Complete)
    );
    assert_eq!(
        first
            .audit_statuses()
            .get(&AiRestoreAuditKind::AttachmentObjectBytes),
        Some(&AiRestoreAuditStatus::NotImplemented)
    );
    let plan = crate::AiRestoreReconciler::new("module-fingerprint")
        .plan_collected(&first)
        .expect("metadata-complete plan should hash");
    assert!(plan.plan().issues.iter().any(|issue| {
        issue.code == "AI_RESTORE_AUDIT_INCOMPLETE"
            && issue.resource_ref.as_deref() == Some("attachment_object_bytes")
    }));

    let narrower_service = AiAttachmentServiceLimits::new(6, 255, time::Duration::minutes(10))
        .expect("narrow attachment service limits should validate");
    let changed_limits = AiRestoreAttachmentMetadataAuditLimits::new(narrower_service, 10, 10)
        .expect("changed attachment metadata limits should validate");
    let changed = OrmAiRestoreFactCollector::new(database)
        .with_attachment_metadata_audit(changed_limits)
        .collect("module-fingerprint")
        .await
        .expect("changed attachment limits should collect");
    assert_ne!(first.digest(), changed.digest());
    assert_eq!(
        changed
            .audit_statuses()
            .get(&AiRestoreAuditKind::AttachmentMetadataGraph),
        Some(&AiRestoreAuditStatus::Invalid { count: 2 })
    );
}

#[tokio::test]
async fn attachment_parent_corruption_and_orphan_artifacts_are_invalid() {
    let database = database().await;
    let (session_id, _) = seed_attachment_session(&database).await;
    let attachment_id = seed_released_attachment(
        &database,
        session_id,
        Some(Uuid::new_v4()),
        "ai-attachments/objects/test/orphan-message",
    )
    .await;
    seed_active_artifact(
        &database,
        Uuid::new_v4(),
        "ai-attachments/objects/test/orphan-artifact",
    )
    .await;
    seed_active_artifact(
        &database,
        attachment_id,
        "ai-attachments/objects/test/valid-artifact",
    )
    .await;

    let collected = OrmAiRestoreFactCollector::new(database.clone())
        .with_attachment_metadata_audit(attachment_metadata_audit_limits(10, 10))
        .collect("module-fingerprint")
        .await
        .expect("corrupt attachment graph should remain inspectable");

    assert_eq!(collected.facts().invalid_attachment_metadata_count, 3);
    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::AttachmentMetadataGraph),
        Some(&AiRestoreAuditStatus::Invalid { count: 3 })
    );
}

#[tokio::test]
async fn deleting_sessions_and_tombstoned_artifact_parents_require_repair() {
    let deleting_database = database().await;
    let (session_id, message_id) = seed_attachment_session(&deleting_database).await;
    let attachment_id = seed_released_attachment(
        &deleting_database,
        session_id,
        Some(message_id),
        "ai-attachments/objects/test/deleting-session-parent",
    )
    .await;
    seed_active_artifact(
        &deleting_database,
        attachment_id,
        "ai-attachments/objects/test/deleting-session-artifact",
    )
    .await;
    AiSessionRecord::update_by_id(
        &deleting_database,
        &session_id,
        crate::persistence::UpdateAiSessionRecordInput {
            state: Some("deleting".to_owned()),
            deleted_at: Some(Some(1_900_000_001)),
            ..Default::default()
        },
    )
    .await
    .expect("deleting session should update")
    .expect("deleting session should remain present");
    let deleting = OrmAiRestoreFactCollector::new(deleting_database)
        .with_attachment_metadata_audit(attachment_metadata_audit_limits(10, 10))
        .collect("module-fingerprint")
        .await
        .expect("deleting-session graph should remain inspectable");
    assert_eq!(deleting.facts().invalid_attachment_metadata_count, 2);

    let tombstone_database = database().await;
    let (session_id, message_id) = seed_attachment_session(&tombstone_database).await;
    let attachment_id = seed_released_attachment(
        &tombstone_database,
        session_id,
        Some(message_id),
        "ai-attachments/objects/test/tombstoned-parent",
    )
    .await;
    seed_active_artifact(
        &tombstone_database,
        attachment_id,
        "ai-attachments/objects/test/orphaned-by-tombstone",
    )
    .await;
    AiAttachmentRecord::update_by_id(
        &tombstone_database,
        &attachment_id,
        crate::persistence::UpdateAiAttachmentRecordInput {
            blob_reference: Some(None),
            quarantine_blob_reference: Some(None),
            quarantine_state: Some("deleted".to_owned()),
            processing_state: Some("complete".to_owned()),
            deleted_at: Some(Some(1_900_000_001)),
            ..Default::default()
        },
    )
    .await
    .expect("attachment tombstone should update")
    .expect("attachment tombstone should remain present");
    let tombstoned = OrmAiRestoreFactCollector::new(tombstone_database)
        .with_attachment_metadata_audit(attachment_metadata_audit_limits(10, 10))
        .collect("module-fingerprint")
        .await
        .expect("tombstoned-parent graph should remain inspectable");
    assert_eq!(tombstoned.facts().invalid_attachment_metadata_count, 1);
    assert_eq!(
        tombstoned
            .audit_statuses()
            .get(&AiRestoreAuditKind::AttachmentMetadataGraph),
        Some(&AiRestoreAuditStatus::Invalid { count: 1 })
    );
}

#[tokio::test]
async fn legacy_finalized_attachment_may_omit_original_expected_size() {
    let database = database().await;
    let (session_id, message_id) = seed_attachment_session(&database).await;
    let attachment_id = seed_released_attachment(
        &database,
        session_id,
        Some(message_id),
        "ai-attachments/objects/test/legacy-finalized",
    )
    .await;
    AiAttachmentRecord::update_by_id(
        &database,
        &attachment_id,
        crate::persistence::UpdateAiAttachmentRecordInput {
            expected_byte_count: Some(None),
            upload_expires_at: Some(None),
            scanner_version: Some(None),
            acceptance_policy_version: Some(None),
            ..Default::default()
        },
    )
    .await
    .expect("legacy expected-size update should succeed")
    .expect("legacy attachment should remain present");

    let collected = OrmAiRestoreFactCollector::new(database.clone())
        .with_attachment_metadata_audit(attachment_metadata_audit_limits(10, 10))
        .collect("module-fingerprint")
        .await
        .expect("legacy finalized attachment should collect");
    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::AttachmentMetadataGraph),
        Some(&AiRestoreAuditStatus::Complete)
    );

    AiAttachmentRecord::update_by_id(
        &database,
        &attachment_id,
        crate::persistence::UpdateAiAttachmentRecordInput {
            message_id: Some(None),
            quarantine_state: Some("ready".to_owned()),
            processing_state: Some("ready".to_owned()),
            finalized_at: Some(None),
            scanner_version: Some(Some("restore-scanner-v1".to_owned())),
            acceptance_policy_version: Some(Some("restore-policy-v1".to_owned())),
            ..Default::default()
        },
    )
    .await
    .expect("pre-release legacy shape should update")
    .expect("pre-release attachment should remain present");
    let ready = OrmAiRestoreFactCollector::new(database)
        .with_attachment_metadata_audit(attachment_metadata_audit_limits(10, 10))
        .collect("module-fingerprint")
        .await
        .expect("pre-release legacy shape should remain inspectable");
    assert_eq!(ready.facts().invalid_attachment_metadata_count, 1);
}

#[tokio::test]
async fn unsafe_object_keys_and_wrong_message_authors_are_invalid() {
    let database = database().await;
    let (session_id, message_id) = seed_attachment_session(&database).await;
    AiMessageRecord::update_by_id(
        &database,
        &message_id,
        crate::persistence::UpdateAiMessageRecordInput {
            message_role: Some("assistant".to_owned()),
            author_subject: Some(Some("different-author".to_owned())),
            ..Default::default()
        },
    )
    .await
    .expect("message corruption should update")
    .expect("message should remain present");
    seed_released_attachment(
        &database,
        session_id,
        Some(message_id),
        "ai-attachments/objects/test/wrong-author",
    )
    .await;
    seed_released_attachment(&database, session_id, None, "../unsafe-object").await;

    let collected = OrmAiRestoreFactCollector::new(database)
        .with_attachment_metadata_audit(attachment_metadata_audit_limits(10, 10))
        .collect("module-fingerprint")
        .await
        .expect("unsafe attachment graph should remain inspectable");
    assert_eq!(collected.facts().invalid_attachment_metadata_count, 2);
    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::AttachmentMetadataGraph),
        Some(&AiRestoreAuditStatus::Invalid { count: 2 })
    );
}

#[tokio::test]
async fn expired_attachment_requires_cleanup_generation_proof() {
    let database = database().await;
    let (session_id, _) = seed_attachment_session(&database).await;
    AiAttachmentRecord::insert(
        &database,
        crate::persistence::CreateAiAttachmentRecordInput {
            id: Uuid::new_v4(),
            owner_principal_kind: "user".to_owned(),
            owner_subject: "restore-attachment-user".to_owned(),
            session_id,
            message_id: None,
            blob_reference: None,
            quarantine_blob_reference: None,
            safe_filename: "expired.txt".to_owned(),
            declared_mime: Some("text/plain".to_owned()),
            detected_mime: None,
            expected_byte_count: Some(7),
            byte_count: None,
            sha256: None,
            upload_token_hash: None,
            upload_expires_at: Some(1_900_000_000),
            quarantine_state: "expired".to_owned(),
            scan_state: "failed".to_owned(),
            processing_state: "complete".to_owned(),
            processing_expires_at: None,
            cleanup_generation: None,
            cleanup_lease_expires_at: None,
            cleanup_retry_count: None,
            cleanup_next_attempt_at: None,
            scanner_version: None,
            acceptance_policy_version: None,
            rejection_code: Some("upload_ticket_expired".to_owned()),
            finalized_at: None,
            deleted_at: Some(1_900_000_001),
        },
    )
    .await
    .expect("corrupt expired attachment should insert");

    let collected = OrmAiRestoreFactCollector::new(database)
        .with_attachment_metadata_audit(attachment_metadata_audit_limits(10, 10))
        .collect("module-fingerprint")
        .await
        .expect("corrupt expired row should remain inspectable");
    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::AttachmentMetadataGraph),
        Some(&AiRestoreAuditStatus::Invalid { count: 1 })
    );
}

#[tokio::test]
async fn redacted_transient_and_provider_references_fail_metadata_audit() {
    let database = database().await;
    let (session_id, message_id) = seed_attachment_session(&database).await;
    let attachment_id = seed_released_attachment(
        &database,
        session_id,
        Some(message_id),
        "ai-attachments/objects/test/provider-parent",
    )
    .await;
    AiAttachmentArtifactRecord::insert(
        &database,
        crate::persistence::CreateAiAttachmentArtifactRecordInput {
            id: Uuid::new_v4(),
            attachment_id,
            artifact_kind: "provider_file".to_owned(),
            blob_reference: None,
            protected_content: None,
            detected_mime: Some("text/plain".to_owned()),
            byte_count: 7,
            sha256: Some("1".repeat(64)),
            provider_kind: Some("openai".to_owned()),
            provider_profile_id: Some("restore-profile".to_owned()),
            provider_reference: Some(ORM_BACKUP_REDACTED_VALUE.to_owned()),
            provider_expires_at: None,
            provider_delete_requested_at: None,
            provider_delete_attempts: None,
            cleanup_state: None,
            cleanup_generation: None,
            cleanup_lease_expires_at: None,
            cleanup_retry_count: None,
            cleanup_next_attempt_at: None,
            deleted_at: None,
        },
    )
    .await
    .expect("redacted provider artifact should insert");
    AiAttachmentRecord::insert(
        &database,
        crate::persistence::CreateAiAttachmentRecordInput {
            id: Uuid::new_v4(),
            owner_principal_kind: "user".to_owned(),
            owner_subject: "restore-attachment-user".to_owned(),
            session_id,
            message_id: None,
            blob_reference: None,
            quarantine_blob_reference: None,
            safe_filename: "pending.txt".to_owned(),
            declared_mime: Some("text/plain".to_owned()),
            detected_mime: None,
            expected_byte_count: Some(7),
            byte_count: None,
            sha256: None,
            upload_token_hash: None,
            upload_expires_at: Some(2_000_000_000),
            quarantine_state: "pending_upload".to_owned(),
            scan_state: "pending".to_owned(),
            processing_state: "pending".to_owned(),
            processing_expires_at: None,
            cleanup_generation: None,
            cleanup_lease_expires_at: None,
            cleanup_retry_count: None,
            cleanup_next_attempt_at: None,
            scanner_version: None,
            acceptance_policy_version: None,
            rejection_code: None,
            finalized_at: None,
            deleted_at: None,
        },
    )
    .await
    .expect("redacted pending attachment should insert");

    let collected = OrmAiRestoreFactCollector::new(database)
        .with_attachment_metadata_audit(attachment_metadata_audit_limits(10, 10))
        .collect("module-fingerprint")
        .await
        .expect("redacted graph should remain inspectable");
    assert_eq!(collected.facts().invalid_attachment_metadata_count, 2);
    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::AttachmentMetadataGraph),
        Some(&AiRestoreAuditStatus::Invalid { count: 2 })
    );
}

#[tokio::test]
async fn duplicate_object_ownership_and_scan_bounds_fail_closed() {
    let database = database().await;
    let (session_id, message_id) = seed_attachment_session(&database).await;
    let mut attachment_ids = Vec::new();
    for _ in 0..2 {
        attachment_ids.push(
            seed_released_attachment(
                &database,
                session_id,
                Some(message_id),
                "ai-attachments/objects/test/shared",
            )
            .await,
        );
    }
    let duplicate = OrmAiRestoreFactCollector::new(database.clone())
        .with_attachment_metadata_audit(attachment_metadata_audit_limits(10, 10))
        .collect("module-fingerprint")
        .await
        .expect("duplicate object ownership should remain inspectable");
    assert_eq!(duplicate.facts().invalid_attachment_metadata_count, 2);
    assert_eq!(
        duplicate
            .audit_statuses()
            .get(&AiRestoreAuditKind::AttachmentMetadataGraph),
        Some(&AiRestoreAuditStatus::Invalid { count: 2 })
    );

    let bounded = OrmAiRestoreFactCollector::new(database.clone())
        .with_attachment_metadata_audit(attachment_metadata_audit_limits(1, 10))
        .collect("module-fingerprint")
        .await
        .expect("overbound attachment scan should remain inspectable");
    assert_eq!(bounded.facts().invalid_attachment_metadata_count, 0);
    assert_eq!(
        bounded
            .audit_statuses()
            .get(&AiRestoreAuditKind::AttachmentMetadataGraph),
        Some(&AiRestoreAuditStatus::LimitExceeded)
    );

    seed_active_artifact(
        &database,
        attachment_ids[0],
        "ai-attachments/objects/test/bounded-artifact-1",
    )
    .await;
    seed_active_artifact(
        &database,
        attachment_ids[0],
        "ai-attachments/objects/test/bounded-artifact-2",
    )
    .await;
    let artifact_bounded = OrmAiRestoreFactCollector::new(database)
        .with_attachment_metadata_audit(attachment_metadata_audit_limits(10, 1))
        .collect("module-fingerprint")
        .await
        .expect("overbound artifact scan should remain inspectable");
    assert_eq!(
        artifact_bounded.facts().invalid_attachment_metadata_count,
        0
    );
    assert_eq!(
        artifact_bounded
            .audit_statuses()
            .get(&AiRestoreAuditKind::AttachmentMetadataGraph),
        Some(&AiRestoreAuditStatus::LimitExceeded)
    );
}
