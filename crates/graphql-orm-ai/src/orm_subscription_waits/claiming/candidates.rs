//! Claim candidate loading and its fair ordering.

use std::collections::BTreeSet;

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::Int64Filter;
use graphql_orm::graphql::orm::{OrderDirection, TransactionError, TransactionMode};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::orm_subscription_waits::support::waiter_exact_state;
use crate::persistence::{
    AiSubscriptionWaiterRecord, AiSubscriptionWaiterRecordOrderField,
    AiSubscriptionWaiterRecordWhereInput,
};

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

/// One bounded candidate query: equality on `state`, one condition on
/// `claim_expires_at`, and an order an index on this table already has, so the
/// database reads the first rows it needs instead of sorting the whole match.
pub(in crate::orm_subscription_waits) struct CandidateScan {
    pub(in crate::orm_subscription_waits) filter: AiSubscriptionWaiterRecordWhereInput,
    pub(in crate::orm_subscription_waits) order: &'static [AiSubscriptionWaiterRecordOrderField],
}

// Both orders start with `claim_expires_at`, also where the filter already fixes
// it to null: PostgreSQL only uses an index for ordering when every index column
// after `state` is named.

/// Order of `idx_graphql_orm_ai_subscription_waiters_claim` after `state`.
const LEAST_RECENTLY_UPDATED: &[AiSubscriptionWaiterRecordOrderField] = &[
    AiSubscriptionWaiterRecordOrderField::ClaimExpiresAt,
    AiSubscriptionWaiterRecordOrderField::UpdatedAt,
    AiSubscriptionWaiterRecordOrderField::Id,
];
/// Order of `idx_graphql_orm_ai_subscription_waiters_overdue` after `state`.
const EARLIEST_TIMEOUT: &[AiSubscriptionWaiterRecordOrderField] = &[
    AiSubscriptionWaiterRecordOrderField::ClaimExpiresAt,
    AiSubscriptionWaiterRecordOrderField::ExpiresAt,
    AiSubscriptionWaiterRecordOrderField::Id,
];

/// Every class of waiter a claim pass must see, each with its own window, so
/// that no class can crowd out another.
pub(in crate::orm_subscription_waits) fn candidate_scans(now_unix: i64) -> [CandidateScan; 6] {
    let at_or_before_now = || Int64Filter {
        lte: Some(now_unix),
        ..Default::default()
    };
    let null = |is_null| Int64Filter {
        is_null: Some(is_null),
        ..Default::default()
    };
    let scan = |state: &str, claim_expires_at, expires_at, order| CandidateScan {
        filter: AiSubscriptionWaiterRecordWhereInput {
            claim_expires_at: Some(claim_expires_at),
            expires_at,
            ..waiter_exact_state(state)
        },
        order,
    };
    [
        // Waiters with no failed claim.
        scan("waiting", null(true), None, LEAST_RECENTLY_UPDATED),
        // Waiters rotated by a failed claim, longest-rotated first, so a busy
        // queue cannot starve their retry.
        scan("waiting", null(false), None, LEAST_RECENTLY_UPDATED),
        // Timed-out waiters of both kinds, so timeouts are not starved behind
        // waiters that can still match.
        scan(
            "waiting",
            null(true),
            Some(at_or_before_now()),
            EARLIEST_TIMEOUT,
        ),
        scan(
            "waiting",
            null(false),
            Some(at_or_before_now()),
            LEAST_RECENTLY_UPDATED,
        ),
        // Claims whose lease is missing or has lapsed.
        scan("claimed", null(true), None, LEAST_RECENTLY_UPDATED),
        scan("claimed", at_or_before_now(), None, LEAST_RECENTLY_UPDATED),
    ]
}

impl OrmAiSubscriptionWaitService {
    #[allow(
        clippy::result_large_err,
        reason = "candidate loading preserves the original ORM failure for retry classification"
    )]
    pub(in crate::orm_subscription_waits) async fn load_claim_candidates(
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
                    for scan in candidate_scans(now_unix) {
                        let mut rows = tx
                            .query::<AiSubscriptionWaiterRecord>()
                            .filter(scan.filter)
                            .order_by_fields(
                                scan.order.iter().map(|field| (*field, OrderDirection::Asc)),
                            )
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
