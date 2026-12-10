use std::collections::BTreeSet;
use std::sync::LazyLock;

use super::derivation::{mutation_root_fields, query_root_fields, subscription_root_fields};

/// Expands the complete list of composable AI root types exactly once, so the
/// derived field set and the root-type inventory cannot drift apart.
macro_rules! ai_control_plane_roots {
    (
        query: [$($query:ident),* $(,)?],
        mutation: [$($mutation:ident),* $(,)?],
        subscription: [$($subscription:ident),* $(,)?] $(,)?
    ) => {
        /// Every composable AI GraphQL root type, by Rust type name.
        #[cfg_attr(not(test), allow(dead_code))]
        pub(crate) const AI_CONTROL_PLANE_ROOT_TYPES: &[&str] = &[
            $(stringify!($query),)*
            $(stringify!($mutation),)*
            $(stringify!($subscription),)*
        ];

        fn derive_control_plane_root_fields() -> Option<BTreeSet<String>> {
            let mut fields = BTreeSet::new();
            $(fields.extend(query_root_fields(crate::$query)?);)*
            $(fields.extend(mutation_root_fields(crate::$mutation)?);)*
            $(fields.extend(subscription_root_fields(crate::$subscription)?);)*
            Some(fields)
        }
    };
}

ai_control_plane_roots! {
    query: [
        AiQueryRoot,
        AiApprovalQueryRoot,
        AiAttachmentQueryRoot,
        AiConfigurationQueryRoot,
        AiHarnessQueryRoot,
        AiProposalQueryRoot,
        AiRuleQueryRoot,
        AiSkillQueryRoot,
        AiUsageQueryRoot,
        AiUsageRollupQueryRoot,
    ],
    mutation: [
        AiMutationRoot,
        AiApprovalMutationRoot,
        AiAttachmentMutationRoot,
        AiConfigurationMutationRoot,
        AiHarnessMutationRoot,
        AiProposalMutationRoot,
        AiRuleMutationRoot,
        AiSkillMutationRoot,
    ],
    subscription: [AiSubscriptionRoot],
}

/// Exposed control-plane root fields, or `None` when derivation failed.
static CONTROL_PLANE_ROOT_FIELDS: LazyLock<Option<BTreeSet<String>>> =
    LazyLock::new(|| derive_control_plane_root_fields().filter(|fields| !fields.is_empty()));

/// Normalized control-plane root fields. A failed derivation denies every
/// root rather than admitting any.
static NORMALIZED_CONTROL_PLANE_ROOT_FIELDS: LazyLock<Option<BTreeSet<String>>> =
    LazyLock::new(|| {
        CONTROL_PLANE_ROOT_FIELDS
            .as_ref()
            .map(|fields| fields.iter().map(|field| normalize(field)).collect())
    });

fn normalize(name: &str) -> String {
    name.bytes()
        .filter(|byte| *byte != b'_')
        .map(|byte| byte.to_ascii_lowercase() as char)
        .collect()
}

/// Returns the AI control-plane root fields exposed by this crate's
/// composable GraphQL roots, in the configured GraphQL field case.
///
/// This is the single source used to refuse AI control-plane roots as static
/// tools, generated capabilities, and remote delegated requests. It is
/// discovery metadata only and grants no authority.
pub fn ai_control_plane_root_fields() -> BTreeSet<String> {
    CONTROL_PLANE_ROOT_FIELDS.clone().unwrap_or_default()
}

/// Returns whether a GraphQL root field name is an AI control-plane root.
///
/// Matching ignores ASCII case and underscores. When the root set cannot be
/// derived, every name is treated as a control-plane root.
pub(crate) fn is_ai_control_plane_root_field(name: &str) -> bool {
    NORMALIZED_CONTROL_PLANE_ROOT_FIELDS
        .as_ref()
        .is_none_or(|fields| fields.contains(&normalize(name)))
}
