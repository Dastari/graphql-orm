//! Native checkpoint kinds, phase state, turn context, and error classification.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use uuid::Uuid;

use crate::persistence::AiBudgetReservationRecord;

pub(crate) const COMPLETED_KIND: &str = "native_completed_provider_turn_persisted";

pub(crate) const SOURCE_KIND: &str = "native_approval_provider_turn_persisted";
pub(crate) const OUTCOME_KIND: &str = "native_approved_outcome_persisted";

#[derive(Clone, Copy)]
pub(crate) enum PendingPhase {
    Prepared,
    Waiting,
    Claimed { generation: i64 },
    Completed { generation: i64 },
}

pub(crate) struct NativeTurn<'a> {
    pub run_id: Uuid,
    pub attempt_id: Uuid,
    pub generation: i64,
    pub response_id: &'a str,
    pub budget: &'a AiBudgetReservationRecord,
}

/// Why a native checkpoint graph check failed.
///
/// Only lease recovery inspects the kind. Every other caller converts it with
/// `From`, which yields exactly the outward error these checks always
/// returned: `Conflict` for a graph check, `NotFound` for a row read, and the
/// operational error unchanged.
#[derive(Debug)]
pub(crate) enum NativeCheckError {
    /// Two rows that were both read, or a row's own fields, contradict each
    /// other. Filtering cannot cause this.
    Contradiction,
    /// A check that needs the complete set of rows failed (a count, index
    /// sequence, membership or position). A filtered read can cause this.
    Incomplete,
    /// A linked row was not returned. A filtered read can cause this.
    Missing,
    /// A read or other operational failure.
    Operational(OrmPublicError),
}

impl From<OrmPublicError> for NativeCheckError {
    fn from(error: OrmPublicError) -> Self {
        Self::Operational(error)
    }
}

impl From<NativeCheckError> for OrmPublicError {
    fn from(error: NativeCheckError) -> Self {
        match error {
            NativeCheckError::Contradiction | NativeCheckError::Incomplete => {
                OrmPublicError::new(OrmErrorCode::Conflict)
            }
            NativeCheckError::Missing => OrmPublicError::not_found(),
            NativeCheckError::Operational(error) => error,
        }
    }
}

pub(super) fn conflict() -> NativeCheckError {
    NativeCheckError::Contradiction
}

pub(super) fn incomplete() -> NativeCheckError {
    NativeCheckError::Incomplete
}

pub(super) fn missing() -> NativeCheckError {
    NativeCheckError::Missing
}
