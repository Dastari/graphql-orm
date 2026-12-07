//! Request-local database visibility and bounded residual authorization scans.

use crate::graphql::errors::{OrmErrorCode, OrmPublicError};

mod budget;
mod closure;
mod execution;
mod keyset;
mod policy_sql;
mod predicate;
mod relation_filter;
mod row_sql;
mod scan_cursor;
mod visibility;

#[cfg(test)]
mod predicate_tests;
#[cfg(test)]
mod scan_cursor_tests;

pub use budget::{
    READ_PREDICATE_CLOSURE_DEFAULT_DEPTH, READ_PREDICATE_CLOSURE_MAX_DEPTH,
    READ_PREDICATE_CLOSURE_MAX_NESTING, READ_PREDICATE_CLOSURE_MSSQL_MAX_DEPTH,
    READ_PREDICATE_CLOSURE_RELATION_WEIGHT, READ_PREDICATE_MAX_CASE_NESTING,
    READ_PREDICATE_MAX_EXPRESSION_DEPTH, READ_PREDICATE_MAX_RELATION_NESTING,
    READ_PREDICATE_MAX_RELATIONS, READ_PREDICATE_MAX_RENDERED_BYTES,
    READ_PREDICATE_MSSQL_CLOSURE_RELATION_WEIGHT, READ_PREDICATE_MSSQL_MAX_NESTING,
    READ_PREDICATE_MSSQL_MAX_NESTING_UNITS, READ_PREDICATE_MSSQL_MAX_RELATION_NESTING,
    READ_PREDICATE_MSSQL_MAX_RELATIONS, ReadPredicateQuantifier,
};
pub use keyset::{AuthorizedKeysetEntity, KeysetCursorField, KeysetField, ReadQueryObserver};
#[doc(hidden)]
pub use keyset::{bind_keyset_fingerprint, bind_keyset_fingerprint_with_clock};
pub use predicate::{ReadPredicate, ReadPredicateOp};
pub use relation_filter::{
    MAX_ORDER_BY_TERMS, READ_PREDICATE_MAX_STATEMENT_RELATION_BYTES,
    READ_PREDICATE_MAX_STATEMENT_RELATIONS, READ_PREDICATE_MSSQL_MAX_STATEMENT_RELATIONS,
};
#[doc(hidden)]
pub use relation_filter::{
    PreparedRelationClock, PreparedRelationFilter, RelationFilterBudget,
    prepare_relation_count_order, prepare_static_relation_filter,
};
pub use row_sql::{READ_PREDICATE_ROW, ReadVisibilityFilter};
#[doc(hidden)]
pub use row_sql::{RowBoundFilter, RowBoundSql};
pub use scan_cursor::{
    AUTHORIZED_SCAN_DEFAULT_CURSOR_TTL, AUTHORIZED_SCAN_DEFAULT_KEY_ID,
    AUTHORIZED_SCAN_DEFAULT_MAX_CURSOR_BYTES, AuthorizedClockPage, AuthorizedScanConfig,
    AuthorizedScanInput, AuthorizedScanPage, ScanCursorBinding, ScanPageInfo, ScanStatus,
};
pub(crate) use visibility::keyset_read_policy_findings;
pub use visibility::{
    KEYSET_READ_VISIBILITY_REFUSAL_MESSAGE, KEYSET_READ_VISIBILITY_REFUSAL_REASON,
    KeysetReadPolicyError, KeysetReadPolicyReason, ReadVisibility, ReadVisibilityCapability,
};

fn invalid() -> async_graphql::Error {
    OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured).into_graphql_error()
}

fn input_error() -> async_graphql::Error {
    OrmPublicError::new(OrmErrorCode::InvalidInput).into_graphql_error()
}

fn query_error(error: sqlx::Error) -> async_graphql::Error {
    OrmPublicError::from(error).into_graphql_error()
}
