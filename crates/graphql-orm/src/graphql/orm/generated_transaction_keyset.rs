//! Execution shared by generated transaction keyset reads.

use futures::future::BoxFuture;

use super::{
    AuthorizedKeysetEntity, DatabaseFilter, EntityQuery, FromSqlRow, MutationContext, PageInput,
    PaginationConfig, WriteBackend, bind_keyset_fingerprint_with_clock,
};
use crate::graphql::errors::{OrmErrorCode, OrmPublicError};
use crate::graphql::pagination::{
    Connection, Edge, KeysetConnectionInput, KeysetPageInput, KeysetWindowDirection, PageInfo,
    decode_keyset_cursor, encode_keyset_cursor,
};

#[doc(hidden)]
pub enum GeneratedTransactionKeyset {
    Forward(KeysetPageInput),
    Connection(KeysetConnectionInput),
}

struct Window {
    limit: i64,
    cursor: Option<String>,
    backward: bool,
    include_total_count: bool,
}

impl GeneratedTransactionKeyset {
    fn resolve(self, config: PaginationConfig) -> Result<Window, OrmPublicError> {
        let (requested, limit, minimum, cursor, backward, include_total_count) = match self {
            Self::Forward(page) => (
                page.limit,
                page.limit,
                0,
                page.after,
                false,
                page.include_total_count,
            ),
            Self::Connection(page) => {
                let validated = page.validate(PaginationConfig::DEFAULT_LIMIT, i64::MAX)?;
                (
                    page.first.or(page.last),
                    Some(validated.limit),
                    1,
                    validated.cursor,
                    validated.direction == KeysetWindowDirection::Backward,
                    validated.include_total_count,
                )
            }
        };
        if let Some(requested) = requested {
            // A limit supplied by trusted transaction code must be exact or refused.
            config.checked_explicit_limit(requested)?;
        }
        let limit = config
            .resolve_page(
                Some(&PageInput {
                    limit,
                    offset: Some(0),
                }),
                true,
            )
            .limit
            .unwrap_or(PaginationConfig::DEFAULT_LIMIT)
            .max(minimum);
        Ok(Window {
            limit,
            cursor,
            backward,
            include_total_count,
        })
    }
}

/// Execute the generated page on the transaction already held by the caller.
/// The `MutationContext` entry points authorize entity access before this call
/// and check the returned rows and fields before exposing the page.
#[doc(hidden)]
pub fn __gom_transaction_keyset<'a, T, B, F>(
    hook_ctx: &'a mut MutationContext<'_, B>,
    filter: F,
    request: GeneratedTransactionKeyset,
) -> BoxFuture<'a, Result<Connection<T>, OrmPublicError>>
where
    T: AuthorizedKeysetEntity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    B: WriteBackend,
    F: DatabaseFilter + Send + Sync + 'a,
{
    Box::pin(async move {
        let order = T::KEYSET_ORDER;
        let uses_clock = filter.requires_policy_clock()
            || order.iter().any(|c| T::keyset_column_uses_clock(c.column));
        let clock = filter.policy_clock();
        if uses_clock && clock.is_none() {
            return Err(OrmPublicError::new(
                OrmErrorCode::AuthorizationMisconfigured,
            ));
        }
        let fingerprint = bind_keyset_fingerprint_with_clock(
            Some(T::entity_name()),
            T::KEYSET_FINGERPRINT,
            &filter
                .keyset_filter_identity()
                .into_iter()
                .collect::<Vec<_>>(),
            uses_clock.then(|| clock.expect("validated clock above")),
        );
        let window = request.resolve(hook_ctx.__keyset_pagination_config())?;
        let values = window
            .cursor
            .as_deref()
            .map(|cursor| decode_keyset_cursor(cursor, &fingerprint, order.len()))
            .transpose()?;
        let direction = if window.backward {
            KeysetWindowDirection::Backward
        } else {
            KeysetWindowDirection::Forward
        };
        let (mut entities, total_count) =
            EntityQuery::<T, B>::__fetch_keyset_window_in_transaction(
                hook_ctx,
                &filter,
                clock,
                values.as_deref(),
                direction,
                window.limit.saturating_add(1),
                window.include_total_count,
            )
            .await?;
        let has_more = entities.len() > window.limit as usize;
        if has_more {
            entities.truncate(window.limit as usize);
        }
        if window.backward {
            entities.reverse();
        }
        let edges = entities
            .into_iter()
            .map(|entity| {
                let values = entity
                    .keyset_values_at(clock)
                    .map_err(|_| OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured))?;
                Ok(Edge {
                    cursor: encode_keyset_cursor(&fingerprint, values),
                    node: entity,
                })
            })
            .collect::<Result<Vec<_>, OrmPublicError>>()?;
        let had_cursor = window.cursor.is_some();
        Ok(Connection {
            page_info: PageInfo {
                has_next_page: if window.backward {
                    had_cursor
                } else {
                    has_more
                },
                has_previous_page: if window.backward {
                    has_more
                } else {
                    had_cursor
                },
                start_cursor: edges.first().map(|edge| edge.cursor.clone()),
                end_cursor: edges.last().map(|edge| edge.cursor.clone()),
                total_count,
            },
            edges,
        })
    })
}
