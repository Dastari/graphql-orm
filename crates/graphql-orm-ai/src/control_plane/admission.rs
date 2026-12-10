use async_graphql_parser::types::{ExecutableDocument, OperationType, Selection, SelectionSet};

use crate::AiToolOperationKind;

use super::is_ai_control_plane_root_field;

/// Federation service fields that are never tool operations.
const FEDERATION_SERVICE_FIELDS: &[&str] = &["_service", "_entities"];

/// Returns whether a GraphQL document must be refused as a tool document.
///
/// The document is refused when it does not parse, spreads an undefined
/// fragment, or selects, at any depth and through any fragment, an AI
/// control-plane field name, an introspection field other than `__typename`,
/// or a federation service field (`_service`, `_entities`). Control-plane
/// names are refused below the root too, so a host that nests an AI root
/// under another field cannot expose it.
pub(crate) fn document_invokes_control_plane(document: &str) -> bool {
    let Ok(document) = async_graphql_parser::parse_query(document) else {
        return true;
    };
    let mut selection_sets = document
        .operations
        .iter()
        .map(|(_, operation)| &operation.node.selection_set.node)
        .collect::<Vec<_>>();
    selection_sets.extend(
        document
            .fragments
            .values()
            .map(|fragment| &fragment.node.selection_set.node),
    );
    selection_sets
        .into_iter()
        .any(|selection_set| selection_set_is_refused(&document, selection_set))
}

fn selection_set_is_refused(document: &ExecutableDocument, selection_set: &SelectionSet) -> bool {
    selection_set
        .items
        .iter()
        .any(|selection| match &selection.node {
            Selection::Field(field) => {
                let name = field.node.name.node.as_str();
                (name.starts_with("__") && name != "__typename")
                    || FEDERATION_SERVICE_FIELDS.contains(&name)
                    || is_ai_control_plane_root_field(name)
                    || selection_set_is_refused(document, &field.node.selection_set.node)
            }
            Selection::InlineFragment(fragment) => {
                selection_set_is_refused(document, &fragment.node.selection_set.node)
            }
            // Every defined fragment is checked on its own; an undefined one
            // cannot be validated and is refused.
            Selection::FragmentSpread(spread) => !document
                .fragments
                .contains_key(&spread.node.fragment_name.node),
        })
}

/// Returns whether a static tool document contains exactly one named
/// operation whose type is the declared kind and whose name is the contract's
/// operation name.
pub(crate) fn document_has_exact_operation(
    document: &str,
    kind: AiToolOperationKind,
    operation_name: &str,
) -> bool {
    let Ok(document) = async_graphql_parser::parse_query(document) else {
        return false;
    };
    let mut operations = document.operations.iter();
    let Some((Some(name), operation)) = operations.next() else {
        return false;
    };
    operations.next().is_none()
        && name.as_str() == operation_name
        && matches!(
            (operation.node.ty, kind),
            (OperationType::Query, AiToolOperationKind::Query)
                | (OperationType::Mutation, AiToolOperationKind::Mutation)
                | (
                    OperationType::Subscription,
                    AiToolOperationKind::Subscription
                )
        )
}
