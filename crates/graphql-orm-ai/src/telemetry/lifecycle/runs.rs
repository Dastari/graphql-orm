use std::time::Duration;

use super::super::{AiRunRecoveryTelemetry, AiRunTransitionTelemetry, AiTelemetryOperationId};
use crate::AiRunState;

impl AiRunTransitionTelemetry {
    /// Records an authoritative durable transition without resource identity.
    ///
    /// Restore/recovery transitions may intentionally differ from ordinary
    /// worker state-machine edges, so this observation does not authorize or
    /// validate the transition.
    pub const fn new(
        operation_id: AiTelemetryOperationId,
        from: AiRunState,
        to: AiRunState,
    ) -> Self {
        Self {
            operation_id,
            from,
            to,
        }
    }

    /// Telemetry-only operation correlation.
    pub const fn operation_id(self) -> AiTelemetryOperationId {
        self.operation_id
    }

    /// Prior durable state.
    pub const fn from(self) -> AiRunState {
        self.from
    }

    /// Committed durable state.
    pub const fn to(self) -> AiRunState {
        self.to
    }
}

impl AiRunRecoveryTelemetry {
    /// Builds an aggregate from one completed bounded recovery pass.
    pub fn from_report(
        operation_id: AiTelemetryOperationId,
        duration: Duration,
        report: &crate::AiRunRecoveryReport,
    ) -> Self {
        Self {
            operation_id,
            duration,
            requeued: u64::from(report.requeued),
            checkpoint_requeued: u64::from(report.checkpoint_requeued),
            recovery_required: u64::from(report.recovery_required),
            failed: u64::from(report.failed),
            completed: u64::from(report.completed),
            quarantined: u64::from(report.quarantined),
            skipped: u64::from(report.skipped),
            budget_reservations_settled: u64::from(report.budget_reservations_settled),
        }
    }

    /// Telemetry-only operation correlation.
    pub const fn operation_id(self) -> AiTelemetryOperationId {
        self.operation_id
    }

    /// Completed pass duration.
    pub const fn duration(self) -> Duration {
        self.duration
    }

    /// Safely requeued pre-provider claims.
    pub const fn requeued(self) -> u64 {
        self.requeued
    }

    /// Safely requeued complete checkpoint claims.
    pub const fn checkpoint_requeued(self) -> u64 {
        self.checkpoint_requeued
    }

    /// Claims moved to manual recovery.
    pub const fn recovery_required(self) -> u64 {
        self.recovery_required
    }

    /// Claims failed after exhausting safe retry.
    pub const fn failed(self) -> u64 {
        self.failed
    }

    /// Claims finalized from exact durable output evidence.
    pub const fn completed(self) -> u64 {
        self.completed
    }

    /// Expired claims with malformed durable state, closed for manual recovery.
    pub const fn quarantined(self) -> u64 {
        self.quarantined
    }

    /// Rows or reservations left unchanged for a later pass after a failure.
    pub const fn skipped(self) -> u64 {
        self.skipped
    }

    /// Closed-attempt budget reservations settled at their reserved estimate.
    pub const fn budget_reservations_settled(self) -> u64 {
        self.budget_reservations_settled
    }
}
