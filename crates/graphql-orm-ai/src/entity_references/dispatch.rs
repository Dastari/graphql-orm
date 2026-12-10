//! Ephemeral per-dispatch resolved entity references and dispatch request wrapper.

mod references;
mod request;
mod resolution;
#[cfg(all(
    test,
    any(
        feature = "provider-openai-core",
        feature = "provider-anthropic-core",
        feature = "provider-ollama-core",
        feature = "provider-chat-completions-core"
    )
))]
mod test_support;

pub use references::ModelDispatchReferences;
pub use request::ModelDispatchRequest;
