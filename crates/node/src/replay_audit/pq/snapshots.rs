//! The check of the daily snapshots a replay in ranges went on from against the vault's signer epochs, whatever key
//! the replay holds: a snapshot of the format that carries a hybrid signature must be signed by its checkpoint's
//! signer under the PQ key id of an epoch that checkpoint may be signed under (`checkpoint_epochs`), the key it carries
//! being that id's, or on ECDSA alone where such an epoch holds none, as a promotion begins. A snapshot of an earlier
//! format is counted: the replay does not rest on its signature, which is ECDSA alone or none.

use std::fmt;
use std::path::PathBuf;

use anyhow::{Context, anyhow};
use engine_core::eip712::B256;

use crate::checkpoints::CheckpointChain;
use crate::daily_snapshots::{Covering, covering, of_this_format};
use crate::log::CheckpointDomain;
use crate::replay_audit::pq::{Slot, checkpoint_epochs, read_epochs, recorded_epochs, select, slot};
use crate::tee::SignerPair;

/// What the check found of the daily snapshots: those whose halves verify under the vault's keys, those in epochs with
/// no PQ key, whose ECDSA half verifies, and those of earlier formats.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Snapshots {
    pub verified: usize,
    pub classical: usize,
    pub earlier: usize,
}

impl fmt::Display for Snapshots {
    /// The counts.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "daily snapshots: {} verified under the vault's keys, {} in epochs with no PQ key, {} of a format before \
             hybrid signatures",
            self.verified, self.classical, self.earlier
        )
    }
}

/// Checks each of `snapshots` against the vault's signer epochs at its finalized block, as `chain` reads them, the
/// epochs of a checkpoint whose address's epochs hold different PQ key ids narrowed by the vault's record of it, in
/// `domain`. The vault is read only when one of them is of the format that carries a hybrid signature.
/// Error cases:
/// - a snapshot cannot be read, or one of the format that carries a hybrid signature is malformed
/// - the vault cannot be read at a finalized block, or holds no PQ key ids, as a vault from before the pair
/// - a snapshot's checkpoint's signer holds no epoch of the vault, or its signature verifies under none of the pairs
///   of the epochs its checkpoint may be signed under
pub(crate) async fn check_snapshots(
    chain: &impl CheckpointChain,
    domain: CheckpointDomain,
    snapshots: &[PathBuf],
) -> anyhow::Result<Snapshots> {
    let mut found = Snapshots::default();
    let mut hybrid: Vec<(&PathBuf, Covering, Slot)> = Vec::new();
    for path in snapshots {
        // Its format from its first bytes, where every writer puts it.
        if of_this_format(path) == Some(false) {
            found.earlier += 1;
            continue;
        }
        let covering = covering(path)?;
        let slot = slot(&covering.checkpoint)?;
        hybrid.push((path, covering, slot));
    }
    if hybrid.is_empty() {
        return Ok(found);
    }
    let (at, epochs) = read_epochs(chain).await?;
    let slots: Vec<Slot> = hybrid.iter().map(|(_, _, slot)| *slot).collect();
    let recorded = recorded_epochs(chain, (&at, &epochs), &slots).await?;
    for (path, covering, slot) in hybrid {
        let address = slot.2;
        let mut ids = select(&epochs, &checkpoint_epochs(&epochs, &recorded, slot), address)
            .with_context(|| format!("daily snapshot {}", path.display()))?;
        // Each epoch's key before ECDSA alone, so a snapshot an epoch's key signed is reported so.
        ids.sort_by_key(|id| (*id == [0; 32], *id));
        ids.dedup();
        let mut refusals = Vec::new();
        let verified = ids.iter().find_map(|id| {
            let pair = SignerPair { address, pq_key_id: B256::from(*id) };
            covering.verify(domain, pair).map_err(|e| refusals.push(format!("{e:#}"))).ok().map(|()| *id)
        });
        match verified {
            Some(id) if id == [0; 32] => found.classical += 1,
            Some(_) => found.verified += 1,
            None => {
                return Err(anyhow!(
                    "daily snapshot {}'s signature verifies under none of the vault's pairs for its checkpoint: {}",
                    path.display(),
                    refusals.join("; ")
                ));
            }
        }
    }
    Ok(found)
}
