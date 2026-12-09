//! Cleanup service configuration, bounded candidate scanning, and stored
//! provider response deletion pass orchestration.

use std::sync::Arc;

use graphql_orm::graphql::filters::{Int64Filter, StringFilter};
use graphql_orm::graphql::pagination::KeysetConnectionInput;

use super::super::service::OrmAiSessionRetentionService;
use super::state::{
    BACKOFF, DELETE_REQUIRED, DeletionResult, IN_PROGRESS, StoredResponseClaim, parse_recorded_kind,
};
use crate::orm_support::map_orm;
use crate::persistence::{
    AiStoredProviderResponseRecord, AiStoredProviderResponseRecordWhereInput,
};
use crate::{
    AiError, AiStoredProviderResponseDeletionRequest, AiStoredProviderResponseDeletionService,
    AiStoredResponseCleanupLimits, AiStoredResponseCleanupReport,
};

impl OrmAiSessionRetentionService {
    /// Installs the deletion boundary for provider-retained responses.
    ///
    /// Without it, [`Self::delete_stored_provider_responses`] does nothing
    /// and released responses stay in the ledger until a boundary is
    /// installed. Installing it grants authority only for responses that
    /// session retention released after their session's purge cutoff.
    #[must_use]
    pub fn with_stored_response_deletion_service(
        mut self,
        service: Arc<dyn AiStoredProviderResponseDeletionService>,
    ) -> Self {
        self.stored_response_deletion = Some(service);
        self
    }

    /// Overrides the bounds of one stored-response cleanup pass.
    #[must_use]
    pub fn with_stored_response_cleanup_limits(
        mut self,
        limits: AiStoredResponseCleanupLimits,
    ) -> Self {
        self.stored_response_cleanup_limits = limits;
        self
    }

    /// Deletes one bounded batch of released provider-retained responses.
    ///
    /// Each response is claimed under a generation fence that also records
    /// the deletion intent and attempt count before the request is sent. Only
    /// confirmed absence removes a ledger row. An unconfirmed deletion,
    /// including a not-found answer to the delete itself, is retried with
    /// backoff; after the configured attempts the row becomes the terminal
    /// `cleanup_unconfirmed` state and keeps the identifier for operator
    /// follow-up. Without an installed deletion boundary the pass does
    /// nothing.
    ///
    /// # Errors
    ///
    /// Returns a safe error when the candidate scan or a ledger transaction
    /// fails. Provider failures are counted, never returned.
    pub async fn delete_stored_provider_responses(
        &self,
    ) -> Result<AiStoredResponseCleanupReport, AiError> {
        let mut report = AiStoredResponseCleanupReport::default();
        let Some(service) = self.stored_response_deletion.clone() else {
            return Ok(report);
        };
        let limits = self.stored_response_cleanup_limits;
        let now = self.clock.now().unix_timestamp();
        for candidate in self.stored_response_candidates(now, limits).await? {
            match self.claim_stored_response(&candidate, now, limits).await? {
                StoredResponseClaim::Deferred => {
                    report.deferred = report.deferred.saturating_add(1);
                }
                StoredResponseClaim::Unconfirmed => {
                    report.unconfirmed = report.unconfirmed.saturating_add(1);
                }
                StoredResponseClaim::Send(claimed, previous) => {
                    let Some(kind) = parse_recorded_kind(&claimed.provider_kind) else {
                        return Err(AiError::PersistenceFailed);
                    };
                    let request = AiStoredProviderResponseDeletionRequest::new(
                        kind,
                        claimed.provider_profile_id.clone(),
                        claimed.provider_response_id.clone(),
                        previous,
                    );
                    let result = match service.delete_and_confirm_absent(&request).await {
                        Ok(()) => DeletionResult::Confirmed,
                        Err(AiError::InvalidConfiguration(_)) => DeletionResult::Unrouted,
                        Err(_) => DeletionResult::Unconfirmed,
                    };
                    let counter = match self
                        .finish_stored_response(&claimed, result, now, limits)
                        .await?
                    {
                        None => &mut report.deferred,
                        Some(DeletionResult::Confirmed) => &mut report.deleted,
                        Some(DeletionResult::Unrouted) => &mut report.unrouted,
                        Some(DeletionResult::Unconfirmed)
                            if claimed.provider_delete_attempts
                                >= i64::from(limits.maximum_delete_attempts()) =>
                        {
                            &mut report.unconfirmed
                        }
                        Some(DeletionResult::Unconfirmed) => &mut report.retried,
                    };
                    *counter = counter.saturating_add(1);
                }
            }
        }
        Ok(report)
    }

    async fn stored_response_candidates(
        &self,
        now: i64,
        limits: AiStoredResponseCleanupLimits,
    ) -> Result<Vec<AiStoredProviderResponseRecord>, AiError> {
        let batch = limits.maximum_batch_size() as usize;
        let state = |value: &str| {
            Some(StringFilter {
                eq: Some(value.to_owned()),
                ..Default::default()
            })
        };
        let due = || {
            Some(Int64Filter {
                lte: Some(now),
                ..Default::default()
            })
        };
        // Each query selects only rows that are due, so rows waiting out a
        // backoff or a live claim never fill the window ahead of due ones.
        let queries = [
            AiStoredProviderResponseRecordWhereInput {
                cleanup_state: state(DELETE_REQUIRED),
                ..Default::default()
            },
            AiStoredProviderResponseRecordWhereInput {
                cleanup_state: state(BACKOFF),
                cleanup_next_attempt_at: due(),
                ..Default::default()
            },
            AiStoredProviderResponseRecordWhereInput {
                cleanup_state: state(IN_PROGRESS),
                cleanup_lease_expires_at: due(),
                ..Default::default()
            },
        ];
        let mut candidates = Vec::new();
        for filter in queries {
            if candidates.len() >= batch {
                break;
            }
            let remaining =
                i64::try_from(batch - candidates.len()).map_err(|_| AiError::PersistenceFailed)?;
            // The configured batch may exceed the database's maximum page
            // limit, which a host page refuses rather than shortens:
            // `keyset_window` reads exactly `remaining` rows (or the rest of
            // the set) in canonical `created_at, id` pages within that
            // maximum. Each candidate is claimed under its own fence later,
            // so the pages need not share a snapshot.
            let connection = crate::orm_read_bounds::keyset_window(
                self.database.pagination_config().max_limit,
                KeysetConnectionInput {
                    first: Some(remaining),
                    ..Default::default()
                },
                |chunk| {
                    AiStoredProviderResponseRecord::keyset_connection_page(
                        &self.database,
                        filter.clone(),
                        chunk,
                    )
                },
            )
            .await
            .map_err(map_orm)?;
            candidates.extend(connection.edges.into_iter().map(|edge| edge.node));
        }
        Ok(candidates)
    }
}
