//! Fake turn planners.

use super::*;

pub(super) struct TestPlanner {
    pub(super) scope: AiScope,
    pub(super) route: AiToolResultEgressRoute,
    pub(super) continuation_count: AtomicUsize,
}

pub(super) struct TestChatPlanner {
    pub(super) scope: AiScope,
    pub(super) continuation_count: AtomicUsize,
}

pub(super) struct TestDynamicPlanner {
    pub(super) scope: AiScope,
    pub(super) route: AiToolResultEgressRoute,
    pub(super) continuation_count: AtomicUsize,
}

#[cfg(feature = "provider-codex-app-server")]
pub(super) struct CanonicalDynamicPlanner {
    pub(super) scope: AiScope,
    pub(super) route: AiToolResultEgressRoute,
    pub(super) plan: AiProviderCallPlan,
}

pub(super) struct TestRetainedChatPlanner {
    pub(super) scope: AiScope,
    pub(super) provider_session: crate::AiProviderSessionTurnPlan,
}

#[async_trait]
impl AiReadOnlyAgentTurnPlanner for TestPlanner {
    async fn initial_plan(&self, lease: &AiRunLease) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        AiReadOnlyAgentTurnPlan::new(
            AiProviderCallPlan::test_plan(lease, self.scope.clone(), false),
            self.route.clone(),
            test_rules(self.scope.clone()),
            false,
        )
    }

    async fn continuation_plan(
        &self,
        lease: &AiRunLease,
        _provider_turns: u32,
        _continuation: AiAgentContinuation,
    ) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        self.continuation_count.fetch_add(1, Ordering::SeqCst);
        AiReadOnlyAgentTurnPlan::new(
            AiProviderCallPlan::test_plan(lease, self.scope.clone(), true),
            self.route.clone(),
            test_rules(self.scope.clone()),
            false,
        )
    }
}

#[async_trait]
impl AiReadOnlyAgentTurnPlanner for TestChatPlanner {
    async fn initial_plan(&self, lease: &AiRunLease) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        AiReadOnlyAgentTurnPlan::new_chat(
            AiProviderCallPlan::test_chat_plan(lease, self.scope.clone()),
            test_rules(self.scope.clone()),
            false,
        )
    }

    async fn continuation_plan(
        &self,
        _lease: &AiRunLease,
        _provider_turns: u32,
        _continuation: AiAgentContinuation,
    ) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        self.continuation_count.fetch_add(1, Ordering::SeqCst);
        Err(AiError::Conflict)
    }
}

#[async_trait]
impl AiReadOnlyAgentTurnPlanner for TestDynamicPlanner {
    async fn initial_plan(&self, lease: &AiRunLease) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        AiReadOnlyAgentTurnPlan::new_experimental_dynamic_tools(
            AiProviderCallPlan::test_plan(lease, self.scope.clone(), false),
            self.route.clone(),
            test_rules(self.scope.clone()),
            false,
        )
    }

    async fn continuation_plan(
        &self,
        _lease: &AiRunLease,
        _provider_turns: u32,
        _continuation: AiAgentContinuation,
    ) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        self.continuation_count.fetch_add(1, Ordering::SeqCst);
        Err(AiError::Conflict)
    }
}

#[cfg(feature = "provider-codex-app-server")]
#[async_trait]
impl AiReadOnlyAgentTurnPlanner for CanonicalDynamicPlanner {
    async fn initial_plan(&self, _lease: &AiRunLease) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        AiReadOnlyAgentTurnPlan::new_experimental_dynamic_tools(
            self.plan.clone(),
            self.route.clone(),
            test_rules(self.scope.clone()),
            false,
        )
    }

    async fn continuation_plan(
        &self,
        _lease: &AiRunLease,
        _provider_turns: u32,
        _continuation: AiAgentContinuation,
    ) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        Err(AiError::Conflict)
    }
}

#[async_trait]
impl AiReadOnlyAgentTurnPlanner for TestRetainedChatPlanner {
    async fn initial_plan(&self, lease: &AiRunLease) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        AiReadOnlyAgentTurnPlan::new_chat(
            AiProviderCallPlan::test_chat_plan(lease, self.scope.clone()),
            test_rules(self.scope.clone()),
            false,
        )?
        .with_provider_session(self.provider_session.clone())
    }

    async fn continuation_plan(
        &self,
        _lease: &AiRunLease,
        _provider_turns: u32,
        _continuation: AiAgentContinuation,
    ) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        Err(AiError::Conflict)
    }
}

pub(super) struct InvalidContinuationPlanner {
    pub(super) scope: AiScope,
    pub(super) route: AiToolResultEgressRoute,
}

pub(super) struct AdoptionOnlyPlanner {
    pub(super) scope: AiScope,
    pub(super) route: AiToolResultEgressRoute,
    pub(super) continuation_count: AtomicUsize,
}

#[async_trait]
impl AiReadOnlyAgentTurnPlanner for AdoptionOnlyPlanner {
    async fn initial_plan(&self, _lease: &AiRunLease) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        Err(AiError::Conflict)
    }

    async fn continuation_plan(
        &self,
        lease: &AiRunLease,
        _provider_turns: u32,
        _continuation: AiAgentContinuation,
    ) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        self.continuation_count.fetch_add(1, Ordering::SeqCst);
        AiReadOnlyAgentTurnPlan::new(
            AiProviderCallPlan::test_plan(lease, self.scope.clone(), true),
            self.route.clone(),
            test_rules(self.scope.clone()),
            false,
        )
    }
}

#[async_trait]
impl AiReadOnlyAgentTurnPlanner for InvalidContinuationPlanner {
    async fn initial_plan(&self, lease: &AiRunLease) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        AiReadOnlyAgentTurnPlan::new(
            AiProviderCallPlan::test_plan(lease, self.scope.clone(), false),
            self.route.clone(),
            test_rules(self.scope.clone()),
            false,
        )
    }

    async fn continuation_plan(
        &self,
        lease: &AiRunLease,
        _provider_turns: u32,
        _continuation: AiAgentContinuation,
    ) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        AiReadOnlyAgentTurnPlan::new(
            AiProviderCallPlan::test_plan(lease, self.scope.clone(), false),
            self.route.clone(),
            test_rules(self.scope.clone()),
            false,
        )
    }
}
