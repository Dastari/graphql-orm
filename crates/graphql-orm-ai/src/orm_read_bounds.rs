//! Row bounds for the runtime's own ORM reads.
//!
//! Every internal read carries its own bound: a constant, a `bound + 1`
//! look-ahead, or a deployment limit that this crate validates. ORM 0.128.0
//! refuses a repository limit above the database's maximum page limit instead
//! of reducing it, so each internal read raises the maximum for itself only.
//! The read stays bounded by its own limit, and the database-wide maximum that
//! GraphQL clients see is unchanged.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::{
    DatabaseFilter, DatabaseOrderBy, Entity, FromSqlRow, MutationQuery, OrmBackend, ReadProjection,
    RepositoryQuery, TransactionProjectionQuery, WriteBackend,
};
use graphql_orm::graphql::pagination::{Connection, KeysetConnectionInput, PageInfo};

/// Applies an internal read's own limit as that read's maximum.
pub(crate) trait InternalReadBound: Sized {
    /// Reads at most `limit` rows, exactly, whatever the database's maximum
    /// page limit is. Pass only a constant or a value this crate has
    /// validated, never an unchecked client value.
    fn internal_limit(self, limit: i64) -> Self;
}

impl<T, B> InternalReadBound for MutationQuery<'_, '_, T, B>
where
    B: WriteBackend,
    T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    fn internal_limit(self, limit: i64) -> Self {
        self.with_max_limit(limit).limit(limit)
    }
}

impl<P, B> InternalReadBound for TransactionProjectionQuery<'_, '_, P, B>
where
    B: WriteBackend,
    P: ReadProjection<B>,
{
    fn internal_limit(self, limit: i64) -> Self {
        self.with_max_limit(limit).limit(limit)
    }
}

impl<T, F, O, B> InternalReadBound for RepositoryQuery<'_, T, F, O, B>
where
    B: OrmBackend,
    T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    F: DatabaseFilter + Clone + Send + Sync + 'static,
    O: DatabaseOrderBy,
{
    fn internal_limit(self, limit: i64) -> Self {
        self.with_max_limit(limit).limit(limit)
    }
}

/// Clamps a client-supplied page size to the database's maximum page limit.
///
/// Client paging keeps GraphQL page semantics: a host that configures a
/// smaller maximum caps every client page, and the page reports the remaining
/// rows through its cursor or `has_more` flag. Read the clamped size exactly
/// with [`InternalReadBound::internal_limit`], adding any look-ahead row after
/// clamping.
pub(crate) fn client_page_limit(
    config: graphql_orm::graphql::orm::PaginationConfig,
    requested: i64,
) -> i64 {
    config
        .clamp_explicit_limit(Some(requested))
        .unwrap_or(requested)
}

/// Reads one host keyset window completely, in pages no larger than the
/// database's maximum page limit.
///
/// A host keyset read (`Record::keyset_connection_page` with no GraphQL
/// context) refuses a `first` or `last` above the maximum with
/// `PAGE_LIMIT_EXCEEDED`; it never returns fewer rows than asked for. A window
/// this crate has already validated may be larger than a host's maximum, so
/// it is read here as consecutive cursor pages of at most that maximum until
/// the window is full or the set ends. The result is the window one page of
/// that size would return: the same edges in canonical order, the outer
/// cursors, and both has-page flags, so callers continue from its cursors as
/// before. A window within the maximum, or an ambiguous one (both `first` and
/// `last`), is passed through unchanged for the ORM to read or refuse.
pub(crate) async fn keyset_window<T, F, Fut>(
    maximum: Option<i64>,
    page: KeysetConnectionInput,
    mut fetch: F,
) -> Result<Connection<T>, OrmPublicError>
where
    F: FnMut(KeysetConnectionInput) -> Fut,
    Fut: std::future::Future<Output = Result<Connection<T>, OrmPublicError>>,
{
    let backward = match (page.first, page.last) {
        (Some(_), None) => false,
        (None, Some(_)) => true,
        _ => return fetch(page).await,
    };
    let requested = page.first.or(page.last).unwrap_or_default();
    let Some(maximum) = maximum.map(|maximum| maximum.max(1)) else {
        return fetch(page).await;
    };
    if requested <= maximum {
        return fetch(page).await;
    }
    let mut cursor = if backward {
        page.before.clone()
    } else {
        page.after.clone()
    };
    let mut remaining = requested;
    let mut chunks: Vec<Connection<T>> = Vec::new();
    loop {
        let size = remaining.min(maximum);
        let chunk = fetch(KeysetConnectionInput {
            after: if backward { None } else { cursor.clone() },
            before: if backward { cursor.clone() } else { None },
            first: (!backward).then_some(size),
            last: backward.then_some(size),
            // A requested count is read once, with the first page.
            include_total_count: page.include_total_count && chunks.is_empty(),
        })
        .await?;
        let read = i64::try_from(chunk.edges.len()).unwrap_or(i64::MAX);
        remaining = remaining.saturating_sub(read);
        let more = if backward {
            chunk.page_info.has_previous_page
        } else {
            chunk.page_info.has_next_page
        };
        cursor = if backward {
            chunk.page_info.start_cursor.clone()
        } else {
            chunk.page_info.end_cursor.clone()
        };
        chunks.push(chunk);
        if remaining <= 0 || !more || read == 0 || cursor.is_none() {
            break;
        }
    }
    // `chunks[0]` is nearest the starting cursor, the last one farthest.
    let first_read = chunks.first().map(|chunk| chunk.page_info.clone());
    let last_read = chunks.last().map(|chunk| chunk.page_info.clone());
    let (Some(first_read), Some(last_read)) = (first_read, last_read) else {
        return Err(OrmPublicError::new(
            graphql_orm::graphql::errors::OrmErrorCode::InternalError,
        ));
    };
    if backward {
        chunks.reverse();
    }
    let edges = chunks
        .into_iter()
        .flat_map(|chunk| chunk.edges)
        .collect::<Vec<_>>();
    let page_info = if backward {
        PageInfo {
            has_next_page: first_read.has_next_page,
            has_previous_page: last_read.has_previous_page,
            start_cursor: last_read.start_cursor,
            end_cursor: first_read.end_cursor,
            total_count: first_read.total_count,
        }
    } else {
        PageInfo {
            has_next_page: last_read.has_next_page,
            has_previous_page: first_read.has_previous_page,
            start_cursor: first_read.start_cursor,
            end_cursor: last_read.end_cursor,
            total_count: first_read.total_count,
        }
    };
    Ok(Connection { edges, page_info })
}

#[cfg(all(test, feature = "sqlite"))]
#[path = "../tests/orm_read_bounds/unit.rs"]
mod tests;
