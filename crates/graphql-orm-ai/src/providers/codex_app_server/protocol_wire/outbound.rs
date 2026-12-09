use serde_json::{Value, json};
use tokio::io::{AsyncWrite, AsyncWriteExt};

use super::super::constants::{
    DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES, OPTED_OUT_NOTIFICATION_METHODS,
};
use super::super::turn_input::AiCodexAppServerWebSearchTurnConfig;
use crate::{ModelWebSearchDomainPolicy, ProviderError};

pub(in super::super) fn initialization_capabilities(experimental_api: bool) -> Value {
    let mut capabilities = serde_json::Map::from_iter([(
        "optOutNotificationMethods".to_owned(),
        json!(OPTED_OUT_NOTIFICATION_METHODS),
    )]);
    if experimental_api {
        capabilities.insert("experimentalApi".to_owned(), Value::Bool(true));
    }
    Value::Object(capabilities)
}

pub(in super::super) fn developer_instructions_with_web_search_limit(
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

pub(in super::super) fn closed_thread_config(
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

pub(in super::super) async fn write_turn_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &[u8],
) -> Result<(), ProviderError> {
    writer
        .write_all(frame)
        .await
        .map_err(|_| ProviderError::Unavailable)?;
    writer.flush().await.map_err(|_| ProviderError::Unavailable)
}
