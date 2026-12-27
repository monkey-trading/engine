//! Domain-separated command-origin evidence, independent of custody authorizations. A seal in
//! `engine.command-origin.seal.v2` also signs its command's seq and the vault signer epoch it was signed under,
//! so a seal names one place in one epoch's history; a v1 seal signs the link alone.

use std::io::{self, Write};

use anyhow::{Context, ensure};
use engine_core::eip712::{self, B256, Signature};
use engine_core::types::AccountId;
use serde::{Deserialize, Serialize};
use sha3::{Digest, Keccak256};

use crate::log::{Checkpoint, CheckpointDomain, CommandEntry};

/// An enclave signature on one canonical command and its expected journal predecessor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandSeal {
    pub domain: CheckpointDomain,
    pub signer: AccountId,
    pub signature: String,
    /// The vault signer epoch a v2 seal was signed under, zero with no vault; absent from a v1 seal, which
    /// signs no seq or epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
}

/// Links the typed command and complete event vector, excluding the seal.
/// Error cases:
/// - canonical command encoding fails
pub(crate) fn command_link(previous: B256, command: &CommandEntry) -> anyhow::Result<B256> {
    link_of(previous, &(&command.sequenced, &command.events))
}

/// The link after `previous` over `payload`, the command and its events as `command_link` pairs them,
/// whose canonical bytes stream into the hash.
/// Error cases:
/// - canonical command encoding fails
pub(crate) fn link_of(previous: B256, payload: &impl Serialize) -> anyhow::Result<B256> {
    let mut inner = Keccak256::new();
    serde_json::to_writer(KeccakWriter(&mut inner), payload).context("encoding command origin")?;
    let mut hash = Keccak256::new();
    hash.update(b"engine.command-origin.link.v1");
    hash.update(previous.0);
    hash.update(inner.finalize());
    Ok(B256::from(<[u8; 32]>::from(hash.finalize())))
}

/// Feeds serde's canonical bytes directly into a keccak-256 state.
struct KeccakWriter<'a>(&'a mut Keccak256);

impl Write for KeccakWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Restarts the command chain at an already verified checkpoint, including snapshot C.
/// Error cases:
/// - the checkpoint root is malformed
pub(crate) fn checkpoint_link(checkpoint: &Checkpoint) -> anyhow::Result<B256> {
    let root: B256 = checkpoint.root.parse().context("command origin checkpoint root")?;
    Ok(checkpoint_link_of(checkpoint.seq, root))
}

/// The link the command chain restarts at after a checkpoint at `seq` with state root `root`: what a checkpoint entry's
/// link is, from what any replay of the commands before it computes, for an entry a log lacks.
pub(crate) fn checkpoint_link_of(seq: u64, root: B256) -> B256 {
    let mut hash = Keccak256::new();
    hash.update(b"engine.command-origin.checkpoint.v1");
    hash.update(seq.to_be_bytes());
    hash.update(root.0);
    B256::from(<[u8; 32]>::from(hash.finalize()))
}

/// Builds a journal digest that neither Vault checkpoint nor withdrawal entry points accept.
pub(crate) fn seal_digest(domain: CheckpointDomain, link: B256) -> [u8; 32] {
    let mut hash = Keccak256::new();
    hash.update(b"engine.command-origin.seal.v1");
    hash.update(domain.chain_id.to_be_bytes());
    hash.update(domain.vault.0);
    hash.update(link.0);
    hash.finalize().into()
}

/// The digest a v2 seal signs: `seal_digest`'s fields with the command's `seq` and the signer `epoch` between
/// the deployment and the link.
pub(crate) fn seal_digest_v2(domain: CheckpointDomain, seq: u64, epoch: u64, link: B256) -> [u8; 32] {
    let mut hash = Keccak256::new();
    hash.update(b"engine.command-origin.seal.v2");
    hash.update(domain.chain_id.to_be_bytes());
    hash.update(domain.vault.0);
    hash.update(seq.to_be_bytes());
    hash.update(epoch.to_be_bytes());
    hash.update(link.0);
    hash.finalize().into()
}

impl CommandSeal {
    /// This seal spelt as its writer spells it, when it is spelt otherwise: the signature as the 65
    /// bytes it parses to, `0x`-prefixed lower-case hex (`EnclaveKey::sign_digest`). `None` when it
    /// already is; the signer and domain are typed, so their spelling is already the writer's.
    /// Error cases:
    /// - the signature is not 65 bytes of hex
    pub(crate) fn respelt(&self) -> anyhow::Result<Option<Self>> {
        let written = self.signature.strip_prefix("0x").is_some_and(|digits| {
            digits.len() == 2 * 65 && digits.bytes().all(|digit| matches!(digit, b'0'..=b'9' | b'a'..=b'f'))
        });
        if written {
            return Ok(None);
        }
        let signature: Signature = self.signature.parse().context("command origin signature")?;
        Ok(Some(Self { signature: format!("0x{}", hex::encode(signature)), ..self.clone() }))
    }

    /// The digest this seal signs for the command at `seq` whose link is `link`: v2's, which binds the seq and
    /// the epoch, when it names an epoch, and v1's otherwise.
    pub(crate) fn digest(&self, seq: u64, link: B256) -> [u8; 32] {
        match self.epoch {
            Some(epoch) => seal_digest_v2(self.domain, seq, epoch, link),
            None => seal_digest(self.domain, link),
        }
    }

    /// Whether this is a v2 seal, whose command hashes into the prefix in chunks (`commitment::command_digest`).
    pub(crate) fn is_v2(&self) -> bool {
        self.epoch.is_some()
    }

    /// Verifies cryptographic origin for the command at `seq`; recovery separately pins the authorized signer.
    /// Error cases:
    /// - the signer or signature is invalid for this seq, link and deployment
    pub(crate) fn verify(&self, seq: u64, link: B256) -> anyhow::Result<()> {
        let signature: Signature = self.signature.parse().context("command origin signature")?;
        ensure!(signs(self.signer, &signature, self.digest(seq, link)), "invalid command origin signature");
        Ok(())
    }

    /// This seal's signature, once its form is checked, without its cryptography: a signature of the
    /// form `eip712::recover` reads (`eip712::well_formed`) and a signer that is not zero.
    /// Error cases:
    /// - the signature does not parse or is not well formed, or the signer is zero
    pub(crate) fn well_formed(&self) -> anyhow::Result<Signature> {
        let signature: Signature = self.signature.parse().context("command origin signature")?;
        ensure!(self.signer.0 != [0; 20], "command origin seal names the zero signer");
        ensure!(eip712::well_formed(&signature), "malformed command origin signature");
        Ok(signature)
    }
}

/// Whether `signer`, not zero, signed `digest`, a seal's (`CommandSeal::digest`), with `signature`:
/// `CommandSeal::verify`'s check.
pub(crate) fn signs(signer: AccountId, signature: &Signature, digest: [u8; 32]) -> bool {
    signer.0 != [0; 20] && eip712::recover(&B256::from(digest), signature) == Some(signer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tee::EnclaveKey;
    use engine_core::command::{Command, Sequenced};

    fn command(seq: u64) -> CommandEntry {
        CommandEntry {
            sequenced: Sequenced { seq, ts: i64::try_from(seq).unwrap(), cmd: Command::Tick },
            events: Some(Vec::new()),
            seal: None,
        }
    }

    #[test]
    fn origin_binds_command_events_predecessor_and_deployment() {
        let key = EnclaveKey::test_key();
        let domain = CheckpointDomain { chain_id: 31337, vault: AccountId([7; 20]) };
        let previous = B256::from([0; 32]);
        let mut entry = command(0);
        let link = command_link(previous, &entry).unwrap();
        let seal = key.seal_command(domain, link);
        seal.verify(0, link).unwrap();
        entry.seal = Some(seal.clone());
        assert_eq!(command_link(previous, &entry).unwrap(), link);
        entry.sequenced.ts += 1;
        assert!(seal.verify(0, command_link(previous, &entry).unwrap()).is_err());
        entry = command(0);
        entry.events = None;
        assert!(seal.verify(0, command_link(previous, &entry).unwrap()).is_err());
        assert!(seal.verify(0, command_link(B256::from([1; 32]), &command(0)).unwrap()).is_err());
        let mut changed = seal.clone();
        changed.domain.chain_id += 1;
        assert!(changed.verify(0, link).is_err());
        changed = seal.clone();
        changed.domain.vault.0[0] ^= 1;
        assert!(changed.verify(0, link).is_err());
        changed = seal;
        changed.signer = AccountId([1; 20]);
        assert!(changed.verify(0, link).is_err());
    }

    #[test]
    fn command_origin_binds_sequence_variant_and_ordered_event_content() {
        let key = EnclaveKey::test_key();
        let domain = CheckpointDomain { chain_id: 31337, vault: AccountId([7; 20]) };
        let previous = B256::from([0; 32]);
        let entry = command(0);
        let seal = key.seal_command(domain, command_link(previous, &entry).unwrap());
        let mut changed = entry.clone();
        changed.sequenced.seq += 1;
        assert!(seal.verify(0, command_link(previous, &changed).unwrap()).is_err());
        changed = entry.clone();
        changed.sequenced.cmd = Command::Admin(engine_core::command::AdminCommand::ActivateProtocol {
            version: engine_core::protocol::ProtocolVersion::V2,
        });
        assert!(seal.verify(0, command_link(previous, &changed).unwrap()).is_err());
        changed = entry;
        changed.events = Some(vec![engine_core::event::Event::AdminApplied]);
        assert!(seal.verify(0, command_link(previous, &changed).unwrap()).is_err());
        let mut ordered = command(0);
        ordered.events = Some(vec![
            engine_core::event::Event::AdminApplied,
            engine_core::event::Event::AdminRejected { reason: "fixture".into() },
        ]);
        let seal = key.seal_command(domain, command_link(previous, &ordered).unwrap());
        ordered.events.as_mut().unwrap().reverse();
        assert!(seal.verify(0, command_link(previous, &ordered).unwrap()).is_err());
    }

    #[test]
    fn journal_signature_is_separate_from_checkpoint_and_withdrawal_purposes() {
        let key = EnclaveKey::test_key();
        let domain = CheckpointDomain { chain_id: 31337, vault: AccountId([7; 20]) };
        let link = command_link(B256::from([0; 32]), &command(0)).unwrap();
        let signature: Signature = key.seal_command(domain, link).signature.parse().unwrap();
        for digest in [
            crate::tee::checkpoint_digest(domain.chain_id, &domain.vault.0, 0, &link.0),
            crate::tee::checkpoint_digest_v2(domain.chain_id, &domain.vault.0, 0, &link.0, Default::default()),
            crate::tee::withdrawal_digest(
                domain.chain_id,
                &domain.vault.0,
                AccountId(key.address()),
                engine_core::Fixed::ONE,
                0,
            ),
        ] {
            assert_ne!(eip712::recover(&B256::from(digest), &signature), Some(AccountId(key.address())));
        }
        let (withdrawal, _) = crate::withdrawals::tests::vector();
        let typed = crate::withdrawals::digest(&withdrawal).unwrap();
        assert_ne!(eip712::recover(&typed, &signature), Some(AccountId(key.address())));
    }

    /// A v2 seal signs its command's seq and epoch beside the link, under its own domain tag: another seq,
    /// epoch or link fails, and a v1 seal of the same link verifies under no seq or epoch of v2's.
    #[test]
    fn a_v2_seal_binds_its_seq_and_epoch() {
        let key = EnclaveKey::test_key();
        let domain = CheckpointDomain { chain_id: 31337, vault: AccountId([7; 20]) };
        let link = command_link(B256::from([0; 32]), &command(5)).unwrap();
        let seal = key.seal_command_v2(domain, 5, 3, link);
        assert_eq!(seal.epoch, Some(3));
        assert!(seal.is_v2());
        seal.verify(5, link).unwrap();
        assert!(seal.verify(6, link).is_err(), "another seq");
        assert!(seal.verify(5, B256::from([1; 32])).is_err(), "another link");
        let mut epoch = seal.clone();
        epoch.epoch = Some(4);
        assert!(epoch.verify(5, link).is_err(), "another epoch");
        let mut v1 = seal.clone();
        v1.epoch = None;
        assert!(v1.verify(5, link).is_err(), "a v2 signature read as v1's");
        let v1 = key.seal_command(domain, link);
        assert!(!v1.is_v2());
        v1.verify(5, link).unwrap();
        v1.verify(6, link).unwrap();
        assert_ne!(seal_digest(domain, link), seal_digest_v2(domain, 5, 3, link));
        assert!(serde_json::to_string(&v1).unwrap().find("epoch").is_none(), "a v1 seal names no epoch");
    }
}
