//! Strict Grok ACP wire process over deployment-owned bounded pipes.

mod notifications;
mod process;
mod prompt;
mod session;
mod transport;

pub use process::AiGrokAcpWireProcess;
pub use transport::AiGrokAcpWireTransport;

#[cfg(all(test, unix))]
mod tests_live;
#[cfg(test)]
mod tests_notifications_and_retries;
#[cfg(test)]
mod tests_protocol;
#[cfg(test)]
mod tests_resolved_writes;
#[cfg(test)]
mod tests_settings;
#[cfg(test)]
mod tests_support;
#[cfg(test)]
mod tests_tolerance;

#[cfg(test)]
pub(crate) mod tests {
    #[cfg(feature = "sqlite")]
    pub(crate) use super::tests_support::{ExecutorWireFactory, ReferenceWireFactory};
}
