use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use agql_auth::FixedClock;
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use graphql_orm_storage::{
    BlobBody, BlobListPage, BlobMetadata, BlobPutOptions, BlobStore, BlobWriteOutcome,
    StorageBackend, StorageByteStream, StorageError,
};
use uuid::Uuid;

use super::limits::AiSessionRetentionLimits;
use super::service::OrmAiSessionRetentionService;
use super::tests_support::*;
use crate::persistence::*;
use crate::{
    AiAttachmentCleanupService, AiError, AiOrmBackend, AiProviderFileDeletionRequest,
    AiProviderFileDeletionService, AiScope, AiSessionRetentionService,
    DatabaseManagedContentProtector, OrmAiAttachmentService, ProviderKind,
};

#[derive(Default)]
struct ArtifactBlobStore {
    references: Mutex<BTreeSet<String>>,
}

impl ArtifactBlobStore {
    fn insert(&self, reference: &str) {
        self.references
            .lock()
            .expect("artifact blob lock")
            .insert(reference.to_owned());
    }

    fn contains(&self, reference: &str) -> bool {
        self.references
            .lock()
            .expect("artifact blob lock")
            .contains(reference)
    }

    fn unsupported() -> StorageError {
        StorageError::Provider {
            backend: "artifact-test".to_owned(),
            message: "unused operation".to_owned(),
            retryable: false,
        }
    }
}

#[async_trait]
impl BlobStore for ArtifactBlobStore {
    fn backend(&self) -> StorageBackend {
        StorageBackend::Local
    }

    async fn put_blob(
        &self,
        _key: &str,
        _body: StorageByteStream,
        _options: BlobPutOptions,
    ) -> Result<BlobWriteOutcome, StorageError> {
        Err(Self::unsupported())
    }

    async fn put_blob_if_not_exists(
        &self,
        _key: &str,
        _body: StorageByteStream,
        _options: BlobPutOptions,
    ) -> Result<Option<BlobWriteOutcome>, StorageError> {
        Err(Self::unsupported())
    }

    async fn get_blob(&self, _key: &str) -> Result<BlobBody, StorageError> {
        Err(Self::unsupported())
    }

    async fn get_blob_range(
        &self,
        _key: &str,
        _range: Range<u64>,
    ) -> Result<BlobBody, StorageError> {
        Err(Self::unsupported())
    }

    async fn blob_exists(&self, key: &str) -> Result<bool, StorageError> {
        Ok(self.contains(key))
    }

    async fn head_blob(&self, _key: &str) -> Result<Option<BlobMetadata>, StorageError> {
        Err(Self::unsupported())
    }

    async fn list_blobs_page(
        &self,
        _prefix: &str,
        _continuation: Option<String>,
        _limit: usize,
    ) -> Result<BlobListPage, StorageError> {
        Err(Self::unsupported())
    }

    async fn delete_blob(&self, key: &str) -> Result<(), StorageError> {
        self.references
            .lock()
            .expect("artifact blob lock")
            .remove(key);
        Ok(())
    }
}

#[cfg(feature = "provider-openai-core")]
async fn openai_file_not_found(request: &AiProviderFileDeletionRequest) -> Result<(), AiError> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    struct Secrets;
    #[async_trait]
    impl crate::AiSecretStore for Secrets {
        async fn resolve(
            &self,
            _: &crate::SecretRef,
        ) -> Result<secrecy::SecretString, crate::SecretError> {
            Ok(secrecy::SecretString::from("fixture-key".to_owned()))
        }
        async fn put(
            &self,
            _: Option<&crate::SecretRef>,
            _: secrecy::SecretString,
        ) -> Result<crate::SecretRef, crate::SecretError> {
            Err(crate::SecretError::ReadOnly)
        }
        async fn delete(&self, _: &crate::SecretRef) -> Result<(), crate::SecretError> {
            Err(crate::SecretError::ReadOnly)
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1/files", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut header = Vec::new();
        while !header.ends_with(b"\r\n\r\n") {
            header.push(socket.read_u8().await.unwrap());
            assert!(header.len() < 8192);
        }
        assert!(header.starts_with(b"DELETE /v1/files/file-proof HTTP/1.1"));
        socket
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
    });
    let service = crate::providers::OpenAiFileDeletionService::for_loopback_test(
        "profile-openai",
        crate::providers::OpenAiProviderConfig::new(
            crate::SecretRef::parse("fixture/openai").unwrap(),
        ),
        Arc::new(Secrets),
        endpoint,
    )
    .unwrap();
    let result = service.delete_and_confirm_absent(request).await;
    server.await.unwrap();
    result
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn consecutive_openai_404s_without_expiry_end_unconfirmed_and_remain_discoverable() {
    Box::pin(artifact_worker_cleanup_scenario(3)).await;
}

#[derive(Default)]
struct ProviderFileDeletion {
    fail: AtomicBool,
    not_found: AtomicBool,
    deleted: Mutex<Vec<String>>,
    database: Mutex<Option<Database<AiOrmBackend>>>,
    evidence: Mutex<Vec<bool>>,
}

impl ProviderFileDeletion {
    fn set_fail(&self, fail: bool) {
        self.fail.store(fail, Ordering::SeqCst);
    }
}

#[async_trait]
impl AiProviderFileDeletionService for ProviderFileDeletion {
    async fn delete_and_confirm_absent(
        &self,
        request: &AiProviderFileDeletionRequest,
    ) -> Result<(), AiError> {
        let database = self.database.lock().unwrap().clone();
        if let Some(database) = database {
            let artifact =
                AiAttachmentArtifactRecord::find_by_id(&database, &request.artifact_id())
                    .await
                    .unwrap()
                    .unwrap();
            assert!(
                artifact.provider_delete_requested_at.is_some(),
                "intent precedes the external call"
            );
            assert!(
                artifact
                    .provider_delete_attempts
                    .is_some_and(|count| count > 0)
            );
            assert_eq!(
                request.delete_previously_requested(),
                artifact.provider_delete_attempts.unwrap() > 1
            );
        }
        self.evidence
            .lock()
            .unwrap()
            .push(request.delete_previously_requested());
        let debug = format!("{request:?}");
        assert!(!debug.contains(request.provider_reference()));
        assert!(!request.artifact_id().is_nil());
        assert!(!request.attachment_id().is_nil());
        assert_eq!(request.artifact_kind(), "provider_file");
        assert_eq!(request.provider_kind(), &ProviderKind::OpenAi);
        assert_eq!(request.provider_profile_id(), "profile-openai");
        #[cfg(feature = "provider-openai-core")]
        if self.not_found.load(Ordering::SeqCst) {
            openai_file_not_found(request).await?;
        }
        if self.fail.load(Ordering::SeqCst) {
            return Err(AiError::PersistenceFailed);
        }
        self.deleted
            .lock()
            .expect("provider deletion lock")
            .push(request.provider_reference().to_owned());
        Ok(())
    }
}

#[tokio::test]
async fn deleting_session_attachment_cleanup_precedes_message_scrubbing() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy(&database, &scope).await;
    let session_id = seed_session(&database, &scope).await;
    let (message_id, _) = seed_message(&database, session_id, "completed", true).await;
    mark_session_deleting(&database, session_id, 120).await;
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        AiSessionRetentionLimits::default(),
    );

    let requested = service
        .prune_session_content(None)
        .await
        .expect("retention should request verified attachment cleanup");
    assert_eq!(requested.deleting_session_attachment_cleanups_requested, 1);
    assert_eq!(requested.deleting_session_attachments_deleted, 0);
    assert_eq!(requested.attachment_cleanups_blocked, 1);
    assert_eq!(requested.message_contents_purged, 0);
    assert_eq!(requested.messages_blocked, 1);

    let attachment = database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.query::<AiAttachmentRecord>()
                    .filter(AiAttachmentRecordWhereInput {
                        session_id: Some(UuidFilter {
                            eq: Some(session_id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("attachment cleanup request should load")
        .into_iter()
        .next()
        .expect("attachment should remain for external cleanup");
    assert_eq!(attachment.quarantine_state, "deleting");
    assert_eq!(attachment.processing_state, "retention_cleanup_required");
    assert!(attachment.blob_reference.is_some());

    let attachment_id = attachment.id;
    database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                let outcome = tx
                    .compare_and_swap::<AiAttachmentRecord>(
                        &attachment_id,
                        attachment.row_version,
                        AiAttachmentRecordWhereInput::default(),
                        UpdateAiAttachmentRecordInput {
                            blob_reference: Some(None),
                            quarantine_blob_reference: Some(None),
                            quarantine_state: Some("deleted".to_owned()),
                            processing_state: Some("complete".to_owned()),
                            cleanup_generation: Some(Some(1)),
                            cleanup_lease_expires_at: Some(None),
                            cleanup_next_attempt_at: Some(None),
                            deleted_at: Some(Some(now().unix_timestamp())),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                if matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                    Ok(())
                } else {
                    Err(OrmPublicError::new(OrmErrorCode::Conflict))
                }
            })
        })
        .await
        .expect("confirmed external cleanup should finalize");

    let purged = service
        .prune_session_content(None)
        .await
        .expect("later retention should delete metadata then scrub content");
    assert_eq!(purged.deleting_session_attachment_cleanups_requested, 0);
    assert_eq!(purged.deleting_session_attachments_deleted, 1);
    assert_eq!(purged.attachment_cleanups_blocked, 0);
    assert_eq!(purged.message_contents_purged, 1);
    assert_eq!(purged.message_blocks_deleted, 1);
    assert!(
        AiAttachmentRecord::find_by_id(&database, &attachment_id)
            .await
            .expect("attachment lookup should succeed")
            .is_none()
    );
    let message = AiMessageRecord::find_by_id(&database, &message_id)
        .await
        .expect("message lookup should succeed")
        .expect("message tombstone should remain");
    assert!(message.protected_preview.is_none());
    assert!(message.content_purged_at.is_some());
}

#[tokio::test]
async fn attachment_artifacts_are_cleaned_before_parent_attachments() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy(&database, &scope).await;
    let session_id = seed_session(&database, &scope).await;
    let (message_id, _) = seed_message(&database, session_id, "completed", true).await;
    let attachment = database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.query::<AiAttachmentRecord>()
                    .filter(AiAttachmentRecordWhereInput {
                        session_id: Some(UuidFilter {
                            eq: Some(session_id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .limit(1)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("attachment should load")
        .into_iter()
        .next()
        .expect("attachment should exist");
    let artifact_id = Uuid::new_v4();
    AiAttachmentArtifactRecord::insert(
        &database,
        CreateAiAttachmentArtifactRecordInput {
            id: artifact_id,
            attachment_id: attachment.id,
            artifact_kind: "provider_file".to_owned(),
            blob_reference: None,
            protected_content: None,
            detected_mime: Some("text/plain".to_owned()),
            byte_count: 0,
            sha256: None,
            provider_kind: Some(ProviderKind::OpenAi.as_str().to_owned()),
            provider_profile_id: Some("profile-openai".to_owned()),
            provider_reference: Some("provider-file-safe-reference".to_owned()),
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
    .expect("provider artifact should seed");
    mark_session_deleting(&database, session_id, 120).await;
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        AiSessionRetentionLimits::default(),
    );

    let report = service
        .prune_session_content(None)
        .await
        .expect("provider artifact should enter exact-reference cleanup");
    assert_eq!(report.deleting_session_attachment_cleanups_requested, 0);
    assert_eq!(report.deleting_session_attachments_deleted, 0);
    assert_eq!(
        report.deleting_session_attachment_artifact_cleanups_requested,
        1
    );
    assert_eq!(report.deleting_session_attachment_artifacts_deleted, 0);
    assert_eq!(report.attachment_cleanups_blocked, 1);
    assert_eq!(report.message_contents_purged, 0);
    let artifact = AiAttachmentArtifactRecord::find_by_id(&database, &artifact_id)
        .await
        .expect("artifact lookup should succeed")
        .expect("artifact should remain for exact-reference cleanup");
    assert_eq!(artifact.cleanup_state.as_deref(), Some("cleanup_required"));
    assert_eq!(
        artifact.provider_reference.as_deref(),
        Some("provider-file-safe-reference")
    );
    let retained = AiAttachmentRecord::find_by_id(&database, &attachment.id)
        .await
        .expect("attachment lookup should succeed")
        .expect("unsafe attachment should remain");
    assert_eq!(retained.processing_state, "ready");
    let message = AiMessageRecord::find_by_id(&database, &message_id)
        .await
        .expect("message lookup should succeed")
        .expect("blocked message should remain");
    assert!(message.protected_preview.is_some());

    let replay = service
        .prune_session_content(None)
        .await
        .expect("pending artifact cleanup should be idempotent");
    assert_eq!(
        replay.deleting_session_attachment_artifact_cleanups_requested,
        0
    );
    assert_eq!(replay.attachment_cleanups_blocked, 1);

    database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                let current = tx
                    .find_by_id::<AiAttachmentArtifactRecord>(&artifact_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                let outcome = tx
                    .compare_and_swap::<AiAttachmentArtifactRecord>(
                        &artifact_id,
                        current.row_version,
                        AiAttachmentArtifactRecordWhereInput::default(),
                        UpdateAiAttachmentArtifactRecordInput {
                            provider_kind: Some(None),
                            provider_profile_id: Some(None),
                            provider_reference: Some(None),
                            provider_expires_at: Some(None),
                            provider_delete_requested_at: None,
                            provider_delete_attempts: None,
                            cleanup_state: Some(Some("complete".to_owned())),
                            cleanup_generation: Some(Some(1)),
                            cleanup_lease_expires_at: Some(None),
                            cleanup_next_attempt_at: Some(None),
                            deleted_at: Some(Some(now().unix_timestamp())),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                if matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                    Ok(())
                } else {
                    Err(OrmPublicError::new(OrmErrorCode::Conflict))
                }
            })
        })
        .await
        .expect("confirmed provider absence should finalize the artifact");

    let artifact_deleted = service
        .prune_session_content(None)
        .await
        .expect("artifact metadata should delete before parent cleanup starts");
    assert_eq!(
        artifact_deleted.deleting_session_attachment_artifacts_deleted,
        1
    );
    assert_eq!(
        artifact_deleted.deleting_session_attachment_cleanups_requested,
        1
    );
    assert!(
        AiAttachmentArtifactRecord::find_by_id(&database, &artifact_id)
            .await
            .expect("artifact lookup should succeed")
            .is_none()
    );
    let parent = AiAttachmentRecord::find_by_id(&database, &attachment.id)
        .await
        .expect("parent lookup should succeed")
        .expect("parent should await its independent cleanup");
    assert_eq!(parent.quarantine_state, "deleting");
    assert_eq!(parent.processing_state, "retention_cleanup_required");
}

#[tokio::test]
async fn artifact_worker_retries_ambiguous_provider_delete_and_fences_races() {
    for mode in 0..3 {
        Box::pin(artifact_worker_cleanup_scenario(mode)).await;
    }
}

async fn artifact_worker_cleanup_scenario(mode: u8) {
    let terminal = mode != 0;
    let interrupted = mode == 2;
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy(&database, &scope).await;
    let session_id = seed_session(&database, &scope).await;
    let _ = seed_message(&database, session_id, "completed", true).await;
    let attachment = database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.query::<AiAttachmentRecord>()
                    .filter(AiAttachmentRecordWhereInput {
                        session_id: Some(UuidFilter {
                            eq: Some(session_id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("attachment should load")
        .into_iter()
        .next()
        .expect("attachment should exist");
    let artifact_id = Uuid::new_v4();
    let local_reference = "artifact:local:exact";
    let provider_reference = if mode == 3 {
        "file-proof"
    } else {
        "provider:file:exact"
    };
    AiAttachmentArtifactRecord::insert(
        &database,
        CreateAiAttachmentArtifactRecordInput {
            id: artifact_id,
            attachment_id: attachment.id,
            artifact_kind: "provider_file".to_owned(),
            blob_reference: Some(local_reference.to_owned()),
            protected_content: Some(serde_json::json!({"ciphertext": "protected"})),
            detected_mime: Some("text/plain".to_owned()),
            byte_count: 9,
            sha256: Some("0".repeat(64)),
            provider_kind: Some(ProviderKind::OpenAi.as_str().to_owned()),
            provider_profile_id: Some("profile-openai".to_owned()),
            provider_reference: Some(provider_reference.to_owned()),
            provider_expires_at: (mode != 3).then_some(now().unix_timestamp() - 1),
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
    .expect("artifact should seed");
    mark_session_deleting(&database, session_id, 120).await;
    let clock = Arc::new(FixedClock::new(now()));
    let retention = OrmAiSessionRetentionService::new(
        database.clone(),
        clock.clone(),
        AiSessionRetentionLimits::default(),
    );
    let requested = retention
        .prune_session_content(None)
        .await
        .expect("artifact cleanup should be requested");
    assert_eq!(
        requested.deleting_session_attachment_artifact_cleanups_requested,
        1
    );

    let blobs = Arc::new(ArtifactBlobStore::default());
    blobs.insert(local_reference);
    let provider = Arc::new(ProviderFileDeletion::default());
    *provider.database.lock().unwrap() = Some(database.clone());
    let mut host = database.clone();
    host.set_field_policy(crate::custody_field_policy::tests::DenyEverything);
    let cleanup = OrmAiAttachmentService::new(
        host,
        Arc::new(AllowAll),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
        blobs.clone(),
        Arc::new(UnusedScanner),
        Arc::new(DenyAttachmentAcceptance),
        clock.clone(),
    )
    .with_provider_file_deletion_service(provider.clone())
    .with_cleanup_limits(
        crate::AiAttachmentCleanupLimits::default()
            .with_maximum_provider_delete_attempts(2)
            .unwrap(),
    );

    set_provider_file_delete_required(&database, &scope, false).await;
    let policy_blocked = cleanup
        .cleanup_once()
        .await
        .expect("current policy should keep provider deletion closed");
    assert_eq!(policy_blocked.artifacts_examined, 1);
    assert_eq!(policy_blocked.artifacts_deferred, 1);
    assert_eq!(policy_blocked.artifacts_cleaned, 0);
    assert!(blobs.contains(local_reference));
    assert!(
        provider
            .deleted
            .lock()
            .expect("provider deletion lock")
            .is_empty()
    );

    set_provider_file_delete_required(&database, &scope, true).await;
    provider.not_found.store(mode == 3, Ordering::SeqCst);
    provider.set_fail(mode != 3);

    let ambiguous = cleanup
        .cleanup_once()
        .await
        .expect("ambiguous provider deletion should remain retryable");
    assert_eq!(ambiguous.artifacts_examined, 1);
    assert_eq!(ambiguous.artifacts_cleaned, 0);
    assert_eq!(ambiguous.artifacts_failed, 1);
    assert!(!blobs.contains(local_reference));
    let retained = AiAttachmentArtifactRecord::find_by_id(&database, &artifact_id)
        .await
        .expect("artifact lookup should succeed")
        .expect("ambiguous artifact should remain");
    assert_eq!(retained.cleanup_state.as_deref(), Some("cleanup_backoff"));
    assert_eq!(
        retained.blob_reference.as_deref(),
        Some(local_reference),
        "metadata remains until every external absence proof succeeds"
    );
    assert_eq!(
        retained.provider_reference.as_deref(),
        Some(provider_reference)
    );
    assert!(retained.protected_content.is_some());

    assert_eq!(retained.provider_delete_attempts, Some(1));
    assert!(retained.provider_delete_requested_at.is_some());
    assert_eq!(retained.cleanup_retry_count, Some(1));
    assert!(retained.cleanup_next_attempt_at.unwrap() > now().unix_timestamp());
    assert_eq!(
        crate::AiAttachmentCleanupLimits::default().maximum_provider_delete_attempts(),
        24
    );
    if interrupted {
        // The final intent committed, then its worker died before dispatch/finish.
        AiAttachmentArtifactRecord::update_by_id(
            &database,
            &artifact_id,
            UpdateAiAttachmentArtifactRecordInput {
                provider_delete_attempts: Some(Some(2)),
                cleanup_state: Some(Some("cleanup_in_progress".to_owned())),
                cleanup_next_attempt_at: Some(None),
                cleanup_lease_expires_at: Some(Some(now().unix_timestamp() + 120)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    provider.set_fail(terminal && mode != 3);
    clock.advance_seconds(121);
    let (left, right) = tokio::join!(cleanup.cleanup_once(), cleanup.cleanup_once());
    let left = left.expect("left artifact worker should converge");
    let right = right.expect("right artifact worker should converge");
    assert_eq!(
        left.artifacts_cleaned + right.artifacts_cleaned,
        u32::from(!terminal)
    );
    assert_eq!(
        left.artifacts_unconfirmed + right.artifacts_unconfirmed,
        u32::from(terminal)
    );
    assert_eq!(left.artifacts_failed + right.artifacts_failed, 0);
    assert!(left.artifacts_deferred + right.artifacts_deferred <= 1);
    let expected_deletions = if terminal {
        vec![]
    } else {
        vec![provider_reference.to_owned()]
    };
    assert_eq!(*provider.deleted.lock().unwrap(), expected_deletions);
    let cleaned = AiAttachmentArtifactRecord::find_by_id(&database, &artifact_id)
        .await
        .expect("artifact lookup should succeed")
        .expect("artifact tombstone should remain until retention");
    assert_eq!(
        cleaned.cleanup_state.as_deref(),
        Some(if terminal {
            "cleanup_unconfirmed"
        } else {
            "complete"
        })
    );
    assert_eq!(cleaned.provider_delete_attempts, Some(2));
    assert_eq!(
        *provider.evidence.lock().unwrap(),
        if interrupted {
            vec![false]
        } else {
            vec![false, true]
        }
    );
    assert!(cleaned.blob_reference.is_none());
    assert_eq!(
        cleaned.provider_reference.as_deref(),
        terminal.then_some(provider_reference)
    );
    assert_eq!(
        cleaned.provider_kind.as_deref(),
        terminal.then_some("openai")
    );
    assert_eq!(
        cleaned.provider_profile_id.as_deref(),
        terminal.then_some("profile-openai")
    );
    assert!(cleaned.provider_expires_at.is_none());
    assert!(cleaned.protected_content.is_none());
    assert!(cleaned.deleted_at.is_some());

    if terminal {
        assert!(cleaned.sha256.is_none());
        assert!(cleaned.detected_mime.is_none());
        assert_eq!(cleaned.byte_count, 0);
    }
    if terminal {
        let audits = database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.query::<AiAuditEventRecord>()
                        .filter(AiAuditEventRecordWhereInput {
                            action: Some(StringFilter {
                                eq: Some("cleanup_attachment_artifact_objects".to_owned()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .limit(10)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .unwrap();
        assert!(audits.iter().any(|audit| audit.outcome == "unconfirmed"
            && audit.reason_code == "provider_cleanup_attempts_exhausted"));
        assert!(!audits.iter().any(|audit| audit.outcome == "succeeded"));
    }

    let finalized = retention
        .prune_session_content(None)
        .await
        .expect("retention should delete artifact metadata before parent cleanup");
    if terminal {
        assert_eq!(finalized.deleting_session_attachment_artifacts_deleted, 0);
        let retained = AiAttachmentArtifactRecord::find_by_id(&database, &artifact_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            retained.cleanup_state.as_deref(),
            Some("cleanup_unconfirmed")
        );
        assert_eq!(
            retained.provider_reference.as_deref(),
            Some(provider_reference)
        );
        let repeated = retention.prune_session_content(None).await.unwrap();
        assert_eq!(repeated.deleting_session_attachment_artifacts_deleted, 0);
        assert_eq!(
            AiAttachmentArtifactRecord::find_by_id(&database, &artifact_id)
                .await
                .unwrap()
                .unwrap()
                .cleanup_state
                .as_deref(),
            Some("cleanup_unconfirmed")
        );
        return;
    }
    assert_eq!(finalized.deleting_session_attachment_artifacts_deleted, 1);
    assert_eq!(finalized.deleting_session_attachment_cleanups_requested, 1);
    assert!(
        AiAttachmentArtifactRecord::find_by_id(&database, &artifact_id)
            .await
            .expect("artifact lookup should succeed")
            .is_none()
    );
}

#[tokio::test]
async fn overbound_artifact_set_makes_no_partial_cleanup_claims() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy(&database, &scope).await;
    let session_id = seed_session(&database, &scope).await;
    let _ = seed_message(&database, session_id, "completed", true).await;
    let attachment = database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.query::<AiAttachmentRecord>()
                    .filter(AiAttachmentRecordWhereInput {
                        session_id: Some(UuidFilter {
                            eq: Some(session_id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("attachment should load")
        .into_iter()
        .next()
        .expect("attachment should exist");
    let artifact_ids = [Uuid::new_v4(), Uuid::new_v4()];
    for (index, artifact_id) in artifact_ids.into_iter().enumerate() {
        AiAttachmentArtifactRecord::insert(
            &database,
            CreateAiAttachmentArtifactRecordInput {
                id: artifact_id,
                attachment_id: attachment.id,
                artifact_kind: format!("derived_{index}"),
                blob_reference: Some(format!("artifact:exact:{index}")),
                protected_content: Some(serde_json::json!({"protected": index})),
                detected_mime: Some("text/plain".to_owned()),
                byte_count: 1,
                sha256: Some("0".repeat(64)),
                provider_kind: None,
                provider_profile_id: None,
                provider_reference: None,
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
        .expect("artifact should seed");
    }
    mark_session_deleting(&database, session_id, 120).await;
    let limits = AiSessionRetentionLimits::default()
        .with_attachment_artifact_limit(1)
        .expect("artifact lookahead bound should validate");
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        limits,
    );
    let report = service
        .prune_session_content(None)
        .await
        .expect("overbound artifact proof should fail closed");
    assert_eq!(report.attachment_cleanups_blocked, 1);
    assert_eq!(
        report.deleting_session_attachment_artifact_cleanups_requested,
        0
    );
    for artifact_id in artifact_ids {
        let artifact = AiAttachmentArtifactRecord::find_by_id(&database, &artifact_id)
            .await
            .expect("artifact lookup should succeed")
            .expect("overbound artifact should remain");
        assert!(artifact.cleanup_state.is_none());
        assert!(artifact.blob_reference.is_some());
        assert!(artifact.protected_content.is_some());
    }
}
