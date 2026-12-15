//! Row-filtering evidence and recovery error classification.

use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};

use crate::{AiError, AiOrmBackend};

/// Row security the backend applies to the AI tables for the current role.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::orm_runs) enum BackendRowSecurity {
    /// Row security exists but is not active for this role on any AI table.
    Inactive,
    /// Row security is active for this role on at least one AI table.
    Active,
    /// The state could not be established.
    Unknown,
}

/// Whether recovery can rule out that a read was filtered: no ORM row policy
/// is registered and the backend cannot be filtering the AI tables for the
/// current role.
pub(in crate::orm_runs) fn filtering_excluded_decision(
    row_policy_registered: bool,
    backend: BackendRowSecurity,
) -> bool {
    !row_policy_registered && backend == BackendRowSecurity::Inactive
}

/// Decides, once per recovery pass, whether reads can have been filtered.
///
/// A host row policy, or PostgreSQL row-level security active for the
/// recovery role on any AI table, can hide an existing row, and no read
/// tells hidden from absent. Then a missing linked row or an incomplete set
/// of rows is an operational skip, never a quarantine. The PostgreSQL state
/// is read through the ORM's row-security introspection
/// (`row_security_active` for each AI table and the current role); a failed
/// or incomplete introspection counts as "cannot be excluded". SQL Server
/// also requires positive evidence before classifying a missing row as absent.
pub(crate) async fn recovery_filtering_excluded(database: &Database<AiOrmBackend>) -> bool {
    use graphql_orm::graphql::orm::{OrmBackend, RlsIntrospectionBackend};
    let paths = <crate::AiSchemaModule as graphql_orm::graphql::orm::OrmSchemaModule>::entities(
        &crate::AiSchemaModule,
    )
    .iter()
    .map(|entity| {
        <AiOrmBackend as OrmBackend>::DIALECT
            .render_identifier_path(entity.table_name)
            .into_owned()
    })
    .collect::<Vec<_>>();
    let backend = match <AiOrmBackend as RlsIntrospectionBackend>::probe_row_security(
        database.pool(),
        &paths,
    )
    .await
    {
        Ok(states)
            if states.len() == paths.len() && states.iter().all(|state| *state == Some(false)) =>
        {
            BackendRowSecurity::Inactive
        }
        Ok(states) if states.contains(&Some(true)) => BackendRowSecurity::Active,
        _ => BackendRowSecurity::Unknown,
    };
    filtering_excluded_decision(database.row_policy().is_some(), backend)
}

/// Safe message marking a durable validation failure of a run's own stored
/// recovery state, as opposed to an operational failure.
const RECOVERY_STATE_INVALID: &str = "AI run recovery state is invalid";

/// A durable validation failure of the run's own stored state. Only this
/// error quarantines an expired run.
pub(in crate::orm_runs) fn recovery_state_invalid() -> OrmPublicError {
    OrmPublicError::with_message(OrmErrorCode::InternalError, RECOVERY_STATE_INVALID)
}

/// Safe message for a linked row that recovery could not read while a row
/// policy is registered: an operational skip, never a quarantine.
const LINKED_ROW_NOT_VISIBLE: &str = "AI run recovery could not read a linked row";

/// A linked row recovery could not read, or a check that needs a complete
/// set of rows failed. Durable only when `filtering_excluded`.
pub(crate) fn missing_linked_row(filtering_excluded: bool) -> OrmPublicError {
    if filtering_excluded {
        recovery_state_invalid()
    } else {
        OrmPublicError::with_message(OrmErrorCode::ServiceUnavailable, LINKED_ROW_NOT_VISIBLE)
    }
}

/// Reports a row that an attempt did not find as an operational failure while a
/// policy may be hiding it.
///
/// Only a row that is certainly gone stays [`AiError::NotFound`], which is a
/// refusal. Hidden and missing rows are otherwise the same neutral
/// [`AiError::PersistenceFailed`], so a later attempt can continue the work.
pub(crate) async fn missing_row_failure(
    database: &Database<AiOrmBackend>,
    error: AiError,
) -> AiError {
    if matches!(error, AiError::NotFound) && !recovery_filtering_excluded(database).await {
        AiError::PersistenceFailed
    } else {
        error
    }
}

/// Whether `error` reports a linked row that was not found while it may still
/// exist. A worker that has not decided yet whether reads can be filtered
/// decides it on the first such error and repeats its transaction.
pub(crate) fn is_linked_row_not_visible(error: &OrmPublicError) -> bool {
    error.code == OrmErrorCode::ServiceUnavailable && error.message == LINKED_ROW_NOT_VISIBLE
}

pub(super) fn is_recovery_state_invalid(error: &OrmPublicError) -> bool {
    error.code == OrmErrorCode::InternalError && error.message == RECOVERY_STATE_INVALID
}
