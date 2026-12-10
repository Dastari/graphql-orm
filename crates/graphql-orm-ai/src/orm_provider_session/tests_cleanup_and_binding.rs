//! Unit tests for cleanup scanning, quarantine, legacy execution pin, and cursor binding invariants.

use std::sync::Arc;

use agql_auth::{AuthPrincipal, Clock};
use async_trait::async_trait;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::TransactionMode;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::cursor::{ProtectedProviderSessionCursor, binding_hash};
use super::record::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
    CreateAiProviderSessionBindingRecordInput, UpdateAiProviderSessionBindingRecordInput,
};
use super::tests_support::{
    TestAccess, TestProtection, binding_like, confirmed_park, parked_wait_fixture,
    service_with_host_policy, update_binding,
};
use super::validation::validate_reason_code;
use crate::persistence::AiAuditEventRecord;
use crate::{
    AiContentProtectionPolicy, AiContentProtector, AiError, AiProviderSessionDescriptor,
    AiProviderSessionLimits, AiProviderSessionService, AiProviderSessionState, AiRunState, AiScope,
    AiSessionId, ProtectedContentEnvelope,
};

struct ExpiringPinProtector {
    expires_at: i64,
}
#[async_trait]
impl AiContentProtector for ExpiringPinProtector {
    async fn protect(
        &self,
        policy: &AiContentProtectionPolicy,
        context: &crate::ContentProtectionContext,
        value: serde_json::Value,
    ) -> Result<ProtectedContentEnvelope, crate::ContentProtectionError> {
        // Wait for the exact real-clock expiry used by OrmAiSessionService.
        // No database state changes while admission is suspended.
        while OffsetDateTime::now_utc().unix_timestamp() < self.expires_at {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        crate::DatabaseManagedContentProtector
            .protect(policy, context, value)
            .await
    }
    async fn open(
        &self,
        policy: &AiContentProtectionPolicy,
        context: &crate::ContentProtectionContext,
        envelope: &ProtectedContentEnvelope,
    ) -> Result<serde_json::Value, crate::ContentProtectionError> {
        crate::DatabaseManagedContentProtector
            .open(policy, context, envelope)
            .await
    }
}

struct LegacySelectionResolver;
#[async_trait]
impl crate::AiSessionExecutionSelectionResolver for LegacySelectionResolver {
    async fn resolve(
        &self,
        _: &AuthPrincipal,
        _: &AiScope,
        requested: Option<&crate::AiSessionExecutionSelectionInput>,
    ) -> Result<crate::AiSessionExecutionSelection, AiError> {
        let input = requested.ok_or(AiError::SessionExecutionUnavailable)?;
        crate::AiSessionExecutionSelection::new(
            input.provider.into(),
            input.profile_id.clone(),
            input.model.clone(),
            input.reasoning_effort,
        )
    }
    async fn legacy_descriptor(
        &self,
        _: &AuthPrincipal,
        _: &AiScope,
        _: &crate::AiSessionExecutionSelection,
        _: AiSessionId,
        observed: &AiProviderSessionDescriptor,
    ) -> Result<AiProviderSessionDescriptor, AiError> {
        // Test host admits exactly the independently known registration.
        if observed.registration_fingerprint() != "a".repeat(64) {
            return Err(AiError::SessionExecutionUnavailable);
        }
        Ok(observed.clone())
    }
}

#[tokio::test]
async fn legacy_execution_selection_pin_requires_idle_exact_descriptor_and_explicit_effort() {
    use crate::persistence::*;
    use crate::{
        AiSessionExecutionSelectionInput, AiSessionProviderKind, AiSessionService,
        ModelReasoningEffort, PinAiSessionExecutionSelectionInput,
    };
    let fixture = parked_wait_fixture().await;
    let current = fixture
        .service
        .resolve_current(fixture.lease.principal_reference())
        .await
        .unwrap();
    let sessions = crate::OrmAiSessionService::new(
        fixture.database.clone(),
        Arc::new(TestAccess),
        Arc::new(TestProtection),
        Arc::new(crate::DatabaseManagedContentProtector),
    )
    .with_execution_selection_resolver(Arc::new(LegacySelectionResolver));
    let input = |effort| PinAiSessionExecutionSelectionInput {
        session_id: fixture.lease.session_id().0,
        execution_selection: AiSessionExecutionSelectionInput {
            provider: AiSessionProviderKind::OpenAi,
            profile_id: "host-routing-profile".to_owned(),
            model: "coordinator-test-model".to_owned(),
            reasoning_effort: effort,
        },
    };
    assert!(matches!(
        sessions
            .pin_execution_selection(current.principal(), input(ModelReasoningEffort::Low))
            .await,
        Err(AiError::Conflict)
    ));
    let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
        .await
        .unwrap()
        .unwrap();
    AiRunRecord::compare_and_swap(
        &fixture.database,
        &run.id,
        run.row_version,
        AiRunRecordWhereInput::default(),
        UpdateAiRunRecordInput {
            state: Some("completed".to_owned()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let binding =
        AiProviderSessionBindingRecord::find_by_id(&fixture.database, &fixture.binding_id)
            .await
            .unwrap()
            .unwrap();
    AiProviderSessionBindingRecord::compare_and_swap(
        &fixture.database,
        &binding.id,
        binding.row_version,
        AiProviderSessionBindingRecordWhereInput::default(),
        UpdateAiProviderSessionBindingRecordInput {
            state: Some("active".to_owned()),
            claimed_run_id: Some(None),
            claimed_attempt_id: Some(None),
            claimed_run_lease_generation: Some(None),
            claim_owner: Some(None),
            claim_expires_at: Some(None),
            through_message_sequence: Some(1),
            last_run_id: Some(Some(run.id)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(
        matches!(
            sessions
                .pin_execution_selection(current.principal(), input(ModelReasoningEffort::Low))
                .await,
            Err(AiError::SessionExecutionUnavailable)
        ),
        "unspecified historical effort cannot be guessed"
    );
    let budget = AiBudgetReservationRecord::find_by_id(
        &fixture.database,
        &fixture.source_checkpoint.budget_reservation_id.unwrap(),
    )
    .await
    .unwrap()
    .unwrap();
    AiBudgetReservationRecord::compare_and_swap(
        &fixture.database,
        &budget.id,
        budget.row_version,
        AiBudgetReservationRecordWhereInput::default(),
        UpdateAiBudgetReservationRecordInput {
            reasoning_effort: Some("low".to_owned()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(
        matches!(
            sessions
                .pin_execution_selection(current.principal(), input(ModelReasoningEffort::High))
                .await,
            Err(AiError::SessionExecutionUnavailable)
        ),
        "explicit mismatch cannot pin"
    );
    let expiring = AiProviderSessionBindingRecord::find_by_id(&fixture.database, &binding.id)
        .await
        .unwrap()
        .unwrap();
    let expires_at = OffsetDateTime::now_utc().unix_timestamp() + 2;
    AiProviderSessionBindingRecord::compare_and_swap(
        &fixture.database,
        &binding.id,
        expiring.row_version,
        AiProviderSessionBindingRecordWhereInput::default(),
        UpdateAiProviderSessionBindingRecordInput {
            idle_expires_at: Some(expires_at),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let delayed = crate::OrmAiSessionService::new(
        fixture.database.clone(),
        Arc::new(TestAccess),
        Arc::new(TestProtection),
        Arc::new(ExpiringPinProtector { expires_at }),
    )
    .with_execution_selection_resolver(Arc::new(LegacySelectionResolver));
    assert!(
        matches!(
            delayed
                .pin_execution_selection(current.principal(), input(ModelReasoningEffort::Low))
                .await,
            Err(AiError::SessionExecutionUnavailable)
        ),
        "binding expiry during protection must be evaluated at commit"
    );
    let expired = AiProviderSessionBindingRecord::find_by_id(&fixture.database, &binding.id)
        .await
        .unwrap()
        .unwrap();
    AiProviderSessionBindingRecord::compare_and_swap(
        &fixture.database,
        &binding.id,
        expired.row_version,
        AiProviderSessionBindingRecordWhereInput::default(),
        UpdateAiProviderSessionBindingRecordInput {
            idle_expires_at: Some(OffsetDateTime::now_utc().unix_timestamp() + 100),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let pinned = sessions
        .pin_execution_selection(current.principal(), input(ModelReasoningEffort::Low))
        .await
        .unwrap();
    assert_eq!(
        pinned.execution_selection.as_ref().unwrap().profile_id(),
        "host-routing-profile",
        "routing and retained descriptor profiles are independent"
    );
    assert_eq!(
        pinned
            .execution_selection
            .as_ref()
            .unwrap()
            .reasoning_effort(),
        ModelReasoningEffort::Low
    );
    let repeat = sessions
        .pin_execution_selection(current.principal(), input(ModelReasoningEffort::Low))
        .await
        .unwrap();
    assert_eq!(
        repeat.stream_head, pinned.stream_head,
        "exact repeat is idempotent"
    );
    assert!(matches!(
        sessions
            .pin_execution_selection(current.principal(), input(ModelReasoningEffort::High))
            .await,
        Err(AiError::Conflict)
    ));
    let after = AiProviderSessionBindingRecord::find_by_id(&fixture.database, &binding.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        after.protected_cursor, binding.protected_cursor,
        "pin never rewrites or replays provider state"
    );
}

#[tokio::test]
async fn expired_claim_takeover_keeps_the_claimed_run_as_last_run() {
    let fixture = parked_wait_fixture().await;
    fixture.clock.advance_seconds(6 * 60);
    let cleanup = fixture
        .service
        .claim_cleanup("expired-claim-cleaner")
        .await
        .expect("expired claim should scan")
        .expect("expired claim should be taken over for cleanup");
    assert_eq!(cleanup.binding_id(), fixture.binding_id);
    let binding =
        AiProviderSessionBindingRecord::find_by_id(&fixture.database, &fixture.binding_id)
            .await
            .unwrap()
            .unwrap();
    assert!(binding.claimed_run_id.is_none());
    assert_eq!(binding.last_run_id, Some(fixture.lease.run_id().0));
}

#[tokio::test]
async fn parked_wait_never_outlives_the_binding_absolute_expiry() {
    let fixture = parked_wait_fixture().await;
    fixture
        .service
        .park_for_wait(&fixture.lease, fixture.request.clone())
        .await
        .expect("exact provider session should park");
    let past = fixture.clock.now().unix_timestamp() - 1;
    update_binding(
        &fixture.database,
        fixture.binding_id,
        UpdateAiProviderSessionBindingRecordInput {
            idle_expires_at: Some(past),
            absolute_expires_at: Some(past),
            ..Default::default()
        },
    )
    .await;
    let cleanup = fixture
        .service
        .claim_cleanup("absolute-expiry-cleaner")
        .await
        .expect("parked binding should scan")
        .expect("a park past the binding's absolute expiry requires cleanup");
    assert_eq!(cleanup.binding_id(), fixture.binding_id);
}

#[tokio::test]
async fn unexpired_parks_cannot_hide_an_expired_park() {
    for host_policy in [false, true] {
        unexpired_parks_cannot_hide_an_expired_park_with(host_policy).await;
    }
}

async fn unexpired_parks_cannot_hide_an_expired_park_with(host_policy: bool) {
    let fixture = parked_wait_fixture().await;
    let service = if host_policy {
        service_with_host_policy(&fixture)
    } else {
        fixture.service.clone()
    };
    let template =
        AiProviderSessionBindingRecord::find_by_id(&fixture.database, &fixture.binding_id)
            .await
            .unwrap()
            .unwrap();
    AiProviderSessionBindingRecord::delete_by_id(&fixture.database, &fixture.binding_id)
        .await
        .unwrap();
    let now = fixture.clock.now().unix_timestamp();
    // Parks of a live run that have not expired fill the window.
    for index in 0..AiProviderSessionLimits::default().maximum_candidate_scan() {
        AiProviderSessionBindingRecord::insert(
            &fixture.database,
            confirmed_park(
                &template,
                Uuid::from_u128(index as u128 + 1),
                &fixture.lease,
                now + 600,
            ),
        )
        .await
        .unwrap();
    }
    let expired = Uuid::from_u128(u128::MAX);
    AiProviderSessionBindingRecord::insert(
        &fixture.database,
        confirmed_park(&template, expired, &fixture.lease, now - 1),
    )
    .await
    .unwrap();
    let cleanup = service
        .claim_cleanup("parked-expiry-cleaner")
        .await
        .expect("cleanup scan should succeed")
        .expect("the expired park must be claimed");
    assert_eq!(cleanup.binding_id(), expired);
}

#[tokio::test]
async fn closing_a_parked_run_moves_its_provider_session_to_cleanup() {
    let fixture = parked_wait_fixture().await;
    fixture
        .service
        .park_for_wait(&fixture.lease, fixture.request.clone())
        .await
        .expect("exact provider session should park");
    let runs = crate::OrmAiRunService::new(
        fixture.database.clone(),
        fixture.clock.clone(),
        crate::AiRunServiceLimits::new(Duration::minutes(5), Duration::hours(1), 16, 2, 8)
            .expect("run limits should validate"),
    );
    runs.finish(
        &fixture.lease,
        crate::AiRunCompletion::new(
            AiRunState::Failed,
            "provider_failed",
            Some("provider_failed".to_owned()),
            None,
        )
        .expect("completion should validate"),
    )
    .await
    .expect("the parked run should finish");
    // The binding is ready for the ordinary SQL bucket in the same
    // transaction, so no per-row run read is needed to find it.
    let binding =
        AiProviderSessionBindingRecord::find_by_id(&fixture.database, &fixture.binding_id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        binding.state,
        AiProviderSessionState::CleanupRequired.as_str()
    );
    assert_eq!(
        binding.cleanup_reason_code.as_deref(),
        Some("provider_session_parked_wait_closed")
    );
    assert_eq!(binding.last_run_id, Some(fixture.lease.run_id().0));
    assert!(binding.claimed_run_id.is_none());
    // A fresh service instance, as after a restart, claims it.
    let cleanup = service_with_host_policy(&fixture)
        .claim_cleanup("closed-park-cleaner")
        .await
        .expect("cleanup scan should succeed")
        .expect("the closed run's provider session should be claimed");
    assert_eq!(cleanup.binding_id(), fixture.binding_id);
}

#[tokio::test]
async fn a_malformed_cleanup_row_is_quarantined_and_audited() {
    for host_policy in [false, true] {
        malformed_cleanup_row_is_quarantined(host_policy).await;
    }
}

async fn malformed_cleanup_row_is_quarantined(host_policy: bool) {
    let fixture = parked_wait_fixture().await;
    let service = if host_policy {
        service_with_host_policy(&fixture)
    } else {
        fixture.service.clone()
    };
    let template =
        AiProviderSessionBindingRecord::find_by_id(&fixture.database, &fixture.binding_id)
            .await
            .unwrap()
            .unwrap();
    AiProviderSessionBindingRecord::delete_by_id(&fixture.database, &fixture.binding_id)
        .await
        .unwrap();
    // A ready cleanup row that fails validation (no cursor) sorts
    // ahead of a valid one.
    let malformed = Uuid::from_u128(1);
    let mut broken = binding_like(
        &template,
        malformed,
        AiProviderSessionState::CleanupRequired,
    );
    broken.protected_cursor = None;
    broken.cleanup_next_attempt_at = Some(0);
    broken.cleanup_reason_code = Some("provider_session_expired".to_owned());
    AiProviderSessionBindingRecord::insert(&fixture.database, broken)
        .await
        .unwrap();
    let valid = Uuid::from_u128(2);
    let mut ready = binding_like(&template, valid, AiProviderSessionState::CleanupRequired);
    ready.cleanup_next_attempt_at = Some(0);
    ready.cleanup_reason_code = Some("provider_session_expired".to_owned());
    AiProviderSessionBindingRecord::insert(&fixture.database, ready)
        .await
        .unwrap();
    let cleanup = service
        .claim_cleanup("malformed-row-cleaner")
        .await
        .expect("a malformed row must not fail the scan")
        .expect("the valid row should be claimed");
    assert_eq!(cleanup.binding_id(), valid);
    let quarantined = AiProviderSessionBindingRecord::find_by_id(&fixture.database, &malformed)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        quarantined.state,
        AiProviderSessionState::CleanupExhausted.as_str()
    );
    assert_eq!(
        quarantined.cleanup_reason_code.as_deref(),
        Some("provider_session_state_invalid")
    );
    let audits = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiAuditEventRecord>()
                    .limit(100)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .unwrap();
    assert!(audits.iter().any(|audit| {
        audit.action == "ai.provider_session.cleanup_quarantined"
            && audit.resource_reference == malformed.to_string()
    }));
    // The quarantined row is never scanned again.
    assert!(
        service
            .claim_cleanup("malformed-row-cleaner")
            .await
            .expect("scan should succeed")
            .is_none()
    );
}

#[tokio::test]
async fn unexpired_bindings_cannot_hide_a_ready_cleanup_row() {
    let fixture = parked_wait_fixture().await;
    let template =
        AiProviderSessionBindingRecord::find_by_id(&fixture.database, &fixture.binding_id)
            .await
            .unwrap()
            .unwrap();
    AiProviderSessionBindingRecord::delete_by_id(&fixture.database, &fixture.binding_id)
        .await
        .unwrap();
    let insert = |id: Uuid, state: AiProviderSessionState| {
        let template = template.clone();
        let database = fixture.database.clone();
        async move {
            let cleanup = state == AiProviderSessionState::CleanupRequired;
            AiProviderSessionBindingRecord::insert(
                &database,
                CreateAiProviderSessionBindingRecordInput {
                    id,
                    session_id: Uuid::new_v4(),
                    owner_principal_kind: template.owner_principal_kind,
                    owner_subject: template.owner_subject,
                    principal_reference: template.principal_reference,
                    scope_key: template.scope_key,
                    scope_kind: template.scope_kind,
                    scope_id: template.scope_id,
                    tenant_id: template.tenant_id,
                    provider_kind: template.provider_kind,
                    provider_profile_id: template.provider_profile_id,
                    provider_model: template.provider_model,
                    registration_fingerprint: template.registration_fingerprint,
                    protocol_version: template.protocol_version,
                    policy_fingerprint: template.policy_fingerprint,
                    cursor_kind: template.cursor_kind,
                    cursor_fingerprint: template.cursor_fingerprint,
                    installed_offering_fingerprint: None,
                    protected_cursor: template.protected_cursor,
                    through_message_sequence: 0,
                    transcript_fingerprint: template.transcript_fingerprint,
                    last_run_id: None,
                    last_assistant_message_id: None,
                    state: state.as_str().to_owned(),
                    claimed_run_id: None,
                    claimed_attempt_id: None,
                    claimed_run_lease_generation: None,
                    claim_owner: None,
                    claim_generation: 1,
                    claim_expires_at: None,
                    parked_wait_kind: None,
                    parked_wait_id: None,
                    park_generation: 0,
                    parked_source_checkpoint_id: None,
                    parked_source_checkpoint_fingerprint: None,
                    parked_checkpoint_id: None,
                    parked_checkpoint_fingerprint: None,
                    parked_continuation_fingerprint: None,
                    parked_confirmed_at: None,
                    parked_expires_at: None,
                    parked_reclaimed_at: None,
                    provider_expires_at: None,
                    idle_expires_at: template.idle_expires_at,
                    absolute_expires_at: template.absolute_expires_at,
                    cleanup_owner: None,
                    cleanup_generation: 0,
                    cleanup_lease_expires_at: None,
                    cleanup_retry_count: 0,
                    cleanup_next_attempt_at: cleanup.then_some(0),
                    cleanup_reason_code: cleanup.then(|| "provider_session_expired".to_owned()),
                    provider_absence_observed_at: None,
                },
            )
            .await
            .expect("binding should insert");
        }
    };
    // A full window of idle, unexpired bindings sorts ahead of the
    // ready row by update time and primary key.
    for index in 0..AiProviderSessionLimits::default().maximum_candidate_scan() {
        insert(
            Uuid::from_u128(index as u128 + 1),
            AiProviderSessionState::Active,
        )
        .await;
    }
    let ready = Uuid::from_u128(u128::MAX);
    insert(ready, AiProviderSessionState::CleanupRequired).await;
    let cleanup = fixture
        .service
        .claim_cleanup("starvation-cleaner")
        .await
        .expect("cleanup scan should succeed")
        .expect("the ready cleanup row must be claimed");
    assert_eq!(cleanup.binding_id(), ready);
}

#[test]
fn protected_cursor_payload_rejects_unknown_fields() {
    let value = serde_json::json!({
        "formatVersion": 1,
        "cursorKind": "codex.thread",
        "cursor": "thread-1",
        "bindingHash": "a".repeat(64),
        "unexpected": true,
    });
    assert!(serde_json::from_value::<ProtectedProviderSessionCursor>(value).is_err());
}

#[test]
fn reason_codes_are_log_safe() {
    assert!(validate_reason_code("provider_session_cancelled").is_ok());
    assert!(validate_reason_code("contains secret text").is_err());
    assert!(validate_reason_code("line\nbreak").is_err());
}

#[test]
fn cursor_binding_hash_covers_session_owner_scope_and_runtime() {
    let binding_id = Uuid::new_v4();
    let session_id = AiSessionId(Uuid::new_v4());
    let scope = AiScope::new("workspace", "workspace-1").with_tenant_id("tenant-1");
    let descriptor = AiProviderSessionDescriptor::new(
        crate::ProviderKind::LocalHarness,
        "local-reviewed",
        "reviewed-model",
        "a".repeat(64),
        "codex-app-server/v1",
        "b".repeat(64),
    )
    .expect("descriptor should validate");
    let base = binding_hash(
        binding_id,
        session_id,
        "user",
        "owner-1",
        &scope,
        &descriptor,
        &"c".repeat(64),
    )
    .expect("binding should hash");
    let other_owner = binding_hash(
        binding_id,
        session_id,
        "user",
        "owner-2",
        &scope,
        &descriptor,
        &"c".repeat(64),
    )
    .expect("binding should hash");
    let other_session = binding_hash(
        binding_id,
        AiSessionId(Uuid::new_v4()),
        "user",
        "owner-1",
        &scope,
        &descriptor,
        &"c".repeat(64),
    )
    .expect("binding should hash");
    assert_ne!(base, other_owner);
    assert_ne!(base, other_session);
}
