//! Crash-durable nonce ownership for one log's dedicated relayer. Host rollback or deletion of
//! this file is not detectable without sealed or remote storage; signatures authenticate only
//! the checkpoint. This store never supplies evidence of inclusion or custody finality.
//!
//! The reservation is `checkpoint-submission.json` in `node.log_dir`, written before the send, so a
//! lost answer or a restart reuses its explicit nonce and polls the transactions it knows; keep it
//! with the log. `checkpoint-submission.lock` serializes posting, and `checkpoint-submission.json.tmp`
//! stages each atomic replacement. Recovery refuses a live reservation the recovered log's outstanding
//! work does not hold (`sequencer::recovery`). Pending work at the relayer that is not the
//! reservation's, a nonce another sender consumed, or a fee too low to be mined pauses posting for
//! the operator: nothing bumps a fee or cancels. Once finalized vault progress makes a reservation
//! obsolete, the next checkpoint may reuse its still-free nonce, recording the obsolete prefix as
//! `reused_through`; an obsolete call that later consumes it must be proven, from finalized
//! transactions, to be that prefix's own vault call before the successor moves on. A reverted send
//! moves to the next nonce once finalized history shows its own call consumed the reserved one and
//! the vault at that block lacks the checkpoint. A checkpoint the vault refuses for good, its stamp
//! past the store's tolerance or its signer epoch past, as finalized block time and epoch show it, is
//! marked `superseded` in its reservation before the sequencer hears of it: it is never posted again,
//! a restart's worker drops it again on reading the mark, and the next checkpoint, signed over the same
//! parent, takes its nonce, or the next one once finalized history shows its own reverted call consumed it. A
//! checkpoint that takes a superseded one's nonce keeps its reuse provenance, and, by the keccak-256 of its calldata,
//! the superseded call itself, which a send whose answer was lost may have sent (`superseded_calls`), so whichever of
//! them later consumes the nonce, the holder moves on once finalized history shows it did.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use alloy::primitives::{Address, B256};
use anyhow::{Context, ensure};
use engine_core::types::AccountId;
use serde::{Deserialize, Serialize};

use crate::checkpoints::{AcceptedCheckpoint, signature};
use crate::log::{Checkpoint, CheckpointDomain};

/// The most bytes a reservation file holds: two checkpoints, each with its ML-DSA half of 4,412 base64
/// characters, and the rest.
const RECORD_LIMIT: u64 = 16 * 1024;
/// The most superseded calls a reservation keeps. A call that may still consume the reserved nonce is never dropped,
/// so a reservation holding this many hands its nonce to no further checkpoint.
pub(super) const MAX_SUPERSEDED_CALLS: usize = 16;

mod posting;
mod progress;
mod supersede;
pub(crate) use supersede::Superseded;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Reservation {
    version: u8,
    domain: CheckpointDomain,
    relayer: Address,
    pub checkpoint: Checkpoint,
    pub nonce: u64,
    pub transaction_hash: Option<B256>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reused_through: Option<Checkpoint>,
    /// The vault refuses `checkpoint` for good: it is never posted again, and the next checkpoint, over its parent,
    /// takes this reservation's nonce.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub superseded: bool,
    /// A send of `checkpoint` was attempted and its outcome is not known to be a refusal: it may have been broadcast,
    /// and so may still consume the nonce. Stored before the send, and cleared when the endpoint answers with an error
    /// that says it did not take the call.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub send_attempted: bool,
    /// The keccak-256 of the calldata of each superseded checkpoint that held this nonce before `checkpoint` took it,
    /// newest last: a call that may have been sent, and may still consume the nonce, reverting.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub superseded_calls: Vec<B256>,
}

pub(super) struct SubmissionStore {
    path: PathBuf,
    domain: CheckpointDomain,
    relayer: Address,
    signer: AccountId,
    historical: Mutex<BTreeMap<u64, AcceptedCheckpoint>>,
}

impl SubmissionStore {
    /// Checks existing storage without creating or changing any file.
    /// Error cases:
    /// - an existing reservation is unreadable, malformed, or unauthorized
    #[cfg(test)]
    pub fn load(dir: &Path, domain: CheckpointDomain, relayer: Address, signer: AccountId) -> anyhow::Result<Self> {
        let store = Self::pending(dir, domain, relayer, signer)?;
        store.read()?;
        Ok(store)
    }

    /// Parses existing bytes without granting authority to a retired signer in those bytes.
    /// Error cases:
    /// - a bounded reservation has invalid structure, deployment, or cryptographic signatures
    pub fn pending(dir: &Path, domain: CheckpointDomain, relayer: Address, signer: AccountId) -> anyhow::Result<Self> {
        let store = Self {
            path: dir.join("checkpoint-submission.json"),
            domain,
            relayer,
            signer,
            historical: Mutex::new(BTreeMap::new()),
        };
        store.read_untrusted()?;
        Ok(store)
    }

    /// The signer this start's own work is signed by: work by any other needs historical authority.
    pub fn signer(&self) -> AccountId {
        self.signer
    }

    /// Removes the reservation of work that can never be accepted, an outgoing key's a promotion moved
    /// past: the next reservation finds its relayer's nonce free before it takes one.
    /// Error cases:
    /// - the file cannot be removed, or its directory synced
    pub fn retire(&self) -> anyhow::Result<()> {
        match fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error).context("retiring the checkpoint submission reservation"),
        }
        let dir = self.path.parent().context("the reservation has no directory")?;
        File::open(dir).and_then(|dir| dir.sync_all()).context("syncing the reservation's directory")
    }

    /// Remembers independently authenticated identities, never host-provided signer names.
    /// Error cases:
    /// - the authority registry is poisoned or an accepted identity conflicts
    pub fn authorize(&self, accepted: AcceptedCheckpoint) -> anyhow::Result<()> {
        let mut historical =
            self.historical.lock().map_err(|_| anyhow::anyhow!("submission authority registry is poisoned"))?;
        ensure!(
            historical.get(&accepted.seq).is_none_or(|known| *known == accepted),
            "conflicting historical submission authority"
        );
        historical.insert(accepted.seq, accepted);
        Ok(())
    }

    /// Authenticates against the caller's authority, never one taken from storage.
    /// Error cases:
    /// - the checkpoint is legacy, malformed, or signed by another authority/deployment
    pub fn validate_checkpoint(&self, checkpoint: &Checkpoint) -> anyhow::Result<()> {
        ensure!(checkpoint.parent.is_some(), "legacy checkpoint cannot reserve a v2 submission");
        signature::verify_domain(checkpoint, self.domain)?;
        if checkpoint.signer.parse::<AccountId>()? != self.signer {
            self.historical
                .lock()
                .map_err(|_| anyhow::anyhow!("submission authority registry is poisoned"))?
                .get(&checkpoint.seq)
                .context("submission checkpoint signer mismatch")?
                .verify(checkpoint)?;
        }
        Ok(())
    }

    /// Reads a bounded record and verifies its identity and checkpoint signature.
    /// Error cases:
    /// - a present file is unreadable, too large, or inconsistent with configured authority
    pub fn read(&self) -> anyhow::Result<Option<Reservation>> {
        let reservation = self.read_untrusted()?;
        if let Some(reservation) = &reservation {
            self.validate_reservation(reservation, true)?;
        }
        Ok(reservation)
    }

    /// Reads bounded untrusted input; callers must authenticate retired identities before use.
    /// Error cases:
    /// - bytes, structure, deployment, signature, or provenance is malformed
    pub fn read_untrusted(&self) -> anyhow::Result<Option<Reservation>> {
        let file = match File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("opening checkpoint submission reservation"),
        };
        let mut bytes = Vec::new();
        file.take(RECORD_LIMIT + 1).read_to_end(&mut bytes).context("reading checkpoint submission reservation")?;
        ensure!(bytes.len() as u64 <= RECORD_LIMIT, "checkpoint submission reservation is too large");
        let reservation: Reservation =
            serde_json::from_slice(&bytes).context("decoding checkpoint submission reservation")?;
        self.validate_reservation(&reservation, false)?;
        Ok(Some(reservation))
    }

    /// Applies the same authority and provenance checks to reads and writes.
    /// Error cases:
    /// - format, deployment, nonce, signature, or provenance ordering is invalid
    fn validate_reservation(&self, reservation: &Reservation, authority: bool) -> anyhow::Result<()> {
        ensure!(reservation.version == 1, "unsupported checkpoint submission reservation version");
        ensure!(
            reservation.domain == self.domain && reservation.relayer == self.relayer,
            "checkpoint submission deployment/relayer mismatch"
        );
        ensure!(reservation.nonce < u64::MAX, "reserved relayer nonce is exhausted");
        ensure!(reservation.superseded_calls.len() <= MAX_SUPERSEDED_CALLS, "too many superseded calls");
        for checkpoint in std::iter::once(&reservation.checkpoint).chain(reservation.reused_through.iter()) {
            ensure!(checkpoint.parent.is_some(), "legacy checkpoint cannot reserve a v2 submission");
            signature::verify_domain(checkpoint, self.domain)?;
            if authority {
                self.validate_checkpoint(checkpoint)?;
            }
        }
        if let Some(obsolete) = &reservation.reused_through {
            let parent = reservation.checkpoint.parent.context("submission has no signed parent")?;
            ensure!(
                parent.has_checkpoint
                    && obsolete.seq <= parent.seq
                    && (obsolete.seq != parent.seq
                        || obsolete.root.parse::<engine_core::eip712::B256>()? == parent.root),
                "nonce reuse provenance is outside the signed predecessor"
            );
        }
        Ok(())
    }

    /// Serializes posting instances sharing this log directory; startup never acquires it.
    /// Error cases:
    /// - the lock file cannot be opened, or another poster owns it
    pub fn lock(&self) -> anyhow::Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.path.with_extension("lock"))
            .context("opening checkpoint submission lock")?;
        file.try_lock().context("checkpoint submission lock is already held")?;
        Ok(file)
    }

    /// Stores ownership before the signing RPC can observe a transaction.
    /// Error cases:
    /// - authority/provenance validation, serialization, or durable replacement fails
    pub fn reserve(
        &self,
        checkpoint: Checkpoint,
        nonce: u64,
        reused_through: Option<Checkpoint>,
    ) -> anyhow::Result<Reservation> {
        self.reserve_with(checkpoint, nonce, reused_through, Vec::new())
    }

    /// `reserve`, keeping `superseded_calls`.
    /// Error cases:
    /// - as `reserve`, or there are more than `MAX_SUPERSEDED_CALLS`
    pub fn reserve_with(
        &self,
        checkpoint: Checkpoint,
        nonce: u64,
        reused_through: Option<Checkpoint>,
        superseded_calls: Vec<B256>,
    ) -> anyhow::Result<Reservation> {
        let reservation = Reservation {
            version: 1,
            domain: self.domain,
            relayer: self.relayer,
            checkpoint,
            nonce,
            transaction_hash: None,
            reused_through,
            superseded: false,
            send_attempted: false,
            superseded_calls,
        };
        self.store(&reservation)?;
        Ok(reservation)
    }

    /// Atomically replaces one bounded record; the posting lock protects its single staging file.
    /// Error cases:
    /// - serialization, write/sync, rename, or directory sync fails
    pub fn store(&self, reservation: &Reservation) -> anyhow::Result<()> {
        self.validate_reservation(reservation, true)?;
        let bytes = serde_json::to_vec(reservation).context("encoding checkpoint submission reservation")?;
        ensure!(bytes.len() as u64 <= RECORD_LIMIT, "checkpoint submission reservation is too large");
        let staging = self.path.with_extension("json.tmp");
        let mut file = File::create(&staging).context("creating checkpoint submission staging file")?;
        file.write_all(&bytes).context("writing checkpoint submission reservation")?;
        file.sync_all().context("syncing checkpoint submission reservation")?;
        fs::rename(&staging, &self.path).context("replacing checkpoint submission reservation")?;
        self.sync()
    }

    /// Reestablishes durability after a visible rename whose directory sync may have failed.
    /// Error cases:
    /// - the reservation or its containing directory cannot be synced
    pub fn sync(&self) -> anyhow::Result<()> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.path)
            .context("opening checkpoint submission for sync")?
            .sync_all()
            .context("syncing checkpoint submission file")?;
        let dir = self.path.parent().context("checkpoint submission has no directory")?;
        File::open(dir)
            .context("opening checkpoint submission directory")?
            .sync_all()
            .context("syncing checkpoint submission directory")
    }
}

#[cfg(test)]
mod tests;
