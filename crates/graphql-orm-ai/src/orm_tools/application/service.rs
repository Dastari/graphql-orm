//! `OrmAiApplicationToolCallService` definition, constructor, accessors, and test fault hooks.

use std::sync::Arc;

use agql_auth::Clock;

#[cfg(test)]
use crate::AiError;
use crate::{AiEgressDecisionAudit, AiRuntime, OrmAiRunService};

use super::super::types::AiApplicationToolCallLimits;
#[cfg(test)]
use super::super::types::{AutomaticMutationTestFault, UnapprovedToolMode};

/// Executes exact registered application queries through current auth and the
/// ordinary GraphQL resolver path, then protects and fences their results.
#[derive(Clone)]
pub struct OrmAiApplicationToolCallService {
    pub(in crate::orm_tools) run_service: OrmAiRunService,
    pub(in crate::orm_tools) runtime: Arc<AiRuntime>,
    pub(in crate::orm_tools) egress_audit: Arc<dyn AiEgressDecisionAudit>,
    pub(in crate::orm_tools) clock: Arc<dyn Clock>,
    pub(in crate::orm_tools) limits: AiApplicationToolCallLimits,
    #[cfg(test)]
    pub(in crate::orm_tools) automatic_mutation_fault: Option<AutomaticMutationTestFault>,
}

impl OrmAiApplicationToolCallService {
    /// Creates a protected ORM-backed application-tool service.
    pub fn new(
        run_service: OrmAiRunService,
        runtime: Arc<AiRuntime>,
        egress_audit: Arc<dyn AiEgressDecisionAudit>,
        clock: Arc<dyn Clock>,
        limits: AiApplicationToolCallLimits,
    ) -> Self {
        Self {
            run_service,
            runtime,
            egress_audit,
            clock,
            limits,
            #[cfg(test)]
            automatic_mutation_fault: None,
        }
    }

    pub(crate) fn runtime(&self) -> &AiRuntime {
        &self.runtime
    }

    pub(crate) fn run_service(&self) -> &OrmAiRunService {
        &self.run_service
    }

    pub(crate) fn egress_audit(&self) -> &dyn AiEgressDecisionAudit {
        self.egress_audit.as_ref()
    }

    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn with_automatic_mutation_fault(
        mut self,
        fault: AutomaticMutationTestFault,
    ) -> Self {
        self.automatic_mutation_fault = Some(fault);
        self
    }

    #[cfg(test)]
    pub(in crate::orm_tools) fn inject_automatic_mutation_fault(
        &self,
        mode: UnapprovedToolMode,
        fault: AutomaticMutationTestFault,
    ) -> Result<(), AiError> {
        if matches!(mode, UnapprovedToolMode::AutomaticMutation)
            && self.automatic_mutation_fault == Some(fault)
        {
            return Err(AiError::PersistenceFailed);
        }
        Ok(())
    }
}
