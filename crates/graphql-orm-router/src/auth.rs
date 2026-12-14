use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use futures::future::BoxFuture;
use graphql_orm_router_protocol::{
    ArgumentDescriptor, AuthorizationRequirement, OperationDescriptor, RootOperationType,
    ScopeTemplate,
};
use hive_router::{
    query_planner::{
        ast::{
            operation::OperationDefinition, selection_item::SelectionItem,
            selection_set::FieldSelection, value::Value,
        },
        state::supergraph_state::{OperationKind, SupergraphDefinition},
    },
    sonic_rs::{JsonValueTrait, Value as JsonValue},
};

use crate::{RouterError, RouterErrorKind, federation::ActiveGraph};

mod nested;

use nested::NestedAuthorization;

type RootFieldKey = (RootOperationType, String);
type RootArgumentContract = BTreeMap<String, String>;
type GraphRootContract = BTreeMap<RootFieldKey, RootArgumentContract>;

/// Authenticated, resource-server-owned identity available to router policy.
#[derive(Clone, Eq, PartialEq)]
pub struct AuthenticatedPrincipal {
    subject: String,
    scopes: Arc<[String]>,
    expires_at: Option<SystemTime>,
    authority_valid_until: Option<Instant>,
    authority_generation: Option<u64>,
}

impl AuthenticatedPrincipal {
    /// Creates a validated principal. Providers must not construct this before
    /// all signature, issuer, audience, and time checks succeed.
    pub fn new(
        subject: impl Into<String>,
        scopes: impl IntoIterator<Item = impl Into<String>>,
        expires_at: Option<SystemTime>,
    ) -> Result<Self, AuthenticationError> {
        let subject = subject.into();
        if subject.trim().is_empty() {
            return Err(AuthenticationError::invalid_credential(
                "authenticated subject is empty",
            ));
        }
        let mut scopes = scopes.into_iter().map(Into::into).collect::<Vec<_>>();
        if scopes.iter().any(|scope| {
            scope.is_empty()
                || scope
                    .bytes()
                    .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
        }) {
            return Err(AuthenticationError::invalid_credential(
                "authenticated scope set contains an invalid value",
            ));
        }
        scopes.sort();
        scopes.dedup();
        Ok(Self {
            subject,
            scopes: scopes.into(),
            expires_at,
            authority_valid_until: None,
            authority_generation: None,
        })
    }

    /// Marks scopes that came from an external authority, such as a signed
    /// role-scope catalogue, as valid only until `deadline` on the provider's
    /// [`monotonic_now`](AuthenticationProvider::monotonic_now) clock.
    ///
    /// Long-lived transports re-authenticate once the deadline passes before
    /// they run another operation, and end subscriptions when that fails.
    /// Principals with direct scopes only carry no deadline.
    #[must_use]
    pub fn with_authority_valid_until(mut self, deadline: Instant) -> Self {
        self.authority_valid_until = Some(deadline);
        self
    }

    /// Monotonic deadline for externally expanded scopes, when any were
    /// expanded.
    pub fn authority_valid_until(&self) -> Option<Instant> {
        self.authority_valid_until
    }

    /// Records which generation of the external authority the scopes were
    /// expanded from, as reported by
    /// [`AuthenticationProvider::authority_generation`]. Long-lived transports
    /// re-authenticate before the next operation once the provider reports a
    /// different generation.
    #[must_use]
    pub fn with_authority_generation(mut self, generation: u64) -> Self {
        self.authority_generation = Some(generation);
        self
    }

    /// Authority generation the scopes were expanded from, when recorded.
    pub fn authority_generation(&self) -> Option<u64> {
        self.authority_generation
    }

    /// Stable subject identifier from the validated credential.
    pub fn subject(&self) -> &str {
        &self.subject
    }

    /// Validated exact scope strings.
    pub fn scopes(&self) -> &[String] {
        &self.scopes
    }

    /// Validated credential expiry when supplied by the provider.
    pub fn expires_at(&self) -> Option<SystemTime> {
        self.expires_at
    }
}

impl fmt::Debug for AuthenticatedPrincipal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AuthenticatedPrincipal")
            .field("subject", &self.subject)
            .field("scope_count", &self.scopes.len())
            .field("expires_at", &self.expires_at)
            .field("authority_valid_until", &self.authority_valid_until)
            .field("authority_generation", &self.authority_generation)
            .finish()
    }
}

/// Stable authentication provider failure category.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthenticationErrorKind {
    /// The credential is malformed, unverifiable, expired, or otherwise invalid.
    InvalidCredential,
    /// Required key or validation infrastructure is temporarily unavailable.
    Unavailable,
}

/// Redacted authentication failure returned by a provider.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthenticationError {
    kind: AuthenticationErrorKind,
    detail: String,
}

impl AuthenticationError {
    /// Creates an invalid-credential error without retaining token material.
    pub fn invalid_credential(detail: impl Into<String>) -> Self {
        Self {
            kind: AuthenticationErrorKind::InvalidCredential,
            detail: detail.into(),
        }
    }

    /// Creates an unavailable-provider error.
    pub fn unavailable(detail: impl Into<String>) -> Self {
        Self {
            kind: AuthenticationErrorKind::Unavailable,
            detail: detail.into(),
        }
    }

    /// Returns the stable category.
    pub fn kind(&self) -> AuthenticationErrorKind {
        self.kind
    }

    /// Returns redacted operational detail.
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

impl fmt::Display for AuthenticationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl std::error::Error for AuthenticationError {}

/// Engine-neutral resource-server authentication boundary.
pub trait AuthenticationProvider: Send + Sync + fmt::Debug + 'static {
    /// Loads initial verification state before the router can become ready.
    fn initialize(&self) -> BoxFuture<'_, Result<(), AuthenticationError>> {
        Box::pin(async { Ok(()) })
    }

    /// Validates one raw bearer token and returns its principal.
    fn authenticate_bearer(
        &self,
        token: &str,
    ) -> Result<AuthenticatedPrincipal, AuthenticationError>;

    /// Returns the provider's authentication clock.
    ///
    /// Long-lived transports use the same clock as credential validation so a
    /// connection closes at the validated token expiry without accepting an
    /// in-place refresh. Clock failures or timestamps that the platform cannot
    /// represent must return an unavailable error, never a fallback clock.
    ///
    /// # Errors
    ///
    /// Returns [`AuthenticationErrorKind::Unavailable`] when the authentication
    /// clock cannot be read or its timestamp cannot be represented by this
    /// platform. Long-lived transports reject initialization on this error.
    fn current_time(&self) -> Result<SystemTime, AuthenticationError> {
        Ok(SystemTime::now())
    }

    /// Returns the monotonic clock that
    /// [`AuthenticatedPrincipal::authority_valid_until`] deadlines use.
    /// Defaults to [`Instant::now`].
    fn monotonic_now(&self) -> Instant {
        Instant::now()
    }

    /// Current generation of the external authority that expands scopes, such
    /// as the accepted role-scope catalogue snapshot. It must be a cheap read:
    /// long-lived transports compare it with
    /// [`AuthenticatedPrincipal::authority_generation`] before every operation
    /// and on a short tick. `None`, the default, means no such authority. Zero
    /// means that the authority has not loaded yet; the router logs a warning
    /// when it starts in that state.
    fn authority_generation(&self) -> Option<u64> {
        None
    }

    /// Current generation of the credential-verification key set, such as the
    /// loaded JWKS snapshot. Long-lived transports re-authenticate retained
    /// bearer credentials when this generation changes so key rotations and
    /// removals take effect on open connections before token expiry. `None`,
    /// the default, means the provider does not report key-set generations.
    /// A provider that reported a generation may return `None` while its key
    /// set cannot verify credentials, such as a key cache past its freshness
    /// limit; open connections that tracked a generation then close with
    /// `4401` unless the retained credential still authenticates.
    fn verification_generation(&self) -> Option<u64> {
        None
    }

    /// Validates one raw bearer token and returns its principal with the
    /// [`verification_generation`](Self::verification_generation) of the key
    /// set that verified it.
    ///
    /// Long-lived transports record this generation and re-authenticate when
    /// the provider later reports a different one, so it must describe the
    /// keys this decision used, not a value sampled before or after it. The
    /// default implementation brackets [`authenticate_bearer`] with two
    /// generation reads and retries a few times while they differ, then fails
    /// as unavailable. Providers whose key set can change concurrently should
    /// override it and read the generation together with the verification
    /// key, as `JwksAuthenticationProvider` does.
    ///
    /// [`authenticate_bearer`]: Self::authenticate_bearer
    fn authenticate_bearer_with_generation(
        &self,
        token: &str,
    ) -> Result<(AuthenticatedPrincipal, Option<u64>), AuthenticationError> {
        for _ in 0..3 {
            let before = self.verification_generation();
            let principal = self.authenticate_bearer(token)?;
            if self.verification_generation() == before {
                return Ok((principal, before));
            }
        }
        Err(AuthenticationError::unavailable(
            "verification key set changed during authentication",
        ))
    }

    /// Periodic refresh interval for remote verification state.
    fn refresh_interval(&self) -> Option<Duration> {
        None
    }

    /// Token audiences this provider accepts, when it can state them.
    ///
    /// The router refuses an administrative provider that accepts an audience
    /// the public provider also accepts. `None`, the default, means the
    /// provider cannot state its audiences. A router with an administrative
    /// listener refuses to start when either provider returns `None` or an
    /// empty list, unless the host enables
    /// [`AdminConfig::allow_unverified_audience_separation`](crate::AdminConfig::allow_unverified_audience_separation)
    /// and keeps the audiences distinct itself.
    fn accepted_audiences(&self) -> Option<&[String]> {
        None
    }

    /// Refreshes remote verification state. Providers without remote state use
    /// the default no-op implementation.
    fn refresh(&self) -> BoxFuture<'_, Result<(), AuthenticationError>> {
        Box::pin(async { Ok(()) })
    }

    /// Waits for an in-process notification that
    /// [`authority_generation`](Self::authority_generation) or
    /// [`verification_generation`](Self::verification_generation) may have
    /// changed.
    ///
    /// Providers that publish key-set or role-catalogue refreshes in process
    /// may override this so active long-lived transports re-check immediately
    /// instead of waiting for the shared periodic check. The default returns
    /// `None`.
    fn wait_for_authority_change(&self) -> Option<BoxFuture<'_, ()>> {
        None
    }
}

/// Matching boundary shared by router preflight and subgraph policy adapters.
///
/// The router substitutes only values made of ASCII letters, digits, `-` and
/// `_` into scope templates. An implementation that gives any of those
/// characters structural meaning, such as a `-` separator or an alphanumeric
/// wildcard, lets a substituted value change the requirement's shape. Keep
/// separators and wildcards outside that set.
pub trait ScopeMatcher: Send + Sync + fmt::Debug + 'static {
    /// Returns whether one granted scope satisfies one required scope.
    fn matches(&self, granted: &str, required: &str) -> bool;
}

/// Exact, case-sensitive scope matching used by default.
#[derive(Clone, Copy, Debug, Default)]
pub struct ExactScopeMatcher;

impl ScopeMatcher for ExactScopeMatcher {
    fn matches(&self, granted: &str, required: &str) -> bool {
        granted == required
    }
}

#[derive(Clone, Debug)]
pub(crate) struct AuthorizationCatalog {
    graph_fingerprint: String,
    operations: BTreeMap<(RootOperationType, String), OperationDescriptor>,
    root_types: BTreeMap<RootOperationType, String>,
    nested: NestedAuthorization,
}

impl AuthorizationCatalog {
    pub(crate) fn build(
        graph: &ActiveGraph,
        descriptors: &[crate::lifecycle::ValidatedSubgraphDescriptor],
        max_extension_payload_bytes: usize,
    ) -> Result<Self, RouterError> {
        let expected = graph_root_contract(graph)?;
        let mut operations = BTreeMap::new();
        for validated in descriptors {
            let descriptor = validated.descriptor();
            validated
                .revalidate_for_limit(max_extension_payload_bytes)
                .map_err(|error| {
                    RouterError::new(
                        RouterErrorKind::AuthorizationMetadata,
                        format!(
                            "authorization descriptor for subgraph `{}` is invalid: {error}",
                            descriptor.subgraph.name.as_str()
                        ),
                    )
                })?;
            if !descriptor.capabilities.authorization_metadata {
                return Err(RouterError::new(
                    RouterErrorKind::AuthorizationMetadata,
                    format!(
                        "subgraph `{}` does not advertise authorization metadata",
                        descriptor.subgraph.name.as_str()
                    ),
                ));
            }
            for operation in &descriptor.operations {
                validate_template_argument_contract(operation)?;
                let key = (operation.root_type, operation.field_name.clone());
                let Some(expected_arguments) = expected.get(&key) else {
                    return Err(RouterError::new(
                        RouterErrorKind::AuthorizationMetadata,
                        format!(
                            "authorization metadata references absent field {:?}.{}",
                            key.0, key.1
                        ),
                    ));
                };
                validate_operation_argument_contract(operation, expected_arguments)?;
                if operations.insert(key.clone(), operation.clone()).is_some() {
                    return Err(RouterError::new(
                        RouterErrorKind::AuthorizationMetadata,
                        format!(
                            "authorization metadata is ambiguous for {:?}.{}",
                            key.0, key.1
                        ),
                    ));
                }
            }
        }
        // The router owns the Node subgraph's roots. They release only
        // `{ __typename, NodeId }`; every other field is fetched from, and
        // authorized by, the owning subgraph. In an authenticated graph the
        // router still requires a caller, as for any described root field.
        if graph.node_lookup.is_some() {
            for operation in crate::node_lookup::router_operations() {
                let key = (operation.root_type, operation.field_name.clone());
                let Some(expected_arguments) = expected.get(&key) else {
                    return Err(RouterError::new(
                        RouterErrorKind::AuthorizationMetadata,
                        format!("node lookup root {:?}.{} is absent", key.0, key.1),
                    ));
                };
                validate_operation_argument_contract(&operation, expected_arguments)?;
                if operations.insert(key.clone(), operation).is_some() {
                    return Err(RouterError::new(
                        RouterErrorKind::AuthorizationMetadata,
                        format!(
                            "a subgraph also describes the router-owned node lookup field {:?}.{}",
                            key.0, key.1
                        ),
                    ));
                }
            }
        }
        let expected_keys = expected.keys().cloned().collect::<BTreeSet<_>>();
        let actual = operations.keys().cloned().collect::<BTreeSet<_>>();
        if actual != expected_keys {
            let missing = expected_keys.difference(&actual).next();
            let extra = actual.difference(&expected_keys).next();
            let details = match (missing, extra) {
                (Some((root, field)), _) => {
                    format!("authorization metadata is missing for {root:?}.{field}")
                }
                (_, Some((root, field))) => {
                    format!("authorization metadata references absent field {root:?}.{field}")
                }
                _ => "authorization metadata does not match the active graph".to_owned(),
            };
            return Err(RouterError::new(
                RouterErrorKind::AuthorizationMetadata,
                details,
            ));
        }
        let snapshot = graph.hive.snapshot();
        let state = snapshot.planner.supergraph();
        let root_types = [
            (RootOperationType::Query, Some(state.query_type.clone())),
            (RootOperationType::Mutation, state.mutation_type.clone()),
            (
                RootOperationType::Subscription,
                state.subscription_type.clone(),
            ),
        ]
        .into_iter()
        .filter_map(|(root, name)| name.map(|name| (root, name)))
        .collect();
        Ok(Self {
            graph_fingerprint: graph.fingerprint.clone(),
            operations,
            root_types,
            nested: NestedAuthorization::build(state, &graph.scope_requirements)?,
        })
    }

    pub(crate) fn ensure_bound_to(&self, graph: &ActiveGraph) -> Result<(), RouterError> {
        if self.graph_fingerprint != graph.fingerprint {
            return Err(RouterError::new(
                RouterErrorKind::AuthorizationMetadata,
                "authorization metadata is not bound to the selected active graph",
            ));
        }
        Ok(())
    }

    pub(crate) fn authorize_operation(
        &self,
        operation: &OperationDefinition,
        variables: &std::collections::HashMap<String, JsonValue>,
        principal: Option<&AuthenticatedPrincipal>,
        matcher: &dyn ScopeMatcher,
        variable_resolution: VariableResolution,
    ) -> Vec<AuthorizationDenial> {
        let needs_defaults = operation
            .variable_definitions
            .as_ref()
            .is_some_and(|definitions| {
                definitions.iter().any(|definition| {
                    definition.default_value.is_some() && !variables.contains_key(&definition.name)
                })
            });
        let effective_variables = if needs_defaults {
            let mut merged = variables.clone();
            if let Some(definitions) = &operation.variable_definitions {
                for definition in definitions {
                    if let Some(default) = &definition.default_value
                        && !merged.contains_key(&definition.name)
                    {
                        merged.insert(definition.name.clone(), default.into());
                    }
                }
            }
            std::borrow::Cow::Owned(merged)
        } else {
            std::borrow::Cow::Borrowed(variables)
        };
        let root_type = match operation.operation_kind {
            None | Some(OperationKind::Query) => RootOperationType::Query,
            Some(OperationKind::Mutation) => RootOperationType::Mutation,
            Some(OperationKind::Subscription) => RootOperationType::Subscription,
        };
        let mut fields = Vec::new();
        collect_included_root_fields(
            &operation.selection_set.items,
            &effective_variables,
            variable_resolution,
            &mut fields,
        );
        let root_denials = fields
            .into_iter()
            .filter_map(|field| {
                // `__typename` is the only root field answered without a
                // subgraph. Hive answers `__schema` and `__type` separately
                // under the introspection setting and removes them before
                // this check. Every other root field must be described; one
                // that is not is refused rather than skipped.
                if field.name == "__typename" {
                    return None;
                }
                let Some(operation) = self.operations.get(&(root_type, field.name.clone())) else {
                    return Some(AuthorizationDenial {
                        code: "FORBIDDEN",
                        message: "operation is not described by authorization metadata",
                        path: None,
                    });
                };
                match authorize_field(
                    operation,
                    field,
                    &effective_variables,
                    principal,
                    matcher,
                    variable_resolution,
                ) {
                    AuthorizationDecision::Allowed | AuthorizationDecision::Deferred => None,
                    AuthorizationDecision::Denied(denial) => Some(denial),
                }
            })
            .collect::<Vec<_>>();
        // A refused root field already refuses the operation. Otherwise the
        // composed directives decide every selected field at every depth.
        if !root_denials.is_empty() {
            return root_denials;
        }
        let Some(root_type_name) = self.root_types.get(&root_type) else {
            return vec![AuthorizationDenial {
                code: "FORBIDDEN",
                message: "operation is not described by authorization metadata",
                path: None,
            }];
        };
        self.nested.authorize(
            root_type_name,
            &operation.selection_set.items,
            &effective_variables,
            variable_resolution,
            principal,
            matcher,
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VariableResolution {
    Preflight,
    Complete,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AuthorizationDenial {
    pub(crate) code: &'static str,
    pub(crate) message: &'static str,
    /// Response path of a refused selection below or at the root, by response
    /// key. Descriptor refusals of root fields carry none.
    pub(crate) path: Option<Vec<String>>,
}

enum AuthorizationDecision {
    Allowed,
    Deferred,
    Denied(AuthorizationDenial),
}

fn authorize_field(
    operation: &OperationDescriptor,
    field: &FieldSelection,
    variables: &std::collections::HashMap<String, JsonValue>,
    principal: Option<&AuthenticatedPrincipal>,
    matcher: &dyn ScopeMatcher,
    variable_resolution: VariableResolution,
) -> AuthorizationDecision {
    let alternatives = match &operation.authorization {
        AuthorizationRequirement::Public | AuthorizationRequirement::SubgraphOnly { .. } => {
            return AuthorizationDecision::Allowed;
        }
        AuthorizationRequirement::Authenticated => {
            return if principal.is_some() {
                AuthorizationDecision::Allowed
            } else {
                AuthorizationDecision::Denied(AuthorizationDenial {
                    code: "UNAUTHENTICATED",
                    message: "authentication is required",
                    path: None,
                })
            };
        }
        AuthorizationRequirement::AllScopes { scopes } => vec![scopes.as_slice()],
        AuthorizationRequirement::AnyScopes { alternatives } => alternatives
            .iter()
            .map(|alternative| alternative.scopes.as_slice())
            .collect(),
    };
    let Some(principal) = principal else {
        return AuthorizationDecision::Denied(AuthorizationDenial {
            code: "UNAUTHENTICATED",
            message: "authentication is required",
            path: None,
        });
    };

    let mut has_deferred_alternative = false;
    for alternative in alternatives {
        let mut alternative_is_deferred = false;
        let mut alternative_is_denied = false;
        for template in alternative {
            match render_template(template, operation, field, variables) {
                Some(required)
                    if principal
                        .scopes()
                        .iter()
                        .any(|granted| matcher.matches(granted, &required)) => {}
                Some(_) => {
                    alternative_is_denied = true;
                    break;
                }
                None if variable_resolution == VariableResolution::Preflight
                    && template_references_variable(template, field) =>
                {
                    alternative_is_deferred = true;
                }
                None => {
                    alternative_is_denied = true;
                    break;
                }
            }
        }
        if !alternative_is_denied && !alternative_is_deferred {
            return AuthorizationDecision::Allowed;
        }
        if !alternative_is_denied && alternative_is_deferred {
            has_deferred_alternative = true;
        }
    }

    if has_deferred_alternative {
        AuthorizationDecision::Deferred
    } else {
        AuthorizationDecision::Denied(AuthorizationDenial {
            code: "FORBIDDEN",
            message: "required scope is missing",
            path: None,
        })
    }
}

fn template_references_variable(template: &ScopeTemplate, field: &FieldSelection) -> bool {
    template.referenced_arguments().into_iter().any(|name| {
        field
            .arguments
            .as_ref()
            .and_then(|arguments| arguments.get_argument(name))
            .is_some_and(|value| matches!(value, Value::Variable(_)))
    })
}

fn render_template(
    template: &ScopeTemplate,
    operation: &OperationDescriptor,
    field: &FieldSelection,
    variables: &std::collections::HashMap<String, JsonValue>,
) -> Option<String> {
    let mut rendered = String::new();
    let mut remaining = template.as_str();
    while let Some(start) = remaining.find('{') {
        rendered.push_str(&remaining[..start]);
        let after = &remaining[start + 1..];
        let end = after.find('}')?;
        let name = &after[..end];
        let descriptor = operation
            .arguments
            .iter()
            .find(|argument| argument.name == name)?;
        let value = field.arguments.as_ref()?.get_argument(name)?;
        let value = canonical_scalar(value, descriptor, variables)?;
        if !is_plain_scope_segment(&value) {
            return None;
        }
        rendered.push_str(&value);
        remaining = &after[end + 1..];
    }
    if remaining.contains('}') {
        return None;
    }
    rendered.push_str(remaining);
    Some(rendered)
}

/// Longest argument value substituted into a scope template.
const MAX_SCOPE_SEGMENT_BYTES: usize = 256;

/// Whether `character` may appear in an argument value substituted into a
/// scope template: an ASCII letter or digit, `-` or `_`.
pub(crate) fn is_plain_scope_character(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '-' || character == '_'
}

/// A substituted value is one non-empty, bounded segment of plain characters,
/// so it can never add a separator, a wildcard, or another placeholder to the
/// required scope. Any other value fails the template.
fn is_plain_scope_segment(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_SCOPE_SEGMENT_BYTES
        && value.chars().all(is_plain_scope_character)
}

fn canonical_scalar(
    value: &Value,
    descriptor: &ArgumentDescriptor,
    variables: &std::collections::HashMap<String, JsonValue>,
) -> Option<String> {
    match value {
        Value::Variable(name) => {
            canonical_json_scalar(variables.get(name.trim_start_matches('$'))?, descriptor)
        }
        Value::String(value) | Value::Enum(value) => {
            scalar_accepts_string(descriptor).then(|| value.clone())
        }
        Value::Boolean(value) => scalar_accepts_boolean(descriptor).then(|| value.to_string()),
        Value::Int(value) => (scalar_accepts_integer(descriptor) || scalar_accepts_id(descriptor))
            .then(|| value.to_string()),
        Value::Float(value) => scalar_accepts_float(descriptor).then(|| value.to_string()),
        Value::Null | Value::List(_) | Value::Object(_) => None,
    }
}

fn canonical_json_scalar(value: &JsonValue, descriptor: &ArgumentDescriptor) -> Option<String> {
    if scalar_accepts_string(descriptor) {
        return value.as_str().map(str::to_owned).or_else(|| {
            scalar_accepts_id(descriptor)
                .then(|| canonical_json_integer(value))
                .flatten()
        });
    }
    if scalar_accepts_boolean(descriptor) {
        return value.as_bool().map(|value| value.to_string());
    }
    if scalar_accepts_integer(descriptor) {
        return canonical_json_integer(value);
    }
    if scalar_accepts_float(descriptor) {
        return value.as_f64().map(|value| value.to_string());
    }
    None
}

fn canonical_json_integer(value: &JsonValue) -> Option<String> {
    value
        .as_i64()
        .map(|value| value.to_string())
        .or_else(|| value.as_u64().map(|value| value.to_string()))
}

fn scalar_name(argument: &ArgumentDescriptor) -> &str {
    argument.graphql_type.trim_end_matches('!')
}

fn scalar_accepts_string(argument: &ArgumentDescriptor) -> bool {
    matches!(scalar_name(argument), "String" | "ID" | "UUID" | "Uuid")
}

fn scalar_accepts_id(argument: &ArgumentDescriptor) -> bool {
    scalar_name(argument) == "ID"
}

fn scalar_accepts_boolean(argument: &ArgumentDescriptor) -> bool {
    scalar_name(argument) == "Boolean"
}

fn scalar_accepts_integer(argument: &ArgumentDescriptor) -> bool {
    matches!(
        scalar_name(argument),
        "Int"
            | "Int8"
            | "Int16"
            | "Int32"
            | "Int64"
            | "UInt"
            | "UInt8"
            | "UInt16"
            | "UInt32"
            | "UInt64"
    )
}

fn scalar_accepts_float(argument: &ArgumentDescriptor) -> bool {
    matches!(scalar_name(argument), "Float" | "Float32" | "Float64")
}

fn validate_template_argument_contract(operation: &OperationDescriptor) -> Result<(), RouterError> {
    let templates = match &operation.authorization {
        AuthorizationRequirement::AllScopes { scopes } => scopes.iter().collect::<Vec<_>>(),
        AuthorizationRequirement::AnyScopes { alternatives } => alternatives
            .iter()
            .flat_map(|alternative| alternative.scopes.iter())
            .collect(),
        _ => return Ok(()),
    };
    for template in templates {
        for name in template.referenced_arguments() {
            let Some(argument) = operation
                .arguments
                .iter()
                .find(|argument| argument.name == name)
            else {
                return Err(RouterError::new(
                    RouterErrorKind::AuthorizationMetadata,
                    format!("scope template references unknown argument `{name}`"),
                ));
            };
            if !argument.required
                || !(scalar_accepts_string(argument)
                    || scalar_accepts_boolean(argument)
                    || scalar_accepts_integer(argument)
                    || scalar_accepts_float(argument))
            {
                return Err(RouterError::new(
                    RouterErrorKind::AuthorizationMetadata,
                    format!("scope template argument `{name}` must be a required supported scalar"),
                ));
            }
        }
    }
    Ok(())
}

fn validate_operation_argument_contract(
    operation: &OperationDescriptor,
    expected: &BTreeMap<String, String>,
) -> Result<(), RouterError> {
    let actual = operation
        .arguments
        .iter()
        .map(|argument| (argument.name.clone(), argument.graphql_type.clone()))
        .collect::<BTreeMap<_, _>>();
    if &actual != expected
        || operation
            .arguments
            .iter()
            .any(|argument| argument.required != argument.graphql_type.ends_with('!'))
    {
        return Err(RouterError::new(
            RouterErrorKind::AuthorizationMetadata,
            format!(
                "authorization argument metadata is stale for {:?}.{}",
                operation.root_type, operation.field_name
            ),
        ));
    }
    Ok(())
}

fn graph_root_contract(graph: &ActiveGraph) -> Result<GraphRootContract, RouterError> {
    let snapshot = graph.hive.snapshot();
    let state = snapshot.planner.supergraph();
    let roots = [
        (RootOperationType::Query, Some(state.query_type.as_str())),
        (RootOperationType::Mutation, state.mutation_type.as_deref()),
        (
            RootOperationType::Subscription,
            state.subscription_type.as_deref(),
        ),
    ];
    let mut fields = BTreeMap::new();
    for (root_type, name) in roots {
        let Some(name) = name else {
            continue;
        };
        let Some(SupergraphDefinition::Object(object)) = state.definitions.get(name) else {
            return Err(RouterError::new(
                RouterErrorKind::AuthorizationMetadata,
                format!("active graph root `{name}` is unavailable to authorization binding"),
            ));
        };
        fields.extend(
            object
                .fields
                .iter()
                .filter(|(name, _)| !is_planner_owned_root_field(name))
                .map(|(name, field)| {
                    (
                        (root_type, name.clone()),
                        field
                            .argument_types
                            .iter()
                            .map(|(name, graphql_type)| (name.clone(), graphql_type.to_string()))
                            .collect(),
                    )
                }),
        );
    }
    Ok(fields)
}

/// Federation fields the query planner uses to reach entity-owning subgraphs.
/// They are not client root fields, so the descriptor contract omits them and
/// preflight refuses them like any undescribed field.
fn is_planner_owned_root_field(name: &str) -> bool {
    matches!(name, "_entities" | "_service")
}

fn collect_included_root_fields<'a>(
    selections: &'a [SelectionItem],
    variables: &std::collections::HashMap<String, JsonValue>,
    variable_resolution: VariableResolution,
    fields: &mut Vec<&'a FieldSelection>,
) {
    for selection in selections {
        match selection {
            SelectionItem::Field(field)
                if directive_inclusion(
                    field.skip_if.as_deref(),
                    field.include_if.as_deref(),
                    variables,
                    variable_resolution,
                ) == DirectiveInclusion::Included =>
            {
                fields.push(field);
            }
            SelectionItem::InlineFragment(fragment)
                if directive_inclusion(
                    fragment.skip_if.as_deref(),
                    fragment.include_if.as_deref(),
                    variables,
                    variable_resolution,
                ) == DirectiveInclusion::Included =>
            {
                collect_included_root_fields(
                    &fragment.selections.items,
                    variables,
                    variable_resolution,
                    fields,
                );
            }
            SelectionItem::Field(_)
            | SelectionItem::InlineFragment(_)
            | SelectionItem::FragmentSpread(_) => {}
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DirectiveInclusion {
    Included,
    Excluded,
    Deferred,
}

fn directive_inclusion(
    skip_if: Option<&str>,
    include_if: Option<&str>,
    variables: &std::collections::HashMap<String, JsonValue>,
    variable_resolution: VariableResolution,
) -> DirectiveInclusion {
    if variable_resolution == VariableResolution::Preflight
        && [skip_if, include_if]
            .into_iter()
            .flatten()
            .any(|name| !variables.contains_key(name.trim_start_matches('$')))
    {
        return DirectiveInclusion::Deferred;
    }
    let skipped = skip_if
        .and_then(|name| variables.get(name.trim_start_matches('$')))
        .and_then(JsonValueTrait::as_bool)
        .unwrap_or(false);
    let included = include_if
        .and_then(|name| variables.get(name.trim_start_matches('$')))
        .and_then(JsonValueTrait::as_bool)
        .unwrap_or(true);
    if !skipped && included {
        DirectiveInclusion::Included
    } else {
        DirectiveInclusion::Excluded
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use graphql_orm_router_protocol::{
        AdvertisedEndpoint, CapabilitySet, DescriptorFingerprints, Fingerprint, GraphqlEndpoints,
        ProtocolVersion, SchemaAdvertisement, SubgraphDescriptor, SubgraphId, SubgraphIdentity,
        SubgraphName,
    };

    const POLICY_SDL: &str = r#"
        extend schema @link(url: "https://specs.apollo.dev/federation/v2.7")
        type Query { item(id: ID!): String, status: String! }
    "#;

    #[test]
    fn principal_and_exact_matcher_reject_malformed_or_non_exact_scopes() {
        assert!(AuthenticatedPrincipal::new("", ["records.read"], None).is_err());
        assert!(AuthenticatedPrincipal::new("subject", ["records read"], None).is_err());
        assert!(ExactScopeMatcher.matches("records.read", "records.read"));
        assert!(!ExactScopeMatcher.matches("records.*", "records.read"));
    }

    fn build_default_catalog(
        graph: &ActiveGraph,
        descriptors: &[SubgraphDescriptor],
    ) -> Result<AuthorizationCatalog, RouterError> {
        let limit = graphql_orm_router_protocol::DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES;
        let validated = descriptors
            .iter()
            .cloned()
            .map(|descriptor| {
                crate::lifecycle::ValidatedSubgraphDescriptor::validate(descriptor, limit).map_err(
                    |error| {
                        RouterError::new(RouterErrorKind::AuthorizationMetadata, error.to_string())
                    },
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        AuthorizationCatalog::build(graph, &validated, limit)
    }

    #[test]
    fn catalog_rejects_missing_stale_ambiguous_or_incapable_metadata() {
        let graph =
            crate::federation::GraphStore::new(&[crate::federation::CandidateSubgraph::new(
                "catalog",
                "http://catalog.test/graphql",
                POLICY_SDL,
            )])
            .unwrap()
            .load();
        let complete = descriptor(vec![
            OperationDescriptor {
                root_type: RootOperationType::Query,
                field_name: "item".to_owned(),
                arguments: vec![ArgumentDescriptor {
                    name: "id".to_owned(),
                    graphql_type: "ID!".to_owned(),
                    required: true,
                }],
                authorization: AuthorizationRequirement::Authenticated,
            },
            OperationDescriptor {
                root_type: RootOperationType::Query,
                field_name: "status".to_owned(),
                arguments: Vec::new(),
                authorization: AuthorizationRequirement::Public,
            },
        ]);
        assert!(build_default_catalog(&graph, std::slice::from_ref(&complete)).is_ok());

        let missing = descriptor(vec![complete.operations[0].clone()]);
        assert_eq!(
            build_default_catalog(&graph, &[missing])
                .unwrap_err()
                .kind(),
            RouterErrorKind::AuthorizationMetadata
        );

        let mut stale_operations = complete.operations.clone();
        stale_operations[0].arguments[0].graphql_type = "String!".to_owned();
        let stale = descriptor(stale_operations);
        assert_eq!(
            build_default_catalog(&graph, &[stale]).unwrap_err().kind(),
            RouterErrorKind::AuthorizationMetadata
        );

        assert_eq!(
            build_default_catalog(&graph, &[complete.clone(), complete.clone()])
                .unwrap_err()
                .kind(),
            RouterErrorKind::AuthorizationMetadata
        );

        let mut incapable = complete;
        incapable.capabilities.authorization_metadata = false;
        incapable.fingerprints.combined = incapable.combined_fingerprint();
        assert_eq!(
            build_default_catalog(&graph, &[incapable])
                .unwrap_err()
                .kind(),
            RouterErrorKind::AuthorizationMetadata
        );
    }

    /// A subgraph that owns a resolvable Federation entity, plus one
    /// underscore-prefixed root field.
    const ENTITY_SDL: &str = r#"
        extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key"])
        type Zone @key(fields: "id") { id: ID!, name: String! }
        type Query { zone(id: ID!): Zone, _diagnostics: String! }
    "#;

    fn entity_graph() -> Arc<ActiveGraph> {
        crate::federation::GraphStore::new(&[crate::federation::CandidateSubgraph::new(
            "catalog",
            "http://catalog.test/graphql",
            ENTITY_SDL,
        )])
        .unwrap()
        .load()
    }

    fn zone_operation(authorization: AuthorizationRequirement) -> OperationDescriptor {
        OperationDescriptor {
            root_type: RootOperationType::Query,
            field_name: "zone".to_owned(),
            arguments: vec![ArgumentDescriptor {
                name: "id".to_owned(),
                graphql_type: "ID!".to_owned(),
                required: true,
            }],
            authorization,
        }
    }

    fn diagnostics_operation() -> OperationDescriptor {
        OperationDescriptor {
            root_type: RootOperationType::Query,
            field_name: "_diagnostics".to_owned(),
            arguments: Vec::new(),
            authorization: AuthorizationRequirement::Authenticated,
        }
    }

    fn entity_catalog(operations: Vec<OperationDescriptor>) -> AuthorizationCatalog {
        let mut descriptor = descriptor(operations);
        descriptor.fingerprints.schema = Fingerprint::sha256(ENTITY_SDL);
        descriptor.fingerprints.combined = descriptor.combined_fingerprint();
        build_default_catalog(&entity_graph(), &[descriptor]).unwrap()
    }

    fn normalized(graph: &ActiveGraph, query: &str) -> OperationDefinition {
        let document = hive_router::query_planner::utils::parsing::parse_operation(query);
        hive_router::query_planner::ast::normalization::normalize_operation(
            graph.hive.snapshot().planner.supergraph(),
            &document,
            None,
        )
        .unwrap()
        .operation
    }

    fn denials(
        catalog: &AuthorizationCatalog,
        query: &str,
        variables: &[(&str, &str)],
        principal: Option<&AuthenticatedPrincipal>,
        resolution: VariableResolution,
    ) -> Vec<AuthorizationDenial> {
        let operation = normalized(&entity_graph(), query);
        let variables = variables
            .iter()
            .map(|(name, value)| ((*name).to_owned(), JsonValue::from(*value)))
            .collect();
        catalog.authorize_operation(
            &operation,
            &variables,
            principal,
            &ExactScopeMatcher,
            resolution,
        )
    }

    #[test]
    fn the_root_contract_exempts_only_planner_owned_federation_fields() {
        // `_entities` and `_service` appear on an entity-owning subgraph the
        // moment it declares a resolvable key, and they are reached by the
        // query planner rather than by a client root field. Any other root
        // field, underscore-prefixed or not, needs authorization metadata.
        let graph = entity_graph();
        let expected = graph_root_contract(&graph).unwrap();
        let named = expected
            .keys()
            .map(|(_, field)| field.as_str())
            .collect::<Vec<_>>();
        assert!(
            !named.contains(&"_entities") && !named.contains(&"_service"),
            "the contract skips planner-owned fields: {named:?}"
        );
        assert!(
            named.contains(&"zone") && named.contains(&"_diagnostics"),
            "ordinary and underscore-prefixed application fields remain: {named:?}"
        );

        let mut undescribed = descriptor(vec![zone_operation(
            AuthorizationRequirement::Authenticated,
        )]);
        undescribed.fingerprints.schema = Fingerprint::sha256(ENTITY_SDL);
        undescribed.fingerprints.combined = undescribed.combined_fingerprint();
        assert_eq!(
            build_default_catalog(&graph, &[undescribed])
                .unwrap_err()
                .kind(),
            RouterErrorKind::AuthorizationMetadata,
            "an underscore-prefixed application root field is not silently exempt"
        );

        // The complete descriptor needs no entry for `_entities` or `_service`.
        entity_catalog(vec![
            zone_operation(AuthorizationRequirement::Authenticated),
            diagnostics_operation(),
        ]);
    }

    #[test]
    fn preflight_refuses_root_fields_absent_from_the_catalog() {
        let mut catalog = entity_catalog(vec![
            zone_operation(AuthorizationRequirement::Public),
            diagnostics_operation(),
        ]);
        // A root field the graph serves but the catalogue does not describe.
        catalog
            .operations
            .remove(&(RootOperationType::Query, "_diagnostics".to_owned()))
            .unwrap();
        let principal = AuthenticatedPrincipal::new("subject", ["zones.read"], None).unwrap();
        for resolution in [VariableResolution::Preflight, VariableResolution::Complete] {
            for query in [
                "{ _diagnostics }",
                "{ zone(id: \"z1\") { id } _diagnostics }",
                "{ ... on Query { _diagnostics } }",
            ] {
                let denied = denials(&catalog, query, &[], Some(&principal), resolution);
                assert_eq!(
                    denied,
                    vec![AuthorizationDenial {
                        code: "FORBIDDEN",
                        message: "operation is not described by authorization metadata",
                        path: None,
                    }],
                    "{query} under {resolution:?}"
                );
            }
            assert!(
                denials(
                    &catalog,
                    "{ __typename zone(id: \"z1\") { id } }",
                    &[],
                    None,
                    resolution,
                )
                .is_empty(),
                "the root __typename meta field and public fields remain available"
            );
        }
    }

    #[test]
    fn planner_owned_fields_are_refused_if_they_ever_reach_preflight() {
        // Hive's client API omits `_entities` and `_service`, so validation
        // normally refuses them first. Preflight must still refuse them,
        // because the descriptor contract never describes them.
        let catalog = entity_catalog(vec![
            zone_operation(AuthorizationRequirement::Public),
            diagnostics_operation(),
        ]);
        let principal = AuthenticatedPrincipal::new("subject", ["zones.read"], None).unwrap();
        for name in ["_entities", "_service"] {
            let mut operation = normalized(&entity_graph(), "{ zone(id: \"z1\") { id } }");
            let Some(SelectionItem::Field(field)) = operation.selection_set.items.first_mut()
            else {
                panic!("normalized root field");
            };
            field.name = name.to_owned();
            for resolution in [VariableResolution::Preflight, VariableResolution::Complete] {
                assert_eq!(
                    catalog.authorize_operation(
                        &operation,
                        &std::collections::HashMap::new(),
                        Some(&principal),
                        &ExactScopeMatcher,
                        resolution,
                    ),
                    vec![AuthorizationDenial {
                        code: "FORBIDDEN",
                        message: "operation is not described by authorization metadata",
                        path: None,
                    }],
                    "{name} under {resolution:?}"
                );
            }
        }
    }

    #[test]
    fn scope_template_values_are_restricted_to_a_single_plain_segment() {
        let catalog = entity_catalog(vec![
            zone_operation(AuthorizationRequirement::AllScopes {
                scopes: vec![ScopeTemplate::parse("zones.{id}.read").unwrap()],
            }),
            diagnostics_operation(),
        ]);
        let query = "query Read($id: ID!) { zone(id: $id) { id } }";
        let allowed = AuthenticatedPrincipal::new("subject", ["zones.z-1_A.read"], None).unwrap();
        assert!(
            denials(
                &catalog,
                query,
                &[("id", "z-1_A")],
                Some(&allowed),
                VariableResolution::Complete,
            )
            .is_empty()
        );
        for value in ["a.b", "a*", "*", "", "a b", "a:b", "a/b", "{id}", "a\u{0}"] {
            let rendered = format!("zones.{value}.read");
            let principal =
                AuthenticatedPrincipal::new("subject", [rendered.as_str(), "zones.*.read"], None)
                    .or_else(|_| AuthenticatedPrincipal::new("subject", ["zones.*.read"], None))
                    .unwrap();
            let variables = [("id", value)];
            assert_eq!(
                denials(
                    &catalog,
                    query,
                    &variables,
                    Some(&principal),
                    VariableResolution::Complete,
                )
                .len(),
                1,
                "{value:?} must not be substituted into a scope"
            );
            if value.chars().any(char::is_control) {
                continue;
            }
            let literal = format!(
                "{{ zone(id: {}) {{ id }} }}",
                serde_json::Value::String(value.to_owned())
            );
            assert_eq!(
                denials(
                    &catalog,
                    &literal,
                    &[],
                    Some(&principal),
                    VariableResolution::Preflight,
                )
                .len(),
                1,
                "literal {value:?} must not be substituted into a scope"
            );
        }
        let too_long = "z".repeat(257);
        let principal =
            AuthenticatedPrincipal::new("subject", [format!("zones.{too_long}.read")], None)
                .unwrap();
        assert_eq!(
            denials(
                &catalog,
                query,
                &[("id", too_long.as_str())],
                Some(&principal),
                VariableResolution::Complete,
            )
            .len(),
            1
        );
    }

    pub(super) fn descriptor(operations: Vec<OperationDescriptor>) -> SubgraphDescriptor {
        let endpoint = |value: &str| AdvertisedEndpoint::try_from(value.to_owned()).unwrap();
        let mut descriptor = SubgraphDescriptor {
            protocol_version: ProtocolVersion { major: 1, minor: 0 },
            subgraph: SubgraphIdentity {
                id: SubgraphId::try_from("catalog-service".to_owned()).unwrap(),
                name: SubgraphName::try_from("catalog".to_owned()).unwrap(),
            },
            graphql: GraphqlEndpoints {
                http: endpoint("http://catalog.test/graphql"),
                websocket: None,
            },
            schema: SchemaAdvertisement {
                url: endpoint("http://catalog.test/sdl"),
            },
            capabilities: CapabilitySet {
                subscriptions: false,
                authorization_metadata: true,
                schema_fingerprints: true,
            },
            required_semantics: Vec::new(),
            operations,
            extensions: Vec::new(),
            fingerprints: DescriptorFingerprints {
                schema: Fingerprint::sha256(POLICY_SDL),
                authorization: Fingerprint::sha256("placeholder"),
                combined: Fingerprint::sha256("placeholder"),
            },
        };
        descriptor.fingerprints.authorization = descriptor.authorization_fingerprint();
        descriptor.fingerprints.combined = descriptor.combined_fingerprint();
        descriptor
    }

    /// Bounded scope-matching properties (#725): arbitrary argument values,
    /// including separators, wildcards, placeholders, Unicode lookalikes and
    /// oversized text, can never broaden what a grant authorizes.
    mod scope_properties {
        use super::*;
        use proptest::collection::vec;
        use proptest::prelude::*;
        use proptest::test_runner::{Config, FileFailurePersistence, RngSeed};
        use serde_json::Value as Json;
        use std::sync::OnceLock;

        const QUERY: &str = "query Read($id: ID!) { zone(id: $id) { id } }";

        fn config(cases: u32, seed: u64) -> Config {
            let env_u64 = |name: &str| {
                std::env::var(name)
                    .ok()
                    .and_then(|value| value.parse().ok())
            };
            Config {
                cases: env_u64("PROPTEST_CASES").map_or(cases, |value| value as u32),
                rng_seed: RngSeed::Fixed(env_u64("PROPTEST_RNG_SEED").unwrap_or(seed)),
                source_file: Some(file!()),
                failure_persistence: Some(Box::new(FileFailurePersistence::WithSource(
                    "regressions",
                ))),
                ..Config::default()
            }
        }

        struct Fixture {
            catalog: AuthorizationCatalog,
            operation: OperationDefinition,
        }

        fn fixture() -> &'static Fixture {
            static FIXTURE: OnceLock<Fixture> = OnceLock::new();
            FIXTURE.get_or_init(|| Fixture {
                catalog: entity_catalog(vec![
                    zone_operation(AuthorizationRequirement::AllScopes {
                        scopes: vec![ScopeTemplate::parse("zones.{id}.read").unwrap()],
                    }),
                    diagnostics_operation(),
                ]),
                operation: normalized(&entity_graph(), QUERY),
            })
        }

        /// A matcher with a suffix wildcard, as hierarchical policies use.
        #[derive(Debug)]
        struct PrefixWildcard;

        impl ScopeMatcher for PrefixWildcard {
            fn matches(&self, granted: &str, required: &str) -> bool {
                granted == required
                    || granted
                        .strip_suffix('*')
                        .is_some_and(|prefix| required.starts_with(prefix))
            }
        }

        fn allowed(value: &Json, grants: &[String], matcher: &dyn ScopeMatcher) -> bool {
            let Ok(principal) = AuthenticatedPrincipal::new("subject", grants, None) else {
                return false;
            };
            let value: JsonValue = hive_router::sonic_rs::from_str(&value.to_string()).unwrap();
            let variables = [("id".to_owned(), value)].into_iter().collect();
            fixture()
                .catalog
                .authorize_operation(
                    &fixture().operation,
                    &variables,
                    Some(&principal),
                    matcher,
                    VariableResolution::Complete,
                )
                .is_empty()
        }

        /// The documented substitution: an `ID` value renders as its string,
        /// or an integer's decimal text, when it is one plain segment.
        fn rendered(value: &Json) -> Option<String> {
            let text = match value {
                Json::String(text) => text.clone(),
                Json::Number(number) if number.is_i64() || number.is_u64() => number.to_string(),
                _ => return None,
            };
            (!text.is_empty()
                && text.len() <= 256
                && text
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .then(|| format!("zones.{text}.read"))
        }

        fn value_char() -> impl Strategy<Value = char> {
            prop_oneof![
                6 => proptest::char::range('a', 'z'),
                2 => proptest::char::range('0', '9'),
                2 => proptest::sample::select(vec!['-', '_', 'Z']),
                4 => proptest::sample::select(vec![
                    '.', '*', '{', '}', ':', '/', ' ', '\t', '\0', '"', '#', '?', '%', '+', ',',
                ]),
                2 => proptest::sample::select(vec![
                    '\u{ff0e}', '\u{ff0a}', '\u{2024}', '\u{212a}', '\u{ff11}', 'é',
                    '\u{301}', '\u{200b}', '\u{feff}', 'ſ',
                ]),
                1 => any::<char>(),
            ]
        }

        fn argument() -> impl Strategy<Value = Json> {
            prop_oneof![
                8 => vec(value_char(), 0..12)
                    .prop_map(|chars| Json::String(chars.into_iter().collect())),
                1 => (250usize..262).prop_map(|length| Json::String("z".repeat(length))),
                1 => any::<i64>().prop_map(Json::from),
                1 => any::<f64>().prop_map(Json::from),
                1 => prop_oneof![
                    Just(Json::Null),
                    Just(Json::Bool(true)),
                    Just(serde_json::json!(["a"])),
                    Just(serde_json::json!({"id": "a"})),
                ],
            ]
        }

        /// Grants near the rendered scope: the exact scope for some value,
        /// wildcards at every level, and prefixes or extensions of it.
        fn grants() -> impl Strategy<Value = Vec<String>> {
            let grant = prop_oneof![
                3 => vec(value_char(), 0..12).prop_map(|chars| {
                    format!("zones.{}.read", chars.into_iter().collect::<String>())
                }),
                2 => proptest::sample::select(vec![
                    "*", "zones.*", "zones.*.read", "zones.a*", "zones.a.read*", "zones.a",
                    "zones.a.read.extra", "zones..read", "Zones.a.read",
                ])
                .prop_map(str::to_owned),
            ];
            vec(grant, 0..4)
        }

        /// Adds the scope a string value would render to, plain or not, so
        /// both outcomes are common.
        fn with_own_scope(mut grants: Vec<String>, value: &Json, own: bool) -> Vec<String> {
            if let (true, Json::String(text)) = (own, value) {
                grants.push(format!("zones.{text}.read"));
            }
            grants
        }

        proptest! {
            #![proptest_config(config(1024, 0x7250_0401))]

            #[test]
            fn exact_matching_is_byte_equality(granted in ".{0,8}", required in ".{0,8}") {
                prop_assert_eq!(ExactScopeMatcher.matches(&granted, &required), granted == required);
            }

            #[test]
            fn exact_grants_authorize_exactly_the_rendered_scope(
                value in argument(),
                grants in grants(),
                own in any::<bool>(),
            ) {
                let grants = with_own_scope(grants, &value, own);
                let expected = AuthenticatedPrincipal::new("subject", &grants, None).is_ok()
                    && rendered(&value).is_some_and(|scope| grants.contains(&scope));
                prop_assert_eq!(allowed(&value, &grants, &ExactScopeMatcher), expected, "{}", value);
            }

            #[test]
            fn malformed_values_fail_closed_even_under_wildcard_grants(
                value in argument(),
                grants in grants(),
                own in any::<bool>(),
            ) {
                let grants = with_own_scope(grants, &value, own);
                let decision = allowed(&value, &grants, &PrefixWildcard);
                match rendered(&value) {
                    // No grant, not even `*`, authorizes a value that is not
                    // one plain segment.
                    None => prop_assert!(!decision, "{} was authorized by {:?}", value, grants),
                    Some(scope) => {
                        let expected = AuthenticatedPrincipal::new("subject", &grants, None)
                            .is_ok()
                            && grants.iter().any(|grant| PrefixWildcard.matches(grant, &scope));
                        prop_assert_eq!(decision, expected, "{} under {:?}", value, grants);
                    }
                }
            }

            #[test]
            fn a_grant_for_one_value_never_authorizes_another(
                granted in "[A-Za-z0-9_-]{1,12}",
                value in argument(),
            ) {
                let grants = vec![format!("zones.{granted}.read")];
                if allowed(&value, &grants, &ExactScopeMatcher) {
                    prop_assert_eq!(rendered(&value), Some(grants[0].clone()));
                }
            }
        }
    }

    /// Commits one key-set refresh per authentication, starting from an
    /// unloaded key set, until `settles_after` refreshes have committed.
    #[derive(Debug)]
    struct RefreshingProvider {
        refreshes: std::sync::atomic::AtomicU64,
        settles_after: u64,
    }

    impl AuthenticationProvider for RefreshingProvider {
        fn authenticate_bearer(
            &self,
            _token: &str,
        ) -> Result<AuthenticatedPrincipal, AuthenticationError> {
            let refreshes = &self.refreshes;
            let _ = refreshes.fetch_update(
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
                |count| (count < self.settles_after).then_some(count + 1),
            );
            AuthenticatedPrincipal::new("subject", ["scope"], None)
        }

        fn verification_generation(&self) -> Option<u64> {
            match self.refreshes.load(std::sync::atomic::Ordering::SeqCst) {
                0 => None,
                count => Some(count),
            }
        }
    }

    #[test]
    fn default_generation_binding_settles_on_the_generation_that_verified() {
        // A refresh commits during the first authentication: the generation
        // sampled before it (`None`) must not be recorded.
        let provider = RefreshingProvider {
            refreshes: 0.into(),
            settles_after: 1,
        };
        let (_, generation) = provider.authenticate_bearer_with_generation("t").unwrap();
        assert_eq!(generation, Some(1));

        // A key set that keeps changing during every attempt is refused.
        let provider = RefreshingProvider {
            refreshes: 0.into(),
            settles_after: u64::MAX,
        };
        assert_eq!(
            provider
                .authenticate_bearer_with_generation("t")
                .unwrap_err()
                .kind(),
            AuthenticationErrorKind::Unavailable
        );
    }

    #[test]
    fn authorize_operation_handles_borrowed_and_defaulted_variables_equivalently() {
        let catalog = entity_catalog(vec![
            zone_operation(AuthorizationRequirement::AllScopes {
                scopes: vec![ScopeTemplate::parse("zones.{id}.read").unwrap()],
            }),
            diagnostics_operation(),
        ]);
        let principal_a = AuthenticatedPrincipal::new("subject", ["zones.a.read"], None).unwrap();
        let principal_b = AuthenticatedPrincipal::new("subject", ["zones.b.read"], None).unwrap();

        // 1. No variable defaults -> borrowed fast path.
        assert!(
            denials(
                &catalog,
                "query($id: ID!) { zone(id: $id) { id } }",
                &[("id", "a")],
                Some(&principal_a),
                VariableResolution::Complete,
            )
            .is_empty()
        );

        // 2. Variable has a default, caller supplies override -> borrowed fast path uses override.
        assert!(
            denials(
                &catalog,
                "query($id: ID! = \"a\") { zone(id: $id) { id } }",
                &[("id", "b")],
                Some(&principal_b),
                VariableResolution::Complete,
            )
            .is_empty()
        );
        assert!(
            !denials(
                &catalog,
                "query($id: ID! = \"a\") { zone(id: $id) { id } }",
                &[("id", "b")],
                Some(&principal_a),
                VariableResolution::Complete,
            )
            .is_empty()
        );

        // 3. Variable has a default, caller omits it -> default merges and authorizes against "a".
        assert!(
            denials(
                &catalog,
                "query($id: ID! = \"a\") { zone(id: $id) { id } }",
                &[],
                Some(&principal_a),
                VariableResolution::Complete,
            )
            .is_empty()
        );
        assert!(
            !denials(
                &catalog,
                "query($id: ID! = \"a\") { zone(id: $id) { id } }",
                &[],
                Some(&principal_b),
                VariableResolution::Complete,
            )
            .is_empty()
        );
    }
}
