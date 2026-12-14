//! `AiGrokAcpRunProcess` session lifecycle implementation for `AiGrokAcpWireProcess`.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;

use super::process::{AiGrokAcpWireProcess, FIXED_TITLE, FRAME, SERVER, TOTAL, rejected};
use super::prompt::PromptText;
use crate::providers::grok_acp::AiGrokAcpSdkBroker;
use crate::providers::grok_acp_provider::{AiGrokAcpPromptInput, AiGrokAcpRunProcess};
use crate::providers::harness_tolerance::tolerates_unknown_fields;
use crate::{
    AiProviderSessionCursor, ProviderDynamicToolResponder, ProviderError, ProviderEventStream,
};

#[async_trait]
impl AiGrokAcpRunProcess for AiGrokAcpWireProcess {
    async fn create_empty_session(&self) -> Result<AiProviderSessionCursor, ProviderError> {
        let mut state = self.state.lock().await;
        if self.session.lock().map_err(|_| rejected())?.is_some() {
            return Err(rejected());
        }
        self.initialize(&mut state).await?;
        let response = self
            .rpc(&mut state, "session/new", self.session_params())
            .await?;
        let session = Self::session_id(&response["sessionId"])?;
        *self.session.lock().map_err(|_| rejected())? = Some(session.clone());
        let selected = self
            .rpc(
                &mut state,
                "session/set_config_option",
                json!({"sessionId":session,"configId":"model","value":self.registration.model()}),
            )
            .await?;
        if !Self::option_matches(&selected, "model", self.registration.model()) {
            return Err(rejected());
        }
        let effort = self.registration.reasoning_effort();
        if effort != crate::ModelReasoningEffort::Unspecified {
            let selected = self
                .rpc(
                    &mut state,
                    "session/set_config_option",
                    json!({"sessionId":session,"configId":"reasoning_effort","value":effort.as_str()}),
                )
                .await?;
            if !Self::option_matches(&selected, "reasoning_effort", effort.as_str()) {
                return Err(rejected());
            }
        }
        let renamed = self
            .rpc(
                &mut state,
                "_x.ai/session/rename",
                json!({"sessionId":session,"cwd":self.cwd,"title":FIXED_TITLE}),
            )
            .await?;
        if renamed["success"] != true
            || !renamed
                .as_object()
                .is_some_and(|fields| tolerates_unknown_fields(fields, &["success"]))
        {
            return Err(rejected());
        }
        let closed = self
            .rpc(&mut state, "session/close", json!({"sessionId":session}))
            .await?;
        if !closed
            .as_object()
            .is_some_and(|fields| tolerates_unknown_fields(fields, &["_meta"]))
            || closed.get("_meta").is_some_and(|meta| !meta.is_object())
        {
            return Err(rejected());
        }
        state.broker = AiGrokAcpSdkBroker::new(
            SERVER.into(),
            "bootstrap".into(),
            self.registration.tools().to_vec(),
            crate::providers::grok_acp::MAX_SDK_CALLS,
            FRAME,
            TOTAL,
        )?;
        let mut params = self.session_params();
        params["sessionId"] = json!(session);
        let resumed = self.rpc(&mut state, "session/resume", params).await?;
        self.validate_resumed(&resumed)?;
        AiProviderSessionCursor::new(self.registration.cursor_kind(), session)
            .map_err(|_| rejected())
    }

    async fn resume_session(&self, cursor: &AiProviderSessionCursor) -> Result<(), ProviderError> {
        if cursor.kind() != self.registration.cursor_kind() {
            return Err(rejected());
        }
        let mut state = self.state.lock().await;
        if self.session.lock().map_err(|_| rejected())?.is_some() {
            return Err(rejected());
        }
        self.initialize(&mut state).await?;
        let mut params = self.session_params();
        params["sessionId"] = json!(cursor.expose_to_provider_adapter());
        let response = self.rpc(&mut state, "session/resume", params).await?;
        self.validate_resumed(&response)?;
        *self.session.lock().map_err(|_| rejected())? =
            Some(cursor.expose_to_provider_adapter().into());
        Ok(())
    }

    async fn prompt(
        &self,
        input: Vec<String>,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.send_prompt(PromptText::Plain(input), responder).await
    }

    async fn prompt_dispatch(
        &self,
        input: AiGrokAcpPromptInput,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.send_prompt(PromptText::Dispatch(input), responder)
            .await
    }

    async fn cancel(&self) -> Result<(), ProviderError> {
        let session = self
            .session
            .lock()
            .map_err(|_| rejected())?
            .clone()
            .ok_or_else(rejected)?;
        Self::send(
            self.transport.as_ref(),
            json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}}),
        )
        .await
    }

    async fn delete_session(&self, cursor: &AiProviderSessionCursor) -> Result<(), ProviderError> {
        if cursor.kind() != self.registration.cursor_kind() {
            return Err(rejected());
        }
        let mut state = self.state.lock().await;
        self.initialize(&mut state).await?;
        let response = self
            .rpc(
                &mut state,
                "_x.ai/session/delete",
                json!({"sessionId":cursor.expose_to_provider_adapter(),"cwd":self.cwd}),
            )
            .await?;
        if response["success"] != true {
            return Err(rejected());
        }
        *self.session.lock().map_err(|_| rejected())? = None;
        Ok(())
    }
}
