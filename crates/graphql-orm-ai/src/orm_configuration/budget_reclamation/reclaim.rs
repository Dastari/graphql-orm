//! Administrative reclamation of stranded AI budget reservations.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::TransactionMode;

use super::super::audit::{AuditFact, insert_audit};
use super::super::service::OrmAiConfigurationService;
use super::views::budget_reclaimed_reservation_view;
use crate::orm_support::{map_transaction, principal_kind};
use crate::persistence::{AiBudgetReservationRecord, AiRunRecord};
use crate::{
    AiBudgetReservationCapacityView, AiConfigurationAction, AiError, AiRunState, AiScope,
    ReclaimAiBudgetReservationInput,
};

/// Durable run states that can no longer reconcile their own reservation.
pub(super) const TERMINAL_RUN_STATES: [&str; 4] = [
    AiRunState::Completed.as_str(),
    AiRunState::Failed.as_str(),
    AiRunState::Cancelled.as_str(),
    AiRunState::RecoveryRequired.as_str(),
];

/// Reservation states that still hold capacity against a policy ceiling.
pub(super) const UNRESOLVED_RESERVATION_STATES: [&str; 2] = ["reserved", "uncertain"];

impl OrmAiConfigurationService {
    pub(in crate::orm_configuration) async fn reclaim_budget_reservation_impl(
        &self,
        principal: &AuthPrincipal,
        input: ReclaimAiBudgetReservationInput,
    ) -> Result<AiBudgetReservationCapacityView, AiError> {
        self.require_recent_mfa(principal)?;
        let scope: AiScope = input.scope.clone().into();
        self.require_access(
            principal,
            &scope,
            AiConfigurationAction::ManageBudgetReclamation,
        )
        .await?;
        let limits = self.budget_reclamation_limits.ok_or_else(|| {
            AiError::InvalidConfiguration(
                "budget reservation reclamation is not enabled".to_owned(),
            )
        })?;
        if input.expected_version < 0 {
            return Err(AiError::InvalidInput(
                "invalid budget reservation version".to_owned(),
            ));
        }
        let now = self.clock.now();
        let reclaimable_before = now
            .checked_sub(limits.minimum_expired_age())
            .ok_or_else(|| AiError::InvalidConfiguration("budget time overflow".to_owned()))?
            .unix_timestamp();
        let actor_kind = principal_kind(principal);
        let actor_subject = principal.subject().to_owned();
        let reservation_id = input.reservation_id;
        let expected_version = input.expected_version;
        let updated = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let record = tx
                        .find_by_id::<AiBudgetReservationRecord>(&reservation_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if record.scope_kind != scope.kind
                        || record.scope_id != scope.id
                        || record.tenant_id != scope.tenant_id
                    {
                        return Err(OrmPublicError::not_found());
                    }
                    if record.row_version != expected_version
                        || !UNRESOLVED_RESERVATION_STATES.contains(&record.state.as_str())
                        || record.expires_at > reclaimable_before
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    // Authoritative evidence: the owning run reached a durable
                    // terminal state and holds no lease, so no worker can ever
                    // reconcile this reservation from its own transport
                    // knowledge.
                    let run = tx
                        .find_by_id::<AiRunRecord>(&record.run_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    if run.session_id != record.session_id
                        || !TERMINAL_RUN_STATES.contains(&run.state.as_str())
                        || run.lease_owner.is_some()
                        || run.lease_expires_at.is_some()
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let previous_state = record.state.clone();
                    let updated =
                        crate::orm_budget::commit_stranded_reservation(tx, &record, now).await?;
                    insert_audit(
                        tx,
                        AuditFact {
                            actor_principal_kind: &actor_kind,
                            actor_subject: &actor_subject,
                            action: "ai.budget_reservation.reclaim",
                            resource_kind: "budget_reservation",
                            resource_reference: &updated.id.to_string(),
                            outcome: "allowed",
                            reason_code: if previous_state == "uncertain" {
                                "expired_uncertain_reservation_committed"
                            } else {
                                "expired_reserved_reservation_committed"
                            },
                            policy_version: Some(updated.row_version.to_string()),
                        },
                    )
                    .await?;
                    Ok(updated)
                })
            })
            .await
            .map_err(map_transaction)?;
        Ok(budget_reclaimed_reservation_view(&updated))
    }
}
