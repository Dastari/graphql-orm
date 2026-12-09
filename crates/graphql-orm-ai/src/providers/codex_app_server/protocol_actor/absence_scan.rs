use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::super::constants::{
    ALL_THREAD_SOURCE_KINDS, MAXIMUM_THREAD_STATE_INDEX_PAGES, MAXIMUM_THREAD_STATE_INDEX_RECORDS,
    THREAD_STATE_INDEX_PAGE_SIZE, valid_reference,
};
#[cfg(doc)]
use super::super::protocol_wire::AiCodexAppServerInbound;
use super::super::protocol_wire::{
    ClientMethod, ThreadAbsenceScanState, ThreadLifecyclePhase, opaque_reference_fingerprint,
};
use super::AiCodexAppServerProtocolActor;
use crate::ProviderError;

impl AiCodexAppServerProtocolActor {
    /// Starts a bounded, content-discarding scan of the complete provider
    /// state index for one exact protected thread cursor.
    ///
    /// The actor fixes `useStateDbOnly`, every source kind, stable creation
    /// ordering, the page size, both active and archived partitions, and the
    /// total page/record ceilings. Thread turns must be empty. Titles,
    /// previews, paths, and all other provider metadata are validated only as
    /// bounded frame content and discarded without crossing the actor
    /// boundary.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Rejected`] unless the actor is initialized,
    /// idle, unbound, has no pending operation, and the cursor is the exact
    /// supported kind and a bounded provider reference.
    pub fn begin_thread_absence_confirmation(
        &mut self,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<Vec<u8>, ProviderError> {
        self.validate_thread_lifecycle_boundary()?;
        if !self.initialization_complete
            || cursor.kind() != "codex.app_server.thread.v2"
            || !valid_reference(cursor.expose_to_provider_adapter())
            || self.thread_lifecycle_phase != ThreadLifecyclePhase::Ready
            || self.active_thread_id.is_some()
            || !self.pending.is_empty()
            || self.deleting_thread_id.is_some()
            || self.thread_absence_scan.is_some()
        {
            return Err(ProviderError::Rejected);
        }
        self.thread_absence_scan = Some(ThreadAbsenceScanState {
            target_fingerprint: opaque_reference_fingerprint(cursor.expose_to_provider_adapter()),
            archived: false,
            next_cursor: None,
            seen_cursor_fingerprints: BTreeSet::new(),
            pages: 0,
            records: 0,
            awaiting_response: false,
        });
        self.next_thread_absence_scan_request()
    }

    /// Encodes the next exact state-index page after a content-free
    /// [`AiCodexAppServerInbound::ThreadAbsenceScanContinue`] outcome.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Rejected`] for missing scan state, a pending
    /// response, repeated pagination cursor, or an exhausted bound.
    pub fn continue_thread_absence_confirmation(&mut self) -> Result<Vec<u8>, ProviderError> {
        self.next_thread_absence_scan_request()
    }

    fn next_thread_absence_scan_request(&mut self) -> Result<Vec<u8>, ProviderError> {
        let (archived, cursor) = {
            let scan = self
                .thread_absence_scan
                .as_mut()
                .ok_or(ProviderError::Rejected)?;
            if scan.awaiting_response
                || scan.pages >= MAXIMUM_THREAD_STATE_INDEX_PAGES
                || scan.records > MAXIMUM_THREAD_STATE_INDEX_RECORDS
            {
                return Err(ProviderError::Rejected);
            }
            if let Some(cursor) = scan.next_cursor.as_deref()
                && (!valid_reference(cursor)
                    || !scan
                        .seen_cursor_fingerprints
                        .insert(opaque_reference_fingerprint(cursor)))
            {
                return Err(ProviderError::Rejected);
            }
            scan.pages += 1;
            (scan.archived, scan.next_cursor.take())
        };
        let mut params = json!({
            "archived": archived,
            "limit": THREAD_STATE_INDEX_PAGE_SIZE,
            "sortDirection": "desc",
            "sortKey": "created_at",
            "sourceKinds": ALL_THREAD_SOURCE_KINDS,
            "useStateDbOnly": true,
        });
        if let Some(cursor) = cursor {
            params
                .as_object_mut()
                .ok_or(ProviderError::Rejected)?
                .insert("cursor".to_owned(), Value::String(cursor));
        }
        let frame = self.request(ClientMethod::ThreadList, "thread/list", params)?;
        self.thread_absence_scan
            .as_mut()
            .ok_or(ProviderError::Rejected)?
            .awaiting_response = true;
        Ok(frame)
    }
}
