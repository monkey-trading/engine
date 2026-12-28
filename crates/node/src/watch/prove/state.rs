//! A proving watcher's progress, kept between runs in `<data_dir>/proofs.json`: for each signer epoch it proves, the
//! pairs it has tried, the proof under way with the recipient and contract it commits to and each transaction it
//! signed, and the reward its proofs claimed; the same of its input proofs (`prove::inputs`); and where each posting it
//! must prove was posted. A transaction is kept
//! before it is sent, so a restart finds it on the chain or sends the same bytes again, and each stage is checked
//! against the chain again as the proof goes on.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use alloy::primitives::{Address, B256};
use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::watch::inputs::InputFault;
use crate::watch::prove::account::Sent;
use crate::watch::prove::artefact::Signed;

const FILE: &str = "proofs.json";

/// What is kept.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Proofs {
    pub chain_id: u64,
    pub vault: Address,
    /// The account that signed the transactions kept, whose nonces say which of them can still land.
    #[serde(default)]
    pub account: Option<Address>,
    pub epochs: BTreeMap<u64, Epoch>,
    /// The block each posting a page named was posted in, so its signed form can be read again once the walk has
    /// passed its block.
    #[serde(default)]
    pub locators: Vec<Locator>,
    /// Transactions whose work is done with or signed again, which may still land, and the input proof's keeps, which
    /// are done with once sent: each holds its nonce, and is sent again, until the mined nonce passes it.
    #[serde(default)]
    pub orphans: Vec<Sent>,
    /// The pairs set aside after their strike would revert or reverted, by signer epoch, with their artefacts, so they
    /// are taken again after a restart or once the caches they came from have let them go.
    #[serde(default)]
    pub aside: BTreeMap<u64, Vec<Aside>>,
    /// The input proofs, by signer epoch.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<u64, InputsEpoch>,
}

/// A pair set aside: the seq its artefacts conflict at, the artefacts, and the strike of theirs that landed and claimed
/// nothing, whose page a start sends again until the pair is taken again or a final block leaves it nothing to do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Aside {
    pub seq: u64,
    pub a: Signed,
    pub b: Signed,
    #[serde(default)]
    pub paged: Option<B256>,
}

/// Where a posting was posted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Locator {
    pub seq: u64,
    pub root: B256,
    pub block: u64,
    pub block_hash: B256,
}

/// One signer epoch's proofs.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Epoch {
    /// Every pair tried or passed over, by `pair_id`, each once.
    pub tried: BTreeSet<B256>,
    /// The proof under way.
    pub proof: Option<Proof>,
    /// The reward a proof of the watcher's claimed for its recipient, while it is owed.
    pub reward: Option<Reward>,
}

/// A proof under way: its pair and seq, the recipient and fault proof contract it was made for, the commitment a pair
/// that pays is committed under and the block number `FaultProof` recorded for it, how far it has gone, and whether its
/// strike was sent once more to claim the reward.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Proof {
    pub seq: u64,
    pub a: Signed,
    pub b: Signed,
    pub recipient: Address,
    pub fault_proof: Address,
    pub commitment: Option<B256>,
    pub committed: Option<u64>,
    pub stage: Stage,
    /// The strike that landed and claimed nothing while the reward was unclaimed, so it is sent once more: its page is
    /// sent again at a start until the next strike lands, as an alert queued before a crash may be lost.
    #[serde(default)]
    pub restruck: Option<B256>,
}

/// One signer epoch's input proofs: every fault tried or passed over, by `InputFault::id`, each once; the proof under
/// way; and the reward its proofs claimed from `InputProof`, while it is owed.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InputsEpoch {
    pub tried: BTreeSet<B256>,
    pub proof: Option<InputsProof>,
    pub reward: Option<Reward>,
}

/// An input proof under way: its fault, the recipient and `InputProof` it was made for, the commitment a proof that
/// pays is committed under and the block number the contract recorded for it, how far it has gone, and whether it was
/// sent once more to claim the reward, as a fault proof's strike is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InputsProof {
    pub fault: InputFault,
    pub recipient: Address,
    pub input_proof: Address,
    pub commitment: Option<B256>,
    pub committed: Option<u64>,
    pub stage: Stage,
    #[serde(default)]
    pub restruck: Option<B256>,
}

/// How far a proof has gone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Stage {
    /// Nothing sent yet.
    Planned,
    /// The commitment's transaction is kept and sent.
    Committing { sent: Sent },
    /// The commitment landed, as a voted read shows: the strike goes from a later block.
    Committed,
    /// The strike's transaction is kept and sent.
    Striking { sent: Sent },
    /// The strike struck the epoch, as a voted read at block `block` showed: the proof is kept until that block is
    /// final, so a strike a reorganisation undid is sent again. `paged` is the strike's transaction once
    /// `watch_proof_submitted` named it, which a start sends again, as an alert queued before a crash may be lost.
    Landed {
        block: u64,
        #[serde(default)]
        paged: Option<B256>,
    },
}

/// A reward a strike of the watcher's claimed for `recipient` from `fault_proof`, the contract that holds it (`FaultProof`,
/// or `InputProof` for an input proof's), in block `struck_in`: payable from `settles_at`, in seconds, as the contract's
/// `rewards` holds it, and the settlement's transaction once kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reward {
    pub fault_proof: Address,
    pub recipient: Address,
    pub struck_in: u64,
    pub settles_at: u64,
    pub settle: Option<Sent>,
}

/// The progress file in the data directory.
pub(crate) struct ProofsFile(PathBuf);

impl Proofs {
    /// Where `posting` was posted, if a page named it while its event was read.
    pub(crate) fn locator(&self, (seq, root): (u64, B256)) -> Option<Locator> {
        self.locators.iter().find(|locator| (locator.seq, locator.root) == (seq, root)).copied()
    }

    /// The nonces of every transaction kept, in every epoch's proof and reward, fault and input proofs alike.
    pub(crate) fn kept_nonces(&self) -> BTreeSet<u64> {
        let mut nonces = BTreeSet::new();
        for held in self.epochs.values() {
            if let Some(Stage::Committing { sent } | Stage::Striking { sent }) = held.proof.as_ref().map(|p| &p.stage) {
                nonces.insert(sent.nonce);
            }
            if let Some(sent) = held.reward.as_ref().and_then(|reward| reward.settle.as_ref()) {
                nonces.insert(sent.nonce);
            }
        }
        for held in self.inputs.values() {
            if let Some(Stage::Committing { sent } | Stage::Striking { sent }) = held.proof.as_ref().map(|p| &p.stage) {
                nonces.insert(sent.nonce);
            }
            if let Some(sent) = held.reward.as_ref().and_then(|reward| reward.settle.as_ref()) {
                nonces.insert(sent.nonce);
            }
        }
        nonces.extend(self.orphans.iter().map(|sent| sent.nonce));
        nonces
    }
}

impl ProofsFile {
    /// The progress file of the data directory `dir`.
    pub(crate) fn in_dir(dir: &Path) -> Self {
        Self(dir.join(FILE))
    }

    /// The file's path.
    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    /// What was kept, if anything.
    /// Error cases:
    /// - the file cannot be read or does not parse
    pub(crate) fn load(&self) -> anyhow::Result<Option<Proofs>> {
        match std::fs::read(&self.0) {
            Ok(bytes) => {
                Ok(Some(serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", self.0.display()))?))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", self.0.display())),
        }
    }

    /// Keeps `proofs`, whole or not at all.
    /// Error cases:
    /// - the file cannot be written, synced or renamed into place
    pub(crate) fn save(&self, proofs: &Proofs) -> anyhow::Result<()> {
        let temporary = self.0.with_extension("json.tmp");
        let mut file =
            std::fs::File::create(&temporary).with_context(|| format!("creating {}", temporary.display()))?;
        std::io::Write::write_all(&mut file, &serde_json::to_vec(proofs)?).context("writing the proofs")?;
        file.sync_all().context("syncing the proofs")?;
        std::fs::rename(&temporary, &self.0).with_context(|| format!("replacing {}", self.0.display()))?;
        if let Some(dir) = self.0.parent() {
            std::fs::File::open(dir).and_then(|dir| dir.sync_all()).context("syncing the data directory")?;
        }
        Ok(())
    }
}
