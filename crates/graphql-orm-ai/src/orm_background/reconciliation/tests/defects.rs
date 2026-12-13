//! Submissions with a stored defect, beside valid ones.

use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::TransactionError;

use super::super::defect::{MAXIMUM_CONSECUTIVE_REFUSALS, PassFailures, PostponeReason};
use super::super::queue::{QueueCandidate, QueuePass};
use super::*;
use crate::AiError;
use crate::persistence::{AiAuditEventRecord, AiAuditEventRecordWhereInput};

const POSTPONED: &str = "postpone_provider_background_reconciliation";
const CLAIM_INVALID: &str = "background_submission_claim_invalid";
const EXPIRY_INVALID: &str = "background_submission_expiry_invalid";
pub(super) const SESSION_ENDED: &str = "background_submission_session_ended";
/// Far enough ahead that no test reaches it by waiting for another check.
pub(super) const LATER: i64 = NOW + 100_000;

/// A stored defect of one submission.
#[derive(Clone, Copy, Debug)]
enum Defect {
    /// More retries than the host now allows.
    RetryCeiling,
    /// The stored facts no longer hash to the submission's identity.
    Identity,
    MissingSession,
    UnreadablePrincipal,
    /// Purged: it takes no further events.
    DeletedSession,
    SupersededAttempt,
    ReleasedBudget,
    MissingEgress,
    ExhaustedGeneration,
    /// Only the terminal event of an expiry needs the session's stream.
    BrokenStream,
}

impl Defect {
    const CLAIM: [Self; 9] = [
        Self::RetryCeiling,
        Self::Identity,
        Self::MissingSession,
        Self::UnreadablePrincipal,
        Self::DeletedSession,
        Self::SupersededAttempt,
        Self::ReleasedBudget,
        Self::MissingEgress,
        Self::ExhaustedGeneration,
    ];
    const EXPIRY: [Self; 9] = [
        Self::RetryCeiling,
        Self::Identity,
        Self::MissingSession,
        Self::UnreadablePrincipal,
        Self::DeletedSession,
        Self::SupersededAttempt,
        Self::ReleasedBudget,
        Self::MissingEgress,
        Self::BrokenStream,
    ];

    /// Whether the pass can prove the defect. SQL Server reports no state of its
    /// row security, so there a row that was not found may be hidden.
    fn is_proved(self) -> bool {
        !(cfg!(feature = "_mssql") && matches!(self, Self::MissingSession | Self::MissingEgress))
    }
}

impl Queue {
    /// Seeds a due submission that waits `due` seconds already, with its
    /// deadline at `deadline`.
    pub(super) async fn seed_due(&self, due: i64, deadline: i64) -> Seeded {
        let seeded = self.seed().await;
        self.set_times(
            &seeded,
            Times {
                created_at: NOW - 300,
                next_attempt_at: Some(NOW - due),
                deadline: Some(deadline),
            },
        )
        .await;
        seeded
    }

    pub(super) async fn set_submission(&self, seeded: &Seeded, assignment: &str) {
        self.execute(&format!(
            "UPDATE {SUBMISSIONS} SET {assignment} WHERE submission_key = '{}'",
            seeded.submission_key
        ))
        .await;
    }

    /// Runs `statement` on the row that `seeded` names in `column`.
    pub(super) async fn change_linked(&self, seeded: &Seeded, column: &str, statement: &str) {
        self.execute(&format!(
            "{statement} WHERE id = (SELECT {column} FROM {SUBMISSIONS} \
             WHERE submission_key = '{}')",
            seeded.submission_key
        ))
        .await;
    }

    async fn inject(&self, seeded: &Seeded, defect: Defect) {
        let (column, statement) = match defect {
            Defect::RetryCeiling => {
                return self
                    .set_submission(
                        seeded,
                        "reconciliation_retry_count = 20, reconciliation_generation = 20",
                    )
                    .await;
            }
            Defect::Identity => {
                return self
                    .set_submission(seeded, "provider_model = 'another-model'")
                    .await;
            }
            Defect::ExhaustedGeneration => {
                return self
                    .set_submission(
                        seeded,
                        "reconciliation_retry_count = 1, \
                         reconciliation_generation = 9223372036854775807",
                    )
                    .await;
            }
            // Moves the binding instead of deleting the session, which other rows
            // reference.
            Defect::MissingSession => {
                return self
                    .set_submission(seeded, "session_id = budget_reservation_id")
                    .await;
            }
            Defect::MissingEgress => {
                return self
                    .set_submission(seeded, "egress_decision_id = budget_reservation_id")
                    .await;
            }
            Defect::UnreadablePrincipal => (
                "run_id",
                "UPDATE graphql_orm_ai_runs SET principal_reference = '{}'",
            ),
            Defect::DeletedSession => (
                "session_id",
                "UPDATE graphql_orm_ai_sessions SET state = 'deleted', deleted_at = 1800000000",
            ),
            Defect::BrokenStream => (
                "session_id",
                "UPDATE graphql_orm_ai_sessions SET stream_head = -1",
            ),
            Defect::SupersededAttempt => (
                "run_id",
                "UPDATE graphql_orm_ai_runs SET lease_generation = 2",
            ),
            Defect::ReleasedBudget => (
                "budget_reservation_id",
                "UPDATE graphql_orm_ai_budget_reservations SET state = 'released'",
            ),
        };
        self.change_linked(seeded, column, statement).await;
    }

    /// Reason and actor of every postponement audited for `seeded`.
    pub(super) async fn postponements(&self, seeded: &Seeded) -> Vec<(String, String)> {
        self.audits(seeded, POSTPONED).await
    }

    /// Reason and actor of every audit of `action` for `seeded`.
    pub(super) async fn audits(
        &self,
        seeded: &Seeded,
        action: &'static str,
    ) -> Vec<(String, String)> {
        let reference = seeded.id.to_string();
        self.database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<AiAuditEventRecord>()
                        .filter(AiAuditEventRecordWhereInput {
                            action: Some(StringFilter {
                                eq: Some(action.to_owned()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .limit(100)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("audit rows should query")
            .into_iter()
            .filter(|audit| audit.resource_reference == reference)
            .map(|audit| {
                assert_eq!(audit.resource_kind, "ai_provider_background_submission");
                let outcome = if action == POSTPONED {
                    "failed"
                } else {
                    "recovery_required"
                };
                assert_eq!(audit.outcome, outcome);
                (audit.reason_code, audit.actor_subject)
            })
            .collect()
    }

    /// Asserts what a pass that failed with `defect` left behind: a postponed
    /// and audited submission, or one that only moved behind the others.
    async fn assert_set_aside(
        &self,
        defect: Defect,
        seeded: &Seeded,
        before: &AiProviderBackgroundSubmissionRecord,
        audit: (&str, &str),
    ) {
        let (examine_after, audits) = if defect.is_proved() {
            (
                NOW + RETRY_DELAY,
                vec![(audit.0.to_owned(), audit.1.to_owned())],
            )
        } else {
            (NOW, Vec::new())
        };
        self.assert_postponed(seeded, before, examine_after).await;
        assert_eq!(self.postponements(seeded).await, audits, "{defect:?}");
    }

    /// Asserts that only the postponement columns of `before` changed.
    async fn assert_postponed(
        &self,
        seeded: &Seeded,
        before: &AiProviderBackgroundSubmissionRecord,
        examine_after: i64,
    ) {
        let after = self.submission(seeded.id).await;
        assert_eq!(after.reconciliation_examine_after, examine_after);
        assert_eq!(
            AiProviderBackgroundSubmissionRecord {
                reconciliation_examine_after: before.reconciliation_examine_after,
                reconciliation_failure_kinds: before.reconciliation_failure_kinds,
                row_version: before.row_version,
                ..after
            },
            *before
        );
    }

    pub(super) async fn run_state(&self, seeded: &Seeded) -> String {
        let run_id = self.submission(seeded.id).await.run_id;
        AiRunRecord::find_by_id(&self.database, &run_id)
            .await
            .expect("run lookup should succeed")
            .expect("run should exist")
            .state
    }
}

pub(super) async fn claimed(
    service: &OrmAiOpenAiBackgroundReconciliationService,
    worker: &str,
) -> Option<Uuid> {
    service
        .claim_next(worker)
        .await
        .expect("the claim pass should succeed")
        .map(|claim| claim.submission_id())
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_background_claim_passes_every_defective_older_submission() {
    let queue = Queue::new().await;
    let mut defective = Vec::new();
    for (position, defect) in Defect::CLAIM.into_iter().enumerate() {
        let seeded = queue.seed_due(150 - position as i64, LATER).await;
        queue.inject(&seeded, defect).await;
        let before = queue.submission(seeded.id).await;
        defective.push((defect, seeded, before));
    }
    let valid = [
        queue.seed_due(20, LATER).await,
        queue.seed_due(10, LATER).await,
    ];

    // One pass reaches the valid submission behind all of them.
    let service = queue.service(64);
    assert_eq!(claimed(&service, "reconciler").await, Some(valid[0].id));
    for (defect, seeded, before) in &defective {
        queue
            .assert_set_aside(*defect, seeded, before, (CLAIM_INVALID, "reconciler"))
            .await;
    }
    assert_eq!(claimed(&service, "reconciler").await, Some(valid[1].id));
    // Postponed submissions are not due again yet, but refused ones are.
    let rest = service.claim_next("reconciler").await;
    if Defect::CLAIM.into_iter().all(Defect::is_proved) {
        assert!(rest.expect("the claim pass should succeed").is_none());
    } else {
        assert!(matches!(rest, Err(AiError::PersistenceFailed)));
    }
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_background_expiry_passes_every_defective_older_submission() {
    let queue = Queue::new().await;
    let mut defective = Vec::new();
    for (position, defect) in Defect::EXPIRY.into_iter().enumerate() {
        let seeded = queue.seed_due(150, NOW - 100 + position as i64).await;
        queue.inject(&seeded, defect).await;
        let before = queue.submission(seeded.id).await;
        defective.push((defect, seeded, before));
    }
    let valid = [
        queue.seed_due(150, NOW - 20).await,
        queue.seed_due(150, NOW).await,
    ];

    let service = queue.service(64);
    let all_proved = Defect::EXPIRY.into_iter().all(Defect::is_proved);
    let assert_pass = |outcome: Result<usize, AiError>, closed: usize| {
        if all_proved {
            assert_eq!(outcome.expect("expiry should run"), closed);
        } else {
            assert!(matches!(outcome, Err(AiError::PersistenceFailed)));
        }
    };
    assert_pass(service.close_expired().await, valid.len());
    for seeded in &valid {
        assert_eq!(queue.submission(seeded.id).await.state, "recovery_required");
    }
    for (defect, seeded, before) in &defective {
        queue
            .assert_set_aside(
                *defect,
                seeded,
                before,
                (EXPIRY_INVALID, "provider-background"),
            )
            .await;
        assert_eq!(
            queue.run_state(seeded).await,
            "waiting_provider",
            "{defect:?}"
        );
    }
    // Postponed submissions are not due again yet, but refused ones are.
    assert_pass(service.close_expired().await, 0);
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_background_receipt_defects_postpone_only_their_submission() {
    let queue = Queue::new().await;
    let defective = queue.seed_due(150, LATER).await;
    let submission = queue.submission(defective.id).await;
    let response_id = submission
        .provider_response_id
        .clone()
        .expect("accepted submission should name its response");
    let (receipt_key, id) =
        crate::providers::webhook_receipt_identity("queue-profile", "evt_defective");
    crate::orm_webhooks::with_provider_webhook_receipt_policy(
        queue.database.clone(),
        crate::AiTrustedWorkerEntityFallback::Deny,
    )
    .transaction(TransactionMode::StateMachine, move |tx| {
        Box::pin(async move {
            tx.insert::<AiProviderWebhookReceiptRecord>(CreateAiProviderWebhookReceiptRecordInput {
                id,
                receipt_key,
                provider_kind: "openai".to_owned(),
                provider_profile_id: "queue-profile".to_owned(),
                provider_event_id: "evt_defective".to_owned(),
                provider_event_kind: "response_completed".to_owned(),
                provider_created_at: NOW - 100,
                provider_response_id: Some(response_id),
                run_id: None,
                attempt_id: None,
                signature_verified: false,
                state: "pending_reconciliation".to_owned(),
                safe_error_code: None,
                received_at: NOW,
                processed_at: None,
            })
            .await
            .map_err(OrmPublicError::from)
        })
    })
    .await
    .expect("receipt should insert");
    let valid = queue.seed_due(10, LATER).await;

    // The receipt is checked after the claim was written, so this also proves
    // that the refused claim rolled back.
    assert_eq!(
        claimed(&queue.service(64), "reconciler").await,
        Some(valid.id)
    );
    queue
        .assert_postponed(&defective, &submission, NOW + RETRY_DELAY)
        .await;
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_more_defective_submissions_than_the_window_do_not_fill_it() {
    const WINDOW: usize = 2;
    const DEFECTIVE: usize = 5;
    let queue = Queue::new().await;
    for position in 0..DEFECTIVE as i64 {
        let claim = queue.seed_due(150 - position, LATER).await;
        queue.inject(&claim, Defect::RetryCeiling).await;
        let expiry = queue.seed_due(150, NOW - 100 + position).await;
        queue.inject(&expiry, Defect::RetryCeiling).await;
    }
    let valid = queue.seed_due(10, LATER).await;
    let expired = queue.seed_due(150, NOW).await;

    // Passes that find only defective submissions report it.
    let service = queue.service(WINDOW);
    for _ in 0..DEFECTIVE / WINDOW {
        assert!(matches!(
            service.claim_next("reconciler").await,
            Err(AiError::PersistenceFailed)
        ));
        assert!(matches!(
            service.close_expired().await,
            Err(AiError::PersistenceFailed)
        ));
    }
    assert_eq!(claimed(&service, "reconciler").await, Some(valid.id));
    assert_eq!(service.close_expired().await.expect("expiry should run"), 1);
    assert_eq!(
        queue.submission(expired.id).await.state,
        "recovery_required"
    );

    // Once every one of them is due for another check, they still take no
    // place from submissions without a known defect.
    let valid = queue.seed_due(5, LATER).await;
    let expired = queue.seed_due(150, NOW).await;
    let service = queue.service_at(NOW + RETRY_DELAY, WINDOW, MAXIMUM_RETRIES);
    assert_eq!(claimed(&service, "reconciler").await, Some(valid.id));
    assert_eq!(service.close_expired().await.expect("expiry should run"), 1);
    assert_eq!(
        queue.submission(expired.id).await.state,
        "recovery_required"
    );
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_corrected_retry_ceiling_reaches_the_submission_again() {
    let queue = Queue::new().await;
    let pending = queue.seed_due(150, LATER).await;
    let expired = queue.seed_due(150, NOW).await;
    for seeded in [&pending, &expired] {
        queue.inject(seeded, Defect::RetryCeiling).await;
    }
    // A lowered ceiling. Both submissions are healthy under the old one.
    let lowered = queue.service(1);
    assert!(lowered.claim_next("reconciler").await.is_err());
    assert!(lowered.close_expired().await.is_err());

    let early = queue.service_at(NOW + RETRY_DELAY - 1, 1, 100);
    assert_eq!(claimed(&early, "reconciler").await, None);
    assert_eq!(early.close_expired().await.expect("expiry should run"), 0);

    // New submissions keep arriving. They cannot hold back the next check:
    // what becomes due after it also comes after it.
    let next = NOW + RETRY_DELAY + 1;
    for _ in 0..3 {
        queue.seed_due(NOW - next, LATER).await;
        queue.seed_due(150, next).await;
    }
    let corrected = queue.service_at(next, 1, 100);
    assert_eq!(claimed(&corrected, "reconciler").await, Some(pending.id));
    let record = queue.submission(pending.id).await;
    assert_eq!(record.state, "reconciling");
    assert_eq!(record.reconciliation_generation, 21);
    assert_eq!(record.reconciliation_examine_after, 0);
    assert_eq!(record.reconciliation_failure_kinds, 0);

    assert_eq!(
        corrected.close_expired().await.expect("expiry should run"),
        2
    );
    let record = queue.submission(expired.id).await;
    assert_eq!(record.state, "recovery_required");
    assert_eq!(record.reconciliation_examine_after, 0);
    assert_eq!(record.reconciliation_failure_kinds, 0);
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_one_defect_is_audited_once_per_kind_across_restarts_and_its_deadline() {
    let queue = Queue::new().await;
    let deadline = NOW + 3 * RETRY_DELAY + 10;
    let defective = queue.seed_due(150, deadline).await;
    queue.inject(&defective, Defect::RetryCeiling).await;
    let claim_audit = (CLAIM_INVALID.to_owned(), "reconciler-0".to_owned());

    for pass in 0..4 {
        let now = NOW + pass * RETRY_DELAY;
        let service = queue.service_at(now, 8, MAXIMUM_RETRIES);
        assert!(
            service
                .claim_next(&format!("reconciler-{pass}"))
                .await
                .is_err()
        );
        assert_eq!(
            queue
                .submission(defective.id)
                .await
                .reconciliation_examine_after,
            (now + RETRY_DELAY).min(deadline),
            "a failed claim never hides the submission from expiry"
        );
        assert_eq!(
            queue.postponements(&defective).await,
            std::slice::from_ref(&claim_audit)
        );
    }
    for pass in 0..4 {
        let now = deadline + pass * RETRY_DELAY;
        let service = queue.service_at(now, 8, MAXIMUM_RETRIES);
        assert_eq!(claimed(&service, "reconciler").await, None);
        assert!(service.close_expired().await.is_err());
        let mut audits = queue.postponements(&defective).await;
        audits.sort();
        assert_eq!(
            audits,
            [
                claim_audit.clone(),
                (EXPIRY_INVALID.to_owned(), "provider-background".to_owned()),
            ]
        );
    }
    let record = queue.submission(defective.id).await;
    assert_eq!(record.state, "waiting_provider");
    assert_eq!(queue.run_state(&defective).await, "waiting_provider");
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_systemic_failures_fail_the_pass_and_postpone_nothing() {
    async fn assert_untouched(queue: &Queue, before: &[AiProviderBackgroundSubmissionRecord]) {
        for record in before {
            assert_eq!(queue.submission(record.id).await, *record);
        }
    }
    /// A refused row may have moved behind the others, but is still due.
    async fn assert_not_postponed(queue: &Queue, before: &[AiProviderBackgroundSubmissionRecord]) {
        for record in before {
            let after = queue.submission(record.id).await;
            assert!(after.reconciliation_examine_after <= NOW);
            assert_eq!(
                AiProviderBackgroundSubmissionRecord {
                    reconciliation_examine_after: record.reconciliation_examine_after,
                    row_version: record.row_version,
                    ..after
                },
                *record
            );
        }
    }

    let queue = Queue::new().await;
    let mut before = Vec::new();
    for deadline in [LATER, NOW] {
        let defective = queue.seed_due(150, deadline).await;
        queue.inject(&defective, Defect::RetryCeiling).await;
        let valid = queue.seed_due(10, deadline).await;
        for seeded in [defective, valid] {
            before.push(queue.submission(seeded.id).await);
        }
    }
    let service = queue.service(8);

    // The epoch was lost: neither defective nor valid rows are touched.
    let set_epoch = |state: &str| {
        format!(
            "UPDATE graphql_orm_ai_runtime_recovery SET state = '{state}' WHERE epoch_sequence = 1"
        )
    };
    queue.execute(&set_epoch("restore_closed")).await;
    assert!(matches!(
        service.claim_next("reconciler").await,
        Err(AiError::RuntimeNotReady)
    ));
    assert!(matches!(
        service.close_expired().await,
        Err(AiError::RuntimeNotReady)
    ));
    assert_untouched(&queue, &before).await;
    queue.execute(&set_epoch("live")).await;

    // A postponement that cannot be audited is not written either.
    let rename = |from: &str, to: &str| {
        if cfg!(feature = "_mssql") {
            format!("EXEC sp_rename '{from}', '{to}'")
        } else {
            format!("ALTER TABLE {from} RENAME TO {to}")
        }
    };
    let audits = "graphql_orm_ai_audit_events";
    queue.execute(&rename(audits, "unavailable")).await;
    assert!(matches!(
        service.claim_next("reconciler").await,
        Err(AiError::PersistenceFailed)
    ));
    assert!(matches!(
        service.close_expired().await,
        Err(AiError::PersistenceFailed)
    ));
    assert_not_postponed(&queue, &before).await;
    queue.execute(&rename("unavailable", audits)).await;

    // A support table cannot be read: that says nothing about a valid row.
    for seeded in [&before[0], &before[2]] {
        queue
            .execute(&format!(
                "UPDATE {SUBMISSIONS} SET reconciliation_examine_after = {LATER} \
                 WHERE submission_key = '{}'",
                seeded.submission_key
            ))
            .await;
    }
    let valid = [before[1].clone(), before[3].clone()];
    let egress = "graphql_orm_ai_egress_events";
    queue.execute(&rename(egress, "unavailable")).await;
    assert!(matches!(
        service.claim_next("reconciler").await,
        Err(AiError::PersistenceFailed)
    ));
    assert!(matches!(
        service.close_expired().await,
        Err(AiError::PersistenceFailed)
    ));
    assert_not_postponed(&queue, &valid).await;
    queue.execute(&rename("unavailable", egress)).await;

    // With the cause gone, the next pass handles the same rows.
    assert_eq!(claimed(&service, "reconciler").await, Some(valid[0].id));
    assert_eq!(service.close_expired().await.expect("expiry should run"), 1);
}

/// A failure that lasts refuses every submission. Each pass then tries and
/// moves back only a few of them, and the next pass takes others.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_lasting_failure_ends_each_pass_after_a_few_submissions() {
    let queue = Queue::new().await;
    let mut due = Vec::new();
    let mut expired = Vec::new();
    for position in 0..3 * MAXIMUM_CONSECUTIVE_REFUSALS as i64 {
        due.push(queue.seed_due(150 - position, LATER).await);
        expired.push(queue.seed_due(150, NOW - 100 + position).await);
    }
    let rename = |from: &str, to: &str| {
        if cfg!(feature = "_mssql") {
            format!("EXEC sp_rename '{from}', '{to}'")
        } else {
            format!("ALTER TABLE {from} RENAME TO {to}")
        }
    };
    let egress = "graphql_orm_ai_egress_events";
    queue.execute(&rename(egress, "unavailable")).await;
    let service = queue.service(64);
    for pass in 1..=3 {
        assert!(matches!(
            service.claim_next("reconciler").await,
            Err(AiError::PersistenceFailed)
        ));
        assert!(matches!(
            service.close_expired().await,
            Err(AiError::PersistenceFailed)
        ));
        for seeded in [&due, &expired] {
            for (position, seeded) in seeded.iter().enumerate() {
                let record = queue.submission(seeded.id).await;
                let tried = position < pass * MAXIMUM_CONSECUTIVE_REFUSALS;
                assert_eq!(
                    record.reconciliation_examine_after,
                    if tried { NOW } else { 0 },
                    "submission {position} after pass {pass}"
                );
                // The tests seed version 1, and each pass may write once.
                assert_eq!(record.row_version, 1 + i64::from(tried));
            }
        }
    }
    queue.execute(&rename("unavailable", egress)).await;
    assert_eq!(claimed(&service, "reconciler").await, Some(due[0].id));
    assert_eq!(
        service.close_expired().await.expect("expiry should run"),
        expired.len()
    );
}

/// With no defective row, only the epoch checks of the scan and of the claim
/// or close itself can refuse: nothing is postponed.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_closed_epoch_refuses_healthy_submissions() {
    let queue = Queue::new().await;
    let due = queue.seed_due(150, LATER).await;
    let expired = queue.seed_due(150, NOW).await;
    let before = [
        queue.submission(due.id).await,
        queue.submission(expired.id).await,
    ];
    queue
        .execute("UPDATE graphql_orm_ai_runtime_recovery SET state = 'restore_closed'")
        .await;

    let service = queue.service(8);
    assert!(matches!(
        service.claim_next("reconciler").await,
        Err(AiError::RuntimeNotReady)
    ));
    assert!(matches!(
        service.close_expired().await,
        Err(AiError::RuntimeNotReady)
    ));
    // The epoch can also close between the scan and the candidate.
    let now = OffsetDateTime::from_unix_timestamp(NOW).expect("test time should be valid");
    for record in &before {
        let candidate = QueueCandidate {
            submission_id: record.id,
            row_version: record.row_version,
        };
        let (pass, refused) = if record.id == due.id {
            let claim = service
                .claim_candidate_once("reconciler".to_owned(), candidate, now)
                .await;
            (QueuePass::Claim, claim.map(|claim| claim.is_some()))
        } else {
            let closed = service.close_candidate_once(candidate, now).await;
            (QueuePass::Expiry, closed)
        };
        let error = refused.expect_err("a closed epoch refuses the candidate");
        let mut failures = PassFailures::default();
        // That ends the pass instead of trying the next candidate.
        assert!(matches!(
            service
                .set_aside(pass, candidate, "reconciler", now, error, &mut failures)
                .await,
            Err(AiError::RuntimeNotReady)
        ));
        assert_eq!(queue.submission(record.id).await, *record);
    }

    // An empty queue does not hide it either.
    queue
        .execute(&format!("UPDATE {SUBMISSIONS} SET state = 'completed'"))
        .await;
    assert!(matches!(
        service.claim_next("reconciler").await,
        Err(AiError::RuntimeNotReady)
    ));
    assert!(matches!(
        service.close_expired().await,
        Err(AiError::RuntimeNotReady)
    ));
}

/// Waiting and reclaimable submissions are separate scans on SQLite and
/// PostgreSQL, and so are postponed ones everywhere. A window of one shows the
/// order in which a pass merges them.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_both_live_states_share_one_due_order() {
    let queue = Queue::new().await;
    let mut due = Vec::new();
    let mut expired = Vec::new();
    for position in 0..6 {
        for (deadlines, seeded) in [
            (false, queue.seed_due(60 - position, LATER).await),
            (true, queue.seed_due(150, NOW - 60 + position).await),
        ] {
            if position % 2 == 0 {
                queue
                    .set_submission(
                        &seeded,
                        "state = 'reconciling', reconciliation_owner = 'lost-worker', \
                         reconciliation_generation = 1, \
                         reconciliation_lease_expires_at = reconciliation_next_attempt_at",
                    )
                    .await;
            }
            // Two later ones, one of each state, are due for another check.
            if position == 3 || position == 4 {
                queue
                    .set_submission(&seeded, "reconciliation_examine_after = 1")
                    .await;
            }
            if deadlines {
                expired.push(seeded);
            } else {
                due.push(seeded);
            }
        }
    }

    let service = queue.service(1);
    // The postponed class has its own place, so a pass compares the head of
    // both classes: here 0 before 3, and at last 4 before 5.
    for expected in &due {
        assert_eq!(claimed(&service, "reconciler").await, Some(expected.id));
    }
    assert_eq!(claimed(&service, "reconciler").await, None);

    // One of each class closes in a pass, so each pass takes the oldest.
    let mut closed = Vec::new();
    for count in [2, 2, 1, 1] {
        assert_eq!(
            service.close_expired().await.expect("expiry should run"),
            count
        );
        let mut states = Vec::new();
        for seeded in &expired {
            states.push(queue.submission(seeded.id).await.state == "recovery_required");
        }
        closed.push(states);
    }
    assert_eq!(
        closed,
        [
            [true, false, false, true, false, false],
            [true, true, false, true, true, false],
            [true, true, true, true, true, false],
            [true; 6],
        ]
    );
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_concurrent_workers_share_valid_submissions_and_audit_a_defect_once() {
    let queue = Queue::new().await;
    let defective = queue.seed_due(150, LATER).await;
    queue.inject(&defective, Defect::RetryCeiling).await;
    let expired_defective = queue.seed_due(150, NOW - 50).await;
    queue.inject(&expired_defective, Defect::RetryCeiling).await;
    let mut expected = Vec::new();
    for due in [40, 30, 20, 10] {
        expected.push(queue.seed_due(due, LATER).await.id);
        queue.seed_due(150, NOW).await;
    }

    let workers = [queue.service(8), queue.service(8)];
    let mut claims = Vec::new();
    let mut closed = 0;
    // A worker that loses every race finds nothing, so repeat the round.
    for _ in 0..8 {
        let (first, second) = tokio::join!(
            workers[0].claim_next("reconciler-a"),
            workers[1].claim_next("reconciler-b"),
        );
        for claim in [first, second] {
            claims.extend(claim.ok().flatten().map(|claim| claim.submission_id()));
        }
        let (first, second) = tokio::join!(workers[0].close_expired(), workers[1].close_expired());
        for count in [first, second] {
            closed += count.unwrap_or_default();
        }
    }
    claims.sort();
    expected.sort();
    assert_eq!(claims, expected, "each submission is claimed exactly once");
    assert_eq!(closed, 4, "each submission is closed exactly once");
    for seeded in [&defective, &expired_defective] {
        assert_eq!(queue.postponements(seeded).await.len(), 1);
        assert_eq!(queue.submission(seeded.id).await.state, "waiting_provider");
    }
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_submission_changed_since_the_scan_is_not_postponed() {
    let queue = Queue::new().await;
    let seeded = queue.seed_due(150, LATER).await;
    let scanned = queue.submission(seeded.id).await;
    let candidate = QueueCandidate {
        submission_id: scanned.id,
        row_version: scanned.row_version,
    };
    let service = queue.service(8);
    let now = OffsetDateTime::from_unix_timestamp(NOW).expect("test time should be valid");
    // Changed, but still due: perhaps the change was the repair.
    queue
        .set_submission(&seeded, "row_version = row_version + 1")
        .await;
    let repaired = queue.submission(seeded.id).await;
    service
        .postpone_submission(
            QueuePass::Claim,
            PostponeReason::ClaimInvalid,
            candidate,
            "late-worker",
            now,
        )
        .await
        .expect("a lost race is not an error");
    assert_eq!(queue.submission(seeded.id).await, repaired);

    assert_eq!(claimed(&service, "reconciler").await, Some(seeded.id));
    let claimed = queue.submission(seeded.id).await;
    for (pass, row_version) in [
        (QueuePass::Claim, scanned.row_version),
        // The live claim is refused even with its current version.
        (QueuePass::Claim, claimed.row_version),
        (QueuePass::Expiry, claimed.row_version),
    ] {
        service
            .postpone_submission(
                pass,
                PostponeReason::ClaimInvalid,
                QueueCandidate {
                    row_version,
                    ..candidate
                },
                "late-worker",
                now,
            )
            .await
            .expect("a lost race is not an error");
    }
    assert_eq!(queue.submission(seeded.id).await, claimed);
    assert!(queue.postponements(&seeded).await.is_empty());
}

#[test]
fn the_refusal_warning_names_the_first_error_and_no_hidden_row() {
    let mut failures = PassFailures::default();
    assert_eq!(failures.refusal_summary(), None);
    failures.refuse_missing_row();
    assert_eq!(failures.refusal_summary(), Some(("BOUND_ROW_NOT_READ", 1)));
    // A missing row must not mask another cause in the same pass.
    for code in [OrmErrorCode::Forbidden, OrmErrorCode::ServiceUnavailable] {
        failures.refuse(TransactionError::Rejected(OrmPublicError::new(code)));
    }
    assert_eq!(failures.refusal_summary(), Some(("FORBIDDEN", 3)));
    // Nor does the result say that a row is absent.
    assert!(matches!(
        failures.into_error(),
        Some(AiError::PersistenceFailed)
    ));
}

#[test]
fn only_proved_defects_count_as_invalid() {
    use super::super::super::graph::{
        is_submission_invalid, is_submission_link_missing, is_submission_session_ended,
        submission_invalid, submission_link_missing, submission_session_ended,
    };

    assert!(is_submission_session_ended(&submission_session_ended()));
    assert!(!is_submission_session_ended(&submission_invalid()));
    assert!(!is_submission_invalid(&submission_session_ended()));
    assert!(is_submission_invalid(&submission_invalid()));
    assert!(!is_submission_link_missing(&submission_invalid()));
    assert!(is_submission_link_missing(&submission_link_missing()));
    assert!(!is_submission_invalid(&submission_link_missing()));
    for code in [
        OrmErrorCode::InternalError,
        OrmErrorCode::NotFound,
        OrmErrorCode::Conflict,
        OrmErrorCode::ServiceUnavailable,
        OrmErrorCode::Forbidden,
        OrmErrorCode::ConstraintViolation,
        OrmErrorCode::AuthorizationMisconfigured,
    ] {
        assert!(!is_submission_invalid(&OrmPublicError::new(code)));
        assert!(!is_submission_link_missing(&OrmPublicError::new(code)));
        assert!(!is_submission_session_ended(&OrmPublicError::new(code)));
    }
}
