use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{MutationContext, TransactionMode};
use uuid::Uuid;

use super::service::OrmAiSkillCatalogService;
use super::support::{from_value, skill_scope};
use super::types::{
    AiLegacySkillSchema, LEGACY_SCHEMA_SCAN_PAGE_BYTES, LEGACY_SCHEMA_SCAN_PAGE_ROWS,
    MAXIMUM_VERSIONS_BEFORE_PUBLICATION, SKILL_POLICY_FORMAT_VERSION, StoredSchemas,
};
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
use crate::persistence::{AiSkillRecord, AiSkillVersionRecord, AiSkillVersionRecordWhereInput};
use crate::{AiError, AiScope, AiSkillAction};

impl OrmAiSkillCatalogService {
    /// Lists legacy schemas across the published history of one skill.
    ///
    /// This operator API requires [`AiSkillAction::ManageSkill`] in the exact
    /// scope. It returns only version IDs and schema digests, including for
    /// superseded versions and disabled skills, and never opens protected
    /// instructions.
    ///
    /// The scan runs in a state-machine transaction. It holds the write lock
    /// for the scan on SQLite and uses serializable isolation on PostgreSQL
    /// and SQL Server.
    ///
    /// # Errors
    ///
    /// Returns an access error when the principal lacks operator authority or
    /// a not-found error when the skill is absent from the scope. Fails closed
    /// on persistence errors, unsupported schema envelopes, or a history
    /// exceeding the scan bounds.
    pub async fn legacy_skill_schemas(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        skill_id: Uuid,
    ) -> Result<Vec<AiLegacySkillSchema>, AiError> {
        self.require_access(principal, &scope, AiSkillAction::ManageSkill)
            .await?;
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let skill = tx
                        .find_by_id::<AiSkillRecord>(&skill_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .filter(|skill| skill_scope(skill) == scope)
                        .ok_or_else(OrmPublicError::not_found)?;
                    scan_legacy_skill_schemas(tx, skill.id).await
                })
            })
            .await
            .map_err(map_transaction)
    }
}

async fn scan_legacy_skill_schemas(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    skill_id: Uuid,
) -> Result<Vec<AiLegacySkillSchema>, OrmPublicError> {
    let maximum = MAXIMUM_VERSIONS_BEFORE_PUBLICATION + 1;
    let mut legacy = Vec::new();
    let mut offset = 0;
    loop {
        let limit = LEGACY_SCHEMA_SCAN_PAGE_ROWS.min(maximum + 1 - offset);
        // Without a custom sort, the ORM orders by the unique primary key.
        let page = tx
            .query::<AiSkillVersionRecord>()
            .filter(AiSkillVersionRecordWhereInput {
                skill_id: Some(UuidFilter {
                    eq: Some(skill_id),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(limit)
            .offset(offset)
            .fetch_sql_page_with_byte_limit(LEGACY_SCHEMA_SCAN_PAGE_BYTES)
            .await
            .map_err(OrmPublicError::from)?;
        let count = page.len() as i64;
        offset += count;
        if offset > maximum {
            return Err(OrmPublicError::new(
                OrmErrorCode::AuthorizationMisconfigured,
            ));
        }
        for row in page.into_iter().filter(|row| row.published) {
            let schemas: StoredSchemas = from_value(row.schemas.clone(), "schemas")
                .map_err(|_| OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured))?;
            if schemas.version != SKILL_POLICY_FORMAT_VERSION {
                return Err(OrmPublicError::new(
                    OrmErrorCode::AuthorizationMisconfigured,
                ));
            }
            if crate::skills::schema_exceeds_publication_bounds(&schemas.input)
                || crate::skills::schema_exceeds_publication_bounds(&schemas.output)
            {
                legacy.push(AiLegacySkillSchema {
                    id: row.id,
                    schema_digest: crate::canonical_json_hash(&row.schemas),
                });
            }
        }
        if count < limit {
            return Ok(legacy);
        }
    }
}
