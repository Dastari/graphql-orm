//! Bounded filtered per-principal triage session listing.

use std::collections::{BTreeMap, BTreeSet};

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::filters::Int64Filter;
use uuid::Uuid;

use super::super::service::OrmAiSessionTriageService;
use super::super::views::{build_triage_view, compare_triage_entries};
use super::MAXIMUM_LIST_LIMIT;
use crate::orm_sessions::session_view;
use crate::orm_support::{principal_identity, record_scope};
use crate::persistence::{AiSessionRecord, AiSessionTriageRecordWhereInput};
use crate::{
    AiError, AiSessionAction, AiSessionTriageEntry, AiSessionTriageFilterInput, AiSessionTriagePage,
};

impl OrmAiSessionTriageService {
    pub(in crate::orm_session_triage) async fn list_triage_sessions_impl(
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
