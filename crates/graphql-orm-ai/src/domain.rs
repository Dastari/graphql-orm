//! Project-agnostic scope and identifier types.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Maximum UTF-8 byte length for [`AiScope::kind`].
///
/// Since every UTF-16 code unit requires at least one UTF-8 byte, this also
/// bounds `kind` to at most 128 UTF-16 code units (256 bytes in MSSQL
/// `NVARCHAR`).
pub const AI_SCOPE_KIND_MAX_UTF8_BYTES: usize = 128;

/// Maximum UTF-8 byte length for [`AiScope::id`] and [`AiScope::tenant_id`].
pub const AI_SCOPE_COMPONENT_MAX_UTF8_BYTES: usize = 512;

/// Maximum UTF-16 code-unit length for [`AiScope::id`] and
/// [`AiScope::tenant_id`], matching SQL Server's `NVARCHAR(450)` indexable
/// column ceiling.
pub const AI_SCOPE_COMPONENT_MAX_UTF16_UNITS: usize = 450;

/// Maximum combined UTF-16 byte length across `scope.kind`, `scope.id`, and
/// optional `scope.tenant_id` (`768` UTF-16 code units total).
///
/// Composite nonclustered indexes on SQL Server have a hard 1,700-byte key
/// limit, and `idx_graphql_orm_ai_budget_reservations_scope_state` indexes
/// `(scope_kind, scope_id, tenant_id, state, expires_at)` plus the clustered
/// `UNIQUEIDENTIFIER` primary key and index entry overhead. Capping the three
/// scope strings at 1,536 UTF-16 bytes guarantees every validated scope fits
/// inside every backend's index key limit before any database write.
pub const AI_SCOPE_MAX_COMBINED_UTF16_BYTES: usize = 1_536;

/// Returns whether an [`AiScope`] satisfies all non-empty and cross-backend
/// persistence/index-key bounds.
pub(crate) fn scope_within_persistence_bounds(scope: &AiScope) -> bool {
    if scope.kind.trim().is_empty()
        || scope.kind.len() > AI_SCOPE_KIND_MAX_UTF8_BYTES
        || scope.id.trim().is_empty()
        || scope.id.len() > AI_SCOPE_COMPONENT_MAX_UTF8_BYTES
    {
        return false;
    }
    let kind_utf16 = scope.kind.encode_utf16().count();
    let id_utf16 = scope.id.encode_utf16().count();
    if id_utf16 > AI_SCOPE_COMPONENT_MAX_UTF16_UNITS {
        return false;
    }
    let tenant_utf16 = match scope.tenant_id.as_deref() {
        Some(tenant) => {
            if tenant.trim().is_empty() || tenant.len() > AI_SCOPE_COMPONENT_MAX_UTF8_BYTES {
                return false;
            }
            let units = tenant.encode_utf16().count();
            if units > AI_SCOPE_COMPONENT_MAX_UTF16_UNITS {
                return false;
            }
            units
        }
        None => 0,
    };
    let combined_utf16_bytes = kind_utf16
        .saturating_add(id_utf16)
        .saturating_add(tenant_utf16)
        .saturating_mul(2);
    combined_utf16_bytes <= AI_SCOPE_MAX_COMBINED_UTF16_BYTES
}

/// Validates an [`AiScope`] against cross-backend persistence and index-key
/// bounds, returning [`crate::AiError::InvalidInput`] on violation.
pub(crate) fn validate_ai_scope(scope: &AiScope, message: &str) -> Result<(), crate::AiError> {
    if !scope_within_persistence_bounds(scope) {
        return Err(crate::AiError::InvalidInput(message.to_owned()));
    }
    Ok(())
}

/// Validates an [`AiScope`] against cross-backend persistence bounds and
/// rejects control or Unicode format characters.
pub(crate) fn validate_ai_scope_no_control_or_format(
    scope: &AiScope,
    message: &str,
) -> Result<(), crate::AiError> {
    use crate::harness_text::is_control_or_format;
    if !scope_within_persistence_bounds(scope)
        || scope.kind.chars().any(is_control_or_format)
        || scope.id.chars().any(is_control_or_format)
        || scope
            .tenant_id
            .as_deref()
            .is_some_and(|tenant| tenant.chars().any(is_control_or_format))
    {
        return Err(crate::AiError::InvalidInput(message.to_owned()));
    }
    Ok(())
}

/// Application-defined scope boundary for sessions, policy, and egress.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AiScope {
    /// Host-defined scope kind, such as `application`, `tenant`, or `project`.
    pub kind: String,
    /// Host-defined stable scope identifier.
    pub id: String,
    /// Optional tenant boundary.
    pub tenant_id: Option<String>,
}

impl AiScope {
    /// Creates a scope.
    pub fn new(kind: impl Into<String>, id: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            id: id.into(),
            tenant_id: None,
        }
    }

    /// Adds a tenant boundary.
    pub fn with_tenant_id(mut self, tenant_id: impl Into<String>) -> Self {
        self.tenant_id = Some(tenant_id.into());
        self
    }
}

/// Returns the stable non-secret persistence identity for an AI scope.
///
/// This value supports dependency-owned lookup and migration diagnostics. It
/// proves neither scope validity nor caller authorization and must never be
/// used in place of host access policy.
pub fn ai_scope_key(scope: &AiScope) -> String {
    let mut hash = Sha256::new();
    hash.update(b"graphql-orm-ai/scope/v1\0");
    for value in [
        Some(scope.kind.as_str()),
        Some(scope.id.as_str()),
        scope.tenant_id.as_deref(),
    ] {
        match value {
            Some(value) => {
                hash.update([1]);
                hash.update((value.len() as u64).to_be_bytes());
                hash.update(value.as_bytes());
            }
            None => hash.update([0]),
        }
    }
    hex::encode(hash.finalize())
}

macro_rules! uuid_id {
    ($name:ident, $doc:literal) => {
        #[doc = $doc]
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(pub Uuid);

        impl $name {
            /// Generates a new random identifier.
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl From<Uuid> for $name {
            fn from(value: Uuid) -> Self {
                Self(value)
            }
        }
    };
}

uuid_id!(AiSessionId, "AI session identifier.");
uuid_id!(AiRunId, "AI run identifier.");
uuid_id!(AiToolCallId, "AI tool-call identifier.");
uuid_id!(
    AiSubscriptionWaiterId,
    "AI durable subscription-waiter identifier."
);
uuid_id!(AiApprovalId, "AI approval identifier.");
uuid_id!(AiBudgetReservationId, "AI budget-reservation identifier.");
uuid_id!(AiProposalId, "AI proposal identifier.");
uuid_id!(AiEgressDecisionId, "AI egress-decision identifier.");

#[cfg(test)]
mod scope_bounds_tests {
    use super::*;

    #[test]
    fn scope_bounds_accept_exact_maximums_and_reject_over_budget() {
        // Maximum 3-part ASCII scope: 128 + 320 + 320 = 768 UTF-16 units = 1,536 UTF-16 bytes.
        let max_three_part =
            AiScope::new("k".repeat(128), "s".repeat(320)).with_tenant_id("t".repeat(320));
        assert!(scope_within_persistence_bounds(&max_three_part));

        // 1 UTF-16 unit over combined budget (1,538 UTF-16 bytes > 1,536).
        let over_combined =
            AiScope::new("k".repeat(128), "s".repeat(321)).with_tenant_id("t".repeat(320));
        assert!(!scope_within_persistence_bounds(&over_combined));

        // Maximum single-field scope_id without tenant (450 UTF-16 units fits NVARCHAR(450)).
        let max_single_id = AiScope::new("k".repeat(128), "s".repeat(450));
        assert!(scope_within_persistence_bounds(&max_single_id));

        // 1 UTF-16 unit over NVARCHAR(450) column ceiling on scope_id.
        let over_column_id = AiScope::new("tenant", "s".repeat(451));
        assert!(!scope_within_persistence_bounds(&over_column_id));

        // 1 UTF-16 unit over NVARCHAR(450) column ceiling on tenant_id.
        let over_column_tenant = AiScope::new("tenant", "short").with_tenant_id("t".repeat(451));
        assert!(!scope_within_persistence_bounds(&over_column_tenant));

        // Pre-fix 512-byte id + 512-byte tenant (2,056+ UTF-16 bytes) must be rejected.
        let legacy_oversize =
            AiScope::new("k".repeat(128), "s".repeat(512)).with_tenant_id("t".repeat(512));
        assert!(!scope_within_persistence_bounds(&legacy_oversize));

        // Surrogate-pair emoji counts as 2 UTF-16 code units (4 UTF-16 bytes) each.
        // 128 ASCII kind (256B) + 128 emoji id (512 UTF-8B, 256 UTF-16 units = 512B)
        // + 128 emoji tenant (512 UTF-8B, 256 UTF-16 units = 512B) = 1,280 UTF-16B <= 1,536.
        let emoji_valid =
            AiScope::new("k".repeat(128), "😀".repeat(128)).with_tenant_id("😀".repeat(128));
        assert!(scope_within_persistence_bounds(&emoji_valid));

        // 2-byte UTF-8 chars: 256 chars = 512 UTF-8B, 256 UTF-16 units = 512 UTF-16B.
        // 128 ASCII kind (256B) + 256 two-byte id (512B) + 256 two-byte tenant (512B) = 1,280B.
        let two_byte_valid =
            AiScope::new("k".repeat(128), "é".repeat(256)).with_tenant_id("é".repeat(256));
        assert!(scope_within_persistence_bounds(&two_byte_valid));

        // Over 512 UTF-8 bytes on id even though UTF-16 units <= 450 must still be rejected.
        let over_utf8 = AiScope::new("tenant", "é".repeat(257));
        assert!(!scope_within_persistence_bounds(&over_utf8));
    }
}
