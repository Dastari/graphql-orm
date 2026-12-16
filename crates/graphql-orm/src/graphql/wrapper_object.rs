//! Shared output-object glue for the generated wrapper types.
//!
//! The entity derives emit seven plain wrapper objects per entity (edges,
//! connections, mutation results, change events, bulk results and authorized
//! scan pages). They used to derive `async_graphql::SimpleObject`, whose
//! expansion type-checks one nested `async` resolver arm per field in the host
//! crate. The derives now emit thin `OutputType`/`ContainerType`/`ObjectType`
//! impls that pass a static field table to the helpers below, so that glue is
//! type-checked once, here.
//!
//! The helpers reproduce what the `SimpleObject` derive emits for a struct
//! with only `name`, `rename_fields`, field `name` and doc comments: the same
//! registry entry and the same field resolution. These types carry no guards,
//! visibility, federation or complexity attributes, and no authorization runs
//! in them; their fields are already-authorized values.
//!
//! Ordinary entity objects use the same registration and authorize each
//! selected field before handing its value to async-graphql.
//!
//! Reached by generated code through this absolute path only.

use async_graphql::parser::types::Field;
use async_graphql::registry::{Deprecation, MetaField, MetaType, MetaTypeId, Registry};
use async_graphql::{
    CacheControl, Context, ContextSelectionSet, OutputType, Positioned, ServerResult, Value,
};
use futures::future::BoxFuture;

/// One output field of a generated wrapper object.
pub struct WrapperField {
    /// GraphQL field name after the type's rename rule.
    pub name: &'static str,
    /// Field description from the field's doc comment, as the derive trims it.
    pub description: Option<&'static str>,
    /// `<FieldType as OutputType>::create_type_info`.
    pub type_info: fn(&mut Registry) -> String,
}

/// Register a generated wrapper object as `SimpleObject` would.
///
/// `T` is the wrapper type itself; its Rust type name is recorded exactly as
/// the derive records `Self`.
pub fn create_type_info<T: OutputType + ?Sized>(
    registry: &mut Registry,
    name: &'static str,
    description: Option<&'static str>,
    fields: &[WrapperField],
) -> String {
    registry.create_output_type::<T, _>(MetaTypeId::Object, |registry| MetaType::Object {
        name: name.to_owned(),
        description: description.map(ToString::to_string),
        fields: {
            let mut map = async_graphql::indexmap::IndexMap::new();
            for field in fields {
                map.insert(
                    field.name.to_owned(),
                    MetaField {
                        name: field.name.to_owned(),
                        description: field.description.map(ToString::to_string),
                        args: Default::default(),
                        ty: (field.type_info)(registry),
                        deprecation: Deprecation::NoDeprecated,
                        cache_control: CacheControl {
                            public: true,
                            max_age: 0,
                        },
                        external: false,
                        provides: None,
                        requires: None,
                        shareable: false,
                        inaccessible: false,
                        tags: Vec::new(),
                        override_from: None,
                        visible: None,
                        compute_complexity: None,
                        directive_invocations: Vec::new(),
                        requires_scopes: Vec::new(),
                    },
                );
            }
            map
        },
        cache_control: CacheControl {
            public: true,
            max_age: 0,
        },
        extends: false,
        shareable: false,
        resolvable: true,
        inaccessible: false,
        interface_object: false,
        tags: Vec::new(),
        keys: None,
        visible: None,
        is_subscription: false,
        rust_typename: Some(std::any::type_name::<T>()),
        directive_invocations: Vec::new(),
        requires_scopes: Vec::new(),
    })
}

/// A wrapper field value resolved through its own `OutputType`.
///
/// Object-safe, so generated code hands field references to the shared
/// resolver without a per-field `async` body.
pub trait WrapperFieldValue: Send + Sync {
    /// `OutputType::resolve` of the value.
    fn resolve_value<'a>(
        &'a self,
        ctx: &'a ContextSelectionSet<'a>,
        field: &'a Positioned<Field>,
    ) -> BoxFuture<'a, ServerResult<Value>>;
}

impl<T: OutputType> WrapperFieldValue for T {
    fn resolve_value<'a>(
        &'a self,
        ctx: &'a ContextSelectionSet<'a>,
        field: &'a Positioned<Field>,
    ) -> BoxFuture<'a, ServerResult<Value>> {
        Box::pin(T::resolve(self, ctx, field))
    }
}

/// The value of the first field whose GraphQL name is the selected one.
///
/// Fields are listed in declaration order, which is the order the derive
/// compares them in.
pub fn select<'a>(
    ctx: &Context<'_>,
    fields: &[(&'static str, &'a dyn WrapperFieldValue)],
) -> Option<&'a dyn WrapperFieldValue> {
    let selected = ctx.item.node.name.node.as_str();
    fields
        .iter()
        .find(|(name, _)| *name == selected)
        .map(|(_, value)| *value)
}

/// Resolve the selected field value, or `None` when the field is not one of
/// the wrapper's own, as `ContainerType::resolve_field` of the derive does.
pub async fn resolve_field(
    ctx: &Context<'_>,
    value: Option<&dyn WrapperFieldValue>,
) -> ServerResult<Option<Value>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let ctx_obj = ctx.with_selection_set(&ctx.item.node.selection_set);
    value.resolve_value(&ctx_obj, ctx.item).await.map(Some)
}

/// Read policy for a stored field on an ordinary generated entity object.
#[derive(Clone, Copy)]
pub struct ScalarFieldPolicy {
    /// Entity name used by the field policy provider.
    pub entity: &'static str,
    /// GraphQL field name, before any query alias.
    pub field: &'static str,
    /// Explicit policy key, if declared.
    pub key: Option<&'static str>,
    /// Whether the field can be selected in a subscription.
    pub subscribable: bool,
}

impl ScalarFieldPolicy {
    /// Apply the same checks as the generated field getter, in the same order.
    ///
    /// The request's database is looked up by backend type; a schema whose
    /// backend serves several root sets refuses that lookup. Generated objects
    /// use [`Self::authorize_for`] with their own entity.
    pub async fn authorize<B: crate::graphql::orm::OrmBackend>(
        &self,
        ctx: &Context<'_>,
        record: &(dyn std::any::Any + Send + Sync),
    ) -> async_graphql::Result<()> {
        let db = crate::db::request_database::<B>(ctx)?;
        self.authorize_on(db, ctx, record).await
    }

    /// [`Self::authorize`] on the database of entity `E`.
    pub async fn authorize_for<E: 'static, B: crate::graphql::orm::OrmBackend>(
        &self,
        ctx: &Context<'_>,
        record: &(dyn std::any::Any + Send + Sync),
    ) -> async_graphql::Result<()> {
        let db = crate::db::request_entity_database::<E, B>(ctx)?;
        self.authorize_on(db, ctx, record).await
    }

    async fn authorize_on<B: crate::graphql::orm::OrmBackend>(
        &self,
        db: &crate::db::Database<B>,
        ctx: &Context<'_>,
        record: &(dyn std::any::Any + Send + Sync),
    ) -> async_graphql::Result<()> {
        if !self.subscribable
            && ctx.query_env.operation.node.ty
                == async_graphql::parser::types::OperationType::Subscription
        {
            return Err(async_graphql::Error::new(format!(
                "Field {}.{} is not available in subscriptions",
                self.entity, self.field,
            )));
        }
        db.ensure_readable_field(ctx, self.entity, self.field, self.key, Some(record))
            .await
            .map_err(crate::graphql::errors::graphql_error_from_callback)
    }
}

/// Authorization rule for one field on a generated entity object.
#[derive(Clone, Copy)]
pub enum ScalarFieldAuth {
    /// Stored scalar, spatial, or managed `RecordVersion` field.
    Field(ScalarFieldPolicy),
    /// Generated global `NodeId` field.
    NodeId {
        /// Entity name used by the field policy provider.
        entity: &'static str,
        /// Primary-key GraphQL field names disclosed by the `NodeId`.
        disclosed: &'static [&'static str],
    },
}

impl ScalarFieldAuth {
    /// Run the field's read authorization checks under `ctx`, on the
    /// request's database looked up by backend type (see
    /// [`ScalarFieldPolicy::authorize`]).
    pub async fn authorize<B: crate::graphql::orm::OrmBackend>(
        &self,
        ctx: &Context<'_>,
        record: &(dyn std::any::Any + Send + Sync),
    ) -> async_graphql::Result<()> {
        let db = crate::db::request_database::<B>(ctx)?;
        self.authorize_on(db, ctx, record).await
    }

    /// [`Self::authorize`] on the database of entity `E`.
    pub async fn authorize_for<E: 'static, B: crate::graphql::orm::OrmBackend>(
        &self,
        ctx: &Context<'_>,
        record: &(dyn std::any::Any + Send + Sync),
    ) -> async_graphql::Result<()> {
        let db = crate::db::request_entity_database::<E, B>(ctx)?;
        self.authorize_on(db, ctx, record).await
    }

    async fn authorize_on<B: crate::graphql::orm::OrmBackend>(
        &self,
        db: &crate::db::Database<B>,
        ctx: &Context<'_>,
        record: &(dyn std::any::Any + Send + Sync),
    ) -> async_graphql::Result<()> {
        match self {
            Self::Field(policy) => policy.authorize_on(db, ctx, record).await,
            Self::NodeId { entity, disclosed } => {
                crate::graphql::federation::authorize_node_id_fields(
                    db, ctx, entity, disclosed, record,
                )
                .await
            }
        }
    }
}

/// Either a borrowed field reference or an owned computed/validated field value.
pub enum ScalarValue<'a> {
    /// Zero-copy borrow of a stored field implementing `OutputType`.
    Borrowed(&'a dyn WrapperFieldValue),
    /// Owned value produced by validation, conversion, or encoding.
    Owned(Box<dyn WrapperFieldValue + 'a>),
}

impl ScalarValue<'_> {
    fn as_field_value(&self) -> &dyn WrapperFieldValue {
        match self {
            Self::Borrowed(value) => *value,
            Self::Owned(value) => &**value,
        }
    }
}

/// Static descriptor for one field on a generated entity object.
pub struct ScalarObjectField<T: ?Sized> {
    /// GraphQL field name.
    pub name: &'static str,
    /// Trimmed field description.
    pub description: Option<&'static str>,
    /// `<OutputType>::create_type_info` for this field.
    pub type_info: fn(&mut Registry) -> String,
    /// Authorization check run before reading the field.
    pub auth: ScalarFieldAuth,
    /// Field reader / validator.
    pub read: fn(&T) -> async_graphql::Result<ScalarValue<'_>>,
}

/// Static field table shared between `OutputType::create_type_info` and
/// `ContainerType::resolve_field` for plain generated entity objects.
pub trait GeneratedScalarObjectFields: Sized + 'static {
    /// Declared GraphQL fields of the entity in schema order.
    const FIELDS: &'static [ScalarObjectField<Self>];
}

/// Register a generated entity object from its static [`ScalarObjectField`] table.
pub fn create_scalar_type_info<T: OutputType + ?Sized>(
    registry: &mut Registry,
    name: &'static str,
    description: Option<&'static str>,
    fields: &[ScalarObjectField<T>],
) -> String {
    registry.create_output_type::<T, _>(MetaTypeId::Object, |registry| MetaType::Object {
        name: name.to_owned(),
        description: description.map(ToString::to_string),
        fields: {
            let mut map = async_graphql::indexmap::IndexMap::with_capacity(fields.len());
            for field in fields {
                map.insert(
                    field.name.to_owned(),
                    MetaField {
                        name: field.name.to_owned(),
                        description: field.description.map(ToString::to_string),
                        args: Default::default(),
                        ty: (field.type_info)(registry),
                        deprecation: Deprecation::NoDeprecated,
                        cache_control: CacheControl {
                            public: true,
                            max_age: 0,
                        },
                        external: false,
                        provides: None,
                        requires: None,
                        shareable: false,
                        inaccessible: false,
                        tags: Vec::new(),
                        override_from: None,
                        visible: None,
                        compute_complexity: None,
                        directive_invocations: Vec::new(),
                        requires_scopes: Vec::new(),
                    },
                );
            }
            map
        },
        cache_control: CacheControl {
            public: true,
            max_age: 0,
        },
        extends: false,
        shareable: false,
        resolvable: true,
        inaccessible: false,
        interface_object: false,
        tags: Vec::new(),
        keys: None,
        visible: None,
        is_subscription: false,
        rust_typename: Some(std::any::type_name::<T>()),
        directive_invocations: Vec::new(),
        requires_scopes: Vec::new(),
    })
}

/// Authorize and resolve the selected field of a generated entity object from
/// its static [`ScalarObjectField`] table without per-field async arms.
pub async fn resolve_scalar_object<B: crate::graphql::orm::OrmBackend, T: Send + Sync + 'static>(
    record: &T,
    ctx: &Context<'_>,
    fields: &[ScalarObjectField<T>],
) -> ServerResult<Option<Value>> {
    let selected = ctx.item.node.name.node.as_str();
    let Some(field) = fields.iter().find(|field| field.name == selected) else {
        return Ok(None);
    };
    let value = field
        .auth
        .authorize_for::<T, B>(ctx, record)
        .await
        .and_then(|()| (field.read)(record))
        .map_err(|error| ctx.set_error_path(error.into_server_error(ctx.item.pos)))?;
    let ctx_obj = ctx.with_selection_set(&ctx.item.node.selection_set);
    value
        .as_field_value()
        .resolve_value(&ctx_obj, ctx.item)
        .await
        .map(Some)
}

/// Authorize a generated field before reading or validating its value.
///
/// Map authorization and read errors to the selected response path before
/// handing a successful value to its GraphQL output type.
pub async fn resolve_scalar<B: crate::graphql::orm::OrmBackend, T: OutputType>(
    ctx: &Context<'_>,
    policy: ScalarFieldPolicy,
    record: &(dyn std::any::Any + Send + Sync),
    read: impl FnOnce() -> async_graphql::Result<T> + Send,
) -> ServerResult<Option<Value>> {
    let value = policy
        .authorize::<B>(ctx, record)
        .await
        .and_then(|()| read())
        .map_err(|error| ctx.set_error_path(error.into_server_error(ctx.item.pos)))?;
    let ctx_obj = ctx.with_selection_set(&ctx.item.node.selection_set);
    value.resolve(&ctx_obj, ctx.item).await.map(Some)
}

/// Validate a federation representation as `Object` does for a type with no entity resolvers.
pub fn find_unkeyed_entity(ctx: &Context<'_>, params: &Value) -> ServerResult<Option<Value>> {
    if let Value::Object(params) = params
        && !matches!(params.get("__typename"), Some(Value::String(_)))
    {
        return Err(async_graphql::ServerError::new(
            r#""__typename" must be an existing string."#,
            Some(ctx.item.pos),
        ));
    }
    Ok(None)
}

/// Internal authorization rule for generated entity objects that include
/// context-aware fields such as `derived_scalar`.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum ContextScalarFieldAuth {
    /// Stored scalar, spatial, or managed `RecordVersion` field.
    Field(ScalarFieldPolicy),
    /// Generated global `NodeId` field.
    NodeId {
        /// Entity name used by the field policy provider.
        entity: &'static str,
        /// Primary-key GraphQL field names disclosed by the `NodeId`.
        disclosed: &'static [&'static str],
    },
    /// Server-derived scalar field backed by referenced persisted columns.
    DerivedScalar {
        /// Entity name used by the field policy provider.
        entity: &'static str,
        /// GraphQL name of the derived field.
        field: &'static str,
        /// Explicit read policy key on the derived field, if any.
        key: Option<&'static str>,
        /// `(graphql_name, read_policy)` pairs for each referenced persisted column.
        sources: &'static [(&'static str, Option<&'static str>)],
    },
}

impl ContextScalarFieldAuth {
    /// Run the field's read authorization checks under `ctx`, preserving the
    /// exact evaluation order of generated getters.
    pub async fn authorize<B: crate::graphql::orm::OrmBackend>(
        &self,
        ctx: &Context<'_>,
        record: &(dyn std::any::Any + Send + Sync),
    ) -> async_graphql::Result<()> {
        self.refuse_in_subscription(ctx)?;
        let db = crate::db::request_database::<B>(ctx)?;
        self.authorize_on(db, ctx, record).await
    }

    /// [`Self::authorize`] on the database of entity `E`.
    pub async fn authorize_for<E: 'static, B: crate::graphql::orm::OrmBackend>(
        &self,
        ctx: &Context<'_>,
        record: &(dyn std::any::Any + Send + Sync),
    ) -> async_graphql::Result<()> {
        self.refuse_in_subscription(ctx)?;
        let db = crate::db::request_entity_database::<E, B>(ctx)?;
        self.authorize_on(db, ctx, record).await
    }

    /// A derived scalar is refused in subscriptions before any database
    /// lookup, as its generated getter does.
    fn refuse_in_subscription(&self, ctx: &Context<'_>) -> async_graphql::Result<()> {
        if let Self::DerivedScalar { entity, field, .. } = self
            && ctx.query_env.operation.node.ty
                == async_graphql::parser::types::OperationType::Subscription
        {
            return Err(async_graphql::Error::new(format!(
                "Field {entity}.{field} is not available in subscriptions",
            )));
        }
        Ok(())
    }

    async fn authorize_on<B: crate::graphql::orm::OrmBackend>(
        &self,
        db: &crate::db::Database<B>,
        ctx: &Context<'_>,
        record: &(dyn std::any::Any + Send + Sync),
    ) -> async_graphql::Result<()> {
        match self {
            Self::Field(policy) => policy.authorize_on(db, ctx, record).await,
            Self::NodeId { entity, disclosed } => {
                crate::graphql::federation::authorize_node_id_fields(
                    db, ctx, entity, disclosed, record,
                )
                .await
            }
            Self::DerivedScalar {
                entity,
                field,
                key,
                sources,
            } => {
                db.ensure_readable_field(ctx, entity, field, *key, Some(record))
                    .await
                    .map_err(crate::graphql::errors::graphql_error_from_callback)?;
                for &(src_api, src_policy) in *sources {
                    db.ensure_readable_field(ctx, entity, src_api, src_policy, Some(record))
                        .await
                        .map_err(crate::graphql::errors::graphql_error_from_callback)?;
                }
                Ok(())
            }
        }
    }
}

/// Static descriptor for one field on a context-aware generated entity object.
#[doc(hidden)]
pub struct ContextScalarObjectField<T: ?Sized> {
    /// GraphQL field name.
    pub name: &'static str,
    /// Trimmed field description.
    pub description: Option<&'static str>,
    /// `<OutputType>::create_type_info` for this field.
    pub type_info: fn(&mut Registry) -> String,
    /// Authorization check run before reading the field.
    pub auth: ContextScalarFieldAuth,
    /// Context-aware field reader / evaluator.
    pub read: for<'a> fn(&'a T, &Context<'_>) -> async_graphql::Result<ScalarValue<'a>>,
}

/// Static field table for plain generated entity objects with context-aware
/// fields such as `derived_scalar`.
#[doc(hidden)]
pub trait GeneratedContextScalarObjectFields: Sized + 'static {
    /// Declared GraphQL fields of the entity in schema order.
    const FIELDS: &'static [ContextScalarObjectField<Self>];
}

/// Register a generated entity object from its static [`ContextScalarObjectField`] table.
#[doc(hidden)]
pub fn create_context_scalar_type_info<T: OutputType + ?Sized>(
    registry: &mut Registry,
    name: &'static str,
    description: Option<&'static str>,
    fields: &[ContextScalarObjectField<T>],
) -> String {
    registry.create_output_type::<T, _>(MetaTypeId::Object, |registry| MetaType::Object {
        name: name.to_owned(),
        description: description.map(ToString::to_string),
        fields: {
            let mut map = async_graphql::indexmap::IndexMap::with_capacity(fields.len());
            for field in fields {
                map.insert(
                    field.name.to_owned(),
                    MetaField {
                        name: field.name.to_owned(),
                        description: field.description.map(ToString::to_string),
                        args: Default::default(),
                        ty: (field.type_info)(registry),
                        deprecation: Deprecation::NoDeprecated,
                        cache_control: CacheControl {
                            public: true,
                            max_age: 0,
                        },
                        external: false,
                        provides: None,
                        requires: None,
                        shareable: false,
                        inaccessible: false,
                        tags: Vec::new(),
                        override_from: None,
                        visible: None,
                        compute_complexity: None,
                        directive_invocations: Vec::new(),
                        requires_scopes: Vec::new(),
                    },
                );
            }
            map
        },
        cache_control: CacheControl {
            public: true,
            max_age: 0,
        },
        extends: false,
        shareable: false,
        resolvable: true,
        inaccessible: false,
        interface_object: false,
        tags: Vec::new(),
        keys: None,
        visible: None,
        is_subscription: false,
        rust_typename: Some(std::any::type_name::<T>()),
        directive_invocations: Vec::new(),
        requires_scopes: Vec::new(),
    })
}

/// Authorize and resolve the selected field of a context-aware generated entity object.
#[doc(hidden)]
pub async fn resolve_context_scalar_object<
    B: crate::graphql::orm::OrmBackend,
    T: Send + Sync + 'static,
>(
    record: &T,
    ctx: &Context<'_>,
    fields: &[ContextScalarObjectField<T>],
) -> ServerResult<Option<Value>> {
    let selected = ctx.item.node.name.node.as_str();
    let Some(field) = fields.iter().find(|field| field.name == selected) else {
        return Ok(None);
    };
    let value = field
        .auth
        .authorize_for::<T, B>(ctx, record)
        .await
        .and_then(|()| (field.read)(record, ctx))
        .map_err(|error| ctx.set_error_path(error.into_server_error(ctx.item.pos)))?;
    let ctx_obj = ctx.with_selection_set(&ctx.item.node.selection_set);
    value
        .as_field_value()
        .resolve_value(&ctx_obj, ctx.item)
        .await
        .map(Some)
}
