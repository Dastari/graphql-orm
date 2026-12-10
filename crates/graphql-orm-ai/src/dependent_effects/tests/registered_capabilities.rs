use graphql_orm::graphql::orm::AiMutationExecutionPolicy::{
    self, ApprovalRequired, Automatic, Prohibited,
};
use graphql_orm_operation_catalog::{
    GeneratedGraphqlOperationCategory::{self, Delete, Update},
    GraphqlEntitySemanticMetadata, GraphqlOperationCatalog, GraphqlOperationKind,
    GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog, GraphqlSemanticClassification,
    GraphqlSemanticExport, GraphqlSemanticFieldMetadata, GraphqlSemanticOperationDescriptor,
    GraphqlSemanticOperationSource, GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
};

use crate::{
    AiError, AiGeneratedGraphqlTargetPolicyBinding, AiGeneratedGraphqlTargetPolicySet,
    AiGraphqlMutationCapabilityCatalog, AiGraphqlQueryCapabilityLimits, AiToolCatalog, AiToolId,
};

use super::super::{AiDependentEffect, AiDependentEffectPolicy, permit_generated_mutation};
use super::{policy, target};

const SDL: &str = r#"
    schema { query: Query, mutation: Mutation }
    type Query { Probe: String! }
    type Mutation {
      DeleteFolder(id: ID!): Folder
      DeleteDocument(id: ID!): Document
      UpdateDocument(id: ID!): Document
    }
    type Folder { id: String!, name: String! }
    type Document { id: String!, title: String! }
"#;

pub(crate) fn entity(name: &str, field: &str) -> GraphqlEntitySemanticMetadata {
    let scalar = |field_name: &str| GraphqlSemanticFieldMetadata {
        field_name: field_name.to_owned(),
        description: format!("Reviewed public {field_name}."),
        type_ref: GraphqlSemanticTypeRef::named("String", GraphqlSemanticTypeKind::Scalar, false),
        selectable: true,
        filter_operators: Vec::new(),
        filter_input: None,
        sortable: false,
        groupable: false,
        aggregate_operators: Vec::new(),
        aggregate_value_kind: None,
        relationship: None,
        classification: GraphqlSemanticClassification::Internal,
        export: GraphqlSemanticExport::Exportable,
        has_field_policy: false,
    };
    GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: name.to_owned(),
        description: format!("A reviewed {name} record."),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![scalar("id"), scalar(field)].into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    }
}

/// A mutation root carrying the generated category and entity the
/// ORM records for its own delete and update roots.
pub(crate) fn generated(
    field: &str,
    entity: &str,
    category: GeneratedGraphqlOperationCategory,
    policy: AiMutationExecutionPolicy,
) -> GraphqlSemanticOperationDescriptor {
    let mut operation = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Mutation,
        field,
        format!("Apply {field} to one reviewed record."),
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "id".to_owned(),
            description: "Exact public record identity.".to_owned(),
            type_ref: GraphqlSemanticTypeRef::named("ID", GraphqlSemanticTypeKind::Scalar, false),
        }],
        GraphqlSemanticTypeRef::named(entity, GraphqlSemanticTypeKind::Object, true),
        true,
    )
    .expect("mutation semantics");
    operation.source = GraphqlSemanticOperationSource::Generated;
    operation.generated_category = Some(category);
    operation.generated_entity_name = Some(entity.to_owned());
    operation
        .with_ai_mutation_execution(policy)
        .expect("classified mutation")
}

struct Registered {
    catalog: AiToolCatalog,
    targets: AiGeneratedGraphqlTargetPolicySet,
    delete_folder: AiToolId,
    update_document: AiToolId,
}

fn registered(document_delete: AiMutationExecutionPolicy, admit: bool) -> Registered {
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [entity("Folder", "name"), entity("Document", "title")],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [
            generated("DeleteFolder", "Folder", Delete, Automatic),
            generated("DeleteDocument", "Document", Delete, document_delete),
            generated("UpdateDocument", "Document", Update, Automatic),
        ],
    )
    .expect("semantic catalogue");
    let mutations = AiGraphqlMutationCapabilityCatalog::compile(
        "records",
        target(),
        SDL,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("mutation capabilities");
    let id = |field: &str| {
        mutations
            .capabilities()
            .find(|capability| capability.field_name() == field)
            .expect("capability")
            .id()
            .clone()
    };
    let mut binding = AiGeneratedGraphqlTargetPolicyBinding::new(
        target(),
        mutations.finished_schema_fingerprint(),
        semantics.fingerprint.clone(),
    )
    .expect("target binding");
    if admit {
        binding = binding
            .allow_automatic_mutations()
            .allow_approval_required_mutations();
    }
    let mut targets = AiGeneratedGraphqlTargetPolicySet::new();
    targets.bind(binding).expect("bound target");
    let mut catalog = AiToolCatalog::new();
    catalog
        .register_mutation_capability_catalog(&mutations)
        .expect("registered mutations");
    Registered {
        delete_folder: id("DeleteFolder"),
        update_document: id("UpdateDocument"),
        catalog,
        targets,
    }
}

fn decide(
    registered: &Registered,
    policy: Option<&AiDependentEffectPolicy>,
    capability_id: &AiToolId,
) -> Result<(), AiError> {
    permit_generated_mutation(
        policy,
        &registered.catalog,
        &registered.targets,
        capability_id,
        Automatic,
    )
}

#[test]
fn an_installed_policy_gates_registered_generated_deletes_only() {
    let registered = registered(Automatic, true);
    let undeclared = AiDependentEffectPolicy::new();
    // No installed policy: every mutation passes, as before.
    assert!(decide(&registered, None, &registered.delete_folder).is_ok());
    // Installed: an undeclared delete root is refused, and a mutation
    // that is not a delete is untouched.
    assert!(matches!(
        decide(&registered, Some(&undeclared), &registered.delete_folder),
        Err(AiError::Forbidden)
    ));
    assert!(decide(&registered, Some(&undeclared), &registered.update_document).is_ok());
    assert!(matches!(
        decide(
            &registered,
            Some(&undeclared),
            &AiToolId::parse("records.unregistered").expect("id"),
        ),
        Err(AiError::Forbidden)
    ));
}

#[test]
fn a_declared_delete_follows_the_dependent_entitys_registered_policy() {
    let cascade = policy([AiDependentEffect::delete("Document").expect("effect")]);
    let set_null = policy([AiDependentEffect::set_null("Document", "folderId").expect("effect")]);

    let allowed = registered(Automatic, true);
    assert!(decide(&allowed, Some(&cascade), &allowed.delete_folder).is_ok());
    assert!(decide(&allowed, Some(&set_null), &allowed.delete_folder).is_ok());

    // The dependent's own delete needs approval; the automatic root
    // cannot cascade into it.
    let supervised = registered(ApprovalRequired, true);
    assert!(matches!(
        decide(&supervised, Some(&cascade), &supervised.delete_folder),
        Err(AiError::Forbidden)
    ));
    // Its update is still automatic, so a set-null is allowed.
    assert!(decide(&supervised, Some(&set_null), &supervised.delete_folder).is_ok());

    // The dependent's own delete is prohibited, so it is not a
    // registered capability at all.
    let prohibited = registered(Prohibited, true);
    assert!(matches!(
        decide(&prohibited, Some(&cascade), &prohibited.delete_folder),
        Err(AiError::Forbidden)
    ));

    // Registered but not admitted by the generated target policy.
    let disabled = registered(Automatic, false);
    assert!(matches!(
        decide(&disabled, Some(&cascade), &disabled.delete_folder),
        Err(AiError::Forbidden)
    ));
}
