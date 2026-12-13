//! Classification of stored defects, as opposed to operational failures.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};

/// Safe message that marks a stored defect of one submission.
const SUBMISSION_INVALID: &str = "AI provider background submission is invalid";
/// Safe message for a bound row that a read did not return.
const SUBMISSION_LINK_MISSING: &str =
    "AI provider background submission could not read a bound row";
/// Safe message for a submission whose session was archived or deleted.
const SUBMISSION_SESSION_ENDED: &str =
    "AI provider background submission belongs to an ended session";

/// A stored defect of one submission or of a row it is bound to. It is proved
/// by rows that were read, so another attempt cannot succeed until a row or
/// the host configuration changes.
///
/// Only checks on loaded rows may return this error. A database error, a
/// policy refusal, a closed epoch and a lost race must keep their own error:
/// the reconciliation queue postpones a submission only for this one.
pub(in crate::orm_background) fn submission_invalid() -> OrmPublicError {
    OrmPublicError::with_message(OrmErrorCode::InternalError, SUBMISSION_INVALID)
}

/// A bound row that was not found. No read tells an absent row from one that
/// a row policy or backend row security hides, so this is a defect only where
/// filtering is excluded. The reconciliation queue decides that.
pub(in crate::orm_background) fn submission_link_missing() -> OrmPublicError {
    OrmPublicError::with_message(OrmErrorCode::NotFound, SUBMISSION_LINK_MISSING)
}

/// A submission that is valid except that its owner archived or deleted the
/// session. That is an ordinary action and not a defect: the submission waits
/// for its deadline, and no provider response is retrieved for it.
pub(in crate::orm_background) fn submission_session_ended() -> OrmPublicError {
    OrmPublicError::with_message(OrmErrorCode::InternalError, SUBMISSION_SESSION_ENDED)
}

pub(in crate::orm_background) fn is_submission_session_ended(error: &OrmPublicError) -> bool {
    error.code == OrmErrorCode::InternalError && error.message == SUBMISSION_SESSION_ENDED
}

pub(in crate::orm_background) fn is_submission_invalid(error: &OrmPublicError) -> bool {
    error.code == OrmErrorCode::InternalError && error.message == SUBMISSION_INVALID
}

pub(in crate::orm_background) fn is_submission_link_missing(error: &OrmPublicError) -> bool {
    error.code == OrmErrorCode::NotFound && error.message == SUBMISSION_LINK_MISSING
}
