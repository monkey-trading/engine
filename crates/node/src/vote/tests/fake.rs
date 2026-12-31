//! A fake `PriceVote` and chain for the loop's tests: its challenges, each voter's commitment in each, the checkpoints
//! the vault still holds as challenged, the voter's weight, the block time, and the calls sent to it, which take effect
//! as the contract's do: a commitment counts the voter's weight, a reveal that hashes to the commitment records its answer, a resolution or a
//! close ends the challenge, a settlement slashes a losing or unrevealed commitment into the pool, and a claim records
//! what the voter's share then is and credits its USDC in the fake bond escrow, whose own claim pays the credit out to
//! the voter's account. The final block holds what the latest does or, set apart, an earlier state the latest has
//! moved on from and a reorganisation may yet return it to. Another caller's identical call may land just before the
//! voter's, which then takes effect as the other's and reverts as the voter's; a call may take effect with no receipt
//! seen. Each agreed block is a new one, at which the account's nonce counts the calls taken by then, and every call
//! must be signed at the account's next nonce.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use alloy::consensus::TxEnvelope;
use alloy::eips::Decodable2718;
use alloy::primitives::{Address, B256, Bytes, U256};
use alloy::sol_types::SolCall;

use crate::checkpoints::store::{StoredCheckpoint, checkpointAtCall};
use crate::custody::BlockRef;
use crate::vote::chain::staking::weightAtCall;
use crate::vote::chain::{
    Answer, CLOSED, Challenge, Committers, OPEN, Opening, Quote, RESOLVED, Rules, Tally, Terms, Vote, VoteChain,
    challengeCountCall, challengeOfCall, claimCall, claimable, closeCall, commitCall, commitment_of, escrow,
    escrowCall, resolveCall, revealCall, rulesOfCall, settleCall, slashes_into_pool, storeCall, termsCall, voteOfCall,
};
use crate::watch::availability::Account;
use crate::watch::availability::chain::AvailabilityChain;

pub(super) const CONTRACT: Address = Address::repeat_byte(0xc0);
/// The vote's checkpoint store and bond escrow.
const STORE: Address = Address::repeat_byte(0x5c);
pub(super) const ESCROW: Address = Address::repeat_byte(0xe5);
/// The staking contract that weighs the votes.
const STAKING: Address = Address::repeat_byte(0x57);
pub(super) const AT: BlockRef = BlockRef { number: 7, hash: B256::ZERO };
/// The final block.
const FINAL: BlockRef = BlockRef { number: 6, hash: B256::repeat_byte(6) };
/// The vote's periods: twelve hours each.
pub(super) const PERIOD: u64 = 43_200;
/// When the tests' first challenge opens: an hour after the quote time the tests judge, so its reference window is
/// complete.
pub(super) const OPENED: u64 = crate::vote::tests::TS as u64 / 1_000 + 3_600;

/// The fake contract and chain.
#[derive(Default)]
pub(super) struct Fake {
    pub time: Mutex<u64>,
    pub challenges: Mutex<Vec<Challenge>>,
    /// Each commitment, by challenge and voter.
    pub votes: Mutex<BTreeMap<(u64, Address), Vote>>,
    /// The challenges whose checkpoint the vault no longer holds, those whose checkpoint was posted again at its seq
    /// under the next signer epoch, and the outcome a resolution takes, with or without a quorum.
    pub struck: Mutex<BTreeSet<u64>>,
    pub reposted: Mutex<BTreeSet<u64>>,
    pub outcome: Mutex<u8>,
    pub quorum: Mutex<bool>,
    pub sent: Mutex<Vec<Bytes>>,
    pub estimates: Mutex<u32>,
    /// Whether the chain refuses a commitment, a reveal, a resolution or a close, and whether every read fails.
    pub refuses: Mutex<bool>,
    pub unreadable: Mutex<bool>,
    /// Whether every estimate fails, as with providers that do not answer, and the voters whose settlement the chain
    /// refuses.
    pub estimate_fails: Mutex<bool>,
    pub refuses_settling: Mutex<BTreeSet<Address>>,
    /// The voter's weight at every challenge's snapshot.
    pub weight: Mutex<U256>,
    pub balance: Mutex<U256>,
    /// The voter's USDC credit in the bond escrow, what the escrow has paid its account, and whether the escrow refuses
    /// to pay.
    pub credit: Mutex<U256>,
    pub paid: Mutex<U256>,
    pub escrow_refuses: Mutex<bool>,
    /// The challenges and commitments the final block holds while they differ from the latest's.
    pub finals: Mutex<Option<Final>>,
    /// How many of the voter's next calls another caller's identical call lands just before, so each reverts; how many
    /// next calls take effect with no receipt seen in the voter's wait, as ones still pending; and the last call's
    /// receipt.
    pub rival: Mutex<u32>,
    pub unseen: Mutex<u32>,
    /// How many of the next calls no provider answers. Such a call waits in `mempool`, untaken, with no receipt and
    /// its nonce not mined, until `mine` takes it.
    pub unanswered: Mutex<u32>,
    pub mempool: Mutex<Vec<Bytes>>,
    receipt: Mutex<Option<bool>>,
    /// The calls taken as each agreed block was read, by block, which the account's nonce there counts; the nonce each
    /// call sent was signed at; and what runs as each call is taken.
    blocks: Mutex<Vec<u64>>,
    pub nonces: Mutex<Vec<u64>>,
    pub on_send: Mutex<Option<OnSend>>,
    /// Whether the scan of a challenge's commitments is incomplete, as when most providers do not answer.
    pub scan_incomplete: Mutex<bool>,
}

/// What runs as the fake takes a call, given its input.
pub(super) type OnSend = Box<dyn FnMut(&Bytes) + Send>;

/// What a block holds of the vote: its challenges, and each commitment by challenge and voter.
pub(super) type Final = (Vec<Challenge>, BTreeMap<(u64, Address), Vote>);

/// The vote the tests' voter follows: the fake contract, on the chain the tests' account signs for.
pub(super) fn deployment() -> crate::vote::store::Deployment {
    crate::vote::store::Deployment { chain_id: 31_337, contract: CONTRACT, account: Some(ours()) }
}

/// The voter's account in the tests, whose key `tests::section` writes.
pub(super) fn ours() -> Address {
    Account::from_key(k256::ecdsa::SigningKey::from_slice(&[0x42; 32]).unwrap(), 31_337).address
}

/// An open challenge of the quote `(seq, market, source, mid, ts)` opened at `OPENED`.
pub(super) fn challenge(seq: u64, market: u32, source: &str, mid: &str, ts: i64) -> Challenge {
    Challenge {
        opening: Opening {
            status: OPEN,
            commitEnds: OPENED + PERIOD,
            revealEnds: OPENED + 2 * PERIOD,
            ..Opening::default()
        },
        tally: Tally { rulesVersion: U256::from(1), ..Tally::default() },
        quote: Quote {
            seq,
            market,
            source: source.to_owned(),
            mid: mid.to_owned(),
            ts: ts as u64,
            contractCode: String::new(),
        },
    }
}

impl Fake {
    /// A fake at `OPENED` holding `challenges`, the `n`th holding checkpoint `100 * n` posted at time 5, with the
    /// voter's balance above its minimum and resolutions rejecting.
    pub(super) fn holding(mut challenges: Vec<Challenge>) -> Self {
        for (at, challenge) in challenges.iter_mut().enumerate() {
            let opening = &mut challenge.opening;
            (opening.checkpointSeq, opening.postedAt, opening.points, opening.epoch, opening.staking) =
                (100 * (at as u64 + 1), 5, B256::repeat_byte(1), 1, STAKING);
        }
        let fake = Self::default();
        *fake.time.lock().unwrap() = OPENED;
        *fake.challenges.lock().unwrap() = challenges;
        *fake.balance.lock().unwrap() = U256::from(1_000);
        *fake.outcome.lock().unwrap() = 2;
        *fake.quorum.lock().unwrap() = true;
        fake
    }

    /// What block `at` holds of the vote: the final block's own while it differs from the latest's.
    fn at(&self, at: BlockRef) -> Final {
        match &*self.finals.lock().unwrap() {
            Some(finals) if at == FINAL => finals.clone(),
            _ => (self.challenges.lock().unwrap().clone(), self.votes.lock().unwrap().clone()),
        }
    }

    /// Whether the vault still holds challenge `id`'s checkpoint as it was challenged.
    fn standing(&self, id: u64) -> bool {
        !self.struck.lock().unwrap().contains(&id) && !self.reposted.lock().unwrap().contains(&id)
    }

    /// The calls sent, decoded by kind, with the challenge id.
    pub(super) fn calls(&self) -> Vec<(&'static str, u64)> {
        let sent = self.sent.lock().unwrap();
        let kind = |input: &Bytes| -> (&'static str, U256) {
            if let Ok(call) = commitCall::abi_decode(input) {
                ("commit", call.id)
            } else if let Ok(call) = revealCall::abi_decode(input) {
                ("reveal", call.id)
            } else if let Ok(call) = resolveCall::abi_decode(input) {
                ("resolve", call.id)
            } else if let Ok(call) = closeCall::abi_decode(input) {
                ("close", call.id)
            } else if let Ok(call) = settleCall::abi_decode(input) {
                ("settle", call.id)
            } else if escrow::claimCall::abi_decode(input).is_ok() {
                ("payout", U256::ZERO)
            } else {
                ("claim", claimCall::abi_decode(input).unwrap().id)
            }
        };
        sent.iter().map(kind).map(|(kind, id)| (kind, id.to())).collect()
    }

    /// The voters settled by the calls sent, in order.
    pub(super) fn settled(&self) -> Vec<Address> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter_map(|input| settleCall::abi_decode(input).ok())
            .map(|c| c.voter)
            .collect()
    }

    /// Whether `input` to `to`, the vote or its bond escrow, would succeed now.
    fn succeeds(&self, to: Address, input: &Bytes) -> bool {
        if to == ESCROW {
            let call = escrow::claimCall::abi_decode(input).expect("the escrow's claim");
            return call.recipient == ours()
                && !*self.escrow_refuses.lock().unwrap()
                && !self.credit.lock().unwrap().is_zero();
        }
        let time = *self.time.lock().unwrap();
        let challenges = self.challenges.lock().unwrap();
        let votes = self.votes.lock().unwrap();
        let refuses = *self.refuses.lock().unwrap();
        let of = |id: U256| &challenges[id.to::<usize>() - 1].opening;
        if let Ok(call) = commitCall::abi_decode(input) {
            !refuses && time < of(call.id).commitEnds && !votes.contains_key(&(call.id.to(), ours()))
        } else if let Ok(call) = revealCall::abi_decode(input) {
            let (id, opening) = (call.id.to::<u64>(), of(call.id));
            let answer =
                [Answer::Outside, Answer::Inside, Answer::Inconclusive].into_iter().find(|a| *a as u8 == call.answer);
            let held = votes.get(&(id, ours())).map(|vote| vote.commitment);
            !refuses
                && (opening.commitEnds..opening.revealEnds).contains(&time)
                && answer.is_some_and(|answer| held == Some(commitment_of(id, ours(), answer, call.salt)))
        } else if let Ok(call) = resolveCall::abi_decode(input) {
            !refuses && of(call.id).status == OPEN && time >= of(call.id).revealEnds
        } else if let Ok(call) = closeCall::abi_decode(input) {
            !refuses && of(call.id).status == OPEN && !self.standing(call.id.to())
        } else if let Ok(call) = settleCall::abi_decode(input) {
            let vote = votes.get(&(call.id.to(), call.voter));
            !self.refuses_settling.lock().unwrap().contains(&call.voter)
                && [RESOLVED, CLOSED].contains(&of(call.id).status)
                && vote.is_some_and(|vote| !vote.settled)
        } else {
            claimCall::abi_decode(input).is_ok()
        }
    }

    /// The checkpoint store's record at `seq`: none once its challenge's checkpoint is struck, and one under the next
    /// signer epoch once it was posted again.
    fn record(&self, seq: u64) -> StoredCheckpoint {
        let id = seq / 100;
        let standing = !self.struck.lock().unwrap().contains(&id);
        let epoch = if self.reposted.lock().unwrap().contains(&id) { 2 } else { 1 };
        let opening = self.challenges.lock().unwrap()[id as usize - 1].opening.clone();
        StoredCheckpoint {
            root: B256::ZERO,
            prefix: B256::ZERO,
            inputs: B256::ZERO,
            sealLink: B256::ZERO,
            points: opening.points,
            release: B256::ZERO,
            signer: if standing { Address::repeat_byte(9) } else { Address::ZERO },
            epoch,
            position: 0,
            stamp: 0,
            turn: 0,
            generation: 0,
            postedAt: opening.postedAt,
        }
    }

    /// Applies `input` to `to`, which the chain takes.
    fn apply(&self, to: Address, input: &Bytes) {
        if to == ESCROW {
            let credit = std::mem::take(&mut *self.credit.lock().unwrap());
            *self.paid.lock().unwrap() += credit;
            return;
        }
        let mut challenges = self.challenges.lock().unwrap();
        let mut votes = self.votes.lock().unwrap();
        if let Ok(call) = commitCall::abi_decode(input) {
            let vote = Vote { commitment: call.commitment, counted: U256::from(100), ..Vote::default() };
            votes.insert((call.id.to(), ours()), vote);
        } else if let Ok(call) = revealCall::abi_decode(input) {
            votes.get_mut(&(call.id.to(), ours())).expect("committed").answer = call.answer;
        } else if let Ok(call) = resolveCall::abi_decode(input) {
            let opening = &mut challenges[call.id.to::<usize>() - 1].opening;
            (opening.status, opening.outcome, opening.quorum) =
                (RESOLVED, *self.outcome.lock().unwrap(), *self.quorum.lock().unwrap());
        } else if let Ok(call) = closeCall::abi_decode(input) {
            challenges[call.id.to::<usize>() - 1].opening.status = CLOSED;
        } else if let Ok(call) = settleCall::abi_decode(input) {
            let challenge = &mut challenges[call.id.to::<usize>() - 1];
            let vote = votes.get_mut(&(call.id.to(), call.voter)).expect("committed");
            // A loser loses the slash of 10%, a commitment never revealed 1%.
            let bps = if vote.answer == 0 { 100 } else { 1_000 };
            if slashes_into_pool(challenge, vote) {
                challenge.tally.pool += vote.counted * U256::from(bps) / U256::from(10_000);
            }
            vote.settled = true;
        } else if let Ok(call) = claimCall::abi_decode(input) {
            let id = call.id.to::<u64>();
            let vote = votes.get_mut(&(id, ours())).expect("committed");
            let (monkey, usdc) = claimable(&challenges[id as usize - 1], vote);
            vote.claimedMonkey += monkey;
            vote.claimedUsdc += usdc;
            *self.credit.lock().unwrap() += usdc;
        }
    }
}

impl AvailabilityChain for Fake {
    fn vault(&self) -> Address {
        Address::repeat_byte(0x11)
    }

    async fn view(&self, at: BlockRef, _: &'static str, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        anyhow::ensure!(!*self.unreadable.lock().unwrap(), "no quorum");
        if to == STORE {
            let call = checkpointAtCall::abi_decode(&data).expect("the store's record");
            return Ok(checkpointAtCall::abi_encode_returns(&self.record(call.seq)).into());
        }
        if to == STAKING {
            let call = weightAtCall::abi_decode(&data).expect("a weight");
            assert_eq!(call.account, ours(), "the voter reads its own weight");
            return Ok(weightAtCall::abi_encode_returns(&*self.weight.lock().unwrap()).into());
        }
        if to == ESCROW {
            let call = escrow::claimableCall::abi_decode(&data).expect("the escrow's credit");
            assert_eq!(call.recipient, ours(), "the voter reads its own credit");
            return Ok(escrow::claimableCall::abi_encode_returns(&*self.credit.lock().unwrap()).into());
        }
        assert_eq!(to, CONTRACT);
        let (challenges, votes) = self.at(at);
        let out = if challengeCountCall::abi_decode(&data).is_ok() {
            challengeCountCall::abi_encode_returns(&U256::from(challenges.len()))
        } else if let Ok(call) = challengeOfCall::abi_decode(&data) {
            challengeOfCall::abi_encode_returns(&challenges[call.id.to::<usize>() - 1])
        } else if let Ok(call) = voteOfCall::abi_decode(&data) {
            voteOfCall::abi_encode_returns(&votes.get(&(call.id.to(), call.voter)).cloned().unwrap_or_default())
        } else if let Ok(call) = rulesOfCall::abi_decode(&data) {
            assert_eq!(call.version, U256::from(1), "the challenge's recorded version");
            // Crypto's tolerance is 15 bps, FX's 5, the rest 10.
            rulesOfCall::abi_encode_returns(&Rules { window: 30, toleranceBps: [5, 10, 10, 10, 10, 10, 10, 15] })
        } else if termsCall::abi_decode(&data).is_ok() {
            termsCall::abi_encode_returns(&Terms { commit: PERIOD, reveal: PERIOD, quorumBps: 2_000, slashBps: 1_000 })
        } else if storeCall::abi_decode(&data).is_ok() {
            storeCall::abi_encode_returns(&STORE)
        } else if escrowCall::abi_decode(&data).is_ok() {
            escrowCall::abi_encode_returns(&ESCROW)
        } else {
            panic!("an unexpected read");
        };
        Ok(out.into())
    }

    async fn published_calls(&self, _: Address, _: u64, _: (u64, u64, u64)) -> anyhow::Result<Vec<Vec<Bytes>>> {
        anyhow::bail!("the voter reads no publication")
    }

    async fn estimate(&self, from: Address, to: Address, data: Bytes) -> anyhow::Result<Option<u64>> {
        assert!(from == ours() && [CONTRACT, ESCROW].contains(&to), "the voter calls the vote and its escrow alone");
        *self.estimates.lock().unwrap() += 1;
        anyhow::ensure!(!*self.estimate_fails.lock().unwrap(), "no majority of the providers answered the estimate");
        Ok(self.succeeds(to, &data).then_some(100_000))
    }

    async fn nonce(&self, at: BlockRef, _: Address) -> anyhow::Result<u64> {
        Ok(self.blocks.lock().unwrap()[(at.number - AT.number) as usize])
    }

    async fn fees(&self) -> anyhow::Result<(u128, u128)> {
        Ok((10, 1))
    }

    async fn send(&self, raw: &Bytes) -> anyhow::Result<()> {
        if self.mempool.lock().unwrap().contains(raw) {
            return Ok(());
        }
        let mut unanswered = self.unanswered.lock().unwrap();
        if *unanswered > 0 {
            *unanswered -= 1;
            self.mempool.lock().unwrap().push(raw.clone());
            anyhow::bail!("no provider answered the broadcast");
        }
        drop(unanswered);
        self.take(raw)
    }

    async fn landed(&self, hash: B256) -> anyhow::Result<Option<(bool, u64)>> {
        if self.mempool.lock().unwrap().iter().any(|raw| alloy::primitives::keccak256(raw) == hash) {
            return Ok(None);
        }
        Ok(self.receipt.lock().unwrap().map(|status| (status, AT.number + 1)))
    }
}

impl Fake {
    /// Takes the calls that wait in the mempool, as a block that mines them does.
    pub(super) fn mine(&self) {
        for raw in std::mem::take(&mut *self.mempool.lock().unwrap()) {
            self.take(&raw).unwrap();
        }
    }

    /// Takes the call `raw` at the account's next nonce, which it must be signed at, and applies it.
    /// Error cases:
    /// - `raw` is not an EIP-1559 transaction
    fn take(&self, raw: &Bytes) -> anyhow::Result<()> {
        let TxEnvelope::Eip1559(signed) = TxEnvelope::decode_2718(&mut raw.as_ref())? else { anyhow::bail!("1559") };
        let (to, input) = (*signed.tx().to.to().expect("a call"), signed.tx().input.clone());
        let taken = self.sent.lock().unwrap().len() as u64;
        assert_eq!(signed.tx().nonce, taken, "each call is signed at the account's next nonce, none taken twice");
        assert!(self.succeeds(to, &input), "the voter sends only what the chain takes");
        if let Some(on_send) = self.on_send.lock().unwrap().as_mut() {
            on_send(&input);
        }
        self.apply(to, &input);
        self.sent.lock().unwrap().push(input);
        self.nonces.lock().unwrap().push(taken);
        let take = |count: &Mutex<u32>| {
            let mut count = count.lock().unwrap();
            let taken = *count > 0;
            *count = count.saturating_sub(1);
            taken
        };
        *self.receipt.lock().unwrap() = match (take(&self.rival), take(&self.unseen)) {
            (true, _) => Some(false),
            (false, true) => None,
            (false, false) => Some(true),
        };
        Ok(())
    }
}

impl VoteChain for Fake {
    async fn agreed(&self) -> anyhow::Result<(BlockRef, u64)> {
        anyhow::ensure!(!*self.unreadable.lock().unwrap(), "no quorum on the block");
        let mut blocks = self.blocks.lock().unwrap();
        let number = AT.number + blocks.len() as u64;
        blocks.push(self.sent.lock().unwrap().len() as u64);
        Ok((BlockRef { number, hash: B256::from(U256::from(number)) }, *self.time.lock().unwrap()))
    }

    async fn finalized(&self) -> anyhow::Result<Option<BlockRef>> {
        anyhow::ensure!(!*self.unreadable.lock().unwrap(), "no quorum on the final block");
        Ok(Some(FINAL))
    }

    async fn balance(&self, _: BlockRef, account: Address) -> anyhow::Result<U256> {
        assert_eq!(account, ours());
        Ok(*self.balance.lock().unwrap())
    }

    async fn committers(
        &self,
        contract: Address,
        id: u64,
        (from, until, to): (u64, u64, u64),
    ) -> anyhow::Result<Committers> {
        assert_eq!(contract, CONTRACT);
        let opening = self.challenges.lock().unwrap()[id as usize - 1].opening.clone();
        assert_eq!((from, until), (opening.snapshotBlock + 1, opening.commitEnds), "the commit window");
        assert!(to >= AT.number, "to an agreed block");
        let voters = self.votes.lock().unwrap().keys().filter(|(of, _)| *of == id).map(|(_, voter)| *voter).collect();
        Ok(Committers { voters, complete: !*self.scan_incomplete.lock().unwrap() })
    }
}
