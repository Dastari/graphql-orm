//! Continuation handles: issue, resolve and final admission.

use std::sync::Arc;

use agql_auth::PrincipalReference;
use serde_json::json;
use time::OffsetDateTime;
use uuid::Uuid;

use super::arguments::{BrokerExecuteArguments, valid_graphql_name};
use super::broker::AiCapabilityDiscoveryBroker;
use super::constants::AI_CAPABILITY_MAXIMUM_CONTINUATION_PAGES;
use super::continuation::{AiCapabilityContinuation, BrokerContinuation, ContinuedPage};
use super::execution::AiCapabilityExecution;
use super::fingerprints::hash_json;
use super::loaded_binding::LoadedOperationSnapshot;
use super::refusals::{
    invalid_operation, malformed_broker_arguments, stale_capability, stale_selection,
};
use super::session::AiCapabilityBrokerSession;
use super::session_binding::AiCapabilityRunBinding;
use crate::{AiCapabilityKind, AiError};

impl AiCapabilityDiscoveryBroker {
    /// Retains the next page of one executed continuable page and returns its
    /// model-facing handle.
    ///
    /// Call this after the page has executed through
    /// [`crate::AiRuntime::execute_query_capability_page`], with the page info
    /// it returned. Returns `None`, and retains nothing, when there is no
    /// further page, the end cursor is absent or oversized, the chain has
    /// reached [`AI_CAPABILITY_MAXIMUM_CONTINUATION_PAGES`], the loaded binding
    /// has expired, or the execution is not a generated query root.
    ///
    /// The retained state is bound to this session, to the loaded reference
    /// the execution used (and so to its principal, run, attempt, provider
    /// session and every fingerprint proven at load), and to the exact root
    /// and plan of the first page. It expires with the loaded binding. At
    /// most [`AI_CAPABILITY_MAXIMUM_CONTINUATIONS`](super::AI_CAPABILITY_MAXIMUM_CONTINUATIONS) handles are retained.
    pub fn record_continuation(
        &self,
        session: &AiCapabilityBrokerSession,
        execution: &AiCapabilityExecution,
        page_info: &crate::AiGraphqlQueryPageInfo,
    ) -> Option<AiCapabilityContinuation> {
        if execution.capability_kind != AiCapabilityKind::GeneratedQuery {
            return None;
        }
        let cursor = page_info.next_cursor()?;
        if cursor.len() > crate::AI_GRAPHQL_QUERY_MAXIMUM_CURSOR_BYTES {
            return None;
        }
        let page = execution.page_number().checked_add(1)?;
        let now = self.clock.now();
        // Every handle issued from one first-page execution, however often
        // it is recorded, shares that execution's chain.
        let chain = execution.chain.clone()?;
        if page > AI_CAPABILITY_MAXIMUM_CONTINUATION_PAGES
            || chain.exhausted()
            || now >= execution.loaded_expires_at
        {
            return None;
        }
        let handle = hash_json(&json!({
            "version": 1,
            "nonce": Uuid::new_v4(),
            "loaded": execution.audit_reference,
            "page": page,
        }));
        session.record_continuation(
            handle.clone(),
            BrokerContinuation {
                loaded_reference: execution.audit_reference.clone(),
                capability_id: execution.capability_id.clone(),
                contract_fingerprint: execution.contract_fingerprint.clone(),
                operation_name: execution.operation_name.clone(),
                plan: execution.plan.clone(),
                cursor: cursor.to_owned(),
                page,
                expires_at: execution.loaded_expires_at,
                chain,
            },
        );
        Some(AiCapabilityContinuation {
            handle,
            expires_in_seconds: (execution.loaded_expires_at - now).whole_seconds().max(0),
        })
    }

    /// Resolves one continued page: the retained plan and cursor of a handle
    /// this session holds for this exact loaded reference, after the same
    /// checks as a first page.
    pub(super) async fn authorize_continuation(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        snapshot: &LoadedOperationSnapshot,
        parsed: BrokerExecuteArguments,
        handle: &str,
    ) -> Result<AiCapabilityExecution, AiError> {
        let loaded = &snapshot.loaded;
        // The retained query is the whole plan: nothing else may vary. The
        // shape is enforced only after the session is proven to still reach
        // the capability, so a held reference it no longer reaches answers
        // as an unknown one whatever the call carries.
        let operation_valid = parsed
            .operation
            .as_ref()
            .is_none_or(|operation| valid_graphql_name(operation));
        let shape_valid = parsed.arguments.is_empty()
            && parsed.observation.is_none()
            && parsed.selections.is_empty()
            && parsed.relationship_arguments.is_empty()
            && parsed.relationship_maximum_items.is_empty()
            && parsed.maximum_items.is_none()
            && operation_valid;
        let requested_operation = parsed.operation.as_deref().filter(|_| operation_valid);
        if !matches!(
            loaded.capability_kind,
            AiCapabilityKind::GeneratedQuery | AiCapabilityKind::GeneratedEntity
        ) {
            // A capability that is never continued is first checked against
            // the current index and policy exactly as an ordinary execute,
            // so a reference this session no longer reaches answers as it
            // would there (an unknown reference). Only a capability it does
            // reach learns that it cannot be continued.
            Box::pin(self.authorize_loaded_operation(
                principal_reference,
                run,
                session,
                snapshot,
                requested_operation,
            ))
            .await?;
            return Err(AiError::Forbidden);
        }
        // A handle of another loaded reference or session is the same stale
        // selection as an unknown one.
        let loaded_reference = loaded.audit_reference();
        let continuation = session
            .continuation(handle)
            .filter(|continuation| continuation.loaded_reference == loaded_reference)
            .ok_or_else(stale_selection)?;
        if self.clock.now() >= continuation.expires_at {
            return Err(stale_selection());
        }
        // Reserve the execution first, so concurrent redemptions of one
        // chain cannot overspend it, and return it on any refusal below.
        // Every handle of a chain draws on one budget.
        if !continuation.chain.reserve() {
            return Err(stale_selection());
        }
        let checked = async {
            let operation = (loaded.capability_kind == AiCapabilityKind::GeneratedEntity)
                .then_some(continuation.operation_name.as_str());
            let target = self
                .authorize_loaded_operation(principal_reference, run, session, snapshot, operation)
                .await?;
            // The first page's plan stays valid while the root's
            // model-facing contract is unchanged; the page executes
            // against the exact current capability.
            if target.capability_id != continuation.capability_id
                || target.contract_fingerprint != continuation.contract_fingerprint
                || target.capability_kind != AiCapabilityKind::GeneratedQuery
            {
                return Err(stale_capability());
            }
            // The policy checks awaited: the handle must still be retained
            // and unexpired now.
            if !self.continuation_retained(session, handle, continuation.expires_at) {
                return Err(stale_selection());
            }
            // Reached: now the call itself must be a bare continuation of
            // this handle's operation.
            if !shape_valid {
                return Err(malformed_broker_arguments());
            }
            if requested_operation.is_some_and(|operation| operation != continuation.operation_name)
            {
                return Err(invalid_operation());
            }
            Ok(target)
        }
        .await;
        let target = match checked {
            Ok(target) => target,
            Err(error) => {
                continuation.chain.release();
                return Err(error);
            }
        };
        session.record_execute();
        Ok(AiCapabilityExecution {
            capability_id: target.capability_id,
            capability_kind: target.capability_kind,
            capability_fingerprint: target.capability_fingerprint,
            contract_fingerprint: target.contract_fingerprint,
            audit_reference: loaded_reference,
            plan: continuation.plan,
            operation_name: target.operation_name,
            loaded_expires_at: loaded.expires_at,
            chain: Some(continuation.chain),
            continued: Some(ContinuedPage {
                cursor: continuation.cursor,
                page: continuation.page,
                handle: handle.to_owned(),
                expires_at: continuation.expires_at,
                released: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            }),
        })
    }

    fn continuation_retained(
        &self,
        session: &AiCapabilityBrokerSession,
        handle: &str,
        expires_at: OffsetDateTime,
    ) -> bool {
        session.continuation(handle).is_some() && self.clock.now() < expires_at
    }

    /// Final admission of one execution, for the executor to call after
    /// host tool policy and the request context are built, immediately
    /// before the resolver runs.
    ///
    /// A first page is always admitted. A continued page is admitted only
    /// while its handle is still retained by `session` and unexpired; on
    /// refusal its reserved chain execution is returned and
    /// [`AiCapabilityExecution::continuation_refused`] reports it, so the
    /// caller answers with [`AI_CAPABILITY_SELECTION_STALE`](super::AI_CAPABILITY_SELECTION_STALE).
    pub fn continuation_admission<'a>(
        &'a self,
        session: &'a AiCapabilityBrokerSession,
        execution: &'a AiCapabilityExecution,
    ) -> impl Fn() -> bool + Send + Sync + 'a {
        move || {
            let Some(continued) = &execution.continued else {
                return true;
            };
            if self.continuation_retained(session, &continued.handle, continued.expires_at) {
                return true;
            }
            if !continued
                .released
                .swap(true, std::sync::atomic::Ordering::AcqRel)
                && let Some(chain) = &execution.chain
            {
                chain.release();
            }
            false
        }
    }
}
