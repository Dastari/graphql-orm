use std::collections::{BTreeMap, BTreeSet};

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::{Int64Filter, StringFilter, UuidFilter};
use graphql_orm::graphql::orm::TransactionMode;
use graphql_orm::graphql::pagination::KeysetConnectionInput;
use uuid::Uuid;

use super::service::OrmAiSessionTriageService;
use super::views::{build_triage_view, compare_triage_entries, triage_record_id, visit_record_id};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_sessions::session_view;
use crate::orm_support::{map_orm, map_transaction, principal_identity, record_scope};
use crate::persistence::{
    AiSessionRecord, AiSessionRecordWhereInput, AiSessionTriageRecord,
    AiSessionTriageRecordWhereInput, AiSessionVisitRecord, AiSessionVisitRecordWhereInput,
};
use crate::{
    AiError, AiSessionAction, AiSessionId, AiSessionTriageEntry, AiSessionTriageFilterInput,
    AiSessionTriagePage, AiSessionTriageView,
};

const MAXIMUM_BATCH_SESSION_IDS: usize = 200;
const MAXIMUM_LIST_LIMIT: i64 = 200;

impl OrmAiSessionTriageService {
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
        let max_scan = i64::try_from(self.limits.maximum_list_scan_sessions())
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
        let max_scan = self.limits.maximum_list_scan_sessions();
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

    pub(super) async fn session_triage_impl(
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

    pub(super) async fn sessions_triage_impl(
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

    pub(super) async fn list_triage_sessions_impl(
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
}
