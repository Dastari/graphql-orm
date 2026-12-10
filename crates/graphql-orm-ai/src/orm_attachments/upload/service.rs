use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm_storage::StorageByteStream;
use secrecy::SecretString;
use uuid::Uuid;

use super::super::service::OrmAiAttachmentService;
use super::super::support::attachment_view;
use super::outcomes::RejectedUploadFacts;
use super::quarantine::AcceptedUpload;
use crate::{
    AiAttachmentCandidate, AiAttachmentScanRequest, AiAttachmentScanVerdict,
    AiAttachmentUploadService, AiAttachmentView, AiError, valid_safe_reference,
};

#[async_trait]
impl AiAttachmentUploadService for OrmAiAttachmentService {
    async fn upload(
        &self,
        principal: &AuthPrincipal,
        attachment_id: Uuid,
        token: SecretString,
        body: StorageByteStream,
    ) -> Result<AiAttachmentView, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        if body
            .size_hint()
            .is_some_and(|size| size == 0 || size > self.limits.maximum_attachment_bytes)
        {
            return Err(AiError::InvalidInput(
                "attachment exceeds configured byte limit".to_owned(),
            ));
        }
        let (claimed, scope) = self.claim_upload(principal, attachment_id, &token).await?;
        let expected_bytes = u64::try_from(
            claimed
                .expected_byte_count
                .ok_or(AiError::PersistenceFailed)?,
        )
        .map_err(|_| AiError::PersistenceFailed)?;
        if body.size_hint().is_some_and(|size| size != expected_bytes) {
            self.reject_upload(
                &claimed,
                RejectedUploadFacts {
                    detected_mime: None,
                    byte_count: None,
                    sha256: None,
                    scanner_version: None,
                    policy_version: None,
                    reason_code: "declared_size_mismatch".to_owned(),
                },
            )
            .await?;
            return Err(AiError::InvalidInput(
                "attachment byte count does not match ticket".to_owned(),
            ));
        }
        let quarantine_key = claimed
            .quarantine_blob_reference
            .as_deref()
            .ok_or(AiError::PersistenceFailed)?;
        let (outcome, byte_count) = self
            .store_quarantine_blob(&claimed, quarantine_key, expected_bytes, body)
            .await?;
        let blob = match self.blob_store.get_blob(quarantine_key).await {
            Ok(blob) => blob,
            Err(_) => {
                self.fail_upload(&claimed, true, "quarantine_read_failed")
                    .await?;
                return Err(AiError::PersistenceFailed);
            }
        };
        let scan_request = AiAttachmentScanRequest {
            attachment_id,
            safe_filename: claimed.safe_filename.clone(),
            declared_mime: claimed.declared_mime.clone(),
            byte_count: outcome.size_bytes,
            sha256: outcome.sha256_hex.clone(),
        };
        let report = match self.scanner.scan(&scan_request, blob.body).await {
            Ok(report) => report,
            Err(_) => {
                self.fail_upload(&claimed, true, "scan_unavailable").await?;
                return Err(AiError::PersistenceFailed);
            }
        };
        if report.observed_byte_count() != outcome.size_bytes
            || report.observed_sha256() != outcome.sha256_hex
        {
            self.reject_upload(
                &claimed,
                RejectedUploadFacts {
                    detected_mime: Some(report.detected_mime().to_owned()),
                    byte_count: Some(byte_count),
                    sha256: Some(outcome.sha256_hex),
                    scanner_version: Some(report.scanner_version().to_owned()),
                    policy_version: None,
                    reason_code: "scan_attestation_mismatch".to_owned(),
                },
            )
            .await?;
            return Err(AiError::PersistenceFailed);
        }
        if let AiAttachmentScanVerdict::Reject { reason_code } = report.verdict() {
            self.reject_upload(
                &claimed,
                RejectedUploadFacts {
                    detected_mime: Some(report.detected_mime().to_owned()),
                    byte_count: Some(byte_count),
                    sha256: Some(outcome.sha256_hex),
                    scanner_version: Some(report.scanner_version().to_owned()),
                    policy_version: None,
                    reason_code: reason_code.to_owned(),
                },
            )
            .await?;
            return Err(AiError::Forbidden);
        }
        let candidate = AiAttachmentCandidate {
            attachment_id,
            safe_filename: claimed.safe_filename.clone(),
            detected_mime: report.detected_mime().to_owned(),
            byte_count: outcome.size_bytes,
            sha256: outcome.sha256_hex.clone(),
            scanner_version: report.scanner_version().to_owned(),
        };
        let decision = self
            .acceptance_policy
            .authorize(principal, &scope, &candidate)
            .await;
        if !valid_safe_reference(&decision.policy_version, 128)
            || !valid_safe_reference(&decision.reason_code, 128)
        {
            self.fail_upload(&claimed, true, "acceptance_policy_invalid")
                .await?;
            return Err(AiError::PersistenceFailed);
        }
        if !decision.is_allowed() {
            self.reject_upload(
                &claimed,
                RejectedUploadFacts {
                    detected_mime: Some(candidate.detected_mime),
                    byte_count: Some(byte_count),
                    sha256: Some(outcome.sha256_hex),
                    scanner_version: Some(candidate.scanner_version),
                    policy_version: Some(decision.policy_version),
                    reason_code: decision.reason_code,
                },
            )
            .await?;
            return Err(AiError::Forbidden);
        }
        let updated = self
            .promote_quarantine_blob(
                &claimed,
                &scope,
                attachment_id,
                quarantine_key,
                AcceptedUpload {
                    detected_mime: candidate.detected_mime,
                    byte_count,
                    sha256_hex: outcome.sha256_hex,
                    scanner_version: candidate.scanner_version,
                    policy_version: decision.policy_version,
                },
            )
            .await?;
        Ok(attachment_view(&updated))
    }
}
