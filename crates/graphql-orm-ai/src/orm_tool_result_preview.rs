//! ORM-backed current-owner application-tool result preview service.

mod admission;
mod helpers;
mod preview;
mod service;

#[cfg(test)]
mod tests;

pub use service::OrmAiToolCallResultPreviewService;
