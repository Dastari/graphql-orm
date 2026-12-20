/// The server-side source of a principal-bound upsert conflict key.
///
/// An entity that declares
/// `upsert_bound_key(field = "...", binding = "path::Type")` gets a generated
/// GraphQL upsert whose key column is absent from the input. The resolver
/// calls [`Self::bind`] with the request context after resolver
/// authentication, scopes and operation assurance, and before the entity
/// policy, the transaction, the conflict lookup and any other read or write.
/// The value it returns is the key on both the insert and the update branch,
/// and is written again after the input transform, so no request input and no
/// transform can replace it.
///
/// Derive the key only from verified request data, such as the authenticated
/// subject or a value the host's own middleware attached. Return an error when
/// there is no such value: the mutation is then refused and nothing is read
/// or written. Every binding error reaches the client as the same fixed
/// `FORBIDDEN` refusal. The error's own code, message and extensions are
/// discarded, so a binding cannot leak a diagnostic.
///
/// Two principals must never share a key. Scope the key yourself: when
/// subject IDs are unique only within a tenant or an issuer, encode that
/// tenant or issuer into the key. Store the column with a binary or otherwise
/// identity-preserving comparison. Under a case- or accent-insensitive
/// collation the database treats distinct keys as one; the generated upsert
/// then refuses the second principal instead of sharing the row.
pub trait PrincipalKeyBinding: Send + Sync + 'static {
    /// The key column's Rust type. Stored keys are compared with the bound
    /// value by this type's exact equality, whatever the database collation.
    type Key: Clone + PartialEq + Send + Sync + 'static;

    /// The key for this request's principal.
    fn bind(ctx: &async_graphql::Context<'_>) -> async_graphql::Result<Self::Key>;
}

/// An entity whose generated GraphQL create may be acknowledged without
/// writing, through `MutationContext::acknowledge_create_without_write`.
///
/// `GraphQLOperations` implements this for every entity that declares
/// `create_acknowledge = true`. [`Self::Key`] is the entity's `<Entity>Key`:
/// the primary key's type for a single-key entity, and the generated key
/// struct for a composite-key entity.
pub trait CreateAcknowledge: Send + Sync + 'static {
    /// The complete primary key of the entity.
    type Key: Send + Sync + 'static;
}

/// Application-owned journal for a standalone GraphQL create using
/// `create_receipt = "Receipt"`. Implement this on an owned GraphQL output
/// object containing only immutable, independently disclosable fields.
///
/// Each invocation receives its own validated, untransformed input. Use
/// `tx.transient_input` for a transient operation key. Bind the key to the
/// authenticated principal, tenant, operation and all material request data.
/// Use a unique constraint and appropriate isolation or locking. Neither
/// row identity nor a request-global slot identifies an invocation.
///
/// All three methods are required. Errors are returned as fixed refusals.
/// The ORM does not store receipts or infer access from entity read policy.
pub trait CreateReceipt<
    Row,
    Input,
    B: super::super::WriteBackend = super::super::DefaultWriteBackend,
>: async_graphql::OutputType + Sized + Send + Sync + 'static
{
    /// Look up an exact, authorized, committed operation before transforms.
    /// Return `Ok(None)` only for a genuinely new operation. Refuse mismatch,
    /// expired or uncertain evidence and unauthorized requests with `Err`.
    /// Keep this read side-effect free. A hit ends the transaction by rollback.
    fn lookup(
        ctx: &async_graphql::Context<'_>,
        tx: &mut super::MutationContext<'_, B>,
        input: &Input,
    ) -> impl std::future::Future<Output = async_graphql::Result<Option<Self>>> + Send;

    /// Persist and return the original receipt in this same transaction after
    /// the normal write checks and hooks. Return an error on any conflict.
    fn record(
        ctx: &async_graphql::Context<'_>,
        tx: &mut super::MutationContext<'_, B>,
        input: &Input,
        row: &Row,
    ) -> impl std::future::Future<Output = async_graphql::Result<Self>> + Send;

    /// Authorize disclosure of every receipt field to this caller. Check
    /// current authority and binding independently of access to the entity.
    /// Runs after transaction completion on both paths.
    fn authorize_read(
        &self,
        ctx: &async_graphql::Context<'_>,
        input: &Input,
    ) -> impl std::future::Future<Output = async_graphql::Result<()>> + Send;
}

/// The fixed message of a refused principal-key binding.
pub const PRINCIPAL_KEY_BINDING_REFUSAL: &str = "the request principal could not be bound";

pub(crate) const TRANSIENT_INPUT_INVALID: &str = "transient input is not a valid value";

// `TypeDirective` turns the function below into a unit struct and an `apply` function that
// no doc comment can reach, and an `allow` beside the attribute does not cover them. The
// private module carries the allow instead; the re-export keeps the public path.
#[allow(
    missing_docs,
    reason = "async_graphql::TypeDirective generates the directive struct and its apply function without doc comments; the function's own doc comment is the directive's SDL description"
)]
mod transient_input_directive {
    /// Marks a generated argument as a transient mutation input in the schema:
    /// `@transientInput`. Tool-profile compilers refuse to map such an argument.
    #[async_graphql::TypeDirective(name = "transientInput", location = "ArgumentDefinition")]
    #[doc(hidden)]
    pub fn transient_input_argument() {}
}
pub use transient_input_directive::transient_input_argument;

/// Refuse an operation that gives a default value to a variable used in a
/// transient argument: a default is part of the query text, which hosts log
/// and persist more freely than variables.
#[doc(hidden)]
pub fn __refuse_transient_variable_defaults(
    ctx: &async_graphql::Context<'_>,
    argument: &str,
) -> async_graphql::Result<()> {
    let definitions = &ctx.query_env.operation.node.variable_definitions;
    if definitions
        .iter()
        .all(|definition| definition.node.default_value.is_none())
    {
        return Ok(());
    }
    // The resolver runs after the argument passed its size bound, so its
    // literal is small enough to walk by resolving a copy.
    let mut refused = false;
    for (_, value) in ctx
        .item
        .node
        .arguments
        .iter()
        .filter(|(name, _)| name.node.as_str() == argument)
    {
        let _ = value.node.clone().into_const_with(|name| {
            refused |= definitions.iter().any(|definition| {
                definition.node.name.node == name && definition.node.default_value.is_some()
            });
            Ok::<_, std::convert::Infallible>(async_graphql::Value::Null)
        });
    }
    if refused {
        return Err(crate::graphql::errors::OrmPublicError::with_message(
            crate::graphql::errors::OrmErrorCode::InvalidInput,
            "a variable used in a transient argument must not declare a default value",
        )
        .into_graphql_error());
    }
    Ok(())
}

/// A generated transient argument: `T`, refused before coercion when its
/// request value is larger than `MAX_BYTES` or has more than `MAX_NODES`
/// values. It has `T`'s GraphQL type.
#[doc(hidden)]
pub struct BoundedTransientInput<T, const MAX_BYTES: usize, const MAX_NODES: usize>(pub T);

/// Whether a request value stays within a byte and node budget. Bytes count
/// string, enum and binary contents and object keys, and eight per number;
/// nodes count every value, list item and object member. Stops at the first
/// excess.
fn transient_value_within(
    value: &async_graphql::Value,
    bytes: &mut usize,
    nodes: &mut usize,
) -> bool {
    fn take(budget: &mut usize, amount: usize) -> bool {
        match budget.checked_sub(amount) {
            Some(rest) => {
                *budget = rest;
                true
            }
            None => false,
        }
    }
    if !take(nodes, 1) {
        return false;
    }
    match value {
        async_graphql::Value::Null => true,
        async_graphql::Value::Boolean(_) => take(bytes, 1),
        async_graphql::Value::Number(_) => take(bytes, 8),
        async_graphql::Value::String(text) => take(bytes, text.len()),
        async_graphql::Value::Enum(name) => take(bytes, name.len()),
        async_graphql::Value::Binary(data) => take(bytes, data.len()),
        async_graphql::Value::List(items) => items
            .iter()
            .all(|item| transient_value_within(item, bytes, nodes)),
        async_graphql::Value::Object(members) => members.iter().all(|(key, member)| {
            take(bytes, key.len()) && transient_value_within(member, bytes, nodes)
        }),
    }
}

impl<T, const MAX_BYTES: usize, const MAX_NODES: usize> async_graphql::InputType
    for BoundedTransientInput<T, MAX_BYTES, MAX_NODES>
where
    T: async_graphql::InputType,
{
    type RawValueType = T::RawValueType;

    fn type_name() -> std::borrow::Cow<'static, str> {
        T::type_name()
    }

    fn qualified_type_name() -> String {
        T::qualified_type_name()
    }

    fn create_type_info(registry: &mut async_graphql::registry::Registry) -> String {
        T::create_type_info(registry)
    }

    fn parse(value: Option<async_graphql::Value>) -> async_graphql::InputValueResult<Self> {
        // Measured on the request value, before `T` clones or coerces it.
        if let Some(value) = &value {
            let (mut bytes, mut nodes) = (MAX_BYTES, MAX_NODES);
            if !transient_value_within(value, &mut bytes, &mut nodes) {
                return Err(async_graphql::InputValueError::custom(
                    "transient input exceeds its size limit",
                ));
            }
        }
        // `T`'s own coercion error can quote the value it rejected, and a
        // response error is something hosts log. Report the failure only.
        T::parse(value)
            .map(Self)
            .map_err(|_| async_graphql::InputValueError::custom(TRANSIENT_INPUT_INVALID))
    }

    fn to_value(&self) -> async_graphql::Value {
        self.0.to_value()
    }

    fn as_raw_value(&self) -> Option<&Self::RawValueType> {
        self.0.as_raw_value()
    }
}
