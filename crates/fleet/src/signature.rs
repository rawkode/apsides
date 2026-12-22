//! Ed25519 signatures over canonical, domain-separated payloads.
//! Public keys live in protected policy, never alongside untrusted facts.
use crate::{Error, Result, require};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair as _, UnparsedPublicKey};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Signed<T> {
    pub payload: T,
    pub signature: String,
}

pub struct Signer(Ed25519KeyPair);

impl Signer {
    /// Load a signing key provided by the trusted collector.
    ///
    /// # Errors
    /// Rejects malformed PKCS#8 bytes.
    pub fn from_pkcs8(key: &[u8]) -> Result<Self> {
        Ed25519KeyPair::from_pkcs8_maybe_unchecked(key)
            .map(Self)
            .map_err(|_| Error::Invalid("invalid Ed25519 private key"))
    }

    #[must_use]
    pub fn public_key(&self) -> String {
        STANDARD.encode(self.0.public_key())
    }

    /// # Errors
    /// Rejects payloads that cannot be canonically encoded.
    pub fn sign<T: Serialize>(&self, purpose: &str, payload: T) -> Result<Signed<T>> {
        let bytes = compiler_core::canonical_bytes(&(purpose, &payload))?;
        let signature = STANDARD.encode(self.0.sign(&bytes));
        Ok(Signed { payload, signature })
    }
}

pub(crate) fn public_key(raw: &str) -> Result<Vec<u8>> {
    let key = STANDARD
        .decode(raw)
        .map_err(|_| Error::Invalid("malformed Ed25519 public key"))?;
    require(key.len() == 32, "invalid Ed25519 public key length")?;
    Ok(key)
}

impl<T: Serialize> Signed<T> {
    /// # Errors
    /// Rejects invalid signatures, altered payloads, or the wrong key or purpose.
    pub fn verify(&self, purpose: &str, trusted_key: &str) -> Result<&T> {
        let signature = STANDARD
            .decode(&self.signature)
            .map_err(|_| Error::Invalid("malformed Ed25519 signature"))?;
        let bytes = compiler_core::canonical_bytes(&(purpose, &self.payload))?;
        UnparsedPublicKey::new(&ED25519, public_key(trusted_key)?)
            .verify(&bytes, &signature)
            .map_err(|_| Error::Invalid("signature does not match protected key and purpose"))?;
        Ok(&self.payload)
    }
}
