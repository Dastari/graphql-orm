use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm_storage::StorageByteStream;
use uuid::Uuid;

use super::validation::{valid_mime, valid_safe_reference};
use crate::sha256::valid_sha256;
use crate::{AiAccessDecision, AiError, AiScope};

/// Exact immutable scan request for one quarantined object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiAttachmentScanRequest {
    /// Attachment identifier.
    pub attachment_id: Uuid,
    /// Sanitized display filename.
    pub safe_filename: String,
    /// Caller-declared MIME metadata.
    pub declared_mime: Option<String>,
    /// Exact stored byte count.
    pub byte_count: u64,
    /// Exact lowercase SHA-256 of stored bytes.
    pub sha256: String,
}

/// Scanner verdict over the entire exact quarantined object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AiAttachmentScanVerdict {
    /// No scanner threat or content-format rejection was found.
    Clean,
    /// The object must not be promoted.
    Reject {
        /// Stable redacted scanner reason code.
        reason_code: String,
    },
}

/// Scanner attestation for one exact object.
///
/// The service compares observed bytes and hash with the storage write before
/// accepting this report. The type proves no application acceptance policy;
/// that separate boundary runs after a clean scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiAttachmentScanReport {
    detected_mime: String,
    observed_byte_count: u64,
    observed_sha256: String,
    scanner_version: String,
    verdict: AiAttachmentScanVerdict,
}

impl AiAttachmentScanReport {
    /// Creates a complete scanner attestation.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for malformed MIME, hash, version, or
    /// rejection code values.
    pub fn new(
        detected_mime: impl Into<String>,
        observed_byte_count: u64,
        observed_sha256: impl Into<String>,
        scanner_version: impl Into<String>,
        verdict: AiAttachmentScanVerdict,
    ) -> Result<Self, AiError> {
        let detected_mime = detected_mime.into();
        let observed_sha256 = observed_sha256.into();
        let scanner_version = scanner_version.into();
        let rejected_invalid = matches!(
            &verdict,
            AiAttachmentScanVerdict::Reject { reason_code }
                if !valid_safe_reference(reason_code, 128)
        );
        if !valid_mime(&detected_mime)
            || !valid_sha256(&observed_sha256)
            || !valid_safe_reference(&scanner_version, 128)
            || rejected_invalid
        {
            return Err(AiError::InvalidInput(
                "invalid attachment scan report".to_owned(),
            ));
        }
        Ok(Self {
            detected_mime,
            observed_byte_count,
            observed_sha256,
            scanner_version,
            verdict,
        })
    }

    /// Scanner-detected MIME.
    pub fn detected_mime(&self) -> &str {
        &self.detected_mime
    }

    /// Bytes consumed and attested by the scanner.
    pub const fn observed_byte_count(&self) -> u64 {
        self.observed_byte_count
    }

    /// Lowercase SHA-256 consumed and attested by the scanner.
    pub fn observed_sha256(&self) -> &str {
        &self.observed_sha256
    }

    /// Stable scanner engine/signature version.
    pub fn scanner_version(&self) -> &str {
        &self.scanner_version
    }

    /// Clean or rejected verdict.
    pub const fn verdict(&self) -> &AiAttachmentScanVerdict {
        &self.verdict
    }
}

/// Clean scanner metadata presented to the separate host acceptance policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiAttachmentCandidate {
    /// Attachment identifier.
    pub attachment_id: Uuid,
    /// Sanitized display filename.
    pub safe_filename: String,
    /// Scanner-detected MIME.
    pub detected_mime: String,
    /// Exact bytes.
    pub byte_count: u64,
    /// Exact lowercase SHA-256.
    pub sha256: String,
    /// Stable scanner version.
    pub scanner_version: String,
}

/// Trusted full-object malware/content scanner.
///
/// Implementations must consume the complete stream and report the exact byte
/// count and SHA-256. They must fail closed on truncation, parser ambiguity,
/// timeout, unavailable signatures, or unsupported nested formats.
#[async_trait]
pub trait AiAttachmentScanner: Send + Sync {
    /// Scans one exact quarantined object stream.
    ///
    /// # Errors
    ///
    /// Returns a safe error when a complete authoritative scan cannot be
    /// produced. The service treats every error as a failed upload and never
    /// promotes the object.
    async fn scan(
        &self,
        request: &AiAttachmentScanRequest,
        body: StorageByteStream,
    ) -> Result<AiAttachmentScanReport, AiError>;
}

/// Host content-type/size policy applied after a clean malware scan.
///
/// Deployment hard limits still apply before upload. This policy may narrow
/// acceptance by scope and principal, but cannot promote a scanner rejection.
#[async_trait]
pub trait AiAttachmentAcceptancePolicy: Send + Sync {
    /// Evaluates one exact clean candidate.
    async fn authorize(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        candidate: &AiAttachmentCandidate,
    ) -> AiAccessDecision;
}

/// Fail-closed attachment acceptance policy.
#[derive(Clone, Copy, Debug, Default)]
pub struct DenyAllAiAttachmentAcceptancePolicy;

#[async_trait]
impl AiAttachmentAcceptancePolicy for DenyAllAiAttachmentAcceptancePolicy {
    async fn authorize(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _candidate: &AiAttachmentCandidate,
    ) -> AiAccessDecision {
        AiAccessDecision::deny("default_deny", "deny-all")
    }
}
