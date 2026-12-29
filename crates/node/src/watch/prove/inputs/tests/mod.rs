//! The input prover against a scripted chain that keeps what lands: the vault's checkpoints and the strikes that refuse
//! them, `InputProof`'s kept checkpoints, commitments, reward and payment, each transaction landing in a block of its
//! own, its finalized block as far behind its latest as a test sets; and a prover over it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use alloy::consensus::TxEnvelope;
use alloy::eips::Decodable2718;
use alloy::primitives::{Address, B256, Bytes, TxKind, U64, U256, address};
use alloy::rpc::types::Filter;
use alloy::sol_types::{SolCall, SolEvent, SolValue};
use engine_core::inputs::InputCounter;
use engine_core::types::AccountId;

use crate::checkpoints::store::{StoredCheckpoint, latestPastWindowCall};
use crate::custody::{BlockRef, Observed, PostedCheckpoint, Receipt};
use crate::test_support::scratch_dir;
use crate::watch::chain::WatchChain;
use crate::watch::config::ProveSection;
use crate::watch::inputs::abi::{
    InputsProven, epochStruckCall, keepCall, proveBelowCall, proveMismatchCall, proveStaleCall, struckCall,
};
use crate::watch::inputs::rules::{Counted, InputFault, Proof, SOURCES};
use crate::watch::prove::Prover;
use crate::watch::prove::artefact::{RewardPaid, commitCall, commitmentsCall, paidCall, rewardsCall, settleCall};

mod flow;
mod recovery;

pub(super) const INPUT_PROOF: Address = address!("0x00000000000000000000000000000000000000f1");
const FAULT_PROOF: Address = address!("0x00000000000000000000000000000000000000f0");
pub(super) const VAULT: Address = address!("0x00000000000000000000000000000000000000ba");
pub(super) const RECIPIENT: Address = address!("0x00000000000000000000000000000000000000aa");
pub(super) const MEMBER: Address = address!("0x00000000000000000000000000000000000000bb");
pub(super) const WINDOW_SECS: u64 = 3_600;

/// A transaction the chain took: its hash, nonce, gas limit, target and input.
#[derive(Clone, Debug)]
pub(super) struct Taken {
    pub(super) hash: B256,
    pub(super) nonce: u64,
    pub(super) gas: u64,
    pub(super) to: Address,
    pub(super) input: Bytes,
}

/// What the chain holds.
#[derive(Default)]
pub(super) struct State {
    /// The vault's checkpoints by seq.
    pub(super) held: BTreeMap<u64, StoredCheckpoint>,
    pub(super) struck_epochs: BTreeSet<u64>,
    /// `InputProof.struck`'s keys: seq, epoch and digest.
    pub(super) kept: BTreeSet<(u64, u64, B256)>,
    /// Each commitment's block.
    pub(super) commitments: BTreeMap<B256, u64>,
    /// The epoch's reward: recipient, commitment block, payout time, amount.
    pub(super) reward: Option<(Address, u64, u64, U256)>,
    pub(super) paid: bool,
    /// The latest checkpoint past its challenge window, if any.
    pub(super) past_window: Option<u64>,
    pub(super) receipts: BTreeMap<B256, Receipt>,
    /// The block each transaction landed in, in nonce order.
    pub(super) landed: Vec<(B256, u64)>,
    pub(super) blocks: u64,
}

/// A chain on which each transaction sent lands at once in a block of its own, while `lands`.
pub(super) struct Fake {
    pub(super) state: Mutex<State>,
    pub(super) taken: Mutex<Vec<(Taken, Bytes)>>,
    pub(super) lands: Mutex<bool>,
    /// A proof input whose simulation reverts, with the data it reverts with.
    pub(super) reverts: Mutex<Option<(Bytes, Bytes)>>,
    /// The faults the chain knows the calls of, so a proof's commitment is found as `InputProof` computes it.
    pub(super) faults: Mutex<Vec<InputFault>>,
    pub(super) time: Mutex<u64>,
    /// Whether the providers agree on a gas estimate.
    pub(super) estimates: Mutex<bool>,
    /// How many blocks the finalized block trails the latest.
    pub(super) trailing: Mutex<u64>,
    /// Whether a strike that a commitment from an earlier block names claims the reward.
    pub(super) rewards: Mutex<bool>,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            state: Mutex::new(State::default()),
            taken: Mutex::new(Vec::new()),
            lands: Mutex::new(true),
            reverts: Mutex::new(None),
            faults: Mutex::new(Vec::new()),
            time: Mutex::new(1_000),
            estimates: Mutex::new(true),
            trailing: Mutex::new(0),
            rewards: Mutex::new(true),
        }
    }
}

impl Fake {
    /// A chain whose vault holds `checkpoint`.
    pub(super) fn holding(checkpoint: &Counted) -> Self {
        let chain = Fake::default();
        chain.state.lock().unwrap().held.insert(checkpoint.seq, stored(checkpoint));
        chain
    }

    /// The latest block, and the finalized one `trailing` blocks behind it.
    pub(super) fn now(&self) -> Observed {
        let number = 100 + self.state.lock().unwrap().blocks;
        let block = |number: u64| BlockRef { number, hash: B256::from(U256::from(number)) };
        let finalized = block(number.saturating_sub(*self.trailing.lock().unwrap()));
        Observed {
            at: block(number),
            time: *self.time.lock().unwrap(),
            signer: AccountId([1; 20]),
            epoch: 2,
            latest: None,
            head: None,
            finalized: Some(finalized),
        }
    }

    /// The transactions sent, decoded, each once.
    pub(super) fn sent(&self) -> Vec<Taken> {
        let mut seen = BTreeSet::new();
        self.taken.lock().unwrap().iter().filter(|(tx, _)| seen.insert(tx.hash)).map(|(tx, _)| tx.clone()).collect()
    }

    /// Lands every transaction sent that has not landed, in order.
    pub(super) fn land_all(&self) {
        let taken = self.taken.lock().unwrap().clone();
        for (tx, _) in taken {
            if !self.state.lock().unwrap().receipts.contains_key(&tx.hash) {
                self.land(&tx);
            }
        }
    }

    /// Lands `tx` in a block of its own, with what its call does.
    fn land(&self, tx: &Taken) {
        let time = *self.time.lock().unwrap();
        let faults = self.faults.lock().unwrap().clone();
        let mut state = self.state.lock().unwrap();
        state.blocks += 1;
        let block = 100 + state.blocks;
        let mut logs = Vec::new();
        let mut status = 1;
        if let Ok(keep) = keepCall::abi_decode(&tx.input) {
            for seq in keep.seqs {
                if let Some(held) = state.held.get(&seq).cloned() {
                    state.kept.insert((seq, held.epoch, held.inputs));
                }
            }
        } else if let Ok(commit) = commitCall::abi_decode(&tx.input) {
            state.commitments.entry(commit.commitment).or_insert(block);
        } else if let Some(fault) = faults.iter().find(|fault| proves(fault, &tx.input)) {
            let checkpoint = &fault.checkpoint;
            let key = (checkpoint.seq, checkpoint.epoch, checkpoint.inputs);
            let reads = state.held.get(&checkpoint.seq).is_some_and(|held| held.epoch == checkpoint.epoch)
                || state.kept.contains(&key);
            if reads {
                state.kept.insert(key);
                state.held.remove(&checkpoint.seq);
                state.struck_epochs.insert(checkpoint.epoch);
                let recipient = recipient_of(&tx.input);
                let committed = state.commitments.get(&fault.commitment(recipient)).copied();
                let mut payee = (Address::ZERO, U256::ZERO);
                if let Some(at) = committed.filter(|at| *at < block && checkpoint.pays())
                    && state.reward.is_none()
                    && *self.rewards.lock().unwrap()
                {
                    state.reward = Some((recipient, at, time + WINDOW_SECS, bond()));
                    payee = (recipient, bond());
                }
                let member = if checkpoint.pays() { MEMBER } else { Address::ZERO };
                let event = InputsProven {
                    epoch: checkpoint.epoch,
                    seq: checkpoint.seq,
                    prover: Address::ZERO,
                    kind: 0,
                    source: fault.source,
                    member,
                    recipient: payee.0,
                    taken: payee.1,
                };
                logs.push(log(INPUT_PROOF, event.encode_log_data()));
            } else {
                status = 0;
            }
        } else if settleCall::abi_decode(&tx.input).is_ok() {
            state.paid = true;
            let recipient = state.reward.map_or(Address::ZERO, |reward| reward.0);
            logs.push(log(INPUT_PROOF, RewardPaid { epoch: 2, recipient, amount: bond() }.encode_log_data()));
        }
        state.receipts.insert(tx.hash, Receipt { status: Some(U64::from(status)), logs, block_number: None });
        state.landed.push((tx.hash, block));
    }

    /// The account's mined nonce at block `at`.
    fn mined(&self, at: u64) -> u64 {
        self.state.lock().unwrap().landed.iter().filter(|(_, block)| *block <= at).count() as u64
    }
}

/// Whether `input` is the call of `fault`'s proof, for any recipient.
fn proves(fault: &InputFault, input: &[u8]) -> bool {
    fault.call(recipient_of(input)) == input
}

/// The recipient a proof's input names, zero for none.
fn recipient_of(input: &[u8]) -> Address {
    proveMismatchCall::abi_decode(input)
        .map(|call| call.recipient)
        .or_else(|_| proveBelowCall::abi_decode(input).map(|call| call.recipient))
        .or_else(|_| proveStaleCall::abi_decode(input).map(|call| call.recipient))
        .unwrap_or_default()
}

/// What the store keeps of `checkpoint`.
pub(super) fn stored(checkpoint: &Counted) -> StoredCheckpoint {
    StoredCheckpoint {
        signer: address!("0x0000000000000000000000000000000000000001"),
        inputs: checkpoint.inputs,
        epoch: checkpoint.epoch,
        turn: checkpoint.turn,
        position: checkpoint.position,
        stamp: checkpoint.stamp,
        ..nothing()
    }
}

/// What the store keeps at a seq it holds no checkpoint at.
fn nothing() -> StoredCheckpoint {
    StoredCheckpoint {
        root: B256::ZERO,
        prefix: B256::ZERO,
        inputs: B256::ZERO,
        sealLink: B256::ZERO,
        points: B256::ZERO,
        release: B256::ZERO,
        signer: Address::ZERO,
        epoch: 0,
        position: 0,
        stamp: 0,
        turn: 0,
        generation: 0,
        postedAt: 0,
    }
}

/// A member's whole self-bond, 2,000 MONKEY.
pub(super) fn bond() -> U256 {
    U256::from(2_000u64) * U256::from(10u64).pow(U256::from(18u64))
}

fn log(address: Address, data: alloy::primitives::LogData) -> alloy::rpc::types::Log {
    alloy::rpc::types::Log { inner: alloy::primitives::Log { address, data }, ..Default::default() }
}

/// A checkpoint of epoch 2 at `seq`, signed under `turn`, whose vault counter is three events.
pub(super) fn checkpoint(seq: u64, turn: u64) -> Counted {
    let mut counters = [InputCounter::default(); SOURCES];
    counters[0] = InputCounter { count: 3, hash: B256::repeat_byte(7) };
    let inputs = B256::repeat_byte(seq as u8);
    Counted { seq, root: B256::repeat_byte(0x40), epoch: 2, turn, position: 1, stamp: 9_000_000, inputs, counters }
}

/// A mismatch of `checkpoint`'s vault counter.
pub(super) fn mismatch(checkpoint: &Counted) -> InputFault {
    InputFault { checkpoint: checkpoint.clone(), source: 0, proof: Proof::Mismatch, why: "a test".into() }
}

/// A prover over `dir`, proving input faults to `INPUT_PROOF`.
pub(super) fn prover(dir: &std::path::Path) -> Prover {
    std::fs::create_dir_all(dir).unwrap();
    let key_file = dir.join("watcher.key");
    std::fs::write(&key_file, format!("0x{}", "66".repeat(32))).unwrap();
    let min_balance = U256::from(10u64).pow(U256::from(16u64));
    let section = ProveSection { fault_proof: FAULT_PROOF, key_file, recipient: RECIPIENT, min_balance, client: None };
    Prover::open(&section, (31_337, VAULT, Address::ZERO), (100, 0), dir, &[]).unwrap().with_inputs(Some(INPUT_PROOF))
}

/// A fresh prover directory named for `test`.
pub(super) fn dir(test: &str) -> std::path::PathBuf {
    scratch_dir(test)
}

impl WatchChain for Fake {
    async fn observe(&self) -> anyhow::Result<Observed> {
        Ok(self.now())
    }

    async fn checkpoints(&self, _: u64, _: u64, _: BlockRef) -> anyhow::Result<(Vec<PostedCheckpoint>, BlockRef)> {
        unreachable!("the prover walks no events")
    }

    async fn header(&self, _: u64) -> anyhow::Result<BlockRef> {
        unreachable!("the prover reads no header")
    }

    async fn signers(&self, _: BlockRef, _: u64) -> anyhow::Result<BTreeSet<AccountId>> {
        unreachable!("the input prover reads no signer")
    }

    async fn stored(&self, _: BlockRef, seq: u64) -> anyhow::Result<StoredCheckpoint> {
        Ok(self.state.lock().unwrap().held.get(&seq).cloned().unwrap_or_else(nothing))
    }

    async fn head_verdict(
        &self,
        _: BlockRef,
        _: (u64, (u64, B256)),
        _: Option<&engine_wire::PqPublicKey>,
    ) -> anyhow::Result<crate::watch::chain::HeadVerdict> {
        unreachable!("the input prover checks no head")
    }

    async fn view(&self, _: BlockRef, _: &'static str, _: Address, data: Bytes) -> anyhow::Result<Bytes> {
        let state = self.state.lock().unwrap();
        if let Ok(call) = struckCall::abi_decode(&data) {
            let kept = state.kept.contains(&(call.seq, call.epoch, call.inputs));
            return Ok((7u64, 1u16, if kept { 1u64 } else { 0 }).abi_encode_params().into());
        }
        if let Ok(call) = epochStruckCall::abi_decode(&data) {
            return Ok(state.struck_epochs.contains(&call.epoch).abi_encode().into());
        }
        if let Ok(call) = commitmentsCall::abi_decode(&data) {
            let block = state.commitments.get(&call.commitment).copied().unwrap_or_default();
            return Ok(U256::from(block).abi_encode().into());
        }
        if rewardsCall::abi_decode(&data).is_ok() {
            let (recipient, committed, settles, amount) = state.reward.unwrap_or((Address::ZERO, 0, 0, U256::ZERO));
            let member = if recipient.is_zero() { Address::ZERO } else { MEMBER };
            return Ok((recipient, committed, member, settles, Address::ZERO, amount).abi_encode_params().into());
        }
        if paidCall::abi_decode(&data).is_ok() {
            return Ok(state.paid.abi_encode().into());
        }
        if latestPastWindowCall::abi_decode(&data).is_ok() {
            let past = state.past_window;
            return Ok((past.is_some(), past.unwrap_or_default(), B256::ZERO, 0u64).abi_encode_params().into());
        }
        anyhow::bail!("an unscripted read: {data}")
    }

    async fn next_block_number(&self, at: BlockRef) -> anyhow::Result<u64> {
        Ok(at.number + 1)
    }

    async fn balance(&self, _: BlockRef, _: Address) -> anyhow::Result<U256> {
        Ok(U256::from(10u64).pow(U256::from(18u64)))
    }

    async fn emitting_inputs(&self, _: &Filter, _: Address) -> anyhow::Result<(Vec<(Option<Address>, Bytes)>, bool)> {
        unreachable!("the input prover reads no posting's form")
    }

    async fn mined_nonce(&self, at: BlockRef, _: Address) -> anyhow::Result<u64> {
        Ok(self.mined(at.number))
    }

    async fn estimate_gas(&self, _: (Address, Address), _: Bytes) -> anyhow::Result<u64> {
        anyhow::ensure!(*self.estimates.lock().unwrap(), "the providers agree on no estimate");
        Ok(100_000)
    }

    async fn fees(&self) -> anyhow::Result<(u128, u128)> {
        Ok((10_000_000, 0))
    }

    async fn send_raw(&self, raw: &Bytes) -> anyhow::Result<()> {
        let decoded = TxEnvelope::decode_2718(&mut raw.as_ref()).expect("a typed transaction");
        let TxEnvelope::Eip1559(signed) = &decoded else { panic!("an EIP-1559 transaction") };
        let TxKind::Call(to) = signed.tx().to else { panic!("a call") };
        let (nonce, gas) = (signed.tx().nonce, signed.tx().gas_limit);
        let taken = Taken { hash: *signed.hash(), nonce, gas, to, input: signed.tx().input.clone() };
        self.taken.lock().unwrap().push((taken.clone(), raw.clone()));
        let landed = self.state.lock().unwrap().receipts.contains_key(&taken.hash);
        if *self.lands.lock().unwrap() && !landed {
            self.land(&taken);
        }
        Ok(())
    }

    async fn receipt(&self, hash: B256) -> anyhow::Result<Option<Receipt>> {
        Ok(self.state.lock().unwrap().receipts.get(&hash).cloned())
    }

    async fn simulate(&self, _: (Address, Address), data: Bytes, _: u64) -> anyhow::Result<Result<Bytes, Bytes>> {
        match &*self.reverts.lock().unwrap() {
            Some((input, revert)) if *input == data => Ok(Err(revert.clone())),
            _ => Ok(Ok(Bytes::new())),
        }
    }
}
