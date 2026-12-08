use time::Duration;

use crate::AiError;

/// Deployment hard limits for attachment intake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiAttachmentServiceLimits {
    pub(super) maximum_attachment_bytes: u64,
    pub(super) maximum_filename_bytes: usize,
    pub(super) upload_ticket_ttl: Duration,
    pub(super) upload_processing_ttl: Duration,
}

impl AiAttachmentServiceLimits {
    /// Creates validated deployment hard limits.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless attachment size is in
    /// `1..=100 MiB`, filename size is in `1..=1024`, and ticket lifetime is
    /// positive and no more than one hour.
    pub fn new(
        maximum_attachment_bytes: u64,
        maximum_filename_bytes: usize,
        upload_ticket_ttl: Duration,
    ) -> Result<Self, AiError> {
        if !(1..=100 * 1024 * 1024).contains(&maximum_attachment_bytes)
            || !(1..=1_024).contains(&maximum_filename_bytes)
            || !upload_ticket_ttl.is_positive()
            || upload_ticket_ttl > Duration::hours(1)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid attachment service limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_attachment_bytes,
            maximum_filename_bytes,
            upload_ticket_ttl,
            upload_processing_ttl: Duration::hours(1),
        })
    }

    /// Overrides the maximum uninterrupted upload/scanner phase.
    ///
    /// Once this deadline passes, a cleanup worker may fence the row and
    /// delete its quarantine objects. Active deployments should choose a value
    /// longer than their maximum accepted upload and scanner latency.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the duration is
    /// positive and no more than 24 hours.
    pub fn with_upload_processing_ttl(mut self, ttl: Duration) -> Result<Self, AiError> {
        if !ttl.is_positive() || ttl > Duration::hours(24) {
            return Err(AiError::InvalidConfiguration(
                "invalid attachment processing lifetime".to_owned(),
            ));
        }
        self.upload_processing_ttl = ttl;
        Ok(self)
    }

    /// Maximum exact bytes for one attachment.
    pub const fn maximum_attachment_bytes(self) -> u64 {
        self.maximum_attachment_bytes
    }

    /// Maximum UTF-8 bytes retained in the sanitized filename.
    pub const fn maximum_filename_bytes(self) -> usize {
        self.maximum_filename_bytes
    }

    /// One-time upload ticket lifetime.
    pub const fn upload_ticket_ttl(self) -> Duration {
        self.upload_ticket_ttl
    }

    /// Maximum uninterrupted upload/scanner lifetime.
    pub const fn upload_processing_ttl(self) -> Duration {
        self.upload_processing_ttl
    }
}

impl Default for AiAttachmentServiceLimits {
    fn default() -> Self {
        Self {
            maximum_attachment_bytes: 25 * 1024 * 1024,
            maximum_filename_bytes: 255,
            upload_ticket_ttl: Duration::minutes(10),
            upload_processing_ttl: Duration::hours(1),
        }
    }
}

/// Bounded host-scheduled cleanup worker limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiAttachmentCleanupLimits {
    pub(super) maximum_batch_size: u32,
    pub(super) cleanup_lease_ttl: Duration,
    pub(super) maximum_provider_delete_attempts: u32,
}

impl AiAttachmentCleanupLimits {
    /// Creates validated cleanup limits.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the batch is in
    /// `1..=200` and the claim lifetime is positive and no more than one hour.
    pub fn new(maximum_batch_size: u32, cleanup_lease_ttl: Duration) -> Result<Self, AiError> {
        if !(1..=200).contains(&maximum_batch_size)
            || !cleanup_lease_ttl.is_positive()
            || cleanup_lease_ttl > Duration::hours(1)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid attachment cleanup limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_batch_size,
            cleanup_lease_ttl,
            maximum_provider_delete_attempts: 24,
        })
    }

    /// Sets the number of provider deletion intents before cleanup becomes
    /// terminal and unconfirmed. The default is 24; interrupted calls count.
    /// # Errors
    /// Returns invalid configuration unless the bound is in `1..=1024`.
    pub fn with_maximum_provider_delete_attempts(mut self, maximum: u32) -> Result<Self, AiError> {
        if !(1..=1024).contains(&maximum) {
            return Err(AiError::InvalidConfiguration(
                "invalid provider cleanup attempt bound".to_owned(),
            ));
        }
        self.maximum_provider_delete_attempts = maximum;
        Ok(self)
    }

    /// Maximum provider deletion intents before terminal unconfirmed cleanup.
    pub const fn maximum_provider_delete_attempts(self) -> u32 {
        self.maximum_provider_delete_attempts
    }

    /// Maximum candidate rows considered in one pass.
    pub const fn maximum_batch_size(self) -> u32 {
        self.maximum_batch_size
    }

    /// Reclaimable cleanup claim lifetime.
    pub const fn cleanup_lease_ttl(self) -> Duration {
        self.cleanup_lease_ttl
    }
}

impl Default for AiAttachmentCleanupLimits {
    fn default() -> Self {
        Self {
            maximum_batch_size: 50,
            cleanup_lease_ttl: Duration::minutes(5),
            maximum_provider_delete_attempts: 24,
        }
    }
}
