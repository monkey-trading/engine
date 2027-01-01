use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use alloy::primitives::{Address, B256, Bytes, U256, keccak256};
use alloy::rpc::types::{Filter, Log};
use alloy::sol_types::{SolCall, SolValue};
use anyhow::bail;

use super::*;
use crate::dispute::chain::Refusal;
use crate::dispute::contract::sp1::sessionsCall;

const VERIFIER: Address = Address::repeat_byte(0x22);
const PROGRAM: B256 = B256::repeat_byte(0x9a);
const SESSION: u64 = 3;

/// A stand-in for `Sp1StepVerifier` and its stages. A stage's step appends the part to the state and moves to the phase
/// `PHASES` gives the part. The verifier records the states each session reached and the queries it checked, and
/// rejects a part from a state its session has not reached, as the contract does.
struct Verifier {
    /// Each stage's address, by phase.
    stages: [Address; 5],
    reached: Mutex<BTreeSet<(u64, B256)>>,
    checked: Mutex<BTreeMap<(u64, B256), U256>>,
    /// The transactions sent, by kind.
    sent: Mutex<Vec<&'static str>>,
    /// The time that each transaction sent must land by.
    dues: Mutex<Vec<Due>>,
    /// The part a stage rejects, if any.
    rejects: Option<Vec<u8>>,
}

/// The fixture-shaped transcript the tests feed: the header, two GKR parts, the zerocheck, the jagged and the dense
/// commitment's parts, each with the phase its stage moves to.
const PHASES: [(&[u8], u64); 6] =
    [(b"header", 1), (b"gkr-0", 1), (b"gkr-1", 2), (b"zero", 3), (b"jagged", 4), (b"fold", 5)];

impl Verifier {
    fn new() -> Self {
        Self {
            stages: [0x31, 0x32, 0x33, 0x34, 0x35].map(Address::repeat_byte),
            reached: Mutex::new(BTreeSet::from([(SESSION, genesis())])),
            checked: Mutex::new(BTreeMap::new()),
            sent: Mutex::new(Vec::new()),
            dues: Mutex::new(Vec::new()),
            rejects: None,
        }
    }

    /// Returns the next phase and state of the stage at `stage`, from `state` by `part`.
    fn step(&self, stage: Address, state: &Bytes, part: &[u8]) -> anyhow::Result<(U256, Bytes)> {
        let phase = self.stages.iter().position(|&at| at == stage).expect("a stage's address");
        if self.rejects.as_deref() == Some(part) {
            bail!("execution reverted: the stage rejects the part");
        }
        let (_, next) = PHASES.iter().find(|(named, _)| *named == part).expect("a known part");
        assert!(usize::try_from(*next).unwrap() >= phase, "a part comes in its phase");
        Ok((U256::from(*next), [state.as_ref(), part].concat().into()))
    }
}

/// Returns the hash of the genesis state, `keccak256(abi.encode(0, bytes("")))`. The encoding holds the phase's word,
/// the bytes' offset and their length of zero.
fn genesis() -> B256 {
    let mut encoded = [0u8; 96];
    encoded[63] = 0x40;
    keccak256(encoded)
}

impl Reads for Verifier {
    fn time(&self) -> u64 {
        1_000
    }

    fn number(&self) -> u64 {
        1
    }

    async fn view<C: SolCall + Send>(&self, to: Address, call: C) -> anyhow::Result<C::Return> {
        let data = call.abi_encode();
        let out = match data[..4].try_into()? {
            headerStageCall::SELECTOR => self.stages[0].abi_encode(),
            gkrStageCall::SELECTOR => self.stages[1].abi_encode(),
            zerocheckStageCall::SELECTOR => self.stages[2].abi_encode(),
            jaggedStageCall::SELECTOR => self.stages[3].abi_encode(),
            basefoldStageCall::SELECTOR => self.stages[4].abi_encode(),
            stepCall::SELECTOR => {
                let call = stepCall::abi_decode(&data)?;
                assert_eq!(call.program, PROGRAM, "the session's program");
                self.step(to, &call.state, &call.part)?.abi_encode_params()
            }
            reachedCall::SELECTOR => {
                let call = reachedCall::abi_decode(&data)?;
                self.reached.lock().unwrap().contains(&(call.session.to(), call.state)).abi_encode()
            }
            queriesCheckedCall::SELECTOR => {
                let call = queriesCheckedCall::abi_decode(&data)?;
                let checked = self.checked.lock().unwrap();
                checked.get(&(call.session.to(), call.state)).copied().unwrap_or_default().abi_encode()
            }
            sessionsCall::SELECTOR => bail!("the feed reads no session record"),
            selector => bail!("an unexpected call {selector:?}"),
        };
        Ok(C::abi_decode_returns(&out)?)
    }
}

impl Sends for Verifier {
    fn sender(&self) -> Address {
        Address::repeat_byte(0x55)
    }

    async fn send(&self, to: Address, data: Vec<u8>, due: Due) -> anyhow::Result<u64> {
        assert_eq!(to, VERIFIER);
        self.dues.lock().unwrap().push(due);
        match data[..4].try_into()? {
            advanceCall::SELECTOR => {
                let call = advanceCall::abi_decode(&data)?;
                let session = call.session.to::<u64>();
                let from = hash(&(call.phase, call.state.clone()));
                if !self.reached.lock().unwrap().contains(&(session, from)) {
                    return Err(Refusal("execution reverted: StateNotReached".to_owned()).into());
                }
                let stage = self.stages[call.phase.to::<usize>()];
                let next = self.step(stage, &call.state, &call.part).map_err(|e| Refusal(e.to_string()))?;
                self.reached.lock().unwrap().insert((session, hash(&next)));
                self.sent.lock().unwrap().push("advance");
            }
            queryCall::SELECTOR => {
                let call = queryCall::abi_decode(&data)?;
                let (session, key) = (call.session.to::<u64>(), hash(&(U256::from(QUERIES), call.state)));
                if !self.reached.lock().unwrap().contains(&(session, key)) {
                    return Err(Refusal("execution reverted: StateNotReached".to_owned()).into());
                }
                let mut checked = self.checked.lock().unwrap();
                let bits = checked.entry((session, key)).or_default();
                for position in call.positions {
                    *bits |= U256::from(1) << position.to::<usize>();
                }
                self.sent.lock().unwrap().push("query");
            }
            selector => bail!("an unexpected transaction {selector:?}"),
        }
        Ok(7)
    }

    async fn logs(&self, _: Filter) -> anyhow::Result<Vec<Log>> {
        bail!("the feed reads no log")
    }
}

/// Returns a proof of the fixture's shape, with six transcript parts and three query groups over six queries.
fn proof() -> Proof {
    Proof {
        statement: vec![0x11; 576],
        transcript: PHASES.iter().map(|(part, _)| part.to_vec()).collect(),
        queries: vec![(vec![0, 1], vec![1]), (vec![2, 3], vec![2]), (vec![4, 5], vec![3])],
    }
}

/// The end of the session's time that the tests' feeds must land by. The value differs from `WHENEVER`, so a feed that
/// drops its deadline fails the test.
const SESSION_ENDS: Due = 12_345;

/// Feeds `proof` to the verifier until the feed has nothing left to send, returning the moves it made.
async fn feed_all(verifier: &Verifier, proof: &Proof) -> Vec<Played> {
    let run = Run::compute(verifier, VERIFIER, PROGRAM, proof).await.unwrap();
    let mut moves = Vec::new();
    loop {
        match run.feed((verifier, verifier), (VERIFIER, U256::from(SESSION), SESSION_ENDS), proof).await.unwrap() {
            Played::Waiting => return moves,
            played => moves.push(played),
        }
        assert!(moves.len() <= 20, "the feed ends");
    }
}

/// The run's states start at the verifier's genesis and end in the query phase, each the stage's step from the one
/// before, and the genesis's hash is the one the contract records for every new session.
#[tokio::test]
async fn a_run_steps_through_each_stage_to_the_query_phase() {
    let verifier = Verifier::new();
    let run = Run::compute(&verifier, VERIFIER, PROGRAM, &proof()).await.unwrap();
    assert_eq!(run.states.len(), 7);
    assert_eq!(hash(&run.states[0]), genesis(), "the contract's genesis");
    assert_eq!(run.states[6], (U256::from(QUERIES), Bytes::from(b"headergkr-0gkr-1zerojaggedfold".to_vec())));
}

/// A session is fed each transcript part in order, then each query group, one transaction a call, and verifies every
/// query once; a second feed, as after a restart, sends nothing more. Every part and every query group must land by the
/// end of the session's time.
#[tokio::test]
async fn a_session_is_fed_each_part_then_each_query_group_once() {
    let verifier = Verifier::new();
    let moves = feed_all(&verifier, &proof()).await;
    assert_eq!(moves.len(), 9, "six parts and three query groups: {moves:?}");
    let sent = verifier.sent.lock().unwrap().clone();
    assert_eq!(sent, [["advance"; 6].as_slice(), &["query"; 3]].concat());
    assert_eq!(*verifier.dues.lock().unwrap(), [SESSION_ENDS; 9], "each by the session's end");
    let checked = verifier.checked.lock().unwrap().values().copied().collect::<Vec<_>>();
    assert_eq!(checked, [U256::from(0b11_1111)], "every query of the one run");
    assert!(feed_all(&verifier, &proof()).await.is_empty(), "nothing is sent twice");
}

/// A session another transaction already advanced, and whose first query group another checked, is fed only what it
/// lacks.
#[tokio::test]
async fn a_session_part_fed_by_another_sends_only_what_it_lacks() {
    let verifier = Verifier::new();
    let run = Run::compute(&verifier, VERIFIER, PROGRAM, &proof()).await.unwrap();
    for state in &run.states[1..] {
        verifier.reached.lock().unwrap().insert((SESSION, hash(state)));
    }
    let key = (SESSION, hash(run.states.last().unwrap()));
    verifier.checked.lock().unwrap().insert(key, U256::from(0b11));
    let moves = feed_all(&verifier, &proof()).await;
    assert_eq!(moves, [Played::Moved("query", 7), Played::Moved("query", 7)]);
}

/// A part a stage rejects is an error, as the proof does not verify: no transaction is sent.
#[tokio::test]
async fn a_part_a_stage_rejects_fails_the_run_before_any_transaction() {
    let verifier = Verifier { rejects: Some(b"zero".to_vec()), ..Verifier::new() };
    let error = Run::compute(&verifier, VERIFIER, PROGRAM, &proof()).await.unwrap_err();
    assert!(format!("{error:#}").contains("rejects part 3"), "{error:#}");
    assert!(verifier.sent.lock().unwrap().is_empty());
}

/// A transcript that does not end in the query phase is no run.
#[tokio::test]
async fn a_transcript_that_stops_short_of_the_queries_is_rejected() {
    let mut short = proof();
    short.transcript.pop();
    let error = Run::compute(&Verifier::new(), VERIFIER, PROGRAM, &short).await.unwrap_err();
    assert!(error.to_string().contains("not the query phase"), "{error:#}");
}
