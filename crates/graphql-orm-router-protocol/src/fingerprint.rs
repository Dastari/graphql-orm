use sha2::{Digest, Sha256};

/// A canonical SHA-256 fingerprint used in protocol advertisements.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Deserialize, serde::Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct Fingerprint(String);

impl Fingerprint {
    /// Calculates a SHA-256 fingerprint for `bytes`.
    pub fn sha256(bytes: impl AsRef<[u8]>) -> Self {
        let digest = Sha256::digest(bytes.as_ref());
        Self(format!("sha256:{digest:x}"))
    }

    /// Streams canonical JSON serialization of `value` directly into SHA-256
    /// without allocating an intermediate byte buffer.
    pub(crate) fn sha256_json(value: &impl serde::Serialize) -> Self {
        struct Sha256Writer(Sha256);

        impl std::io::Write for Sha256Writer {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.update(buf);
                Ok(buf.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let mut writer = Sha256Writer(Sha256::new());
        serde_json::to_writer(&mut writer, value)
            .expect("protocol fingerprint inputs always serialize");
        let digest = writer.0.finalize();
        Self(format!("sha256:{digest:x}"))
    }

    /// Returns the canonical text form, for example `sha256:abc...`.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Fingerprint {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let Some(hex) = value.strip_prefix("sha256:") else {
            return Err("fingerprint must start with sha256:".to_string());
        };
        if hex.len() != 64
            || !hex
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err("fingerprint must contain 64 lowercase hexadecimal characters".to_string());
        }
        Ok(Self(value))
    }
}

impl From<Fingerprint> for String {
    fn from(value: Fingerprint) -> Self {
        value.0
    }
}
