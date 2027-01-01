//! A rebuilt interval link as the log holds it (`LogEntry::Link`).
//!
//! The entry holds the signed checkpoint at an earlier seq and the deposit accounting at that seq. It also holds the
//! signer's hybrid signature over that accounting. The checkpoint's own signature covers the checkpoint alone. This
//! one covers the accounting a recovery reads from the entry, so a copy whose host altered it fails every replay.

use anyhow::Context;
use engine_core::eip712::B256;
use engine_core::types::AccountId;
use engine_wire::PqPublicKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use sha3::Keccak256;

use crate::checkpoints::Work;
use crate::tee::{EnclaveKey, SignerPair, StoredSignature, verify_stored};

/// The domain of a link's signature.
const TAG: &[u8] = b"engine.rebuilt-link.v1";

/// A rebuilt interval link as the log holds it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkEntry {
    /// The signed checkpoint and the custody work at its seq.
    pub(crate) work: Work,
    /// ECDSA over `digest` as `0x` hex, and the ML-DSA-65 public key and signature in base64.
    pub(crate) signature: String,
    pub(crate) pq_public_key: String,
    pub(crate) pq_signature: String,
}

impl LinkEntry {
    /// Returns `work` as a link entry, its accounting signed with both halves of `key`, the key that signed its
    /// checkpoint.
    /// Error cases:
    /// - the work cannot be encoded, or the key fails to sign
    pub(crate) fn sign(work: Work, key: &EnclaveKey) -> anyhow::Result<Self> {
        let encoded = serde_json::to_vec(&work).context("encoding a rebuilt link's work")?;
        let signed = key.sign_stored(|pq_key_id| digest(&encoded, pq_key_id))?;
        let StoredSignature { signature, pq_public_key, pq_signature } = signed;
        Ok(Self { work, signature, pq_public_key, pq_signature })
    }

    /// Checks that the key that signed the link's checkpoint also signed its accounting, with both halves. The ECDSA
    /// half must recover the checkpoint's signer, over a digest that names the ML-DSA key the entry carries. The
    /// ML-DSA half must verify under that key. With `expected`, the id of the ML-DSA key the replay holds the signer's
    /// seals to, the carried key must have that id, so the ECDSA half alone cannot sign a link.
    /// Error cases:
    /// - the checkpoint names no signer, the work cannot be encoded, the carried key is none or not `expected`'s, or a
    ///   half does not verify
    pub(crate) fn verify(&self, expected: Option<[u8; 32]>) -> anyhow::Result<()> {
        let address: AccountId = self.work.checkpoint.signer.parse().context("the rebuilt link's signer")?;
        let key = PqPublicKey::from_base64(&self.pq_public_key).context("the rebuilt link's ML-DSA key")?;
        if let Some(expected) = expected {
            anyhow::ensure!(
                key.key_id() == expected,
                "the rebuilt link at seq {} carries another ML-DSA key than its signer {address}'s",
                self.work.checkpoint.seq
            );
        }
        let encoded = serde_json::to_vec(&self.work).context("encoding a rebuilt link's work")?;
        let signed = StoredSignature {
            signature: self.signature.clone(),
            pq_public_key: self.pq_public_key.clone(),
            pq_signature: self.pq_signature.clone(),
        };
        let pair = SignerPair { address, pq_key_id: B256::from(key.key_id()) };
        verify_stored(pair, |pq_key_id| digest(&encoded, pq_key_id), &signed)
            .with_context(|| format!("the rebuilt link at seq {} is not its signer's", self.work.checkpoint.seq))
    }
}

/// What a link's signature signs: its domain, the signer's ML-DSA key id, and the SHA-256 of its work's encoding.
fn digest(encoded: &[u8], pq_key_id: B256) -> [u8; 32] {
    let mut hash = <Keccak256 as sha3::Digest>::new();
    sha3::Digest::update(&mut hash, TAG);
    sha3::Digest::update(&mut hash, pq_key_id);
    sha3::Digest::update(&mut hash, Sha256::digest(encoded));
    sha3::Digest::finalize(hash).into()
}

/// Reads the log line by line to find where a rebuilt link stands as the checkpoint at its seq. A link stands there
/// when it follows the command at its own seq, with nothing between them but entries that are no command and checkpoint
/// entries at the link's seq and root. A takeover's cut to a link puts it there, after the entries that every copy of
/// the outgoing log holds at the seq (`standby::cut_marked`). Those entries may include a checkpoint entry at that seq
/// and root that another key signed and the vault replaced with the link. A link after a checkpoint entry at another
/// seq or root does not stand there, since that entry stands for other state. Nor does a link the gate logged after
/// later commands, since it binds none of them.
#[derive(Clone, Debug, Default)]
pub(crate) struct LinkPlace {
    /// The seq of the last command read, and the root of the checkpoint entries read at that seq since it. It is
    /// `None` once a checkpoint entry at another seq, or at a second root, follows the command.
    tip: Option<(u64, Option<String>)>,
}

impl LinkPlace {
    /// Takes `entry`, the next line read, and returns whether it is a link that stands as the checkpoint at its seq.
    pub(crate) fn take(&mut self, entry: &crate::log::LogEntry) -> bool {
        use crate::log::LogEntry;
        match entry {
            LogEntry::Command(command) => self.tip = Some((command.sequenced.seq, None)),
            LogEntry::Checkpoint(checkpoint) => {
                self.tip = self.tip.take().and_then(|(seq, root)| match root {
                    _ if seq != checkpoint.seq => None,
                    Some(root) if !root.eq_ignore_ascii_case(&checkpoint.root) => None,
                    _ => Some((seq, Some(checkpoint.root.clone()))),
                });
            }
            LogEntry::Link(link) => {
                let checkpoint = &link.work.checkpoint;
                return self.tip.as_ref().is_some_and(|(seq, root)| {
                    *seq == checkpoint.seq
                        && root.as_ref().is_none_or(|root| root.eq_ignore_ascii_case(&checkpoint.root))
                });
            }
            LogEntry::Mac(_) | LogEntry::Withdrawal(_) | LogEntry::Pq(_) | LogEntry::Signer(_) => {}
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A link verifies only as its signer signed it: altered accounting, another key's signature, or the signer's ECDSA
    /// key beside another ML-DSA key than the one adopted for it, fails.
    #[test]
    fn a_link_verifies_only_with_the_work_its_signer_signed() {
        let key = EnclaveKey::test_key();
        let checkpoint = crate::log::Checkpoint {
            parent: None,
            seq: 7,
            root: format!("0x{}", hex::encode([7; 32])),
            signature: String::new(),
            pq_signature: None,
            signer: key.address_hex(),
            domain: None,
            deferred_withdrawals: true,
            v3: None,
        };
        let work = Work::capture(checkpoint, Default::default(), &engine_core::Engine::new());
        let link = LinkEntry::sign(work, &key).unwrap();
        let adopted = Some(key.pq_public_key().key_id());
        link.verify(adopted).unwrap();
        let mut altered = link.clone();
        altered.work.deposits += 1;
        assert!(altered.verify(adopted).is_err(), "altered accounting");
        let mut foreign = LinkEntry::sign(link.work.clone(), &EnclaveKey::generate()).unwrap();
        foreign.work = link.work.clone();
        assert!(foreign.verify(adopted).is_err(), "another key's signature");
        // The signer's ECDSA key with an ML-DSA key of its own: both halves verify under the carried key alone.
        let half = EnclaveKey::from_secrets(&[0x43; 32], &[0x44; 32], [0x43; 32]).unwrap();
        assert_eq!(half.address(), key.address());
        let unadopted = LinkEntry::sign(link.work.clone(), &half).unwrap();
        unadopted.verify(None).expect("both halves verify under the key the entry carries");
        let refused = unadopted.verify(adopted).unwrap_err();
        assert!(refused.to_string().contains("another ML-DSA key"), "{refused:#}");
    }
}
