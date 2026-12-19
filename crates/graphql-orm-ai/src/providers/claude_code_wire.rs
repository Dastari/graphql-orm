//! Strict Claude Code stream-json wire process over deployment-owned bounded
//! stdio pipes.

mod notifications;
mod process;
mod prompt;
mod quota;
mod session;
mod transport;

pub use process::AiClaudeCodeWireProcess;
pub use transport::AiClaudeCodeWireTransport;

#[cfg(all(test, unix))]
mod tests_live;
#[cfg(test)]
mod tests_protocol;
#[cfg(test)]
mod tests_quota;
#[cfg(test)]
mod tests_resolved_writes;
#[cfg(test)]
pub(super) mod tests_support;
#[cfg(test)]
mod tests_tolerance;

#[cfg(test)]
pub(crate) mod tests {
    #[cfg(feature = "sqlite")]
    pub(crate) use super::tests_support::{ClaudeExecutorWireFactory, ClaudeReferenceWireFactory};
}
