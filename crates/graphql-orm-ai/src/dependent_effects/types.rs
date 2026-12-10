use serde::{Deserialize, Serialize};

use crate::AiError;

const MAXIMUM_NAME_BYTES: usize = 256;

/// What a delete does to rows of one dependent entity.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum AiDependentEffectKind {
    /// Dependent rows are deleted (a cascade).
    Delete,
    /// The named foreign-key field of dependent rows is set to null.
    SetNull {
        /// Public field of the dependent entity that is cleared.
        field: String,
    },
}

/// One dependent effect a delete root can cause.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiDependentEffect {
    pub(super) entity: String,
    pub(super) effect: AiDependentEffectKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) maximum_rows: Option<u32>,
}

impl AiDependentEffect {
    /// Rows of `entity` are deleted with the root.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless `entity` is a public
    /// GraphQL type name.
    pub fn delete(entity: impl Into<String>) -> Result<Self, AiError> {
        Self::new(entity.into(), AiDependentEffectKind::Delete)
    }

    /// `field` of rows of `entity` is set to null when the root is deleted.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless `entity` and `field`
    /// are public GraphQL names.
    pub fn set_null(entity: impl Into<String>, field: impl Into<String>) -> Result<Self, AiError> {
        let field = field.into();
        if !valid_name(&field) {
            return Err(invalid("dependent effect field name is invalid"));
        }
        Self::new(entity.into(), AiDependentEffectKind::SetNull { field })
    }

    fn new(entity: String, effect: AiDependentEffectKind) -> Result<Self, AiError> {
        if !valid_name(&entity) {
            return Err(invalid("dependent effect entity name is invalid"));
        }
        Ok(Self {
            entity,
            effect,
            maximum_rows: None,
        })
    }

    /// Maximum dependent rows this effect may touch in one delete. The ORM
    /// counts the locked execution plan inside its transaction and refuses
    /// before writes when this bound is exceeded.
    #[must_use]
    pub const fn with_maximum_rows(mut self, maximum_rows: u32) -> Self {
        self.maximum_rows = Some(maximum_rows);
        self
    }

    /// Public dependent entity name.
    pub fn entity(&self) -> &str {
        &self.entity
    }

    /// What happens to the dependent rows.
    pub const fn effect(&self) -> &AiDependentEffectKind {
        &self.effect
    }

    /// Declared row bound, when the host declared one.
    pub const fn maximum_rows(&self) -> Option<u32> {
        self.maximum_rows
    }
}

/// Why an AI-initiated delete was refused by
/// [`AiDependentEffectPolicy`](crate::AiDependentEffectPolicy).
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum AiDependentEffectRefusal {
    /// The host declared no effect set for this delete root, so its
    /// dependents are unproven.
    UndeclaredRoot,
    /// The delete root does not name the entity it deletes.
    UnknownRootEntity,
    /// A dependent entity's own AI policy does not allow the effect.
    DependentPolicy {
        /// Dependent entity whose policy refused.
        entity: String,
    },
    /// An effect declares no row bound, or one above the policy ceiling.
    RowBound {
        /// Dependent entity whose bound is missing or too large.
        entity: String,
    },
}

pub(super) fn valid_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    value.len() <= MAXIMUM_NAME_BYTES
        && bytes
            .next()
            .is_some_and(|byte| byte == b'_' || byte.is_ascii_alphabetic())
        && bytes.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
}

pub(super) fn invalid(message: &str) -> AiError {
    AiError::InvalidConfiguration(message.to_owned())
}
