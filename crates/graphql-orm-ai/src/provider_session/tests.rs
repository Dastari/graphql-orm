use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::{AiScope, AiSessionId, ProviderKind};

use super::{
    AiProviderSessionAbsenceProof, AiProviderSessionBindRequest, AiProviderSessionCleanupClaim,
    AiProviderSessionCommit, AiProviderSessionCursor, AiProviderSessionDeletionRequest,
    AiProviderSessionDescriptor, AiProviderSessionLimits, AiProviderSessionState,
};

fn sha(marker: char) -> String {
    marker.to_string().repeat(64)
}

fn descriptor() -> AiProviderSessionDescriptor {
    AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        "local-reviewed",
        "reviewed-model",
        sha('a'),
        "codex-app-server/v1",
        sha('b'),
    )
    .expect("descriptor should validate")
}

#[test]
fn opaque_cursor_is_bounded_and_redacted() {
    let cursor = AiProviderSessionCursor::new("codex.thread", "thread-secret")
        .expect("cursor should validate");
    assert_eq!(cursor.kind(), "codex.thread");
    assert_eq!(cursor.expose_to_provider_adapter(), "thread-secret");
    assert!(!format!("{cursor:?}").contains("thread-secret"));
    assert!(AiProviderSessionCursor::new("Bad Kind", "cursor").is_err());
    assert!(AiProviderSessionCursor::new("codex.thread", "bad\nvalue").is_err());
}

#[test]
fn descriptor_binds_every_runtime_identity() {
    let base = descriptor();
    assert_eq!(base.provider_kind(), &ProviderKind::LocalHarness);
    assert_eq!(base.provider_profile_id(), "local-reviewed");
    assert_eq!(base.provider_model(), "reviewed-model");
    assert_eq!(base.registration_fingerprint(), sha('a'));
    assert_eq!(base.protocol_version(), "codex-app-server/v1");
    assert_eq!(base.policy_fingerprint(), sha('b'));
    assert!(
        AiProviderSessionDescriptor::new(
            ProviderKind::LocalHarness,
            "local-reviewed",
            "reviewed-model",
            "not-a-sha",
            "codex-app-server/v1",
            sha('b'),
        )
        .is_err()
    );
}

#[test]
fn limits_keep_provider_retention_separate_and_bounded() {
    let limits = AiProviderSessionLimits::new(
        Duration::minutes(30),
        Duration::hours(12),
        Duration::minutes(2),
        Duration::minutes(3),
        Duration::minutes(30),
        5,
        20,
    )
    .expect("limits should validate");
    assert_eq!(limits.idle_ttl(), Duration::minutes(30));
    assert_eq!(limits.absolute_lifetime(), Duration::hours(12));
    assert!(
        AiProviderSessionLimits::new(
            Duration::hours(13),
            Duration::hours(12),
            Duration::minutes(2),
            Duration::minutes(3),
            Duration::minutes(30),
            5,
            20,
        )
        .is_err()
    );
}

#[test]
fn bind_and_commit_inputs_reject_unbound_evidence() {
    let cursor =
        AiProviderSessionCursor::new("codex.thread", "thread-1").expect("cursor should validate");
    assert!(
        AiProviderSessionBindRequest::new(descriptor(), cursor, "not-a-fingerprint", None,)
            .is_err()
    );
    assert!(AiProviderSessionCommit::new(Uuid::nil(), 1, sha('c')).is_err());
    assert!(AiProviderSessionCommit::new(Uuid::new_v4(), 0, sha('c')).is_err());
}

#[test]
fn lifecycle_state_is_closed() {
    for (state, persisted) in [
        (AiProviderSessionState::Active, "active"),
        (AiProviderSessionState::Claimed, "claimed"),
        (AiProviderSessionState::CleanupRequired, "cleanup_required"),
        (
            AiProviderSessionState::CleanupInProgress,
            "cleanup_in_progress",
        ),
        (AiProviderSessionState::CleanupBackoff, "cleanup_backoff"),
        (
            AiProviderSessionState::CleanupExhausted,
            "cleanup_exhausted",
        ),
        (AiProviderSessionState::Deleted, "deleted"),
        (
            AiProviderSessionState::RestoreQuarantined,
            "restore_quarantined",
        ),
    ] {
        assert_eq!(state.as_str(), persisted);
        assert_eq!(
            AiProviderSessionState::from_persisted(persisted),
            Some(state)
        );
    }
    assert_eq!(AiProviderSessionState::from_persisted("unknown"), None);
}

#[test]
fn cursor_fingerprint_changes_with_kind_or_value() {
    let first =
        AiProviderSessionCursor::new("codex.thread", "thread-1").expect("cursor should validate");
    let second =
        AiProviderSessionCursor::new("codex.thread", "thread-2").expect("cursor should validate");
    let third =
        AiProviderSessionCursor::new("other.thread", "thread-1").expect("cursor should validate");
    assert_ne!(first.fingerprint(), second.fingerprint());
    assert_ne!(first.fingerprint(), third.fingerprint());
    assert_eq!(first.fingerprint().len(), 64);
}

#[test]
fn absence_proof_is_bound_to_the_exact_cleanup_request() {
    let binding_id = Uuid::new_v4();
    let cursor =
        AiProviderSessionCursor::new("codex.thread", "thread-1").expect("cursor should validate");
    let expected_cursor_fingerprint = cursor.fingerprint();
    let request = AiProviderSessionDeletionRequest::new(
        AiProviderSessionCleanupClaim {
            binding_id,
            session_id: AiSessionId(Uuid::new_v4()),
            scope: AiScope::new("workspace", "default"),
            descriptor: descriptor(),
            cleanup_worker_id: "cleanup-1".to_owned(),
            cleanup_generation: 2,
            cleanup_expires_at: OffsetDateTime::UNIX_EPOCH + Duration::hours(1),
            row_version: 4,
        },
        cursor,
    );
    let proof = AiProviderSessionAbsenceProof::for_request(
        &request,
        OffsetDateTime::UNIX_EPOCH + Duration::minutes(30),
    );
    assert_eq!(proof.binding_id(), binding_id);
    assert_eq!(proof.cursor_fingerprint(), expected_cursor_fingerprint);
}

fn deletion_request(profile_id: &str) -> AiProviderSessionDeletionRequest {
    AiProviderSessionDeletionRequest::new(
        AiProviderSessionCleanupClaim {
            binding_id: Uuid::new_v4(),
            session_id: AiSessionId(Uuid::new_v4()),
            scope: AiScope::new("workspace", "default"),
            descriptor: AiProviderSessionDescriptor::new(
                ProviderKind::LocalHarness,
                profile_id,
                "shared-model",
                sha('a'),
                "protocol-v1",
                sha('b'),
            )
            .expect("test descriptor should validate"),
            cleanup_worker_id: "cleanup-1".to_owned(),
            cleanup_generation: 1,
            cleanup_expires_at: OffsetDateTime::UNIX_EPOCH + Duration::hours(1),
            row_version: 1,
        },
        AiProviderSessionCursor::new("harness.thread.v1", "thread-1")
            .expect("test cursor should validate"),
    )
}

#[derive(Default)]
struct CountingDeletion(std::sync::atomic::AtomicUsize);

#[async_trait::async_trait]
impl crate::AiProviderSessionDeletionService for CountingDeletion {
    async fn delete_or_confirm_absent(
        &self,
        request: &AiProviderSessionDeletionRequest,
    ) -> Result<AiProviderSessionAbsenceProof, crate::ProviderError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(AiProviderSessionAbsenceProof::for_request(
            request,
            OffsetDateTime::UNIX_EPOCH,
        ))
    }
}

#[tokio::test]
async fn deletion_router_reaches_only_the_adapter_of_the_binding() {
    use crate::{AiProviderSessionDeletionService as _, ProviderAdapterId, ProviderError};
    let harness = |profile: &str| {
        ProviderAdapterId::for_profile(ProviderKind::LocalHarness, profile)
            .expect("test profile should validate")
    };
    let first = std::sync::Arc::new(CountingDeletion::default());
    let second = std::sync::Arc::new(CountingDeletion::default());
    let router = crate::AiProviderSessionDeletionRouter::new()
        .with_service(harness("first"), first.clone())
        .and_then(|router| router.with_service(harness("second"), second.clone()))
        .expect("two harness services");
    let calls =
        || [&first, &second].map(|service| service.0.load(std::sync::atomic::Ordering::SeqCst));
    router
        .delete_or_confirm_absent(&deletion_request("second"))
        .await
        .expect("owning service");
    assert_eq!(calls(), [0, 1]);
    // An unknown profile is refused and no other service is asked.
    assert!(matches!(
        router
            .delete_or_confirm_absent(&deletion_request("retired"))
            .await,
        Err(ProviderError::UnknownAdapter)
    ));
    assert_eq!(calls(), [0, 1]);
    assert!(router.with_service(harness("first"), second).is_err());
}
