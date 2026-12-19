//! RustCrypto AEAD for bank credentials and temporary import sources.
//! Callers bind data to the purpose, owner and record identifier.
use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use anyhow::{Result, bail};

use base64::{Engine, engine::general_purpose::STANDARD};
use rand::RngCore;
pub fn encrypt(key: &[u8; 32], plaintext: &str, aad: &str) -> Result<String> {
    let cipher =
        Aes256Gcm::new_from_slice(key).map_err(|_| anyhow::anyhow!("Invalid encryption key"))?;
    let mut nonce = [0u8; 12];
    rand::rng().fill_bytes(&mut nonce);
    let encrypted = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plaintext.as_bytes(),
                aad: aad.as_bytes(),
            },
        )
        .map_err(|_| anyhow::anyhow!("Encryption failed"))?;
    let mut bytes = nonce.to_vec();
    bytes.extend(encrypted);
    Ok(format!("worth:v1:{}", STANDARD.encode(bytes)))
}
pub fn decrypt(key: &[u8; 32], ciphertext: &str, aad: &str) -> Result<String> {
    let encoded = ciphertext
        .strip_prefix("worth:v1:")
        .ok_or_else(|| anyhow::anyhow!("Expected Worth encrypted data"))?;
    let bytes = STANDARD.decode(encoded)?;
    if bytes.len() < 28 {
        bail!("Invalid encrypted data")
    };
    let cipher =
        Aes256Gcm::new_from_slice(key).map_err(|_| anyhow::anyhow!("Invalid encryption key"))?;
    let value = cipher
        .decrypt(
            Nonce::from_slice(&bytes[..12]),
            Payload {
                msg: &bytes[12..],
                aad: aad.as_bytes(),
            },
        )
        .map_err(|_| anyhow::anyhow!("Unable to open encrypted data. Check the configured key."))?;
    Ok(String::from_utf8(value)?)
}
