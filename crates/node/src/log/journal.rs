//! The log's post-quantum cover and the enclave's journal check: entries outside the command prefix, which no
//! command's identity includes, so writing them changes no seal, link or prefix.
//!
//! - A `pq` entry (`PqSeal`) is its signer's ML-DSA-65 seal over the commands through `seq`: over the command seal
//!   chain's link after that command, which restarts at each checkpoint, and over the cumulative command prefix
//!   after it, which never does, so it covers every command before it in the log by keccak-256 and SHA-256 second
//!   preimage resistance. Each names its signer's seal before it, so a seal the host strips breaks the next one.
//! - A `mac` entry (`JournalMac`) ends every batch the enclave writes, and stands right before each checkpoint entry: a
//!   128-bit HMAC-SHA256 under a key derived from the journal key, over its own place in the log, the link after the
//!   entry before it and the SHA-256 of every line's bytes since the `mac` line before it, that line included
//!   (`lines`). Only the enclave holds the key, so its recovery can tell its own writes, every line of them, from a
//!   tail the host appended or a line it changed.
//! - A `signer` entry (`SignerKey`) carries a signer's ML-DSA-65 public key, before its first seal in each segment.
//!   A verifier takes it only under the key id it expects from outside the log.

use anyhow::Context;
use engine_core::eip712::B256;
use engine_core::types::AccountId;
use engine_wire::PqPublicKey;
use hmac::Mac as _;
use serde::{Deserialize, Serialize};
use sha3::{Digest, Keccak256};

use crate::log::{CheckpointDomain, Offset};

/// The domain tag of a seal's digest.
const PQ_SEAL_TAG: &[u8] = b"engine.log.pq-seal.v1";
/// The domain tag of a journal MAC's input.
const JOURNAL_TAG: &[u8] = b"engine.journal.v1";
/// The domain tag of the journal MAC key's derivation from the journal key.
const JOURNAL_KEY_TAG: &[u8] = b"engine.journal.key.v1";
/// A journal MAC's length: HMAC-SHA256 truncated to 128 bits.
const MAC_BYTES: usize = 16;

/// A signer's ML-DSA-65 seal over the commands through `seq` (see the module doc).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PqSeal {
    pub signer: AccountId,
    pub domain: CheckpointDomain,
    pub seq: u64,
    /// The command seal chain's link after the command at `seq` (`command_link`).
    pub link: B256,
    /// The cumulative command prefix after the command at `seq` (`extend_command_prefix`).
    pub prefix: B256,
    /// The seq the signer's previous seal in this log names; none for its first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<u64>,
    /// ML-DSA-65 over `engine.hybrid.v1 ‖ digest()`, in standard base64.
    pub signature: String,
}

/// A journal MAC over the entry's own place in the log, the link after the entry before it and the lines since the
/// `mac` line before it, as hex.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JournalMac {
    pub tag: String,
    /// The digest of the lines before it that the read that parsed it found (`lines::Lines`), if it knew them: no part
    /// of the entry, which two equal tags make equal.
    #[serde(skip)]
    pub(crate) lines: Option<B256>,
}

impl PartialEq for JournalMac {
    /// Equal tags, whatever reads found them.
    fn eq(&self, other: &Self) -> bool {
        self.tag == other.tag
    }
}

impl Eq for JournalMac {}

/// A signer's ML-DSA-65 public key, in standard base64.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignerKey {
    pub signer: AccountId,
    pub pq_public_key: String,
}

/// The key a journal MAC is made under: derived from the enclave's journal key under its own tag, so it shares
/// nothing with the chart history's row key.
#[derive(Clone)]
pub(crate) struct JournalKey([u8; 32]);

impl std::fmt::Debug for JournalKey {
    /// Names the type, never the key.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JournalKey(..)")
    }
}

impl JournalKey {
    /// The MAC key derived from `journal_key`, the enclave's sealed journal key.
    pub(crate) fn derive(journal_key: &[u8; 32]) -> Self {
        let mut hash = sha2::Sha256::default();
        sha2::Digest::update(&mut hash, JOURNAL_KEY_TAG);
        sha2::Digest::update(&mut hash, journal_key);
        Self(sha2::Digest::finalize(hash).into())
    }

    /// The HMAC over a `mac` entry's input: the tag, the deployment, the entry's offset, `link`, and `lines`, the digest of
    /// the lines since the `mac` line before it.
    fn mac(&self, domain: CheckpointDomain, at: Offset, link: B256, lines: B256) -> hmac::Hmac<sha2::Sha256> {
        let mut mac = <hmac::Hmac<sha2::Sha256> as hmac::digest::KeyInit>::new_from_slice(&self.0)
            .expect("HMAC takes a key of any length");
        mac.update(JOURNAL_TAG);
        mac.update(&domain.chain_id.to_be_bytes());
        mac.update(&domain.vault.0);
        mac.update(&at.seq.to_be_bytes());
        mac.update(&at.index.to_be_bytes());
        mac.update(&link.0);
        mac.update(&lines.0);
        mac
    }

    /// The `mac` entry at `at`, after an entry whose link is `link` and lines whose digest is `lines`.
    pub(crate) fn entry(&self, domain: CheckpointDomain, at: Offset, link: B256, lines: B256) -> JournalMac {
        let tag = hex::encode(&self.mac(domain, at, link, lines).finalize().into_bytes()[..MAC_BYTES]);
        JournalMac { tag, lines: Some(lines) }
    }

    /// Whether `mac`, read at `at`, is this key's over `link` and the lines whose digest is `lines` in `domain`,
    /// compared in constant time.
    pub(crate) fn verifies(
        &self,
        mac: &JournalMac,
        domain: CheckpointDomain,
        at: Offset,
        link: B256,
        lines: B256,
    ) -> bool {
        let Ok(tag) = hex::decode(&mac.tag) else { return false };
        tag.len() == MAC_BYTES && self.mac(domain, at, link, lines).verify_truncated_left(&tag).is_ok()
    }
}

impl PqSeal {
    /// The digest the ML-DSA signature covers (see the module doc): the tag, the deployment, the signer, the seq,
    /// the link, the prefix and the previous seal's seq.
    pub(crate) fn digest(&self) -> [u8; 32] {
        let mut hash = Keccak256::new();
        hash.update(PQ_SEAL_TAG);
        hash.update(self.domain.chain_id.to_be_bytes());
        hash.update(self.domain.vault.0);
        hash.update(self.signer.0);
        hash.update(self.seq.to_be_bytes());
        hash.update(self.link.0);
        hash.update(self.prefix.0);
        match self.previous {
            Some(previous) => {
                hash.update([1]);
                hash.update(previous.to_be_bytes());
            }
            None => hash.update([0]),
        }
        hash.finalize().into()
    }

    /// Checks the signature under `key`, the signer's ML-DSA-65 key as the verifier expects it.
    /// Error cases:
    /// - the signature is not 3,309 bytes of base64, or not `key`'s over the seal's digest
    pub(crate) fn verify(&self, key: &PqPublicKey) -> anyhow::Result<()> {
        engine_wire::verify_pq(key, &self.digest(), &self.signature)
            .with_context(|| format!("the pq seal of seq {} by {}", self.seq, self.signer))
    }
}

impl SignerKey {
    /// The entry carrying `key` for `signer`.
    pub(crate) fn of(signer: AccountId, key: &PqPublicKey) -> Self {
        Self { signer, pq_public_key: key.to_base64() }
    }

    /// The key the entry carries.
    /// Error cases:
    /// - it is not 1,952 bytes of standard base64
    pub(crate) fn key(&self) -> anyhow::Result<PqPublicKey> {
        PqPublicKey::from_base64(&self.pq_public_key).with_context(|| format!("the signer entry of {}", self.signer))
    }
}

#[cfg(test)]
mod checkpoint_tests;
pub(crate) mod frontier;
pub(crate) mod lines;
#[cfg(test)]
mod scenario;

/// The seq the last `pq` seal by `signer` under `key` that `vouched` accepts, in the newest segments of the log in
/// `dir`, names: what a sequencer's next seal names as its previous when its recovery went on from a snapshot that
/// carries no seals, each line read by the parser the replay reads it with, however its JSON is spelled. A seal that
/// does not verify under `key` is not the signer's, whoever wrote it.
/// Error cases:
/// - a segment cannot be read, or a seal's line is no entry
pub(crate) fn last_seal(
    dir: &std::path::Path,
    signer: AccountId,
    key: &PqPublicKey,
    vouched: impl Fn(&PqSeal) -> bool,
) -> anyhow::Result<Option<u64>> {
    let files = crate::log::segments::list_segments(dir)?;
    let newest = files.iter().rev().take(frontier::SEGMENTS);
    for (_, path) in newest {
        let input =
            std::io::BufReader::new(std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?);
        let mut seals = Vec::new();
        crate::log::read_lines(input, |n, line| {
            if line.ends_with(b"\n")
                && let Some(crate::log::LogEntry::Pq(seal)) = crate::log::parse_line(n, line)?
                && seal.signer == signer
            {
                seals.push(seal);
            }
            Ok(())
        })
        .with_context(|| format!("segment {}", path.display()))?;
        if let Some(seal) = seals.into_iter().rev().find(|seal| vouched(seal) && seal.verify(key).is_ok()) {
            return Ok(Some(seal.seq));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests;
