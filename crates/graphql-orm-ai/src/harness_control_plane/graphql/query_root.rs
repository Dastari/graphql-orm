use std::collections::BTreeSet;

use async_graphql::{Context, ErrorExtensions, Object};

use crate::{AiError, AiScope, AiScopeInput};

#[cfg(doc)]
use super::super::AiHarnessControlPlaneAccessPolicy;
use super::super::{
    AiHarnessAccountStatusView, AiHarnessAuthFlowStateView, AiHarnessControlPlaneAction,
    AiHarnessDriverKind, AiHarnessInstanceId, AiHarnessModelCatalogEntry,
    AiHarnessModelCatalogEntryView, AiHarnessPooledQuotaView, AiHarnessQuotaSnapshot,
    AiHarnessUpdateAdvisory, AiInstalledHarnessView, AiProviderOptionDescriptor,
    MAX_AI_HARNESS_CATALOG_TOTAL_CHOICES, MAX_AI_HARNESS_CATALOG_TOTAL_OPTIONS,
    MAX_AI_HARNESS_INSTANCES, MAX_AI_HARNESS_MODELS, authorize_harness_control_plane_action,
    pool_harness_quotas,
};
use super::context::{
    access_policy, account_service, authorize, discovery_service, extend, maintenance_service,
    model_catalog_service, quota_service, service_output_invalid,
};
use super::quota_validation::{filter_permitted_quota_snapshots, validate_quota_snapshot_list};

/// Composable authenticated GraphQL query root for the AI harness control plane.
///
/// Every root field is automatically registered in
/// [`crate::ai_control_plane_root_fields`] and refused to model-invoked tools,
/// and enforces [`AiHarnessControlPlaneAccessPolicy`] from the GraphQL schema
/// context before invoking any host service.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiHarnessQueryRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiHarnessQueryRoot {
    /// Lists bounded, redacted discovery snapshots of configured AI harnesses
    /// permitted to the current principal.
    ///
    /// Authorizes scope-level listing (`instance_id = None`) first, then
    /// filters every returned instance through the access policy with
    /// `Some(&instance_id)` and drops denied rows. Discovery is informational
    /// only and grants no execution or tool authority.
    async fn ai_harnesses(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
    ) -> async_graphql::Result<Vec<AiInstalledHarnessView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let scope: AiScope = scope.into();
        let policy = access_policy(context)?;
        authorize_harness_control_plane_action(
            policy.as_ref(),
            &principal,
            &scope,
            None,
            AiHarnessControlPlaneAction::ReadDiscovery,
        )
        .await
        .map_err(extend)?;
        let harnesses = discovery_service(context)?
            .list_harnesses(&principal, scope.clone())
            .await
            .map_err(extend)?;
        if harnesses.len() > MAX_AI_HARNESS_INSTANCES {
            return Err(AiError::InvalidConfiguration(
                "AI harness discovery service returned an unbounded list".to_owned(),
            )
            .extend());
        }
        let mut seen = BTreeSet::new();
        let mut permitted = Vec::with_capacity(harnesses.len());
        for harness in harnesses {
            let instance_id =
                AiHarnessInstanceId::new(&harness.instance_id).map_err(service_output_invalid)?;
            if !policy
                .can_access_harness(
                    &principal,
                    &scope,
                    Some(&instance_id),
                    AiHarnessControlPlaneAction::ReadDiscovery,
                )
                .await
            {
                continue;
            }
            harness.validate().map_err(service_output_invalid)?;
            if !seen.insert(harness.instance_id.clone()) {
                return Err(AiError::InvalidConfiguration(
                    "AI harness discovery service returned duplicate instance ids".to_owned(),
                )
                .extend());
            }
            permitted.push(harness);
        }
        Ok(permitted)
    }

    /// Lists the bounded model and typed option catalog for one harness instance.
    async fn ai_harness_models(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        instance_id: String,
    ) -> async_graphql::Result<Vec<AiHarnessModelCatalogEntryView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let scope: AiScope = scope.into();
        let instance_id = AiHarnessInstanceId::new(instance_id).map_err(extend)?;
        authorize(
            context,
            &principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ReadModelCatalog,
        )
        .await?;
        let entries = model_catalog_service(context)?
            .list_models(&principal, scope, instance_id)
            .await
            .map_err(extend)?;
        if entries.len() > MAX_AI_HARNESS_MODELS {
            return Err(AiError::InvalidConfiguration(
                "AI harness model catalog returned an unbounded list".to_owned(),
            )
            .extend());
        }
        let mut seen_models = BTreeSet::new();
        let mut total_options = 0_usize;
        let mut total_choices = 0_usize;
        let mut views = Vec::with_capacity(entries.len());
        for entry in &entries {
            entry.validate().map_err(service_output_invalid)?;
            if !seen_models.insert(entry.model_id.as_str()) {
                return Err(AiError::InvalidConfiguration(
                    "AI harness model catalog returned duplicate model ids".to_owned(),
                )
                .extend());
            }
            total_options = total_options.saturating_add(entry.option_descriptors.len());
            for descriptor in &entry.option_descriptors {
                if let AiProviderOptionDescriptor::Select { options, .. } = descriptor {
                    total_choices = total_choices.saturating_add(options.len());
                }
            }
            if total_options > MAX_AI_HARNESS_CATALOG_TOTAL_OPTIONS
                || total_choices > MAX_AI_HARNESS_CATALOG_TOTAL_CHOICES
            {
                return Err(AiError::InvalidConfiguration(
                    "AI harness model catalog exceeded aggregate option budget".to_owned(),
                )
                .extend());
            }
            views.push(AiHarnessModelCatalogEntry::to_view(entry));
        }
        Ok(views)
    }

    /// Inspects the version and update advisory for one harness instance.
    async fn ai_harness_update_advisory(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        instance_id: String,
    ) -> async_graphql::Result<AiHarnessUpdateAdvisory> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let scope: AiScope = scope.into();
        let instance_id = AiHarnessInstanceId::new(instance_id).map_err(extend)?;
        authorize(
            context,
            &principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ReadUpdateAdvisory,
        )
        .await?;
        let advisory = maintenance_service(context)?
            .check_update(&principal, scope, instance_id)
            .await
            .map_err(extend)?;
        advisory.validate().map_err(service_output_invalid)?;
        Ok(advisory)
    }

    /// Returns the redacted account status for one harness instance.
    async fn ai_harness_account_status(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        instance_id: String,
    ) -> async_graphql::Result<AiHarnessAccountStatusView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let scope: AiScope = scope.into();
        let instance_id = AiHarnessInstanceId::new(instance_id).map_err(extend)?;
        authorize(
            context,
            &principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ReadAccountStatus,
        )
        .await?;
        let status = account_service(context)?
            .account_status(&principal, scope, instance_id)
            .await
            .map_err(extend)?;
        status.validate().map_err(service_output_invalid)?;
        Ok(status)
    }

    /// Returns the redacted interactive auth-flow state for one harness instance.
    ///
    /// Live sign-in material (`interaction` containing browser auth URLs,
    /// device `user_code`s, credential prompts, or terminal excerpts) is
    /// projected only when the principal is also authorized for
    /// [`AiHarnessControlPlaneAction::ManageAccountAuth`]; callers with
    /// [`AiHarnessControlPlaneAction::ReadAccountStatus`] alone receive status
    /// metadata with `interaction = null`.
    async fn ai_harness_auth_flow(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        instance_id: String,
    ) -> async_graphql::Result<AiHarnessAuthFlowStateView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let scope: AiScope = scope.into();
        let instance_id = AiHarnessInstanceId::new(instance_id).map_err(extend)?;
        let policy = access_policy(context)?;
        authorize_harness_control_plane_action(
            policy.as_ref(),
            &principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ReadAccountStatus,
        )
        .await
        .map_err(extend)?;
        let can_manage_auth = policy
            .can_access_harness(
                &principal,
                &scope,
                Some(&instance_id),
                AiHarnessControlPlaneAction::ManageAccountAuth,
            )
            .await;
        let state = account_service(context)?
            .auth_flow_state(&principal, scope, instance_id)
            .await
            .map_err(extend)?;
        state.validate().map_err(service_output_invalid)?;
        if can_manage_auth {
            Ok(state.to_view())
        } else {
            Ok(state.to_status_only_view())
        }
    }

    /// Reads the lightweight quota/plan-limit snapshot for one harness instance.
    async fn ai_harness_quota(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        instance_id: String,
    ) -> async_graphql::Result<AiHarnessQuotaSnapshot> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let scope: AiScope = scope.into();
        let instance_id = AiHarnessInstanceId::new(instance_id).map_err(extend)?;
        authorize(
            context,
            &principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ReadQuota,
        )
        .await?;
        let snapshot = quota_service(context)?
            .quota_snapshot(&principal, scope, instance_id)
            .await
            .map_err(extend)?;
        if snapshot.driver_kind == AiHarnessDriverKind::ANTIGRAVITY {
            return Err(AiError::InvalidConfiguration(
                "quota probing is prohibited for `antigravity` harnesses".to_owned(),
            )
            .extend());
        }
        snapshot.validate().map_err(service_output_invalid)?;
        Ok(snapshot)
    }

    /// Reads bounded lightweight quota snapshots for permitted harness
    /// instances, optionally filtered to one driver family.
    ///
    /// Authorizes scope-level listing (`instance_id = None`) first, then
    /// filters every returned snapshot through the access policy with
    /// `Some(&instance_id)` and drops denied rows before validation.
    async fn ai_harness_quotas(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        driver_kind: Option<String>,
    ) -> async_graphql::Result<Vec<AiHarnessQuotaSnapshot>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let scope: AiScope = scope.into();
        let driver_kind = driver_kind
            .map(AiHarnessDriverKind::new)
            .transpose()
            .map_err(extend)?;
        let policy = access_policy(context)?;
        authorize_harness_control_plane_action(
            policy.as_ref(),
            &principal,
            &scope,
            None,
            AiHarnessControlPlaneAction::ReadQuota,
        )
        .await
        .map_err(extend)?;
        if driver_kind
            .as_ref()
            .is_some_and(|kind| kind.as_str() == AiHarnessDriverKind::ANTIGRAVITY)
        {
            return Err(AiError::InvalidConfiguration(
                "quota probing is prohibited for `antigravity` harnesses".to_owned(),
            )
            .extend());
        }
        let snapshots = quota_service(context)?
            .quota_snapshots(&principal, scope.clone(), driver_kind.clone())
            .await
            .map_err(extend)?;
        let snapshots: Vec<AiHarnessQuotaSnapshot> = snapshots
            .into_iter()
            .filter(|snapshot| snapshot.driver_kind != AiHarnessDriverKind::ANTIGRAVITY)
            .collect();
        let permitted =
            filter_permitted_quota_snapshots(policy.as_ref(), &principal, &scope, snapshots)
                .await?;
        validate_quota_snapshot_list(&permitted, driver_kind.as_ref())
            .map_err(service_output_invalid)?;
        Ok(permitted)
    }

    /// Computes a lightweight pooled quota view across permitted instances of
    /// one driver family.
    ///
    /// Authorizes scope-level listing (`instance_id = None`) first, then
    /// filters every returned snapshot through the access policy with
    /// `Some(&instance_id)` so only permitted instances are validated and
    /// aggregated into the pooled counts and percentages.
    async fn ai_harness_pooled_quota(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        driver_kind: String,
    ) -> async_graphql::Result<AiHarnessPooledQuotaView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let scope: AiScope = scope.into();
        let driver_kind = AiHarnessDriverKind::new(driver_kind).map_err(extend)?;
        let policy = access_policy(context)?;
        authorize_harness_control_plane_action(
            policy.as_ref(),
            &principal,
            &scope,
            None,
            AiHarnessControlPlaneAction::ReadQuota,
        )
        .await
        .map_err(extend)?;
        if driver_kind.as_str() == AiHarnessDriverKind::ANTIGRAVITY {
            return Err(AiError::InvalidInput(
                "quota pooling is prohibited for `antigravity` harnesses".to_owned(),
            )
            .extend());
        }
        let snapshots = quota_service(context)?
            .quota_snapshots(&principal, scope.clone(), Some(driver_kind.clone()))
            .await
            .map_err(extend)?;
        let permitted =
            filter_permitted_quota_snapshots(policy.as_ref(), &principal, &scope, snapshots)
                .await?;
        validate_quota_snapshot_list(&permitted, Some(&driver_kind))
            .map_err(service_output_invalid)?;
        pool_harness_quotas(driver_kind, &permitted).map_err(service_output_invalid)
    }
}
