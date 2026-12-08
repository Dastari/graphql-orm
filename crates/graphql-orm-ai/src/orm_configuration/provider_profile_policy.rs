use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::configuration::ProviderEndpointPathContract;
use crate::persistence::AiProviderProfileRecord;
use crate::{
    AiError, AiOpenAiCompatibleProfileInput, AiOpenAiCompatibleProfileView,
    AiProviderEndpointPolicy, AiProviderKindInput, AiProviderProfileView, AiScope,
};

const OPENAI_COMPATIBLE_DATA_POLICY_VERSION: u32 = 1;

pub(super) const CONFIGURABLE_PROFILE_ENDPOINT_KINDS: [AiProviderKindInput; 3] = [
    AiProviderKindInput::Ollama,
    AiProviderKindInput::OpenAiCompatible,
    AiProviderKindInput::ChatCompletions,
];

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredProviderDataPolicy {
    openai_compatible: StoredOpenAiCompatiblePolicy,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredOpenAiCompatiblePolicy {
    version: u32,
    retention: String,
    custom_tools: bool,
    parallel_tool_calls: bool,
    structured_output: bool,
    provider_retained_continuation: bool,
}

pub(super) fn provider_data_policy(
    provider_kind: AiProviderKindInput,
    compatible: Option<AiOpenAiCompatibleProfileInput>,
) -> Result<serde_json::Value, AiError> {
    match (provider_kind, compatible) {
        (
            kind @ (AiProviderKindInput::OpenAiCompatible | AiProviderKindInput::ChatCompletions),
            Some(profile),
        ) => {
            // Chat Completions has no provider-retained continuation; every
            // turn is a stateless replay.
            if kind == AiProviderKindInput::ChatCompletions
                && profile.provider_retained_continuation
            {
                return Err(AiError::InvalidInput(
                    "Chat Completions profiles cannot retain provider responses".to_owned(),
                ));
            }
            validate_compatible_profile(
                &profile.retention,
                profile.custom_tools,
                profile.parallel_tool_calls,
            )
            .map_err(AiError::InvalidInput)?;
            serde_json::to_value(StoredProviderDataPolicy {
                openai_compatible: StoredOpenAiCompatiblePolicy {
                    version: OPENAI_COMPATIBLE_DATA_POLICY_VERSION,
                    retention: profile.retention,
                    custom_tools: profile.custom_tools,
                    parallel_tool_calls: profile.parallel_tool_calls,
                    structured_output: profile.structured_output,
                    provider_retained_continuation: profile.provider_retained_continuation,
                },
            })
            .map_err(|_| AiError::PersistenceFailed)
        }
        (AiProviderKindInput::OpenAiCompatible | AiProviderKindInput::ChatCompletions, None) => {
            Err(AiError::InvalidInput(
                "OpenAI-compatible profiles require a reviewed capability and retention contract"
                    .to_owned(),
            ))
        }
        (_, Some(_)) => Err(AiError::InvalidInput(
            "OpenAI-compatible configuration is invalid for this provider kind".to_owned(),
        )),
        (_, None) => Ok(json!({})),
    }
}

/// Returns whether an update would send an attached credential somewhere
/// else: a credential is present and the provider kind or normalized endpoint
/// changes.
pub(super) fn moves_credentialed_endpoint(
    current: &AiProviderProfileRecord,
    provider_kind: &str,
    base_url: Option<&str>,
) -> bool {
    current.credential_reference.is_some()
        && (current.provider_kind != provider_kind || current.base_url.as_deref() != base_url)
}

/// Decides, against the row read inside the update transaction, whether a
/// profile update may proceed and which audit reason it records.
///
/// A move of a credentialed endpoint is allowed only when credential authority
/// was checked for that move before the transaction; otherwise it is refused
/// as forbidden.
pub(super) fn update_reason_code(
    current: &AiProviderProfileRecord,
    provider_kind: &str,
    base_url: Option<&str>,
    credential_authority_checked: bool,
) -> Result<&'static str, OrmPublicError> {
    if !moves_credentialed_endpoint(current, provider_kind, base_url) {
        Ok("configuration_updated")
    } else if credential_authority_checked {
        Ok("credentialed_endpoint_changed")
    } else {
        Err(OrmPublicError::new(OrmErrorCode::Forbidden))
    }
}

pub(super) fn provider_view(
    record: &AiProviderProfileRecord,
) -> Result<AiProviderProfileView, AiError> {
    let openai_compatible = if record.provider_kind
        == AiProviderKindInput::OpenAiCompatible.as_str()
        || record.provider_kind == AiProviderKindInput::ChatCompletions.as_str()
    {
        if record
            .data_policy
            .as_object()
            .is_some_and(serde_json::Map::is_empty)
        {
            // Profiles created before the typed contract was introduced remain
            // visible but cannot construct the compatible transport adapter.
            None
        } else {
            let stored: StoredProviderDataPolicy =
                serde_json::from_value(record.data_policy.clone()).map_err(|_| {
                    AiError::InvalidConfiguration(
                        "invalid OpenAI-compatible provider data policy".to_owned(),
                    )
                })?;
            if stored.openai_compatible.version != OPENAI_COMPATIBLE_DATA_POLICY_VERSION {
                return Err(AiError::InvalidConfiguration(
                    "unsupported OpenAI-compatible provider data-policy version".to_owned(),
                ));
            }
            validate_compatible_profile(
                &stored.openai_compatible.retention,
                stored.openai_compatible.custom_tools,
                stored.openai_compatible.parallel_tool_calls,
            )
            .map_err(AiError::InvalidConfiguration)?;
            Some(AiOpenAiCompatibleProfileView {
                retention: stored.openai_compatible.retention,
                custom_tools: stored.openai_compatible.custom_tools,
                parallel_tool_calls: stored.openai_compatible.parallel_tool_calls,
                structured_output: stored.openai_compatible.structured_output,
                provider_retained_continuation: stored
                    .openai_compatible
                    .provider_retained_continuation,
            })
        }
    } else {
        if !record
            .data_policy
            .as_object()
            .is_some_and(serde_json::Map::is_empty)
        {
            return Err(AiError::InvalidConfiguration(
                "unexpected provider data policy".to_owned(),
            ));
        }
        None
    };
    Ok(AiProviderProfileView {
        id: record.id,
        scope_kind: record.scope_kind.clone(),
        scope_id: record.scope_id.clone(),
        tenant_id: record.tenant_id.clone(),
        provider_kind: record.provider_kind.clone(),
        display_name: record.display_name.clone(),
        base_url: record.base_url.clone(),
        openai_compatible,
        credential_configured: record.credential_reference.is_some(),
        enabled: record.enabled,
        row_version: record.row_version,
        updated_at: record.updated_at,
    })
}

fn validate_compatible_profile(
    retention: &str,
    custom_tools: bool,
    parallel_tool_calls: bool,
) -> Result<(), String> {
    if retention.is_empty()
        || retention.len() > 200
        || !retention
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
    {
        return Err("invalid OpenAI-compatible retention label".to_owned());
    }
    if parallel_tool_calls && !custom_tools {
        return Err(
            "parallel OpenAI-compatible tool calls require custom-tool capability".to_owned(),
        );
    }
    Ok(())
}

pub(super) fn profile_scope(record: &AiProviderProfileRecord) -> AiScope {
    AiScope {
        kind: record.scope_kind.clone(),
        id: record.scope_id.clone(),
        tenant_id: record.tenant_id.clone(),
    }
}

pub(super) fn profile_endpoint_path_contract(
    kind: AiProviderKindInput,
) -> Result<ProviderEndpointPathContract, AiError> {
    kind.endpoint_path_contract().ok_or_else(|| {
        AiError::InvalidConfiguration(
            "configurable provider endpoint has no path contract".to_owned(),
        )
    })
}

pub(super) fn normalize_endpoint(
    kind: AiProviderKindInput,
    base_url: Option<String>,
    endpoint_policy: &dyn AiProviderEndpointPolicy,
) -> Result<Option<String>, AiError> {
    if !CONFIGURABLE_PROFILE_ENDPOINT_KINDS.contains(&kind) {
        return if base_url.is_none() {
            Ok(None)
        } else {
            Err(AiError::InvalidInput(
                "native provider endpoints are deployment-fixed".to_owned(),
            ))
        };
    }
    let raw = base_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| AiError::InvalidInput("provider endpoint is required".to_owned()))?;
    use crate::configuration::ProviderEndpointError;
    let url = crate::configuration::parse_provider_endpoint(raw).map_err(|error| {
        AiError::InvalidInput(
            match error {
                ProviderEndpointError::InvalidUrl => "invalid provider endpoint",
                ProviderEndpointError::UnsafeShape => "unsafe provider endpoint",
            }
            .to_owned(),
        )
    })?;
    profile_endpoint_path_contract(kind)?.validate(&url)?;
    if !crate::configuration::provider_endpoint_permitted(endpoint_policy, kind, &url) {
        return Err(AiError::Forbidden);
    }
    Ok(Some(url.to_string()))
}
