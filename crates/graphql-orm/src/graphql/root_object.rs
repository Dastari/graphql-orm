//! Shared glue for the generated query, mutation and subscription roots.
//!
//! The operations derive used to put `#[async_graphql::Object]` on each
//! entity's query and mutation root and `#[async_graphql::Subscription]` on
//! each entity's subscription root. Those expansions emit nested `async`
//! bodies per field plus the registry literals, all type- and borrow-checked
//! in the host crate once per entity. The derive now emits a static field
//! table and thin dispatch per root, and the helpers here do the rest, so
//! that glue is type-checked once, in this crate.
//!
//! The helpers reproduce what `#[Object]` and `#[Subscription]` emit for the
//! attributes generated roots use: field `name`, `visible = false`,
//! `directive`, `requires_scopes` and `entity`, and argument `name`, `desc`,
//! `secret` and `directive`. Every other registry value is the attribute
//! macro's default.
//!
//! Nothing here authorizes. An argument is parsed before its resolver runs,
//! exactly as before, and every authentication, scope, assurance and policy
//! check stays in the generated resolver body.

use std::borrow::Cow;
use std::future::Future;
use std::sync::Arc;

use async_graphql::extensions::ResolveInfo;
use async_graphql::indexmap::IndexMap;
use async_graphql::parser::types::Field;
use async_graphql::registry::{
    Deprecation, MetaDirectiveInvocation, MetaField, MetaInputValue, MetaType, MetaTypeId, Registry,
};
use async_graphql::{
    CacheControl, Context, ContextSelectionSet, Data, InputType, Name, OutputType, PathSegment,
    Positioned, QueryPathNode, QueryPathSegment, Response, ServerError, ServerResult,
    SubscriptionType, Value,
};
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream, Stream, StreamExt, TryStreamExt};

/// Registers a type-system directive and returns its invocation.
pub type RootDirective = fn(&mut Registry) -> MetaDirectiveInvocation;

/// One argument of a generated root field.
pub struct RootArgument {
    /// GraphQL argument name.
    pub name: &'static str,
    /// Argument description.
    pub description: Option<&'static str>,
    /// `<ArgumentType as InputType>::create_type_info`.
    pub type_info: fn(&mut Registry) -> String,
    /// Whether async-graphql masks the value in rendered documents.
    pub secret: bool,
    /// Directives applied to the argument definition.
    pub directives: &'static [RootDirective],
}

/// One field of a generated root object.
pub struct RootField {
    /// GraphQL field name.
    pub name: &'static str,
    /// Field description from its doc comment.
    pub description: Option<&'static str>,
    /// Arguments in declaration order.
    pub arguments: &'static [RootArgument],
    /// `<FieldType as OutputType>::create_type_info`.
    pub type_info: fn(&mut Registry) -> String,
    /// Whether introspection hides the field (`visible = false`).
    pub hidden: bool,
    /// Directives applied to the field definition.
    pub directives: &'static [RootDirective],
    /// Federation `@requiresScopes` alternatives.
    pub requires_scopes: &'static [&'static str],
}

/// One key argument of a generated Federation entity resolver.
pub struct RootEntityKeyArgument {
    /// GraphQL argument name.
    pub name: &'static str,
    /// `<ArgumentType as InputType>::federation_fields`.
    pub federation_fields: fn() -> Option<String>,
}

/// One generated Federation entity resolver.
pub struct RootEntityKey {
    /// `<EntityType as OutputType>::type_name`.
    pub type_name: fn() -> Cow<'static, str>,
    /// `<EntityType as OutputType>::create_type_info`.
    pub type_info: fn(&mut Registry) -> String,
    /// Key arguments in declaration order.
    pub arguments: &'static [RootEntityKeyArgument],
}

/// A started root field, or `None` when the root does not define it.
pub type RootResolution<'a> = ServerResult<Option<BoxFuture<'a, ServerResult<Option<Value>>>>>;

/// Static description and dispatch of one generated root object.
pub trait GeneratedRootObject: OutputType + Sized {
    /// GraphQL type name.
    const NAME: &'static str;
    /// Fields in declaration order.
    const FIELDS: &'static [RootField];
    /// Federation entity resolvers in declaration order.
    const ENTITIES: &'static [RootEntityKey];

    /// Parse the selected field's arguments, in declaration order, and start
    /// its resolver.
    fn start<'a>(&'a self, ctx: &'a Context<'a>) -> RootResolution<'a>;
}

/// Static description of one generated subscription root.
pub trait GeneratedSubscriptionRoot: SubscriptionType + Sized {
    /// GraphQL type name.
    const NAME: &'static str;
    /// Fields in declaration order.
    const FIELDS: &'static [RootField];
}

const DEFAULT_CACHE_CONTROL: CacheControl = CacheControl {
    public: true,
    max_age: 0,
};

/// Register a generated root object as `#[Object]` would.
pub fn create_type_info<T: GeneratedRootObject>(registry: &mut Registry) -> String {
    let ty = registry.create_output_type::<T, _>(MetaTypeId::Object, |registry| {
        let fields = meta_fields(registry, T::FIELDS);
        meta_object(T::NAME, std::any::type_name::<T>(), fields, false)
    });
    register_entities(registry, T::ENTITIES);
    ty
}

/// Register a generated subscription root as `#[Subscription]` would.
pub fn create_subscription_type_info<T: GeneratedSubscriptionRoot>(
    registry: &mut Registry,
) -> String {
    registry.create_subscription_type::<T, _>(|registry| {
        let fields = meta_fields(registry, T::FIELDS);
        meta_object(T::NAME, std::any::type_name::<T>(), fields, true)
    })
}

fn meta_fields(registry: &mut Registry, fields: &[RootField]) -> IndexMap<String, MetaField> {
    fields
        .iter()
        .map(|field| (field.name.to_owned(), meta_field(registry, field)))
        .collect()
}

/// An object entry with the attribute macros' defaults.
pub(super) fn meta_object(
    name: &'static str,
    rust_typename: &'static str,
    fields: IndexMap<String, MetaField>,
    is_subscription: bool,
) -> MetaType {
    MetaType::Object {
        name: name.to_owned(),
        description: None,
        fields,
        cache_control: DEFAULT_CACHE_CONTROL,
        extends: false,
        shareable: false,
        resolvable: true,
        inaccessible: false,
        interface_object: false,
        tags: Vec::new(),
        keys: None,
        visible: None,
        is_subscription,
        rust_typename: Some(rust_typename),
        directive_invocations: Vec::new(),
        requires_scopes: Vec::new(),
    }
}

/// Register every entity type, then the Federation key of each resolver.
fn register_entities(registry: &mut Registry, entities: &[RootEntityKey]) {
    for entity in entities {
        (entity.type_info)(registry);
    }
    for entity in entities {
        let keys = entity
            .arguments
            .iter()
            .map(|argument| match (argument.federation_fields)() {
                Some(fields) => format!("{} {fields}", argument.name),
                None => argument.name.to_owned(),
            })
            .collect::<Vec<_>>()
            .join(" ");
        registry.add_keys(&(entity.type_name)(), &keys);
    }
}

pub(super) fn meta_field(registry: &mut Registry, field: &RootField) -> MetaField {
    MetaField {
        name: field.name.to_owned(),
        description: field.description.map(ToOwned::to_owned),
        args: field
            .arguments
            .iter()
            .map(|argument| (argument.name.to_owned(), meta_argument(registry, argument)))
            .collect(),
        ty: (field.type_info)(registry),
        deprecation: Deprecation::NoDeprecated,
        cache_control: DEFAULT_CACHE_CONTROL,
        external: false,
        provides: None,
        requires: None,
        shareable: false,
        inaccessible: false,
        tags: Vec::new(),
        override_from: None,
        visible: if field.hidden { Some(|_| false) } else { None },
        compute_complexity: None,
        directive_invocations: directives(registry, field.directives),
        requires_scopes: field
            .requires_scopes
            .iter()
            .map(|scopes| (*scopes).to_owned())
            .collect(),
    }
}

fn meta_argument(registry: &mut Registry, argument: &RootArgument) -> MetaInputValue {
    MetaInputValue {
        name: argument.name.to_owned(),
        description: argument.description.map(ToOwned::to_owned),
        ty: (argument.type_info)(registry),
        deprecation: Deprecation::NoDeprecated,
        default_value: None,
        visible: None,
        inaccessible: false,
        tags: Vec::new(),
        is_secret: argument.secret,
        directive_invocations: directives(registry, argument.directives),
    }
}

fn directives(
    registry: &mut Registry,
    directives: &[RootDirective],
) -> Vec<MetaDirectiveInvocation> {
    directives
        .iter()
        .map(|directive| directive(registry))
        .collect()
}

/// Resolve the selected field, or `None` when the root does not define it.
pub async fn resolve_field<T: GeneratedRootObject>(
    root: &T,
    ctx: &Context<'_>,
) -> ServerResult<Option<Value>> {
    match root.start(ctx)? {
        Some(field) => field.await,
        None => Ok(None),
    }
}

/// Parse one field argument, reporting a failure at the field's response path.
pub fn argument<T: InputType>(ctx: &Context<'_>, name: &str) -> ServerResult<T> {
    match ctx.param_value::<T>(name, None) {
        Ok((_, value)) => Ok(value),
        Err(error) => Err(ctx.set_error_path(error)),
    }
}

/// Run a generated resolver and resolve its value against the selection set.
pub fn resolve<'a, T, F>(
    ctx: &'a Context<'a>,
    resolver: F,
) -> BoxFuture<'a, ServerResult<Option<Value>>>
where
    T: OutputType + 'a,
    F: Future<Output = async_graphql::Result<T>> + Send + 'a,
{
    Box::pin(async move {
        let value = resolver
            .await
            .map_err(|error| ctx.set_error_path(error.into_server_error(ctx.item.pos)))?;
        let ctx_obj = ctx.with_selection_set(&ctx.item.node.selection_set);
        OutputType::resolve(&value, &ctx_obj, ctx.item)
            .await
            .map(Some)
    })
}

/// Parse one subscription field argument without attaching the error path yet;
/// [`subscription_stream`] applies `ctx.set_error_path` uniformly on failure.
pub fn subscription_argument<T: InputType>(ctx: &Context<'_>, name: &str) -> ServerResult<T> {
    ctx.param_value::<T>(name, None).map(|(_, value)| value)
}

trait ErasedSubscriptionItem: Send + Sync {
    fn resolve_erased<'a>(
        &'a self,
        ctx: &'a ContextSelectionSet<'a>,
        field: &'a Positioned<Field>,
    ) -> BoxFuture<'a, ServerResult<Value>>;
}

impl<T: OutputType> ErasedSubscriptionItem for T {
    fn resolve_erased<'a>(
        &'a self,
        ctx: &'a ContextSelectionSet<'a>,
        field: &'a Positioned<Field>,
    ) -> BoxFuture<'a, ServerResult<Value>> {
        Box::pin(OutputType::resolve(self, ctx, field))
    }
}

type ErasedItemStream<'a> = BoxStream<'a, Box<dyn ErasedSubscriptionItem>>;
type OpenSubscription<'a> = BoxFuture<'a, ServerResult<ErasedItemStream<'a>>>;

/// Run a generated subscription resolver and turn its item stream into
/// GraphQL responses, matching `#[async_graphql::Subscription]`.
pub fn subscription_stream<'a, 'ctx, T, S, F, Start>(
    ctx: &'a Context<'ctx>,
    parent_type: &'static str,
    start: Start,
) -> BoxStream<'a, Response>
where
    T: OutputType + 'static,
    S: Stream<Item = T> + Send + 'a,
    F: Future<Output = async_graphql::Result<S>> + Send + 'a,
    Start: FnOnce() -> ServerResult<F> + Send + 'a,
{
    let open: OpenSubscription<'a> = Box::pin(async move {
        let field_name = ctx.item.node.response_key().node.clone();
        let stream = match start() {
            Ok(fut) => fut.await.map_err(|err| {
                err.into_server_error(ctx.item.pos)
                    .with_path(vec![PathSegment::Field(field_name.to_string())])
            }),
            Err(err) => Err(err),
        }
        .map_err(|err| ctx.set_error_path(err))?;
        Ok(
            Box::pin(stream.map(|item| Box::new(item) as Box<dyn ErasedSubscriptionItem>))
                as ErasedItemStream<'a>,
        )
    });
    run_subscription_stream(ctx, parent_type, T::qualified_type_name(), open)
}

fn run_subscription_stream<'a, 'ctx>(
    ctx: &'a Context<'ctx>,
    parent_type: &'static str,
    return_type: String,
    open: OpenSubscription<'a>,
) -> BoxStream<'a, Response> {
    let stream = stream::once(async move {
        let field_name = ctx.item.node.response_key().node.clone();
        let field = Arc::new(ctx.item.clone());
        let stream = open.await?;
        let schema_env = ctx.schema_env.clone();
        let query_env = ctx.query_env.clone();
        let return_type = Arc::new(return_type);
        let stream = stream.then({
            let field_name = field_name.clone();
            move |msg| {
                let schema_env = schema_env.clone();
                let query_env = query_env.clone();
                let field = field.clone();
                let field_name = field_name.clone();
                let return_type = return_type.clone();
                async move {
                    let f = |execute_data: Option<Data>| {
                        let schema_env = schema_env.clone();
                        let query_env = query_env.clone();
                        async move {
                            let ctx_selection_set = query_env.create_context(
                                &schema_env,
                                Some(QueryPathNode {
                                    parent: None,
                                    segment: QueryPathSegment::Name(&field_name),
                                }),
                                &field.node.selection_set,
                                execute_data.as_ref(),
                            );
                            let parent_type = Cow::Borrowed(parent_type);
                            let ri = ResolveInfo {
                                path_node: ctx_selection_set
                                    .path_node
                                    .as_ref()
                                    .expect("subscription selection context has a path node"),
                                parent_type: &parent_type,
                                return_type: &return_type,
                                name: field.node.name.node.as_str(),
                                alias: field.node.alias.as_ref().map(|alias| alias.node.as_str()),
                                is_for_introspection: false,
                                field: &field.node,
                            };
                            let resolve_fut = async {
                                msg.resolve_erased(&ctx_selection_set, &field)
                                    .await
                                    .map(Some)
                            };
                            let mut resolve_fut = std::pin::pin!(resolve_fut);
                            let mut resp = query_env
                                .extensions
                                .resolve(ri, &mut resolve_fut)
                                .await
                                .map(|value| {
                                    let mut map = IndexMap::new();
                                    map.insert(field_name.clone(), value.unwrap_or_default());
                                    Response::new(Value::Object(map))
                                })
                                .unwrap_or_else(|err| Response::from_errors(vec![err]));
                            resp.errors
                                .extend(std::mem::take(&mut *query_env.errors.lock().unwrap()));
                            resp
                        }
                    };
                    ServerResult::Ok(
                        query_env
                            .extensions
                            .execute(query_env.operation_name.as_deref(), f)
                            .await,
                    )
                }
            }
        });
        ServerResult::Ok(stream)
    })
    .try_flatten()
    .map(|res| match res {
        Ok(resp) => resp,
        Err(err) => Response::from_errors(vec![err]),
    });
    Box::pin(stream)
}

/// A Federation `_entities` representation with a `__typename`.
#[derive(Clone, Copy)]
pub struct Representation<'a> {
    fields: &'a IndexMap<Name, Value>,
    typename: &'a str,
}

/// Read a Federation representation as `#[Object]` does: a value that is not
/// an object matches no entity, and an object without a string `__typename`
/// is an error.
pub fn representation<'a>(
    ctx: &Context<'_>,
    params: &'a Value,
) -> ServerResult<Option<Representation<'a>>> {
    let Value::Object(fields) = params else {
        return Ok(None);
    };
    let Some(Value::String(typename)) = fields.get("__typename") else {
        return Err(ServerError::new(
            r#""__typename" must be an existing string."#,
            Some(ctx.item.pos),
        ));
    };
    Ok(Some(Representation { fields, typename }))
}

impl Representation<'_> {
    /// Whether the representation names this entity type.
    pub fn names<T: OutputType>(&self) -> bool {
        self.typename == T::type_name()
    }

    /// One key value, or `None` when it is absent or does not parse.
    pub fn key<T: InputType>(&self, name: &str) -> Option<T> {
        self.fields
            .get(name)
            .and_then(|value| T::parse(Some(value.clone())).ok())
    }
}
