//! Composition keeps the host-only input members of publicly equal copies.

use super::*;

fn member(input_type: &str, field_name: &str) -> GraphqlGeneratedInputMember {
    let kind = if input_type.starts_with("Create") {
        GraphqlGeneratedInputKind::Create
    } else if input_type.starts_with("Update") {
        GraphqlGeneratedInputKind::Update
    } else {
        GraphqlGeneratedInputKind::Where
    };
    GraphqlGeneratedInputMember {
        kind,
        input_type: input_type.into(),
        field_name: field_name.into(),
        type_ref: if kind == GraphqlGeneratedInputKind::Where {
            GraphqlSemanticTypeRef::named(
                "StringFilterInput",
                GraphqlSemanticTypeKind::Object,
                true,
            )
        } else {
            filter_scalar("String", true)
        },
        required: false,
        filter_input: None,
    }
}

fn filter_operator(
    graphql_name: &str,
    operator: GraphqlSemanticFilterOperator,
    scalar: &str,
) -> GraphqlSemanticFilterInputOperator {
    GraphqlSemanticFilterInputOperator {
        graphql_name: graphql_name.into(),
        operator,
        operand_type: filter_scalar(scalar, true),
    }
}

/// Deliberately not in canonical operator order.
fn filter_contract() -> GraphqlSemanticFilterInputMetadata {
    GraphqlSemanticFilterInputMetadata {
        type_ref: member("RecordWhereInput", "hiddenTag").type_ref,
        value_type: filter_scalar("String", false),
        operators: vec![
            filter_operator("isNull", GraphqlSemanticFilterOperator::IsNull, "Boolean"),
            filter_operator("eq", GraphqlSemanticFilterOperator::Equal, "String"),
        ],
        input_objects: Vec::new(),
    }
}

fn record(members: Vec<GraphqlGeneratedInputMember>) -> GraphqlEntitySemanticMetadata {
    GraphqlEntitySemanticMetadata {
        entity_name: "Record".into(),
        description: "Public record.".into(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: Box::default(),
        label_fields: Vec::new(),
        record_version: None,
        generated_input_members: members,
    }
}

fn live() -> GraphqlEntitySemanticMetadata {
    record(vec![
        member("CreateRecordInput", "secretCode"),
        member("CreateRecordInput", "privateNote"),
        member("RecordWhereInput", "hiddenTag"),
    ])
}

fn deserialized(entity: &GraphqlEntitySemanticMetadata) -> GraphqlEntitySemanticMetadata {
    let decoded: GraphqlEntitySemanticMetadata =
        serde_json::from_value(serde_json::to_value(entity).unwrap()).unwrap();
    assert!(decoded.generated_input_members.is_empty());
    assert_eq!(&decoded, entity);
    decoded
}

/// Composes the copies through every public composition entry point.
fn compose_everywhere(
    copies: &[GraphqlEntitySemanticMetadata],
) -> Result<GraphqlSemanticCatalog, GraphqlSemanticError> {
    let operations = GraphqlOperationCatalog::compose([]);
    let descriptors = GraphqlSemanticCatalog::compose_descriptors(copies.to_vec(), []);
    let generated = GraphqlSemanticCatalog::compose(copies.to_vec(), &operations);
    let custom = GraphqlSemanticCatalog::compose_with_custom(copies.to_vec(), &operations, []);
    for other in [&generated, &custom] {
        assert_eq!(other, &descriptors);
        if let (Ok(other), Ok(expected)) = (other, &descriptors) {
            assert!(hidden(other) == hidden(expected));
        }
    }
    descriptors
}

fn hidden(catalog: &GraphqlSemanticCatalog) -> &[GraphqlGeneratedInputMember] {
    let [entity] = catalog.entities.as_slice() else {
        panic!("one composed entity expected");
    };
    &entity.generated_input_members
}

/// Members in coordinate order, for order-insensitive comparison.
fn sorted(members: &[GraphqlGeneratedInputMember]) -> Vec<GraphqlGeneratedInputMember> {
    let mut members = members.to_vec();
    members.sort_by(|left, right| {
        (&left.input_type, &left.field_name).cmp(&(&right.input_type, &right.field_name))
    });
    members
}

fn permutations(
    copies: [GraphqlEntitySemanticMetadata; 3],
) -> Vec<[GraphqlEntitySemanticMetadata; 3]> {
    [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ]
    .into_iter()
    .map(|order| order.map(|index| copies[index].clone()))
    .collect()
}

#[track_caller]
fn assert_conflict(copies: &[GraphqlEntitySemanticMetadata]) {
    let error = compose_everywhere(copies).expect_err("conflicting copies are refused");
    assert_eq!(error.message(), HIDDEN_MEMBER_CONFLICT);
    // The public entity is named; the undisclosed input members are not.
    assert_eq!(
        error.to_string(),
        format!("{HIDDEN_MEMBER_CONFLICT}: \"Record\"")
    );
}

#[test]
fn hidden_members_survive_composition_in_either_order() {
    let live = live();
    let public = deserialized(&live);
    for copies in [
        [public.clone(), live.clone()],
        [live.clone(), public.clone()],
    ] {
        let catalog = compose_everywhere(&copies).unwrap();
        // The producer's own order is kept, because diagnostics follow it.
        assert!(hidden(&catalog) == live.generated_input_members);
    }
}

#[test]
fn hidden_members_survive_three_copies_in_every_order() {
    let live = live();
    let public = deserialized(&live);
    for copies in permutations([public.clone(), public.clone(), live.clone()])
        .into_iter()
        .chain(permutations([public, live.clone(), live.clone()]))
    {
        let catalog = compose_everywhere(&copies).unwrap();
        assert!(hidden(&catalog) == live.generated_input_members);
    }
}

#[test]
fn copies_describing_different_inputs_are_combined() {
    let create = record(vec![member("CreateRecordInput", "secretCode")]);
    let update = record(vec![member("UpdateRecordInput", "secretCode")]);
    let filter = record(vec![member("RecordWhereInput", "hiddenTag")]);
    let expected =
        sorted(&[&create, &update, &filter].map(|copy| copy.generated_input_members[0].clone()));
    for copies in permutations([create, update, filter]) {
        let catalog = compose_everywhere(&copies).unwrap();
        assert!(sorted(hidden(&catalog)) == expected);
    }
}

#[test]
fn the_same_members_in_another_order_are_not_a_conflict() {
    let live = live();
    let mut reversed = live.clone();
    reversed.generated_input_members.reverse();
    for copies in [[live.clone(), reversed.clone()], [reversed, live.clone()]] {
        let catalog = compose_everywhere(&copies).unwrap();
        assert!(sorted(hidden(&catalog)) == sorted(&live.generated_input_members));
    }
}

#[test]
fn conflicting_copies_are_refused_in_every_order() {
    let live = live();
    let public = deserialized(&live);

    // One input listed with fewer, more or other members.
    let mut fewer = live.clone();
    fewer.generated_input_members.remove(1);
    let mut other = live.clone();
    other.generated_input_members[1].field_name = "otherNote".into();
    // One member with another type or requirement.
    let mut other_type = live.clone();
    other_type.generated_input_members[0].type_ref = filter_scalar("Int", true);
    let mut required = live.clone();
    required.generated_input_members[0].type_ref = filter_scalar("String", false);
    required.generated_input_members[0].required = true;

    for conflicting in [fewer, other, other_type, required] {
        // Each copy is valid alone, so only the disagreement is refused.
        compose_everywhere(std::slice::from_ref(&conflicting)).unwrap();
        assert_conflict(&[live.clone(), conflicting.clone()]);
        assert_conflict(&[conflicting.clone(), live.clone()]);
        for copies in permutations([public.clone(), live.clone(), conflicting]) {
            assert_conflict(&copies);
        }
    }
}

#[test]
fn a_supplied_filter_contract_fills_an_omitted_one() {
    let bare = record(vec![member("RecordWhereInput", "hiddenTag")]);
    let mut described = bare.clone();
    described.generated_input_members[0].filter_input = Some(filter_contract());
    let mut expected = filter_contract();
    expected.normalize();
    let mut canonical = bare.clone();
    canonical.generated_input_members[0].filter_input = Some(expected.clone());

    for copies in permutations([bare.clone(), described.clone(), canonical]) {
        let catalog = compose_everywhere(&copies).unwrap();
        assert_eq!(hidden(&catalog).len(), 1);
        assert_eq!(hidden(&catalog)[0].filter_input.as_ref(), Some(&expected));
    }

    let mut narrower = described.clone();
    narrower.generated_input_members[0]
        .filter_input
        .as_mut()
        .unwrap()
        .operators
        .truncate(1);
    for copies in permutations([bare, described, narrower]) {
        assert_conflict(&copies);
    }
}

#[test]
fn merging_never_hides_an_invalid_hidden_member() {
    let live = live();
    let public = deserialized(&live);
    let mut foreign = live.clone();
    foreign.generated_input_members[0].input_type = "CreateOtherInput".into();
    let mut repeated = live.clone();
    repeated
        .generated_input_members
        .push(live.generated_input_members[0].clone());
    for invalid in [foreign, repeated] {
        assert!(compose_everywhere(std::slice::from_ref(&invalid)).is_err());
        for copies in permutations([public.clone(), live.clone(), invalid.clone()])
            .into_iter()
            .chain(permutations([public.clone(), public.clone(), invalid]))
        {
            assert!(compose_everywhere(&copies).is_err());
        }
    }
}

#[test]
fn copies_without_hidden_members_and_public_output_are_unchanged() {
    let live = live();
    let public = deserialized(&live);
    let baseline = compose_everywhere(std::slice::from_ref(&public)).unwrap();
    let bytes = serde_json::to_vec(&baseline).unwrap();

    let empty = compose_everywhere(&[public.clone(), public.clone()]).unwrap();
    assert!(hidden(&empty).is_empty());

    for catalog in [
        empty,
        compose_everywhere(&[public.clone(), live.clone()]).unwrap(),
        compose_everywhere(&[live.clone(), public]).unwrap(),
        compose_everywhere(&[live]).unwrap(),
    ] {
        assert_eq!(catalog, baseline);
        assert_eq!(catalog.fingerprint, baseline.fingerprint);
        assert_eq!(format!("{catalog:?}"), format!("{baseline:?}"));
        assert_eq!(serde_json::to_vec(&catalog).unwrap(), bytes);
        assert_eq!(
            catalog.extension_payload().unwrap(),
            baseline.extension_payload().unwrap()
        );
        assert_eq!(
            catalog.compact_extension_payload().unwrap(),
            baseline.compact_extension_payload().unwrap()
        );
    }
}

#[test]
fn different_public_metadata_is_still_a_duplicate() {
    let live = live();
    let mut different = live.clone();
    different.description = "Another public record.".into();
    let error = compose_everywhere(&[live, different]).unwrap_err();
    assert_eq!(error.message(), "semantic entity ordering is not canonical");
}

struct RegisteredRecord;

fn typed(metadata: GraphqlEntitySemanticMetadata) -> GraphqlSemanticEntitySource {
    GraphqlSemanticEntitySource::of::<RegisteredRecord>(Box::leak(Box::new(metadata)))
}

fn untyped(metadata: GraphqlEntitySemanticMetadata) -> GraphqlSemanticEntitySource {
    GraphqlSemanticEntitySource {
        metadata: Box::leak(Box::new(metadata)),
        type_id: None,
        source_name: "ManualRoot",
    }
}

fn compose_sources(
    generated: &[GraphqlSemanticEntitySource],
    custom: &[GraphqlSemanticEntitySource],
) -> Result<GraphqlSemanticCatalog, GraphqlSemanticError> {
    GraphqlSemanticCatalog::compose_with_custom_sources(
        generated.iter().copied(),
        custom.iter().copied(),
        &GraphqlOperationCatalog::compose([]),
        [],
        |entity| entity,
    )
}

#[test]
fn schema_root_sources_keep_hidden_members_of_repeated_declarations() {
    let live = live();
    let public = deserialized(&live);
    let (typed_live, typed_public) = (typed(live.clone()), typed(public.clone()));
    let (manual_live, manual_public) = (untyped(live.clone()), untyped(public.clone()));
    for (generated, custom) in [
        // One Rust type described by a registered entity and by its host.
        (vec![typed_public], vec![typed_live]),
        (vec![typed_live], vec![typed_public]),
        // Manual metadata without a Rust identity, before and after a typed one.
        (vec![], vec![manual_public, typed_live]),
        (vec![], vec![manual_live, typed_public]),
        (vec![], vec![typed_public, manual_live]),
        (vec![], vec![typed_live, manual_public]),
        (vec![], vec![manual_public, manual_live, manual_public]),
        (vec![], vec![manual_live, typed_public, manual_live]),
    ] {
        let catalog = compose_sources(&generated, &custom).unwrap();
        assert!(hidden(&catalog) == live.generated_input_members);
    }
    let empty = compose_sources(&[], &[manual_public, typed_public]).unwrap();
    assert!(hidden(&empty).is_empty());
}

#[test]
fn schema_root_sources_with_conflicting_hidden_members_name_both_declarations() {
    let live = live();
    let mut fewer = live.clone();
    fewer.generated_input_members.remove(1);
    let public = untyped(deserialized(&live));
    let (live, fewer) = (typed(live), untyped(fewer));
    for custom in [
        vec![live, fewer],
        vec![fewer, live],
        vec![public, fewer, live],
        vec![live, public, fewer],
    ] {
        let error = compose_sources(&[], &custom).unwrap_err();
        assert_eq!(error.message(), HIDDEN_MEMBER_CONFLICT);
        let error = error.to_string();
        for expected in [
            "\"Record\"",
            "ManualRoot",
            std::any::type_name::<RegisteredRecord>(),
        ] {
            assert!(error.contains(expected), "{error}");
        }
        assert!(!error.contains("privateNote"), "{error}");
    }
}
