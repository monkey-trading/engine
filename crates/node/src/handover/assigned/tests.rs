//! The assignment read from a scripted block, and the fake assignment reader other tests use.

use super::*;

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

use alloy::primitives::{Bytes, U256};

use crate::handover::discovery::Registered;
use crate::liveness::chain::{rotationStateReturn, setOfCall, setOfReturn};
use crate::standby_key::chain::{
    AssignmentReturn, CandidateReturn, RevisionReturn, TurnReturn, assignmentHeadOfReturn, candidateOfCall,
    heldTurnCall, promotableCall, registryCall, revisionOfCall, revisionOfReturn, scheduleCall, turnAtReturn,
};

pub(crate) const VAULT: Address = Address::repeat_byte(0x7a);
pub(crate) const REGISTRY: Address = Address::repeat_byte(0x6b);
pub(crate) const SCHEDULE: Address = Address::repeat_byte(0x5c);
pub(crate) const LOG_HEADS: Address = Address::repeat_byte(0x4d);
pub(crate) const CHAIN_ID: u64 = 42161;
/// The block's time, in turn 20,800's day, after its boundary.
pub(crate) const TIME: u64 = 20_800 * 86_400 + 81_000 + 600;
const TURN: u64 = 20_800;

/// A block answering exactly the calls a test scripts, each by its calldata, each after `latency`.
#[derive(Default)]
pub(crate) struct Scripted {
    answers: BTreeMap<(Address, Vec<u8>), Vec<u8>>,
    latency: std::time::Duration,
}

impl Scripted {
    /// Answers `call` to `to` with `answer`.
    pub(crate) fn answer<C: SolCall>(&mut self, to: Address, call: C, answer: &C::Return) -> &mut Self {
        self.answers.insert((to, call.abi_encode()), C::abi_encode_returns(answer));
        self
    }

    /// A vault naming the registry, which names the schedule, with a turn naming the operator.
    pub(crate) fn scheduled() -> Self {
        let mut block = Self::default();
        block.answer(VAULT, registryCall {}, &REGISTRY).answer(REGISTRY, scheduleCall {}, &SCHEDULE);
        let rotation = rotationStateReturn { enabled: true, release: B256::ZERO, generation: 9, until: 0 };
        block.answer(REGISTRY, rotationStateCall {}, &rotation);
        block
    }
}

impl StandbyChain for Scripted {
    type Block<'a> = &'a Scripted;

    async fn latest(&self) -> anyhow::Result<&Scripted> {
        Ok(self)
    }

    async fn finalized(&self) -> anyhow::Result<&Scripted> {
        Ok(self)
    }
}

impl AgreedBlock for &Scripted {
    fn time(&self) -> u64 {
        TIME
    }

    fn number(&self) -> u64 {
        1_000
    }

    fn hash(&self) -> B256 {
        B256::repeat_byte(0x0b)
    }

    async fn call(&self, operation: &'static str, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        if !self.latency.is_zero() {
            tokio::time::sleep(self.latency).await;
        }
        let answer = self.answers.get(&(to, data.to_vec()));
        answer.cloned().map(Bytes::from).with_context(|| format!("no answer scripted for {operation}"))
    }
}

/// How a fake custody read loses its quorum, per read it makes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Loss {
    #[default]
    Never,
    /// Each read finds too few providers answering the first time it is made: every other attempt of a read
    /// is lost.
    OnceEach,
    /// Every read finds too few providers answering.
    Always,
    /// Every read finds the providers answering and disagreeing.
    Disagree,
}

/// The loss a test scripts for a fake's reads, and what each read made.
#[derive(Default)]
pub(crate) struct Blips {
    pub loss: Mutex<Loss>,
    lost_last: Mutex<std::collections::BTreeSet<&'static str>>,
    /// Every attempt of every read, those lost included.
    pub attempts: std::sync::atomic::AtomicUsize,
}

impl Blips {
    /// The error `read` fails with this time, if the scripted loss has it fail.
    pub(crate) fn lose(&self, read: &'static str) -> Option<anyhow::Error> {
        self.attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut lost_last = self.lost_last.lock().unwrap();
        let first = !lost_last.remove(read);
        let short = || anyhow::Error::new(crate::custody::TooFewAnswers).context("quorum lost");
        match *self.loss.lock().unwrap() {
            Loss::Never => None,
            Loss::OnceEach => first.then(|| {
                lost_last.insert(read);
                short()
            }),
            Loss::Always => Some(short()),
            Loss::Disagree => Some(anyhow::anyhow!("quorum lost: the providers disagree")),
        }
    }
}

/// Assignments a test sets, read in order: each read takes the next scripted answer, and the last
/// stands; with none scripted, `None`.
#[derive(Default)]
pub(crate) struct FakeAssignments {
    pub script: Mutex<VecDeque<Option<Assigned>>>,
    pub members: Mutex<Vec<Registered>>,
    pub reads: std::sync::atomic::AtomicUsize,
    /// While set, every read fails, as with no quorum.
    pub failing: std::sync::atomic::AtomicBool,
    /// The promotable standby key `standby` reads for any candidate; none until a test sets one.
    pub standby: Mutex<Option<AccountId>>,
    pub blips: Blips,
}

impl FakeAssignments {
    /// Reads answer `assigned` from now on.
    pub(crate) fn set(&self, assigned: Option<Assigned>) {
        *self.script.lock().unwrap() = VecDeque::from([assigned]);
    }

    /// Reads answer each of `answers` in turn, the last standing.
    pub(crate) fn then(&self, answers: impl IntoIterator<Item = Option<Assigned>>) {
        *self.script.lock().unwrap() = answers.into_iter().collect();
    }
}

impl Assignments for FakeAssignments {
    fn assigned(&self) -> BoxFuture<'_, anyhow::Result<Option<Assigned>>> {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let lost = self.blips.lose("assigned");
        let mut script = self.script.lock().unwrap();
        let answer = if script.len() > 1 { script.pop_front().flatten() } else { script.front().copied().flatten() };
        let failing = self.failing.load(std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move {
            match lost {
                Some(lost) => Err(lost),
                None if failing => anyhow::bail!("no quorum"),
                None => Ok(answer),
            }
        })
    }

    fn members<'a>(&'a self, _assigned: &'a Assigned) -> BoxFuture<'a, anyhow::Result<Vec<Registered>>> {
        let members = self.members.lock().unwrap().clone();
        Box::pin(async move { Ok(members) })
    }

    fn standby(&self, _candidate: AccountId) -> BoxFuture<'_, anyhow::Result<Option<AccountId>>> {
        let (standby, lost) = (*self.standby.lock().unwrap(), self.blips.lose("standby"));
        Box::pin(async move { lost.map_or(Ok(standby), Err) })
    }
}

/// A skip of turn `turn` to `candidate` at `position` in `generation`, running `release`, under signer
/// epoch 1.
pub(crate) fn skip(turn: u64, position: u16, candidate: u8, release: [u8; 32], generation: u64) -> Assigned {
    Assigned {
        binding: Binding { epoch: 1, turn, position, generation },
        boundary: engine_core::turns::boundary(turn).unwrap(),
        reason: Reason::Skip,
        set: 1,
        candidate: AccountId([candidate; 20]),
        admin_key: AccountId([candidate + 1; 20]),
        admin_pq_key_id: alloy::primitives::B256::ZERO,
        release,
        head_release: None,
        revised: false,
        standby: None,
    }
}

/// Scripts the turn in effect's assignment at `position`, for `reason`, naming `candidate` with the
/// releases `revisions`, under signer epoch 3, with the epoch's newest head's release, the candidacy registering the
/// ML-DSA-65 key `0xd2…` beside its admin key.
pub(crate) fn script_turn(block: &mut Scripted, (position, reason): (u16, u8), revisions: &[(B256, u64)]) {
    let candidate = Address::repeat_byte(0xc1);
    let named = TurnReturn {
        candidate,
        position,
        reason,
        setId: 2,
        generation: revisions.last().unwrap().1,
        prior: TURN - 1,
        seed: B256::ZERO,
        source: Address::repeat_byte(0xa1),
    };
    block.answer(SCHEDULE, turnAtCall { timestamp: TIME }, &turnAtReturn { turn: TURN, _1: named });
    block.answer(SCHEDULE, promotableCall { candidate }, &Address::repeat_byte(0x5b));
    block.answer(VAULT, signerEpochCall {}, &3);
    let registered = CandidateReturn {
        adminKey: Address::repeat_byte(0xd1),
        adminPqKeyId: B256::repeat_byte(0xd2),
        enclave: Address::ZERO,
        bond: U256::ZERO,
        release: B256::ZERO,
        registration: 0,
        apiHostname: String::new(),
        handoverEndpoint: String::new(),
    };
    block.answer(REGISTRY, candidateOfCall { candidate }, &registered);
    let made = AssignmentReturn {
        candidate,
        adminKey: Address::repeat_byte(0xd1),
        setId: 2,
        reason,
        standbyKey: Address::ZERO,
        signerEpoch: 0,
        headSeq: 0,
        headLink: B256::ZERO,
        checkpointSeq: 0,
        checkpointRoot: B256::ZERO,
        at: TIME - 60,
    };
    let (release, generation) = *revisions.last().unwrap();
    let head = assignmentHeadOfReturn {
        _0: made,
        count: U256::from(revisions.len()),
        latest: RevisionReturn { release, generation },
    };
    block.answer(SCHEDULE, assignmentHeadOfCall { turn: TURN, position }, &head);
    block.answer(LOG_HEADS, headReleaseCall { epoch: 3 }, &B256::repeat_byte(0xee));
}

#[tokio::test]
async fn a_skip_reads_as_its_assignment_with_its_latest_release_and_generation() {
    let mut block = Scripted::scheduled();
    script_turn(&mut block, (4, 1), &[(B256::repeat_byte(1), 7), (B256::repeat_byte(2), 8)]);
    let assigned = read(&&block, CHAIN_ID, VAULT, LOG_HEADS).await.unwrap().expect("a turn names the operator");
    assert_eq!(assigned.binding, Binding { epoch: 3, turn: TURN, position: 4, generation: 8 });
    assert_eq!(assigned.reason, Reason::Skip);
    assert_eq!((assigned.set, assigned.candidate), (2, AccountId([0xc1; 20])));
    assert_eq!(assigned.admin_key, AccountId([0xd1; 20]), "the key the set adopted");
    assert_eq!(assigned.admin_pq_key_id, B256::repeat_byte(0xd2), "the ML-DSA-65 key its candidacy registers");
    assert_eq!(assigned.release, [2; 32], "the latest revision's release");
    assert_eq!(assigned.head_release, Some([0xee; 32]));
    assert_eq!(assigned.boundary, engine_core::turns::boundary(TURN).unwrap());
    assert!(assigned.names([2; 32], 8) && !assigned.names([1; 32], 8) && !assigned.names([2; 32], 7));
    assert_eq!(assigned.standby, Some(AccountId([0x5b; 20])), "the member's promotable standby key");
}

/// A member whose candidate holds no promotable standby key reads as holding none.
#[tokio::test]
async fn a_member_with_no_promotable_standby_key_reads_as_holding_none() {
    let mut block = Scripted::scheduled();
    script_turn(&mut block, (0, 0), &[(B256::repeat_byte(2), 8)]);
    block.answer(SCHEDULE, promotableCall { candidate: Address::repeat_byte(0xc1) }, &Address::ZERO);
    let assigned = read(&&block, CHAIN_ID, VAULT, LOG_HEADS).await.unwrap().expect("a turn names the operator");
    assert_eq!(assigned.standby, None);
}

/// An assignment whose member moved its release over and over has more revisions than an RPC answers in
/// one list; the read takes the count and the latest revision.
#[tokio::test]
async fn an_assignment_with_thousands_of_revisions_reads_through_its_head() {
    let mut block = Scripted::scheduled();
    script_turn(&mut block, (4, 1), &[(B256::repeat_byte(1), 7), (B256::repeat_byte(2), 8)]);
    let made = AssignmentReturn {
        candidate: Address::repeat_byte(0xc1),
        adminKey: Address::repeat_byte(0xd1),
        setId: 2,
        reason: 1,
        standbyKey: Address::ZERO,
        signerEpoch: 0,
        headSeq: 0,
        headLink: B256::ZERO,
        checkpointSeq: 0,
        checkpointRoot: B256::ZERO,
        at: TIME - 60,
    };
    let latest = RevisionReturn { release: B256::repeat_byte(9), generation: 8 };
    let head = assignmentHeadOfReturn { _0: made, count: U256::from(9_900), latest };
    block.answer(SCHEDULE, assignmentHeadOfCall { turn: TURN, position: 4 }, &head);
    let assigned = read(&&block, CHAIN_ID, VAULT, LOG_HEADS).await.unwrap().expect("a turn names the operator");
    assert_eq!((assigned.release, assigned.revised), ([9; 32], true));
}

/// The read's calls that need none of another's answers go together: each call taking 100 ms, a read
/// waits four round trips, not the eight its calls one after another took.
#[tokio::test(start_paused = true)]
async fn an_assignment_reads_in_four_round_trips() {
    let latency = std::time::Duration::from_millis(100);
    let mut block = Scripted { latency, ..Scripted::scheduled() };
    script_turn(&mut block, (4, 1), &[(B256::repeat_byte(2), 8)]);
    let started = tokio::time::Instant::now();
    let assigned = read(&&block, CHAIN_ID, VAULT, LOG_HEADS).await.unwrap().expect("a turn names the operator");
    assert_eq!(started.elapsed(), 4 * latency);
    assert_eq!((assigned.binding.epoch, assigned.head_release), (3, Some([0xee; 32])), "the chain's assignment");
}

#[tokio::test]
async fn reasons_read_as_the_schedule_numbers_them_and_another_is_refused() {
    for (code, reason) in [(0, Reason::Draw), (1, Reason::Skip), (2, Reason::Promotion)] {
        let mut block = Scripted::scheduled();
        script_turn(&mut block, (0, code), &[(B256::repeat_byte(1), 7)]);
        let assigned = read(&&block, CHAIN_ID, VAULT, LOG_HEADS).await.unwrap().unwrap();
        assert_eq!(assigned.reason, reason);
    }
    let mut block = Scripted::scheduled();
    script_turn(&mut block, (0, 3), &[(B256::repeat_byte(1), 7)]);
    let err = read(&&block, CHAIN_ID, VAULT, LOG_HEADS).await.unwrap_err();
    assert!(format!("{err:#}").contains("reason 3"), "{err:#}");
}

#[tokio::test]
async fn no_schedule_no_turn_and_no_turn_naming_the_operator_read_as_none() {
    let mut block = Scripted::default();
    block.answer(VAULT, registryCall {}, &Address::ZERO);
    assert_eq!(read(&&block, CHAIN_ID, VAULT, LOG_HEADS).await.unwrap(), None, "no registry");
    let mut block = Scripted::scheduled();
    script_turn(&mut block, (0, 0), &[(B256::repeat_byte(1), 7)]);
    let ended = rotationStateReturn { enabled: false, release: B256::ZERO, generation: 0, until: 0 };
    block.answer(REGISTRY, rotationStateCall {}, &ended);
    assert_eq!(read(&&block, CHAIN_ID, VAULT, LOG_HEADS).await.unwrap(), None, "an installation ended the turns");
    let mut block = Scripted::scheduled();
    let none = TurnReturn {
        candidate: Address::ZERO,
        position: 0,
        reason: 0,
        setId: 0,
        generation: 0,
        prior: 0,
        seed: B256::ZERO,
        source: Address::ZERO,
    };
    block.answer(SCHEDULE, turnAtCall { timestamp: TIME }, &turnAtReturn { turn: 0, _1: none });
    assert_eq!(read(&&block, CHAIN_ID, VAULT, LOG_HEADS).await.unwrap(), None, "no turn drawn by the block's time");
}

#[tokio::test]
async fn an_epoch_with_no_v2_head_names_no_head_release() {
    let mut block = Scripted::scheduled();
    script_turn(&mut block, (0, 0), &[(B256::repeat_byte(1), 7)]);
    block.answer(LOG_HEADS, headReleaseCall { epoch: 3 }, &B256::ZERO);
    assert_eq!(read(&&block, CHAIN_ID, VAULT, LOG_HEADS).await.unwrap().unwrap().head_release, None);
}

/// Each assignment's member is read through `revisionOf`'s first revision, never a whole revision list,
/// which an assignment whose member moved its release over and over makes too large for an RPC to answer,
/// and the members read are the same.
#[tokio::test]
async fn a_set_reads_each_member_with_its_registration_and_its_assignments_position() {
    let mut block = Scripted::scheduled();
    let (a, b, c) = (Address::repeat_byte(0xa1), Address::repeat_byte(0xb1), Address::repeat_byte(0xc1));
    let set = setOfReturn { epoch: 1, effectiveAt: 0, candidates: vec![a, b, c], weights: vec![U256::from(1); 3] };
    block.answer(SCHEDULE, setOfCall { setId: 2 }, &set);
    // Assignments at positions 1 (c, drawn) and 3 (a, skipped to); none at 0 or 2.
    for position in 0..=3u16 {
        let candidate = match position {
            1 => c,
            3 => a,
            _ => Address::ZERO,
        };
        let revision = RevisionReturn { release: B256::repeat_byte(candidate.0[0]), generation: 7 };
        let call = revisionOfCall { turn: TURN, position, index: U256::ZERO };
        block.answer(SCHEDULE, call, &revisionOfReturn { candidate, revision });
    }
    for (candidate, held, host) in [(a, true, "a.test"), (b, false, "b.test"), (c, true, "c.test")] {
        let registered = CandidateReturn {
            adminKey: Address::ZERO,
            adminPqKeyId: alloy::primitives::B256::ZERO,
            enclave: Address::ZERO,
            bond: U256::ZERO,
            release: B256::repeat_byte(candidate.0[0]),
            registration: 0,
            apiHostname: host.into(),
            handoverEndpoint: format!("{host}:7443"),
        };
        block.answer(REGISTRY, candidateOfCall { candidate }, &registered);
        block.answer(SCHEDULE, heldTurnCall { turn: TURN, candidate }, &held);
    }
    let assigned = Assigned { set: 2, ..skip(TURN, 3, 0xa1, [0; 32], 1) };
    let members = crate::handover::discovery::members(&&block, CHAIN_ID, VAULT, &assigned).await.unwrap();
    assert_eq!(members.len(), 3, "in the set's order");
    assert_eq!(members[0].source.candidate, AccountId([0xa1; 20]));
    assert_eq!(members[0].source.release, [0xa1; 32]);
    assert_eq!(members[0].source.api_hostname, "a.test");
    assert_eq!(members[0].source.handover_endpoint, "a.test:7443");
    assert_eq!(members.iter().map(|member| member.held).collect::<Vec<_>>(), [Some(3), None, Some(1)]);
}

#[test]
fn a_start_takes_the_skip_of_its_turn_naming_its_own_release_and_the_finalised_turn_otherwise() {
    let release = Release { launch_digest: [0x11; 48], config_sha256: [0x22; 32] };
    let finalised = ScheduledTurn {
        turn: TURN,
        boundary: engine_core::turns::boundary(TURN).unwrap(),
        candidate: AccountId([0xb0; 20]),
        admin_key: AccountId([0xb1; 20]),
        admin_pq_key_id: alloy::primitives::B256::ZERO,
        release: [0x66; 32],
        generation: 9,
        set: 2,
        source: None,
    };
    let own = skip(TURN, 3, 0xc1, release.id(), 11);
    let started = skip_naming(Some(finalised.clone()), Some(own), &release).unwrap();
    assert_eq!((started.release, started.generation, started.candidate), (release.id(), 11, AccountId([0xc1; 20])));
    assert_eq!(started.boundary, finalised.boundary);
    let others = [
        ("a skip naming another release", Some(skip(TURN, 3, 0xc1, [0x77; 32], 11))),
        ("a skip of another turn", Some(skip(TURN + 1, 3, 0xc1, release.id(), 11))),
        ("a promotion", Some(Assigned { reason: Reason::Promotion, ..own })),
        ("a draw", Some(Assigned { reason: Reason::Draw, ..own })),
        ("no assignment", None),
    ];
    for (what, latest) in others {
        assert_eq!(skip_naming(Some(finalised.clone()), latest, &release), Some(finalised.clone()), "{what}");
    }
    assert_eq!(skip_naming(None, Some(own), &release), None, "no turn in effect at the start");
}

#[test]
fn a_binding_changes_the_report_data_by_each_of_its_fields() {
    let domain = crate::log::CheckpointDomain { chain_id: CHAIN_ID, vault: engine_core::types::AccountId([0x7a; 20]) };
    let base = [5u8; 64];
    let binding = Binding { epoch: 2, turn: TURN, position: 3, generation: 9 };
    let bound = crate::handover::bound_report_data(domain, &base, &binding);
    assert_ne!(bound, base);
    for other in [
        Binding { epoch: 3, ..binding },
        Binding { turn: TURN + 1, ..binding },
        Binding { position: 4, ..binding },
        Binding { generation: 10, ..binding },
    ] {
        assert_ne!(crate::handover::bound_report_data(domain, &base, &other), bound, "{other:?}");
    }
    assert_ne!(crate::handover::bound_report_data(domain, &[6u8; 64], &binding), bound, "the request it binds");
}

/// A skip's keys are sealed after the record of the skip, naming its turn and their key, and not when the record cannot
/// be written; a draw's keys come with none.
#[tokio::test]
async fn a_skips_keys_are_sealed_after_the_record_of_the_skip() {
    use crate::tee::sealing::MockSealer;
    let dir = crate::test_support::scratch_dir("assigned-skip-record");
    let release = Release { launch_digest: [0x5e; 48], config_sha256: [0xc1; 32] };
    let sealer = MockSealer { launch_digest: release.launch_digest };
    let binding = Binding { epoch: 2, turn: TURN, position: 3, generation: 9 };
    let keys = KeySet::generate().unwrap();
    let key = AccountId(keys.enclave_key().unwrap().address());
    let drawn = Bound { binding: Some(binding), skip: false, assignments: None };
    drawn.seal(&release, (&dir, &sealer), 8, KeySet::generate().unwrap()).await.unwrap();
    assert_eq!(skip_taken::newest(&dir, &release), None, "a draw's keys");
    let skipped = Bound { binding: Some(binding), skip: true, assignments: None };
    // A record that cannot be put in place, a directory where its file goes: no keys are sealed after it.
    let refused = Binding { generation: 10, ..binding };
    std::fs::create_dir_all(dir.join(format!("{}-10.skip.json", hex::encode(release.id())))).unwrap();
    let refusing = Bound { binding: Some(refused), skip: true, assignments: None };
    assert!(refusing.seal(&release, (&dir, &sealer), 10, KeySet::generate().unwrap()).await.is_err());
    assert!(!crate::tee::sealing::file_for(&dir, &release, 10).exists(), "keys sealed without their record");
    skipped.seal(&release, (&dir, &sealer), binding.generation, keys).await.unwrap();
    assert_eq!(skip_taken::newest(&dir, &release), Some(skip_taken::SkipTaken { turn: TURN, key }));
}
