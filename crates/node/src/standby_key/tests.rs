//! The standby keys' tests, over a fake chain whose answers each test sets: the seal and its opening
//! rule (`seal`), the vouch (`vouch`), and the hybrid vouch vector the contracts share (`vector`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use alloy::primitives::{Address, B256, Bytes, U256, keccak256};
use alloy::sol_types::{SolCall, SolValue};
use anyhow::{bail, ensure};
use engine_core::types::Millis;

use super::chain::strikes::{standbyExcludedCall, standbyOfCall as standbyRecordCall, standbyOfReturn};
use super::chain::vouches::{epochStruckCall, excludedCall, standbyCheckCall, vouchesOfCall, vouchesOfReturn};
use super::chain::{
    AgreedBlock, AssignmentReturn, CandidateReturn, RevisionReturn, StandbyChain, StandbyDomain, TurnReturn,
    assignmentHeadOfCall, assignmentHeadOfReturn, candidateOfCall, checkpointEpochAtCall, checkpointSignerCall,
    checkpointSignerPqCall, excluded, in_effect, promotableCall, promotion_of, registryCall, releaseApprovedCall,
    revisionOfCall, revisionOfReturn, scheduleCall, signerAtEpochCall, signerEpochCall, signers_from,
    standbyHolderCall, standbyOfCall, struckEpochCall, turnAtCall, turnAtReturn, turnOfCall,
};
use super::*;
use crate::liveness::chain::{rotationStateCall, rotationStateReturn};
use crate::tee::sealing::MockSealer;
use crate::test_support::scratch_dir;

mod seal;
mod standing;

/// A standby key the schedule holds reads as excluded once a strike struck the epoch of every vouch it keeps, unless it
/// keeps a root vouch, and another key the candidate's record does not name never does.
#[tokio::test]
async fn a_standby_key_whose_every_kept_epoch_is_struck_is_excluded() {
    let chain = FakeChain::new();
    let key = AccountId([0x5e; 20]);
    chain.set(|chain| _ = chain.promotable.insert(Address::from(CANDIDATE.0), Address::from(key.0)));
    let read = |key| futures_util::FutureExt::now_or_never(excluded(&chain, &DOMAIN, CANDIDATE, key));
    assert!(!read(key).unwrap().unwrap(), "no strike");
    chain.set(|chain| _ = chain.struck.insert(1));
    assert!(read(key).unwrap().unwrap(), "the key's one epoch, 1, is struck");
    chain.set(|chain| _ = chain.vouches.insert(Address::from(key.0), (false, vec![1, 2])));
    assert!(!read(key).unwrap().unwrap(), "epoch 2 is not struck");
    chain.set(|chain| _ = chain.vouches.insert(Address::from(key.0), (true, vec![1])));
    assert!(!read(key).unwrap().unwrap(), "a root vouch");
    assert!(!read(AccountId([0x77; 20])).unwrap().unwrap(), "a key the record does not name");
    // A check deployed before kept vouches leaves the answer to the store, by the registration's epoch.
    chain.set(|chain| chain.legacy_check = true);
    assert!(read(key).unwrap().unwrap(), "the registration's epoch, 1, is struck");
    chain.set(|chain| _ = chain.struck.remove(&1));
    assert!(!read(key).unwrap().unwrap());
}
mod nameable;
mod vector;
mod vouch;
mod vouches;

const CHAIN_ID: u64 = 42161;
const VAULT: Address = Address::repeat_byte(0x7a);
const REGISTRY: Address = Address::repeat_byte(0x6b);
const SCHEDULE: Address = Address::repeat_byte(0x5c);
/// The schedule's standby check.
const CHECK: Address = Address::repeat_byte(0x5d);
const DOMAIN: StandbyDomain =
    StandbyDomain { chain_id: CHAIN_ID, vault: VAULT, registry: REGISTRY, schedule: SCHEDULE };
/// The member whose standby keys the tests seal.
const CANDIDATE: AccountId = AccountId([0xca; 20]);
const LAUNCH: [u8; 48] = [0x11; 48];
const CONFIG: [u8; 32] = [0xc1; 32];
/// The tests' trusted time, and the latest block's time.
const NOW_MS: Millis = 1_800_000_000_000;

/// A turn's latest assignment: its member, position, reason and generation.
type Named = (Address, u16, u8, u64);

/// What the fake chain answers at its latest block.
struct ChainState {
    /// The latest block's time, in seconds.
    time: u64,
    /// The custody quorum is lost.
    down: bool,
    signer: Address,
    /// The PQ key id of the vault's signer epoch in force.
    signer_pq: B256,
    epoch: u64,
    /// Each registered candidate's release.
    releases: BTreeMap<Address, B256>,
    /// The releases the timelock approved, by candidate.
    approved: BTreeSet<(Address, B256)>,
    /// What `promotable` answers, by candidate.
    promotable: BTreeMap<Address, Address>,
    /// What `standbyHolder` answers, by key.
    holders: BTreeMap<Address, Address>,
    /// The PQ key id of each candidate's standby key record, which `standbyOf` answers.
    standby_pq: BTreeMap<Address, B256>,
    /// The turn in effect at `time`, and its latest assignment's member, position, reason and
    /// generation.
    turn: u64,
    named: (Address, u16, u8, u64),
    /// The turn drawn before the one in effect, and each earlier turn's latest assignment as `named`
    /// with the turn drawn before it.
    prior: u64,
    turns: BTreeMap<u64, (Named, u64)>,
    assignments: BTreeMap<(u64, u16), (AssignmentReturn, Vec<RevisionReturn>)>,
    /// The release and generation the registry names for the operator in effect.
    rotation: (B256, u64),
    /// The latest block's assignments are not final yet: a final block records none.
    unfinal: bool,
    /// How many blocks the final block trails the latest one by, at the same time.
    final_lag: u64,
    /// The vault's signer by epoch.
    history: BTreeMap<u64, Address>,
    /// The signer epoch whose signer a strike last retired, zero for none (`Vault.struckEpoch`).
    struck_epoch: u64,
    /// The signer epoch of the checkpoint every promotion fixed (`CheckpointStore.checkpointEpochAt`).
    checkpoint_epoch: u64,
    /// The signer epochs a strike struck (`CheckpointStore.epochStruck`).
    struck: BTreeSet<u64>,
    /// Each standby key's vouches, its root vouch and its signer epochs (`StandbyCheck.vouchesOf`). A key not here
    /// holds one vouch, epoch 1's.
    vouches: BTreeMap<Address, (bool, Vec<u64>)>,
    /// The schedule's check was deployed before kept vouches, so it reverts their reads.
    legacy_check: bool,
    /// The current set's members as a promotion past a strike reads them (`nameable`).
    set: nameable::SetState,
}

impl ChainState {
    /// `key`'s kept vouches.
    fn vouches_of(&self, key: Address) -> (bool, Vec<u64>) {
        self.vouches.get(&key).cloned().unwrap_or((false, vec![1]))
    }
}

/// A chain whose latest block's answers a test sets.
struct FakeChain(Mutex<ChainState>);

/// The fake chain's latest block, or its final block.
struct FakeBlock<'a>(&'a FakeChain, bool);

impl StandbyChain for FakeChain {
    type Block<'a>
        = FakeBlock<'a>
    where
        Self: 'a;

    async fn latest(&self) -> anyhow::Result<FakeBlock<'_>> {
        ensure!(!self.0.lock().unwrap().down, "custody RPC quorum lost for latest_block");
        Ok(FakeBlock(self, false))
    }

    /// The latest block, but for assignments not yet final.
    async fn finalized(&self) -> anyhow::Result<FakeBlock<'_>> {
        ensure!(!self.0.lock().unwrap().down, "custody RPC quorum lost for finalized_block");
        Ok(FakeBlock(self, true))
    }
}

impl AgreedBlock for FakeBlock<'_> {
    fn time(&self) -> u64 {
        self.0.0.lock().unwrap().time
    }

    fn number(&self) -> u64 {
        let chain = self.0.0.lock().unwrap();
        chain.time - if self.1 { chain.final_lag } else { 0 }
    }

    fn hash(&self) -> B256 {
        B256::from(U256::from(self.0.0.lock().unwrap().time))
    }

    async fn call(&self, _operation: &'static str, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        let chain = self.0.0.lock().unwrap();
        if self.1 && chain.unfinal && to == SCHEDULE && data.starts_with(&assignmentHeadOfCall::SELECTOR) {
            return Ok(Bytes::from(assignmentHeadOfCall::abi_encode_returns(&assignmentHeadOfReturn {
                _0: empty_assignment(),
                count: U256::ZERO,
                latest: no_revision(),
            })));
        }
        answer(&chain, to, &data).map(Bytes::from)
    }

    /// `call`, a revert answering `None`, as a quorum of providers that agree on it votes.
    async fn call_or_revert(&self, operation: &'static str, to: Address, data: Bytes) -> anyhow::Result<Option<Bytes>> {
        match self.call(operation, to, data).await {
            Ok(out) => Ok(Some(out)),
            Err(e) if format!("{e:#}").contains("reverted") => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl FakeChain {
    /// A chain at `NOW_MS` whose vault is in signer epoch 1 under another key, with no candidate
    /// registered and no turn drawn.
    fn new() -> Self {
        Self(Mutex::new(ChainState {
            time: u64::try_from(NOW_MS / 1000).unwrap(),
            down: false,
            signer: Address::repeat_byte(0x51),
            signer_pq: B256::repeat_byte(0x5b),
            epoch: 1,
            releases: BTreeMap::new(),
            approved: BTreeSet::new(),
            promotable: BTreeMap::new(),
            holders: BTreeMap::new(),
            standby_pq: BTreeMap::new(),
            turn: 0,
            named: (Address::ZERO, 0, 0, 0),
            prior: 0,
            turns: BTreeMap::new(),
            assignments: BTreeMap::new(),
            rotation: (B256::ZERO, 0),
            unfinal: false,
            final_lag: 0,
            history: BTreeMap::new(),
            struck_epoch: 0,
            checkpoint_epoch: 1,
            struck: BTreeSet::new(),
            vouches: BTreeMap::new(),
            legacy_check: false,
            set: nameable::SetState::default(),
        }))
    }

    /// Changes what the chain answers.
    fn set(&self, change: impl FnOnce(&mut ChainState)) {
        change(&mut self.0.lock().unwrap());
    }

    /// Registers `candidate` on `release`, approved for it unless `approved` is false.
    fn register(&self, candidate: AccountId, release: [u8; 32], approved: bool) {
        let (candidate, release) = (address(candidate), B256::from(release));
        self.set(|chain| {
            chain.releases.insert(candidate, release);
            if approved {
                chain.approved.insert((candidate, release));
            }
        });
    }

    /// Lists `key` as `candidate`'s promotable standby key, its record naming no ML-DSA-65 key.
    fn list_promotable(&self, candidate: AccountId, key: AccountId) {
        self.list_pair(candidate, key, B256::ZERO);
    }

    /// Lists `key` as `candidate`'s promotable standby key, paired with the ML-DSA-65 key whose PQ key id is `pq`.
    fn list_pair(&self, candidate: AccountId, key: AccountId, pq: B256) {
        self.set(|chain| {
            chain.promotable.insert(address(candidate), address(key));
            chain.holders.insert(address(key), address(candidate));
            chain.standby_pq.insert(address(candidate), pq);
        });
    }

    /// Promotes `candidate`'s `key` as turn 9's assignment at position 3, in signer epoch 2 and
    /// generation 7, fixing `PROMOTION`'s prefixes: the key is the vault's signer, no longer promotable.
    fn promote(&self, candidate: AccountId, key: AccountId) {
        let promotion = PROMOTION;
        let assignment = AssignmentReturn {
            candidate: address(candidate),
            adminKey: Address::repeat_byte(0xad),
            setId: 1,
            reason: 2,
            standbyKey: address(key),
            signerEpoch: promotion.signer_epoch,
            headSeq: promotion.head_seq,
            headLink: promotion.head_link,
            checkpointSeq: promotion.checkpoint_seq,
            checkpointRoot: promotion.checkpoint_root,
            at: 0,
        };
        let revision = RevisionReturn { release: B256::from(release().id()), generation: promotion.generation };
        self.set(|chain| {
            chain.promotable.remove(&address(candidate));
            chain.holders.insert(address(key), address(candidate));
            (chain.signer, chain.epoch) = (address(key), promotion.signer_epoch);
            chain.turn = promotion.turn;
            chain.named = (address(candidate), promotion.position, 2, promotion.generation);
            chain.assignments.insert((promotion.turn, promotion.position), (assignment, vec![revision]));
            chain.rotation = (B256::from(release().id()), promotion.generation);
        });
    }

    /// Starts the turn after the one in effect, a day on, drawn for `candidate` in `generation`.
    fn draw_next(&self, candidate: AccountId, generation: u64) {
        self.set(|chain| {
            chain.turns.insert(chain.turn, (chain.named, chain.prior));
            (chain.time, chain.prior, chain.turn) = (chain.time + 86_400, chain.turn, chain.turn + 1);
            chain.named = (address(candidate), 0, 0, generation);
        });
    }
}

/// The promotion `FakeChain::promote` makes.
const PROMOTION: Promotion = Promotion {
    turn: 9,
    position: 3,
    signer_epoch: 2,
    generation: 7,
    head_seq: 120,
    head_link: B256::repeat_byte(0x4c),
    checkpoint_seq: 100,
    checkpoint_root: B256::repeat_byte(0x7e),
    at: 0,
    block: 0,
    carried: 9,
    struck: false,
};

// ── Helpers ──

/// The zeros the schedule answers for an assignment it never made.
fn empty_assignment() -> AssignmentReturn {
    AssignmentReturn {
        candidate: Address::ZERO,
        adminKey: Address::ZERO,
        setId: 0,
        reason: 0,
        standbyKey: Address::ZERO,
        signerEpoch: 0,
        headSeq: 0,
        headLink: B256::ZERO,
        checkpointSeq: 0,
        checkpointRoot: B256::ZERO,
        at: 0,
    }
}

/// The fake chain's answer to the call of `data` to `to`.
/// Error cases:
/// - a call the fake does not answer, or one that does not decode
fn answer(chain: &ChainState, to: Address, data: &[u8]) -> anyhow::Result<Vec<u8>> {
    fn is<C: SolCall>(data: &[u8]) -> bool {
        data.starts_with(&C::SELECTOR)
    }
    Ok(if to == VAULT && is::<registryCall>(data) {
        registryCall::abi_encode_returns(&REGISTRY)
    } else if to == REGISTRY && is::<scheduleCall>(data) {
        scheduleCall::abi_encode_returns(&SCHEDULE)
    } else if to == VAULT && is::<checkpointSignerCall>(data) {
        checkpointSignerCall::abi_encode_returns(&chain.signer)
    } else if to == VAULT && is::<checkpointSignerPqCall>(data) {
        checkpointSignerPqCall::abi_encode_returns(&chain.signer_pq)
    } else if to == VAULT && is::<signerEpochCall>(data) {
        signerEpochCall::abi_encode_returns(&chain.epoch)
    } else if to == REGISTRY && is::<candidateOfCall>(data) {
        let release = chain.releases.get(&candidateOfCall::abi_decode(data)?.candidate);
        candidateOfCall::abi_encode_returns(&CandidateReturn {
            adminKey: if release.is_some() { Address::repeat_byte(0xad) } else { Address::ZERO },
            adminPqKeyId: B256::ZERO,
            enclave: Address::ZERO,
            bond: U256::ZERO,
            release: release.copied().unwrap_or_default(),
            registration: 0,
            apiHostname: String::new(),
            handoverEndpoint: String::new(),
        })
    } else if to == REGISTRY && is::<releaseApprovedCall>(data) {
        let approval = releaseApprovedCall::abi_decode(data)?.approval;
        let approved = chain.approved.iter().any(|pair| keccak256(pair.abi_encode()) == approval);
        releaseApprovedCall::abi_encode_returns(&approved)
    } else if to == SCHEDULE && is::<standbyHolderCall>(data) {
        let key = standbyHolderCall::abi_decode(data)?.key;
        standbyHolderCall::abi_encode_returns(&chain.holders.get(&key).copied().unwrap_or_default())
    } else if to == SCHEDULE && is::<standbyOfCall>(data) {
        let candidate = standbyOfCall::abi_decode(data)?.candidate;
        standbyRecordCall::abi_encode_returns(&standbyOfReturn {
            key: chain.promotable.get(&candidate).copied().unwrap_or_default(),
            pqKeyId: chain.standby_pq.get(&candidate).copied().unwrap_or_default(),
            release: chain.releases.get(&candidate).copied().unwrap_or_default(),
            at: 0,
            vouchedUnder: 1,
        })
    } else if to == SCHEDULE && is::<promotableCall>(data) {
        let candidate = promotableCall::abi_decode(data)?.candidate;
        promotableCall::abi_encode_returns(&chain.promotable.get(&candidate).copied().unwrap_or_default())
    } else if to == SCHEDULE && is::<turnAtCall>(data) {
        ensure!(turnAtCall::abi_decode(data)?.timestamp == chain.time, "the turn was read at another time");
        let (candidate, position, reason, generation) = chain.named;
        let named = TurnReturn {
            candidate,
            position,
            reason,
            setId: 1,
            generation,
            prior: chain.prior,
            seed: B256::ZERO,
            source: Address::ZERO,
        };
        turnAtCall::abi_encode_returns(&turnAtReturn { turn: chain.turn, _1: named })
    } else if to == SCHEDULE && is::<turnOfCall>(data) {
        let turn = turnOfCall::abi_decode(data)?.turn;
        let ((candidate, position, reason, generation), prior) = chain.turns.get(&turn).copied().unwrap_or_default();
        turnOfCall::abi_encode_returns(&TurnReturn {
            candidate,
            position,
            reason,
            setId: 1,
            generation,
            prior,
            seed: B256::ZERO,
            source: Address::ZERO,
        })
    } else if to == VAULT && is::<signerAtEpochCall>(data) {
        let epoch = signerAtEpochCall::abi_decode(data)?.epoch;
        signerAtEpochCall::abi_encode_returns(&chain.history.get(&epoch).copied().unwrap_or_default())
    } else if to == REGISTRY && is::<rotationStateCall>(data) {
        let (release, generation) = chain.rotation;
        rotationStateCall::abi_encode_returns(&rotationStateReturn { enabled: true, release, generation, until: 0 })
    } else if to == SCHEDULE && is::<assignmentHeadOfCall>(data) {
        let call = assignmentHeadOfCall::abi_decode(data)?;
        let (assignment, revisions) = chain
            .assignments
            .get(&(call.turn, call.position))
            .cloned()
            .unwrap_or_else(|| (empty_assignment(), Vec::new()));
        let latest = revisions.last().cloned().unwrap_or_else(no_revision);
        assignmentHeadOfCall::abi_encode_returns(&assignmentHeadOfReturn {
            _0: assignment,
            count: U256::from(revisions.len()),
            latest,
        })
    } else if to == SCHEDULE && is::<revisionOfCall>(data) {
        let call = revisionOfCall::abi_decode(data)?;
        let (assignment, revisions) = chain
            .assignments
            .get(&(call.turn, call.position))
            .cloned()
            .unwrap_or_else(|| (empty_assignment(), Vec::new()));
        let revision = revisions.get(usize::try_from(call.index)?).cloned().unwrap_or_else(no_revision);
        revisionOfCall::abi_encode_returns(&revisionOfReturn { candidate: assignment.candidate, revision })
    } else if to == VAULT && is::<struckEpochCall>(data) {
        struckEpochCall::abi_encode_returns(&chain.struck_epoch)
    } else if to == SCHEDULE && is::<standbyCheckCall>(data) {
        standbyCheckCall::abi_encode_returns(&CHECK)
    } else if to == CHECK && chain.legacy_check {
        bail!("execution reverted")
    } else if to == crate::checkpoints::store::address(AccountId(VAULT.0.0)) && is::<standbyExcludedCall>(data) {
        let call = standbyExcludedCall::abi_decode(data)?;
        standbyExcludedCall::abi_encode_returns(&chain.struck.contains(&call.vouchedUnder))
    } else if to == CHECK && is::<excludedCall>(data) {
        let (root, epochs) = chain.vouches_of(excludedCall::abi_decode(data)?.key);
        excludedCall::abi_encode_returns(&(!root && epochs.iter().all(|epoch| chain.struck.contains(epoch))))
    } else if to == CHECK && is::<vouchesOfCall>(data) {
        let (root, epochs) = chain.vouches_of(vouchesOfCall::abi_decode(data)?.key);
        vouchesOfCall::abi_encode_returns(&vouchesOfReturn { root, epochs })
    } else if to == crate::checkpoints::store::address(AccountId(VAULT.0.0)) && is::<epochStruckCall>(data) {
        epochStruckCall::abi_encode_returns(&chain.struck.contains(&epochStruckCall::abi_decode(data)?.epoch))
    } else if to == crate::checkpoints::store::address(AccountId(VAULT.0.0)) && is::<checkpointEpochAtCall>(data) {
        checkpointEpochAtCall::abi_encode_returns(&chain.checkpoint_epoch)
    } else if let Some(answer) = nameable::answer(chain, to, data) {
        answer?
    } else {
        bail!("the fake chain does not answer this call to {to}")
    })
}

/// The zeros a read past an assignment's last revision answers.
fn no_revision() -> RevisionReturn {
    RevisionReturn { release: B256::ZERO, generation: 0 }
}

/// The release the tests' member runs.
fn release() -> Release {
    Release { launch_digest: LAUNCH, config_sha256: CONFIG }
}

/// The tests' platform: the mock TEE's, at `LAUNCH`.
fn sealer() -> Box<dyn Sealer> {
    Box::new(MockSealer { launch_digest: LAUNCH })
}

/// `CANDIDATE`'s standby keys in `dir` under `CONFIG`, as a start finds them on `chain`.
/// Error cases:
/// - see `StandbyKeys::open_or_generate`
async fn start(dir: &Path, chain: &FakeChain) -> anyhow::Result<StandbyStart> {
    StandbyKeys::open_or_generate(dir, sealer(), CONFIG, chain, &DOMAIN, CANDIDATE).await
}

/// The standby keys a start opened or sealed, failing on a promotion.
fn standby(start: StandbyStart) -> (StandbyKeys, bool) {
    match start {
        StandbyStart::Standby { keys, generated } => (keys, generated),
        StandbyStart::Promoted { keys, .. } => panic!("opened {} as a promotion's key", keys.address()),
    }
}

/// New standby keys of `CANDIDATE`'s sealed in `dir` on a chain that lists nothing.
async fn fresh_in(dir: &Path) -> StandbyKeys {
    standby(start(dir, &FakeChain::new()).await.unwrap()).0
}

/// `account` as a chain address.
fn address(account: AccountId) -> Address {
    Address::from(account.0)
}
