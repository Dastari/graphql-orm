use std::collections::BTreeSet;

use agql_auth::AuthPrincipal;
use async_graphql::ErrorExtensions;

use crate::{AiError, AiScope};

use super::super::{
    AiHarnessControlPlaneAccessPolicy, AiHarnessControlPlaneAction, AiHarnessDriverKind,
    AiHarnessInstanceId, AiHarnessQuotaSnapshot, MAX_AI_HARNESS_INSTANCES,
};
use super::context::service_output_invalid;

pub(super) async fn filter_permitted_quota_snapshots(
    policy: &dyn AiHarnessControlPlaneAccessPolicy,
    principal: &AuthPrincipal,
    scope: &AiScope,
    snapshots: Vec<AiHarnessQuotaSnapshot>,
) -> async_graphql::Result<Vec<AiHarnessQuotaSnapshot>> {
    if snapshots.len() > MAX_AI_HARNESS_INSTANCES {
        return Err(AiError::InvalidConfiguration(
            "AI harness quota service returned an unbounded snapshot list".to_owned(),
        )
        .extend());
    }
    let mut permitted = Vec::with_capacity(snapshots.len());
    for snapshot in snapshots {
        let instance_id =
            AiHarnessInstanceId::new(&snapshot.instance_id).map_err(service_output_invalid)?;
        if policy
            .can_access_harness(
                principal,
                scope,
                Some(&instance_id),
                AiHarnessControlPlaneAction::ReadQuota,
            )
            .await
        {
            permitted.push(snapshot);
        }
    }
    Ok(permitted)
}

pub(super) fn validate_quota_snapshot_list(
    snapshots: &[AiHarnessQuotaSnapshot],
    expected_driver: Option<&AiHarnessDriverKind>,
) -> Result<(), AiError> {
    if snapshots.len() > MAX_AI_HARNESS_INSTANCES {
        return Err(AiError::InvalidConfiguration(
            "AI harness quota service returned an unbounded snapshot list".to_owned(),
        ));
    }
    let mut seen = BTreeSet::new();
    for snapshot in snapshots {
        snapshot.validate()?;
        if let Some(expected) = expected_driver
            && snapshot.driver_kind != expected.as_str()
        {
            return Err(AiError::InvalidConfiguration(
                "AI harness quota service returned a snapshot for an unexpected driver kind"
                    .to_owned(),
            ));
        }
        if !seen.insert(snapshot.instance_id.as_str()) {
            return Err(AiError::InvalidConfiguration(
                "AI harness quota service returned duplicate instance ids".to_owned(),
            ));
        }
    }
    Ok(())
}
