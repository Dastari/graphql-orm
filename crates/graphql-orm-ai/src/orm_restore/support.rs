//! Shared bounded paging, row-byte budgeting, hashing, and status helpers for restore audits.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{
    Entity, FromSqlRow, MutationContext, MutationQuery, TransactionError,
};
use sha2::{Digest, Sha256};

use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::{AiError, AiRestoreAuditStatus};

pub(super) const RESTORE_PAGE_ROWS: usize = 128;
pub(super) const MAXIMUM_RESTORE_ROW_BYTES: usize = 64 * 1024 * 1024;

pub(super) fn valid_principal_kind(kind: &str) -> bool {
    kind == "user"
        || kind.strip_prefix("api_token:").is_some_and(|value| {
            !value.is_empty()
                && value.len() <= 64
                && value.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b'_' | b'-')
                })
        })
}

pub(super) fn serialized_digest(value: &impl serde::Serialize) -> Result<String, AiError> {
    let mut digest = Sha256::new();
    serde_json::to_writer(&mut digest, value).map_err(|_| AiError::PersistenceFailed)?;
    Ok(hex::encode(digest.finalize()))
}

// Charge retained rows without making a second copy of their protected fields.
// The inline representation and serialized size approximate residency. Reads
// check their database payload size before materializing any full rows.
pub(super) struct RestoreRowBudget(pub(super) usize);

impl RestoreRowBudget {
    fn charge(&mut self, row: &impl serde::Serialize) -> Result<(), OrmPublicError> {
        self.consume(std::mem::size_of_val(row))
            .and_then(|()| serde_json::to_writer(self, row).map_err(io::Error::from))
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))
    }

    fn consume(&mut self, bytes: usize) -> io::Result<()> {
        self.0 = self
            .0
            .checked_sub(bytes)
            .ok_or_else(|| io::Error::other("restore row collection byte budget exceeded"))?;
        Ok(())
    }
}

impl Write for RestoreRowBudget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.consume(bytes.len())?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) async fn collect_rows<'tx, T, F>(
    tx: &mut MutationContext<'tx, AiOrmBackend>,
    budget: &mut RestoreRowBudget,
    maximum: usize,
    query: F,
) -> Result<Vec<T>, OrmPublicError>
where
    T: Entity + FromSqlRow<AiOrmBackend> + serde::Serialize + Clone + Send + Sync + 'static,
    F: for<'a> Fn(
        &'a mut MutationContext<'tx, AiOrmBackend>,
    ) -> MutationQuery<'a, 'tx, T, AiOrmBackend>,
{
    // The ORM appends a primary-key tie-breaker. All pages read the same
    // writer-quiesced snapshot, and the last slot is the existing overflow
    // sentinel even when the row ceiling lands on a page boundary.
    let mut rows = Vec::new();
    while rows.len() <= maximum {
        let size = RESTORE_PAGE_ROWS.min(maximum + 1 - rows.len());
        let page = query(tx)
            .internal_limit(size as i64)
            .offset(rows.len() as i64)
            .fetch_sql_page_with_byte_limit(budget.0)
            .await
            .map_err(OrmPublicError::from)?;
        let exhausted = page.len() < size;
        for row in &page {
            budget.charge(row)?;
        }
        rows.extend(page);
        if exhausted {
            break;
        }
    }
    Ok(rows)
}

pub(super) async fn collect_attachment_parents<'tx, T, F>(
    tx: &mut MutationContext<'tx, AiOrmBackend>,
    budget: &mut RestoreRowBudget,
    ids: BTreeSet<uuid::Uuid>,
    query: F,
    key: impl Fn(&T) -> uuid::Uuid,
) -> Result<BTreeMap<uuid::Uuid, Option<T>>, OrmPublicError>
where
    T: Entity + FromSqlRow<AiOrmBackend> + serde::Serialize + Clone + Send + Sync + 'static,
    F: for<'a> Fn(
        &'a mut MutationContext<'tx, AiOrmBackend>,
        UuidFilter,
    ) -> MutationQuery<'a, 'tx, T, AiOrmBackend>,
{
    let ids = ids.into_iter().collect::<Vec<_>>();
    let mut parents = BTreeMap::new();
    for batch in ids.chunks(RESTORE_PAGE_ROWS) {
        // Keep missing parent keys in the evidence digest, as the point-read
        // implementation did. A missing parent remains an audit failure.
        parents.extend(batch.iter().map(|id| (*id, None)));
        let rows = query(
            tx,
            UuidFilter {
                in_list: Some(batch.to_vec()),
                ..Default::default()
            },
        )
        .internal_limit(batch.len() as i64)
        .fetch_sql_page_with_byte_limit(budget.0)
        .await
        .map_err(OrmPublicError::from)?;
        for row in rows {
            budget.charge(&row)?;
            parents.insert(key(&row), Some(row));
        }
    }
    Ok(parents)
}

pub(super) const fn audit_status(truncated: bool, invalid_count: u64) -> AiRestoreAuditStatus {
    if truncated {
        AiRestoreAuditStatus::LimitExceeded
    } else if invalid_count > 0 {
        AiRestoreAuditStatus::Invalid {
            count: invalid_count,
        }
    } else {
        AiRestoreAuditStatus::Complete
    }
}

pub(super) fn map_transaction(error: TransactionError) -> AiError {
    match crate::orm_support::map_transaction(error) {
        AiError::InvalidInput(_) => {
            AiError::InvalidInput("restore fact collection query was rejected".to_owned())
        }
        other => other,
    }
}
