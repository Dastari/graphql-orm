//! Independently mounted administrative lists. Keep admission in these roots:
//! a generated connection would page and count before the scope overflow check.

mod usage;
pub use usage::AiUsageSummaryQueryRoot;

use std::any::TypeId;
use std::sync::Arc;

use agql_auth::{AuthPrincipal, PrincipalReference};
use async_graphql::{Context, Data, Object, Result};
use graphql_orm::db::{Database, MultiSourceBackend};
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{EntityPolicy, GraphqlRootSet, RootSetDatabase, RowPolicy};
use uuid::Uuid;

use super::policy::{forbidden, misconfigured, permissive};
use super::{AiProjectionPolicy, AiProjectionPolicyConfig, AiProjectionPolicyError};
use crate::{
    AiAccessPolicy, AiConfigurationAccessPolicy, AiConfigurationAction, AiError, AiOrmBackend,
    AiScope, AiSessionAction, AiUsageAccessPolicy,
};

use crate::orm_configuration::SCOPE_ROW_BOUND;
use crate::orm_configuration::summaries::{self, AiBudgetPolicySummary, AiProviderProfileSummary};

type Db = Database<AiOrmBackend>;
type Policy = Arc<dyn AiConfigurationAccessPolicy>;

fn get<T: Send + Sync + 'static>(data: &Data) -> Option<&T> {
    data.get(&TypeId::of::<T>())?.downcast_ref()
}

// Database clones used by schema builders retain both installed policy Arcs.
// A new installation, even over the same pool, has different policy identities.
struct Installation {
    entity: Arc<dyn EntityPolicy<AiOrmBackend>>,
    row: Arc<dyn RowPolicy<AiOrmBackend>>,
    access: Arc<dyn AiAccessPolicy>,
    source: Option<String>,
}

/// Schema data for separately authorized administrative lists.
///
/// Install on the AI handle, opt in to each required policy and mount the
/// corresponding query types. A clone can issue request bindings. Neither
/// possession of a binding nor mounting a query authorizes a read.
#[derive(Clone)]
pub struct AiAdminProjection {
    installation: Arc<Installation>,
    database: fn(&Data) -> Option<&Db>,
    budgets: Option<Policy>,
    profiles: Option<Policy>,
    usage: Option<Arc<dyn AiUsageAccessPolicy>>,
}

impl std::fmt::Debug for AiAdminProjection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiAdminProjection")
            .field("budgets_enabled", &self.budgets.is_some())
            .field("profiles_enabled", &self.profiles.is_some())
            .field("usage_enabled", &self.usage.is_some())
            .finish_non_exhaustive()
    }
}

/// One host-verified scope bound to a principal reference and policy installation.
///
/// Attach only to the current GraphQL request. Contains no grants and is
/// never accepted from schema data or a client argument.
pub struct AiAdminProjectionScope {
    installation: Arc<Installation>,
    principal: PrincipalReference,
    scope: AiScope,
}

impl std::fmt::Debug for AiAdminProjectionScope {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiAdminProjectionScope")
            .finish_non_exhaustive()
    }
}

impl AiAdminProjection {
    /// Installs both halves of [`AiProjectionPolicy`] and captures their identities.
    /// Replaces [`AiProjectionPolicy::install_with`] for this handle. All
    /// administrative lists are disabled until explicitly configured.
    ///
    /// # Errors
    ///
    /// Refuses a legacy permissive database without modifying it.
    pub fn install<E, R>(
        db: &mut Database<AiOrmBackend>,
        config: AiProjectionPolicyConfig,
        host_entity_policy: E,
        host_row_policy: R,
    ) -> std::result::Result<Self, AiProjectionPolicyError>
    where
        E: EntityPolicy<AiOrmBackend> + 'static,
        R: RowPolicy<AiOrmBackend> + 'static,
    {
        let access = config.access.clone();
        AiProjectionPolicy::install_with(db, config, host_entity_policy, host_row_policy)?;
        Ok(Self {
            installation: Arc::new(Installation {
                entity: db.entity_policy().expect("just installed").clone(),
                row: db.row_policy().expect("just installed").clone(),
                source: db.source_label().map(str::to_owned),
                access,
            }),
            database: |data| {
                if get::<MultiSourceBackend<AiOrmBackend>>(data).is_some() {
                    return None;
                }
                get::<Db>(data)
            },
            budgets: None,
            profiles: None,
            usage: None,
        })
    }

    /// Selects the named AI root set of a composed schema. Required when
    /// several sets use the AI backend. Never falls back to a bare database.
    #[must_use]
    pub fn for_root_set<R: GraphqlRootSet<Backend = AiOrmBackend>>(mut self) -> Self {
        self.database = |data| get::<RootSetDatabase<R>>(data).map(RootSetDatabase::database);
        self
    }

    /// Enables [`AiBudgetPolicySummaryQueryRoot`] under the supplied policy's
    /// exact-scope [`AiConfigurationAction::ReadBudgetPolicies`] decision.
    #[must_use]
    pub fn with_budget_policies(mut self, policy: Arc<dyn AiConfigurationAccessPolicy>) -> Self {
        self.budgets = Some(policy);
        self
    }

    /// Enables [`AiProviderProfileSummaryQueryRoot`] under the supplied policy's
    /// exact-scope [`AiConfigurationAction::ReadProviderProfiles`] decision.
    #[must_use]
    pub fn with_provider_profiles(mut self, policy: Arc<dyn AiConfigurationAccessPolicy>) -> Self {
        self.profiles = Some(policy);
        self
    }

    /// Enables [`AiUsageSummaryQueryRoot`] for settled internal usage. Grant
    /// [`crate::AiUsageReadAccess::WholeScope`] only to readers authorized to
    /// see other principals' counts. Both audiences still require current
    /// scope and session read access. This does not enable detailed usage.
    #[must_use]
    pub fn with_usage_summaries(mut self, policy: Arc<dyn AiUsageAccessPolicy>) -> Self {
        self.usage = Some(policy);
        self
    }

    /// Binds the host's verified scope to this installation and the current
    /// authenticated request principal. The host must establish the scope
    /// independently of the GraphQL request and authenticate each request.
    ///
    /// # Errors
    ///
    /// Refuses invalid scopes, conflicting tenants, delegated credentials
    /// and expired principals. A tenantless caller still needs explicit
    /// authorization for this exact scope at read time.
    pub fn bind(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> std::result::Result<AiAdminProjectionScope, AiError> {
        crate::domain::validate_ai_scope_no_control_or_format(&scope, "invalid AI scope")?;
        let principal = principal.reference();
        if !current(&principal)
            || principal
                .tenant_id
                .as_ref()
                .is_some_and(|t| scope.tenant_id.as_ref() != Some(t))
        {
            return Err(AiError::Forbidden);
        }
        Ok(AiAdminProjectionScope {
            installation: self.installation.clone(),
            principal,
            scope,
        })
    }
}

fn current(principal: &PrincipalReference) -> bool {
    !crate::principal_projection::is_delegated_reference(principal)
        && principal.actor_subject.is_none()
        && principal.operation.is_none()
        && principal
            .expires_at
            .is_none_or(|expiry| expiry > time::OffsetDateTime::now_utc())
}

struct Read<'a, P> {
    db: &'a Db,
    binding: &'a AiAdminProjectionScope,
    policy: P,
}

impl<'a, P> Read<'a, P> {
    fn new(
        ctx: &'a Context<'_>,
        select: impl FnOnce(&'a AiAdminProjection) -> Option<P>,
    ) -> Result<Self> {
        // Never take policies or a replacement database from request data.
        let data = &ctx.schema_env.data;
        let config = get::<AiAdminProjection>(data).ok_or_else(misconfigured)?;
        let policy = select(config).ok_or_else(misconfigured)?;
        let db = (config.database)(data).ok_or_else(misconfigured)?;
        let binding =
            get::<AiAdminProjectionScope>(&ctx.query_env.query_data).ok_or_else(forbidden)?;
        if !Arc::ptr_eq(&config.installation, &binding.installation) {
            return Err(forbidden());
        }
        Ok(Self {
            db,
            binding,
            policy,
        })
    }

    async fn principal(&self, ctx: &Context<'_>) -> Result<AuthPrincipal> {
        let installed = &self.binding.installation;
        if permissive(self.db)
            || self.db.source_label() != installed.source.as_deref()
            || !self
                .db
                .entity_policy()
                .is_some_and(|p| Arc::ptr_eq(p, &installed.entity))
            || !self
                .db
                .row_policy()
                .is_some_and(|p| Arc::ptr_eq(p, &installed.row))
        {
            return Err(misconfigured());
        }
        let principal = agql_auth::principal_from_ctx_strict(ctx).map_err(|_| forbidden())?;
        let scope = &self.binding.scope;
        if principal.reference() != self.binding.principal
            || !current(&self.binding.principal)
            || !installed
                .access
                .can_access_scope(&principal, scope, AiSessionAction::Read)
                .await
                .is_allowed()
            || !current(&self.binding.principal)
        {
            return Err(forbidden());
        }
        Ok(principal)
    }

    fn limit(&self, first: Option<i32>) -> Result<usize> {
        let first = first.map(i64::from);
        if first.is_some_and(|n| !(1..=SCOPE_ROW_BOUND).contains(&n)) {
            return Err(OrmPublicError::new(OrmErrorCode::InvalidInput).into_graphql_error());
        }
        self.db
            .client_pagination_config()
            .admit_client_limit(first)
            .map_err(OrmPublicError::into_graphql_error)?;
        let pagination = self.db.pagination_config();
        let requested = first
            .or(pagination.default_limit)
            .unwrap_or(SCOPE_ROW_BOUND);
        let clamped =
            crate::orm_read_bounds::client_page_limit(pagination, requested.min(SCOPE_ROW_BOUND));
        Ok(usize::try_from(clamped).unwrap_or(0))
    }
}

impl<'a> Read<'a, (&'a Policy, AiConfigurationAction)> {
    async fn authorize(ctx: &'a Context<'_>, action: AiConfigurationAction) -> Result<Self> {
        let read = Self::new(ctx, |config| {
            let policy = match action {
                AiConfigurationAction::ReadBudgetPolicies => config.budgets.as_ref(),
                AiConfigurationAction::ReadProviderProfiles => config.profiles.as_ref(),
                _ => None,
            }?;
            Some((policy, action))
        })?;
        read.check(ctx).await?;
        Ok(read)
    }

    async fn check(&self, ctx: &Context<'_>) -> Result<()> {
        let principal = self.principal(ctx).await?;
        let (policy, action) = self.policy;
        if !policy
            .can_configure(&principal, &self.binding.scope, action)
            .await
            || !current(&self.binding.principal)
        {
            return Err(forbidden());
        }
        Ok(())
    }
}

/// Optional list of scope-wide ceilings. Requires [`AiAdminProjection::with_budget_policies`].
#[derive(Default, Clone, Copy)]
pub struct AiBudgetPolicySummaryQueryRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiBudgetPolicySummaryQueryRoot {
    /// Scope-wide ceilings in ascending ID order.
    async fn ai_budget_policy_summaries(
        &self,
        ctx: &Context<'_>,
        id: Option<Uuid>,
        enabled: Option<bool>,
        first: Option<i32>,
    ) -> Result<Vec<AiBudgetPolicySummary>> {
        let read = Read::authorize(ctx, AiConfigurationAction::ReadBudgetPolicies).await?;
        let limit = read.limit(first)?;
        let rows = summaries::budgets(read.db, &read.binding.scope).await;
        read.check(ctx).await?;
        let mut rows = rows.map_err(OrmPublicError::into_graphql_error)?;
        rows.retain(|row| {
            id.is_none_or(|value| row.id == value)
                && enabled.is_none_or(|value| row.enabled == value)
        });
        rows.sort_by_key(|row| row.id);
        rows.truncate(limit);
        Ok(rows)
    }
}

/// Optional list of provider availability. Requires [`AiAdminProjection::with_provider_profiles`].
#[derive(Default, Clone, Copy)]
pub struct AiProviderProfileSummaryQueryRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiProviderProfileSummaryQueryRoot {
    /// Provider availability in ascending ID order.
    async fn ai_provider_profile_summaries(
        &self,
        ctx: &Context<'_>,
        id: Option<Uuid>,
        enabled: Option<bool>,
        first: Option<i32>,
    ) -> Result<Vec<AiProviderProfileSummary>> {
        let read = Read::authorize(ctx, AiConfigurationAction::ReadProviderProfiles).await?;
        let limit = read.limit(first)?;
        let rows = summaries::profiles(read.db, &read.binding.scope).await;
        read.check(ctx).await?;
        let mut rows = rows.map_err(OrmPublicError::into_graphql_error)?;
        rows.retain(|row| {
            id.is_none_or(|value| row.id == value)
                && enabled.is_none_or(|value| row.enabled == value)
        });
        rows.sort_by_key(|row| row.id);
        rows.truncate(limit);
        Ok(rows)
    }
}
