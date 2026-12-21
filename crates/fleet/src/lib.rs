//! Environment inputs and deployment coordination for externally deployed domains.
//!
//! This crate never infers authority from a source checkout, cluster facts or an
//! unverified event. The caller supplies a separately administered trust root.

#![forbid(unsafe_code)]

pub mod catalog;
#[cfg(feature = "coordinator")]
pub mod fence;
#[cfg(feature = "coordinator")]
pub mod identity;
#[cfg(feature = "coordinator")]
pub mod inbox;
#[cfg(feature = "coordinator")]
pub mod placement;
pub mod profile;
pub mod projection;
#[cfg(feature = "coordinator")]
pub mod retention;
pub mod signals;
pub mod signature;
pub mod target;
#[cfg(feature = "coordinator")]
pub mod waves;

use serde::de::DeserializeOwned;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("invalid {0}: malformed, duplicate, unknown, missing or out-of-range field")]
    Document(&'static str),
    #[error("invalid canonical representation")]
    Encoding(#[from] compiler_core::Error),
    /// The journal accepted a command its independent witness has yet to sign.
    /// Nothing is authorized until it does, but the caller may read again.
    #[error("independent witness has not anchored this {0} head")]
    Unwitnessed(&'static str),
}

pub type Result<T> = std::result::Result<T, Error>;

fn require(ok: bool, message: &'static str) -> Result<()> {
    ok.then_some(()).ok_or(Error::Invalid(message))
}

/// Parse bounded strict JSON. Never forward parser errors containing values.
///
/// # Errors
/// Rejects duplicate keys including within maps, unsupported numbers and schema errors.
pub fn decode<T: DeserializeOwned + serde::Serialize>(
    raw: &str,
    limit: usize,
    kind: &'static str,
) -> Result<T> {
    let value =
        compiler_core::parse_bounded(raw, limit, kind).map_err(|_| Error::Document(kind))?;
    // Serde also accepts positional arrays for structs and object tags for
    // unit variants. Reject shape changes before digesting or signing. JSON
    // object key order and whitespace remain irrelevant.
    let typed = T::deserialize(&value).map_err(|_| Error::Document(kind))?;
    if serde_json::to_value(&typed).map_err(|_| Error::Document(kind))? != value {
        return Err(Error::Document(kind));
    }
    Ok(typed)
}

fn label(s: &str) -> bool {
    (1..=63).contains(&s.len())
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn hostname(s: &str) -> bool {
    s.len() <= 253 && s.contains('.') && s.split('.').all(label)
}

fn uid(s: &str) -> bool {
    (1..=128).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn sha256(s: &str) -> bool {
    s.strip_prefix("sha256:").is_some_and(|v| {
        v.len() == 64
            && v.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}
