//! Shared field validators and unique-reference tracking for attachment audits.

use std::collections::{BTreeMap, BTreeSet};

use graphql_orm_storage::validate_blob_key;

use super::types::ORM_BACKUP_REDACTED_VALUE;
use crate::valid_safe_reference;

pub(super) fn valid_restored_filename(value: &str, maximum: usize) -> bool {
    !value.is_empty()
        && value.len() <= maximum
        && value != "."
        && value != ".."
        && value.trim_matches([' ', '.']) == value
        && !value
            .chars()
            .any(|character| character.is_control() || matches!(character, '/' | '\\' | ':'))
}

pub(super) fn valid_safe_subject(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}

pub(super) fn valid_local_object_reference(value: &str) -> bool {
    value != ORM_BACKUP_REDACTED_VALUE
        && valid_safe_reference(value, 4_096)
        && validate_blob_key(value).is_ok()
}

pub(super) fn record_unique_reference(
    references: &mut BTreeMap<String, (bool, uuid::Uuid)>,
    reference: &str,
    row: (bool, uuid::Uuid),
    invalid: &mut BTreeSet<(bool, uuid::Uuid)>,
) {
    if let Some(existing) = references.insert(reference.to_owned(), row) {
        invalid.insert(existing);
        invalid.insert(row);
    }
}
