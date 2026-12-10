use crate::AiError;
use std::fmt;

const MAXIMUM_DEPLOYMENT_ACTOR_BYTES: usize = 128;

/// Nonsecret identity of a trusted host provisioning source, such as
/// `config-file` or `development-default`.
///
/// 1 to 128 bytes of `[a-z0-9._:-]`, starting with a letter or digit. It is
/// recorded as the audit actor subject and as the policy's provenance.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct AiDeploymentActor(String);

impl AiDeploymentActor {
    /// Validates a deployment actor identity.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for an empty, oversized or
    /// non-conforming value. The value is not echoed.
    pub fn new(id: impl Into<String>) -> Result<Self, AiError> {
        let id = id.into();
        if valid_deployment_actor(&id) {
            Ok(Self(id))
        } else {
            Err(AiError::InvalidConfiguration(
                "invalid AI deployment actor".to_owned(),
            ))
        }
    }

    /// Returns the actor identity.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for AiDeploymentActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("AiDeploymentActor").field(&self.0).finish()
    }
}

pub(crate) fn valid_deployment_actor(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAXIMUM_DEPLOYMENT_ACTOR_BYTES
        && id
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && id.bytes().all(|byte| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || matches!(byte, b'.' | b'_' | b':' | b'-')
        })
}
