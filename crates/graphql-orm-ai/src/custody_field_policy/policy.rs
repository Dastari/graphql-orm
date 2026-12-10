use std::any::Any;
use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

use graphql_orm::db::Database;
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::auth::{AccessContext, PolicyAuthority};
use graphql_orm::graphql::orm::{FieldPolicy, OrmSchemaModule};

use crate::AiOrmBackend;
use crate::persistence::AiSchemaModule;

/// Whether `entity_name` is one of this crate's own persisted entities.
///
/// Matching by entity name alone is safe because of where this policy can be
/// reached: it is installed only on the crate-internal handle built by
/// [`custody_database`], which services never hand out (`database()` returns
/// the host's handle), and it answers only the repository-surface decisions,
/// which carry no request. A host entity that happens to share a name with one
/// of these records is written through the host's handle and stays under the
/// host's policy.
pub(super) fn is_custody_entity(entity_name: &str) -> bool {
    static ENTITIES: OnceLock<HashSet<&'static str>> = OnceLock::new();
    ENTITIES
        .get_or_init(|| {
            AiSchemaModule
                .entities()
                .iter()
                .map(|entity| entity.entity_name)
                .collect()
        })
        .contains(entity_name)
}

/// The host field policy, with repository decisions for this crate's own
/// key-less fields answered by the crate.
struct CustodyFieldPolicy {
    host: Arc<dyn FieldPolicy<AiOrmBackend>>,
}

impl FieldPolicy<AiOrmBackend> for CustodyFieldPolicy {
    fn ignore_denied_field_write(
        &self,
        entity_name: &'static str,
        field_name: &'static str,
    ) -> bool {
        self.host.ignore_denied_field_write(entity_name, field_name)
    }

    fn is_read_field_row_independent(
        &self,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
    ) -> bool {
        self.host
            .is_read_field_row_independent(entity_name, field_name, policy_key)
    }

    fn can_read_field<'a>(
        &'a self,
        ctx: &'a async_graphql::Context<'_>,
        db: &'a Database<AiOrmBackend>,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
        record: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        // GraphQL surfaces always belong to the host policy.
        self.host
            .can_read_field(ctx, db, entity_name, field_name, policy_key, record)
    }

    fn can_write_field<'a>(
        &'a self,
        ctx: &'a async_graphql::Context<'_>,
        db: &'a Database<AiOrmBackend>,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
        record: Option<&'a (dyn Any + Send + Sync)>,
        value: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        self.host
            .can_write_field(ctx, db, entity_name, field_name, policy_key, record, value)
    }

    fn can_read_repository_field<'a>(
        &'a self,
        access: Option<AccessContext<'a>>,
        db: &'a Database<AiOrmBackend>,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
        record: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        // A declared key is the host's to decide; this crate declares none.
        if policy_key.is_none() && is_custody_entity(entity_name) {
            return Box::pin(async { Ok(true) });
        }
        self.host
            .can_read_repository_field(access, db, entity_name, field_name, policy_key, record)
    }

    fn can_write_repository_field<'a>(
        &'a self,
        access: Option<AccessContext<'a>>,
        db: &'a Database<AiOrmBackend>,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
        record: Option<&'a (dyn Any + Send + Sync)>,
        value: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        if policy_key.is_none() && is_custody_entity(entity_name) {
            return Box::pin(async { Ok(true) });
        }
        self.host.can_write_repository_field(
            access,
            db,
            entity_name,
            field_name,
            policy_key,
            record,
            value,
        )
    }

    // The ORM calls the authority-aware methods. The custody answer is the
    // same; every other decision goes to the host's authority-aware method,
    // so a host refusal written there is not bypassed.
    fn can_read_repository_field_with_authority<'a>(
        &'a self,
        authority: PolicyAuthority<'a>,
        access: Option<AccessContext<'a>>,
        db: &'a Database<AiOrmBackend>,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
        record: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        if policy_key.is_none() && is_custody_entity(entity_name) {
            return Box::pin(async { Ok(true) });
        }
        self.host.can_read_repository_field_with_authority(
            authority,
            access,
            db,
            entity_name,
            field_name,
            policy_key,
            record,
        )
    }

    fn can_write_repository_field_with_authority<'a>(
        &'a self,
        authority: PolicyAuthority<'a>,
        access: Option<AccessContext<'a>>,
        db: &'a Database<AiOrmBackend>,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
        record: Option<&'a (dyn Any + Send + Sync)>,
        value: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        if policy_key.is_none() && is_custody_entity(entity_name) {
            return Box::pin(async { Ok(true) });
        }
        self.host.can_write_repository_field_with_authority(
            authority,
            access,
            db,
            entity_name,
            field_name,
            policy_key,
            record,
            value,
        )
    }
}

/// Returns the crate's internal handle for a host database.
///
/// Without a host field policy the handle is returned unchanged: this
/// crate's entities declare no field policy key, and key-less fields are
/// readable and writable without a provider in every authorization mode.
pub(crate) fn custody_database(mut database: Database<AiOrmBackend>) -> Database<AiOrmBackend> {
    if let Some(host) = database.field_policy().cloned() {
        database.set_field_policy(CustodyFieldPolicy { host });
    }
    database
}
