//! encryption at rest for oauth tokens (stripe, slack). the key comes from
//! PRICELAB_TOKEN_KEY (32 bytes, base64). without it, sign-in with Stripe and
//! Slack stay off: pricelab never stores a token in the clear.

use anyhow::{anyhow, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chacha20poly1305::{aead::Aead, ChaCha20Poly1305, Key, KeyInit, Nonce};

pub struct Vault(ChaCha20Poly1305);

impl Vault {
    pub fn from_env() -> Option<Vault> {
        let raw = std::env::var("PRICELAB_TOKEN_KEY").ok()?;
        Vault::from_b64(raw.trim()).ok()
    }

    pub fn from_b64(key: &str) -> Result<Vault> {
        let bytes = B64.decode(key).map_err(|_| anyhow!("PRICELAB_TOKEN_KEY is not base64"))?;
        if bytes.len() != 32 {
            return Err(anyhow!("PRICELAB_TOKEN_KEY must be 32 bytes"));
        }
        let key: [u8; 32] = bytes.as_slice().try_into()?;
        Ok(Vault(ChaCha20Poly1305::new(&Key::from(key))))
    }

    /// nonce (12 bytes) + ciphertext, base64
    pub fn seal(&self, plain: &str) -> Result<String> {
        let nonce_bytes: [u8; 12] = uuid::Uuid::new_v4().as_bytes()[..12].try_into().unwrap();
        let ct = self.0.encrypt(&Nonce::from(nonce_bytes), plain.as_bytes()).map_err(|_| anyhow!("encrypt failed"))?;
        let mut out = nonce_bytes.to_vec();
        out.extend(ct);
        Ok(B64.encode(out))
    }

    pub fn open(&self, sealed: &str) -> Result<String> {
        let raw = B64.decode(sealed).map_err(|_| anyhow!("sealed token is not base64"))?;
        if raw.len() < 13 {
            return Err(anyhow!("sealed token too short"));
        }
        let (nonce, ct) = raw.split_at(12);
        let nonce: [u8; 12] = nonce.try_into()?;
        let plain = self.0.decrypt(&Nonce::from(nonce), ct).map_err(|_| anyhow!("token cannot be decrypted with this key"))?;
        Ok(String::from_utf8(plain)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_round_trip_and_fail_with_another_key() {
        let a = Vault::from_b64(&B64.encode([1u8; 32])).unwrap();
        let b = Vault::from_b64(&B64.encode([2u8; 32])).unwrap();
        let sealed = a.seal("rt_secret").unwrap();
        assert!(!sealed.contains("rt_secret"));
        assert_eq!(a.open(&sealed).unwrap(), "rt_secret");
        assert!(b.open(&sealed).is_err());
    }
}
