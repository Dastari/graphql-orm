use serde::{Deserialize, Serialize};

use super::state::AiRunTerminalEvent;

/// Whether a client may author a new run for the same durable user message.
///
/// This is not a state-machine transition. `RecoveryRequired`, `Failed`, and
/// `Cancelled` are all terminal and never resume; retry means *authoring a new
/// run* over the same already-persisted user message under current policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiRunRetryAdmission {
    /// A new run may be authored for the same durable user message.
    Allowed,
    /// Re-execution is refused because the original stop left an effect that
    /// could not be proven safe. This is the fail-closed default.
    RefusedUncertain,
    /// Re-execution is refused because the run already produced a durable
    /// assistant answer for that user message.
    RefusedAlreadyAnswered,
}

impl AiRunRetryAdmission {
    /// Stable public value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::RefusedUncertain => "refused_uncertain",
            Self::RefusedAlreadyAnswered => "refused_already_answered",
        }
    }

    /// Returns whether a retry request will be admitted.
    pub const fn is_allowed(self) -> bool {
        matches!(self, Self::Allowed)
    }
}

/// Durable evidence a retry decision is allowed to consider.
///
/// Every field must come from committed rows. Nothing here may be inferred
/// from elapsed time, in-memory worker state, or provider reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiRunRetryEvidence {
    /// Terminal state the run actually reached.
    pub terminal: AiRunTerminalEvent,
    /// Whether a durable assistant message exists for this run.
    pub produced_assistant_output: bool,
    /// Whether committed reservation rows leave any provider dispatch
    /// possible for this run.
    ///
    /// `false` is a positive absence proof: no reservation exists, or every
    /// reservation is durably `released`/`expired`, read through a handle that
    /// no row can be hidden from. `true` is deliberately conservative and
    /// includes reserved, committed, uncertain, or unknown states, and every
    /// started run whose reservations may be hidden.
    pub provider_dispatch_possible: bool,
    /// Whether committed tool-call rows leave a consequential (non-read-only)
    /// application tool effect possible for this run.
    ///
    /// `false` is a positive absence proof: every non-read-only call of the
    /// run is still awaiting approval or preparation, was refused before
    /// execution, or was cancelled before its approval was ever consumed.
    /// Every other state, including an unknown one, is `true`.
    ///
    /// For a failed or cancelled run the run row itself can be that proof: it
    /// records the start of every such call in the transaction that starts
    /// it, so hidden or missing call rows do not matter. A run without that
    /// record, and every `recovery_required` run, is decided by its tool
    /// calls.
    pub consequential_tool_dispatch_possible: bool,
}

/// The code of a run whose stored checkpoint no attempt could adopt within the
/// run's retries.
pub(crate) const CHECKPOINT_ADOPTION_RETRY_EXHAUSTED_CODE: &str =
    "checkpoint_adoption_retry_exhausted";

/// The code of a run whose approved action no attempt started within the run's
/// retries. The approval was never used.
pub(crate) const APPROVAL_CLAIM_RETRY_EXHAUSTED_CODE: &str = "approval_claim_retry_exhausted";

/// Classifies whether a terminal run may be retried as a new run.
///
/// The rules are deliberately conservative:
///
/// - `RecoveryRequired` is retryable only when committed rows prove that no
///   assistant output exists, no provider dispatch was possible, and no
///   consequential (non-read-only) tool effect was possible. This repairs
///   conservative pre-transport classifications without weakening the
///   fail-closed boundary for an actually possible external effect. A run that
///   closed with `checkpoint_adoption_retry_exhausted` is never retryable: it
///   has a checkpoint, so it called a provider, whatever rows can be read.
/// - `Completed` is never retryable; the message already has its answer.
/// - `Cancelled` is retryable only when the run produced no durable assistant
///   output and committed rows prove that no consequential (non-read-only)
///   tool effect was possible. Cancellation observed *after* a provider turn
///   was persisted leaves a fully answered message, and authoring a second run
///   over it would produce a second answer. A mutation that executed, or may
///   have, before the cancel would be applied again by the new run.
/// - `Failed` is never retryable while a consequential (non-read-only) tool
///   effect is possible, whatever the failure code is. The code describes only
///   how the last turn ended. A mutation that an earlier turn applied, or may
///   have applied, would be applied again by the new run. Runs that started no
///   call, or only read-only ones, are not affected.
/// - Otherwise `Failed` is retryable only for an explicitly proven-clean code.
///   An absent or unrecognized code is refused, because an unclassified failure
///   is exactly the case where safety cannot be proven. A failure while building
///   the initial provider plan (see [`is_initial_planning_failure_code`]) is
///   additionally admitted when committed rows prove that no provider dispatch
///   was possible, under the same evidence rule as `RecoveryRequired`. The
///   `provider_pre_transport_failed` and `provider_budget_denied` codes also
///   require this whole-run absence proof: they prove only the last turn was
///   unstarted and cannot erase an earlier possible provider/tool effect.
/// - A run closed with `principal_reference_delegated`, in any terminal state,
///   is refused. Its stored principal reference was a delegated or sessionless
///   credential's, and the run was closed before any worker acted on it.
pub fn classify_run_retry(
    evidence: AiRunRetryEvidence,
    outcome_code: Option<&str>,
) -> AiRunRetryAdmission {
    if outcome_code == Some(crate::principal_projection::DELEGATED_REFERENCE_CODE) {
        return if evidence.produced_assistant_output {
            AiRunRetryAdmission::RefusedAlreadyAnswered
        } else {
            AiRunRetryAdmission::RefusedUncertain
        };
    }
    match evidence.terminal {
        AiRunTerminalEvent::RecoveryRequired => {
            if evidence.produced_assistant_output {
                AiRunRetryAdmission::RefusedAlreadyAnswered
            } else if evidence.provider_dispatch_possible
                || evidence.consequential_tool_dispatch_possible
                || outcome_code == Some(CHECKPOINT_ADOPTION_RETRY_EXHAUSTED_CODE)
            {
                AiRunRetryAdmission::RefusedUncertain
            } else {
                AiRunRetryAdmission::Allowed
            }
        }
        AiRunTerminalEvent::Completed => AiRunRetryAdmission::RefusedAlreadyAnswered,
        AiRunTerminalEvent::Cancelled => {
            if evidence.produced_assistant_output {
                AiRunRetryAdmission::RefusedAlreadyAnswered
            } else if evidence.consequential_tool_dispatch_possible
                || outcome_code == Some(crate::orm_runs::OWNER_CANCELLED_EFFECT_UNCERTAIN_CODE)
            {
                // Mutations carry no idempotency key, so a new run over the
                // same message could apply an earlier effect twice.
                AiRunRetryAdmission::RefusedUncertain
            } else {
                AiRunRetryAdmission::Allowed
            }
        }
        AiRunTerminalEvent::Failed => {
            if evidence.produced_assistant_output {
                return AiRunRetryAdmission::RefusedAlreadyAnswered;
            }
            // Ahead of the codes, so it also covers codes added later.
            if evidence.consequential_tool_dispatch_possible {
                return AiRunRetryAdmission::RefusedUncertain;
            }
            match outcome_code {
                // A clean last turn does not prove an earlier turn or tool effect
                // in the same run was unstarted. Require the whole-run absence proof.
                Some("provider_pre_transport_failed" | "provider_budget_denied")
                    if evidence.provider_dispatch_possible =>
                {
                    AiRunRetryAdmission::RefusedUncertain
                }
                Some(code) if is_retryable_failure_code(code) => AiRunRetryAdmission::Allowed,
                Some(code)
                    if is_initial_planning_failure_code(code)
                        && !evidence.provider_dispatch_possible =>
                {
                    AiRunRetryAdmission::Allowed
                }
                _ => AiRunRetryAdmission::RefusedUncertain,
            }
        }
    }
}

/// Closed allowlist of failure codes that leave no unproven external effect of
/// the last provider turn. Tool calls of the run are checked separately.
///
/// Membership is opt-in. A code absent from this list is refused, so adding a
/// new failure classification cannot silently make it retryable.
const fn is_retryable_failure_code(code: &str) -> bool {
    matches!(
        code.as_bytes(),
        b"provider_session_cleanup_unavailable"
            | b"provider_budget_denied"
            | b"provider_pre_transport_failed"
            | b"agent_rule_budget_exceeded"
            | b"agent_rule_changed_after_provider"
            | b"agent_turn_limit_reached"
            | b"approval_claim_retry_exhausted"
            | b"provider_unavailable"
            | b"provider_rate_limited"
            | b"provider_request_rejected"
            | b"provider_native_item_rejected"
            | b"runtime_not_ready"
    )
}

/// Returns whether `code` records a failure to build a run's initial
/// provider plan.
///
/// These failures happen before any provider turn, budget reservation, or
/// egress for that plan. Retry admission still requires committed evidence
/// that no provider dispatch was possible for the run, so an unexpected
/// earlier dispatch keeps the fail-closed refusal.
///
/// Accepted codes are `supervised_initial_plan_failed`,
/// `supervised_initial_plan_phase_invalid`, `initial_plan_failed`, and
/// `initial_plan_phase_invalid`, each optionally qualified as
/// `<code>:<classification>` with an [`AiError::classification`] value, plus
/// the legacy `supervised_initial_plan_invalid` written before the split.
///
/// [`AiError::classification`]: crate::AiError::classification
pub fn is_initial_planning_failure_code(code: &str) -> bool {
    let (base, classification) = match code.split_once(':') {
        Some((base, classification)) => (base, Some(classification)),
        None => (code, None),
    };
    let qualified_base = matches!(
        base,
        "supervised_initial_plan_failed" | "initial_plan_failed"
    );
    match classification {
        None => {
            qualified_base
                || matches!(
                    base,
                    "supervised_initial_plan_phase_invalid"
                        | "initial_plan_phase_invalid"
                        | "supervised_initial_plan_invalid"
                )
        }
        Some(classification) => qualified_base && valid_error_classification(classification),
    }
}

/// Builds the durable failure code for a planner error and logs it.
///
/// The result is `<code>:<classification>` where the suffix names the
/// [`crate::AiError`] variant without any payload text, so the run row,
/// attempt outcome, and terminal event record which refusal the planner
/// returned. The warning carries the run ID and the same classification;
/// it never includes the error's display text.
pub(crate) fn planner_failure_code(
    lease: &crate::AiRunLease,
    code: &str,
    error: &crate::AiError,
) -> String {
    let classification = error.classification();
    tracing::warn!(
        run_id = %lease.run_id().0,
        code,
        error = classification,
        "AI run planner refused to build a provider turn"
    );
    format!("{code}:{classification}")
}

/// Whether `error` says only that the step could not be decided now.
///
/// These are a failed read or write, a row that may be hidden, an unavailable
/// identity service and a closed runtime gate. Nothing was decided, so the same
/// step may succeed in a later attempt. Every other error is a refusal or a
/// contradiction that no repetition changes, and an error this function does
/// not know counts as one.
pub(crate) const fn is_operational_failure(error: &crate::AiError) -> bool {
    matches!(
        error,
        crate::AiError::PersistenceFailed | crate::AiError::RuntimeNotReady
    )
}

/// Logs that an attempt stops before its checkpoint is consumed and leaves the
/// run to expired-lease recovery.
///
/// `code` names the step, as the durable code of a refusal there would. The
/// warning says nothing about what failed: a hidden row must not be told from a
/// missing one.
pub(crate) fn log_interrupted_attempt(lease: &crate::AiRunLease, code: &str) {
    tracing::warn!(
        run_id = %lease.run_id().0,
        code,
        "AI run attempt stopped on a temporary failure and left its checkpoint to the next one"
    );
}

fn valid_error_classification(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
}
