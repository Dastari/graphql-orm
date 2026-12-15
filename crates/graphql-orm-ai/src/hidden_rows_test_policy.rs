//! A host row policy for tests that hides chosen rows from generated reads.

use std::any::Any;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use graphql_orm::db::Database;
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::orm::{EntityAccessSurface, RowPolicy};
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::persistence::*;

/// The `(entity name, row ID)` pairs hidden at the moment.
#[derive(Clone, Default)]
pub(crate) struct HiddenRows(Arc<Mutex<BTreeSet<(&'static str, Uuid)>>>);

impl HiddenRows {
    /// A handle to the same database that reads through this policy.
    pub(crate) fn guard(&self, database: &Database<AiOrmBackend>) -> Database<AiOrmBackend> {
        let mut database = database.clone();
        database.set_row_policy(self.clone());
        database
    }

    pub(crate) fn hide(&self, entity: &'static str, id: Uuid) {
        self.0.lock().unwrap().insert((entity, id));
    }

    pub(crate) fn show(&self, entity: &'static str, id: Uuid) {
        self.0.lock().unwrap().remove(&(entity, id));
    }

    pub(crate) fn show_all(&self) {
        self.0.lock().unwrap().clear();
    }
}

/// The ID of a row this policy knows how to hide.
fn row_id(row: &(dyn Any + Send + Sync)) -> Option<Uuid> {
    macro_rules! id_of {
        ($($record:ty),+ $(,)?) => {
            $(if let Some(row) = row.downcast_ref::<$record>() {
                return Some(row.id);
            })+
        };
    }
    id_of!(
        AiApprovalRecord,
        AiAttachmentArtifactRecord,
        AiAttachmentRecord,
        AiContextCheckpointRecord,
        AiMessageBlockRecord,
        AiMessageRecord,
        AiProposalItemRecord,
        AiProposalRecord,
        AiRetentionPolicyRecord,
        AiSubscriptionWaitAdoptionRecord,
        AiSubscriptionWaiterRecord,
        AiSessionEventRecord,
        AiBudgetReservationRecord,
        AiEgressEventRecord,
        AiNativeApprovalCandidateRecord,
        AiRunAttemptRecord,
        AiRunCheckpointRecord,
        AiRunRecord,
        AiRunStepRecord,
        AiSessionRecord,
        AiSubscriptionWaitAdoptionRecord,
        AiSubscriptionWaiterRecord,
        AiToolCallRecord,
        crate::orm_provider_session::AiProviderSessionBindingRecord,
    );
    row.downcast_ref::<AiRunAttemptOutcomeRecord>()
        .map(|row| row.attempt_id)
}

impl RowPolicy<AiOrmBackend> for HiddenRows {
    fn can_read_row<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database<AiOrmBackend>,
        entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        let visible =
            row_id(row).is_none_or(|id| !self.0.lock().unwrap().contains(&(entity_name, id)));
        Box::pin(async move { Ok(visible) })
    }

    fn can_write_row<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database<AiOrmBackend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
        _row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}
