//! `OrmAiRestoreFactCollector` type definition, configuration builders, and accessors.

use graphql_orm::db::Database;

use super::super::limits::{
    AiRestoreAttachmentMetadataAuditLimits, AiRestoreCollectorLimits, AiRestorePolicyAuditLimits,
};
use crate::AiOrmBackend;

/// Generated-ORM restore fact collector.
///
/// Collection runs in one read transaction, performs no provider, tool, blob,
/// or application I/O, and marks every audit not implemented by this version
/// as incomplete. Pass the collector to
/// [`crate::OrmAiRuntimeRecoveryService::reconcile_restore`] to apply runtime
/// closure; the facts alone only build a plan.
#[derive(Clone)]
pub struct OrmAiRestoreFactCollector {
    pub(super) database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    host_database: Database<AiOrmBackend>,
    pub(super) limits: AiRestoreCollectorLimits,
    pub(super) policy_audit_limits: Option<AiRestorePolicyAuditLimits>,
    pub(super) attachment_metadata_audit_limits: Option<AiRestoreAttachmentMetadataAuditLimits>,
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
}
