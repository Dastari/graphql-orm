use super::{AiDeploymentActor, deployment_budget_policy_id};
use uuid::Uuid;

#[test]
fn actor_identity_is_bounded_and_not_echoed() {
    for invalid in ["", "-leading", "Upper", "has space", "secret=value"] {
        let error = AiDeploymentActor::new(invalid).unwrap_err();
        assert!(invalid.is_empty() || !error.to_string().contains(invalid));
    }
    assert!(AiDeploymentActor::new("x".repeat(129)).is_err());
    assert!(AiDeploymentActor::new("config-file:ai.default_v1").is_ok());
}

#[test]
fn derived_ids_are_stable_v8_and_identity_bound() {
    let id = deployment_budget_policy_id("config", "k", None, None, "day");
    assert_eq!(
        id,
        deployment_budget_policy_id("config", "k", None, None, "day")
    );
    assert_eq!(id.get_version_num(), 8);
    for other in [
        deployment_budget_policy_id("other", "k", None, None, "day"),
        deployment_budget_policy_id("config", "k2", None, None, "day"),
        deployment_budget_policy_id("config", "k", Some("user"), Some("u"), "day"),
        deployment_budget_policy_id("config", "k", None, None, "hour"),
        // Length-prefixed parts cannot be shifted across boundaries.
        deployment_budget_policy_id("conf", "igk", None, None, "day"),
    ] {
        assert_ne!(id, other);
    }
    assert_ne!(Uuid::new_v4().get_version_num(), 8);
}
