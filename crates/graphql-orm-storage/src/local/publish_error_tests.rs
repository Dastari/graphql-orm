use std::{io, path::Path};

use super::{local_fs, publish_error};
use crate::StorageError;

#[test]
fn an_unknown_publication_outcome_is_not_retryable() {
    let unknown = local_fs::outcome_unknown("rollback failed".to_string());
    let error = publish_error(Path::new("/root/key"), unknown);
    assert!(matches!(error, StorageError::SingleAttemptFailed { .. }));
    assert!(!error.is_retryable());
}

#[test]
fn an_ordinary_publication_failure_keeps_its_retry_classification() {
    let error = publish_error(Path::new("/root/key"), io::Error::other("transient"));
    assert!(matches!(error, StorageError::Io { .. }));
    assert!(error.is_retryable());
}
