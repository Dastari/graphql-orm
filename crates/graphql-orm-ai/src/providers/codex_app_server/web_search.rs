//! Native web-search types, thread settings and bounded result parsing.

use serde_json::{Value, json};

use super::constants::{
    DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES, MAXIMUM_WEB_SEARCH_FIELD_BYTES,
    MAXIMUM_WEB_SEARCH_RESULT_BYTES_PER_CALL, MAXIMUM_WEB_SEARCH_RESULTS_PER_CALL,
};
use super::turn_input::AiCodexAppServerWebSearchTurnConfig;
use super::validation::valid_reference;
use crate::{ModelWebSearchDomainPolicy, ProviderError};

/// Bounded provider-authored action associated with one native web-search item.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiCodexAppServerWebSearchAction {
    /// One search query or provider-authored query batch.
    Search {
        /// Optional primary query.
        query: Option<String>,
        /// Optional provider-authored query batch.
        queries: Vec<String>,
    },
    /// Open one provider-selected result page.
    OpenPage {
        /// Optional bounded provider-observed HTTP or HTTPS page URL.
        url: Option<String>,
    },
    /// Find one pattern in a provider-selected page.
    FindInPage {
        /// Optional bounded provider-observed HTTP or HTTPS page URL.
        url: Option<String>,
        /// Optional bounded pattern.
        pattern: Option<String>,
    },
    /// Provider reported another bounded web-search action without details.
    Other,
}

/// One validated structured result exposed by a native web-search completion.
///
/// Result metadata is provider-authored and is not a trust or classification
/// proof. The adapter verifies an HTTPS URL, matching normalized host, bounded
/// text, and the active allow-domain policy before exposing it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiCodexAppServerWebSearchResult {
    domain: String,
    url: String,
    title: String,
    snippet: String,
    reference_id: String,
}

impl AiCodexAppServerWebSearchResult {
    /// Normalized result domain.
    pub fn domain(&self) -> &str {
        &self.domain
    }

    /// Validated HTTPS result URL.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Provider-authored result title.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Provider-authored result snippet.
    pub fn snippet(&self) -> &str {
        &self.snippet
    }

    /// Opaque provider result reference.
    pub fn reference_id(&self) -> &str {
        &self.reference_id
    }
}

pub(super) fn developer_instructions_with_web_search_limit(
    base: Option<String>,
    web_search: Option<&AiCodexAppServerWebSearchTurnConfig>,
) -> Value {
    let Some(web_search) = web_search else {
        return base.map_or(Value::Null, Value::String);
    };
    let limit = format!(
        "Hosted web search is limited to at most {} calls in each user turn. Stop searching and answer from the available evidence before reaching that limit.",
        web_search.maximum_calls()
    );
    Value::String(match base {
        Some(mut base) => {
            base.push_str("\n\n");
            base.push_str(&limit);
            base
        }
        None => limit,
    })
}

pub(super) fn closed_thread_config(
    web_search: Option<&AiCodexAppServerWebSearchTurnConfig>,
) -> Value {
    let mut config = serde_json::Map::new();
    for feature in DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES {
        let enabled = *feature == "standalone_web_search" && web_search.is_some();
        config.insert(format!("features.{feature}"), Value::Bool(enabled));
    }
    config.insert("tools.update_plan.enabled".to_owned(), Value::Bool(false));
    config.insert(
        "web_search".to_owned(),
        Value::String(if web_search.is_some() {
            "live".to_owned()
        } else {
            "disabled".to_owned()
        }),
    );
    if let Some(AiCodexAppServerWebSearchTurnConfig {
        domain_policy: ModelWebSearchDomainPolicy::AllowedDomains { domains },
        ..
    }) = web_search
    {
        config.insert(
            "tools.web_search.allowed_domains".to_owned(),
            json!(domains),
        );
    }
    Value::Object(config)
}

pub(super) fn parse_web_search_action(
    value: Option<&Value>,
    completed_query: &str,
    domain_policy: &ModelWebSearchDomainPolicy,
) -> Result<Option<AiCodexAppServerWebSearchAction>, ProviderError> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let object = value.as_object().ok_or(ProviderError::Rejected)?;
    let action_type = object
        .get("type")
        .and_then(Value::as_str)
        .ok_or(ProviderError::Rejected)?;
    let action = match action_type {
        "search" => {
            if object
                .keys()
                .any(|key| !matches!(key.as_str(), "queries" | "query" | "type"))
            {
                return Err(ProviderError::Rejected);
            }
            let query = bounded_optional_web_search_string(object.get("query"))?;
            if query.as_deref().is_some_and(|query| {
                !query.trim().is_empty()
                    && !completed_query.trim().is_empty()
                    && query != completed_query
            }) {
                return Err(ProviderError::Rejected);
            }
            let queries = match object.get("queries") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(values)) if values.len() <= 16 => values
                    .iter()
                    .map(|value| {
                        bounded_optional_web_search_string(Some(value))?
                            .filter(|value| !value.trim().is_empty())
                            .ok_or(ProviderError::Rejected)
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                _ => return Err(ProviderError::Rejected),
            };
            if completed_query.trim().is_empty()
                && query.as_deref().is_none_or(|query| query.trim().is_empty())
                && queries.is_empty()
            {
                return Err(ProviderError::Rejected);
            }
            AiCodexAppServerWebSearchAction::Search { query, queries }
        }
        "openPage" => {
            if object
                .keys()
                .any(|key| !matches!(key.as_str(), "type" | "url"))
            {
                return Err(ProviderError::Rejected);
            }
            AiCodexAppServerWebSearchAction::OpenPage {
                url: validate_optional_web_search_url(object.get("url"), domain_policy)?,
            }
        }
        "findInPage" => {
            if object
                .keys()
                .any(|key| !matches!(key.as_str(), "pattern" | "type" | "url"))
            {
                return Err(ProviderError::Rejected);
            }
            AiCodexAppServerWebSearchAction::FindInPage {
                url: validate_optional_web_search_url(object.get("url"), domain_policy)?,
                pattern: bounded_optional_web_search_string(object.get("pattern"))?,
            }
        }
        "other" if object.len() == 1 => AiCodexAppServerWebSearchAction::Other,
        _ => return Err(ProviderError::Rejected),
    };
    Ok(Some(action))
}

fn bounded_optional_web_search_string(
    value: Option<&Value>,
) -> Result<Option<String>, ProviderError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value))
            if value.len() <= MAXIMUM_WEB_SEARCH_FIELD_BYTES && !value.contains('\0') =>
        {
            Ok(Some(value.clone()))
        }
        _ => Err(ProviderError::Rejected),
    }
}

fn validate_optional_web_search_url(
    value: Option<&Value>,
    domain_policy: &ModelWebSearchDomainPolicy,
) -> Result<Option<String>, ProviderError> {
    let Some(value) = bounded_optional_web_search_string(value)? else {
        return Ok(None);
    };
    validate_observed_web_search_url(&value, None, domain_policy)?;
    Ok(Some(value))
}

pub(super) fn parse_web_search_results(
    value: Option<&Value>,
    domain_policy: &ModelWebSearchDomainPolicy,
) -> Result<Vec<AiCodexAppServerWebSearchResult>, ProviderError> {
    let values = match value {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(values)) if values.len() <= MAXIMUM_WEB_SEARCH_RESULTS_PER_CALL => values,
        _ => return Err(ProviderError::Rejected),
    };
    // Codex deliberately keeps this array opaque at the app-server boundary
    // so result fields and result kinds can evolve independently. Bound the
    // complete wire payload before selecting the stable metadata subset that
    // this adapter is prepared to expose.
    if serde_json::to_vec(values)
        .map_err(|_| ProviderError::Rejected)?
        .len()
        > MAXIMUM_WEB_SEARCH_RESULT_BYTES_PER_CALL
    {
        return Err(ProviderError::Rejected);
    }
    let mut results = Vec::new();
    for value in values {
        let Some(object) = value.as_object() else {
            continue;
        };
        // Unknown opaque entries remain available to the provider's own model
        // context but never become trusted or typed host metadata.
        if object.get("type").and_then(Value::as_str) != Some("text_result") {
            continue;
        }
        let bounded = |key: &str| {
            object.get(key).and_then(Value::as_str).filter(|value| {
                value.len() <= MAXIMUM_WEB_SEARCH_FIELD_BYTES && !value.contains('\0')
            })
        };
        let domain = bounded("domain");
        if let Some(domain) = domain
            && (domain != domain.to_ascii_lowercase()
                || !crate::provider::valid_web_domain(domain)
                || !web_search_domain_allowed(domain, domain_policy))
        {
            return Err(ProviderError::Rejected);
        }
        let url = bounded("url");
        if let Some(url) = url {
            validate_observed_web_search_url(url, domain, domain_policy)?;
        }
        // Codex keeps result records opaque and may emit a partial text result
        // for a completed attempt that found no retrievable page. Such a
        // record remains available to the provider's own model context, but
        // it is not promoted to trusted host metadata. Present domain/URL
        // fields were still policy-checked above.
        let (Some(domain), Some(url), Some(title), Some(snippet), Some(reference_id)) = (
            domain,
            url,
            bounded("title"),
            bounded("snippet"),
            bounded("ref_id"),
        ) else {
            continue;
        };
        if !valid_reference(reference_id) {
            return Err(ProviderError::Rejected);
        }
        if url::Url::parse(url)
            .map_err(|_| ProviderError::Rejected)?
            .scheme()
            != "https"
        {
            continue;
        }
        results.push(AiCodexAppServerWebSearchResult {
            domain: domain.to_owned(),
            url: url.to_owned(),
            title: title.to_owned(),
            snippet: snippet.to_owned(),
            reference_id: reference_id.to_owned(),
        });
    }
    Ok(results)
}

fn validate_observed_web_search_url(
    value: &str,
    expected_domain: Option<&str>,
    domain_policy: &ModelWebSearchDomainPolicy,
) -> Result<(), ProviderError> {
    let parsed = url::Url::parse(value).map_err(|_| ProviderError::Rejected)?;
    let domain = parsed
        .host_str()
        .filter(|domain| crate::provider::valid_web_domain(domain))
        .ok_or(ProviderError::Rejected)?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || expected_domain.is_some_and(|expected| expected != domain)
        || !web_search_domain_allowed(domain, domain_policy)
    {
        return Err(ProviderError::Rejected);
    }
    Ok(())
}

fn web_search_domain_allowed(domain: &str, domain_policy: &ModelWebSearchDomainPolicy) -> bool {
    match domain_policy {
        ModelWebSearchDomainPolicy::PublicWeb => true,
        ModelWebSearchDomainPolicy::AllowedDomains { domains } => domains.iter().any(|allowed| {
            domain == allowed
                || domain
                    .strip_suffix(allowed)
                    .is_some_and(|prefix| prefix.ends_with('.'))
        }),
        ModelWebSearchDomainPolicy::BlockedDomains { .. } => false,
    }
}
