//! This module defines a watcher's signed status. Every `engine watch` signs a status every `STATUS_INTERVAL_MS` with a
//! hybrid key of its own, and serves the newest one at `GET /v1/status`. A deployment lists each watcher by its URL,
//! its address and the id of its ML-DSA-65 key. The trading server reads every listed watcher, and a web page can read
//! them too. Each reader checks the status against the listed pair and the deployment it serves (`verify_status`), and
//! then puts the watcher in one of four states (`health`).
//!
//! The answer's body is the status as JSON. `status_digest` makes the status digest from the body's exact bytes. The
//! ECDSA signature, in the `STATUS_SIGNATURE_HEADER` header, signs the digest. The ML-DSA-65 signature, in
//! `STATUS_SIGNATURE_PQ_HEADER`, signs `engine.hybrid.v1` followed by the digest, as `engine_wire::hybrid` signs any
//! digest. The body carries the ML-DSA-65 public key, and a reader checks that the key's id is the listed one.

use serde::{Deserialize, Serialize};
use sha3::{Digest as _, Keccak256};

use crate::{PqPublicKey, Signer, verify_hybrid};

/// The tag that the digest of a status's body starts with.
pub const STATUS_TAG: &[u8] = b"engine.watcher-status.v1";
/// The version of the status this crate writes and reads.
pub const STATUS_VERSION: u32 = 1;
/// The status's route on a watcher.
pub const STATUS_PATH: &str = "/v1/status";
/// The header that carries the ECDSA signature, as `0x` hex.
pub const STATUS_SIGNATURE_HEADER: &str = "x-watcher-signature";
/// The header that carries the ML-DSA-65 signature, as base64.
pub const STATUS_SIGNATURE_PQ_HEADER: &str = "x-watcher-signature-pq";
/// How often a watcher signs a new status, which is every 30 seconds.
pub const STATUS_INTERVAL_MS: u64 = 30_000;
/// The age at which a status stops counting, which is two intervals, 60 seconds. A watcher whose newest status is
/// older is silent, and so is a watcher with no status.
pub const FRESH_WITHIN_MS: u64 = 2 * STATUS_INTERVAL_MS;
/// How far the last command of a watcher's copy may trail the reader's head before the watcher is behind, which is
/// 10 minutes by the commands' timestamps.
pub const BEHIND_AFTER_MS: u64 = 600_000;

/// What a watcher reports about itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatcherStatus {
    /// The status's version, `STATUS_VERSION`.
    pub version: u32,
    /// The key that signs the status.
    pub signer: StatusSigner,
    /// The watcher's release, which is the version of its `engine` binary.
    pub release: String,
    /// The deployment that the watcher watches, which is a chain and a vault. The vault is `0x` hex.
    pub chain_id: u64,
    pub vault: String,
    /// When the watcher signed the status, in milliseconds since the Unix epoch, by its own clock.
    pub signed_at_ms: u64,
    /// The last command of the watcher's copy of the log, if the copy holds one.
    pub copy: Option<Position>,
    /// The operator's log head, as its last signed heartbeat named it, if the stream gave one.
    pub operator_head_seq: Option<u64>,
    /// The newest checkpoint that the watcher judged to match its replay, and when.
    pub checkpoint: Option<Judged>,
    /// Each check the watcher runs, and whether it works.
    pub checks: Vec<CheckStatus>,
    /// The watcher's chain providers.
    pub providers: Providers,
    /// The account that a proving watcher strikes from, and its balance, if the watcher proves.
    pub proving: Option<Proving>,
}

/// The key that signs a status. The address is `0x` hex, and the ML-DSA-65 public key is base64.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusSigner {
    pub address: String,
    pub pq_public_key: String,
}

/// A command of the log, given by its sequence number and its timestamp in milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub seq: u64,
    pub stamp_ms: u64,
}

/// A checkpoint that the watcher found to match its replay. It gives the checkpoint's sequence number and its state
/// root as `0x` hex, and when the watcher compared them, in milliseconds since the Unix epoch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Judged {
    pub seq: u64,
    pub root: String,
    pub judged_at_ms: u64,
}

/// One check that the watcher runs, such as following the log or proving. `working` is false while the check fails,
/// and `detail` then says why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckStatus {
    pub name: String,
    pub working: bool,
    pub detail: Option<String>,
}

/// The watcher's chain providers. `Providers` gives how many providers the watcher has, and whether a strict majority
/// of them agreed at its last read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Providers {
    pub total: u32,
    pub majority: bool,
}

/// A proving watcher's account, as `0x` hex. It gives the account's balance and the watcher's configured minimum
/// balance, `prove.min_balance`, each in wei as a decimal string.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proving {
    pub account: String,
    pub balance_wei: String,
    pub needed_wei: String,
}

/// A watcher as a deployment lists it: its address and the id of its ML-DSA-65 key, which is the keccak-256 hash of the
/// key. It also names the deployment that the reader serves, which a status must name too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListedWatcher {
    pub address: [u8; 20],
    pub pq_key_id: [u8; 32],
    pub chain_id: u64,
    pub vault: [u8; 20],
}

/// The state that a reader puts a watcher in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Health {
    /// A fresh status that verifies, from a watcher that keeps up and whose every check works.
    Healthy,
    /// A fresh status that verifies, from a watcher that fails a test. Each reason names one.
    Behind { reasons: Vec<String> },
    /// No status that verifies was signed within `FRESH_WITHIN_MS`. The watcher answered nothing, or only an old
    /// status.
    Silent { reason: String },
    /// The watcher's last answer failed `verify_status`, or carried no signatures. The reason names the check.
    Unverified { reason: String },
}

/// Why a status does not verify.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum StatusError {
    #[error("the body is not a watcher status: {0}")]
    Malformed(String),
    #[error("the status is version {0}, not {STATUS_VERSION}")]
    Version(u32),
    #[error("the status names another address than the listed one")]
    OtherAddress,
    #[error("the status's ML-DSA-65 key is not the listed one")]
    OtherKey,
    #[error("the status names chain {chain_id} and vault {vault}, another deployment than this one")]
    OtherDeployment { chain_id: u64, vault: String },
    #[error("the signatures do not verify: {0}")]
    Signature(#[from] crate::Error),
}

/// The digest that a status's two signatures sign: keccak-256 of `STATUS_TAG` and the body's exact bytes.
pub fn status_digest(body: &[u8]) -> [u8; 32] {
    let mut hash = Keccak256::new();
    hash.update(STATUS_TAG);
    hash.update(body);
    hash.finalize().into()
}

/// Checks that `body` is a status that `listed` signed for `listed`'s deployment, and returns the status. `ecdsa` is
/// the ECDSA signature as `0x` hex, and `pq` is the ML-DSA-65 signature as base64.
/// Error cases:
/// - the body is no status of `STATUS_VERSION`
/// - the status names another address, or an ML-DSA-65 key whose id is not the listed one
/// - either signature is malformed, or is not the listed pair's signature over the body's digest
/// - the status names another chain or vault, as a watcher of another deployment that kept its key would
pub fn verify_status(body: &[u8], ecdsa: &str, pq: &str, listed: &ListedWatcher) -> Result<WatcherStatus, StatusError> {
    let status: WatcherStatus = serde_json::from_slice(body).map_err(|e| StatusError::Malformed(e.to_string()))?;
    if status.version != STATUS_VERSION {
        return Err(StatusError::Version(status.version));
    }
    if parse_address(&status.signer.address) != Some(listed.address) {
        return Err(StatusError::OtherAddress);
    }
    let key = PqPublicKey::from_base64(&status.signer.pq_public_key)
        .map_err(|_| StatusError::Malformed("the ML-DSA-65 public key is not 1,952 bytes of base64".to_owned()))?;
    if key.key_id() != listed.pq_key_id {
        return Err(StatusError::OtherKey);
    }
    verify_hybrid(&Signer::hybrid(listed.address, key), &status_digest(body), ecdsa, Some(pq))?;
    if status.chain_id != listed.chain_id || parse_address(&status.vault) != Some(listed.vault) {
        return Err(StatusError::OtherDeployment { chain_id: status.chain_id, vault: status.vault });
    }
    Ok(status)
}

/// Returns the state of a watcher whose status verified, at the reader's time `now_ms`. `head_stamp_ms` is the
/// timestamp of the newest command of the log that the reader knows. A reader that knows none passes `now_ms`.
///
/// A status signed more than `FRESH_WITHIN_MS` before `now_ms` leaves the watcher silent. Otherwise the watcher is
/// behind when any of these holds:
/// - its copy trails `head_stamp_ms` by more than `BEHIND_AFTER_MS`, or holds no command;
/// - a check that it runs is failing;
/// - no strict majority of its chain providers agreed at its last read;
/// - it proves, and its account's balance is below its configured minimum;
/// - it signed the status more than `FRESH_WITHIN_MS` after `now_ms`, so its clock is ahead of the reader's.
pub fn health(status: &WatcherStatus, now_ms: u64, head_stamp_ms: u64) -> Health {
    if now_ms.saturating_sub(status.signed_at_ms) > FRESH_WITHIN_MS {
        let age = (now_ms - status.signed_at_ms) / 1000;
        return Health::Silent { reason: format!("its newest status is {age} s old") };
    }
    let mut reasons = Vec::new();
    match status.copy {
        None => reasons.push("its copy of the log holds no command".to_owned()),
        Some(copy) if head_stamp_ms.saturating_sub(copy.stamp_ms) > BEHIND_AFTER_MS => {
            let behind = (head_stamp_ms - copy.stamp_ms) / 1000;
            reasons.push(format!("its copy trails the operator's head by {behind} s"));
        }
        Some(_) => {}
    }
    for check in status.checks.iter().filter(|check| !check.working) {
        let why = check.detail.as_deref().unwrap_or("it reports no reason");
        reasons.push(format!("its {} check is failing: {why}", check.name));
    }
    if !status.providers.majority {
        reasons.push(format!("no majority of its {} chain providers agreed", status.providers.total));
    }
    if let Some(proving) = &status.proving
        && wei(&proving.balance_wei) < wei(&proving.needed_wei)
    {
        reasons.push(format!(
            "its proving account holds {} wei, below its minimum of {} wei",
            proving.balance_wei, proving.needed_wei
        ));
    }
    if status.signed_at_ms > now_ms.saturating_add(FRESH_WITHIN_MS) {
        reasons.push("its clock is ahead of the reader's".to_owned());
    }
    if reasons.is_empty() { Health::Healthy } else { Health::Behind { reasons } }
}

/// Returns the amount that a decimal string gives, or zero for a string that gives none.
fn wei(text: &str) -> u128 {
    text.parse().unwrap_or(0)
}

/// Returns the 20 bytes that `text` gives as `0x` and 40 hex digits in either case.
fn parse_address(text: &str) -> Option<[u8; 20]> {
    let mut bytes = [0u8; 20];
    hex::decode_to_slice(text.strip_prefix("0x")?, &mut bytes).ok()?;
    Some(bytes)
}

#[cfg(test)]
mod tests;
