//! Bounded, namespaced key/value metadata carried in authenticated snapshot manifests.

use std::collections::BTreeMap;
use std::fmt;

use serde::Deserializer;
use serde::de::{MapAccess, Visitor};

use crate::BackupError;

/// Maximum number of metadata entries permitted in one snapshot manifest.
pub const MAX_MANIFEST_METADATA_ENTRIES: usize = 64;
/// Maximum UTF-8 byte length of one manifest metadata key.
pub const MAX_MANIFEST_METADATA_KEY_BYTES: usize = 128;
/// Maximum UTF-8 byte length of one manifest metadata value.
pub const MAX_MANIFEST_METADATA_VALUE_BYTES: usize = 4_096;
/// Maximum combined UTF-8 byte length of all metadata keys and values in one
/// snapshot manifest.
pub const MAX_MANIFEST_METADATA_TOTAL_BYTES: usize = 16_384;

/// Validates one opaque, namespaced manifest metadata key.
///
/// Keys must follow `<namespace>/<name>` in canonical lowercase ASCII, where
/// `<namespace>` has at least two dot-separated segments (for example
/// `com.example.module`), `<name>` is a single segment without `..`, and the
/// total byte length does not exceed [`MAX_MANIFEST_METADATA_KEY_BYTES`].
///
/// # Errors
///
/// Returns [`BackupError::InvalidManifestMetadata`] if the key is empty,
/// oversized, not namespaced, or contains disallowed characters.
pub fn validate_manifest_metadata_key(key: &str) -> Result<(), BackupError> {
    if key.is_empty() || key.len() > MAX_MANIFEST_METADATA_KEY_BYTES {
        return Err(BackupError::InvalidManifestMetadata {
            reason: format!(
                "metadata key length must be between 1 and {MAX_MANIFEST_METADATA_KEY_BYTES} bytes"
            ),
        });
    }
    let Some((namespace, name)) = key.split_once('/') else {
        return Err(BackupError::InvalidManifestMetadata {
            reason: "metadata key must use `<namespace>/<name>` form".to_string(),
        });
    };
    if name.contains('/') {
        return Err(BackupError::InvalidManifestMetadata {
            reason: "metadata key must contain exactly one `/` separator".to_string(),
        });
    }
    if !valid_namespace(namespace) {
        return Err(BackupError::InvalidManifestMetadata {
            reason: "metadata key namespace must use lowercase dot-separated identifiers"
                .to_string(),
        });
    }
    if !valid_name(name) {
        return Err(BackupError::InvalidManifestMetadata {
            reason: "metadata key name must use lowercase ASCII identifier characters".to_string(),
        });
    }
    Ok(())
}

/// Validates one opaque manifest metadata value.
///
/// Values must be UTF-8 text of at most [`MAX_MANIFEST_METADATA_VALUE_BYTES`]
/// bytes with no control characters or Unicode line/paragraph separators.
///
/// # Errors
///
/// Returns [`BackupError::InvalidManifestMetadata`] if the value exceeds the
/// byte bound or contains disallowed characters.
pub fn validate_manifest_metadata_value(value: &str) -> Result<(), BackupError> {
    if value.len() > MAX_MANIFEST_METADATA_VALUE_BYTES {
        return Err(BackupError::InvalidManifestMetadata {
            reason: format!("metadata value exceeds {MAX_MANIFEST_METADATA_VALUE_BYTES} bytes"),
        });
    }
    if value
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
    {
        return Err(BackupError::InvalidManifestMetadata {
            reason: "metadata value must not contain control or line-separator characters"
                .to_string(),
        });
    }
    Ok(())
}

/// Validates an entire manifest metadata map against entry-count, size, key,
/// and value bounds.
///
/// # Errors
///
/// Returns [`BackupError::InvalidManifestMetadata`] on the first violation.
pub fn validate_manifest_metadata(metadata: &BTreeMap<String, String>) -> Result<(), BackupError> {
    if metadata.len() > MAX_MANIFEST_METADATA_ENTRIES {
        return Err(BackupError::InvalidManifestMetadata {
            reason: format!(
                "metadata contains {} entries, exceeding the limit of {MAX_MANIFEST_METADATA_ENTRIES}",
                metadata.len()
            ),
        });
    }
    let mut total_bytes = 0_usize;
    for (key, value) in metadata {
        validate_manifest_metadata_key(key)?;
        validate_manifest_metadata_value(value)?;
        total_bytes = total_bytes
            .checked_add(key.len())
            .and_then(|total| total.checked_add(value.len()))
            .ok_or_else(|| BackupError::InvalidManifestMetadata {
                reason: format!(
                    "metadata total size exceeds {MAX_MANIFEST_METADATA_TOTAL_BYTES} bytes"
                ),
            })?;
        if total_bytes > MAX_MANIFEST_METADATA_TOTAL_BYTES {
            return Err(BackupError::InvalidManifestMetadata {
                reason: format!(
                    "metadata total size exceeds {MAX_MANIFEST_METADATA_TOTAL_BYTES} bytes"
                ),
            });
        }
    }
    Ok(())
}

/// Deserializes untrusted manifest metadata while enforcing entry-count, byte,
/// key, value, and unique-key bounds incrementally before allocating beyond
/// the configured ceilings.
pub(crate) fn deserialize_manifest_metadata<'de, D>(
    deserializer: D,
) -> Result<BTreeMap<String, String>, D::Error>
where
    D: Deserializer<'de>,
{
    struct MetadataVisitor;

    impl<'de> Visitor<'de> for MetadataVisitor {
        type Value = BTreeMap<String, String>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a bounded map of namespaced manifest metadata strings")
        }

        fn visit_map<A>(self, mut access: A) -> Result<Self::Value, A::Error>
        where
            A: MapAccess<'de>,
        {
            let mut map = BTreeMap::new();
            let mut total_bytes = 0_usize;
            while let Some((key, value)) = access.next_entry::<String, String>()? {
                if map.len() >= MAX_MANIFEST_METADATA_ENTRIES {
                    return Err(serde::de::Error::custom(format!(
                        "metadata exceeds the limit of {MAX_MANIFEST_METADATA_ENTRIES} entries"
                    )));
                }
                validate_manifest_metadata_key(&key).map_err(serde::de::Error::custom)?;
                validate_manifest_metadata_value(&value).map_err(serde::de::Error::custom)?;
                total_bytes = total_bytes
                    .checked_add(key.len())
                    .and_then(|total| total.checked_add(value.len()))
                    .ok_or_else(|| {
                        serde::de::Error::custom(format!(
                            "metadata total size exceeds {MAX_MANIFEST_METADATA_TOTAL_BYTES} bytes"
                        ))
                    })?;
                if total_bytes > MAX_MANIFEST_METADATA_TOTAL_BYTES {
                    return Err(serde::de::Error::custom(format!(
                        "metadata total size exceeds {MAX_MANIFEST_METADATA_TOTAL_BYTES} bytes"
                    )));
                }
                if map.insert(key, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate manifest metadata key"));
                }
            }
            if map.is_empty() {
                return Err(serde::de::Error::custom(
                    "explicit empty manifest metadata object is not permitted; omit the field instead",
                ));
            }
            Ok(map)
        }
    }

    deserializer.deserialize_map(MetadataVisitor)
}

pub(crate) fn merge_backup_metadata(
    mut base: BTreeMap<String, String>,
    overrides: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, BackupError> {
    for (key, value) in overrides {
        match base.get(key) {
            Some(existing) if existing != value => {
                return Err(BackupError::InvalidManifestMetadata {
                    reason: format!("conflicting backup metadata values for key {key}"),
                });
            }
            Some(_) => {}
            None => {
                base.insert(key.clone(), value.clone());
            }
        }
    }
    validate_manifest_metadata(&base)?;
    Ok(base)
}

fn valid_namespace(namespace: &str) -> bool {
    let mut segments = 0_usize;
    for segment in namespace.split('.') {
        segments += 1;
        if !is_bounded_segment(segment, false) {
            return false;
        }
    }
    segments >= 2
}

fn valid_name(name: &str) -> bool {
    !name.contains("..") && is_bounded_segment(name, true)
}

fn is_bounded_segment(segment: &str, allow_dot: bool) -> bool {
    let bytes = segment.as_bytes();
    let Some(first) = bytes.first() else {
        return false;
    };
    let Some(last) = bytes.last() else {
        return false;
    };
    is_lower_alnum(*first)
        && is_lower_alnum(*last)
        && bytes.iter().all(|byte| {
            is_lower_alnum(*byte) || matches!(*byte, b'-' | b'_') || (allow_dot && *byte == b'.')
        })
}

fn is_lower_alnum(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit()
}
