//! A fake chain for the liveness rule's tests: the answers each test sets for the reads
//! `liveness::chain` makes, at one latest block.

use std::sync::Mutex;

use alloy::primitives::{Address, B256, Bytes, U256};
use alloy::sol_types::SolCall;
use anyhow::{Context as _, bail, ensure};
use engine_core::types::AccountId;

use crate::handover::quorum::{namedOperatorCall, namedOperatorReturn};
use crate::liveness::chain::{
    LivenessDomain, currentSetIdCall, fallbackBlockCall, fallbackHashCall, headsCall, headsReturn, keyHolderCall,
    latestMarkCall, latestMarkReturn, livenessCall, livenessReturn, pendingSetIdCall, promotionDueAtCall,
    relayedSeedCall, rotationStateCall, rotationStateReturn, rotationSwitchCall, seedReceiverCall, setOfCall,
    setOfReturn, skipDueAtCall,
};
use crate::liveness::unowned::headReleaseCall;
use crate::log_heads::pq::{
    pqCommitmentsCall, pqCommitmentsReturn, signerPqAtEpochCall, verifiedHeadsCall, verifiedHeadsReturn,
};
use crate::standby_key::chain::{
    AgreedBlock, CandidateReturn, StandbyChain, StandbyDomain, TurnReturn, candidateOfCall, checkpointSignerCall,
    heldTurnCall, promotableCall, registryCall, releaseApprovedCall, releaseOwnerCall, scheduleCall, signerEpochCall,
    standbyHolderCall, turnAtCall, turnAtReturn,
};

pub(crate) const VAULT: Address = Address::repeat_byte(0x7a);
pub(crate) const REGISTRY: Address = Address::repeat_byte(0x6b);
pub(crate) const SCHEDULE: Address = Address::repeat_byte(0x5c);
pub(crate) const LOG_HEADS: Address = Address::repeat_byte(0x4d);
pub(crate) const RECEIVER: Address = Address::repeat_byte(0x3e);
pub(crate) const DOMAIN: LivenessDomain = LivenessDomain {
    standby: StandbyDomain { chain_id: 42161, vault: VAULT, registry: REGISTRY, schedule: SCHEDULE },
    log_heads: LOG_HEADS,
};

/// What the fake chain answers at its latest block.
#[derive(Clone, Debug)]
pub(crate) struct ChainState {
    pub time: u64,
    pub number: u64,
    pub down: bool,
    pub epoch: u64,
    pub signer: Address,
    /// The registry's operator generation: zero while no turn names the operator.
    pub generation: u64,
    pub release: B256,
    /// The release of the epoch's newest head.
    pub head_release: B256,
    pub interval: u64,
    pub misses: u16,
    pub due_at: u64,
    /// `skipDueAt`; `u64::MAX` by default, as once a head latched the assignment.
    pub skip_due_at: u64,
    pub marked: (u64, u64),
    /// The turn in effect, its member and position; turn zero before any is drawn.
    pub turn: u64,
    pub named: (Address, u16),
    /// The set the turn in effect was drawn from.
    pub set: u32,
    /// The set in effect and the one waiting, zero for none, and the time the earliest takes effect.
    pub sets: (u32, u32, u64),
    /// Whether the registry names the schedule.
    pub scheduled: bool,
    /// The set's members: candidate, handover endpoint, promotable standby key.
    pub members: Vec<(Address, String, Address)>,
    /// The members that held an assignment of the turn in effect.
    pub held: Vec<Address>,
    /// The turn drawn before the one in effect, and the members that held an assignment of it.
    pub prior: (u64, Vec<Address>),
    /// The turn in effect's source, zero for none.
    pub source: Address,
    /// The epoch's stored head: seq, signing time, posted-at.
    pub head: (u64, u64, u64),
    /// The block the epoch's stored head bound, a held head's; zero for a live head.
    pub head_bound: u64,
    /// How long each call takes to answer.
    pub latency: std::time::Duration,
    /// The candidate that registered each standby key, by key.
    pub holders: Vec<(Address, Address)>,
    /// Whether the timelock approved every candidate's registered release (`release`).
    pub approved: bool,
    /// The candidate each release belongs to; every other release belongs to none.
    pub owners: Vec<(B256, Address)>,
    /// The calls that fail, by operation, each after answering the given number more times.
    pub failing: Vec<(&'static str, usize)>,
    /// The registry's rotation switch.
    pub switch: bool,
    /// A turn, and what the seed receiver holds for it: its relayed seed, its fallback's block hash and
    /// the block its first fix landed in; every other turn has a relayed seed.
    pub seed: (u64, B256, B256, u64),
    /// The epoch's PQ key id, zero for one that checks ECDSA alone; the stored head's digest and the keccak-256 of
    /// the ML-DSA half its post carried; and that half as the head's log carries it, `None` for a log no provider
    /// returns.
    pub pq: (B256, B256, B256, Option<Vec<u8>>),
    /// The epoch's verified head: seq and posted-at.
    pub verified: (u64, u64),
}

/// A chain whose latest block's answers a test sets.
pub(crate) struct FakeChain(pub Mutex<ChainState>);

/// The fake chain's latest block.
pub(crate) struct FakeBlock<'a>(&'a FakeChain);

impl Default for ChainState {
    /// Turn 20,400 names the operator at `named`, in epoch 1, on a 60 s interval of 5 misses, at
    /// block 100 and second 1,800,000,000.
    fn default() -> Self {
        Self {
            time: 1_800_000_000,
            number: 100,
            down: false,
            epoch: 1,
            signer: Address::repeat_byte(0x51),
            generation: 3,
            release: B256::repeat_byte(0x5e),
            head_release: B256::repeat_byte(0xee),
            interval: 60,
            misses: 5,
            due_at: 1_800_000_300,
            skip_due_at: u64::MAX,
            marked: (29_999_999, 99),
            turn: 20_400,
            named: (Address::repeat_byte(0xa1), 0),
            set: 1,
            sets: (1, 0, 0),
            scheduled: true,
            members: Vec::new(),
            held: Vec::new(),
            prior: (0, Vec::new()),
            source: Address::ZERO,
            head: (0, 0, 0),
            head_bound: 0,
            latency: std::time::Duration::ZERO,
            holders: Vec::new(),
            approved: true,
            owners: Vec::new(),
            failing: Vec::new(),
            switch: true,
            seed: (0, B256::ZERO, B256::ZERO, 0),
            pq: (B256::ZERO, B256::ZERO, B256::ZERO, None),
            verified: (0, 0),
        }
    }
}

impl FakeChain {
    /// A chain answering `state`.
    pub(crate) fn new(state: ChainState) -> Self {
        Self(Mutex::new(state))
    }

    /// Changes what the chain answers.
    pub(crate) fn set(&self, change: impl FnOnce(&mut ChainState)) {
        change(&mut self.0.lock().unwrap());
    }
}

impl StandbyChain for FakeChain {
    type Block<'a>
        = FakeBlock<'a>
    where
        Self: 'a;

    async fn latest(&self) -> anyhow::Result<FakeBlock<'_>> {
        anyhow::ensure!(!self.0.lock().unwrap().down, "custody RPC quorum lost for latest_block");
        Ok(FakeBlock(self))
    }

    /// The latest block: these tests' chain finalizes at once.
    async fn finalized(&self) -> anyhow::Result<FakeBlock<'_>> {
        self.latest().await
    }
}

impl AgreedBlock for FakeBlock<'_> {
    fn time(&self) -> u64 {
        self.0.0.lock().unwrap().time
    }

    fn number(&self) -> u64 {
        self.0.0.lock().unwrap().number
    }

    fn hash(&self) -> B256 {
        B256::from(U256::from(self.number()))
    }

    async fn call(&self, operation: &'static str, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        let latency = self.0.0.lock().unwrap().latency;
        if !latency.is_zero() {
            tokio::time::sleep(latency).await;
        }
        let mut chain = self.0.0.lock().unwrap();
        if let Some((_, answers)) = chain.failing.iter_mut().find(|(failing, _)| *failing == operation) {
            ensure!(*answers > 0, "{operation} failed");
            *answers -= 1;
        }
        answer(&chain, to, &data).map(Bytes::from)
    }

    /// The posted half the state holds, or none returned.
    async fn posted_half(
        &self,
        _contract: Address,
        _head: (u64, u64),
        _posted_at: u64,
        _pq_hash: B256,
    ) -> anyhow::Result<Vec<u8>> {
        let half = self.0.0.lock().unwrap().pq.3.clone();
        half.context("no provider returned the head's post")
    }
}

/// The fake chain's answer to the call of `data` to `to`.
/// Error cases:
/// - a call the fake does not answer, or one that does not decode
pub(crate) fn answer(chain: &ChainState, to: Address, data: &[u8]) -> anyhow::Result<Vec<u8>> {
    fn is<C: SolCall>(data: &[u8]) -> bool {
        data.starts_with(&C::SELECTOR)
    }
    Ok(if to == VAULT && is::<registryCall>(data) {
        registryCall::abi_encode_returns(&REGISTRY)
    } else if to == REGISTRY && is::<scheduleCall>(data) {
        scheduleCall::abi_encode_returns(&if chain.scheduled { SCHEDULE } else { Address::ZERO })
    } else if to == VAULT && is::<signerEpochCall>(data) {
        signerEpochCall::abi_encode_returns(&chain.epoch)
    } else if to == VAULT && is::<checkpointSignerCall>(data) {
        checkpointSignerCall::abi_encode_returns(&chain.signer)
    } else if to == REGISTRY && is::<rotationStateCall>(data) {
        rotationStateCall::abi_encode_returns(&rotationStateReturn {
            enabled: true,
            release: chain.release,
            generation: chain.generation,
            until: 0,
        })
    } else if to == SCHEDULE && is::<livenessCall>(data) {
        livenessCall::abi_encode_returns(&livenessReturn {
            heartbeatInterval: chain.interval,
            headTolerance: 30,
            heartbeatMisses: chain.misses,
            headBlocks: 200,
        })
    } else if to == SCHEDULE && is::<promotionDueAtCall>(data) {
        promotionDueAtCall::abi_encode_returns(&chain.due_at)
    } else if to == SCHEDULE && is::<skipDueAtCall>(data) {
        skipDueAtCall::abi_encode_returns(&chain.skip_due_at)
    } else if to == SCHEDULE && is::<latestMarkCall>(data) {
        latestMarkCall::abi_encode_returns(&latestMarkReturn { slot: chain.marked.0, blockNumber: chain.marked.1 })
    } else if to == SCHEDULE && is::<turnAtCall>(data) {
        let named = TurnReturn {
            candidate: chain.named.0,
            position: chain.named.1,
            reason: 0,
            setId: chain.set,
            generation: chain.generation,
            prior: chain.prior.0,
            seed: B256::ZERO,
            source: chain.source,
        };
        turnAtCall::abi_encode_returns(&turnAtReturn { turn: chain.turn, _1: named })
    } else if to == SCHEDULE && is::<setOfCall>(data) {
        let candidates = chain.members.iter().map(|(candidate, ..)| *candidate).collect();
        let weights = chain.members.iter().map(|_| U256::from(1)).collect();
        setOfCall::abi_encode_returns(&setOfReturn { epoch: 1, effectiveAt: chain.sets.2, candidates, weights })
    } else if to == SCHEDULE && is::<currentSetIdCall>(data) {
        currentSetIdCall::abi_encode_returns(&chain.sets.0)
    } else if to == SCHEDULE && is::<pendingSetIdCall>(data) {
        pendingSetIdCall::abi_encode_returns(&chain.sets.1)
    } else if to == REGISTRY && is::<candidateOfCall>(data) {
        let candidate = candidateOfCall::abi_decode(data)?.candidate;
        let endpoint = chain.members.iter().find(|(member, ..)| *member == candidate).map(|(_, endpoint, _)| endpoint);
        candidateOfCall::abi_encode_returns(&CandidateReturn {
            adminKey: candidate,
            adminPqKeyId: alloy::primitives::B256::ZERO,
            enclave: Address::ZERO,
            bond: U256::ZERO,
            release: chain.release,
            registration: 0,
            apiHostname: String::new(),
            handoverEndpoint: endpoint.cloned().unwrap_or_default(),
        })
    } else if to == REGISTRY && is::<releaseApprovedCall>(data) {
        releaseApprovedCall::abi_encode_returns(&chain.approved)
    } else if to == REGISTRY && is::<namedOperatorCall>(data) {
        let (candidate, release) = (chain.named.0, chain.release);
        let named = namedOperatorReturn {
            candidate,
            adminKey: Address::ZERO,
            adminPqKeyId: alloy::primitives::B256::ZERO,
            release,
            since: 0,
        };
        namedOperatorCall::abi_encode_returns(&named)
    } else if to == REGISTRY && is::<releaseOwnerCall>(data) {
        let release = releaseOwnerCall::abi_decode(data)?.release;
        let owner = chain.owners.iter().find(|(owned, _)| *owned == release).map(|(_, owner)| *owner);
        releaseOwnerCall::abi_encode_returns(&owner.unwrap_or_default())
    } else if to == SCHEDULE && is::<promotableCall>(data) {
        let candidate = promotableCall::abi_decode(data)?.candidate;
        let key = chain.members.iter().find(|(member, ..)| *member == candidate).map(|(.., key)| *key);
        promotableCall::abi_encode_returns(&key.unwrap_or_default())
    } else if to == SCHEDULE && is::<heldTurnCall>(data) {
        let asked = heldTurnCall::abi_decode(data)?;
        let held = (asked.turn == chain.turn && chain.held.contains(&asked.candidate))
            || (asked.turn == chain.prior.0 && chain.prior.1.contains(&asked.candidate));
        heldTurnCall::abi_encode_returns(&held)
    } else if to == SCHEDULE && is::<standbyHolderCall>(data) {
        let key = standbyHolderCall::abi_decode(data)?.key;
        let holder = chain.holders.iter().find(|(held, _)| *held == key).map(|(_, holder)| *holder);
        standbyHolderCall::abi_encode_returns(&holder.unwrap_or_default())
    } else if to == SCHEDULE && is::<seedReceiverCall>(data) {
        seedReceiverCall::abi_encode_returns(&RECEIVER)
    } else if to == REGISTRY && is::<rotationSwitchCall>(data) {
        rotationSwitchCall::abi_encode_returns(&chain.switch)
    } else if to == RECEIVER && is::<relayedSeedCall>(data) {
        let turn = relayedSeedCall::abi_decode(data)?.turn;
        let relayed = if turn == chain.seed.0 { chain.seed.1 } else { B256::repeat_byte(0x5d) };
        relayedSeedCall::abi_encode_returns(&relayed)
    } else if to == RECEIVER && is::<fallbackHashCall>(data) {
        let turn = fallbackHashCall::abi_decode(data)?.turn;
        fallbackHashCall::abi_encode_returns(&if turn == chain.seed.0 { chain.seed.2 } else { B256::ZERO })
    } else if to == RECEIVER && is::<fallbackBlockCall>(data) {
        let turn = fallbackBlockCall::abi_decode(data)?.turn;
        fallbackBlockCall::abi_encode_returns(&U256::from(if turn == chain.seed.0 { chain.seed.3 } else { 0 }))
    } else if to == REGISTRY && is::<keyHolderCall>(data) {
        keyHolderCall::abi_encode_returns(&chain.named.0)
    } else if to == VAULT && is::<signerPqAtEpochCall>(data) {
        signerPqAtEpochCall::abi_encode_returns(&chain.pq.0)
    } else if to == LOG_HEADS && is::<pqCommitmentsCall>(data) {
        pqCommitmentsCall::abi_encode_returns(&pqCommitmentsReturn { digest: chain.pq.1, pqHash: chain.pq.2 })
    } else if to == LOG_HEADS && is::<verifiedHeadsCall>(data) {
        let (seq, posted_at) = chain.verified;
        verifiedHeadsCall::abi_encode_returns(&verifiedHeadsReturn {
            seq,
            link: B256::from(U256::from(seq)),
            signedAt: 0,
            boundBlock: 0,
            postedAt: posted_at,
        })
    } else if to == LOG_HEADS && is::<headReleaseCall>(data) {
        headReleaseCall::abi_encode_returns(&chain.head_release)
    } else if to == LOG_HEADS && is::<headsCall>(data) {
        let (seq, signed_at, posted_at) = chain.head;
        headsCall::abi_encode_returns(&headsReturn {
            seq,
            link: B256::from(U256::from(seq)),
            signedAt: signed_at,
            boundBlock: chain.head_bound,
            postedAt: posted_at,
        })
    } else {
        bail!("the fake chain does not answer this call to {to}")
    })
}

/// A member's account: `byte` repeated.
pub(crate) fn account(byte: u8) -> AccountId {
    AccountId([byte; 20])
}

#[tokio::test]
async fn the_view_reads_every_part_at_one_block() {
    let chain = FakeChain::new(ChainState::default());
    let view = crate::liveness::chain::view(&chain.latest().await.unwrap(), &DOMAIN).await.unwrap();
    assert!(view.turn_names_operator());
    assert_eq!((view.time, view.number, view.epoch, view.due_at), (1_800_000_000, 100, 1, 1_800_000_300));
    assert_eq!((view.rule.interval, view.rule.misses, view.marked_slot, view.marked_block), (60, 5, 29_999_999, 99));
    let named = view.named.unwrap();
    assert_eq!((named.turn, named.candidate, named.set, named.generation), (20_400, account(0xa1), 1, 3));
    chain.set(|chain| chain.generation = 0);
    let view = crate::liveness::chain::view(&chain.latest().await.unwrap(), &DOMAIN).await.unwrap();
    assert!(!view.turn_names_operator(), "a zero generation: no turn names the operator");
}

impl StandbyChain for std::sync::Arc<FakeChain> {
    type Block<'a>
        = FakeBlock<'a>
    where
        Self: 'a;

    async fn latest(&self) -> anyhow::Result<FakeBlock<'_>> {
        self.as_ref().latest().await
    }

    async fn finalized(&self) -> anyhow::Result<FakeBlock<'_>> {
        self.as_ref().latest().await
    }
}
