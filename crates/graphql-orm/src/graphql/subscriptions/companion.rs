//! Same-table companion `Changed` witnesses for read-only projections.

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use crate::db::Database;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use crate::graphql::orm::{ChangeAction, MutationContext};
use crate::graphql::orm::{Entity, FromSqlRow, SqlValue, WriteBackend};
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use crate::graphql::subscriptions::{SubscriptionEvent, SubscriptionEventSource};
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
/// debug-mode projection key consistency checks.
#[doc(hidden)]
pub trait __ChangedCompanionSource: Entity {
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

    /// Generated key type passed to `__gom_queue_propagated_changed_event`.
    type PropagationKey: Clone + Send + Sync + 'static;

    /// Complete primary-key SQL values for this projection row.
    fn __gom_companion_key_values(&self) -> Vec<SqlValue>;

    /// Construct a key-only direct `ChangedEvent` (`entity: None`, empty
    /// provenance) for a `Created` or `Updated` write.
    fn __gom_companion_direct_event(&self, action: ChangeAction) -> Self::ChangedEvent;

    /// Canonical string identifier for upward propagation provenance.
    fn __gom_companion_source_id(&self) -> String;

    /// Generated propagated-event queue hook for this companion projection.
    #[allow(clippy::too_many_arguments)]
    fn __gom_queue_propagated_changed_event(
        hook_ctx: &mut MutationContext<'_, B>,
        action: ChangeAction,
        source_action: ChangeAction,
        id: Self::PropagationKey,
        parent_entity: Option<&Self>,
        source_entity: &str,
        source_id: &str,
        path: Vec<String>,
        provenance: Vec<SubscriptionEventSource<B>>,
    );

    /// Generated upward-propagation driver for this companion projection.
    #[allow(clippy::too_many_arguments)]
    fn __gom_propagate_changed_event<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        action: ChangeAction,
        entity: &'a Self,
        source_entity: &'a str,
        source_id: &'a str,
        path: Vec<String>,
        visited: &'a mut HashSet<String>,
        provenance: &'a [SubscriptionEventSource<B>],
    ) -> BoxFuture<'a, crate::Result<()>>;

    /// Optional replay publisher when the projection opts into `changed_replay`.
    fn __gom_companion_publish_replay() -> Option<CompanionReplayPublisher<Self::ChangedEvent, B>> {
        None
    }
}
