//! Durable ORM-backed per-principal session triage and visit/unread service.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use agql_auth::{AuthPrincipal, Clock};
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{Int64Filter, StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{
    ConditionalUpdateOutcome, MutationContext, OrderDirection, TransactionMode,
};
use graphql_orm::graphql::pagination::KeysetConnectionInput;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_sessions::session_view;
use crate::orm_support::{heap_future, map_orm, map_transaction, principal_identity, record_scope};
use crate::persistence::*;
use crate::{
    AiAccessPolicy, AiError, AiRunState, AiScope, AiSessionAction, AiSessionId,
    AiSessionSettledOverride, AiSessionSnoozeWakeupReport, AiSessionSnoozeWakeupService,
    AiSessionTriageEntry, AiSessionTriageFilterInput, AiSessionTriagePage, AiSessionTriageService,
    AiSessionTriageView, AiSessionVisitView, MarkAiSessionUnreadInput, MarkAiSessionVisitedInput,
    PinAiSessionInput, ProtectedContentEnvelope, SettleAiSessionInput, SnoozeAiSessionInput,
    UnpinAiSessionInput, UnsettleAiSessionInput, UnsnoozeAiSessionInput,
};

/// Closed metadata format for content-free triage inbox events.
const TRIAGE_EVENT_METADATA_FORMAT_V1: &str = "session_triage_event_v1";
/// Durable inbox event type for triage state changes.
pub(crate) const SESSION_TRIAGE_CHANGED_EVENT: &str = "session_triage_changed";
/// Durable inbox event type for snooze wakeups.
pub(crate) const SESSION_SNOOZE_WOKE_EVENT: &str = "session_snooze_woke";

const MAXIMUM_BATCH_SESSION_IDS: usize = 200;
const MAXIMUM_LIST_LIMIT: i64 = 200;

/// Service-side limits enforced by [`OrmAiSessionTriageService`] even when
/// callers bypass GraphQL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiSessionTriageLimits {
    maximum_pin_order_key_bytes: usize,
    maximum_snooze_seconds: i64,
    maximum_snooze_wakeups_per_pass: usize,
    maximum_list_scan_sessions: usize,
    maximum_visit_future_skew_seconds: i64,
}

impl AiSessionTriageLimits {
    /// Creates validated triage service limits.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when any bound is outside its
    /// safe operating range.
    pub fn new(
        maximum_pin_order_key_bytes: usize,
        maximum_snooze_seconds: i64,
        maximum_snooze_wakeups_per_pass: usize,
        maximum_list_scan_sessions: usize,
        maximum_visit_future_skew_seconds: i64,
    ) -> Result<Self, AiError> {
        if !(1..=256).contains(&maximum_pin_order_key_bytes)
            || !(60..=5 * 365 * 24 * 60 * 60).contains(&maximum_snooze_seconds)
            || !(1..=500).contains(&maximum_snooze_wakeups_per_pass)
            || !(1..=1_000).contains(&maximum_list_scan_sessions)
            || !(0..=300).contains(&maximum_visit_future_skew_seconds)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid session triage limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_pin_order_key_bytes,
            maximum_snooze_seconds,
            maximum_snooze_wakeups_per_pass,
            maximum_list_scan_sessions,
            maximum_visit_future_skew_seconds,
        })
    }

    /// Maximum UTF-8 bytes accepted for a custom `pin_order_key`.
    pub const fn maximum_pin_order_key_bytes(self) -> usize {
        self.maximum_pin_order_key_bytes
    }

    /// Maximum snooze duration into the future in seconds.
    pub const fn maximum_snooze_seconds(self) -> i64 {
        self.maximum_snooze_seconds
    }

    /// Maximum snoozed rows examined per host wakeup pass.
    pub const fn maximum_snooze_wakeups_per_pass(self) -> usize {
        self.maximum_snooze_wakeups_per_pass
    }

    /// Maximum owned sessions scanned per filtered triage list query.
    pub const fn maximum_list_scan_sessions(self) -> usize {
        self.maximum_list_scan_sessions
    }

    /// Maximum allowed forward clock skew in seconds for caller-supplied
    /// `visited_at` timestamps.
    pub const fn maximum_visit_future_skew_seconds(self) -> i64 {
        self.maximum_visit_future_skew_seconds
    }
}

impl Default for AiSessionTriageLimits {
    fn default() -> Self {
        Self {
            maximum_pin_order_key_bytes: 128,
            maximum_snooze_seconds: 365 * 24 * 60 * 60,
            maximum_snooze_wakeups_per_pass: 100,
            maximum_list_scan_sessions: 500,
            maximum_visit_future_skew_seconds: 60,
        }
    }
}

/// Concrete ORM-backed per-principal session triage and visit/unread service.
///
/// Every user-facing method refuses delegated or sessionless credentials before
/// any policy check, read, or write, binds all triage and visit rows strictly
/// to the authenticated principal's exact `(kind, subject)`, and enforces host
/// [`AiAccessPolicy`] plus session ownership before exposing or mutating state.
///
/// Lightweight visit/unread updates touch only `graphql_orm_ai_session_visits`
/// and never modify `AiSessionRecord` timestamps, durable stream heads, or
/// session event logs.
pub struct OrmAiSessionTriageService {
    database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    host_database: Database<AiOrmBackend>,
    access_policy: Arc<dyn AiAccessPolicy>,
    clock: Arc<dyn Clock>,
    limits: AiSessionTriageLimits,
}

impl OrmAiSessionTriageService {
    /// Creates a durable per-principal session triage and visit service.
    pub fn new(
        database: Database<AiOrmBackend>,
        access_policy: Arc<dyn AiAccessPolicy>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            database,
            host_database,
            access_policy,
            clock,
            limits: AiSessionTriageLimits::default(),
        }
    }

    /// Overrides bounded service limits.
    #[must_use]
    pub fn with_limits(mut self, limits: AiSessionTriageLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Returns the host-supplied ORM database handle.
    #[allow(clippy::misnamed_getters)]
    pub fn database(&self) -> &Database<AiOrmBackend> {
        &self.host_database
    }

    fn now_unix(&self) -> i64 {
        self.clock.now().unix_timestamp()
    }

    async fn require_session_policy(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        action: AiSessionAction,
    ) -> Result<(), AiError> {
        if self
            .access_policy
            .can_access_session(principal, session_id, action)
            .await
            .is_allowed()
        {
            Ok(())
        } else {
            Err(AiError::Forbidden)
        }
    }

    async fn require_scope_policy(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        action: AiSessionAction,
    ) -> Result<(), AiError> {
        if self
            .access_policy
            .can_access_scope(principal, scope, action)
            .await
            .is_allowed()
        {
            Ok(())
        } else {
            Err(AiError::Forbidden)
        }
    }

    async fn visible_session(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        action: AiSessionAction,
    ) -> Result<Option<AiSessionRecord>, AiError> {
        self.require_session_policy(principal, session_id, action)
            .await?;
        let Some(record) = AiSessionRecord::find_by_id(&self.database, &session_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Ok(None);
        };
        if !is_owner(principal, &record) || record.deleted_at.is_some() {
            return Ok(None);
        }
        self.require_scope_policy(principal, &record_scope(&record), action)
            .await?;
        Ok(Some(record))
    }

    async fn visible_session_for_batch(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        action: AiSessionAction,
    ) -> Result<Option<AiSessionRecord>, AiError> {
        if !self
            .access_policy
            .can_access_session(principal, session_id, action)
            .await
            .is_allowed()
        {
            return Ok(None);
        }
        let Some(record) = AiSessionRecord::find_by_id(&self.database, &session_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Ok(None);
        };
        if !is_owner(principal, &record) || record.deleted_at.is_some() {
            return Ok(None);
        }
        if !self
            .access_policy
            .can_access_scope(principal, &record_scope(&record), action)
            .await
            .is_allowed()
        {
            return Ok(None);
        }
        Ok(Some(record))
    }

    async fn load_triage_and_visit_maps(
        &self,
        principal_kind: &str,
        principal_subject: &str,
        session_ids: &[Uuid],
    ) -> Result<
        (
            BTreeMap<Uuid, AiSessionTriageRecord>,
            BTreeMap<Uuid, AiSessionVisitRecord>,
        ),
        AiError,
    > {
        if session_ids.is_empty() {
            return Ok((BTreeMap::new(), BTreeMap::new()));
        }
        let chunk_size = self.database.pagination_config().max_limit.map_or(
            MAXIMUM_BATCH_SESSION_IDS,
            |limit| {
                usize::try_from(limit.max(1))
                    .unwrap_or(MAXIMUM_BATCH_SESSION_IDS)
                    .min(MAXIMUM_BATCH_SESSION_IDS)
            },
        );
        let mut triage_map = BTreeMap::new();
        let mut visit_map = BTreeMap::new();
        for chunk in session_ids.chunks(chunk_size) {
            let chunk_ids = chunk.to_vec();
            let kind = principal_kind.to_owned();
            let subject = principal_subject.to_owned();
            let chunk_limit =
                i64::try_from(chunk_ids.len()).map_err(|_| AiError::PersistenceFailed)?;
            let (triage_rows, visit_rows) = self
                .database
                .transaction(TransactionMode::Default, move |tx| {
                    Box::pin(async move {
                        let triage_rows = tx
                            .query::<AiSessionTriageRecord>()
                            .filter(AiSessionTriageRecordWhereInput {
                                session_id: Some(UuidFilter {
                                    in_list: Some(chunk_ids.clone()),
                                    ..Default::default()
                                }),
                                principal_kind: Some(StringFilter {
                                    eq: Some(kind.clone()),
                                    ..Default::default()
                                }),
                                principal_subject: Some(StringFilter {
                                    eq: Some(subject.clone()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .default_order()
                            .internal_limit(chunk_limit)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        let visit_rows = tx
                            .query::<AiSessionVisitRecord>()
                            .filter(AiSessionVisitRecordWhereInput {
                                session_id: Some(UuidFilter {
                                    in_list: Some(chunk_ids),
                                    ..Default::default()
                                }),
                                principal_kind: Some(StringFilter {
                                    eq: Some(kind),
                                    ..Default::default()
                                }),
                                principal_subject: Some(StringFilter {
                                    eq: Some(subject),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .default_order()
                            .internal_limit(chunk_limit)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        Ok((triage_rows, visit_rows))
                    })
                })
                .await
                .map_err(map_transaction)?;
            for row in triage_rows {
                if row.principal_kind != principal_kind
                    || row.principal_subject != principal_subject
                {
                    return Err(AiError::PersistenceFailed);
                }
                triage_map.insert(row.session_id, row);
            }
            for row in visit_rows {
                if row.principal_kind != principal_kind
                    || row.principal_subject != principal_subject
                {
                    return Err(AiError::PersistenceFailed);
                }
                visit_map.insert(row.session_id, row);
            }
        }
        Ok((triage_map, visit_map))
    }

    async fn load_owned_sessions_bounded(
        &self,
        principal_kind: &str,
        principal_subject: &str,
        states: Vec<String>,
    ) -> Result<(Vec<AiSessionRecord>, bool), AiError> {
        let max_scan = i64::try_from(self.limits.maximum_list_scan_sessions)
            .map_err(|_| AiError::PersistenceFailed)?;
        let filter = AiSessionRecordWhereInput {
            owner_principal_kind: Some(StringFilter {
                eq: Some(principal_kind.to_owned()),
                ..Default::default()
            }),
            owner_subject: Some(StringFilter {
                eq: Some(principal_subject.to_owned()),
                ..Default::default()
            }),
            state: Some(StringFilter {
                in_list: Some(states),
                ..Default::default()
            }),
            ..Default::default()
        };
        let connection = crate::orm_read_bounds::keyset_window(
            self.database.pagination_config().max_limit,
            KeysetConnectionInput {
                first: Some(max_scan),
                ..Default::default()
            },
            move |chunk| {
                AiSessionRecord::keyset_connection_page(&self.database, filter.clone(), chunk)
            },
        )
        .await
        .map_err(map_orm)?;
        let mut seen = BTreeSet::new();
        let mut rows = Vec::with_capacity(connection.edges.len());
        for edge in connection.edges {
            let row = edge.node;
            if row.owner_principal_kind != principal_kind || row.owner_subject != principal_subject
            {
                return Err(AiError::PersistenceFailed);
            }
            if seen.insert(row.id) && row.deleted_at.is_none() {
                rows.push(row);
            }
        }
        Ok((rows, connection.page_info.has_next_page))
    }

    async fn load_principal_triage_rows_bounded(
        &self,
        principal_kind: &str,
        principal_subject: &str,
        mut filter: AiSessionTriageRecordWhereInput,
    ) -> Result<(Vec<AiSessionTriageRecord>, bool), AiError> {
        let max_scan = self.limits.maximum_list_scan_sessions;
        let query_limit =
            i64::try_from(max_scan.saturating_add(1)).map_err(|_| AiError::PersistenceFailed)?;
        filter.principal_kind = Some(StringFilter {
            eq: Some(principal_kind.to_owned()),
            ..Default::default()
        });
        filter.principal_subject = Some(StringFilter {
            eq: Some(principal_subject.to_owned()),
            ..Default::default()
        });
        let mut rows = self
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.query::<AiSessionTriageRecord>()
                        .filter(filter)
                        .default_order()
                        .internal_limit(query_limit)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .map_err(map_transaction)?;
        let truncated = rows.len() > max_scan;
        if truncated {
            rows.truncate(max_scan);
        }
        for row in &rows {
            if row.principal_kind != principal_kind || row.principal_subject != principal_subject {
                return Err(AiError::PersistenceFailed);
            }
        }
        Ok((rows, truncated))
    }

    async fn load_owned_sessions_by_ids(
        &self,
        principal_kind: &str,
        principal_subject: &str,
        states: &[String],
        session_ids: &[Uuid],
    ) -> Result<Vec<AiSessionRecord>, AiError> {
        if session_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut sessions = Vec::with_capacity(session_ids.len());
        for chunk in session_ids.chunks(MAXIMUM_BATCH_SESSION_IDS) {
            let chunk_ids = chunk.to_vec();
            let kind = principal_kind.to_owned();
            let subject = principal_subject.to_owned();
            let states_vec = states.to_vec();
            let chunk_limit =
                i64::try_from(chunk_ids.len()).map_err(|_| AiError::PersistenceFailed)?;
            let page = self
                .database
                .transaction(TransactionMode::Default, move |tx| {
                    Box::pin(async move {
                        tx.query::<AiSessionRecord>()
                            .filter(AiSessionRecordWhereInput {
                                id: Some(UuidFilter {
                                    in_list: Some(chunk_ids),
                                    ..Default::default()
                                }),
                                owner_principal_kind: Some(StringFilter {
                                    eq: Some(kind),
                                    ..Default::default()
                                }),
                                owner_subject: Some(StringFilter {
                                    eq: Some(subject),
                                    ..Default::default()
                                }),
                                state: Some(StringFilter {
                                    in_list: Some(states_vec),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .default_order()
                            .internal_limit(chunk_limit)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)
                    })
                })
                .await
                .map_err(map_transaction)?;
            for row in page {
                if row.owner_principal_kind != principal_kind
                    || row.owner_subject != principal_subject
                {
                    return Err(AiError::PersistenceFailed);
                }
                if row.deleted_at.is_none() {
                    sessions.push(row);
                }
            }
        }
        Ok(sessions)
    }

    async fn mutate_active_triage(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        mutation: TriageMutation,
    ) -> Result<AiSessionTriageView, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        if session_id.0.is_nil() {
            return Err(AiError::InvalidInput("invalid session ID".to_owned()));
        }
        let session = self
            .visible_session(principal, session_id, AiSessionAction::Write)
            .await?
            .ok_or(AiError::NotFound)?;
        if session.state != "active" {
            return Err(AiError::Conflict);
        }
        let (principal_kind, principal_subject) = principal_identity(principal);
        let principal_subject = principal_subject.to_owned();
        let triage_id = triage_record_id(session.id, &principal_kind, &principal_subject);
        let visit_id = visit_record_id(session.id, &principal_kind, &principal_subject);
        let now = self.now_unix();
        let (session_record, triage_record, visit_record) = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current_session = tx
                        .find_by_id::<AiSessionRecord>(&session_id.0)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if current_session.owner_principal_kind != principal_kind
                        || current_session.owner_subject != principal_subject
                        || current_session.deleted_at.is_some()
                    {
                        return Err(OrmPublicError::not_found());
                    }
                    if current_session.state != "active" {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let existing = tx
                        .find_by_id::<AiSessionTriageRecord>(&triage_id)
                        .await
                        .map_err(OrmPublicError::from)?;
                    if let Some(record) = &existing
                        && (record.session_id != current_session.id
                            || record.principal_kind != principal_kind
                            || record.principal_subject != principal_subject)
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    }

                    let scope = record_scope(&current_session);
                    let mut next = existing
                        .as_ref()
                        .map(TriageFields::from_record)
                        .unwrap_or_default();
                    let inbox_event: Option<(&'static str, &'static str, &'static str)> =
                        match mutation {
                            TriageMutation::Settle => {
                                let run_status =
                                    session_active_run_status(tx, current_session.id, None).await?;
                                match run_status {
                                    SessionActiveRunStatus::PendingAttention => {
                                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                    }
                                    SessionActiveRunStatus::Working => {
                                        next.settled_at = None;
                                        next.settled_override = Some(
                                            AiSessionSettledOverride::PendingTurnEnd
                                                .as_str()
                                                .to_owned(),
                                        );
                                        next.unsettled_at = None;
                                        Some((
                                            SESSION_TRIAGE_CHANGED_EVENT,
                                            "settle_pending",
                                            "manual",
                                        ))
                                    }
                                    SessionActiveRunStatus::Idle => {
                                        let already_settled = next.settled_at.is_some()
                                            && next.settled_override.as_deref()
                                                == Some(AiSessionSettledOverride::Settled.as_str());
                                        if !already_settled {
                                            next.settled_at = Some(now);
                                            next.settled_override = Some(
                                                AiSessionSettledOverride::Settled
                                                    .as_str()
                                                    .to_owned(),
                                            );
                                            next.unsettled_at = None;
                                            Some((
                                                SESSION_TRIAGE_CHANGED_EVENT,
                                                "settled",
                                                "manual",
                                            ))
                                        } else {
                                            None
                                        }
                                    }
                                }
                            }
                            TriageMutation::Unsettle => {
                                let already_unsettled = next.settled_at.is_none()
                                    && next.settled_override.as_deref()
                                        == Some(AiSessionSettledOverride::Unsettled.as_str());
                                if !already_unsettled {
                                    next.settled_at = None;
                                    next.settled_override = Some(
                                        AiSessionSettledOverride::Unsettled.as_str().to_owned(),
                                    );
                                    next.unsettled_at = Some(now);
                                    Some((SESSION_TRIAGE_CHANGED_EVENT, "unsettled", "manual"))
                                } else {
                                    None
                                }
                            }
                            TriageMutation::Pin { pin_order_key } => {
                                let pinned_at = next.pinned_at.unwrap_or(now);
                                let key = match pin_order_key {
                                    Some(key) => key,
                                    None => next.pin_order_key.clone().unwrap_or_else(|| {
                                        default_pin_order_key(pinned_at, current_session.id)
                                    }),
                                };
                                let unchanged = next.pinned_at == Some(pinned_at)
                                    && next.pin_order_key.as_deref() == Some(key.as_str());
                                next.pinned_at = Some(pinned_at);
                                next.pin_order_key = Some(key);
                                (!unchanged).then_some((
                                    SESSION_TRIAGE_CHANGED_EVENT,
                                    "pinned",
                                    "manual",
                                ))
                            }
                            TriageMutation::Unpin => {
                                let was_pinned =
                                    next.pinned_at.is_some() || next.pin_order_key.is_some();
                                next.pinned_at = None;
                                next.pin_order_key = None;
                                was_pinned.then_some((
                                    SESSION_TRIAGE_CHANGED_EVENT,
                                    "unpinned",
                                    "manual",
                                ))
                            }
                            TriageMutation::Snooze { snoozed_until } => {
                                let unchanged = next.snoozed_until == Some(snoozed_until);
                                next.snoozed_until = Some(snoozed_until);
                                (!unchanged).then_some((
                                    SESSION_TRIAGE_CHANGED_EVENT,
                                    "snoozed",
                                    "manual",
                                ))
                            }
                            TriageMutation::Unsnooze => {
                                let was_snoozed = next.snoozed_until.is_some();
                                if was_snoozed {
                                    next.snoozed_until = None;
                                    next.last_snooze_wake_at = Some(now);
                                    Some((SESSION_SNOOZE_WOKE_EVENT, "snooze_woke", "manual"))
                                } else {
                                    None
                                }
                            }
                        };

                    let saved = match (existing, inbox_event) {
                        (Some(record), None) => record,
                        (Some(record), Some((event_type, action, reason))) => {
                            let updated = tx
                                .compare_and_swap::<AiSessionTriageRecord>(
                                    &record.id,
                                    record.row_version,
                                    AiSessionTriageRecordWhereInput::default(),
                                    UpdateAiSessionTriageRecordInput {
                                        settled_at: Some(next.settled_at),
                                        settled_override: Some(next.settled_override),
                                        unsettled_at: Some(next.unsettled_at),
                                        pinned_at: Some(next.pinned_at),
                                        pin_order_key: Some(next.pin_order_key),
                                        snoozed_until: Some(next.snoozed_until),
                                        last_snooze_wake_at: Some(next.last_snooze_wake_at),
                                        last_updated_at: Some(now),
                                        ..Default::default()
                                    },
                                )
                                .await
                                .map_err(OrmPublicError::from)?;
                            let ConditionalUpdateOutcome::Updated(saved) = updated else {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            };
                            append_triage_inbox_event(
                                tx,
                                &principal_kind,
                                &principal_subject,
                                scope,
                                current_session.id,
                                event_type,
                                action,
                                reason,
                                now,
                            )
                            .await?;
                            saved
                        }
                        (None, None) => {
                            // No-op on a session without any triage record yet.
                            let visit = tx
                                .find_by_id::<AiSessionVisitRecord>(&visit_id)
                                .await
                                .map_err(OrmPublicError::from)?;
                            return Ok((current_session, None, visit));
                        }
                        (None, Some((event_type, action, reason))) => {
                            let inserted = tx
                                .insert::<AiSessionTriageRecord>(CreateAiSessionTriageRecordInput {
                                    id: triage_id,
                                    session_id: current_session.id,
                                    principal_kind: principal_kind.clone(),
                                    principal_subject: principal_subject.clone(),
                                    settled_at: next.settled_at,
                                    settled_override: next.settled_override,
                                    unsettled_at: next.unsettled_at,
                                    pinned_at: next.pinned_at,
                                    pin_order_key: next.pin_order_key,
                                    snoozed_until: next.snoozed_until,
                                    last_snooze_wake_at: next.last_snooze_wake_at,
                                    last_updated_at: now,
                                })
                                .await
                                .map_err(OrmPublicError::from)?;
                            append_triage_inbox_event(
                                tx,
                                &principal_kind,
                                &principal_subject,
                                scope,
                                current_session.id,
                                event_type,
                                action,
                                reason,
                                now,
                            )
                            .await?;
                            inserted
                        }
                    };
                    let visit = tx
                        .find_by_id::<AiSessionVisitRecord>(&visit_id)
                        .await
                        .map_err(OrmPublicError::from)?;
                    Ok((current_session, Some(saved), visit))
                })
            })
            .await
            .map_err(map_transaction)?;
        build_triage_view(
            &session_record,
            triage_record.as_ref(),
            visit_record.as_ref(),
            now,
        )
    }
}

#[async_trait]
impl AiSessionTriageService for OrmAiSessionTriageService {
    async fn session_triage(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<Option<AiSessionTriageView>, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        if session_id.0.is_nil() {
            return Err(AiError::InvalidInput("invalid session ID".to_owned()));
        }
        let Some(session) = self
            .visible_session(principal, session_id, AiSessionAction::Read)
            .await?
        else {
            return Ok(None);
        };
        let (principal_kind, principal_subject) = principal_identity(principal);
        let triage_id = triage_record_id(session.id, &principal_kind, principal_subject);
        let visit_id = visit_record_id(session.id, &principal_kind, principal_subject);
        let (triage, visit) = self
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let triage = tx
                        .find_by_id::<AiSessionTriageRecord>(&triage_id)
                        .await
                        .map_err(OrmPublicError::from)?;
                    let visit = tx
                        .find_by_id::<AiSessionVisitRecord>(&visit_id)
                        .await
                        .map_err(OrmPublicError::from)?;
                    Ok((triage, visit))
                })
            })
            .await
            .map_err(map_transaction)?;
        if let Some(record) = &triage
            && (record.session_id != session.id
                || record.principal_kind != principal_kind
                || record.principal_subject != principal_subject)
        {
            return Err(AiError::PersistenceFailed);
        }
        if let Some(record) = &visit
            && (record.session_id != session.id
                || record.principal_kind != principal_kind
                || record.principal_subject != principal_subject)
        {
            return Err(AiError::PersistenceFailed);
        }
        Ok(Some(build_triage_view(
            &session,
            triage.as_ref(),
            visit.as_ref(),
            self.now_unix(),
        )?))
    }

    async fn sessions_triage(
        &self,
        principal: &AuthPrincipal,
        session_ids: Vec<AiSessionId>,
    ) -> Result<Vec<AiSessionTriageView>, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        if session_ids.len() > MAXIMUM_BATCH_SESSION_IDS {
            return Err(AiError::InvalidInput(
                "session triage batch exceeds 200 sessions".to_owned(),
            ));
        }
        let mut seen = BTreeSet::new();
        for id in &session_ids {
            if id.0.is_nil() || !seen.insert(id.0) {
                return Err(AiError::InvalidInput(
                    "invalid or duplicate session ID".to_owned(),
                ));
            }
        }
        if session_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut visible = Vec::with_capacity(session_ids.len());
        for session_id in session_ids {
            if let Some(session) = self
                .visible_session_for_batch(principal, session_id, AiSessionAction::Read)
                .await?
            {
                visible.push(session);
            }
        }
        let (principal_kind, principal_subject) = principal_identity(principal);
        let visible_ids = visible.iter().map(|s| s.id).collect::<Vec<_>>();
        let (triage_map, visit_map) = self
            .load_triage_and_visit_maps(&principal_kind, principal_subject, &visible_ids)
            .await?;
        let now = self.now_unix();
        let mut views = Vec::with_capacity(visible.len());
        for session in &visible {
            views.push(build_triage_view(
                session,
                triage_map.get(&session.id),
                visit_map.get(&session.id),
                now,
            )?);
        }
        Ok(views)
    }

    async fn list_triage_sessions(
        &self,
        principal: &AuthPrincipal,
        filter: AiSessionTriageFilterInput,
        limit: i64,
    ) -> Result<AiSessionTriagePage, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        if !(1..=MAXIMUM_LIST_LIMIT).contains(&limit) {
            return Err(AiError::InvalidInput(
                "invalid session triage list limit".to_owned(),
            ));
        }
        let (principal_kind, principal_subject) = principal_identity(principal);
        let states = if filter.include_archived.unwrap_or(false) {
            vec!["active".to_owned(), "archived".to_owned()]
        } else {
            vec!["active".to_owned()]
        };
        let now = self.now_unix();
        let triage_driven_only = filter.pinned == Some(true)
            || filter.snoozed == Some(true)
            || filter.settled == Some(true);
        let mut scan_truncated = false;
        let mut candidates: BTreeMap<Uuid, AiSessionRecord> = BTreeMap::new();
        let mut extra_session_ids: BTreeSet<Uuid> = BTreeSet::new();

        if triage_driven_only {
            let mut triage_filter = AiSessionTriageRecordWhereInput::default();
            if let Some(want_pinned) = filter.pinned {
                triage_filter.pinned_at = Some(Int64Filter {
                    is_null: Some(!want_pinned),
                    ..Default::default()
                });
            }
            if filter.snoozed == Some(true) {
                triage_filter.snoozed_until = Some(Int64Filter {
                    is_null: Some(false),
                    gt: Some(now),
                    ..Default::default()
                });
            }
            if let Some(want_settled) = filter.settled {
                triage_filter.settled_at = Some(Int64Filter {
                    is_null: Some(!want_settled),
                    ..Default::default()
                });
            }
            let (triage_rows, triage_truncated) = self
                .load_principal_triage_rows_bounded(
                    &principal_kind,
                    principal_subject,
                    triage_filter,
                )
                .await?;
            scan_truncated |= triage_truncated;
            for row in triage_rows {
                extra_session_ids.insert(row.session_id);
            }
        } else {
            let (recent_rows, recent_truncated) = self
                .load_owned_sessions_bounded(&principal_kind, principal_subject, states.clone())
                .await?;
            scan_truncated |= recent_truncated;
            for row in recent_rows {
                candidates.insert(row.id, row);
            }
            if filter.pinned != Some(false) {
                let (pinned_rows, pinned_truncated) = self
                    .load_principal_triage_rows_bounded(
                        &principal_kind,
                        principal_subject,
                        AiSessionTriageRecordWhereInput {
                            pinned_at: Some(Int64Filter {
                                is_null: Some(false),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                    )
                    .await?;
                scan_truncated |= pinned_truncated;
                for row in pinned_rows {
                    if !candidates.contains_key(&row.session_id) {
                        extra_session_ids.insert(row.session_id);
                    }
                }
            }
            if filter.snoozed != Some(false) {
                let (snoozed_rows, snoozed_truncated) = self
                    .load_principal_triage_rows_bounded(
                        &principal_kind,
                        principal_subject,
                        AiSessionTriageRecordWhereInput {
                            snoozed_until: Some(Int64Filter {
                                is_null: Some(false),
                                gt: Some(now),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                    )
                    .await?;
                scan_truncated |= snoozed_truncated;
                for row in snoozed_rows {
                    if !candidates.contains_key(&row.session_id) {
                        extra_session_ids.insert(row.session_id);
                    }
                }
            }
        }

        if !extra_session_ids.is_empty() {
            let extra_ids = extra_session_ids.into_iter().collect::<Vec<_>>();
            let extra_sessions = self
                .load_owned_sessions_by_ids(&principal_kind, principal_subject, &states, &extra_ids)
                .await?;
            for session in extra_sessions {
                candidates.insert(session.id, session);
            }
        }

        let mut visible = Vec::with_capacity(candidates.len());
        for session in candidates.into_values() {
            if self
                .access_policy
                .can_access_scope(principal, &record_scope(&session), AiSessionAction::List)
                .await
                .is_allowed()
            {
                visible.push(session);
            }
        }
        let visible_ids = visible.iter().map(|s| s.id).collect::<Vec<_>>();
        let (triage_map, visit_map) = self
            .load_triage_and_visit_maps(&principal_kind, principal_subject, &visible_ids)
            .await?;
        let mut entries = Vec::with_capacity(visible.len());
        for session in &visible {
            let triage = build_triage_view(
                session,
                triage_map.get(&session.id),
                visit_map.get(&session.id),
                now,
            )?;
            if filter.settled.is_some_and(|want| triage.settled != want)
                || filter.pinned.is_some_and(|want| triage.pinned != want)
                || filter.snoozed.is_some_and(|want| triage.snoozed != want)
                || filter.unread.is_some_and(|want| triage.unread != want)
            {
                continue;
            }
            entries.push(AiSessionTriageEntry {
                session: session_view(session)?,
                triage,
            });
        }
        entries.sort_by(compare_triage_entries);
        let limit_usize = usize::try_from(limit).unwrap_or(0);
        let has_more = entries.len() > limit_usize;
        entries.truncate(limit_usize);
        Ok(AiSessionTriagePage {
            entries,
            has_more,
            scan_truncated,
        })
    }

    async fn settle_session(
        &self,
        principal: &AuthPrincipal,
        input: SettleAiSessionInput,
    ) -> Result<AiSessionTriageView, AiError> {
        self.mutate_active_triage(
            principal,
            AiSessionId(input.session_id),
            TriageMutation::Settle,
        )
        .await
    }

    async fn unsettle_session(
        &self,
        principal: &AuthPrincipal,
        input: UnsettleAiSessionInput,
    ) -> Result<AiSessionTriageView, AiError> {
        self.mutate_active_triage(
            principal,
            AiSessionId(input.session_id),
            TriageMutation::Unsettle,
        )
        .await
    }

    async fn pin_session(
        &self,
        principal: &AuthPrincipal,
        input: PinAiSessionInput,
    ) -> Result<AiSessionTriageView, AiError> {
        let pin_order_key = input
            .pin_order_key
            .map(|key| normalize_pin_order_key(key, self.limits.maximum_pin_order_key_bytes))
            .transpose()?;
        self.mutate_active_triage(
            principal,
            AiSessionId(input.session_id),
            TriageMutation::Pin { pin_order_key },
        )
        .await
    }

    async fn unpin_session(
        &self,
        principal: &AuthPrincipal,
        input: UnpinAiSessionInput,
    ) -> Result<AiSessionTriageView, AiError> {
        self.mutate_active_triage(
            principal,
            AiSessionId(input.session_id),
            TriageMutation::Unpin,
        )
        .await
    }

    async fn snooze_session(
        &self,
        principal: &AuthPrincipal,
        input: SnoozeAiSessionInput,
    ) -> Result<AiSessionTriageView, AiError> {
        let now = self.now_unix();
        let max_until = now.saturating_add(self.limits.maximum_snooze_seconds);
        if input.snoozed_until <= now || input.snoozed_until > max_until {
            return Err(AiError::InvalidInput(
                "snooze timestamp must be in the future within the configured horizon".to_owned(),
            ));
        }
        self.mutate_active_triage(
            principal,
            AiSessionId(input.session_id),
            TriageMutation::Snooze {
                snoozed_until: input.snoozed_until,
            },
        )
        .await
    }

    async fn unsnooze_session(
        &self,
        principal: &AuthPrincipal,
        input: UnsnoozeAiSessionInput,
    ) -> Result<AiSessionTriageView, AiError> {
        self.mutate_active_triage(
            principal,
            AiSessionId(input.session_id),
            TriageMutation::Unsnooze,
        )
        .await
    }

    async fn mark_session_visited(
        &self,
        principal: &AuthPrincipal,
        input: MarkAiSessionVisitedInput,
    ) -> Result<AiSessionVisitView, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        if input.session_id.is_nil() {
            return Err(AiError::InvalidInput("invalid session ID".to_owned()));
        }
        let now = self.now_unix();
        if let Some(visited_at) = input.visited_at {
            let max_allowed = now.saturating_add(self.limits.maximum_visit_future_skew_seconds);
            if visited_at < 0 || visited_at > max_allowed {
                return Err(AiError::InvalidInput(
                    "invalid session visit timestamp".to_owned(),
                ));
            }
        }
        let session = self
            .visible_session(
                principal,
                AiSessionId(input.session_id),
                AiSessionAction::Read,
            )
            .await?
            .ok_or(AiError::NotFound)?;
        let (principal_kind, principal_subject) = principal_identity(principal);
        let principal_subject = principal_subject.to_owned();
        let visit_id = visit_record_id(session.id, &principal_kind, &principal_subject);
        let requested_visited_at = input.visited_at;
        let (current_session, saved) = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current_session = tx
                        .find_by_id::<AiSessionRecord>(&session.id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if current_session.owner_principal_kind != principal_kind
                        || current_session.owner_subject != principal_subject
                        || current_session.deleted_at.is_some()
                    {
                        return Err(OrmPublicError::not_found());
                    }
                    let (effective_visited_at, visited_stream_head) = match requested_visited_at {
                        Some(ts) => {
                            let stream_head = (ts >= current_session.last_activity_at)
                                .then_some(current_session.stream_head);
                            (ts, stream_head)
                        }
                        None => (
                            now.max(current_session.last_activity_at),
                            Some(current_session.stream_head),
                        ),
                    };
                    let existing = tx
                        .find_by_id::<AiSessionVisitRecord>(&visit_id)
                        .await
                        .map_err(OrmPublicError::from)?;
                    let saved = match existing {
                        Some(record) => {
                            if record.session_id != current_session.id
                                || record.principal_kind != principal_kind
                                || record.principal_subject != principal_subject
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                            let updated = tx
                                .compare_and_swap::<AiSessionVisitRecord>(
                                    &record.id,
                                    record.row_version,
                                    AiSessionVisitRecordWhereInput::default(),
                                    UpdateAiSessionVisitRecordInput {
                                        last_visited_at: Some(Some(effective_visited_at)),
                                        last_visited_stream_head: Some(visited_stream_head),
                                        marked_unread_at: Some(None),
                                        last_updated_at: Some(now),
                                        ..Default::default()
                                    },
                                )
                                .await
                                .map_err(OrmPublicError::from)?;
                            let ConditionalUpdateOutcome::Updated(saved) = updated else {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            };
                            saved
                        }
                        None => tx
                            .insert::<AiSessionVisitRecord>(CreateAiSessionVisitRecordInput {
                                id: visit_id,
                                session_id: current_session.id,
                                principal_kind,
                                principal_subject,
                                last_visited_at: Some(effective_visited_at),
                                last_visited_stream_head: visited_stream_head,
                                marked_unread_at: None,
                                last_updated_at: now,
                            })
                            .await
                            .map_err(OrmPublicError::from)?,
                    };
                    Ok((current_session, saved))
                })
            })
            .await
            .map_err(map_transaction)?;
        Ok(build_visit_view(&current_session, &saved))
    }

    async fn mark_session_unread(
        &self,
        principal: &AuthPrincipal,
        input: MarkAiSessionUnreadInput,
    ) -> Result<AiSessionVisitView, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        if input.session_id.is_nil() {
            return Err(AiError::InvalidInput("invalid session ID".to_owned()));
        }
        let session = self
            .visible_session(
                principal,
                AiSessionId(input.session_id),
                AiSessionAction::Read,
            )
            .await?
            .ok_or(AiError::NotFound)?;
        let (principal_kind, principal_subject) = principal_identity(principal);
        let principal_subject = principal_subject.to_owned();
        let visit_id = visit_record_id(session.id, &principal_kind, &principal_subject);
        let now = self.now_unix();
        let (current_session, saved) = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current_session = tx
                        .find_by_id::<AiSessionRecord>(&session.id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if current_session.owner_principal_kind != principal_kind
                        || current_session.owner_subject != principal_subject
                        || current_session.deleted_at.is_some()
                    {
                        return Err(OrmPublicError::not_found());
                    }
                    let existing = tx
                        .find_by_id::<AiSessionVisitRecord>(&visit_id)
                        .await
                        .map_err(OrmPublicError::from)?;
                    let saved = match existing {
                        Some(record) => {
                            if record.session_id != current_session.id
                                || record.principal_kind != principal_kind
                                || record.principal_subject != principal_subject
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                            let updated = tx
                                .compare_and_swap::<AiSessionVisitRecord>(
                                    &record.id,
                                    record.row_version,
                                    AiSessionVisitRecordWhereInput::default(),
                                    UpdateAiSessionVisitRecordInput {
                                        marked_unread_at: Some(Some(now)),
                                        last_updated_at: Some(now),
                                        ..Default::default()
                                    },
                                )
                                .await
                                .map_err(OrmPublicError::from)?;
                            let ConditionalUpdateOutcome::Updated(saved) = updated else {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            };
                            saved
                        }
                        None => tx
                            .insert::<AiSessionVisitRecord>(CreateAiSessionVisitRecordInput {
                                id: visit_id,
                                session_id: current_session.id,
                                principal_kind,
                                principal_subject,
                                last_visited_at: None,
                                last_visited_stream_head: None,
                                marked_unread_at: Some(now),
                                last_updated_at: now,
                            })
                            .await
                            .map_err(OrmPublicError::from)?,
                    };
                    Ok((current_session, saved))
                })
            })
            .await
            .map_err(map_transaction)?;
        Ok(build_visit_view(&current_session, &saved))
    }
}

#[async_trait]
impl AiSessionSnoozeWakeupService for OrmAiSessionTriageService {
    async fn wake_expired_snoozes(&self) -> Result<AiSessionSnoozeWakeupReport, AiError> {
        let now = self.now_unix();
        let limit = i64::try_from(self.limits.maximum_snooze_wakeups_per_pass)
            .map_err(|_| AiError::PersistenceFailed)?;
        let candidates = self
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.query::<AiSessionTriageRecord>()
                        .filter(AiSessionTriageRecordWhereInput {
                            snoozed_until: Some(Int64Filter {
                                is_null: Some(false),
                                lte: Some(now),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .order_by(AiSessionTriageRecordOrderByInput {
                            snoozed_until: Some(OrderDirection::Asc),
                            ..Default::default()
                        })
                        .internal_limit(limit)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .map_err(map_transaction)?;
        let mut report = AiSessionSnoozeWakeupReport {
            candidates_scanned: u32::try_from(candidates.len())
                .map_err(|_| AiError::PersistenceFailed)?,
            ..Default::default()
        };
        for candidate in candidates {
            let candidate_id = candidate.id;
            let outcome = self
                .database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let Some(current) = tx
                            .find_by_id::<AiSessionTriageRecord>(&candidate_id)
                            .await
                            .map_err(OrmPublicError::from)?
                        else {
                            return Ok(SnoozeWakeCandidateOutcome::AlreadyHandled);
                        };
                        if current.snoozed_until.is_none_or(|until| until > now) {
                            return Ok(SnoozeWakeCandidateOutcome::AlreadyHandled);
                        }
                        let session = tx
                            .find_by_id::<AiSessionRecord>(&current.session_id)
                            .await
                            .map_err(OrmPublicError::from)?;
                        let active_owner_session = session.filter(|session| {
                            session.state == "active"
                                && session.deleted_at.is_none()
                                && session.owner_principal_kind == current.principal_kind
                                && session.owner_subject == current.principal_subject
                        });
                        match active_owner_session {
                            Some(session) => {
                                let updated = tx
                                    .compare_and_swap::<AiSessionTriageRecord>(
                                        &current.id,
                                        current.row_version,
                                        AiSessionTriageRecordWhereInput::default(),
                                        UpdateAiSessionTriageRecordInput {
                                            snoozed_until: Some(None),
                                            last_snooze_wake_at: Some(Some(now)),
                                            last_updated_at: Some(now),
                                            ..Default::default()
                                        },
                                    )
                                    .await
                                    .map_err(OrmPublicError::from)?;
                                if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                                    return Ok(SnoozeWakeCandidateOutcome::Conflicted);
                                }
                                append_triage_inbox_event(
                                    tx,
                                    &current.principal_kind,
                                    &current.principal_subject,
                                    record_scope(&session),
                                    session.id,
                                    SESSION_SNOOZE_WOKE_EVENT,
                                    "snooze_woke",
                                    "snooze_elapsed",
                                    now,
                                )
                                .await?;
                                Ok(SnoozeWakeCandidateOutcome::Woken)
                            }
                            None => {
                                let updated = tx
                                    .compare_and_swap::<AiSessionTriageRecord>(
                                        &current.id,
                                        current.row_version,
                                        AiSessionTriageRecordWhereInput::default(),
                                        UpdateAiSessionTriageRecordInput {
                                            snoozed_until: Some(None),
                                            last_updated_at: Some(now),
                                            ..Default::default()
                                        },
                                    )
                                    .await
                                    .map_err(OrmPublicError::from)?;
                                if matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                                    Ok(SnoozeWakeCandidateOutcome::ClearedInactive)
                                } else {
                                    Ok(SnoozeWakeCandidateOutcome::Conflicted)
                                }
                            }
                        }
                    })
                })
                .await;
            match outcome {
                Ok(SnoozeWakeCandidateOutcome::Woken) => report.sessions_woken += 1,
                Ok(SnoozeWakeCandidateOutcome::ClearedInactive) => {
                    report.sessions_cleared_inactive += 1;
                }
                Ok(SnoozeWakeCandidateOutcome::Conflicted) => report.sessions_conflicted += 1,
                Ok(SnoozeWakeCandidateOutcome::AlreadyHandled) => {}
                Err(error) if error.public_error().code == OrmErrorCode::Conflict => {
                    report.sessions_conflicted += 1;
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
        Ok(report)
    }
}

enum SnoozeWakeCandidateOutcome {
    Woken,
    ClearedInactive,
    Conflicted,
    AlreadyHandled,
}

enum TriageMutation {
    Settle,
    Unsettle,
    Pin { pin_order_key: Option<String> },
    Unpin,
    Snooze { snoozed_until: i64 },
    Unsnooze,
}

#[derive(Default)]
struct TriageFields {
    settled_at: Option<i64>,
    settled_override: Option<String>,
    unsettled_at: Option<i64>,
    pinned_at: Option<i64>,
    pin_order_key: Option<String>,
    snoozed_until: Option<i64>,
    last_snooze_wake_at: Option<i64>,
}

impl TriageFields {
    fn from_record(record: &AiSessionTriageRecord) -> Self {
        Self {
            settled_at: record.settled_at,
            settled_override: record.settled_override.clone(),
            unsettled_at: record.unsettled_at,
            pinned_at: record.pinned_at,
            pin_order_key: record.pin_order_key.clone(),
            snoozed_until: record.snoozed_until,
            last_snooze_wake_at: record.last_snooze_wake_at,
        }
    }
}

enum SessionActiveRunStatus {
    Idle,
    Working,
    PendingAttention,
}

async fn session_active_run_status(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
    excluding_run_id: Option<Uuid>,
) -> Result<SessionActiveRunStatus, OrmPublicError> {
    let active_states = vec![
        AiRunState::Queued.as_str().to_owned(),
        AiRunState::Leased.as_str().to_owned(),
        AiRunState::Running.as_str().to_owned(),
        AiRunState::WaitingApproval.as_str().to_owned(),
        AiRunState::WaitingTool.as_str().to_owned(),
        AiRunState::WaitingReauth.as_str().to_owned(),
        AiRunState::WaitingProvider.as_str().to_owned(),
        AiRunState::WaitingSubscription.as_str().to_owned(),
        AiRunState::RetryScheduled.as_str().to_owned(),
    ];
    let runs = heap_future(|| {
        tx.query::<AiRunRecord>()
            .filter(AiRunRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(session_id),
                    ..Default::default()
                }),
                state: Some(StringFilter {
                    in_list: Some(active_states),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .default_order()
            .internal_limit(101)
            .fetch_all()
    })
    .await
    .map_err(OrmPublicError::from)?;
    let mut working = false;
    for run in runs {
        if excluding_run_id == Some(run.id) {
            continue;
        }
        if matches!(
            AiRunState::from_persisted(&run.state),
            Some(AiRunState::WaitingApproval | AiRunState::WaitingReauth)
        ) {
            return Ok(SessionActiveRunStatus::PendingAttention);
        }
        working = true;
    }
    if working {
        Ok(SessionActiveRunStatus::Working)
    } else {
        Ok(SessionActiveRunStatus::Idle)
    }
}

/// Automatically unsettles a session (clearing any pending turn-end settle) and
/// wakes an active snooze when a new user message or retry run is queued.
///
/// # Transaction invariant
///
/// Callers must invoke this hook inside the primary operation's
/// [`TransactionMode::StateMachine`] transaction (`BEGIN IMMEDIATE` on SQLite;
/// `SERIALIZABLE` on PostgreSQL and SQL Server). Because the transaction
/// serializes writers across the read-then-CAS sequence, the defensive
/// `NotUpdated -> Conflict` branch cannot trigger from a mid-transaction race;
/// concurrent triage writes instead block or surface a retryable database
/// serialization failure. Propagating any error rolls back the entire caller
/// transaction so neither the primary write nor the triage update can commit
/// partially.
pub(crate) async fn on_user_input_queued(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session: &AiSessionRecord,
    now: i64,
) -> Result<(), OrmPublicError> {
    let triage_id = triage_record_id(
        session.id,
        &session.owner_principal_kind,
        &session.owner_subject,
    );
    let Some(record) = heap_future(|| tx.find_by_id::<AiSessionTriageRecord>(&triage_id))
        .await
        .map_err(OrmPublicError::from)?
    else {
        return Ok(());
    };
    let should_unsettle = record.settled_at.is_some()
        || record.settled_override.as_deref()
            == Some(AiSessionSettledOverride::PendingTurnEnd.as_str());
    let should_wake_snooze = record.snoozed_until.is_some();
    if !should_unsettle && !should_wake_snooze {
        return Ok(());
    }
    let updated = heap_future(|| {
        tx.compare_and_swap::<AiSessionTriageRecord>(
            &record.id,
            record.row_version,
            AiSessionTriageRecordWhereInput::default(),
            UpdateAiSessionTriageRecordInput {
                settled_at: should_unsettle.then_some(None),
                settled_override: should_unsettle.then_some(Some(
                    AiSessionSettledOverride::Unsettled.as_str().to_owned(),
                )),
                unsettled_at: should_unsettle.then_some(Some(now)),
                snoozed_until: should_wake_snooze.then_some(None),
                last_snooze_wake_at: should_wake_snooze.then_some(Some(now)),
                last_updated_at: Some(now),
                ..Default::default()
            },
        )
    })
    .await
    .map_err(OrmPublicError::from)?;
    if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let scope = record_scope(session);
    if should_wake_snooze {
        append_triage_inbox_event(
            tx,
            &session.owner_principal_kind,
            &session.owner_subject,
            scope.clone(),
            session.id,
            SESSION_SNOOZE_WOKE_EVENT,
            "snooze_woke",
            "user_input",
            now,
        )
        .await?;
    }
    if should_unsettle {
        append_triage_inbox_event(
            tx,
            &session.owner_principal_kind,
            &session.owner_subject,
            scope,
            session.id,
            SESSION_TRIAGE_CHANGED_EVENT,
            "unsettled",
            "user_input",
            now,
        )
        .await?;
    }
    Ok(())
}

/// Automatically unsettles a session (and clears any pending turn-end settle)
/// when a run enters a pending approval/reauth wait that requires user
/// attention.
///
/// # Transaction invariant
///
/// Must run inside the caller's [`TransactionMode::StateMachine`] transaction
/// (see [`on_user_input_queued`]). Any hook error aborts and rolls back the
/// entire approval-park transaction without leaving a partial write.
pub(crate) async fn on_pending_approval(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session: &AiSessionRecord,
    now: i64,
) -> Result<(), OrmPublicError> {
    let triage_id = triage_record_id(
        session.id,
        &session.owner_principal_kind,
        &session.owner_subject,
    );
    let Some(record) = heap_future(|| tx.find_by_id::<AiSessionTriageRecord>(&triage_id))
        .await
        .map_err(OrmPublicError::from)?
    else {
        return Ok(());
    };
    let should_unsettle = record.settled_at.is_some()
        || record.settled_override.as_deref()
            == Some(AiSessionSettledOverride::PendingTurnEnd.as_str());
    if !should_unsettle {
        return Ok(());
    }
    let updated = heap_future(|| {
        tx.compare_and_swap::<AiSessionTriageRecord>(
            &record.id,
            record.row_version,
            AiSessionTriageRecordWhereInput::default(),
            UpdateAiSessionTriageRecordInput {
                settled_at: Some(None),
                settled_override: Some(Some(
                    AiSessionSettledOverride::Unsettled.as_str().to_owned(),
                )),
                unsettled_at: Some(Some(now)),
                last_updated_at: Some(now),
                ..Default::default()
            },
        )
    })
    .await
    .map_err(OrmPublicError::from)?;
    if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    append_triage_inbox_event(
        tx,
        &session.owner_principal_kind,
        &session.owner_subject,
        record_scope(session),
        session.id,
        SESSION_TRIAGE_CHANGED_EVENT,
        "unsettled",
        "pending_approval",
        now,
    )
    .await
}

/// Reconciles pending turn-end settle or auto-unsettle when a run reaches a
/// terminal state inside the run-transition transaction.
///
/// # Transaction invariant
///
/// Must run inside the caller's [`TransactionMode::StateMachine`] transaction
/// (see [`on_user_input_queued`]). Any hook error aborts and rolls back the
/// entire terminal run transition without leaving a partial write.
pub(crate) async fn on_run_terminal(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session: &AiSessionRecord,
    run_id: Uuid,
    final_state: AiRunState,
    now: i64,
) -> Result<(), OrmPublicError> {
    let triage_id = triage_record_id(
        session.id,
        &session.owner_principal_kind,
        &session.owner_subject,
    );
    let Some(record) = heap_future(|| tx.find_by_id::<AiSessionTriageRecord>(&triage_id))
        .await
        .map_err(OrmPublicError::from)?
    else {
        return Ok(());
    };
    let is_pending_settle = record.settled_override.as_deref()
        == Some(AiSessionSettledOverride::PendingTurnEnd.as_str());
    match final_state {
        AiRunState::Completed => {
            if !is_pending_settle || session.state != "active" || session.deleted_at.is_some() {
                return Ok(());
            }
            match session_active_run_status(tx, session.id, Some(run_id)).await? {
                SessionActiveRunStatus::Working => Ok(()),
                SessionActiveRunStatus::PendingAttention => {
                    let updated = heap_future(|| {
                        tx.compare_and_swap::<AiSessionTriageRecord>(
                            &record.id,
                            record.row_version,
                            AiSessionTriageRecordWhereInput::default(),
                            UpdateAiSessionTriageRecordInput {
                                settled_at: Some(None),
                                settled_override: Some(Some(
                                    AiSessionSettledOverride::Unsettled.as_str().to_owned(),
                                )),
                                unsettled_at: Some(Some(now)),
                                last_updated_at: Some(now),
                                ..Default::default()
                            },
                        )
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    append_triage_inbox_event(
                        tx,
                        &session.owner_principal_kind,
                        &session.owner_subject,
                        record_scope(session),
                        session.id,
                        SESSION_TRIAGE_CHANGED_EVENT,
                        "unsettled",
                        "pending_approval",
                        now,
                    )
                    .await
                }
                SessionActiveRunStatus::Idle => {
                    let updated = heap_future(|| {
                        tx.compare_and_swap::<AiSessionTriageRecord>(
                            &record.id,
                            record.row_version,
                            AiSessionTriageRecordWhereInput::default(),
                            UpdateAiSessionTriageRecordInput {
                                settled_at: Some(Some(now)),
                                settled_override: Some(Some(
                                    AiSessionSettledOverride::Settled.as_str().to_owned(),
                                )),
                                unsettled_at: Some(None),
                                last_updated_at: Some(now),
                                ..Default::default()
                            },
                        )
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    append_triage_inbox_event(
                        tx,
                        &session.owner_principal_kind,
                        &session.owner_subject,
                        record_scope(session),
                        session.id,
                        SESSION_TRIAGE_CHANGED_EVENT,
                        "settled",
                        "turn_completed",
                        now,
                    )
                    .await
                }
            }
        }
        AiRunState::Failed | AiRunState::Cancelled | AiRunState::RecoveryRequired => {
            if record.settled_at.is_none() && !is_pending_settle {
                return Ok(());
            }
            let reason = match final_state {
                AiRunState::Failed => "run_failed",
                AiRunState::Cancelled => "run_cancelled",
                AiRunState::RecoveryRequired => "run_recovery_required",
                _ => return Ok(()),
            };
            let updated = heap_future(|| {
                tx.compare_and_swap::<AiSessionTriageRecord>(
                    &record.id,
                    record.row_version,
                    AiSessionTriageRecordWhereInput::default(),
                    UpdateAiSessionTriageRecordInput {
                        settled_at: Some(None),
                        settled_override: Some(Some(
                            AiSessionSettledOverride::Unsettled.as_str().to_owned(),
                        )),
                        unsettled_at: Some(Some(now)),
                        last_updated_at: Some(now),
                        ..Default::default()
                    },
                )
            })
            .await
            .map_err(OrmPublicError::from)?;
            if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
            append_triage_inbox_event(
                tx,
                &session.owner_principal_kind,
                &session.owner_subject,
                record_scope(session),
                session.id,
                SESSION_TRIAGE_CHANGED_EVENT,
                "unsettled",
                reason,
                now,
            )
            .await
        }
        _ => Ok(()),
    }
}

/// Clears active snooze and pending turn-end settle markers when a session is
/// archived so an archived session cannot wake back up into active triage.
///
/// # Transaction invariant
///
/// Must run inside the caller's [`TransactionMode::StateMachine`] transaction
/// (see [`on_user_input_queued`]). Any hook error aborts and rolls back the
/// entire archive transaction without leaving a partial write.
pub(crate) async fn on_session_archived(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session: &AiSessionRecord,
    now: i64,
) -> Result<(), OrmPublicError> {
    let triage_id = triage_record_id(
        session.id,
        &session.owner_principal_kind,
        &session.owner_subject,
    );
    let Some(record) = heap_future(|| tx.find_by_id::<AiSessionTriageRecord>(&triage_id))
        .await
        .map_err(OrmPublicError::from)?
    else {
        return Ok(());
    };
    let clear_pending = record.settled_override.as_deref()
        == Some(AiSessionSettledOverride::PendingTurnEnd.as_str());
    let clear_snooze = record.snoozed_until.is_some();
    if !clear_pending && !clear_snooze {
        return Ok(());
    }
    let updated = heap_future(|| {
        tx.compare_and_swap::<AiSessionTriageRecord>(
            &record.id,
            record.row_version,
            AiSessionTriageRecordWhereInput::default(),
            UpdateAiSessionTriageRecordInput {
                settled_override: clear_pending.then_some(None),
                snoozed_until: clear_snooze.then_some(None),
                last_updated_at: Some(now),
                ..Default::default()
            },
        )
    })
    .await
    .map_err(OrmPublicError::from)?;
    if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn append_triage_inbox_event(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    principal_kind: &str,
    principal_subject: &str,
    scope: AiScope,
    session_id: Uuid,
    event_type: &str,
    action: &str,
    reason: &str,
    now: i64,
) -> Result<(), OrmPublicError> {
    let protected_payload = triage_event_metadata(action, reason)?;
    append_inbox_event(
        tx,
        PreparedAiInboxEvent {
            id: Uuid::new_v4(),
            principal_kind: principal_kind.to_owned(),
            principal_subject: principal_subject.to_owned(),
            scope,
            session_id,
            event_type: event_type.to_owned(),
            protected_payload,
            created_at: now,
        },
    )
    .await?;
    Ok(())
}

fn triage_event_metadata(action: &str, reason: &str) -> Result<Value, OrmPublicError> {
    serde_json::to_value(ProtectedContentEnvelope::DatabaseManaged {
        value: json!({
            "format": TRIAGE_EVENT_METADATA_FORMAT_V1,
            "action": action,
            "reason": reason,
        }),
    })
    .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))
}

/// Opens a content-free triage or snooze-wakeup inbox event envelope.
///
/// The payload carries only closed server-authored triage action and reason
/// codes — never conversation content, titles, or credentials — so background
/// workers and run transitions can emit inbox wakeups without holding a scope
/// encryption key. Anything claiming this format that fails exact validation
/// fails closed with [`AiError::PersistenceFailed`].
pub(crate) fn open_triage_inbox_event_metadata(
    event_type: &str,
    protected_payload: &Value,
) -> Result<Option<Value>, AiError> {
    let Some(value) = protected_payload
        .as_object()
        .and_then(|envelope| envelope.get("value"))
        .and_then(Value::as_object)
    else {
        return Ok(None);
    };
    if value.get("format").and_then(Value::as_str) != Some(TRIAGE_EVENT_METADATA_FORMAT_V1) {
        return Ok(None);
    }
    let valid_type = matches!(
        event_type,
        SESSION_TRIAGE_CHANGED_EVENT | SESSION_SNOOZE_WOKE_EVENT
    );
    let action = value.get("action").and_then(Value::as_str);
    let reason = value.get("reason").and_then(Value::as_str);
    let valid_action = match event_type {
        SESSION_SNOOZE_WOKE_EVENT => action == Some("snooze_woke"),
        SESSION_TRIAGE_CHANGED_EVENT => matches!(
            action,
            Some("settled" | "settle_pending" | "unsettled" | "pinned" | "unpinned" | "snoozed")
        ),
        _ => false,
    };
    let valid_reason = matches!(
        reason,
        Some(
            "manual"
                | "turn_completed"
                | "run_failed"
                | "run_cancelled"
                | "run_recovery_required"
                | "pending_approval"
                | "user_input"
                | "snooze_elapsed"
        )
    );
    if !valid_type
        || !valid_action
        || !valid_reason
        || protected_payload.get("protection").and_then(Value::as_str) != Some("database_managed")
        || protected_payload
            .as_object()
            .is_none_or(|object| object.len() != 2)
        || value.len() != 3
    {
        return Err(AiError::PersistenceFailed);
    }
    Ok(Some(Value::Object(value.clone())))
}

fn build_triage_view(
    session: &AiSessionRecord,
    triage: Option<&AiSessionTriageRecord>,
    visit: Option<&AiSessionVisitRecord>,
    now: i64,
) -> Result<AiSessionTriageView, AiError> {
    let settled_override = match triage.and_then(|row| row.settled_override.as_deref()) {
        Some(raw) => {
            Some(AiSessionSettledOverride::from_persisted(raw).ok_or(AiError::PersistenceFailed)?)
        }
        None => None,
    };
    let settled_at = triage.and_then(|row| row.settled_at);
    let unsettled_at = triage.and_then(|row| row.unsettled_at);
    let pinned_at = triage.and_then(|row| row.pinned_at);
    let pin_order_key = pinned_at.and_then(|_| triage.and_then(|row| row.pin_order_key.clone()));
    let raw_snoozed_until = triage.and_then(|row| row.snoozed_until);
    let raw_last_wake = triage.and_then(|row| row.last_snooze_wake_at);
    let (snoozed, snoozed_until, last_snooze_wake_at) = match raw_snoozed_until {
        Some(until) if until > now => (true, Some(until), raw_last_wake),
        Some(elapsed_until) => (
            false,
            None,
            Some(raw_last_wake.map_or(elapsed_until, |prev| prev.max(elapsed_until))),
        ),
        None => (false, None, raw_last_wake),
    };
    let last_visited_at = visit.and_then(|row| row.last_visited_at);
    let marked_unread_at = visit.and_then(|row| row.marked_unread_at);
    let unread = is_session_unread(session, visit);
    let updated_at = match (
        triage.map(|row| row.last_updated_at),
        visit.map(|row| row.last_updated_at),
    ) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    Ok(AiSessionTriageView {
        session_id: session.id,
        settled: settled_at.is_some(),
        settled_at,
        settled_override,
        unsettled_at,
        pinned: pinned_at.is_some(),
        pinned_at,
        pin_order_key,
        snoozed,
        snoozed_until,
        last_snooze_wake_at,
        last_visited_at,
        marked_unread_at,
        unread,
        updated_at,
    })
}

fn build_visit_view(session: &AiSessionRecord, visit: &AiSessionVisitRecord) -> AiSessionVisitView {
    AiSessionVisitView {
        session_id: session.id,
        last_visited_at: visit.last_visited_at,
        marked_unread_at: visit.marked_unread_at,
        unread: is_session_unread(session, Some(visit)),
        updated_at: visit.last_updated_at,
    }
}

fn is_session_unread(session: &AiSessionRecord, visit: Option<&AiSessionVisitRecord>) -> bool {
    match visit {
        Some(visit) => {
            if visit.marked_unread_at.is_some() {
                return true;
            }
            if let Some(visited_at) = visit.last_visited_at {
                session.last_activity_at > visited_at
                    || visit
                        .last_visited_stream_head
                        .is_some_and(|head| session.stream_head > head)
            } else {
                session.stream_head > 0 || session.message_head > 0
            }
        }
        None => session.stream_head > 0 || session.message_head > 0,
    }
}

fn compare_triage_entries(
    left: &AiSessionTriageEntry,
    right: &AiSessionTriageEntry,
) -> std::cmp::Ordering {
    match (left.triage.pinned, right.triage.pinned) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        (true, true) => left
            .triage
            .pin_order_key
            .as_deref()
            .unwrap_or("")
            .cmp(right.triage.pin_order_key.as_deref().unwrap_or(""))
            .then_with(|| {
                left.triage
                    .pinned_at
                    .unwrap_or(i64::MAX)
                    .cmp(&right.triage.pinned_at.unwrap_or(i64::MAX))
            })
            .then_with(|| left.session.id.cmp(&right.session.id)),
        (false, false) => right
            .session
            .last_activity_at
            .cmp(&left.session.last_activity_at)
            .then_with(|| right.session.id.cmp(&left.session.id)),
    }
}

fn normalize_pin_order_key(key: String, max_bytes: usize) -> Result<String, AiError> {
    let key = key.trim().to_owned();
    if key.is_empty() || key.len() > max_bytes || key.chars().any(char::is_control) {
        return Err(AiError::InvalidInput("invalid pin order key".to_owned()));
    }
    Ok(key)
}

fn default_pin_order_key(pinned_at: i64, session_id: Uuid) -> String {
    format!("~{:020}:{session_id}", pinned_at.max(0))
}

fn is_owner(principal: &AuthPrincipal, session: &AiSessionRecord) -> bool {
    let (kind, subject) = principal_identity(principal);
    session.owner_principal_kind == kind && session.owner_subject == subject
}

pub(crate) fn triage_record_id(
    session_id: Uuid,
    principal_kind: &str,
    principal_subject: &str,
) -> Uuid {
    deterministic_principal_session_id(
        b"graphql-orm-ai/session-triage/v1\0",
        session_id,
        principal_kind,
        principal_subject,
    )
}

pub(crate) fn visit_record_id(
    session_id: Uuid,
    principal_kind: &str,
    principal_subject: &str,
) -> Uuid {
    deterministic_principal_session_id(
        b"graphql-orm-ai/session-visit/v1\0",
        session_id,
        principal_kind,
        principal_subject,
    )
}

fn deterministic_principal_session_id(
    domain: &[u8],
    session_id: Uuid,
    principal_kind: &str,
    principal_subject: &str,
) -> Uuid {
    let mut hash = Sha256::new();
    hash.update(domain);
    hash.update(session_id.as_bytes());
    hash.update(b"\0");
    hash.update((principal_kind.len() as u64).to_be_bytes());
    hash.update(principal_kind.as_bytes());
    hash.update(b"\0");
    hash.update((principal_subject.len() as u64).to_be_bytes());
    hash.update(principal_subject.as_bytes());
    let digest = hash.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}
