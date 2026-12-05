//! envelope encryption per workspace. every workspace (tenant) gets its own random
//! data key (DEK). the DEK is stored only wrapped by the master key (KEK). a
//! workspace secret (a pasted Stripe key, an llm key) is sealed with the DEK, with
//! the tenant id and the secret kind as associated data, so a sealed value copied to
//! another tenant or kind does not open.
//!
//! destroying a workspace's DEK makes every secret it sealed unreadable, even in a
//! backup taken before the delete (crypto shredding).
//!
//! the master key is local today (`PRICELAB_MASTER_KEY`, 32 bytes base64). `Kek` is
//! the seam for a cloud KMS: wrap and unwrap are the only calls a KMS has to answer.

use anyhow::{Result, anyhow, bail};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, KeyInit, Nonce};
use sha2::Digest;
use std::sync::Arc;

pub const MASTER_KEY_ENV: &str = "PRICELAB_MASTER_KEY";

/// a key that wraps data keys
pub trait Kek: Send + Sync {
    /// names the master key, stored next to each wrapped DEK so a rotation knows which one wrapped it
    fn id(&self) -> &str;
    fn wrap(&self, dek: &[u8; 32], ad: &[u8]) -> Result<Vec<u8>>;
    fn unwrap(&self, wrapped: &[u8], ad: &[u8]) -> Result<[u8; 32]>;
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).map_err(|e| anyhow!("no randomness from the os: {e}"))?;
    Ok(b)
}

fn seal_with(key: &[u8; 32], plain: &[u8], ad: &[u8]) -> Result<Vec<u8>> {
    let nonce: [u8; 12] = random()?;
    let ct = ChaCha20Poly1305::new(&Key::from(*key)).encrypt(&Nonce::from(nonce), Payload { msg: plain, aad: ad }).map_err(|_| anyhow!("encrypt failed"))?;
    let mut out = nonce.to_vec();
    out.extend(ct);
    Ok(out)
}

fn open_with(key: &[u8; 32], sealed: &[u8], ad: &[u8]) -> Result<Vec<u8>> {
    if sealed.len() < 12 + 16 {
        bail!("sealed value too short");
    }
    let (nonce, ct) = sealed.split_at(12);
    let nonce: [u8; 12] = nonce.try_into()?;
    ChaCha20Poly1305::new(&Key::from(*key)).decrypt(&Nonce::from(nonce), Payload { msg: ct, aad: ad }).map_err(|_| anyhow!("cannot open: wrong key, tenant or kind"))
}

/// the master key from the environment
pub struct LocalKek {
    key: [u8; 32],
    id: String,
}

impl LocalKek {
    pub fn from_b64(b64: &str) -> Result<Self> {
        let bytes = B64.decode(b64.trim()).map_err(|_| anyhow!("{MASTER_KEY_ENV} is not base64"))?;
        let key: [u8; 32] = bytes.as_slice().try_into().map_err(|_| anyhow!("{MASTER_KEY_ENV} must be 32 bytes (openssl rand -base64 32)"))?;
        // the id is a hash of the key, never the key
        let id = format!("local:{}", &hex::encode(sha2::Sha256::digest(key))[..12]);
        Ok(Self { key, id })
    }

    /// none when the variable is unset; an error when it is set but wrong
    pub fn from_env() -> Result<Option<Self>> {
        match std::env::var(MASTER_KEY_ENV) {
            Ok(v) if !v.trim().is_empty() => Self::from_b64(&v).map(Some),
            _ => Ok(None),
        }
    }
}

impl Kek for LocalKek {
    fn id(&self) -> &str {
        &self.id
    }
    fn wrap(&self, dek: &[u8; 32], ad: &[u8]) -> Result<Vec<u8>> {
        seal_with(&self.key, dek, ad)
    }
    fn unwrap(&self, wrapped: &[u8], ad: &[u8]) -> Result<[u8; 32]> {
        let dek = open_with(&self.key, wrapped, ad)?;
        dek.as_slice().try_into().map_err(|_| anyhow!("unwrapped data key has the wrong length"))
    }
}

#[derive(Clone)]
pub struct Envelope {
    pub kek: Arc<dyn Kek>,
}

/// a data key, wrapped for storage
pub struct WrappedDek {
    pub kek_id: String,
    pub wrapped: String,
}

fn dek_ad(tenant: &str) -> Vec<u8> {
    format!("pricelab:dek:{tenant}").into_bytes()
}

fn secret_ad(tenant: &str, kind: &str) -> Vec<u8> {
    format!("pricelab:secret:{tenant}|{kind}").into_bytes()
}

impl Envelope {
    /// a new data key for a tenant: (the key, its wrapped form to store)
    pub fn new_dek(&self, tenant: &str) -> Result<([u8; 32], WrappedDek)> {
        let dek: [u8; 32] = random()?;
        let wrapped = B64.encode(self.kek.wrap(&dek, &dek_ad(tenant))?);
        Ok((dek, WrappedDek { kek_id: self.kek.id().to_string(), wrapped }))
    }

    pub fn unwrap_dek(&self, tenant: &str, w: &WrappedDek) -> Result<[u8; 32]> {
        if w.kek_id != self.kek.id() {
            bail!("this data key was wrapped by master key {}, the server has {}", w.kek_id, self.kek.id());
        }
        let raw = B64.decode(&w.wrapped).map_err(|_| anyhow!("wrapped data key is not base64"))?;
        self.kek.unwrap(&raw, &dek_ad(tenant))
    }

    pub fn seal(dek: &[u8; 32], tenant: &str, kind: &str, plain: &str) -> Result<String> {
        Ok(B64.encode(seal_with(dek, plain.as_bytes(), &secret_ad(tenant, kind))?))
    }

    pub fn open(dek: &[u8; 32], tenant: &str, kind: &str, sealed: &str) -> Result<String> {
        let raw = B64.decode(sealed).map_err(|_| anyhow!("sealed secret is not base64"))?;
        Ok(String::from_utf8(open_with(dek, &raw, &secret_ad(tenant, kind))?)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(byte: u8) -> Envelope {
        Envelope { kek: Arc::new(LocalKek::from_b64(&B64.encode([byte; 32])).unwrap()) }
    }

    #[test]
    fn a_secret_opens_only_with_its_tenants_key_tenant_and_kind() {
        let e = env(7);
        let (dek_a, wa) = e.new_dek("ws_a").unwrap();
        let (dek_b, _) = e.new_dek("ws_b").unwrap();
        let sealed = Envelope::seal(&dek_a, "ws_a", "stripe_key", "sk_test_123").unwrap();
        assert!(!sealed.contains("sk_test"));
        assert_eq!(Envelope::open(&dek_a, "ws_a", "stripe_key", &sealed).unwrap(), "sk_test_123");
        assert!(Envelope::open(&dek_b, "ws_a", "stripe_key", &sealed).is_err(), "another tenant's key");
        assert!(Envelope::open(&dek_a, "ws_b", "stripe_key", &sealed).is_err(), "copied to another tenant");
        assert!(Envelope::open(&dek_a, "ws_a", "llm_key", &sealed).is_err(), "copied to another kind");
        // the wrapped key comes back only for its own tenant and master key
        assert_eq!(e.unwrap_dek("ws_a", &wa).unwrap(), dek_a);
        assert!(e.unwrap_dek("ws_b", &wa).is_err());
        assert!(env(8).unwrap_dek("ws_a", &wa).is_err());
        assert!(!wa.wrapped.is_empty() && !wa.kek_id.contains(&B64.encode([7u8; 32])));
    }

    #[test]
    fn a_wrong_master_key_is_refused_with_a_reason() {
        assert!(LocalKek::from_b64("not base64 !").is_err());
        assert!(LocalKek::from_b64(&B64.encode([1u8; 16])).is_err());
    }
}
