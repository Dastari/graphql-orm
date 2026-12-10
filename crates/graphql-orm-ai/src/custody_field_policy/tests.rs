use graphql_orm::db::Database;
use graphql_orm::graphql::errors::OrmErrorCode;
use graphql_orm::graphql::orm::Entity;

use crate::AiOrmBackend;
use crate::persistence::{AiBudgetReservationRecord, AiRunRecord, AiSessionRecord};

use super::policy::{custody_database, is_custody_entity};
use super::tests_support::{RefusesInAuthorityAwareMethods, SelectiveRowIndependentPolicy, host};

pub(crate) use super::tests_support::DenyEverything;

/// A host refusal written in the authority-aware methods still decides
/// every host-owned field behind the custody policy, and the custody
/// answer for the crate's own entities is unchanged.
#[tokio::test]
async fn custody_forwards_host_owned_decisions_to_the_authority_aware_methods() {
    let mut host = Database::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    host.set_field_policy(RefusesInAuthorityAwareMethods);
    let custody = custody_database(host);
    let worker = custody
        .clone()
        .with_system_access(graphql_orm::graphql::auth::SystemAccess::new("worker"));
    for (entity, key) in [
        ("HostEntity", None),
        (AiRunRecord::entity_name(), Some("host.declared.key")),
    ] {
        let refused = custody
            .ensure_repository_writable_field(None, entity, "field", key, None, None)
            .await
            .expect_err("the host's authority-aware refusal applies");
        assert_eq!(refused.code, OrmErrorCode::Forbidden);
        let refused = custody
            .ensure_repository_readable_field(None, entity, "field", key, None)
            .await
            .expect_err("the host's authority-aware refusal applies");
        assert_eq!(refused.code, OrmErrorCode::Forbidden);
        // The authority reaches the host: its named worker is admitted.
        worker
            .ensure_repository_writable_field(None, entity, "field", key, None, None)
            .await
            .expect("the host admits its worker");
        worker
            .ensure_repository_readable_field(None, entity, "field", key, None)
            .await
            .expect("the host admits its worker");
    }
    // The crate's own key-less fields stay granted.
    custody
        .ensure_repository_writable_field(
            None,
            AiRunRecord::entity_name(),
            "recoveryExaminedAt",
            None,
            None,
            None,
        )
        .await
        .expect("custody writes its own field");
}

/// Every field of the crate's own entities is granted on the repository
/// surface, including the progress stamps recovery writes through
/// ordinary updates, and nothing else is.
#[tokio::test]
async fn custody_covers_every_field_of_the_crates_own_entities_and_nothing_else() {
    let host = host().await;
    let custody = custody_database(host.clone());
    let entities = [
        (
            AiRunRecord::entity_name(),
            AiRunRecord::repository_field_policies(),
            Some("recoveryExaminedAt"),
        ),
        (
            AiBudgetReservationRecord::entity_name(),
            AiBudgetReservationRecord::repository_field_policies(),
            Some("settlementExaminedAt"),
        ),
        (
            AiSessionRecord::entity_name(),
            AiSessionRecord::repository_field_policies(),
            None,
        ),
    ];
    for (entity, fields, stamp) in entities {
        assert!(is_custody_entity(entity), "{entity}");
        if let Some(stamp) = stamp {
            assert!(
                fields.iter().any(|field| field.api_name == stamp),
                "{entity} has the stamp field {stamp}"
            );
        }
        for field in fields {
            assert_eq!(field.write_policy, None, "{entity}.{}", field.api_name);
            custody
                .ensure_repository_writable_field(
                    None,
                    entity,
                    field.api_name,
                    field.write_policy,
                    None,
                    None,
                )
                .await
                .unwrap_or_else(|_| panic!("custody writes {entity}.{}", field.api_name));
            custody
                .ensure_repository_readable_field(
                    None,
                    entity,
                    field.api_name,
                    field.read_policy,
                    None,
                )
                .await
                .unwrap_or_else(|_| panic!("custody reads {entity}.{}", field.api_name));
            // The host's own handle keeps the host's answer.
            let refused = host
                .ensure_repository_writable_field(None, entity, field.api_name, None, None, None)
                .await
                .expect_err("the host handle is not granted");
            assert_eq!(refused.code, OrmErrorCode::Forbidden);
        }
    }

    // An entity the crate does not own, and a declared key on one it
    // does, stay with the host policy.
    for (entity, key) in [
        ("HostEntity", None),
        (AiRunRecord::entity_name(), Some("host.declared.key")),
    ] {
        let refused = custody
            .ensure_repository_writable_field(None, entity, "anyField", key, None, None)
            .await
            .expect_err("delegated to the host policy");
        assert_eq!(refused.code, OrmErrorCode::Forbidden, "{entity}");
    }
}

#[tokio::test]
async fn a_database_without_a_field_policy_is_used_unchanged() {
    let database = Database::<AiOrmBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    assert!(custody_database(database).field_policy().is_none());
}

#[tokio::test]
async fn custody_forwards_is_read_field_row_independent() {
    let mut host = Database::<AiOrmBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    host.set_field_policy(SelectiveRowIndependentPolicy);
    let custody = custody_database(host);
    assert!(custody.is_read_field_row_independent("HostEntity", "title", Some("host.title.read")));
    assert!(!custody.is_read_field_row_independent("HostEntity", "body", None));
}
