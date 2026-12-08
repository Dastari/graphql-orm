use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;

use crate::{ModelRequest, ProviderError, ProviderEventStream};

use super::process::{
    AiLocalHarnessProcessError, AiLocalHarnessProcessLauncher, map_process_error, stop_process,
    timeout_until,
};
use super::protocol::{encode_request_frame, normalized_process_stream};
use super::registration::AiLocalHarnessRegistration;
use super::validation::validate_registered_request;

/// Provider-facing installed harness driver.
#[async_trait]
pub trait AiLocalHarnessDriver: Send + Sync {
    /// Starts one already-authorized request against the exact registration.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError`] for registration/request mismatch, unsupported
    /// authority, launch/input failure, protocol/limit rejection, timeout, or
    /// cancellation.
    async fn stream(
        &self,
        registration: Arc<AiLocalHarnessRegistration>,
        request: ModelRequest,
    ) -> Result<ProviderEventStream, ProviderError>;

    /// Starts one already-authorized request and consumes what its entity
    /// references resolved to for this one dispatch.
    ///
    /// [`AiLocalHarnessProvider`](super::AiLocalHarnessProvider) calls this
    /// method only for a registration that opted in with
    /// [`AiLocalHarnessRegistration::with_resolved_entity_reference_delivery`];
    /// otherwise it calls [`Self::stream`] with markers. The default discards
    /// everything resolved and calls [`Self::stream`] with a plain request in
    /// which every entity reference is the unavailable marker, so a driver
    /// written before this method existed keeps sending markers.
    ///
    /// A driver that overrides it must move `dispatch` into the one write
    /// that delivers the request to the harness process: serialize each JSON
    /// input block through [`crate::ModelDispatchReferences::wire_json`],
    /// write those bytes once, and drop them. It must not copy what
    /// `wire_json` returns into anything that is cloned, stored, logged,
    /// queued or retried. [`crate::ModelDispatchRequest`] is not `Clone`, so
    /// a second write needs a second dispatch, which resolves again.
    ///
    /// It must also honour the registration's freshness bound: take
    /// [`crate::ModelDispatchReferences::write_deadline`] for
    /// [`AiLocalHarnessRegistration::resolved_entity_reference_delivery`],
    /// compare it with the current time after encoding and immediately
    /// before the write starts, and send markers if it has passed. A write
    /// that has started may complete; if it is still in progress when the
    /// bound passes, stop it, fail the request and kill the process without
    /// a graceful close, so that no remainder of the frame is delivered.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError`] for the same failures as [`Self::stream`].
    async fn stream_dispatch(
        &self,
        registration: Arc<AiLocalHarnessRegistration>,
        dispatch: crate::ModelDispatchRequest,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.stream(registration, dispatch.into_unavailable_request())
            .await
    }
}

/// Bounded JSON-lines driver over a trusted process launcher.
///
/// The request is one versioned JSON line. Output is a sequence of normalized
/// [`ProviderEvent`](crate::ProviderEvent) JSON lines followed by a successful
/// process exit. Only started/text/tool/usage/completed events are accepted by
/// protocol v2. Tool events must name one exact offered tool and form a
/// bounded, start-before-delta-before-complete sequence. Response IDs,
/// reasoning, citations, built-ins, and unknown events fail closed.
pub struct AiJsonLinesLocalHarnessDriver {
    launcher: Arc<dyn AiLocalHarnessProcessLauncher>,
}

impl std::fmt::Debug for AiJsonLinesLocalHarnessDriver {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiJsonLinesLocalHarnessDriver")
            .finish_non_exhaustive()
    }
}

impl AiJsonLinesLocalHarnessDriver {
    /// Creates a bounded driver over a deployment-owned safe launcher.
    pub fn new(launcher: Arc<dyn AiLocalHarnessProcessLauncher>) -> Self {
        Self { launcher }
    }
}

#[async_trait]
impl AiLocalHarnessDriver for AiJsonLinesLocalHarnessDriver {
    async fn stream(
        &self,
        registration: Arc<AiLocalHarnessRegistration>,
        request: ModelRequest,
    ) -> Result<ProviderEventStream, ProviderError> {
        // A plain request carries no resolutions: every entity reference in
        // it is written as the unavailable marker.
        self.stream_dispatch(
            registration,
            crate::ModelDispatchRequest::withholding(request),
        )
        .await
    }

    async fn stream_dispatch(
        &self,
        registration: Arc<AiLocalHarnessRegistration>,
        dispatch: crate::ModelDispatchRequest,
    ) -> Result<ProviderEventStream, ProviderError> {
        // `request` holds handles only. `references` is what they resolved to
        // for this dispatch. It is read at most once, after the process is
        // ready and immediately before the one stdin write.
        let (request, references) = dispatch.into_parts();
        validate_registered_request(&registration, &request)?;
        let limits = registration.limits();
        let offered_tool_ids = request
            .tools
            .iter()
            .map(|tool| tool.tool_id.clone())
            .collect::<BTreeSet<_>>();
        let maximum_output_tokens = request
            .maximum_output_tokens
            .expect("validated local-harness output ceiling");
        let fits = |frame: &[u8]| {
            frame.len() <= limits.maximum_request_bytes()
                && frame.len() <= limits.maximum_frame_bytes()
        };
        // Resolved data may be written only if the registration opted in,
        // and only until this instant, which is counted from the start of
        // resolution in the executor.
        let resolved_deadline = registration
            .resolved_entity_reference_delivery()
            .and_then(|maximum_age| references.write_deadline(maximum_age));
        // The frame that is sent whenever resolved data is not: every
        // reference is the marker. It must fit, and it is what the request is
        // refused or admitted on before any process is launched.
        let marker_frame = {
            let (request, markers) =
                crate::ModelDispatchRequest::withholding(request.clone()).into_parts();
            encode_request_frame(&request, &markers)?
        };
        if !fits(&marker_frame) {
            return Err(ProviderError::InvalidRequest);
        }

        let startup_deadline = tokio::time::Instant::now() + limits.startup_timeout();
        let mut process =
            timeout_until(startup_deadline, self.launcher.launch(registration.clone()))
                .await
                .map_err(map_process_error)?;
        // The process is ready. Encode the resolved frame; a frame over the
        // request ceiling is not sent, the marker frame is.
        let mut resolved_frame = None;
        if let Some(deadline) = resolved_deadline
            && let Ok(frame) = encode_request_frame(&request, &references)
            && fits(&frame)
        {
            resolved_frame = Some((frame, deadline));
        }
        drop(references);
        let mut written = false;
        if let Some((frame, deadline)) = resolved_frame {
            // The freshness deadline bounds when this write may begin. It is
            // checked after encoding, on the first poll and before the
            // process is given a byte, and it is polled before every later
            // poll of the write.
            let outcome = crate::entity_references::write_resolved_before(
                deadline,
                timeout_until(startup_deadline, process.write_stdin(&frame)),
            )
            .await;
            drop(frame);
            match outcome {
                crate::entity_references::ResolvedWrite::Completed(Ok(())) => written = true,
                // Stale before the write began: nothing was written, and the
                // turn continues with the marker frame.
                crate::entity_references::ResolvedWrite::NotStarted => {}
                // The resolved write began and did not complete: the deadline
                // or the startup timeout passed, or the pipe failed. The
                // process may hold part of the frame. It is dropped, which
                // the process contract defines as a forced tree kill that
                // discards unwritten input. `terminate` is deliberately not
                // called: its graceful protocol close could flush.
                crate::entity_references::ResolvedWrite::Abandoned => {
                    drop(process);
                    return Err(map_process_error(AiLocalHarnessProcessError::Cancelled));
                }
                crate::entity_references::ResolvedWrite::Completed(Err(error)) => {
                    drop(process);
                    return Err(map_process_error(error));
                }
            }
        }
        if !written
            && let Err(error) =
                timeout_until(startup_deadline, process.write_stdin(&marker_frame)).await
        {
            stop_process(process.as_mut(), limits.shutdown_timeout()).await;
            return Err(map_process_error(error));
        }
        drop(marker_frame);
        if let Err(error) = timeout_until(startup_deadline, process.close_stdin()).await {
            stop_process(process.as_mut(), limits.shutdown_timeout()).await;
            return Err(map_process_error(error));
        }

        let maximum_input_tokens = registration
            .capabilities()
            .maximum_context_tokens
            .expect("validated local-harness context ceiling");
        Ok(normalized_process_stream(
            process,
            limits,
            maximum_input_tokens,
            maximum_output_tokens,
            offered_tool_ids,
        ))
    }
}
