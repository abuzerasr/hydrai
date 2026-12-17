//! Secrets at rest (AES-256-GCM) and caller keys (random, stored as SHA-256).

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{anyhow, bail, Result};
use base64::Engine;
use rand::{distributions::Alphanumeric, Rng, RngCore};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

pub const KEY_PREFIX: &str = "hyd_";

pub fn parse_secret_key(b64: &str) -> Result<[u8; 32]> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|_| anyhow!("secret key is not valid base64"))?;
    if bytes.len() != 32 {
        bail!("secret key must decode to exactly 32 bytes, got {}", bytes.len());
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Ok(out)
}

/// Returns nonce (12 bytes) followed by the ciphertext.
pub fn encrypt(key: &[u8; 32], plain: &str) -> Result<Vec<u8>> {
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| anyhow!("bad key"))?;
    let mut nonce = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut nonce);
    let ct = cipher
        .encrypt(Nonce::from_slice(&nonce), plain.as_bytes())
        .map_err(|_| anyhow!("encryption failed"))?;
    let mut out = nonce.to_vec();
    out.extend(ct);
    Ok(out)
}

pub fn decrypt(key: &[u8; 32], blob: &[u8]) -> Result<String> {
    if blob.len() < 12 + 16 {
        bail!("secret blob too short");
    }
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| anyhow!("bad key"))?;
    let (nonce, ct) = blob.split_at(12);
    let plain = cipher
        .decrypt(Nonce::from_slice(nonce), ct)
        .map_err(|_| anyhow!("secret could not be decrypted (wrong HYDRAI_SECRET_KEY?)"))?;
    Ok(String::from_utf8(plain)?)
}

/// A new caller key: `hyd_` + 40 random letters and digits (~238 bits).
pub fn new_api_key() -> String {
    let body: String = rand::thread_rng().sample_iter(&Alphanumeric).take(40).map(char::from).collect();
    format!("{KEY_PREFIX}{body}")
}

pub fn hash_key(key: &str) -> String {
    hex::encode(Sha256::digest(key.as_bytes()))
}

/// The part of a key that is safe to show: `hyd_AbCd…`.
pub fn display_prefix(key: &str) -> String {
    key.chars().take(KEY_PREFIX.len() + 6).collect()
}

pub fn constant_time_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypt_round_trip_and_tamper_detection() {
        let key = [7u8; 32];
        let blob = encrypt(&key, "sk-secret-value").unwrap();
        assert!(!blob.windows(6).any(|w| w == b"sk-sec"), "plaintext must not appear in the blob");
        assert_eq!(decrypt(&key, &blob).unwrap(), "sk-secret-value");

        let mut bad = blob.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(decrypt(&key, &bad).is_err());
        assert!(decrypt(&[8u8; 32], &blob).is_err());
    }

    #[test]
    fn api_keys_are_random_and_hash_stably() {
        let a = new_api_key();
        let b = new_api_key();
        assert_ne!(a, b);
        assert!(a.starts_with(KEY_PREFIX) && a.len() == 44);
        assert_eq!(hash_key(&a), hash_key(&a));
        assert_ne!(hash_key(&a), hash_key(&b));
        assert_eq!(display_prefix(&a).len(), 10);
    }

    #[test]
    fn secret_key_must_be_32_bytes() {
        let ok = base64::engine::general_purpose::STANDARD.encode([1u8; 32]);
        assert!(parse_secret_key(&ok).is_ok());
        let short = base64::engine::general_purpose::STANDARD.encode([1u8; 16]);
        assert!(parse_secret_key(&short).is_err());
        assert!(parse_secret_key("not base64!!").is_err());
    }

    #[test]
    fn constant_time_compare() {
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "abcd"));
    }
}
