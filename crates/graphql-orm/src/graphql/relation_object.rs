//! Shared glue for the generated relation fields of an entity object.
//!
//! The relation derive used to put `#[async_graphql::ComplexObject]` on the
//! relation resolvers of an entity, or `#[async_graphql::Object]` on the
//! wrapper that `#[graphql_complex_object]` flattens. The derive now emits a
//! static field table and thin dispatch, as the generated roots do (see
//! [`root_object`](super::root_object)), and the helpers here do the rest, so
//! that glue is type-checked once, in this crate.
//!
//! The helpers reproduce what both attributes emit for the options generated
//! relation fields use: field `name` and `complexity`, and argument `name`.
//! Every other registry value is the attribute macro's default.
//!
//! Nothing here authorizes. Arguments are parsed before a resolver runs,
//! exactly as before. Every authentication, policy, visibility and residual
//! check is in the generated resolver and in [`relation_read`](super::relation_read).

use async_graphql::parser::types::{Field, VariableDefinition};
use async_graphql::registry::{MetaField, MetaTypeId, Registry};
use async_graphql::{
    ComplexObject, Context, OutputType, Positioned, ServerResult, Value, VisitorContext,
};

use super::orm::{PageInput, PaginationConfig, page_complexity_maximum};
use super::root_object::{RootField, RootResolution, meta_field, meta_object};

/// Computes the complexity of one selection of a field.
pub type RelationComplexity = fn(
    &VisitorContext<'_>,
    &[Positioned<VariableDefinition>],
    &Field,
    usize,
) -> ServerResult<usize>;

/// One generated relation or identity field.
pub struct RelationField {
    /// Name, description, arguments and type.
    pub field: RootField,
    /// Declared complexity, or `None` for async-graphql's default.
    pub complexity: Option<RelationComplexity>,
}

/// Static description and dispatch of an object's generated relation fields.
pub trait GeneratedRelationFields: Send + Sync {
    /// Fields in declaration order.
    const FIELDS: &'static [RelationField];

    /// Parse the selected field's arguments, in declaration order, and start
    /// its resolver.
    fn start<'a>(&'a self, ctx: &'a Context<'a>) -> RootResolution<'a>;
}

/// `ComplexObject::fields` as `#[ComplexObject]` would build it.
pub fn complex_fields<T: GeneratedRelationFields + ComplexObject>(
    registry: &mut Registry,
) -> Vec<(String, MetaField)> {
    relation_fields(registry, T::FIELDS)
}

/// Register a flattened relation wrapper as `#[Object]` would.
pub fn create_type_info<T: GeneratedRelationFields + OutputType>(
    registry: &mut Registry,
    name: &'static str,
) -> String {
    registry.create_output_type::<T, _>(MetaTypeId::Object, |registry| {
        let fields = relation_fields(registry, T::FIELDS).into_iter().collect();
        meta_object(name, std::any::type_name::<T>(), fields, false)
    })
}

fn relation_fields(registry: &mut Registry, fields: &[RelationField]) -> Vec<(String, MetaField)> {
    fields
        .iter()
        .map(|field| {
            let mut meta = meta_field(registry, &field.field);
            meta.compute_complexity = field.complexity;
            (field.field.name.to_owned(), meta)
        })
        .collect()
}

/// Complexity of a to-one relation.
pub fn to_one_complexity(
    _: &VisitorContext<'_>,
    _: &[Positioned<VariableDefinition>],
    _: &Field,
    child_complexity: usize,
) -> ServerResult<usize> {
    Ok(2 + child_complexity)
}

/// Complexity of a to-many relation: the requested page size, capped at the
/// largest page any database serves, times the complexity of one record.
pub fn to_many_complexity(
    ctx: &VisitorContext<'_>,
    variables: &[Positioned<VariableDefinition>],
    field: &Field,
    child_complexity: usize,
    page_argument: &str,
) -> ServerResult<usize> {
    let page: Option<PageInput> = ctx.param_value(variables, field, page_argument, None)?;
    let requested = page
        .as_ref()
        .and_then(|page| page.limit)
        .unwrap_or(PaginationConfig::DEFAULT_LIMIT);
    let capped = requested.max(0).min(page_complexity_maximum());
    Ok(2 + (capped as usize).saturating_mul(child_complexity))
}

/// Resolve the selected field, or `None` when it is not a generated one.
pub async fn resolve_field<T: GeneratedRelationFields>(
    object: &T,
    ctx: &Context<'_>,
) -> ServerResult<Option<Value>> {
    match object.start(ctx)? {
        Some(field) => field.await,
        None => Ok(None),
    }
}
