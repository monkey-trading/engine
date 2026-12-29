//! The prover against a scripted chain that keeps what landed: what it commits, strikes and settles, in what order and
//! from which block, what it reads through the quorum, what it pages, and what a restart, a stuck transaction, a lying
//! provider's receipt or a reorganisation does.

use std::collections::BTreeSet;
use std::sync::Mutex;

use alloy::consensus::TxEnvelope;
use alloy::eips::Decodable2718;
use alloy::primitives::{TxKind, U64, address};
use alloy::rpc::types::Filter;
use alloy::sol_types::{SolEvent, SolValue};
use engine_core::types::AccountId;

use super::*;
use crate::checkpoints::store::{CheckpointCall, postCheckpointCall};
use crate::custody::{BlockRef, PostedCheckpoint, Receipt};
use crate::test_support::scratch_dir;
use crate::watch::config::ProveSection;
use crate::watch::prove::artefact::{
    CheckpointsStruck, EquivocationProven, RewardPaid, Source, commitment, commitmentsCall, paidCall, postCall,
    rewardsCall, settleCall, strikeCall, strikesCall,
};
use crate::watch::prove::posted::verifyCall;

mod fake_chain;
mod flow;
mod outcomes;
mod posted;
mod recovery;

const FAULT_PROOF: Address = address!("0x00000000000000000000000000000000000000f0");
const VAULT: Address = address!("0x00000000000000000000000000000000000000ba");
const RECIPIENT: Address = address!("0x00000000000000000000000000000000000000aa");
const MEMBER: Address = address!("0x00000000000000000000000000000000000000bb");
const OTHER: Address = address!("0x00000000000000000000000000000000000000cc");
const BOND: u64 = 2_000;
const WINDOW_SECS: u64 = 3_600;

/// The checkpoint store of `VAULT`.
fn store() -> Address {
    crate::checkpoints::store::address(AccountId(VAULT.0.0))
}

/// A transaction the fake chain took, decoded.
#[derive(Clone, Debug)]
struct Taken {
    hash: B256,
    nonce: u64,
    to: Address,
    input: Bytes,
    raw: Bytes,
    max_fee: u128,
    gas: u64,
    /// Whether a provider took it, so it waits in the mempool until its nonce is the next.
    accepted: bool,
}

/// What landed: each commitment's recorded block number and the block it landed in, the epochs struck, the reward (its
/// recipient, commitment block number, payout time and amount), whether it was paid, and each receipt.
#[derive(Default)]
struct Landed {
    commitments: BTreeMap<B256, (u64, u64)>,
    /// The block each epoch was first struck in.
    struck: BTreeMap<u64, u64>,
    /// The reward from each block it was set in on, the last first read.
    rewards: Vec<(u64, (Address, u64, u64, U256))>,
    /// The block the reward was paid in.
    paid_at: Option<u64>,
    receipts: BTreeMap<B256, Receipt>,
    /// The block each landed transaction landed in.
    landed_in: BTreeMap<B256, u64>,
    blocks: u64,
}

/// A chain that keeps what lands, whose views a test may also script: while `lands`, each transaction sent lands in a
/// block of its own, and a commitment, a strike and a settlement change the state they change on the chain.
struct Fake {
    views: Mutex<BTreeMap<(Address, Bytes), Bytes>>,
    /// Views scripted at one block number, read before those scripted at every block.
    views_at: Mutex<BTreeMap<(Address, Bytes, u64), Bytes>>,
    /// Each view read, by its label and the block number it was read at.
    reads: Mutex<Vec<(&'static str, u64)>>,
    /// Whether the providers agree on no gas estimate.
    no_estimate: Mutex<bool>,
    balance: Mutex<U256>,
    /// The strike input whose simulation reverts, with what it reverts with.
    reverts: Mutex<Option<(Bytes, Bytes)>>,
    inputs: Mutex<Vec<(Option<Address>, Bytes)>>,
    taken: Mutex<Vec<Taken>>,
    landed: Mutex<Landed>,
    /// Nonces another sender used, past what landed.
    used: Mutex<u64>,
    refuses: Mutex<bool>,
    lands: Mutex<bool>,
    /// Whether a strike's claim slashes a bond.
    bonded: bool,
    time: Mutex<u64>,
    /// How far the finalized block trails the latest, none while nothing is final.
    lag: Mutex<Option<u64>>,
    /// Receipts a lying provider shows, which nothing on the chain backs, and whether it reports every landed
    /// transaction as reverted.
    forged_receipts: Mutex<BTreeMap<B256, Receipt>>,
    misreports: Mutex<bool>,
    /// Whether no majority of the providers shows any receipt, whether a strike reverts on the chain, and whether a
    /// majority of the providers read the postings in full.
    hides_receipts: Mutex<bool>,
    strike_reverts: Mutex<bool>,
    conclusive: Mutex<bool>,
    /// The ML-DSA keys the vault's verifier holds, by key id.
    pq_keys: Mutex<BTreeMap<B256, engine_wire::PqPublicKey>>,
    /// The `block.number` every block's contracts read, as Arbitrum's stays at one Ethereum block's for a dozen
    /// seconds; none for a chain whose contracts read each block's own number.
    contract_number: Mutex<Option<u64>>,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            views: Mutex::new(BTreeMap::new()),
            views_at: Mutex::new(BTreeMap::new()),
            reads: Mutex::new(Vec::new()),
            no_estimate: Mutex::new(false),
            balance: Mutex::new(U256::from(10u64).pow(U256::from(18u64))),
            reverts: Mutex::new(None),
            inputs: Mutex::new(Vec::new()),
            taken: Mutex::new(Vec::new()),
            landed: Mutex::new(Landed::default()),
            used: Mutex::new(0),
            refuses: Mutex::new(false),
            lands: Mutex::new(true),
            bonded: true,
            time: Mutex::new(1_000),
            lag: Mutex::new(Some(0)),
            forged_receipts: Mutex::new(BTreeMap::new()),
            misreports: Mutex::new(false),
            hides_receipts: Mutex::new(false),
            strike_reverts: Mutex::new(false),
            conclusive: Mutex::new(true),
            pq_keys: Mutex::new(BTreeMap::new()),
            contract_number: Mutex::new(None),
        }
    }
}

impl Landed {
    /// The reward as the latest block holds it.
    fn reward(&self) -> Option<(Address, u64, u64, U256)> {
        self.rewards.last().map(|(_, reward)| *reward)
    }
}

impl Fake {
    fn set_view<C: SolCall>(&self, to: Address, call: C, out: Vec<u8>) {
        self.views.lock().unwrap().insert((to, call.abi_encode().into()), out.into());
    }

    fn set_view_at<C: SolCall>(&self, to: Address, call: C, number: u64, out: Vec<u8>) {
        self.views_at.lock().unwrap().insert((to, call.abi_encode().into(), number), out.into());
    }

    fn sent(&self) -> Vec<Taken> {
        self.taken.lock().unwrap().clone()
    }

    fn block_of(&self, hash: B256) -> u64 {
        self.landed.lock().unwrap().landed_in[&hash]
    }

    /// The latest block: the last a transaction landed in.
    fn latest(&self) -> u64 {
        100 + self.landed.lock().unwrap().blocks
    }

    /// The latest block as a poll observes it.
    fn now(&self) -> Observed {
        let latest = self.latest();
        let finalized = self.lag.lock().unwrap().map(|lag| block(latest.saturating_sub(lag)));
        Observed { finalized, ..observed(latest, *self.time.lock().unwrap()) }
    }

    /// The `block.number` a contract reads in block `number`: its own, or the scripted one, as Arbitrum's follows the
    /// Ethereum block's.
    fn block_number(&self, number: u64) -> u64 {
        self.contract_number.lock().unwrap().unwrap_or(number)
    }

    /// A reorganisation that undoes every transaction that landed: their state, receipts and nonces. The network does
    /// not include them again.
    fn reorg(&self) {
        let mut landed = self.landed.lock().unwrap();
        let undone: BTreeSet<B256> = landed.receipts.keys().copied().collect();
        let blocks = landed.blocks;
        *landed = Landed { blocks, ..Landed::default() };
        for tx in self.taken.lock().unwrap().iter_mut().filter(|tx| undone.contains(&tx.hash)) {
            tx.accepted = false;
        }
    }

    /// Lands every transaction taken that has not landed.
    fn land_all(&self) {
        self.flush();
    }

    /// Lands, in nonce order, each transaction a provider took whose nonce is the next to use, as a chain includes
    /// them: one behind a nonce nobody used waits in the mempool until it is.
    fn flush(&self) {
        loop {
            let next = self.mined(u64::MAX);
            let landed = self.landed.lock().unwrap().receipts.keys().copied().collect::<BTreeSet<_>>();
            let due = self.sent().into_iter().find(|tx| tx.accepted && tx.nonce == next && !landed.contains(&tx.hash));
            let Some(tx) = due else { return };
            self.land(&tx);
        }
    }

    /// The account's mined nonce as block `at` holds it: the least nonce neither another sender used nor a transaction
    /// that landed by then holds.
    fn mined(&self, at: u64) -> u64 {
        let landed = self.landed.lock().unwrap();
        let held: BTreeSet<u64> = self
            .taken
            .lock()
            .unwrap()
            .iter()
            .filter(|tx| landed.landed_in.get(&tx.hash).is_some_and(|block| *block <= at))
            .map(|tx| tx.nonce)
            .collect();
        let used = *self.used.lock().unwrap();
        (used..).find(|nonce| !held.contains(nonce)).unwrap_or(used)
    }

    /// Lands `tx` in a block of its own, with the state change and events its call makes.
    fn land(&self, tx: &Taken) {
        let mut landed = self.landed.lock().unwrap();
        landed.blocks += 1;
        let block = 100 + landed.blocks;
        let time = *self.time.lock().unwrap();
        let mut logs = Vec::new();
        if let Ok(commit) = commitCall::abi_decode(&tx.input) {
            let recorded = self.block_number(block);
            landed.commitments.entry(commit.commitment).or_insert((recorded, block));
        }
        let reverts = *self.strike_reverts.lock().unwrap() && strikeCall::abi_decode(&tx.input).is_ok();
        if reverts {
            landed.receipts.insert(tx.hash, Receipt { status: Some(U64::ZERO), logs, block_number: None });
            landed.landed_in.insert(tx.hash, block);
            return;
        }
        if let Ok(strike) = strikeCall::abi_decode(&tx.input) {
            // The epoch a checkpoint names, else epoch 2.
            let epoch = CheckpointCall::abi_decode(&strike.a.fields).map_or(2, |checkpoint| checkpoint.epoch);
            landed.struck.entry(epoch).or_insert(block);
            let hybrid = strike.a.kind != 3 && strike.b.kind != 3;
            let committed = landed
                .commitments
                .get(&commitment(&strike.a, &strike.b, strike.recipient))
                .map(|(recorded, _)| *recorded);
            // As `FaultProof._claimReward`: the first claim slashes the whole bond, none for a member with none; a
            // later one under an earlier commitment takes the reward over before its payout time.
            let mut payee = (Address::ZERO, U256::ZERO);
            if let Some(at) = committed.filter(|at| hybrid && *at < self.block_number(block)) {
                match landed.reward() {
                    None => {
                        let amount = if self.bonded { bond() } else { U256::ZERO };
                        landed.rewards.push((block, (strike.recipient, at, time + WINDOW_SECS, amount)));
                        payee = (strike.recipient, amount);
                    }
                    Some((_, held_at, settles_at, amount)) if at < held_at && time < settles_at => {
                        landed.rewards.push((block, (strike.recipient, at, settles_at, amount)));
                        payee = (strike.recipient, U256::ZERO);
                    }
                    Some(_) => {}
                }
            }
            let event = EquivocationProven {
                epoch: 2,
                seq: 10,
                prover: Address::ZERO,
                kindA: strike.a.kind,
                kindB: strike.b.kind,
                hybrid,
                member: if hybrid { MEMBER } else { Address::ZERO },
                recipient: payee.0,
                taken: payee.1,
            };
            logs.push(log(FAULT_PROOF, event.encode_log_data()));
            let struck = CheckpointsStruck {
                epoch: 2,
                by: FAULT_PROOF,
                signer: OTHER,
                firstSeq: 9,
                refused: 2,
                hasCheckpoint: true,
                latestSeq: 8,
                retired: OTHER,
            };
            logs.push(log(store(), struck.encode_log_data()));
        }
        if settleCall::abi_decode(&tx.input).is_ok() {
            landed.paid_at.get_or_insert(block);
            let recipient = landed.reward().map_or(Address::ZERO, |reward| reward.0);
            logs.push(log(FAULT_PROOF, RewardPaid { epoch: 2, recipient, amount: bond() }.encode_log_data()));
        }
        landed.receipts.insert(tx.hash, Receipt { status: Some(U64::from(1)), logs, block_number: None });
        landed.landed_in.insert(tx.hash, block);
    }
}

/// A member's whole self-bond, in MONKEY's base units.
fn bond() -> U256 {
    U256::from(BOND) * U256::from(10u64).pow(U256::from(18u64))
}

/// The prover section with a fresh key file in `dir`.
fn section(dir: &std::path::Path) -> ProveSection {
    std::fs::create_dir_all(dir).unwrap();
    let key_file = dir.join("watcher.key");
    std::fs::write(&key_file, format!("0x{}", "55".repeat(32))).unwrap();
    let min_balance = U256::from(10u64).pow(U256::from(16u64));
    ProveSection { fault_proof: FAULT_PROOF, key_file, recipient: RECIPIENT, min_balance, client: None }
}

/// A prover over `dir`.
fn prover(dir: &std::path::Path) -> Prover {
    Prover::open(&section(dir), (31_337, VAULT, Address::ZERO), (100, 0), dir, &[]).unwrap()
}

fn block(number: u64) -> BlockRef {
    BlockRef { number, hash: B256::from(U256::from(number)) }
}

fn observed(number: u64, time: u64) -> Observed {
    Observed {
        at: block(number),
        time,
        signer: AccountId([1; 20]),
        epoch: 2,
        latest: None,
        head: None,
        finalized: None,
    }
}

/// `FaultProof.rewards` holding a reward for `recipient`, committed in block `committed`, settling at `settles_at`.
fn reward(recipient: Address, committed: u64, settles_at: u64) -> Bytes {
    (recipient, committed, MEMBER, settles_at, Address::ZERO, bond()).abi_encode_params().into()
}

fn log(address: Address, data: alloy::primitives::LogData) -> alloy::rpc::types::Log {
    alloy::rpc::types::Log { inner: alloy::primitives::Log { address, data }, ..Default::default() }
}

/// A checkpoint of `epoch` at `seq` whose root, prefix and seal link are all `byte`.
fn checkpoint(epoch: u64, seq: u64, byte: u8) -> Signed {
    let call = postCheckpointCall {
        checkpoint: CheckpointCall {
            seq,
            root: B256::repeat_byte(byte),
            hasParent: true,
            parentSeq: seq - 1,
            parentRoot: B256::ZERO,
            prefix: B256::repeat_byte(byte),
            stamp: 1,
            inputs: B256::ZERO,
            epoch,
            turn: 7,
            position: 1,
            release: B256::ZERO,
            generation: 1,
            sealLink: B256::repeat_byte(byte),
            points: B256::ZERO,
        },
        signature: Bytes::from(vec![1; 65]),
        pqSignature: Bytes::from(vec![byte; 64]),
    };
    Signed::checkpoint(&call, Source::Vault)
}

/// A v1 head of `epoch` at `seq` whose link is `byte`.
fn head(epoch: u64, seq: u64, byte: u8) -> Signed {
    let call = postCall {
        seq,
        link: B256::repeat_byte(byte),
        parentSeq: 0,
        parentLink: B256::ZERO,
        signature: Bytes::from(vec![3; 65]),
        pqSignature: Bytes::from(vec![4; 64]),
    };
    Signed::head_v1(epoch, &call)
}

/// A seal of `epoch` at `seq` whose link is `byte`.
fn seal(epoch: u64, seq: u64, byte: u8) -> Signed {
    let seal = crate::log::CommandSeal {
        domain: crate::log::CheckpointDomain { chain_id: 31_337, vault: AccountId(VAULT.0.0) },
        signer: AccountId([1; 20]),
        signature: format!("0x{}", "11".repeat(65)),
        epoch: Some(epoch),
    };
    Signed::seal(seq, &seal, B256::repeat_byte(byte)).unwrap()
}
