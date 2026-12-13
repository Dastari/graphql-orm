use std::sync::Arc;

use agql_auth::Clock;
use graphql_orm::db::Database;
use time::Duration;

use super::super::types::AiOpenAiBackgroundReconciliationLimits;
use crate::{AiError, AiOrmBackend};

/// Generated-ORM worker queue for content-free OpenAI background
/// reconciliation claims.
///
/// This service can claim, reclaim, heartbeat, and voluntarily release only
/// the durable reconciliation fence. It cannot retrieve provider output,
/// resolve credentials, match webhook content, settle usage, persist output,
/// or mutate the parked run.
#[derive(Clone)]
pub struct OrmAiOpenAiBackgroundReconciliationService {
    database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    host_database: Database<AiOrmBackend>,
    pub(super) worker_database: Database<AiOrmBackend>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) limits: AiOpenAiBackgroundReconciliationLimits,
}

impl OrmAiOpenAiBackgroundReconciliationService {
    /// Creates a bounded background reconciliation claim service.
    ///
    /// The service grants itself repository access to webhook receipt rows.
    /// Every other access uses the host entity policy, or is refused when the
    /// database has none; see [`Self::with_entity_fallback`].
    pub fn new(
        database: Database<AiOrmBackend>,
        clock: Arc<dyn Clock>,
        limits: AiOpenAiBackgroundReconciliationLimits,
    ) -> Self {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            host_database,
            worker_database: crate::orm_webhooks::with_provider_webhook_receipt_policy(
                database.clone(),
                crate::AiTrustedWorkerEntityFallback::Deny,
            ),
            database,
            clock,
            limits,
        }
    }

    /// Chooses the access allowed outside the receipt grant when the host
    /// database has no entity policy. Ignored when one is installed.
    #[must_use]
    pub fn with_entity_fallback(mut self, fallback: crate::AiTrustedWorkerEntityFallback) -> Self {
        self.worker_database = crate::orm_webhooks::with_provider_webhook_receipt_policy(
            self.database.clone(),
            fallback,
        );
        self
    }

    /// Whether no read of this service can have been filtered, so that a row
    /// it did not find does not exist.
    pub(super) async fn filtering_excluded(&self) -> bool {
        crate::orm_runs::recovery_filtering_excluded(&self.host_database).await
    }

    /// Returns the host database handle this service was built from, for
    /// host composition.
    ///
    /// The handle carries the host's own entity policy, not the service's
    /// internal receipt grant.
    // The public accessor returns the host's handle; `database` is the
    // crate's internal handle and never leaves the crate.
    #[allow(clippy::misnamed_getters)]
    pub const fn database(&self) -> &Database<AiOrmBackend> {
        &self.host_database
    }
}

pub(super) fn background_retry_delay(
    retry_count: u32,
    maximum_retry_delay: Duration,
) -> Result<Duration, AiError> {
    let shift = retry_count.min(30);
    let seconds = 1_i64
        .checked_shl(shift)
        .unwrap_or(i64::MAX)
        .min(maximum_retry_delay.whole_seconds());
    if seconds <= 0 {
        return Err(AiError::InvalidConfiguration(
            "invalid background retry delay".to_owned(),
        ));
    }
    Ok(Duration::seconds(seconds))
}
