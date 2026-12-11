//! Durable ORM-backed [`AiBudgetService`] definition and trait delegation.

use std::sync::Arc;

use agql_auth::{Clock, ResolvedPrincipal};
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::orm::TransactionError;
use time::OffsetDateTime;

use super::types::AiBudgetServiceLimits;
use super::validation::validate_reservation_request;
use crate::AiOrmBackend;
use crate::orm_support::map_transaction;
use crate::{
    AiBudgetReconciliation, AiBudgetReconciliationResult, AiBudgetReservation,
    AiBudgetReservationRequest, AiBudgetService, AiError, AiUsageRecordingDetails,
};

/// Durable budget service implemented only through generated `graphql-orm`
/// repositories and state-machine transactions.
///
/// A reservation is created only after the current run fence, safe principal
/// reference, every applicable counter, idempotency binding, deployment hard
/// limit, and policy ceiling have been checked in one transaction.
#[derive(Clone)]
pub struct OrmAiBudgetService {
    pub(super) database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    host_database: Database<AiOrmBackend>,
    clock: Arc<dyn Clock>,
    pub(super) limits: AiBudgetServiceLimits,
}

impl OrmAiBudgetService {
    /// Creates an ORM-backed budget service with deployment hard limits.
    pub fn new(
        database: Database<AiOrmBackend>,
        clock: Arc<dyn Clock>,
        limits: AiBudgetServiceLimits,
    ) -> Self {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            host_database,
            database,
            clock,
            limits,
        }
    }

    /// Returns the ORM database handle for host schema composition.
    // The public accessor returns the host's handle; `database` is the
    // crate's internal handle and never leaves the crate.
    #[allow(clippy::misnamed_getters)]
    pub fn database(&self) -> &Database<AiOrmBackend> {
        &self.host_database
    }

    fn validate_fresh_principal(
        &self,
        principal: &ResolvedPrincipal,
        now: OffsetDateTime,
    ) -> Result<(), AiError> {
        let resolved_at = principal.resolved_at();
        if resolved_at > now
            || now - resolved_at > self.limits.maximum_principal_age
            || principal
                .reference()
                .expires_at
                .is_some_and(|expires_at| expires_at <= now)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        Ok(())
    }
}

#[async_trait]
impl AiBudgetService for OrmAiBudgetService {
    async fn reserve(
        &self,
        principal: &ResolvedPrincipal,
        request: AiBudgetReservationRequest,
    ) -> Result<AiBudgetReservation, AiError> {
        let now = self.clock.now();
        self.validate_fresh_principal(principal, now)?;
        validate_reservation_request(principal, &request, now, self.limits)?;
        for retry in 0..=self.limits.maximum_transaction_retries {
            match self
                .reserve_once(principal.clone(), request.clone(), now)
                .await
            {
                Ok(result) => return result,
                Err(TransactionError::Retryable(_))
                    if retry < self.limits.maximum_transaction_retries =>
                {
                    tokio::task::yield_now().await;
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
        Err(AiError::PersistenceFailed)
    }

    async fn reconcile(
        &self,
        principal: &ResolvedPrincipal,
        reconciliation: AiBudgetReconciliation,
    ) -> Result<AiBudgetReconciliationResult, AiError> {
        self.reconcile_with_usage_details(
            principal,
            reconciliation,
            AiUsageRecordingDetails::default(),
        )
        .await
    }

    async fn reconcile_with_usage_details(
        &self,
        principal: &ResolvedPrincipal,
        reconciliation: AiBudgetReconciliation,
        details: AiUsageRecordingDetails,
    ) -> Result<AiBudgetReconciliationResult, AiError> {
        let now = self.clock.now();
        self.validate_fresh_principal(principal, now)?;
        if reconciliation.attempt_id.is_nil() || reconciliation.lease_generation <= 0 {
            return Err(AiError::InvalidInput(
                "invalid budget reconciliation fence".to_owned(),
            ));
        }
        for retry in 0..=self.limits.maximum_transaction_retries {
            match self
                .reconcile_once(
                    principal.clone(),
                    reconciliation.clone(),
                    details.clone(),
                    now,
                )
                .await
            {
                Ok(result) => return result,
                Err(TransactionError::Retryable(_))
                    if retry < self.limits.maximum_transaction_retries =>
                {
                    tokio::task::yield_now().await;
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
        Err(AiError::PersistenceFailed)
    }
}
