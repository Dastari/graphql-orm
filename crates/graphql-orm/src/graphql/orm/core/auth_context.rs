#![deny(missing_docs)]

use crate::graphql::auth::AuthSubject;

/// Request-local database authorization context for PostgreSQL RLS and
/// structural multi-tenant predicates.
///
/// Attach this value to an `async-graphql` request with `request.data(...)`.
/// Generated PostgreSQL resolvers read it from the GraphQL context and apply it
/// as transaction-local `app.*` settings before executing database work.
///
/// Under [`crate::graphql::auth::AuthorizationMode::DeclaredPoliciesRequired`]
/// (and stricter modes), a generated GraphQL resolver that reaches a PostgreSQL
/// entity with `#[graphql_rls]` metadata fails closed with
/// `AUTHORIZATION_MISCONFIGURED` when the request carries neither this context
/// nor an explicit [`SystemAccess`](crate::graphql::auth::SystemAccess); see
/// [`ensure_rls_request_context`](crate::graphql::orm::ensure_rls_request_context).
/// [`crate::graphql::auth::AuthorizationMode::LegacyPermissive`] keeps the
/// earlier behaviour of running such queries without `app.*` settings.
///
/// Repository and lower-level APIs that take `Option<&DbAuthContext>` (for
/// example [`fetch_rows_with_auth`](crate::graphql::orm::fetch_rows_with_auth))
/// are trusted host paths: with `None` they run without settings, and the
/// database policies then see no tenant or user. That is fail-closed only
/// when PostgreSQL actually enforces RLS for the pool's role, which
/// [`SchemaManager::validate_rls_enforcement`](crate::graphql::orm::SchemaManager::validate_rls_enforcement)
/// checks.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct DbAuthContext {
    /// Application user identifier exposed as `app.user_id`.
    pub user_id: Option<String>,
    /// Auth subject exposed as `app.subject`.
    pub subject: Option<String>,
    /// Tenant identifier exposed as `app.tenant_id`.
    pub tenant_id: Option<String>,
    /// Application roles serialized to `app.roles`.
    pub roles: Vec<String>,
    /// Application scopes serialized to `app.scopes`.
    pub scopes: Vec<String>,
    /// Optional JSON claims serialized to `app.claims`.
    ///
    /// Never store raw tokens here. Claim bodies are redacted in [`Debug`] and
    /// participate structurally in loader partitions; external keys use SHA-256.
    pub claims_json: Option<serde_json::Value>,
    /// Optional token reference (`jti` / token id), never a raw secret.
    pub token_id: Option<String>,
    /// Optional session reference.
    pub session_id: Option<String>,
    /// Optional actor/on-behalf-of identity.
    pub actor_id: Option<String>,
    /// Optional organization identifier when distinct from tenant.
    pub organization_id: Option<String>,
    /// Optional authorization/audit correlation identifier.
    pub correlation_id: Option<String>,
    /// Optional host-accepted, session-bound authentication assurance.
    pub assurance: Option<crate::graphql::auth::AuthAssurance>,
    /// Optional policy-version stamp for cache invalidation.
    pub policy_version: Option<String>,
}

impl std::fmt::Debug for DbAuthContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbAuthContext")
            .field("user_id", &self.user_id)
            .field("subject", &self.subject)
            .field("tenant_id", &self.tenant_id)
            .field("roles_len", &self.roles.len())
            .field("scopes_len", &self.scopes.len())
            .field(
                "claims_json",
                &self.claims_json.as_ref().map(|_| "[redacted]"),
            )
            .field("token_id", &self.token_id)
            .field("session_id", &self.session_id)
            .field("actor_id", &self.actor_id)
            .field("organization_id", &self.organization_id)
            .field("correlation_id", &self.correlation_id)
            .field("assurance", &self.assurance)
            .field("policy_version", &self.policy_version)
            .finish()
    }
}

impl DbAuthContext {
    /// Build a database auth context from a request auth subject.
    ///
    /// The subject id is exposed as both `app.user_id` and `app.subject` for
    /// PostgreSQL RLS compatibility. Roles, scopes, and tenant id are copied
    /// directly.
    pub fn from_subject(subject: &AuthSubject) -> Self {
        Self {
            user_id: subject.user_id.clone().or_else(|| Some(subject.id.clone())),
            subject: Some(subject.id.clone()),
            tenant_id: subject.tenant_id.clone(),
            roles: subject.roles.clone(),
            scopes: subject.scopes.clone(),
            claims_json: subject.claims.clone(),
            token_id: subject.token_id.clone(),
            session_id: subject.session_id.clone(),
            actor_id: subject.actor_id.clone(),
            organization_id: subject.organization_id.clone(),
            correlation_id: subject.correlation_id.clone(),
            assurance: subject.assurance.clone(),
            policy_version: None,
        }
    }

    /// Build a database auth context from explicit parts.
    pub fn from_parts(
        user_id: impl Into<String>,
        roles: Vec<String>,
        scopes: Vec<String>,
        tenant_id: Option<String>,
    ) -> Self {
        let user_id = user_id.into();
        Self {
            user_id: Some(user_id.clone()),
            subject: Some(user_id),
            tenant_id,
            roles,
            scopes,
            claims_json: None,
            token_id: None,
            session_id: None,
            actor_id: None,
            organization_id: None,
            correlation_id: None,
            assurance: None,
            policy_version: None,
        }
    }

    /// Build a database auth context from explicit parts including a distinct
    /// SQL subject and optional claims JSON.
    pub fn from_context_parts(
        user_id: Option<String>,
        subject: Option<String>,
        tenant_id: Option<String>,
        roles: Vec<String>,
        scopes: Vec<String>,
        claims_json: Option<serde_json::Value>,
    ) -> Self {
        Self {
            user_id,
            subject,
            tenant_id,
            roles,
            scopes,
            claims_json,
            token_id: None,
            session_id: None,
            actor_id: None,
            organization_id: None,
            correlation_id: None,
            assurance: None,
            policy_version: None,
        }
    }

    /// Attach a policy-version stamp used for DataLoader cache partitioning.
    pub fn with_policy_version(mut self, policy_version: impl Into<String>) -> Self {
        self.policy_version = Some(policy_version.into());
        self
    }

    /// Complete structural identity for authorization-aware batching and caching.
    pub fn partition_key(&self) -> crate::graphql::auth::AuthPartitionKey {
        let mut roles = self.roles.clone();
        roles.sort();
        roles.dedup();
        let mut scopes = self.scopes.clone();
        scopes.sort();
        scopes.dedup();
        crate::graphql::auth::AuthPartitionKey(serde_json::json!([
            "database-v2",
            self.user_id,
            self.subject,
            self.tenant_id,
            self.organization_id,
            roles,
            scopes,
            self.token_id,
            self.session_id,
            self.actor_id,
            self.correlation_id,
            self.assurance,
            self.policy_version,
            [self.claims_json.is_some(), self.claims_json]
        ]))
    }

    /// Versioned SHA-256 digest of the complete structural authorization key.
    ///
    /// Invalidate older external cache keys on upgrade. Raw claims are never
    /// embedded in this external representation.
    pub fn canonical_key(&self) -> String {
        self.partition_key().canonical_key()
    }

    /// Render PostgreSQL setting names and values for transaction-local auth.
    ///
    /// The returned values are intended for `set_config(name, value, true)`.
    pub fn postgres_settings(&self) -> crate::Result<Vec<(&'static str, String)>> {
        let roles = serde_json::to_string(&self.roles)
            .map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
        let scopes = serde_json::to_string(&self.scopes)
            .map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
        let claims = self
            .claims_json
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| sqlx::Error::Encode(Box::new(error)))?
            .unwrap_or_default();
        let assurance = self
            .assurance
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| sqlx::Error::Encode(Box::new(error)))?
            .unwrap_or_default();

        Ok(vec![
            ("app.user_id", self.user_id.clone().unwrap_or_default()),
            ("app.subject", self.subject.clone().unwrap_or_default()),
            ("app.tenant_id", self.tenant_id.clone().unwrap_or_default()),
            ("app.roles", roles),
            ("app.scopes", scopes),
            ("app.claims", claims),
            (
                "app.organization_id",
                self.organization_id.clone().unwrap_or_default(),
            ),
            (
                "app.correlation_id",
                self.correlation_id.clone().unwrap_or_default(),
            ),
            ("app.assurance", assurance),
            (
                "app.policy_version",
                self.policy_version.clone().unwrap_or_default(),
            ),
        ])
    }
}
