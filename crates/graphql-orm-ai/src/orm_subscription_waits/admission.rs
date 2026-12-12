//! Final admission of adopted subscription results before provider dispatch.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use uuid::Uuid;

use crate::orm_support::{content_context, map_orm, record_scope};
use crate::persistence::{
    AiSessionRecord, AiSubscriptionWaitAdoptionRecord, AiSubscriptionWaiterRecord,
    AiSubscriptionWaiterRecordWhereInput, AiToolCallRecord,
};
use crate::{AiError, AiRunLease, AiToolId};

use super::capability::capability_is_stale;
use super::protected::{ProtectedProviderResult, ProtectedWaitRequest};
use super::service::OrmAiSubscriptionWaitService;

/// Why a provider turn must not carry one durable-wait result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiSubscriptionResultRefusal {
    /// The subscription, or its broker entry, was removed or replaced.
    CapabilityStale,
    /// Current authority, broker host policy included, no longer admits it.
    AuthorityRevoked,
}

impl AiSubscriptionResultRefusal {
    /// The durable code a refused delivery records: `capability_stale` or
    /// `subscription_authority_revoked`.
    pub const fn code(self) -> &'static str {
        match self {
            Self::CapabilityStale => "capability_stale",
            Self::AuthorityRevoked => "subscription_authority_revoked",
        }
    }
}

/// One durable-wait result a provider turn must not carry, by the provider
/// call ID it answers.
///
/// A coordinator refuses a turn that would deliver it now, and replaces it
/// with a fixed withheld marker in stateless replay history. The payload is
/// never sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiWithheldSubscriptionResult {
    provider_call_id: String,
    refusal: AiSubscriptionResultRefusal,
}

impl AiWithheldSubscriptionResult {
    /// Creates one withheld result.
    pub fn new(provider_call_id: impl Into<String>, refusal: AiSubscriptionResultRefusal) -> Self {
        Self {
            provider_call_id: provider_call_id.into(),
            refusal,
        }
    }

    /// Provider call ID the result answers.
    pub fn provider_call_id(&self) -> &str {
        &self.provider_call_id
    }

    /// Why it is withheld.
    pub const fn refusal(&self) -> AiSubscriptionResultRefusal {
        self.refusal
    }
}

/// One unbracketed admission pass: the refused results, and each admitted
/// broker-routed wait's run with the index set it was admitted against.
#[derive(Default)]
struct AdmissionPass {
    brokered: bool,
    withheld: Vec<AiWithheldSubscriptionResult>,
    admitted: Vec<(crate::AiCapabilityRunBinding, String)>,
}

impl OrmAiSubscriptionWaitService {
    /// Re-proves, immediately before consumption hands the adopted result to
    /// the provider, that the wait's subscription is still the registered
    /// capability and, for a broker-routed wait, that the broker still admits
    /// it for the registering run.
    ///
    /// Broker admission is the last step, after the protected request has
    /// been reopened, so a revocation committed while adoption or reopening
    /// awaited still refuses the delivery. The check cannot be atomic with
    /// the provider transport that follows; what is guaranteed is ordering.
    pub(super) async fn readmit_before_consume(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<(), AiError> {
        let adoption =
            AiSubscriptionWaitAdoptionRecord::find_by_id(self.custody_database(), &checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let waiter =
            AiSubscriptionWaiterRecord::find_by_id(self.custody_database(), &adoption.waiter_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let call = AiToolCallRecord::find_by_id(self.custody_database(), &waiter.tool_call_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let session = AiSessionRecord::find_by_id(self.custody_database(), &lease.session_id().0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if waiter.run_id != lease.run_id().0
            || waiter.session_id != lease.session_id().0
            || adoption.run_id != waiter.run_id
            || call.id != waiter.tool_call_id
        {
            return Err(AiError::Conflict);
        }
        let principal_reference = lease.principal_reference();
        let principal = self
            .runtime
            .resolve_current_principal(principal_reference)
            .await?;
        self.ensure_fresh(&principal, principal_reference)?;
        let scope = record_scope(&session);
        let policy = self.current_protection_policy(&principal, &scope).await?;
        let request_value = self
            .open(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_waiters",
                    waiter.id,
                    "protected_request",
                    &scope,
                ),
                waiter
                    .protected_request
                    .as_ref()
                    .ok_or(AiError::PersistenceFailed)?,
            )
            .await?;
        let payload: ProtectedWaitRequest =
            serde_json::from_value(request_value).map_err(|_| AiError::PersistenceFailed)?;
        let provider: ProtectedProviderResult =
            serde_json::from_value(payload.provider_result.clone())
                .map_err(|_| AiError::PersistenceFailed)?;
        let provider_tool = provider.tool_calls.first().ok_or(AiError::Conflict)?;
        let (subscription_id, _) = Self::stored_subscription_call(&payload, provider_tool)?;
        if payload.resolved_call.is_some() != call.provider_tool_id.is_some()
            || call.tool_id != subscription_id.as_str()
        {
            return Err(AiError::Conflict);
        }
        self.current_subscription_capability(&subscription_id, &payload.capability_fingerprint)?;
        self.readmit_stored_broker_call(
            payload.resolved_call.as_ref(),
            principal_reference,
            &waiter,
        )
        .await
        .map(|_| ())
    }

    /// Final admission of every broker-routed wait result this run has
    /// adopted, for a coordinator to apply immediately before it hands a
    /// provider turn to the provider executor.
    ///
    /// Each adopted broker-routed wait of the run is re-checked: its
    /// subscription must still be the registered capability, and the
    /// service's broker must still hold and admit the exact entry for the
    /// registering run. The returned results are refused: a coordinator
    /// fails a turn that would deliver one now, and withholds one in
    /// stateless replay history. Direct waits are not broker-routed and are
    /// never returned.
    ///
    /// Admission reads the broker's revocation version, checks the waits,
    /// rechecks the admitted index fingerprints, and compares the version
    /// again. It retries the entire pass at most three times on drift or
    /// unstable versions. Nothing is awaited after the successful comparison.
    ///
    /// # Errors
    ///
    /// Fails closed for more than 64 adopted waits in one run, an
    /// unresolvable principal, unavailable protection, a malformed wait, or
    /// broker state that cannot be proved stable.
    pub async fn admit_subscription_results(
        &self,
        lease: &AiRunLease,
    ) -> Result<Vec<AiWithheldSubscriptionResult>, AiError> {
        self.admit_bracketed(lease, || async { Ok(Vec::new()) })
            .await
    }

    /// Final admission bracketed by the broker's revocation version.
    ///
    /// Reads the version, checks every adopted broker-routed wait, runs
    /// `fallback` (another adapter's own admission), then rechecks each
    /// admitted wait's index fingerprint and compares the version last.
    /// On change or an unstable version, the entire pass retries up to
    /// three attempts and then fails closed. Nothing is awaited after the final comparison,
    /// so a revocation committed before it always wins.
    pub(crate) async fn admit_bracketed<F, Fut>(
        &self,
        lease: &AiRunLease,
        fallback: F,
    ) -> Result<Vec<AiWithheldSubscriptionResult>, AiError>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<Vec<AiWithheldSubscriptionResult>, AiError>>,
    {
        const MAXIMUM_ATTEMPTS: usize = 3;
        for _ in 0..MAXIMUM_ATTEMPTS {
            let before = self
                .capability_broker
                .as_ref()
                .and_then(|broker| broker.revocation_version());
            let pass = Box::pin(self.check_subscription_results(lease)).await?;
            let mut withheld = pass.withheld;
            withheld.extend(fallback().await?);
            // The final comparison: nothing is awaited after it.
            if !pass.brokered || self.admission_unchanged(before, &pass.admitted) {
                return Ok(withheld);
            }
        }
        Err(AiError::Conflict)
    }

    /// Whether the broker's revocation version still reads `before` and
    /// every admitted wait's current index set is the one it was admitted
    /// against. Synchronous: no await can separate it from the caller.
    fn admission_unchanged(
        &self,
        before: Option<u64>,
        admitted: &[(crate::AiCapabilityRunBinding, String)],
    ) -> bool {
        let Some(broker) = &self.capability_broker else {
            return false;
        };
        before.is_some()
            && admitted.iter().all(|(run, fingerprint)| {
                broker
                    .current_index_set_fingerprint(run)
                    .is_ok_and(|current| &current == fingerprint)
            })
            && broker.revocation_version() == before
    }

    /// One unbracketed admission pass over the run's adopted broker-routed
    /// waits.
    async fn check_subscription_results(
        &self,
        lease: &AiRunLease,
    ) -> Result<AdmissionPass, AiError> {
        const MAXIMUM_ADOPTED_WAITS: usize = 64;
        let waiters = AiSubscriptionWaiterRecord::query(self.custody_database().pool())
            .filter(AiSubscriptionWaiterRecordWhereInput {
                run_id: Some(UuidFilter {
                    eq: Some(lease.run_id().0),
                    ..Default::default()
                }),
                state: Some(StringFilter {
                    eq: Some("adopted".to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .limit(65)
            .fetch_all()
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?;
        if waiters.len() > MAXIMUM_ADOPTED_WAITS {
            return Err(AiError::Conflict);
        }
        let mut brokered = Vec::new();
        for waiter in waiters {
            let call = AiToolCallRecord::find_by_id(self.custody_database(), &waiter.tool_call_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
            if waiter.session_id != lease.session_id().0 || call.run_id != waiter.run_id {
                return Err(AiError::Conflict);
            }
            if call.provider_tool_id.is_some() {
                brokered.push((waiter, call));
            }
        }
        if brokered.is_empty() {
            return Ok(AdmissionPass::default());
        }
        // Brokered waits are admitted only through a broker that versions
        // its revocations.
        if self
            .capability_broker
            .as_ref()
            .is_none_or(|broker| !broker.has_revocation_version())
        {
            return Err(AiError::Forbidden);
        }
        let session = AiSessionRecord::find_by_id(self.custody_database(), &lease.session_id().0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let principal_reference = lease.principal_reference();
        let principal = self
            .runtime
            .resolve_current_principal(principal_reference)
            .await?;
        self.ensure_fresh(&principal, principal_reference)?;
        let scope = record_scope(&session);
        let policy = self.current_protection_policy(&principal, &scope).await?;
        let mut pass = AdmissionPass {
            brokered: true,
            ..AdmissionPass::default()
        };
        for (waiter, call) in brokered {
            let request_value = self
                .open(
                    &policy,
                    content_context(
                        "graphql_orm_ai_subscription_waiters",
                        waiter.id,
                        "protected_request",
                        &scope,
                    ),
                    waiter
                        .protected_request
                        .as_ref()
                        .ok_or(AiError::PersistenceFailed)?,
                )
                .await?;
            let payload: ProtectedWaitRequest =
                serde_json::from_value(request_value).map_err(|_| AiError::PersistenceFailed)?;
            let resolved = payload.resolved_call.as_ref().ok_or(AiError::Conflict)?;
            if resolved.tool_id != call.tool_id
                || resolved.tool_fingerprint != call.tool_fingerprint
            {
                return Err(AiError::Conflict);
            }
            let admitted = match self.current_subscription_capability(
                &AiToolId::parse(resolved.tool_id.clone())?,
                &resolved.tool_fingerprint,
            ) {
                Ok(()) => {
                    Box::pin(self.readmit_stored_broker_call(
                        Some(resolved),
                        principal_reference,
                        &waiter,
                    ))
                    .await
                }
                Err(error) => Err(error),
            };
            match admitted {
                Ok(Some(observed)) => pass.admitted.push(observed),
                Ok(None) => return Err(AiError::Conflict),
                Err(error) if capability_is_stale(&error) => {
                    pass.withheld.push(AiWithheldSubscriptionResult::new(
                        call.provider_call_id,
                        AiSubscriptionResultRefusal::CapabilityStale,
                    ));
                }
                Err(AiError::Forbidden | AiError::NotFound | AiError::ReauthorizationFailed) => {
                    pass.withheld.push(AiWithheldSubscriptionResult::new(
                        call.provider_call_id,
                        AiSubscriptionResultRefusal::AuthorityRevoked,
                    ));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(pass)
    }
}
