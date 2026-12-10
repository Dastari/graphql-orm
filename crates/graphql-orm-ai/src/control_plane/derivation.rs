use async_graphql::{
    EmptyMutation, EmptySubscription, Object, ObjectType, Schema, SubscriptionType,
};
use async_graphql_parser::types::{OperationType, TypeKind, TypeSystemDefinition};

/// Placeholder query root used only to build a schema around a mutation or
/// subscription root during derivation.
struct DerivationQuery;

#[Object]
impl DerivationQuery {
    async fn derivation(&self) -> bool {
        false
    }
}

pub(super) fn query_root_fields<Q: ObjectType + 'static>(root: Q) -> Option<Vec<String>> {
    let sdl = Schema::build(root, EmptyMutation, EmptySubscription)
        .finish()
        .sdl();
    root_fields(&sdl, OperationType::Query)
}

pub(super) fn mutation_root_fields<M: ObjectType + 'static>(root: M) -> Option<Vec<String>> {
    let sdl = Schema::build(DerivationQuery, root, EmptySubscription)
        .finish()
        .sdl();
    root_fields(&sdl, OperationType::Mutation)
}

pub(super) fn subscription_root_fields<S: SubscriptionType + 'static>(
    root: S,
) -> Option<Vec<String>> {
    let sdl = Schema::build(DerivationQuery, EmptyMutation, root)
        .finish()
        .sdl();
    root_fields(&sdl, OperationType::Subscription)
}

fn root_fields(sdl: &str, kind: OperationType) -> Option<Vec<String>> {
    let document = async_graphql_parser::parse_schema(sdl).ok()?;
    let declared = document
        .definitions
        .iter()
        .find_map(|definition| match definition {
            TypeSystemDefinition::Schema(schema) => match kind {
                OperationType::Query => schema.node.query.as_ref(),
                OperationType::Mutation => schema.node.mutation.as_ref(),
                OperationType::Subscription => schema.node.subscription.as_ref(),
            }
            .map(|name| name.node.to_string()),
            _ => None,
        });
    let root_type = declared.unwrap_or_else(|| kind.to_string());
    let root_type = match root_type.as_str() {
        "query" => "Query".to_owned(),
        "mutation" => "Mutation".to_owned(),
        "subscription" => "Subscription".to_owned(),
        _ => root_type,
    };
    let fields = document
        .definitions
        .iter()
        .find_map(|definition| match definition {
            TypeSystemDefinition::Type(ty) if ty.node.name.node.as_str() == root_type => {
                match &ty.node.kind {
                    TypeKind::Object(object) => Some(
                        object
                            .fields
                            .iter()
                            .map(|field| field.node.name.node.to_string())
                            .collect::<Vec<_>>(),
                    ),
                    _ => None,
                }
            }
            _ => None,
        })?;
    (!fields.is_empty()).then_some(fields)
}
