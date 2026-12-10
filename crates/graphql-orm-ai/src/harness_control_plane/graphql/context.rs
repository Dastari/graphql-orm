use std::sync::Arc;

use agql_auth::AuthPrincipal;
use async_graphql::{Context, ErrorExtensions};

use crate::{AiError, AiScope};

use super::super::{
    AiHarnessAccountService, AiHarnessControlPlaneAccessPolicy, AiHarnessControlPlaneAction,
    AiHarnessDiscoveryService, AiHarnessInstanceId, AiHarnessMaintenanceService,
    AiHarnessModelCatalogService, AiHarnessQuotaService, authorize_harness_control_plane_action,
};

pub(super) fn access_policy(
    context: &Context<'_>,
) -> async_graphql::Result<Arc<dyn AiHarnessControlPlaneAccessPolicy>> {
    context
        .data_opt::<Arc<dyn AiHarnessControlPlaneAccessPolicy>>()
        .cloned()
        .ok_or_else(|| AiError::Forbidden.extend())
}

pub(super) async fn authorize(
    context: &Context<'_>,
    principal: &AuthPrincipal,
    scope: &AiScope,
    instance_id: Option<&AiHarnessInstanceId>,
    action: AiHarnessControlPlaneAction,
) -> async_graphql::Result<()> {
    let policy = access_policy(context)?;
    authorize_harness_control_plane_action(policy.as_ref(), principal, scope, instance_id, action)
        .await
        .map_err(extend)
}

pub(super) fn discovery_service(
    context: &Context<'_>,
) -> async_graphql::Result<Arc<dyn AiHarnessDiscoveryService>> {
    context
        .data_opt::<Arc<dyn AiHarnessDiscoveryService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI harness discovery service is missing".to_owned())
                .extend()
        })
}

pub(super) fn model_catalog_service(
    context: &Context<'_>,
) -> async_graphql::Result<Arc<dyn AiHarnessModelCatalogService>> {
    context
        .data_opt::<Arc<dyn AiHarnessModelCatalogService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI harness model catalog service is missing".to_owned())
                .extend()
        })
}

pub(super) fn maintenance_service(
    context: &Context<'_>,
) -> async_graphql::Result<Arc<dyn AiHarnessMaintenanceService>> {
    context
        .data_opt::<Arc<dyn AiHarnessMaintenanceService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI harness maintenance service is missing".to_owned())
                .extend()
        })
}

pub(super) fn account_service(
    context: &Context<'_>,
) -> async_graphql::Result<Arc<dyn AiHarnessAccountService>> {
    context
        .data_opt::<Arc<dyn AiHarnessAccountService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI harness account service is missing".to_owned())
                .extend()
        })
}

pub(super) fn quota_service(
    context: &Context<'_>,
) -> async_graphql::Result<Arc<dyn AiHarnessQuotaService>> {
    context
        .data_opt::<Arc<dyn AiHarnessQuotaService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI harness quota service is missing".to_owned()).extend()
        })
}

pub(super) fn service_output_invalid(error: AiError) -> async_graphql::Error {
    match error {
        AiError::InvalidConfiguration(message) => AiError::InvalidConfiguration(message).extend(),
        other => AiError::InvalidConfiguration(format!(
            "AI harness control-plane service returned invalid data: {other}"
        ))
        .extend(),
    }
}

pub(super) fn extend(error: AiError) -> async_graphql::Error {
    error.extend()
}
