use std::sync::Arc;

use agql_auth::{AuthPrincipal, Clock, RecentMfaPolicy};
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use super::validation::validate_scope;
use crate::AiOrmBackend;
use crate::orm_support::map_orm;
use crate::persistence::AiSkillRecord;
use crate::{
    AiContentProtectionPolicy, AiContentProtectionPolicyResolver, AiContentProtector, AiError,
    AiResolvedSkill, AiScope, AiSkillAccessPolicy, AiSkillAction, AiSkillCatalogService,
    AiSkillView, PublishAiSkillVersionInput, SetAiSkillEnabledInput, UpsertAiSkillInput,
};

/// Concrete protected skill catalog using generated ORM APIs only.
///
/// Published instructions are immutable and protected. Enabling a skill only
/// makes it eligible for resolution; it never enables a tool or widens current
/// resolver, egress, provider, proposal, approval, or budget policy.
pub struct OrmAiSkillCatalogService {
    pub(super) database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    host_database: Database<AiOrmBackend>,
    access_policy: Arc<dyn AiSkillAccessPolicy>,
    protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    pub(super) content_protector: Arc<dyn AiContentProtector>,
    recent_mfa_policy: RecentMfaPolicy,
    clock: Arc<dyn Clock>,
}

impl OrmAiSkillCatalogService {
    /// Creates a protected, fail-closed skill catalog.
    pub fn new(
        database: Database<AiOrmBackend>,
        access_policy: Arc<dyn AiSkillAccessPolicy>,
        protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
        content_protector: Arc<dyn AiContentProtector>,
        recent_mfa_policy: RecentMfaPolicy,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            host_database,
            database,
            access_policy,
            protection_policy,
            content_protector,
            recent_mfa_policy,
            clock,
        }
    }

    /// Returns the generated ORM database handle for host wiring.
    // The public accessor returns the host's handle; `database` is the
    // crate's internal handle and never leaves the crate.
    #[allow(clippy::misnamed_getters)]
    pub fn database(&self) -> &Database<AiOrmBackend> {
        &self.host_database
    }

    pub(super) async fn require_access(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        action: AiSkillAction,
    ) -> Result<(), AiError> {
        validate_scope(scope)?;
        if self
            .access_policy
            .can_access_skill(principal, scope, action)
            .await
        {
            Ok(())
        } else {
            Err(AiError::Forbidden)
        }
    }

    pub(super) fn require_recent_mfa(&self, principal: &AuthPrincipal) -> Result<(), AiError> {
        let user = principal.as_user().ok_or(AiError::RecentMfaRequired)?;
        self.recent_mfa_policy
            .evaluate(user, self.clock.as_ref())
            .map_err(|_| AiError::RecentMfaRequired)
    }

    pub(super) async fn ready_protection_policy(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        let policy = self.protection_policy.resolve(principal, scope).await?;
        if !policy.ready || policy.scope != *scope {
            return Err(AiError::RuntimeNotReady);
        }
        Ok(policy)
    }

    pub(super) async fn load_skill(&self, id: Uuid) -> Result<AiSkillRecord, AiError> {
        AiSkillRecord::find_by_id(&self.database, &id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)
    }
}

#[async_trait]
impl AiSkillCatalogService for OrmAiSkillCatalogService {
    async fn skills(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Vec<AiSkillView>, AiError> {
        self.skills_impl(principal, scope).await
    }

    async fn upsert_skill(
        &self,
        principal: &AuthPrincipal,
        input: UpsertAiSkillInput,
    ) -> Result<AiSkillView, AiError> {
        self.upsert_skill_impl(principal, input).await
    }

    async fn publish_version(
        &self,
        principal: &AuthPrincipal,
        input: PublishAiSkillVersionInput,
    ) -> Result<AiSkillView, AiError> {
        self.publish_version_impl(principal, input).await
    }

    async fn set_enabled(
        &self,
        principal: &AuthPrincipal,
        input: SetAiSkillEnabledInput,
    ) -> Result<AiSkillView, AiError> {
        self.set_enabled_impl(principal, input).await
    }

    async fn resolve_enabled_skills(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Vec<AiResolvedSkill>, AiError> {
        self.resolve_enabled_skills_impl(principal, scope).await
    }
}
