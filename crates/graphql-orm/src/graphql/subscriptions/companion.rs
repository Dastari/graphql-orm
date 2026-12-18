//! Same-table companion `Changed` witnesses for read-only projections.

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use crate::db::Database;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use crate::graphql::orm::{ChangeAction, MutationContext};
use crate::graphql::orm::{Entity, FromSqlRow, SqlValue, WriteBackend};
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use crate::graphql::subscriptions::SubscriptionEvent;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use futures::future::BoxFuture;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use std::collections::HashSet;

/// A generated read-only projection whose `Changed` witnesses come from trusted
/// same-process writes of `S` over the same table.
///
/// The writable source entity declares `changed_companions = ["ProjectionType", ...]`
/// and the projection declares `schema_policy = "external_read_only"`,
/// `subscriptions = true`, and `changed_source = "companion"`.
///
/// Implementations must copy only the projection's allowlisted fields from
/// `source` and preserve its primary-key values. Companion delivery is disabled
/// by default; call [`Database::enable_changed_companion`](crate::db::Database::enable_changed_companion)
/// on any handle sharing the database bus before serving subscriptions.
pub trait ChangedCompanion<S, B: WriteBackend>:
    Entity + FromSqlRow<B> + Clone + Send + Sync + 'static
{
    /// Pure allowlist copy of the projection's mapped fields from the source row.
    fn project(source: &S) -> Self;
}

/// Internal generated source-side hook supplying primary-key values for
/// projection key consistency checks.
#[doc(hidden)]
pub trait __ChangedCompanionSource: Entity {
    type PrimaryKey;
    /// SQL expressions assigned in addition to the bound update fields.
    const AUTOMATIC_COLUMNS: &'static [&'static str];
    fn __gom_companion_source_key_values(&self) -> Vec<SqlValue>;
}

/// Replay publisher callback type for companion projections opting into `changed_replay`.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[doc(hidden)]
pub type CompanionReplayPublisher<E, B> = fn(&Database<B>, SubscriptionEvent<E, B>);

/// Internal generated target contract implemented only for read-only entities
/// declaring `changed_source = "companion"`.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not declare `changed_source = \"companion\"` on its `#[graphql_entity(...)]` attribute",
    note = "same-table companion Changed witnesses require a read-only projection declaring `schema_policy = \"external_read_only\"`, `subscriptions = true`, and `changed_source = \"companion\"`"
)]
pub trait __ChangedCompanionTarget<B: WriteBackend>:
    Entity + FromSqlRow<B> + Clone + Send + Sync + 'static
{
    /// Compile-time witness that this projection receives trusted same-process
    /// companion witnesses rather than unverified external table changes.
    const TRUSTED_CHANGED_SOURCE: bool = true;

    /// Generated `<Entity>ChangedEvent` type for this companion projection.
    type ChangedEvent: Clone + Send + Sync + 'static;

    type PrimaryKey;
    const HAS_RELATIONS: bool;

    /// Complete primary-key SQL values for this projection row.
    fn __gom_companion_key_values(&self) -> Vec<SqlValue>;

    /// Construct a key-only direct `ChangedEvent` (`entity: None`, empty
    /// provenance) for a `Created` or `Updated` write.
    fn __gom_companion_direct_event(&self, action: ChangeAction) -> Self::ChangedEvent;

    /// Canonical string identifier for upward propagation provenance.
    fn __gom_companion_source_id(&self) -> String;

    /// Record tuples before an After hook can write the same row again.
    fn __gom_record_companion_write(
        hook_ctx: &mut MutationContext<'_, B>,
        action: ChangeAction,
        before: Option<&Self>,
        after: Option<&Self>,
    ) -> crate::Result<()>;

    /// Queue current edges and net committed transitions from this projection.
    fn __gom_propagate_companion<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        action: ChangeAction,
        before: Option<&'a Self>,
        entity: &'a Self,
        source_id: &'a str,
        visited: &'a mut HashSet<String>,
    ) -> BoxFuture<'a, crate::Result<()>>;

    /// Optional replay publisher when the projection opts into `changed_replay`.
    fn __gom_companion_publish_replay() -> Option<CompanionReplayPublisher<Self::ChangedEvent, B>> {
        None
    }
}
