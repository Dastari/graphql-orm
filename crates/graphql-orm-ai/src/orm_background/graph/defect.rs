//! Classification of stored defects, as opposed to operational failures.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};

/// Safe message that marks a stored defect of one submission.
const SUBMISSION_INVALID: &str = "AI provider background submission is invalid";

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

/// [`submission_invalid`] for a bound row that does not exist.
pub(in crate::orm_background) fn submission_link_missing() -> OrmPublicError {
    OrmPublicError::with_message(OrmErrorCode::NotFound, SUBMISSION_INVALID)
}

pub(in crate::orm_background) fn is_submission_invalid(error: &OrmPublicError) -> bool {
    matches!(
        error.code,
        OrmErrorCode::InternalError | OrmErrorCode::NotFound
    ) && error.message == SUBMISSION_INVALID
}
