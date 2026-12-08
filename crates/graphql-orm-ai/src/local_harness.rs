//! Deployment-registered installed local-harness boundary.

mod driver;
mod limits;
mod process;
mod protocol;
mod provider;
mod registration;
mod registry;
mod validation;

pub use driver::{AiJsonLinesLocalHarnessDriver, AiLocalHarnessDriver};
pub use limits::AiLocalHarnessLimits;
pub use process::{
    AiLocalHarnessProcess, AiLocalHarnessProcessError, AiLocalHarnessProcessLauncher,
    AiLocalHarnessProcessOutput,
};
pub use provider::AiLocalHarnessProvider;
pub use registration::AiLocalHarnessRegistration;
pub use registry::AiLocalHarnessRegistry;
