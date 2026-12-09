use graphql_orm::graphql::orm::AiMutationExecutionPolicy::{
    self, ApprovalRequired, Automatic, Prohibited,
};
use graphql_orm_operation_catalog::GeneratedGraphqlOperationCategory::{
    self, Create, Delete, DeleteMany, Update,
};

use crate::{AiError, GraphqlExecutionTargetId};

use super::evaluation::AiMutationFacts;
use super::{AiDependentEffect, AiDependentEffectPolicy, AiDependentEffectRefusal};

pub(crate) mod registered_capabilities;

pub(super) fn target() -> GraphqlExecutionTargetId {
    GraphqlExecutionTargetId::parse("records.graphql").expect("target")
}

fn facts<'a>(
    target_id: &'a GraphqlExecutionTargetId,
    entity: &'a str,
    category: GeneratedGraphqlOperationCategory,
    execution_policy: AiMutationExecutionPolicy,
) -> AiMutationFacts<'a> {
    AiMutationFacts {
        target_id,
        entity: Some(entity),
        category: Some(category),
        execution_policy,
        admitted: true,
    }
}

pub(super) fn policy(
    effects: impl IntoIterator<Item = AiDependentEffect>,
) -> AiDependentEffectPolicy {
    AiDependentEffectPolicy::new()
        .declare_delete(target(), "Folder", effects)
        .expect("declaration")
}

#[test]
fn a_delete_root_without_a_declaration_is_refused() {
    let target = target();
    let root = facts(&target, "Folder", Delete, Automatic);
    assert_eq!(
        AiDependentEffectPolicy::new().permits(root, [root].into_iter()),
        Err(AiDependentEffectRefusal::UndeclaredRoot)
    );
    // A declaration for another target or entity proves nothing here.
    let other = AiDependentEffectPolicy::new()
        .declare_delete(
            GraphqlExecutionTargetId::parse("other.graphql").expect("target"),
            "Folder",
            [],
        )
        .expect("declaration")
        .declare_delete(target.clone(), "Document", [])
        .expect("declaration");
    assert_eq!(
        other.permits(root, [root].into_iter()),
        Err(AiDependentEffectRefusal::UndeclaredRoot)
    );
    let mut unnamed = root;
    unnamed.entity = None;
    assert_eq!(
        policy([]).permits(unnamed, [root].into_iter()),
        Err(AiDependentEffectRefusal::UnknownRootEntity)
    );
}

#[test]
fn a_root_declared_to_have_no_dependents_is_allowed() {
    let target = target();
    for category in [Delete, DeleteMany] {
        let root = facts(&target, "Folder", category, Automatic);
        assert_eq!(policy([]).permits(root, [root].into_iter()), Ok(()));
    }
}

#[test]
fn a_cascade_needs_the_dependent_entitys_own_delete_policy() {
    let target = target();
    let policy = policy([AiDependentEffect::delete("Document").expect("effect")]);
    let root = facts(&target, "Folder", Delete, Automatic);
    let refused = Err(AiDependentEffectRefusal::DependentPolicy {
        entity: "Document".to_owned(),
    });

    // The dependent entity offers no AI delete at all.
    assert_eq!(policy.permits(root, [root].into_iter()), refused);
    // The root's own classification is never inherited.
    assert_eq!(
        policy.permits(
            root,
            [root, facts(&target, "Document", Update, Automatic)].into_iter()
        ),
        refused
    );
    // A dependent delete that needs approval cannot ride an automatic root.
    assert_eq!(
        policy.permits(
            root,
            [root, facts(&target, "Document", Delete, ApprovalRequired)].into_iter()
        ),
        refused
    );
    assert_eq!(
        policy.permits(
            root,
            [root, facts(&target, "Document", Delete, Prohibited)].into_iter()
        ),
        refused
    );
    // A registered dependent delete the target policy does not admit.
    let mut disabled = facts(&target, "Document", Delete, Automatic);
    disabled.admitted = false;
    assert_eq!(policy.permits(root, [root, disabled].into_iter()), refused);
    // The same entity name on another target is another entity.
    let other = GraphqlExecutionTargetId::parse("other.graphql").expect("target");
    assert_eq!(
        policy.permits(
            root,
            [root, facts(&other, "Document", Delete, Automatic)].into_iter()
        ),
        refused
    );

    assert_eq!(
        policy.permits(
            root,
            [root, facts(&target, "Document", Delete, Automatic)].into_iter()
        ),
        Ok(())
    );
    // An approval-required root accepts a dependent that is no stricter.
    let supervised = facts(&target, "Folder", Delete, ApprovalRequired);
    for dependent in [Automatic, ApprovalRequired] {
        assert_eq!(
            policy.permits(
                supervised,
                [supervised, facts(&target, "Document", Delete, dependent)].into_iter()
            ),
            Ok(())
        );
    }
}

#[test]
fn a_set_null_needs_the_dependent_entitys_own_update_policy() {
    let target = target();
    let policy = policy([AiDependentEffect::set_null("Document", "folderId").expect("effect")]);
    let root = facts(&target, "Folder", Delete, Automatic);
    // Being allowed to delete the dependent does not allow rewriting it.
    assert_eq!(
        policy.permits(
            root,
            [root, facts(&target, "Document", Delete, Automatic)].into_iter()
        ),
        Err(AiDependentEffectRefusal::DependentPolicy {
            entity: "Document".to_owned(),
        })
    );
    assert_eq!(
        policy.permits(
            root,
            [root, facts(&target, "Document", Update, Automatic)].into_iter()
        ),
        Ok(())
    );
}

#[test]
fn a_mixed_graph_is_refused_when_any_effect_is_refused() {
    let target = target();
    let policy = policy([
        AiDependentEffect::delete("Document").expect("effect"),
        AiDependentEffect::delete("Revision").expect("effect"),
        AiDependentEffect::set_null("Bookmark", "folderId").expect("effect"),
    ]);
    let root = facts(&target, "Folder", Delete, Automatic);
    let registered = [
        root,
        facts(&target, "Document", Delete, Automatic),
        facts(&target, "Revision", Delete, Automatic),
        facts(&target, "Bookmark", Update, Automatic),
    ];
    assert_eq!(policy.permits(root, registered.into_iter()), Ok(()));
    // Remove each dependent's policy in turn: the root is refused and the
    // refusal names that dependent.
    for missing in ["Document", "Revision", "Bookmark"] {
        assert_eq!(
            policy.permits(
                root,
                registered
                    .into_iter()
                    .filter(|facts| facts.entity != Some(missing))
            ),
            Err(AiDependentEffectRefusal::DependentPolicy {
                entity: missing.to_owned(),
            })
        );
    }
}

#[test]
fn a_row_ceiling_refuses_unbounded_and_oversized_effects() {
    let target = target();
    let root = facts(&target, "Folder", Delete, Automatic);
    let registered = [root, facts(&target, "Document", Delete, Automatic)];
    let bounded = |effect: AiDependentEffect| {
        policy([effect])
            .with_maximum_dependent_rows(100)
            .permits(root, registered.into_iter())
    };
    let refused = Err(AiDependentEffectRefusal::RowBound {
        entity: "Document".to_owned(),
    });
    let effect = AiDependentEffect::delete("Document").expect("effect");
    assert_eq!(bounded(effect.clone()), refused);
    assert_eq!(bounded(effect.clone().with_maximum_rows(101)), refused);
    assert_eq!(bounded(effect.clone().with_maximum_rows(100)), Ok(()));
    // Without a ceiling a declared bound is informational.
    assert_eq!(
        policy([effect]).permits(root, registered.into_iter()),
        Ok(())
    );
}

#[test]
fn other_mutations_are_not_this_policys_concern() {
    let target = target();
    let empty = AiDependentEffectPolicy::new();
    for category in [Create, Update] {
        let root = facts(&target, "Folder", category, Automatic);
        assert_eq!(empty.permits(root, [root].into_iter()), Ok(()));
    }
    let mut custom = facts(&target, "Folder", Delete, Automatic);
    custom.category = None;
    assert_eq!(empty.permits(custom, [custom].into_iter()), Ok(()));
}

#[test]
fn declarations_are_validated_and_fingerprinted() {
    assert!(AiDependentEffect::delete("not a name").is_err());
    assert!(AiDependentEffect::set_null("Document", "folder id").is_err());
    assert!(matches!(
        policy([]).declare_delete(target(), "Folder", []),
        Err(AiError::AlreadyExists(_))
    ));
    assert!(
        AiDependentEffectPolicy::new()
            .declare_delete(target(), "bad name", [])
            .is_err()
    );
    let document = AiDependentEffect::delete("Document").expect("effect");
    let revision = AiDependentEffect::delete("Revision").expect("effect");
    // Declaration order does not matter; content does.
    assert_eq!(
        policy([document.clone(), revision.clone()]).fingerprint(),
        policy([revision, document.clone()]).fingerprint()
    );
    assert_ne!(
        policy([document.clone()]).fingerprint(),
        policy([document.clone().with_maximum_rows(10)]).fingerprint()
    );
    let declared = policy([document.clone()]);
    assert_eq!(
        declared.declared_effects(&target(), "Folder"),
        Some([document].as_slice())
    );
    assert_eq!(declared.declared_effects(&target(), "Document"), None);
    let decoded: AiDependentEffectPolicy =
        serde_json::from_value(serde_json::to_value(&declared).expect("encode")).expect("decode");
    assert_eq!(decoded, declared);
}
