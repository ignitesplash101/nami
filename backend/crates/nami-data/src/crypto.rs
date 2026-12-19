//! Optional AES-256-GCM field-level encryption at rest for sensitive portfolio payloads.
//!
//! Format: `"enc:v1:<base64url_12byte_nonce>:<base64url_ciphertext_and_tag>"`.
//! Associated Authenticated Data (AAD) binds every ciphertext to `(collection, doc_id, field)`
//! so encrypted blobs cannot be replayed across documents.
//! Legacy unencrypted values pass through transparently on read so existing production
//! portfolios remain readable before and after enabling `PORTFOLIO_ENCRYPTION_KEY`.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use nami_core::errors::{NamiError, Result};
use rand::RngCore;
use serde::de::DeserializeOwned;
use serde::Serialize;

const ENVELOPE_PREFIX: &str = "enc:v1:";

#[derive(Clone)]
pub struct FieldCipher {
    key_bytes: [u8; 32],
    previous_keys: Vec<[u8; 32]>,
}

impl std::fmt::Debug for FieldCipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FieldCipher")
            .field("key", &"[REDACTED]")
            .field("previous_keys_count", &self.previous_keys.len())
            .finish()
    }
}

fn decode_32byte_key(raw: &str, env_label: &str) -> Result<[u8; 32]> {
    let trimmed = raw.trim();
    let bytes = if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        hex::decode(trimmed)
            .map_err(|e| NamiError::Config(format!("Invalid hex {env_label}: {e}")))?
    } else {
        URL_SAFE_NO_PAD
            .decode(trimmed)
            .or_else(|_| STANDARD.decode(trimmed))
            .map_err(|e| NamiError::Config(format!("Invalid base64 {env_label}: {e}")))?
    };
    if bytes.len() != 32 {
        return Err(NamiError::Config(format!(
            "{env_label} must decode to exactly 32 bytes (got {}).",
            bytes.len()
        )));
    }
    let mut key_bytes = [0_u8; 32];
    key_bytes.copy_from_slice(&bytes);
    Ok(key_bytes)
}

impl FieldCipher {
    /// Parse a 32-byte key from hex (64 chars) or base64 / base64url.
    pub fn from_encoded_key(raw: &str) -> Result<Self> {
        let key_bytes = decode_32byte_key(raw, "PORTFOLIO_ENCRYPTION_KEY")?;
        Ok(Self {
            key_bytes,
            previous_keys: Vec::new(),
        })
    }

    /// Attach one or more comma-separated previous keys (for zero-downtime key rotation).
    /// All new writes encrypt with the primary key; reads try primary first, then previous keys.
    pub fn with_previous_encoded_keys(mut self, raw_list: &str) -> Result<Self> {
        for item in raw_list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let k = decode_32byte_key(item, "PORTFOLIO_ENCRYPTION_KEY_PREVIOUS")?;
            if k != self.key_bytes && !self.previous_keys.contains(&k) {
                self.previous_keys.push(k);
            }
        }
        Ok(self)
    }

    pub fn encrypt_json<T: Serialize>(&self, aad: &str, value: &T) -> Result<String> {
        let plaintext = serde_json::to_vec(value)
            .map_err(|e| NamiError::Internal(format!("Field encryption serialize failed: {e}")))?;
        self.encrypt_bytes(aad, &plaintext)
    }

    pub fn encrypt_bytes(&self, aad: &str, plaintext: &[u8]) -> Result<String> {
        let key = Key::<Aes256Gcm>::from_slice(&self.key_bytes);
        let cipher = Aes256Gcm::new(key);
        let mut nonce_bytes = [0_u8; 12];
        rand::thread_rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ct = cipher
            .encrypt(
                nonce,
                Payload {
                    msg: plaintext,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| NamiError::Internal("AES-256-GCM field encryption failed.".to_string()))?;
        Ok(format!(
            "{ENVELOPE_PREFIX}{}:{}",
            URL_SAFE_NO_PAD.encode(nonce_bytes),
            URL_SAFE_NO_PAD.encode(ct)
        ))
    }

    pub fn decrypt_bytes(&self, aad: &str, envelope: &str) -> Result<Vec<u8>> {
        let Some(rest) = envelope.strip_prefix(ENVELOPE_PREFIX) else {
            return Err(NamiError::Internal(
                "Invalid encrypted field envelope prefix.".to_string(),
            ));
        };
        let Some((nonce_b64, ct_b64)) = rest.split_once(':') else {
            return Err(NamiError::Internal(
                "Malformed encrypted field envelope.".to_string(),
            ));
        };
        let nonce_bytes = URL_SAFE_NO_PAD
            .decode(nonce_b64)
            .map_err(|_| NamiError::Internal("Invalid encrypted field nonce.".to_string()))?;
        if nonce_bytes.len() != 12 {
            return Err(NamiError::Internal(
                "Encrypted field nonce must be 12 bytes.".to_string(),
            ));
        }
        let ct = URL_SAFE_NO_PAD
            .decode(ct_b64)
            .map_err(|_| NamiError::Internal("Invalid encrypted field ciphertext.".to_string()))?;

        let nonce = Nonce::from_slice(&nonce_bytes);
        for key_slice in std::iter::once(&self.key_bytes).chain(self.previous_keys.iter()) {
            let key = Key::<Aes256Gcm>::from_slice(key_slice);
            let cipher = Aes256Gcm::new(key);
            let payload = Payload {
                msg: &ct,
                aad: aad.as_bytes(),
            };
            if let Ok(plain) = cipher.decrypt(nonce, payload) {
                return Ok(plain);
            }
        }
        Err(NamiError::Internal(
            "Failed to decrypt sensitive portfolio field (wrong key or tampered AAD).".to_string(),
        ))
    }

    pub fn decrypt_json<T: DeserializeOwned>(&self, aad: &str, envelope: &str) -> Result<T> {
        let bytes = self.decrypt_bytes(aad, envelope)?;
        serde_json::from_slice(&bytes)
            .map_err(|e| NamiError::Internal(format!("Decrypted field JSON parse failed: {e}")))
    }
}

pub fn is_encrypted_envelope(s: &str) -> bool {
    s.starts_with(ENVELOPE_PREFIX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn roundtrip_encrypt_decrypt_and_reject_aad_tamper() {
        let hex_key = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let cipher = FieldCipher::from_encoded_key(hex_key).unwrap();
        let secret_payload = json!({"ticker": "NVDA", "quantity": 100.0});
        let enc = cipher
            .encrypt_json("portfolios/pf_1/positions", &secret_payload)
            .unwrap();
        assert!(is_encrypted_envelope(&enc));
        assert!(!enc.contains("NVDA"));

        let dec: serde_json::Value = cipher
            .decrypt_json("portfolios/pf_1/positions", &enc)
            .unwrap();
        assert_eq!(dec, secret_payload);

        // Wrong AAD must fail closed.
        assert!(cipher
            .decrypt_bytes("portfolios/pf_2/positions", &enc)
            .is_err());

        // Debug must redact the key.
        let dbg = format!("{cipher:?}");
        assert!(dbg.contains("[REDACTED]"));
        assert!(!dbg.contains("012345"));
    }

    #[test]
    fn key_ring_rotation_decrypts_previous_keys_and_encrypts_with_primary() {
        let old_key = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let new_key = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
        let old_cipher = FieldCipher::from_encoded_key(old_key).unwrap();
        let rotated = FieldCipher::from_encoded_key(new_key)
            .unwrap()
            .with_previous_encoded_keys(old_key)
            .unwrap();

        let payload = json!({"positions": [{"ticker": "SPY", "qty": 42}]});
        let legacy_ct = old_cipher
            .encrypt_json("portfolios/p1/positions", &payload)
            .unwrap();
        let dec: serde_json::Value = rotated
            .decrypt_json("portfolios/p1/positions", &legacy_ct)
            .unwrap();
        assert_eq!(dec, payload);

        let fresh_ct = rotated
            .encrypt_json("portfolios/p1/positions", &payload)
            .unwrap();
        // Old key cannot decrypt ciphertexts created under the rotated primary key.
        assert!(old_cipher
            .decrypt_bytes("portfolios/p1/positions", &fresh_ct)
            .is_err());
        let dec_fresh: serde_json::Value = rotated
            .decrypt_json("portfolios/p1/positions", &fresh_ct)
            .unwrap();
        assert_eq!(dec_fresh, payload);
    }
}
