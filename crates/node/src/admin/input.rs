//! Local input for `engine admin`: the operator key from a file or the environment (never the
//! command line), TOML command payloads, the nonce reply, and the connection target a node URL
//! names.

use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use engine_core::auth::Operator;
use hyper::http::uri::Authority;
use k256::ecdsa::SigningKey;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::admin::pq_file::Passphrase;
use crate::admin::signer::AdminSigner;

/// Where the operator's keys may come from besides the command line: the environment, which `main` reads
/// and passes in, so tests give their own.
pub struct KeyEnv {
    /// `OPERATOR_KEY_FILE`: a file holding the key.
    pub key_file: Option<PathBuf>,
    /// `OPERATOR_KEY`: the key itself.
    pub key: Option<HexKey>,
    /// `OPERATOR_PQ_KEY_FILE`: the ML-DSA-65 key's passphrase-encrypted file.
    pub pq_key_file: Option<PathBuf>,
    /// `OPERATOR_PQ_PASSPHRASE_FILE`: a file holding that file's passphrase.
    pub pq_passphrase_file: Option<PathBuf>,
    /// `OPERATOR_PQ_PASSPHRASE`: the passphrase itself.
    pub pq_passphrase: Option<Passphrase>,
}

/// A private key in hex, as read from a file or the environment. `Debug` and `Display` hide it.
pub struct HexKey(pub String);

/// The body of `GET /v1/accounts/{address}/nonce`.
#[derive(Deserialize)]
pub(super) struct NonceView {
    pub(super) next_nonce: u64,
}

impl fmt::Debug for HexKey {
    /// Redacted.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HexKey(<redacted>)")
    }
}

impl fmt::Display for HexKey {
    /// Redacted.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl KeyEnv {
    /// The keys `var` reads from the environment: `OPERATOR_KEY_FILE`, `OPERATOR_KEY`, `OPERATOR_PQ_KEY_FILE`,
    /// `OPERATOR_PQ_PASSPHRASE_FILE` and `OPERATOR_PQ_PASSPHRASE`. A path is taken as the platform gives it; a key or
    /// passphrase that is not UTF-8 counts as unset.
    pub fn read(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Self {
        let text = |name: &str| var(name).and_then(|value| value.into_string().ok());
        Self {
            key_file: var("OPERATOR_KEY_FILE").map(PathBuf::from),
            key: text("OPERATOR_KEY").map(HexKey),
            pq_key_file: var("OPERATOR_PQ_KEY_FILE").map(PathBuf::from),
            pq_passphrase_file: var("OPERATOR_PQ_PASSPHRASE_FILE").map(PathBuf::from),
            pq_passphrase: text("OPERATOR_PQ_PASSPHRASE").map(Passphrase::new),
        }
    }
}

/// The operator's signing key: from the `--key-file` flag if given, else `env`'s file, else `env`'s key.
/// Error cases:
/// - see `operator_key`
pub(super) fn resolve_key(flag: Option<&Path>, env: KeyEnv) -> anyhow::Result<SigningKey> {
    operator_key(flag.or(env.key_file.as_deref()), env.key)
}

/// The operator's signing key: from `key_file` if given, else `env_key`, the value of
/// `OPERATOR_KEY`.
/// Error cases:
/// - neither is given, or the file cannot be read
/// - the key is not a secp256k1 private key in hex
pub(super) fn operator_key(key_file: Option<&Path>, env_key: Option<HexKey>) -> anyhow::Result<SigningKey> {
    let HexKey(text) = match key_file {
        Some(path) => HexKey(std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?),
        None => env_key.context("no operator key: pass --key-file, or set OPERATOR_KEY_FILE or OPERATOR_KEY")?,
    };
    // The errors name neither the key nor the bytes that failed to parse.
    hex::decode(text.trim().trim_start_matches("0x"))
        .ok()
        .and_then(|bytes| SigningKey::from_slice(&bytes).ok())
        .context("the operator key is not a secp256k1 private key in hex")
}

/// Reads a TOML file into `T`.
/// Error cases:
/// - the file cannot be read, or is not valid TOML for `T` (unknown keys included)
pub(super) fn read_toml<T: DeserializeOwned>(path: &Path) -> anyhow::Result<T> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

/// The host and port to connect to for `authority`: an IPv6 literal without its URL brackets, which
/// the `Host` header keeps, and port 443 when the URL names none.
pub(super) fn socket_target(authority: &Authority) -> (&str, u16) {
    let host = authority.host();
    let host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    (host, authority.port_u16().unwrap_or(443))
}

/// The operator `signer` signs as: the configured one, or with `rotated`, the signer's own pair on the
/// configured chain and vault. The node, which checks a signature against the pair the log records,
/// refuses a rotated pair the log does not name.
/// Error cases:
/// - without `rotated`, the signer's ECDSA key is not the configured operator's, or its ML-DSA-65 key, if any, is
///   not the one the configured operator names
pub(super) fn signing_operator(
    configured: Operator,
    signer: &AdminSigner,
    rotated: bool,
    config: &Path,
) -> anyhow::Result<Operator> {
    let (address, pq_key_id) = (signer.address(), signer.pq_key_id());
    if rotated {
        return Ok(Operator { address, pq_key_id, ..configured });
    }
    if address != configured.address {
        bail!("the key is not the operator key {} in {}", configured.address, config.display());
    }
    if let Some(id) = pq_key_id.filter(|id| Some(*id) != configured.pq_key_id) {
        bail!(
            "the ML-DSA-65 key {id} is not the operator's ML-DSA-65 key {:?} in {}",
            configured.pq_key_id,
            config.display()
        );
    }
    Ok(configured)
}

#[cfg(test)]
mod tests;
