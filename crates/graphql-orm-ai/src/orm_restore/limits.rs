//! Deployment-owned row bounds and audit limits for restore fact collection.

use crate::{
    AiAttachmentServiceLimits, AiBudgetPolicyManagementLimits, AiError,
    AiPricingCatalogManagementLimits,
};

const MAXIMUM_CONFIGURED_ROWS: usize = 1_000_000;

/// Deployment-owned hard bounds for one restore fact collection pass.
///
/// A reached bound is reported as a fatal incomplete audit; rows are never
/// silently omitted from a readiness-eligible fact set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiRestoreCollectorLimits {
    maximum_runs: usize,
    maximum_approvals: usize,
    maximum_egress_consents: usize,
}

impl AiRestoreCollectorLimits {
    /// Creates validated collection bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when any bound is zero or
    /// exceeds the compiled one-million-row ceiling.
    pub fn new(
        maximum_runs: usize,
        maximum_approvals: usize,
        maximum_egress_consents: usize,
    ) -> Result<Self, AiError> {
        if [maximum_runs, maximum_approvals, maximum_egress_consents]
            .into_iter()
            .any(|bound| !(1..=MAXIMUM_CONFIGURED_ROWS).contains(&bound))
        {
            return Err(AiError::InvalidConfiguration(
                "invalid restore collector limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_runs,
            maximum_approvals,
            maximum_egress_consents,
        })
    }

    /// Maximum run rows read by one pass.
    pub const fn maximum_runs(self) -> usize {
        self.maximum_runs
    }

    /// Maximum approval rows read by one pass.
    pub const fn maximum_approvals(self) -> usize {
        self.maximum_approvals
    }

    /// Maximum egress-consent rows read by one pass.
    pub const fn maximum_egress_consents(self) -> usize {
        self.maximum_egress_consents
    }
}

impl Default for AiRestoreCollectorLimits {
    fn default() -> Self {
        Self {
            maximum_runs: 10_000,
            maximum_approvals: 10_000,
            maximum_egress_consents: 10_000,
        }
    }
}

/// Host-attested deployment ceilings and row bounds for policy restore audits.
///
/// These inputs are immutable for one collection pass and are included in the
/// collected-facts digest. Omitting them leaves budget and pricing audits
/// explicitly `not_implemented`; the collector never invents permissive
/// ceilings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiRestorePolicyAuditLimits {
    budget_management: AiBudgetPolicyManagementLimits,
    pricing_management: AiPricingCatalogManagementLimits,
    maximum_budget_policies: usize,
    maximum_pricing_policies: usize,
    maximum_audit_events: usize,
}

impl AiRestorePolicyAuditLimits {
    /// Creates validated policy-audit inputs.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when any row bound is zero
    /// or exceeds the compiled one-million-row ceiling.
    pub fn new(
        budget_management: AiBudgetPolicyManagementLimits,
        pricing_management: AiPricingCatalogManagementLimits,
        maximum_budget_policies: usize,
        maximum_pricing_policies: usize,
        maximum_audit_events: usize,
    ) -> Result<Self, AiError> {
        if [
            maximum_budget_policies,
            maximum_pricing_policies,
            maximum_audit_events,
        ]
        .into_iter()
        .any(|bound| !(1..=MAXIMUM_CONFIGURED_ROWS).contains(&bound))
        {
            return Err(AiError::InvalidConfiguration(
                "invalid restore policy-audit limits".to_owned(),
            ));
        }
        Ok(Self {
            budget_management,
            pricing_management,
            maximum_budget_policies,
            maximum_pricing_policies,
            maximum_audit_events,
        })
    }

    /// Current deployment budget-policy management bounds.
    pub const fn budget_management(self) -> AiBudgetPolicyManagementLimits {
        self.budget_management
    }

    /// Current deployment immutable pricing-catalog bounds.
    pub const fn pricing_management(self) -> AiPricingCatalogManagementLimits {
        self.pricing_management
    }

    /// Maximum budget-policy rows read by one pass.
    pub const fn maximum_budget_policies(self) -> usize {
        self.maximum_budget_policies
    }

    /// Maximum pricing-policy rows read by one pass.
    pub const fn maximum_pricing_policies(self) -> usize {
        self.maximum_pricing_policies
    }

    /// Maximum audit-event rows scanned for pricing-creation linkage.
    pub const fn maximum_audit_events(self) -> usize {
        self.maximum_audit_events
    }
}

/// Host-attested attachment intake ceilings and row bounds for the
/// database-only attachment metadata restore audit.
///
/// These inputs cannot prove that referenced objects exist or that their
/// bytes match the restored rows. Object verification is represented by the
/// separate fatal [`crate::AiRestoreAuditKind::AttachmentObjectBytes`] category.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiRestoreAttachmentMetadataAuditLimits {
    service: AiAttachmentServiceLimits,
    maximum_attachments: usize,
    maximum_artifacts: usize,
}

impl AiRestoreAttachmentMetadataAuditLimits {
    /// Creates validated attachment metadata-audit inputs.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when either row bound is zero
    /// or exceeds the compiled one-million-row ceiling.
    pub fn new(
        service: AiAttachmentServiceLimits,
        maximum_attachments: usize,
        maximum_artifacts: usize,
    ) -> Result<Self, AiError> {
        if [maximum_attachments, maximum_artifacts]
            .into_iter()
            .any(|bound| !(1..=MAXIMUM_CONFIGURED_ROWS).contains(&bound))
        {
            return Err(AiError::InvalidConfiguration(
                "invalid restore attachment metadata-audit limits".to_owned(),
            ));
        }
        Ok(Self {
            service,
            maximum_attachments,
            maximum_artifacts,
        })
    }

    /// Host-attested attachment intake limits used for restored-row checks.
    pub const fn service(self) -> AiAttachmentServiceLimits {
        self.service
    }

    /// Maximum attachment rows read by one pass.
    pub const fn maximum_attachments(self) -> usize {
        self.maximum_attachments
    }

    /// Maximum derived-artifact rows read by one pass.
    pub const fn maximum_artifacts(self) -> usize {
        self.maximum_artifacts
    }
}
