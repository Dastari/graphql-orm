//! Claim candidate loading and its fair ordering.

use std::collections::BTreeSet;

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{IntFilter, StringFilter};
use graphql_orm::graphql::orm::{TransactionError, TransactionMode};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::persistence::{AiSubscriptionWaiterRecord, AiSubscriptionWaiterRecordWhereInput};

/// Single unified ordering key across unrotated waiting, expired claimed, and
/// rotated waiting candidates.
///
/// Freshly timed-out waiting rows (`expires_at <= now_unix` whose rotation
/// stamp predates `expires_at`) sort first so timeout processing is never
/// starved; if such a row fails after `expires_at`, its rotation stamp moves
/// to `now_unix >= expires_at` so it yields back into fair rotation.
/// Otherwise all rows share one `(updated_at, row_version, rotated_tiebreak,
/// id)` order so rotated waiters advance ahead of busier peers as `updated_at`
/// or `row_version` progresses.
fn candidate_sort_key(
    waiter: &AiSubscriptionWaiterRecord,
    now_unix: i64,
) -> (bool, i64, i64, u8, Uuid) {
    let overdue_for_timeout = waiter.state == "waiting"
        && waiter.expires_at <= now_unix
        && waiter
            .claim_expires_at
            .is_none_or(|stamp| stamp < waiter.expires_at);
    let rotated_tiebreak = u8::from(waiter.state == "waiting" && waiter.claim_expires_at.is_some());
    (
        !overdue_for_timeout,
        waiter.updated_at,
        waiter.row_version,
        rotated_tiebreak,
        waiter.id,
    )
}

impl OrmAiSubscriptionWaitService {
    #[allow(
        clippy::result_large_err,
        reason = "candidate loading preserves the original ORM failure for retry classification"
    )]
    pub(super) async fn load_claim_candidates(
        &self,
        now: OffsetDateTime,
    ) -> Result<Vec<AiSubscriptionWaiterRecord>, TransactionError> {
        let maximum_scan = self.limits.maximum_candidate_scan;
        let now_unix = now.unix_timestamp();
        self.custody_database()
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let maximum = i64::try_from(maximum_scan)
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let mut candidates = Vec::new();
                    let mut filters = vec![
                        // Unrotated waiting rows (`claim_expires_at IS NULL`).
                        AiSubscriptionWaiterRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("waiting".to_owned()),
                                ..Default::default()
                            }),
                            claim_expires_at: Some(IntFilter {
                                is_null: Some(true),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                        // Previously rotated waiting rows (`claim_expires_at` holds the
                        // non-drifting rotation stamp) are always sampled alongside
                        // unrotated rows so busy queues cannot starve retries.
                        AiSubscriptionWaiterRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("waiting".to_owned()),
                                ..Default::default()
                            }),
                            claim_expires_at: Some(IntFilter {
                                is_null: Some(false),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                    ];
                    if let Ok(now_i32) = i32::try_from(now_unix) {
                        // Timed-out waiting rows (uses idx_graphql_orm_ai_subscription_waiters_expiry)
                        // so timeouts cannot be starved behind non-expired waiters.
                        filters.push(AiSubscriptionWaiterRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("waiting".to_owned()),
                                ..Default::default()
                            }),
                            expires_at: Some(IntFilter {
                                lte: Some(now_i32),
                                ..Default::default()
                            }),
                            ..Default::default()
                        });
                        filters.push(AiSubscriptionWaiterRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("claimed".to_owned()),
                                ..Default::default()
                            }),
                            claim_expires_at: Some(IntFilter {
                                is_null: Some(true),
                                ..Default::default()
                            }),
                            ..Default::default()
                        });
                        filters.push(AiSubscriptionWaiterRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("claimed".to_owned()),
                                ..Default::default()
                            }),
                            claim_expires_at: Some(IntFilter {
                                lte: Some(now_i32),
                                ..Default::default()
                            }),
                            ..Default::default()
                        });
                    } else {
                        filters.push(AiSubscriptionWaiterRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("claimed".to_owned()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        });
                    }
                    for filter in filters {
                        let mut rows = tx
                            .query::<AiSubscriptionWaiterRecord>()
                            .filter(filter)
                            .default_order()
                            .internal_limit(maximum)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        candidates.append(&mut rows);
                    }
                    candidates.retain(|waiter| {
                        waiter.state == "waiting"
                            || (waiter.state == "claimed"
                                && !waiter
                                    .claim_expires_at
                                    .is_some_and(|expires| expires > now_unix))
                    });
                    let mut seen = BTreeSet::new();
                    candidates.retain(|waiter| seen.insert(waiter.id));
                    candidates.sort_by_key(|waiter| candidate_sort_key(waiter, now_unix));
                    candidates.truncate(maximum_scan);
                    Ok(candidates)
                })
            })
            .await
    }
}
