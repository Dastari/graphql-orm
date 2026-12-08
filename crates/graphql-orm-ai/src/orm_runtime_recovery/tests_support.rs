use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use agql_auth::{
    AccessTokenMetadata, AuthPrincipal, AuthUser, FixedClock, PrincipalReference, SessionContext,
};
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::orm::{ApplyOptions, OrmSchemaModule, TransactionMode};
use graphql_orm::prelude::SqliteBackend;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::anchor::{AiRuntimeEpochAnchor, AiRuntimeEpochAnchorStore};
use super::ledger::{PreparedEpoch, insert_epoch};
use super::types::{AiAppliedRestore, OrmAiRuntimeRecoveryService};
use crate::persistence::{
    AiApprovalRecord, AiEgressConsentRecord, AiRunRecord, AiRuntimeRecoveryRecord, AiSessionRecord,
    CreateAiApprovalRecordInput, CreateAiEgressConsentRecordInput, CreateAiRunRecordInput,
    CreateAiSessionRecordInput,
};
use crate::runtime::ai_schema_module_fingerprint;
use crate::{
    AiError, AiRunServiceLimits, AiRuntimeStartGate, OrmAiRestoreFactCollector, OrmAiRunService,
};

pub(super) fn now() -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(1_900_000_000).expect("fixed timestamp")
}

pub(super) async fn database() -> Database<SqliteBackend> {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-runtime-recovery-test-v1",
            "AI runtime recovery test",
            crate::AiSchemaModule.entities(),
        )
        .await
        .expect("AI schema should plan");
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("AI schema should apply");
    database
}

pub(super) fn services(
    database: &Database<SqliteBackend>,
) -> (
    OrmAiRuntimeRecoveryService,
    OrmAiRunService,
    AiRuntimeStartGate,
) {
    let clock = Arc::new(FixedClock::new(now()));
    let limits = AiRunServiceLimits::new(Duration::hours(1), Duration::hours(1), 16, 2, 8)
        .and_then(|limits| limits.with_lease_recovery_grace(Duration::ZERO))
        .expect("run limits");
    (
        OrmAiRuntimeRecoveryService::new(database.clone(), clock.clone()),
        OrmAiRunService::new(database.clone(), clock, limits),
        AiRuntimeStartGate::new(ai_schema_module_fingerprint().expect("fingerprint")),
    )
}

pub(super) fn principal_reference() -> PrincipalReference {
    AuthPrincipal::User(AuthUser {
        user_id: "recovery-user".to_owned(),
        session_id: Uuid::new_v4(),
        roles: vec![],
        scopes: vec![],
        session: SessionContext::default(),
        token_claims: AccessTokenMetadata::default(),
    })
    .reference()
}

pub(super) async fn seed_session(
    database: &Database<SqliteBackend>,
    reference: &PrincipalReference,
) -> Uuid {
    let session_id = Uuid::new_v4();
    AiSessionRecord::insert(
        database,
        CreateAiSessionRecordInput {
            execution_selection: None,
            id: session_id,
            owner_principal_kind: "user".to_owned(),
            owner_subject: reference.subject.clone(),
            tenant_id: None,
            scope_kind: "project".to_owned(),
            scope_id: "project-1".to_owned(),
            title: "Recovery test".to_owned(),
            title_revision: 0,
            title_source: "default".to_owned(),
            state: "active".to_owned(),
            stream_head: 0,
            message_head: 0,
            last_activity_at: 1_800_000_000,
            archived_at: None,
            deleted_at: None,
        },
    )
    .await
    .expect("session should insert");
    session_id
}

pub(super) async fn seed_run(database: &Database<SqliteBackend>, state: &str) -> Uuid {
    let reference = principal_reference();
    let session_id = seed_session(database, &reference).await;
    let id = Uuid::new_v4();
    let leased = state != "queued";
    AiRunRecord::insert(
        database,
        CreateAiRunRecordInput {
            recovery_epoch_id: None,
            execution_selection: None,
            id,
            session_id,
            input_message_id: Uuid::new_v4(),
            principal_reference: serde_json::to_value(&reference)
                .expect("principal reference should serialize"),
            state: state.to_owned(),
            attempt_id: leased.then(Uuid::new_v4),
            lease_owner: leased.then(|| "legacy-worker".to_owned()),
            lease_generation: i64::from(leased),
            lease_expires_at: None,
            lease_heartbeat_at: leased.then_some(1_800_000_000),
            retry_count: 0,
            next_attempt_at: None,
            error_code: None,
            latest_checkpoint_id: None,
            cancellation_request_id: None,
            cancellation_requested_at: None,
            recovery_examined_at: 0,
        },
    )
    .await
    .expect("run should insert");
    id
}

pub(super) async fn seed_consent(database: &Database<SqliteBackend>) -> Uuid {
    AiEgressConsentRecord::insert(
        database,
        CreateAiEgressConsentRecordInput {
            principal_subject: "recovery-test".to_owned(),
            scope_kind: "project".to_owned(),
            scope_id: "project-1".to_owned(),
            tenant_id: None,
            destination: "managed-provider".to_owned(),
            capability: "model-inference".to_owned(),
            purpose: "recovery-test".to_owned(),
            purpose_grant_reference: "grant-1".to_owned(),
            manifest_constraints_hash: "manifest-hash".to_owned(),
            assurance: "standard".to_owned(),
            granted_at: 1_800_000_000,
            expires_at: 2_000_000_000,
            revoked_at: None,
        },
    )
    .await
    .expect("egress consent should insert")
    .id
}

pub(super) async fn seed_approval(database: &Database<SqliteBackend>) -> Uuid {
    let id = Uuid::new_v4();
    AiApprovalRecord::insert(
        database,
        CreateAiApprovalRecordInput {
            id,
            tool_call_id: Uuid::new_v4(),
            session_id: Uuid::new_v4(),
            principal_subject: "recovery-user".to_owned(),
            principal_reference_fingerprint: "principal-fingerprint".to_owned(),
            delegated_actor_subject: None,
            delegation_reference: None,
            argument_hash: "argument-hash".to_owned(),
            tool_fingerprint: "tool-fingerprint".to_owned(),
            binding_hash: "binding-hash".to_owned(),
            execution_target_id: "local-application".to_owned(),
            target_schema_fingerprint: "schema-fingerprint".to_owned(),
            operation_name: "RecoveryTest".to_owned(),
            operation_document_hash: "operation-hash".to_owned(),
            result_projection_fingerprint: "projection-fingerprint".to_owned(),
            disclosure_schema_fingerprint: "disclosure-fingerprint".to_owned(),
            policy_version: "policy-v1".to_owned(),
            authorization_state_digest: "authorization-digest".to_owned(),
            protected_resource_bindings: None,
            protected_action_preview: None,
            payload_purged_at: None,
            action_preview_hash: "preview-hash".to_owned(),
            state: "approved".to_owned(),
            recent_mfa_required: false,
            approver_subject: Some("approver".to_owned()),
            expires_at: 2_000_000_000,
            decided_at: Some(1_850_000_000),
            maximum_uses: 1,
            consumed_uses: 0,
            consumed_at: None,
        },
    )
    .await
    .expect("approval should insert");
    id
}

pub(super) async fn run(database: &Database<SqliteBackend>, id: Uuid) -> AiRunRecord {
    AiRunRecord::find_by_id(database, &id)
        .await
        .expect("run lookup")
        .expect("run")
}

pub(super) async fn reconcile(recovery: &OrmAiRuntimeRecoveryService) -> AiAppliedRestore {
    recovery
        .reconcile_restore(
            &OrmAiRestoreFactCollector::new(recovery.database.clone()),
            ai_schema_module_fingerprint().expect("fingerprint"),
            Some("restore-operator".to_owned()),
        )
        .await
        .expect("closure should apply")
}

pub(super) async fn ledger_row(
    database: &Database<SqliteBackend>,
    sequence: i64,
    state: &'static str,
    module_fingerprint: String,
) -> Uuid {
    let id = Uuid::new_v4();
    database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                insert_epoch(
                    tx,
                    PreparedEpoch {
                        id,
                        sequence,
                        module_fingerprint,
                        state,
                        fatal_issue_count: 0,
                        warning_count: 0,
                        action_counts: serde_json::json!({}),
                        operator_subject: None,
                        now: 1_800_000_000,
                    },
                )
                .await
            })
        })
        .await
        .expect("ledger row should insert");
    id
}

/// Host anchor storage outside the database, with a switch that fails
/// the write after a readiness transaction commits and a gate that
/// pauses one finalizing write.
#[derive(Default)]
pub(super) struct MemoryAnchor {
    pub(super) value: std::sync::Mutex<Option<AiRuntimeEpochAnchor>>,
    pub(super) rotation: Arc<tokio::sync::Mutex<()>>,
    pub(super) fail_committed_write: AtomicBool,
    pub(super) pause_final_write: std::sync::Mutex<Option<FinalWriteGate>>,
    pub(super) lease_requests: AtomicUsize,
}

/// Holds the next finalizing write (one that clears the pending
/// generation), which an open makes after its database commit.
pub(super) struct FinalWriteGate {
    reached: tokio::sync::oneshot::Sender<()>,
    release: tokio::sync::oneshot::Receiver<()>,
}

impl FinalWriteGate {
    pub(super) fn install(
        anchor: &MemoryAnchor,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (reached, reached_signal) = tokio::sync::oneshot::channel();
        let (release_signal, release) = tokio::sync::oneshot::channel();
        *anchor.pause_final_write.lock().expect("gate") = Some(Self { reached, release });
        (reached_signal, release_signal)
    }
}

impl MemoryAnchor {
    pub(super) fn held(&self) -> AiRuntimeEpochAnchor {
        self.value
            .lock()
            .expect("anchor")
            .clone()
            .expect("an anchor should be stored")
    }
}

#[async_trait]
impl AiRuntimeEpochAnchorStore for MemoryAnchor {
    async fn load(&self) -> Result<Option<AiRuntimeEpochAnchor>, AiError> {
        Ok(self.value.lock().expect("anchor").clone())
    }

    async fn lock_rotation(&self) -> Result<Box<dyn Send>, AiError> {
        self.lease_requests.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(self.rotation.clone().lock_owned().await))
    }

    async fn compare_exchange(
        &self,
        expected: Option<&AiRuntimeEpochAnchor>,
        anchor: &AiRuntimeEpochAnchor,
    ) -> Result<bool, AiError> {
        // Force scheduling at both the stage and finalize CAS boundaries.
        // Concurrent openers must hold the rotation lease across this yield.
        tokio::task::yield_now().await;
        if anchor.pending_generation().is_none() {
            let gate = self.pause_final_write.lock().expect("gate").take();
            if let Some(gate) = gate {
                let _ = gate.reached.send(());
                let _ = gate.release.await;
            }
        }
        if anchor.pending_generation().is_none() && self.fail_committed_write.load(Ordering::SeqCst)
        {
            return Err(AiError::PersistenceFailed);
        }
        let mut value = self.value.lock().expect("anchor");
        if value.as_ref() != expected {
            return Ok(false);
        }
        *value = Some(anchor.clone());
        Ok(true)
    }
}

pub(super) async fn epoch_row(
    database: &Database<SqliteBackend>,
    id: Uuid,
) -> AiRuntimeRecoveryRecord {
    AiRuntimeRecoveryRecord::find_by_id(database, &id)
        .await
        .expect("ledger read")
        .expect("ledger row")
}

pub(super) fn anchored(
    database: &Database<SqliteBackend>,
    anchor: &Arc<MemoryAnchor>,
) -> OrmAiRuntimeRecoveryService {
    OrmAiRuntimeRecoveryService::new(database.clone(), Arc::new(FixedClock::new(now())))
        .with_epoch_anchor(anchor.clone())
}

pub(super) async fn file_database(path: &Path, migrate: bool) -> Database<SqliteBackend> {
    let database =
        Database::<SqliteBackend>::connect_sqlite(&format!("sqlite://{}?mode=rwc", path.display()))
            .await
            .expect("file-backed SQLite should open");
    if migrate {
        let plan = database
            .schema()
            .plan_migration_to_entities(
                "ai-runtime-recovery-test-v1",
                "AI runtime recovery test",
                crate::AiSchemaModule.entities(),
            )
            .await
            .expect("AI schema should plan");
        database
            .schema()
            .apply_migration(&plan, ApplyOptions::default())
            .await
            .expect("AI schema should apply");
    }
    database
}
