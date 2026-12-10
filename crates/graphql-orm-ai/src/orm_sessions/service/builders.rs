//! Fluent configuration builders for [`OrmAiSessionService`].

use std::sync::Arc;

use super::super::types::AiSessionServiceLimits;
use super::types::OrmAiSessionService;
#[cfg(doc)]
use crate::AiError;

impl OrmAiSessionService {
    /// Overrides the clock used to stamp persisted session, message, and
    /// initial run scheduling timestamps (`next_attempt_at`, `created_at`,
    /// `last_activity_at`).
    ///
    /// Defaults to [`agql_auth::SystemClock`] when not called. Sharing one
    /// clock across `OrmAiSessionService` and [`crate::OrmAiRunService`]
    /// keeps new runs claimable exactly when the run service's clock says
    /// they are due.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn agql_auth::Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Accepts per-message entity references of the registry's kinds.
    ///
    /// Without a registry, a message that carries any reference is rejected
    /// with [`AiError::InvalidInput`]. With one, each reference is resolved by
    /// the registry's host hook as the sending principal, after the session's
    /// write policy and ownership are established and before anything is
    /// stored. A reference never grants access: one that resolves to nothing,
    /// is denied or fails is stored without data and reported as a notice.
    #[must_use]
    pub fn with_entity_references(mut self, registry: crate::AiEntityReferenceRegistry) -> Self {
        self.entity_references = Some(registry);
        self
    }

    /// Installs the single host admission boundary for generic and host session creation.
    /// Explicit selections are refused without it. Legacy unbound sessions are
    /// never assigned the current default during message submission.
    #[must_use]
    pub fn with_execution_selection_resolver(
        mut self,
        resolver: Arc<dyn crate::AiSessionExecutionSelectionResolver>,
    ) -> Self {
        self.execution_selection_resolver = Some(resolver);
        self
    }

    /// Overrides bounded service limits.
    #[must_use]
    pub fn with_limits(mut self, limits: AiSessionServiceLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Opts new runs into the host's explicit, bounded run-authorization policy.
    /// Existing runs and ordinary session reads retain their original authority.
    /// Delegated and sessionless credentials are refused before issuance with
    /// or without it; run authorization is not an opt-in for them.
    #[must_use]
    pub fn with_run_authorization(mut self, authorization: Arc<crate::AiRunAuthorization>) -> Self {
        self.run_authorization = Some(authorization);
        self
    }

    /// Stamps the host's verified namespace into the reference every new run
    /// and its first title work persist. Subscription services built on this
    /// session service apply the same projection. Without it the reference is
    /// `principal.reference()`, unchanged.
    #[must_use]
    pub fn with_principal_projection(
        mut self,
        projection: Arc<crate::AiPrincipalProjection>,
    ) -> Self {
        self.principal_projection = Some(projection);
        self
    }

    /// Strictly resolves each new submission's final reference before any
    /// write. The resolver must return exactly that reference and it must still
    /// be live; otherwise submission fails with
    /// [`AiError::ReauthorizationFailed`] and nothing is stored. Under a strict
    /// host resolver this also refuses a missing projection, because the
    /// unprojected reference does not resolve. A resolver that returns the
    /// reference it was given proves nothing about delegation, so delegated
    /// and sessionless credentials are refused before admission runs.
    #[must_use]
    pub fn with_submission_admission(
        mut self,
        resolver: Arc<dyn agql_auth::CurrentPrincipalResolver>,
        clock: Arc<dyn agql_auth::Clock>,
    ) -> Self {
        self.submission_admission = Some(crate::principal_projection::AiSubmissionAdmission::new(
            resolver, clock,
        ));
        self
    }
}
