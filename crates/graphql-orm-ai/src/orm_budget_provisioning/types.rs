use super::actor::AiDeploymentActor;
use crate::AiOrmBackend;
use crate::{AiBudgetIntervalInput, AiBudgetPolicyManagementLimits, AiBudgetPolicyView, AiScope};
use graphql_orm::db::Database;

/// Audit action recorded when a deployment policy is created.
pub const AI_DEPLOYMENT_BUDGET_POLICY_ACTION: &str = "ai.budget_policy.provision";
/// Audit actor kind of a deployment provisioner.
pub const AI_DEPLOYMENT_ACTOR_KIND: &str = "deployment";
pub(crate) const DEPLOYMENT_BUDGET_POLICY_REASON: &str = "deployment_budget_policy_created";

/// Desired deployment-owned budget policy for one exact scope.
///
/// Identity is the actor, scope, optional principal filter and interval. The
/// ceilings and `enabled` are the desired values; they are validated exactly
/// like an interactive upsert.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiDeploymentBudgetPolicy {
    /// Exact owning scope.
    pub scope: AiScope,
    /// Optional exact principal kind; supplied together with the subject.
    pub principal_kind: Option<String>,
    /// Optional exact principal subject.
    pub principal_subject: Option<String>,
    /// Reset interval.
    pub interval: AiBudgetIntervalInput,
    /// Optional total input-token ceiling.
    pub maximum_input_tokens: Option<i64>,
    /// Optional output-token ceiling.
    pub maximum_output_tokens: Option<i64>,
    /// Optional tool-unit ceiling.
    pub maximum_tool_units: Option<i64>,
    /// Optional image-unit ceiling.
    pub maximum_image_units: Option<i64>,
    /// Optional deployment-defined cost ceiling in microunits.
    pub maximum_cost_microunits: Option<i64>,
    /// Optional provider run/call ceiling.
    pub maximum_runs: Option<i64>,
    /// Whether the policy participates in new reservations when created.
    pub enabled: bool,
}

/// Result of [`OrmAiBudgetPolicyProvisioner::ensure_budget_policy`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum AiDeploymentBudgetPolicyOutcome {
    /// The policy did not exist and was created with one audit fact.
    Created(AiBudgetPolicyView),
    /// The policy already exists with exactly the requested values.
    Unchanged(AiBudgetPolicyView),
    /// The policy exists with other ceilings or `enabled`, for example after
    /// an MFA-authorized interactive edit. It was left untouched.
    Diverged(AiBudgetPolicyView),
}

impl AiDeploymentBudgetPolicyOutcome {
    /// Returns the current policy.
    pub fn policy(&self) -> &AiBudgetPolicyView {
        match self {
            Self::Created(policy) | Self::Unchanged(policy) | Self::Diverged(policy) => policy,
        }
    }
}

/// Trusted, idempotent provisioner of deployment-owned budget policies.
///
/// Construct it only in trusted host code. It holds no principal and checks no
/// MFA: a deployment policy is host configuration, not an interactive change.
/// It never updates, widens or re-enables an existing policy, and it can only
/// address policies it derived itself; interactive policies keep random IDs.
/// Interactive MFA-authorized edits of a provisioned policy are authoritative.
#[derive(Clone)]
pub struct OrmAiBudgetPolicyProvisioner {
    pub(super) database: Database<AiOrmBackend>,
    pub(super) actor: AiDeploymentActor,
    pub(super) limits: AiBudgetPolicyManagementLimits,
}

impl OrmAiBudgetPolicyProvisioner {
    /// Creates a provisioner. Use the same `limits` as the host's interactive
    /// management and [`crate::AiRestorePolicyAuditLimits`].
    pub fn new(
        database: Database<AiOrmBackend>,
        actor: AiDeploymentActor,
        limits: AiBudgetPolicyManagementLimits,
    ) -> Self {
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            database,
            actor,
            limits,
        }
    }
}
