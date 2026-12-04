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
    F: DatabaseFilter + Send + 'a,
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
        if filter.requires_in_memory_filtering(B::DIALECT) {
            return Err(OrmPublicError::new(OrmErrorCode::InvalidInput));
        }
        let window = request.resolve(hook_ctx.database().pagination_config())?;
        let mut query = EntityQuery::<T, B>::new();
        if let Some(clock) = clock {
            query = query.with_policy_clock(clock);
        }
        query = query.filter(&filter);
        // The count includes all matching rows, regardless of the cursor.
        let total_count = if window.include_total_count {
            Some(
                query
                    .clone()
                    .count_in_transaction(hook_ctx)
                    .await
                    .map_err(OrmPublicError::from)?,
            )
        } else {
            None
        };
        let resolved_terms = order
            .iter()
            .map(|part| {
                if let Some((expr, binds, nullable)) =
                    T::render_derived_keyset_column(B::DIALECT, part.column, clock).map_err(
                        |_| OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured),
                    )?
                {
                    Ok(super::query::ResolvedKeysetTerm {
                        expr,
                        binds,
                        nullable,
                        direction: part.direction,
                        nulls: part.nulls,
                    })
                } else {
                    Ok(super::query::ResolvedKeysetTerm::physical(*part))
                }
            })
            .collect::<Result<Vec<_>, OrmPublicError>>()?;
        if let Some(cursor) = window.cursor.as_deref() {
            let values = decode_keyset_cursor(cursor, &fingerprint, order.len())?;
            let binds_cursor = values
                .iter()
                .map(|value| match value {
                    crate::graphql::pagination::KeysetValue::Null => Ok(None),
                    other => super::keyset_sql_value(other)
                        .map(Some)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::CursorInvalid)),
                })
                .collect::<Result<Vec<_>, _>>()?;
            let (predicate, binds) = super::query::render_keyset_bound_terms(
                B::DIALECT,
                &resolved_terms,
                &binds_cursor,
                query.values.len() + 1,
                window.backward,
            )?;
            query = query.where_values(&predicate, binds);
        }
        query.order_clauses.clear();
        query.order_values.clear();
        for term in &resolved_terms {
            let sort = if window.backward {
                term.reversed().to_sort_expression()
            } else {
                term.to_sort_expression()
            };
            query.order_clauses.push(sort.clause);
            query.order_values.push(sort.values);
        }
        query = query.paginate(&PageInput {
            limit: Some(window.limit.saturating_add(1)),
            offset: Some(0),
        });
        let mut entities = query
            .fetch_all_in_transaction(hook_ctx)
            .await
            .map_err(OrmPublicError::from)?;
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
