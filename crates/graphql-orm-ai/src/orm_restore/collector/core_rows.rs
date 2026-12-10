//! Bounded core restore-snapshot queries (runs, approvals, egress consents,
//! provider sessions, and subscription waits).

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::{MutationContext, OrderDirection};

use super::super::limits::AiRestoreCollectorLimits;
use super::super::support::{RestoreRowBudget, collect_rows};
use crate::AiOrmBackend;
use crate::orm_provider_session::AiProviderSessionBindingRecord;
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordOrderByInput, AiEgressConsentRecord,
    AiEgressConsentRecordOrderByInput, AiRunRecord, AiRunRecordOrderByInput,
    AiSubscriptionWaitAdoptionRecord, AiSubscriptionWaiterRecord,
};

pub(super) struct CoreCollectedRows {
    pub(super) runs: Vec<AiRunRecord>,
    pub(super) approvals: Vec<AiApprovalRecord>,
    pub(super) egress_consents: Vec<AiEgressConsentRecord>,
    pub(super) provider_sessions: Vec<AiProviderSessionBindingRecord>,
    pub(super) subscription_waiters: Vec<AiSubscriptionWaiterRecord>,
    pub(super) subscription_wait_adoptions: Vec<AiSubscriptionWaitAdoptionRecord>,
}

pub(super) async fn collect_core_rows<'tx>(
    tx: &mut MutationContext<'tx, AiOrmBackend>,
    row_budget: &mut RestoreRowBudget,
    limits: AiRestoreCollectorLimits,
) -> Result<CoreCollectedRows, OrmPublicError> {
    let runs = collect_rows(tx, row_budget, limits.maximum_runs(), |tx| {
        tx.query::<AiRunRecord>().order_by(AiRunRecordOrderByInput {
            created_at: Some(OrderDirection::Asc),
            ..Default::default()
        })
    })
    .await?;
    let approvals = collect_rows(tx, row_budget, limits.maximum_approvals(), |tx| {
        tx.query::<AiApprovalRecord>()
            .order_by(AiApprovalRecordOrderByInput {
                created_at: Some(OrderDirection::Asc),
            })
    })
    .await?;
    let egress_consents = collect_rows(tx, row_budget, limits.maximum_egress_consents(), |tx| {
        tx.query::<AiEgressConsentRecord>()
            .order_by(AiEgressConsentRecordOrderByInput {
                granted_at: Some(OrderDirection::Asc),
            })
    })
    .await?;
    // Portable backups redact opaque provider-session cursors.
    // Any binding therefore blocks restore readiness in this
    // release; reading one row is sufficient to prove the
    // required empty-set contract failed.
    let provider_sessions = collect_rows(tx, row_budget, 0, |tx| {
        tx.query::<AiProviderSessionBindingRecord>().default_order()
    })
    .await?;
    // Portable backup redacts live wait plans/cursors and
    // unconsumed adopted outcomes. Read the bounded graph so
    // terminal/consumed tombstones do not block readiness.
    let subscription_waiters = collect_rows(tx, row_budget, limits.maximum_runs(), |tx| {
        tx.query::<AiSubscriptionWaiterRecord>().default_order()
    })
    .await?;
    let subscription_wait_adoptions = collect_rows(tx, row_budget, limits.maximum_runs(), |tx| {
        tx.query::<AiSubscriptionWaitAdoptionRecord>()
            .default_order()
    })
    .await?;
    Ok(CoreCollectedRows {
        runs,
        approvals,
        egress_consents,
        provider_sessions,
        subscription_waiters,
        subscription_wait_adoptions,
    })
}
