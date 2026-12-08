#[cfg(feature = "provider-codex-app-server")]
use std::fmt;

use serde::{Deserialize, Serialize};

use super::{ProviderError, valid_web_domain};

/// Custom function definition sent to a provider after local authorization.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelToolDefinition {
    /// Stable local catalog ID.
    pub tool_id: String,
    /// Provider-safe function name used only for this model request.
    pub provider_name: String,
    /// Exact local descriptor fingerprint.
    pub fingerprint: String,
    /// Bounded model-facing description.
    pub description: String,
    /// JSON Schema for arguments.
    pub parameters: serde_json::Value,
    /// Request provider-side strict schema enforcement when supported.
    pub strict: bool,
    /// Allow a reviewed provider-native tool-search implementation to keep
    /// this exact definition out of the initial model context until selected.
    /// This changes delivery only and grants no discovery or execution authority.
    #[serde(default)]
    pub defer_loading: bool,
}

impl ModelToolDefinition {
    pub(crate) fn validate(&self) -> Result<(), ProviderError> {
        let provider_name_valid = !self.provider_name.is_empty()
            && self.provider_name.len() <= 64
            && self
                .provider_name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
        let schema_is_object = self
            .parameters
            .as_object()
            .and_then(|schema| schema.get("type"))
            .and_then(serde_json::Value::as_str)
            == Some("object");
        let schema_is_bounded =
            serde_json::to_vec(&self.parameters).is_ok_and(|encoded| encoded.len() <= 1024 * 1024);
        if self.tool_id.is_empty()
            || self.tool_id.len() > 200
            || !provider_name_valid
            || self.fingerprint.is_empty()
            || self.fingerprint.len() > 512
            || self.description.len() > 2_000
            || !schema_is_object
            || !schema_is_bounded
        {
            return Err(ProviderError::InvalidRequest);
        }
        Ok(())
    }
}

/// An immutable offer or native admission entry. Cache compilation failure as
/// well as success so a malformed schema remains a refusal on every call.
pub(crate) struct ModelToolOffer {
    definition: ModelToolDefinition,
    pub(super) validator:
        std::sync::OnceLock<Option<std::panic::AssertUnwindSafe<jsonschema::Validator>>>,
}

impl ModelToolOffer {
    pub(crate) fn new(definition: ModelToolDefinition) -> Self {
        Self {
            definition,
            validator: std::sync::OnceLock::new(),
        }
    }

    pub(crate) fn definition(&self) -> &ModelToolDefinition {
        &self.definition
    }

    pub(crate) fn validator(&self) -> Result<&jsonschema::Validator, ProviderError> {
        self.validator
            .get_or_init(|| {
                self.definition.validate().ok()?;
                jsonschema::validator_for(&self.definition.parameters)
                    .ok()
                    .map(std::panic::AssertUnwindSafe)
            })
            .as_ref()
            .map(|validator| &validator.0)
            .ok_or(ProviderError::InvalidRequest)
    }
}

#[cfg(feature = "provider-codex-app-server")]
impl fmt::Debug for ModelToolOffer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.definition, formatter)
    }
}

#[cfg(feature = "provider-codex-app-server")]
impl PartialEq for ModelToolOffer {
    fn eq(&self, other: &Self) -> bool {
        self.definition == other.definition
    }
}

/// Explicit host-selected web-search domain policy.
///
/// An unrestricted public search is represented by [`Self::PublicWeb`], never
/// by an empty allow/block collection. The provider tool remains disabled when
/// no [`ModelBuiltinTool::WebSearch`] is present in the request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ModelWebSearchDomainPolicy {
    /// Search the provider's public-web index without a domain filter.
    PublicWeb,
    /// Search only these host-approved domains and their subdomains.
    AllowedDomains {
        /// Non-empty normalized domain collection, without URL schemes.
        domains: Vec<String>,
    },
    /// Search the public web while excluding these host-selected domains.
    BlockedDomains {
        /// Non-empty normalized domain collection, without URL schemes.
        domains: Vec<String>,
    },
}

impl ModelWebSearchDomainPolicy {
    /// Creates one canonical allow-domain policy.
    ///
    /// Domains are converted to lowercase and sorted. Duplicate, wildcard,
    /// malformed, empty, or over-bound input fails closed.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidRequest`] unless one to one hundred
    /// distinct provider-compatible domains are supplied.
    pub fn allowed_domains(domains: Vec<String>) -> Result<Self, ProviderError> {
        Ok(Self::AllowedDomains {
            domains: normalize_web_search_domains(domains)?,
        })
    }

    /// Creates one canonical block-domain policy.
    ///
    /// Domains are converted to lowercase and sorted. Duplicate, wildcard,
    /// malformed, empty, or over-bound input fails closed.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidRequest`] unless one to one hundred
    /// distinct provider-compatible domains are supplied.
    pub fn blocked_domains(domains: Vec<String>) -> Result<Self, ProviderError> {
        Ok(Self::BlockedDomains {
            domains: normalize_web_search_domains(domains)?,
        })
    }

    pub(super) fn validate(&self) -> bool {
        match self {
            Self::PublicWeb => true,
            Self::AllowedDomains { domains } | Self::BlockedDomains { domains } => {
                normalize_web_search_domains(domains.clone())
                    .is_ok_and(|normalized| normalized == *domains)
            }
        }
    }
}

fn normalize_web_search_domains(mut domains: Vec<String>) -> Result<Vec<String>, ProviderError> {
    if domains.is_empty() || domains.len() > 100 {
        return Err(ProviderError::InvalidRequest);
    }
    for domain in &mut domains {
        if domain.starts_with("*.") || !valid_web_domain(domain) {
            return Err(ProviderError::InvalidRequest);
        }
        domain.make_ascii_lowercase();
    }
    domains.sort_unstable();
    if domains.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(ProviderError::InvalidRequest);
    }
    Ok(domains)
}

/// Provider-hosted tool requested for one model call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ModelBuiltinTool {
    /// Provider-hosted web search.
    WebSearch {
        /// Explicit administrator-authored public/filtered domain policy.
        domains: ModelWebSearchDomainPolicy,
    },
    /// Reserved provider-hosted file search shape.
    ///
    /// This variant is rejected by [`ModelRequest::validate`]. Raw provider
    /// store identifiers cannot prove creation, scope, retention, cost, or
    /// cleanup authority. A future implementation must replace them with
    /// crate-authored logical references resolved from durable lifecycle state.
    ///
    /// [`ModelRequest::validate`]: super::ModelRequest::validate
    FileSearch {
        /// Legacy raw provider store references; never accepted for transport.
        store_ids: Vec<String>,
        /// Requested result count; never accepted for transport.
        maximum_results: Option<u32>,
    },
    /// Provider-hosted code interpreter.
    CodeInterpreter,
    /// Provider-hosted image generation.
    ImageGeneration,
}
