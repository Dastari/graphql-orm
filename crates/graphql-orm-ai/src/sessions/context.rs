use std::sync::Arc;

use async_graphql::{Context, ErrorExtensions};

use super::service::AiSessionService;
use crate::AiError;

pub(super) fn service(context: &Context<'_>) -> async_graphql::Result<Arc<dyn AiSessionService>> {
    context
        .data::<Arc<dyn AiSessionService>>()
        .cloned()
        .map_err(|_| {
            AiError::InvalidConfiguration("AI session service is not installed".to_owned()).extend()
        })
}

pub(super) fn triage_service(
    context: &Context<'_>,
) -> async_graphql::Result<Arc<dyn crate::AiSessionTriageService>> {
    context
        .data_opt::<Arc<dyn crate::AiSessionTriageService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI session triage service is not installed".to_owned())
                .extend()
        })
}

pub(super) fn extend(error: AiError) -> async_graphql::Error {
    error.extend()
}
