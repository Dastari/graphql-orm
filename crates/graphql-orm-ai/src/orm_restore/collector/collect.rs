//! Read-transaction orchestration for [`OrmAiRestoreFactCollector::collect`].

use graphql_orm::graphql::orm::{PaginationConfig, TransactionMode};

use super::super::facts::CollectedRows;
use super::super::support::{MAXIMUM_RESTORE_ROW_BYTES, RestoreRowBudget, map_transaction};
use super::attachments::collect_attachment_metadata_rows;
use super::core_rows::collect_core_rows;
use super::policies::collect_policy_rows;
use super::types::OrmAiRestoreFactCollector;
use crate::{AiCollectedRestoreFacts, AiError};

impl OrmAiRestoreFactCollector {
    /// Collects redacted restore facts from the restored database.
    ///
    /// `snapshot_module_fingerprint` must come from the already verified
    /// backup manifest. It is recorded for the pure reconciler's exact module
    /// comparison but is not trusted as applied-restore evidence.
    ///
    /// Collection always covers conservative run classification and
    /// approval/consent revalidation-candidate counts. When configured through
    /// [`Self::with_policy_audits`], it also covers budget- and pricing-policy
    /// integrity relative to the supplied host-attested ceilings. When
    /// configured through [`Self::with_attachment_metadata_audit`], it covers
    /// attachment/artifact lifecycle, parent, and object-reference metadata,
    /// but not external object bytes. It does not claim that candidates passed
    /// the later repair graph or that supplied ceilings match live service
    /// configuration. Every other audit category remains explicitly
    /// `not_implemented`, so the collected plan stays fatal and cannot be
    /// mistaken for production readiness.
    ///
    /// The runtime and all database writers must remain closed for the whole
    /// collection pass. The single transaction bounds the operation but does
    /// not replace that restore-quiescence requirement.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for an empty or oversized module
    /// fingerprint and [`AiError::PersistenceFailed`] when the bounded ORM
    /// snapshot cannot be read or deterministically hashed, including when
    /// its rows exceed the aggregate collection byte budget.
    pub async fn collect(
        &self,
        snapshot_module_fingerprint: impl Into<String>,
    ) -> Result<AiCollectedRestoreFacts, AiError> {
        let module_fingerprint = snapshot_module_fingerprint.into();
        if module_fingerprint.is_empty() || module_fingerprint.len() > 256 {
            return Err(AiError::InvalidInput(
                "invalid restore module fingerprint".to_owned(),
            ));
        }

        let limits = self.limits;
        let policy_audit_limits = self.policy_audit_limits;
        let attachment_metadata_audit_limits = self.attachment_metadata_audit_limits;
        let database = self
            .database
            .clone()
            .with_pagination_config(PaginationConfig::unbounded());
        let collected = database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let mut row_budget = RestoreRowBudget(MAXIMUM_RESTORE_ROW_BYTES);
                    let core = collect_core_rows(tx, &mut row_budget, limits).await?;
                    let policies = match policy_audit_limits {
                        Some(policy_limits) => {
                            Some(collect_policy_rows(tx, &mut row_budget, policy_limits).await?)
                        }
                        None => None,
                    };
                    let attachments = match attachment_metadata_audit_limits {
                        Some(attachment_limits) => Some(
                            collect_attachment_metadata_rows(
                                tx,
                                &mut row_budget,
                                attachment_limits,
                            )
                            .await?,
                        ),
                        None => None,
                    };
                    Ok(CollectedRows {
                        runs: core.runs,
                        approvals: core.approvals,
                        egress_consents: core.egress_consents,
                        provider_sessions: core.provider_sessions,
                        subscription_waiters: core.subscription_waiters,
                        subscription_wait_adoptions: core.subscription_wait_adoptions,
                        policies,
                        attachments,
                    })
                })
            })
            .await
            .map_err(map_transaction)?;

        collected.into_facts(module_fingerprint, limits)
    }
}
