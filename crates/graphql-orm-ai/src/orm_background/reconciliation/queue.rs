//! Ordered, bounded reads of the reconciliation queue.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::Int64Filter;
use graphql_orm::graphql::orm::{MutationContext, OrderDirection, TransactionMode};
use uuid::Uuid;

use super::super::types::BackgroundSubmissionState;
use super::service::OrmAiOpenAiBackgroundReconciliationService;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::retry_transaction;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiProviderBackgroundSubmissionRecord, AiProviderBackgroundSubmissionRecordOrderField as Field,
    AiProviderBackgroundSubmissionRecordWhereInput,
};
use crate::{AiError, AiOrmBackend};

/// What a pass does with the submissions it loads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum QueuePass {
    /// Claims a due submission before its deadline.
    Claim,
    /// Closes submissions at or after their deadline.
    Expiry,
}

impl QueuePass {
    /// Whether this pass may handle `submission` at `now`.
    fn admits(self, submission: &AiProviderBackgroundSubmissionRecord, now: i64) -> bool {
        LIVE_STATES
            .iter()
            .any(|state| state.as_str() == submission.state)
            && submission.reconciliation_examine_after <= now
            && match self {
                Self::Claim => {
                    submission
                        .reconciliation_next_attempt_at
                        .is_some_and(|due| due <= now)
                        && submission
                            .reconciliation_deadline
                            .is_some_and(|deadline| deadline > now)
                }
                Self::Expiry => submission
                    .reconciliation_deadline
                    .is_some_and(|deadline| deadline <= now),
            }
    }

    /// The time this pass orders its queue by.
    fn due(self, submission: &AiProviderBackgroundSubmissionRecord) -> Option<i64> {
        match self {
            Self::Claim => submission.reconciliation_next_attempt_at,
            Self::Expiry => submission.reconciliation_deadline,
        }
    }

    /// The place of `submission` in a pass. A submission that was set aside is
    /// due again at its next check, behind everything that was due before that.
    /// Otherwise those that failed once would come first in every pass, and a
    /// pass that ends after a few refusals would never get past them.
    fn place(
        self,
        submission: &AiProviderBackgroundSubmissionRecord,
    ) -> (Option<i64>, i64, Option<i64>, i64) {
        let due = self.due(submission);
        let examine_after = submission.reconciliation_examine_after;
        (
            due.map(|due| due.max(examine_after)),
            examine_after,
            due,
            submission.created_at,
        )
    }
}

/// One scanned submission. A transaction acts on it only while the row still
/// has this version, so a row that changed since the scan waits for the next
/// pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct QueueCandidate {
    pub(super) submission_id: Uuid,
    pub(super) row_version: i64,
}

impl QueueCandidate {
    /// Reads the submission again in the caller's transaction, or returns
    /// `None` if it changed since the scan or `pass` no longer admits it.
    pub(super) async fn reload(
        self,
        tx: &mut MutationContext<'_, AiOrmBackend>,
        pass: QueuePass,
        now: i64,
    ) -> Result<Option<AiProviderBackgroundSubmissionRecord>, OrmPublicError> {
        Ok(tx
            .find_by_id::<AiProviderBackgroundSubmissionRecord>(&self.submission_id)
            .await
            .map_err(OrmPublicError::from)?
            .filter(|submission| {
                submission.row_version == self.row_version && pass.admits(submission, now)
            }))
    }
}

/// One bounded query whose order an index on this table already has, so the
/// database reads the first rows it needs instead of sorting every match.
pub(super) struct QueueScan {
    pub(super) filter: AiProviderBackgroundSubmissionRecordWhereInput,
    pub(super) order: &'static [Field],
}

const LIVE_STATES: [BackgroundSubmissionState; 2] = [
    BackgroundSubmissionState::WaitingProvider,
    BackgroundSubmissionState::Reconciling,
];

/// The filter that keeps each scan of a class to open submissions. SQLite and
/// PostgreSQL seek one state at a time and keep the index order.
///
/// SQL Server cannot have the state in an index, and a filter on it would need a
/// look at every row. One scan covers both states there: a submission in either
/// has a next-attempt time and is not reconciled. A finished one has been
/// reconciled, also one that was cancelled before 0.407.0 and kept that time,
/// or it has no next-attempt time, which every scan requires.
fn open_submissions() -> Vec<AiProviderBackgroundSubmissionRecordWhereInput> {
    #[cfg(not(feature = "_mssql"))]
    return LIVE_STATES
        .iter()
        .map(|state| AiProviderBackgroundSubmissionRecordWhereInput {
            state: Some(graphql_orm::graphql::filters::StringFilter {
                eq: Some(state.as_str().to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .collect();
    #[cfg(feature = "_mssql")]
    return vec![AiProviderBackgroundSubmissionRecordWhereInput {
        reconciled_at: Some(Int64Filter {
            is_null: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    }];
}

/// Submissions with no open defect in `[0]`, postponed ones that are due for
/// another check in `[1]`. Each class has its own window, so submissions that
/// keep failing cannot crowd out the rest, and the rest cannot keep a repaired
/// submission from its next check.
pub(super) fn queue_scans(pass: QueuePass, now: i64) -> [Vec<QueueScan>; 2] {
    let at_or_before_now = || Int64Filter {
        lte: Some(now),
        ..Default::default()
    };
    [false, true].map(|postponed| {
        open_submissions()
            .into_iter()
            .map(|open| QueueScan {
                filter: AiProviderBackgroundSubmissionRecordWhereInput {
                    reconciliation_examine_after: Some(if postponed {
                        Int64Filter {
                            gt: Some(0),
                            ..at_or_before_now()
                        }
                    } else {
                        Int64Filter {
                            eq: Some(0),
                            ..Default::default()
                        }
                    }),
                    reconciliation_next_attempt_at: match pass {
                        QueuePass::Claim => Some(at_or_before_now()),
                        // Implies the condition of SQL Server's filtered index.
                        // `IS NOT NULL` would too, but the optimizer then
                        // counts the rows it excludes as rows to look up. An
                        // open submission always has this time. One without
                        // it fails validation, so no backend closes it, but
                        // only the others postpone and report it.
                        QueuePass::Expiry => cfg!(feature = "_mssql").then(|| Int64Filter {
                            gt: Some(0),
                            ..Default::default()
                        }),
                    },
                    reconciliation_deadline: Some(match pass {
                        QueuePass::Claim => Int64Filter {
                            gt: Some(now),
                            ..Default::default()
                        },
                        QueuePass::Expiry => at_or_before_now(),
                    }),
                    ..open
                },
                order: match (pass, postponed) {
                    (QueuePass::Claim, false) => &[
                        Field::ReconciliationNextAttemptAt,
                        Field::CreatedAt,
                        Field::Id,
                    ],
                    (QueuePass::Claim, true) => &[
                        Field::ReconciliationExamineAfter,
                        Field::ReconciliationNextAttemptAt,
                        Field::CreatedAt,
                        Field::Id,
                    ],
                    (QueuePass::Expiry, false) => {
                        &[Field::ReconciliationDeadline, Field::CreatedAt, Field::Id]
                    }
                    (QueuePass::Expiry, true) => &[
                        Field::ReconciliationExamineAfter,
                        Field::ReconciliationDeadline,
                        Field::CreatedAt,
                        Field::Id,
                    ],
                },
            })
            .collect()
    })
}

impl OrmAiOpenAiBackgroundReconciliationService {
    /// Loads the submissions one pass examines, longest due first: at most one
    /// scan window of submissions with no earlier failure and one of those that
    /// were set aside and are due for another check.
    ///
    /// This only selects candidates. Each one is reloaded and validated in the
    /// transaction that handles it.
    pub(super) async fn load_queue(
        &self,
        pass: QueuePass,
        now: i64,
    ) -> Result<Vec<QueueCandidate>, AiError> {
        let maximum_scan = self.limits.maximum_candidate_scan;
        retry_transaction(self.limits.maximum_transaction_retries, || {
            self.worker_database
                .transaction(TransactionMode::Default, move |tx| {
                    Box::pin(async move {
                        crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                        let window = i64::try_from(maximum_scan)
                            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let mut queue = Vec::new();
                        for class in queue_scans(pass, now) {
                            let mut rows = Vec::new();
                            for scan in class {
                                rows.extend(
                                    tx.query::<AiProviderBackgroundSubmissionRecord>()
                                        .filter(scan.filter)
                                        .order_by_fields(
                                            scan.order
                                                .iter()
                                                .map(|field| (*field, OrderDirection::Asc)),
                                        )
                                        .internal_limit(window)
                                        .fetch_all()
                                        .await
                                        .map_err(OrmPublicError::from)?,
                                );
                            }
                            // The sorts are stable: rows that tie keep the
                            // order the database gave their IDs.
                            rows.sort_by_key(|submission| {
                                (
                                    submission.reconciliation_examine_after,
                                    pass.due(submission),
                                    submission.created_at,
                                )
                            });
                            rows.truncate(maximum_scan);
                            queue.append(&mut rows);
                        }
                        queue.sort_by_key(|submission| pass.place(submission));
                        Ok(queue
                            .into_iter()
                            .map(|submission| QueueCandidate {
                                submission_id: submission.id,
                                row_version: submission.row_version,
                            })
                            .collect())
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}
