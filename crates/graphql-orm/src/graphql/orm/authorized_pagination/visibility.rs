use super::super::*;
use super::invalid;
use super::policy_sql::ensure_table_name;
use super::predicate::ReadPredicate;
use crate::graphql::errors::{OrmErrorCode, OrmPublicError};
use std::any::TypeId;

/// The policy's explicit read decision for one request/entity/surface.
#[derive(Clone, Debug)]
pub enum ReadVisibility {
    /// No SQL authorization is available. Every candidate needs a row callback.
    CallbackOnly,
    /// SQL narrows candidates; every remaining candidate still needs a callback.
    Prefilter(ReadPredicate),
    /// SQL is sufficient authorization; row callbacks cannot additionally veto.
    Complete(ReadPredicate),
    /// Explicitly authorize every matching row for this request and entity.
    Unrestricted,
}
impl ReadVisibility {
    /// The SQL predicate as the root of a statement over the entity's table
    /// renders it, its row qualifiers bound to that table.
    pub(crate) fn predicate_expression(&self) -> Option<FilterExpression> {
        match self {
            Self::Prefilter(predicate) | Self::Complete(predicate) => {
                Some(predicate.root_expression())
            }
            _ => None,
        }
    }
    /// The SQL predicate over the governed row, to be embedded where a
    /// subquery binds the row.
    pub(super) fn row_predicate(&self) -> Option<&ReadPredicate> {
        match self {
            Self::Prefilter(predicate) | Self::Complete(predicate) => Some(predicate),
            _ => None,
        }
    }
    /// `true` when a row callback must still run on every candidate the SQL selects:
    /// [`Self::CallbackOnly`] and [`Self::Prefilter`]. [`Self::Complete`] and
    /// [`Self::Unrestricted`] need none.
    pub fn requires_residual_checks(&self) -> bool {
        matches!(self, Self::CallbackOnly | Self::Prefilter(_))
    }

    /// Narrow this read visibility with an additional validated SQL
    /// [`ReadPredicate`] using logical conjunction (`AND`).
    ///
    /// This only narrows visibility; it never broadens access or removes
    /// residual row-callback checks:
    /// - `Unrestricted` becomes `Complete(predicate)`.
    /// - `Complete(existing)` becomes `Complete(existing.and(predicate)?)`.
    /// - `Prefilter(existing)` becomes `Prefilter(existing.and(predicate)?)`.
    /// - `CallbackOnly` becomes `Prefilter(predicate)` (residual row callbacks
    ///   still run on every surviving candidate).
    ///
    /// Fails closed with `AUTHORIZATION_MISCONFIGURED` if `predicate` targets a
    /// different entity or backend, or if the conjunction exceeds any
    /// [`ReadPredicate`] composition budget.
    pub fn narrow<T: Entity + 'static, B: OrmBackend>(
        self,
        predicate: ReadPredicate,
    ) -> async_graphql::Result<Self> {
        self.validate::<T, B>()?;
        Self::Complete(predicate.clone()).validate::<T, B>()?;
        let narrowed = match self {
            Self::Unrestricted => Self::Complete(predicate),
            Self::Complete(existing) => Self::Complete(existing.and(predicate)?),
            Self::Prefilter(existing) => Self::Prefilter(existing.and(predicate)?),
            Self::CallbackOnly => Self::Prefilter(predicate),
        };
        narrowed.validate::<T, B>()?;
        Ok(narrowed)
    }
    pub(crate) fn validate<T: Entity + 'static, B: OrmBackend>(&self) -> async_graphql::Result<()> {
        // A predicate attached to a statement over `T` names its rows by
        // `T`'s table: a hand-built entity over a generated name is refused
        // here too, whatever built the predicate.
        self.validate_table(B::DIALECT, T::TABLE_NAME)?;
        self.validate_identity(Some(TypeId::of::<T>()), B::DIALECT)
    }
    /// `Err` when a predicate is attached to a statement over `table` and
    /// the table's own name is one read predicates generate.
    pub(crate) fn validate_table(
        &self,
        backend: DatabaseBackend,
        table: &str,
    ) -> async_graphql::Result<()> {
        if matches!(self, Self::Prefilter(_) | Self::Complete(_)) {
            ensure_table_name(backend, table)?;
        }
        Ok(())
    }
    pub(crate) fn validate_identity(
        &self,
        entity: Option<TypeId>,
        backend: DatabaseBackend,
    ) -> async_graphql::Result<()> {
        if let Self::Prefilter(p) | Self::Complete(p) = self
            && (Some(p.entity) != entity || p.backend != backend)
        {
            return Err(invalid());
        }
        Ok(())
    }
}

/// What a [`RowPolicy`] declares `read_visibility` can return for one entity.
///
/// Schema registration reads this static declaration because `read_visibility`
/// is asynchronous and request-dependent. It describes the policy; it never
/// grants access or replaces runtime checks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ReadVisibilityCapability {
    /// Not declared. This is the default, and keeps generated Keyset roots
    /// registered. [`crate::db::Database::keyset_read_policy_diagnostics`]
    /// reports these roots.
    #[default]
    Unknown,
    /// Every GraphQL request gets `CallbackOnly` or `Prefilter`. Generated
    /// schema builders refuse an exposed Keyset root for such an entity.
    ResidualOnly,
    /// At least some GraphQL requests get `Complete` or `Unrestricted`.
    Complete,
}

/// Why a generated Keyset root was reported by the read-policy check.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum KeysetReadPolicyReason {
    /// The row policy declares [`ReadVisibilityCapability::ResidualOnly`] for
    /// an entity whose Keyset root is exposed. Refused at registration.
    DeclaredResidualOnly,
    /// The row policy leaves the entity [`ReadVisibilityCapability::Unknown`].
    /// Reported as a diagnostic only.
    UndeclaredCapability,
    /// The entity metadata passed to the check has no entry for the root's
    /// entity. Refused, since the check cannot read its policy key.
    MissingEntityMetadata,
    /// The entity declares a read policy key, no row policy is installed and
    /// the authorization mode is not `LegacyPermissive`, so every read of the
    /// entity defers to `can_read_row`. Refused at registration.
    MissingRowPolicy,
    /// The schema's operation catalogue could not be composed.
    OperationCatalog(GraphqlOperationCatalogError),
}

/// A generated Keyset root reported by the read-policy check, or an operation
/// catalogue error returned before the check can run.
///
/// A GraphQL Keyset request is served only when `RowPolicy::read_visibility`
/// returns `Complete` or `Unrestricted`. See
/// [`crate::db::Database::validate_keyset_read_policies`] and
/// [`crate::db::Database::keyset_read_policy_diagnostics`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeysetReadPolicyError {
    field_name: &'static str,
    entity_name: &'static str,
    policy_key: Option<&'static str>,
    reason: KeysetReadPolicyReason,
}

impl KeysetReadPolicyError {
    /// The reported GraphQL root field, or the empty string for a catalogue error.
    pub const fn field_name(&self) -> &'static str {
        self.field_name
    }
    /// The entity the root pages through, or the empty string for a catalogue error.
    pub const fn entity_name(&self) -> &'static str {
        self.entity_name
    }
    /// The entity's read policy key, if it declares one.
    pub const fn policy_key(&self) -> Option<&'static str> {
        self.policy_key
    }
    /// Why the root was reported or why the check could not run.
    pub const fn reason(&self) -> KeysetReadPolicyReason {
        self.reason
    }
    /// Whether generated schema builders refuse registration for this reason.
    pub const fn refuses_registration(&self) -> bool {
        !matches!(self.reason, KeysetReadPolicyReason::UndeclaredCapability)
    }
}

impl std::fmt::Display for KeysetReadPolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let policy = match self.policy_key {
            Some(key) => format!("read policy `{key}`"),
            None => "no read policy key".to_string(),
        };
        let (root, entity) = (self.field_name, self.entity_name);
        const FIXES: &str = "Leave `keyset` out of the entity's `query_shapes` (for example \
             `query_shapes = \"single,list,scan\"` with finite scan bounds) and page with the \
             bounded scan root, or return `ReadVisibilityCapability::Complete` from \
             `RowPolicy::read_visibility_capability` if `read_visibility` returns `Complete` or \
             `Unrestricted` for this entity on some GraphQL requests";
        match self.reason {
            KeysetReadPolicyReason::DeclaredResidualOnly => write!(
                f,
                "generated Keyset root `{root}` for entity `{entity}` ({policy}) is refused: the \
                 installed RowPolicy declares `ReadVisibilityCapability::ResidualOnly` for this \
                 entity, and Keyset pagination serves GraphQL requests only with `Complete` or \
                 `Unrestricted` read visibility. {FIXES}"
            ),
            KeysetReadPolicyReason::UndeclaredCapability => write!(
                f,
                "generated Keyset root `{root}` for entity `{entity}` ({policy}) may be unusable: \
                 the installed RowPolicy does not declare `read_visibility_capability` for this \
                 entity, and Keyset pagination refuses GraphQL requests that get `CallbackOnly` \
                 or `Prefilter` read visibility. Declare `Complete` or `ResidualOnly`. {FIXES}"
            ),
            KeysetReadPolicyReason::MissingRowPolicy => write!(
                f,
                "generated Keyset root `{root}` for entity `{entity}` ({policy}) is refused: no \
                 RowPolicy is installed, so outside `AuthorizationMode::LegacyPermissive` every \
                 read of this entity defers to `can_read_row`, and Keyset pagination serves \
                 GraphQL requests only with `Complete` or `Unrestricted` read visibility. Install \
                 a RowPolicy that declares `ReadVisibilityCapability::Complete` for this entity, \
                 or leave `keyset` out of the entity's `query_shapes`"
            ),
            KeysetReadPolicyReason::MissingEntityMetadata => write!(
                f,
                "generated Keyset root `{root}` names entity `{entity}`, which is missing from the \
                 entity metadata passed to the Keyset read-policy check; pass the metadata of \
                 every entity in the operation catalog"
            ),
            KeysetReadPolicyReason::OperationCatalog(error) => error.fmt(f),
        }
    }
}

impl From<GraphqlOperationCatalogError> for KeysetReadPolicyError {
    fn from(error: GraphqlOperationCatalogError) -> Self {
        Self {
            field_name: "",
            entity_name: "",
            policy_key: None,
            reason: KeysetReadPolicyReason::OperationCatalog(error),
        }
    }
}

impl std::error::Error for KeysetReadPolicyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.reason {
            KeysetReadPolicyReason::OperationCatalog(error) => Some(error),
            _ => None,
        }
    }
}

/// Every exposed generated Keyset root the row policy cannot be shown to serve.
pub(crate) fn keyset_read_policy_findings<B: OrmBackend>(
    policy: Option<&dyn RowPolicy<B>>,
    keyed_reads_need_row_policy: bool,
    catalog: &GraphqlOperationCatalog,
    entities: &[&EntityMetadata],
) -> Vec<KeysetReadPolicyError> {
    let mut findings = Vec::new();
    for operation in catalog.exposed_operations() {
        if operation.query_shape() != Some(GeneratedGraphqlQueryShape::Keyset) {
            continue;
        }
        let entity_name = operation.entity_name();
        let finding = |policy_key, reason| KeysetReadPolicyError {
            field_name: operation.field_name(),
            entity_name,
            policy_key,
            reason,
        };
        let Some(entity) = entities.iter().find(|e| e.entity_name == entity_name) else {
            findings.push(finding(None, KeysetReadPolicyReason::MissingEntityMetadata));
            continue;
        };
        // Without a row policy, reads are `Unrestricted` unless a declared
        // key defers them to `can_read_row`.
        let Some(policy) = policy else {
            if keyed_reads_need_row_policy && entity.read_policy.is_some() {
                findings.push(finding(
                    entity.read_policy,
                    KeysetReadPolicyReason::MissingRowPolicy,
                ));
            }
            continue;
        };
        let reason = match policy.read_visibility_capability(entity_name, entity.read_policy) {
            ReadVisibilityCapability::Complete => continue,
            ReadVisibilityCapability::ResidualOnly => KeysetReadPolicyReason::DeclaredResidualOnly,
            ReadVisibilityCapability::Unknown => KeysetReadPolicyReason::UndeclaredCapability,
        };
        findings.push(finding(entity.read_policy, reason));
    }
    findings
}

/// Public reason carried by a refused GraphQL Keyset request.
///
/// A GraphQL Keyset request whose read visibility is `CallbackOnly` or
/// `Prefilter` fails with code `AUTHORIZATION_MISCONFIGURED`, the message
/// [`KEYSET_READ_VISIBILITY_REFUSAL_MESSAGE`] and this value in the `reason`
/// extension. Neither says anything about the policy's contents.
pub const KEYSET_READ_VISIBILITY_REFUSAL_REASON: &str = "KEYSET_REQUIRES_COMPLETE_READ_VISIBILITY";

/// Public message carried by a refused GraphQL Keyset request.
pub const KEYSET_READ_VISIBILITY_REFUSAL_MESSAGE: &str = "keyset pagination is not configured \
    for this root under its read policy; page with a bounded scan instead, or declare complete \
    read visibility for this entity";

pub(super) fn keyset_read_visibility_refusal() -> async_graphql::Error {
    use async_graphql::ErrorExtensions;
    OrmPublicError::with_message(
        OrmErrorCode::AuthorizationMisconfigured,
        KEYSET_READ_VISIBILITY_REFUSAL_MESSAGE,
    )
    .into_graphql_error()
    .extend_with(|_, extensions| extensions.set("reason", KEYSET_READ_VISIBILITY_REFUSAL_REASON))
}
