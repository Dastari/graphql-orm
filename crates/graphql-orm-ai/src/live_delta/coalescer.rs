//! Batching and sequencing of visible provider output.

use std::time::Instant;

use crate::{AiError, ProviderEvent};

use super::{
    AiLiveDeltaBatch, AiLiveDeltaCoalescer, AiLiveDeltaCoalescerLimits, AiLiveDeltaKind,
    PendingDelta,
};

impl AiLiveDeltaCoalescer {
    /// Creates empty batching state for one exact provider turn.
    pub const fn new(limits: AiLiveDeltaCoalescerLimits) -> Self {
        Self {
            limits,
            text: None,
            reasoning_summary: None,
            next_fragment_order: 0,
            next_batch_sequence: 0,
        }
    }

    /// Accepts one normalized provider event and returns every batch made ready
    /// by elapsed time, the byte ceiling, or a visible-content kind boundary.
    /// Kind changes flush the preceding batch so provider event order is never
    /// reversed.
    ///
    /// Non-visible and structured events are intentionally ignored. An empty
    /// text delta only triggers time-based flushing.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::ProviderFailed`] if monotonic sequencing overflows.
    pub fn push_event(
        &mut self,
        event: &ProviderEvent,
        now: Instant,
    ) -> Result<Vec<AiLiveDeltaBatch>, AiError> {
        let mut batches = self.flush_due(now)?;
        let (kind, fragment) = match event {
            ProviderEvent::TextDelta { text } => (AiLiveDeltaKind::Text, text.as_str()),
            ProviderEvent::ReasoningSummaryDelta { text } => {
                (AiLiveDeltaKind::ReasoningSummary, text.as_str())
            }
            _ => return Ok(batches),
        };
        if fragment.is_empty() {
            return Ok(batches);
        }
        let preceding = match kind {
            AiLiveDeltaKind::Text => self
                .reasoning_summary
                .take()
                .map(|pending| (AiLiveDeltaKind::ReasoningSummary, pending)),
            AiLiveDeltaKind::ReasoningSummary => self
                .text
                .take()
                .map(|pending| (AiLiveDeltaKind::Text, pending)),
        };
        if let Some((preceding_kind, pending)) = preceding {
            batches.push(self.batch(preceding_kind, pending)?);
        }
        let mut pending = self.take(kind);
        let mut remainder = fragment;
        while !remainder.is_empty() {
            let buffer = pending.get_or_insert_with(|| PendingDelta {
                text: String::new(),
                started_at: now,
                first_fragment_order: self.next_fragment_order,
            });
            if buffer.text.is_empty() {
                self.next_fragment_order = self
                    .next_fragment_order
                    .checked_add(1)
                    .ok_or(AiError::ProviderFailed)?;
            }
            let capacity = self
                .limits
                .maximum_bytes
                .checked_sub(buffer.text.len())
                .ok_or(AiError::ProviderFailed)?;
            let split = utf8_prefix_len(remainder, capacity);
            if split == 0 {
                let completed = pending.take().ok_or(AiError::ProviderFailed)?;
                batches.push(self.batch(kind, completed)?);
                continue;
            }
            buffer.text.push_str(&remainder[..split]);
            remainder = &remainder[split..];
            if buffer.text.len() == self.limits.maximum_bytes {
                let completed = pending.take().ok_or(AiError::ProviderFailed)?;
                batches.push(self.batch(kind, completed)?);
            }
        }
        self.put(kind, pending);
        Ok(batches)
    }

    /// Flushes batches whose maximum delay has elapsed.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::ProviderFailed`] if monotonic batch sequencing
    /// overflows.
    pub fn flush_due(&mut self, now: Instant) -> Result<Vec<AiLiveDeltaBatch>, AiError> {
        let mut due = Vec::new();
        if self.text.as_ref().is_some_and(|pending| {
            now.saturating_duration_since(pending.started_at) >= self.limits.maximum_delay
        }) {
            due.push((
                AiLiveDeltaKind::Text,
                self.text.take().expect("due text batch exists"),
            ));
        }
        if self.reasoning_summary.as_ref().is_some_and(|pending| {
            now.saturating_duration_since(pending.started_at) >= self.limits.maximum_delay
        }) {
            due.push((
                AiLiveDeltaKind::ReasoningSummary,
                self.reasoning_summary
                    .take()
                    .expect("due reasoning-summary batch exists"),
            ));
        }
        due.sort_by_key(|(_, pending)| pending.first_fragment_order);
        due.into_iter()
            .map(|(kind, pending)| self.batch(kind, pending))
            .collect()
    }

    /// Flushes every non-empty batch in first-fragment order.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::ProviderFailed`] if monotonic batch sequencing
    /// overflows.
    pub fn flush_all(&mut self) -> Result<Vec<AiLiveDeltaBatch>, AiError> {
        let mut pending = Vec::new();
        if let Some(text) = self.text.take() {
            pending.push((AiLiveDeltaKind::Text, text));
        }
        if let Some(reasoning) = self.reasoning_summary.take() {
            pending.push((AiLiveDeltaKind::ReasoningSummary, reasoning));
        }
        pending.sort_by_key(|(_, item)| item.first_fragment_order);
        pending
            .into_iter()
            .map(|(kind, item)| self.batch(kind, item))
            .collect()
    }

    fn take(&mut self, kind: AiLiveDeltaKind) -> Option<PendingDelta> {
        match kind {
            AiLiveDeltaKind::Text => self.text.take(),
            AiLiveDeltaKind::ReasoningSummary => self.reasoning_summary.take(),
        }
    }

    fn put(&mut self, kind: AiLiveDeltaKind, pending: Option<PendingDelta>) {
        match kind {
            AiLiveDeltaKind::Text => self.text = pending,
            AiLiveDeltaKind::ReasoningSummary => self.reasoning_summary = pending,
        }
    }

    fn batch(
        &mut self,
        kind: AiLiveDeltaKind,
        pending: PendingDelta,
    ) -> Result<AiLiveDeltaBatch, AiError> {
        if pending.text.is_empty() || pending.text.len() > self.limits.maximum_bytes {
            return Err(AiError::ProviderFailed);
        }
        let sequence = self.next_batch_sequence;
        self.next_batch_sequence = self
            .next_batch_sequence
            .checked_add(1)
            .ok_or(AiError::ProviderFailed)?;
        Ok(AiLiveDeltaBatch {
            sequence,
            kind,
            text: pending.text,
        })
    }
}

fn utf8_prefix_len(value: &str, maximum_bytes: usize) -> usize {
    if value.len() <= maximum_bytes {
        return value.len();
    }
    let mut end = maximum_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    end
}
