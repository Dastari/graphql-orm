//! Bounded ORM snapshot collector for restore fact collection.

use std::collections::{BTreeMap, BTreeSet};

use graphql_orm::db::Database;
use graphql_orm::graphql::orm::{OrderDirection, PaginationConfig, TransactionMode};

use super::facts::{CollectedAttachmentMetadataRows, CollectedPolicyRows, CollectedRows};
use super::limits::{
    AiRestoreAttachmentMetadataAuditLimits, AiRestoreCollectorLimits, AiRestorePolicyAuditLimits,
};
use super::support::{
    MAXIMUM_RESTORE_ROW_BYTES, RestoreRowBudget, collect_attachment_parents, collect_rows,
    map_transaction,
};
use crate::AiOrmBackend;
use crate::orm_provider_session::AiProviderSessionBindingRecord;
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordOrderByInput, AiAttachmentArtifactRecord,
    AiAttachmentArtifactRecordOrderByInput, AiAttachmentRecord, AiAttachmentRecordOrderByInput,
    AiAuditEventRecord, AiAuditEventRecordOrderByInput, AiAuditEventRecordWhereInput,
    AiBudgetPolicyRecord, AiBudgetPolicyRecordOrderByInput, AiEgressConsentRecord,
    AiEgressConsentRecordOrderByInput, AiMessageRecord, AiMessageRecordWhereInput,
    AiPricingPolicyRecord, AiPricingPolicyRecordOrderByInput, AiRunRecord, AiRunRecordOrderByInput,
    AiSessionRecord, AiSessionRecordWhereInput, AiSubscriptionWaitAdoptionRecord,
    AiSubscriptionWaiterRecord,
};
use crate::{AiCollectedRestoreFacts, AiError};

/// Generated-ORM restore fact collector.
///
/// Collection runs in one read transaction, performs no provider, tool, blob,
/// or application I/O, and marks every audit not implemented by this version
/// as incomplete. Pass the collector to
/// [`crate::OrmAiRuntimeRecoveryService::reconcile_restore`] to apply runtime
/// closure; the facts alone only build a plan.
#[derive(Clone)]
pub struct OrmAiRestoreFactCollector {
    database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    host_database: Database<AiOrmBackend>,
    limits: AiRestoreCollectorLimits,
    policy_audit_limits: Option<AiRestorePolicyAuditLimits>,
    attachment_metadata_audit_limits: Option<AiRestoreAttachmentMetadataAuditLimits>,
}

impl OrmAiRestoreFactCollector {
    /// Creates a collector with conservative default bounds.
    pub fn new(database: Database<AiOrmBackend>) -> Self {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            host_database,
            database,
            limits: AiRestoreCollectorLimits::default(),
            policy_audit_limits: None,
            attachment_metadata_audit_limits: None,
        }
    }

    /// Overrides deployment-owned collection bounds.
    #[must_use]
    pub fn with_limits(mut self, limits: AiRestoreCollectorLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Enables complete budget- and pricing-policy database audits.
    ///
    /// The supplied host-attested ceilings are bound into the collected facts.
    /// This method does not prove they match live service configuration and
    /// grants no configuration or runtime-start authority.
    #[must_use]
    pub fn with_policy_audits(mut self, limits: AiRestorePolicyAuditLimits) -> Self {
        self.policy_audit_limits = Some(limits);
        self
    }

    /// Enables the complete database-only attachment metadata graph audit.
    ///
    /// The supplied service ceilings are host-attested and bound into the
    /// collected facts. This method performs no blob/provider I/O and cannot
    /// complete [`crate::AiRestoreAuditKind::AttachmentObjectBytes`].
    #[must_use]
    pub fn with_attachment_metadata_audit(
        mut self,
        limits: AiRestoreAttachmentMetadataAuditLimits,
    ) -> Self {
        self.attachment_metadata_audit_limits = Some(limits);
        self
    }

    /// Returns the ORM database handle used by the collector.
    // The public accessor returns the host's handle; `database` is the
    // crate's internal handle and never leaves the crate.
    #[allow(clippy::misnamed_getters)]
    pub fn database(&self) -> &Database<AiOrmBackend> {
        &self.host_database
    }

    /// Deployment-owned collection bounds.
    pub const fn limits(&self) -> AiRestoreCollectorLimits {
        self.limits
    }

    /// Returns the same audit configuration bound to another database handle.
    pub(crate) fn rebind(&self, database: Database<AiOrmBackend>) -> Self {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            host_database,
            database,
            limits: self.limits,
            policy_audit_limits: self.policy_audit_limits,
            attachment_metadata_audit_limits: self.attachment_metadata_audit_limits,
        }
    }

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
                    let runs = collect_rows(tx, &mut row_budget, limits.maximum_runs(), |tx| {
                        tx.query::<AiRunRecord>().order_by(AiRunRecordOrderByInput {
                            created_at: Some(OrderDirection::Asc),
                            ..Default::default()
                        })
                    })
                    .await?;
                    let approvals =
                        collect_rows(tx, &mut row_budget, limits.maximum_approvals(), |tx| {
                            tx.query::<AiApprovalRecord>()
                                .order_by(AiApprovalRecordOrderByInput {
                                    created_at: Some(OrderDirection::Asc),
                                })
                        })
                        .await?;
                    let egress_consents = collect_rows(
                        tx,
                        &mut row_budget,
                        limits.maximum_egress_consents(),
                        |tx| {
                            tx.query::<AiEgressConsentRecord>().order_by(
                                AiEgressConsentRecordOrderByInput {
                                    granted_at: Some(OrderDirection::Asc),
                                },
                            )
                        },
                    )
                    .await?;
                    // Portable backups redact opaque provider-session cursors.
                    // Any binding therefore blocks restore readiness in this
                    // release; reading one row is sufficient to prove the
                    // required empty-set contract failed.
                    let provider_sessions = collect_rows(tx, &mut row_budget, 0, |tx| {
                        tx.query::<AiProviderSessionBindingRecord>().default_order()
                    })
                    .await?;
                    // Portable backup redacts live wait plans/cursors and
                    // unconsumed adopted outcomes. Read the bounded graph so
                    // terminal/consumed tombstones do not block readiness.
                    let subscription_waiters =
                        collect_rows(tx, &mut row_budget, limits.maximum_runs(), |tx| {
                            tx.query::<AiSubscriptionWaiterRecord>().default_order()
                        })
                        .await?;
                    let subscription_wait_adoptions =
                        collect_rows(tx, &mut row_budget, limits.maximum_runs(), |tx| {
                            tx.query::<AiSubscriptionWaitAdoptionRecord>()
                                .default_order()
                        })
                        .await?;
                    let policies = if let Some(policy_limits) = policy_audit_limits {
                        let budget_policies = collect_rows(
                            tx,
                            &mut row_budget,
                            policy_limits.maximum_budget_policies(),
                            |tx| {
                                tx.query::<AiBudgetPolicyRecord>().order_by(
                                    AiBudgetPolicyRecordOrderByInput {
                                        updated_at: Some(OrderDirection::Asc),
                                    },
                                )
                            },
                        )
                        .await?;
                        let pricing_policies = collect_rows(
                            tx,
                            &mut row_budget,
                            policy_limits.maximum_pricing_policies(),
                            |tx| {
                                tx.query::<AiPricingPolicyRecord>().order_by(
                                    AiPricingPolicyRecordOrderByInput {
                                        created_at: Some(OrderDirection::Asc),
                                    },
                                )
                            },
                        )
                        .await?;
                        let pricing_audits = collect_rows(
                            tx,
                            &mut row_budget,
                            policy_limits.maximum_audit_events(),
                            |tx| {
                                tx.query::<AiAuditEventRecord>().order_by(
                                    AiAuditEventRecordOrderByInput {
                                        created_at: Some(OrderDirection::Asc),
                                    },
                                )
                            },
                        )
                        .await?;
                        // Provisioning facts are collected by action, bounded by
                        // the budget-policy limit (one fact per provisioned row),
                        // independently of the global audit scan.
                        let budget_provision_audits = collect_rows(
                            tx,
                            &mut row_budget,
                            policy_limits.maximum_budget_policies(),
                            |tx| {
                                tx.query::<AiAuditEventRecord>()
                                    .filter(AiAuditEventRecordWhereInput {
                                        action: Some(graphql_orm::graphql::filters::StringFilter {
                                            eq: Some(
                                                crate::AI_DEPLOYMENT_BUDGET_POLICY_ACTION
                                                    .to_owned(),
                                            ),
                                            ..Default::default()
                                        }),
                                        ..Default::default()
                                    })
                                    .order_by(AiAuditEventRecordOrderByInput {
                                        created_at: Some(OrderDirection::Asc),
                                    })
                            },
                        )
                        .await?;
                        Some(CollectedPolicyRows {
                            limits: policy_limits,
                            budget_policies,
                            pricing_policies,
                            pricing_audits,
                            budget_provision_audits,
                        })
                    } else {
                        None
                    };
                    let attachments =
                        if let Some(attachment_limits) = attachment_metadata_audit_limits {
                            let attachment_rows = collect_rows(
                                tx,
                                &mut row_budget,
                                attachment_limits.maximum_attachments(),
                                |tx| {
                                    tx.query::<AiAttachmentRecord>().order_by(
                                        AiAttachmentRecordOrderByInput {
                                            created_at: Some(OrderDirection::Asc),
                                        },
                                    )
                                },
                            )
                            .await?;
                            let artifact_rows = collect_rows(
                                tx,
                                &mut row_budget,
                                attachment_limits.maximum_artifacts(),
                                |tx| {
                                    tx.query::<AiAttachmentArtifactRecord>().order_by(
                                        AiAttachmentArtifactRecordOrderByInput {
                                            created_at: Some(OrderDirection::Asc),
                                        },
                                    )
                                },
                            )
                            .await?;
                            let mut sessions = BTreeMap::new();
                            let mut messages = BTreeMap::new();
                            if attachment_rows.len() <= attachment_limits.maximum_attachments()
                                && artifact_rows.len() <= attachment_limits.maximum_artifacts()
                            {
                                let session_ids = attachment_rows
                                    .iter()
                                    .map(|attachment| attachment.session_id)
                                    .collect::<BTreeSet<_>>();
                                let message_ids = attachment_rows
                                    .iter()
                                    .filter_map(|attachment| attachment.message_id)
                                    .collect::<BTreeSet<_>>();
                                sessions = collect_attachment_parents(
                                    tx,
                                    &mut row_budget,
                                    session_ids,
                                    |tx, id| {
                                        tx.query::<AiSessionRecord>().filter(
                                            AiSessionRecordWhereInput {
                                                id: Some(id),
                                                ..Default::default()
                                            },
                                        )
                                    },
                                    |row| row.id,
                                )
                                .await?;
                                messages = collect_attachment_parents(
                                    tx,
                                    &mut row_budget,
                                    message_ids,
                                    |tx, id| {
                                        tx.query::<AiMessageRecord>().filter(
                                            AiMessageRecordWhereInput {
                                                id: Some(id),
                                                ..Default::default()
                                            },
                                        )
                                    },
                                    |row| row.id,
                                )
                                .await?;
                            }
                            Some(CollectedAttachmentMetadataRows {
                                limits: attachment_limits,
                                attachments: attachment_rows,
                                artifacts: artifact_rows,
                                sessions,
                                messages,
                            })
                        } else {
                            None
                        };
                    Ok(CollectedRows {
                        runs,
                        approvals,
                        egress_consents,
                        provider_sessions,
                        subscription_waiters,
                        subscription_wait_adoptions,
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
