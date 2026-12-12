//! User message submission preparation and transactional persistence.

mod persist;
mod prepare;

use agql_auth::AuthPrincipal;

use super::service::OrmAiSessionService;
use crate::{AiError, SendAiMessageInput, SendAiMessagePayload};

impl OrmAiSessionService {
    pub(super) async fn send_message_impl(
        &self,
        principal: &AuthPrincipal,
        input: SendAiMessageInput,
    ) -> Result<SendAiMessagePayload, AiError> {
        let prepared = self.prepare_message_submission(principal, input).await?;
        self.persist_message_submission(prepared).await
    }
}
