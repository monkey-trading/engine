use std::collections::BTreeSet;

use alloy::primitives::{Address, B256, U256};
use alloy::sol_types::{SolCall, SolValue};
use anyhow::bail;

use super::{Next, next};
use crate::dispute::chain::Reads;
use crate::dispute::contract::{ProofSession, sessionAtCall, sessionCountOfCall, sessionOfCall, verifiedCall};

const PROOFS: Address = Address::repeat_byte(0x11);
const VERIFIER: Address = Address::repeat_byte(0x22);
const GAME: u64 = 7;
const SESSION_TIME: u64 = 3_600;
const STATEMENT: B256 = B256::repeat_byte(0x33);
const OTHER: B256 = B256::repeat_byte(0x44);

/// A game's sessions, oldest first, and the verifier's verdicts, read at `time`; the proofs contract lists each
/// statement's apart.
struct Sessions {
    time: u64,
    /// The sessions read by index so far.
    reads: std::sync::atomic::AtomicU64,
    /// Each session's opening time and statement, its id and its id at the verifier its place from one.
    opened: Vec<(u64, B256)>,
    /// The verifier's sessions it has verified.
    verified: BTreeSet<u64>,
}

impl Sessions {
    /// Sessions of the statement opened at `times`.
    fn of(time: u64, times: &[u64], verified: &[u64]) -> Self {
        let opened = times.iter().map(|&at| (at, STATEMENT)).collect();
        Self { time, reads: Default::default(), opened, verified: verified.iter().copied().collect() }
    }
}

impl Reads for Sessions {
    fn time(&self) -> u64 {
        self.time
    }

    fn number(&self) -> u64 {
        1
    }

    async fn view<C: SolCall + Send>(&self, _: Address, call: C) -> anyhow::Result<C::Return> {
        let data = call.abi_encode();
        let of = |statement: B256| (1..=self.opened.len()).filter(move |&id| self.opened[id - 1].1 == statement);
        let out = match data[..4].try_into()? {
            sessionCountOfCall::SELECTOR => {
                U256::from(of(sessionCountOfCall::abi_decode(&data)?.statement).count()).abi_encode()
            }
            sessionAtCall::SELECTOR => {
                self.reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let call = sessionAtCall::abi_decode(&data)?;
                let id = of(call.statement).nth(call.index.to::<usize>()).expect("an index the count bounds");
                U256::from(id).abi_encode()
            }
            sessionOfCall::SELECTOR => {
                let id = sessionOfCall::abi_decode(&data)?.session.to::<usize>();
                let (opened_at, statement) = self.opened[id - 1];
                ProofSession {
                    game: U256::from(GAME),
                    verifier: VERIFIER,
                    verifierSession: U256::from(id),
                    openedAt: opened_at,
                    statement,
                }
                .abi_encode()
            }
            verifiedCall::SELECTOR => {
                let session = verifiedCall::abi_decode(&data)?.session.to::<u64>();
                self.verified.contains(&session).abi_encode()
            }
            selector => bail!("an unexpected call {selector:?}"),
        };
        Ok(C::abi_decode_returns(&out)?)
    }
}

async fn next_at(sessions: &Sessions, opens: bool) -> Next {
    next(sessions, (PROOFS, SESSION_TIME), (GAME, STATEMENT), opens).await.unwrap().0
}

fn verify(session: u64) -> Next {
    Next::Verify { verifier: VERIFIER, session: U256::from(session) }
}

#[tokio::test]
async fn a_session_opened_beside_the_provers_does_not_draw_its_proof_away() {
    let sessions = Sessions::of(1_000, &[900, 950], &[]);
    assert_eq!(next_at(&sessions, true).await, verify(1), "the oldest session is proven, not the newest");
}

#[tokio::test]
async fn sessions_of_other_statements_opened_before_it_do_not_hide_the_provers() {
    let mut opened: Vec<(u64, B256)> = (0..40).map(|at| (900 + at, OTHER)).collect();
    opened.push((950, STATEMENT));
    opened.extend((0..40).map(|at| (960 + at, OTHER)));
    let sessions = Sessions { time: 1_000, reads: Default::default(), opened, verified: BTreeSet::new() };
    assert_eq!(next_at(&sessions, false).await, verify(41), "found past every other statement's session");
}

#[tokio::test]
async fn the_oldest_live_session_is_found_in_reads_that_grow_with_the_logarithm_of_the_sessions() {
    // A thousand sessions of the statement opened long before, past their time, then a hundred live ones.
    let mut times: Vec<u64> = vec![0; 1_000];
    times.extend((0..100).map(|at| 4_000 + at));
    let sessions = Sessions::of(4_200, &times, &[]);
    assert_eq!(next_at(&sessions, false).await, verify(1_001), "the oldest live session");
    let reads = sessions.reads.load(std::sync::atomic::Ordering::Relaxed);
    assert!(reads <= 11, "{reads} sessions read for 1,100");
}

#[tokio::test]
async fn the_first_live_session_decides_once_verified() {
    let sessions = Sessions::of(1_000, &[900, 950], &[1]);
    assert_eq!(next_at(&sessions, true).await, Next::Decide(U256::from(1)));
}

#[tokio::test]
async fn a_session_past_its_time_is_passed_over() {
    let sessions = Sessions::of(900 + SESSION_TIME, &[900, 950], &[1, 2]);
    assert_eq!(next_at(&sessions, true).await, Next::Decide(U256::from(2)), "the first session's time has passed");
}

/// A verification or decision is due when its own session ends, which an older session's does before a newer's.
#[tokio::test]
async fn a_moves_deadline_is_its_sessions_end() {
    let next = |sessions: Sessions| async move {
        next(&sessions, (PROOFS, SESSION_TIME), (GAME, STATEMENT), true).await.unwrap()
    };
    assert_eq!(next(Sessions::of(1_000, &[900, 950], &[])).await, (verify(1), 900 + SESSION_TIME));
    assert_eq!(next(Sessions::of(1_000, &[950], &[1])).await, (Next::Decide(U256::from(1)), 950 + SESSION_TIME));
}

#[tokio::test]
async fn past_the_proof_window_a_session_opened_inside_it_still_proves_and_none_opens() {
    assert_eq!(next_at(&Sessions::of(1_000, &[900], &[]), false).await, verify(1));
    assert_eq!(next_at(&Sessions::of(1_000, &[900], &[1]), false).await, Next::Decide(U256::from(1)));
    assert_eq!(next_at(&Sessions::of(1_000, &[], &[]), false).await, Next::Wait);
    assert_eq!(next_at(&Sessions::of(1_000, &[], &[]), true).await, Next::Open);
}

/// A session opens by the end of the proof window, which the lists' deadline or the opening of proving sets, and not by
/// any other time.
#[tokio::test]
async fn a_session_opens_by_the_proof_windows_end() {
    use crate::dispute::chain::{Due, Sends, WHENEVER};
    use crate::dispute::claims::LogClaims;
    use crate::dispute::contract::{ChallengeState, GameHead, GameState, stage};
    use crate::dispute::play::{Deployment, Played, Side};

    /// Sends that record the contract and the deadline of each.
    struct Recorded(std::sync::Mutex<Vec<(Address, Due)>>);

    impl Sends for Recorded {
        fn sender(&self) -> Address {
            Address::ZERO
        }

        async fn send(&self, to: Address, _: Vec<u8>, due: Due) -> anyhow::Result<u64> {
            self.0.lock().unwrap().push((to, due));
            Ok(5)
        }

        async fn logs(&self, _: alloy::rpc::types::Filter) -> anyhow::Result<Vec<alloy::rpc::types::Log>> {
            Ok(Vec::new())
        }
    }

    let deployment = Deployment {
        chain_id: 31_337,
        vault: Address::repeat_byte(0x01),
        game: Address::repeat_byte(0x02),
        proofs: PROOFS,
        availability: Address::repeat_byte(0x04),
        move_time: 600,
        proof_window: 3_600,
        session_time: SESSION_TIME,
    };
    let claims = LogClaims::new(std::path::Path::new("/nonexistent"));
    let prover = super::Prover::stand_in(k256::ecdsa::SigningKey::from_slice(&[0x5b; 32]).unwrap());
    let side = Side { deployment, claims: &claims, prover: Some(&prover), publishes: false };
    let challenge = ChallengeState::default();
    // Proving opened at 10,000 whatever the lists' deadline was, so the window ends 3,600 s on. The statement is the one
    // kept for the game, so none is computed.
    let proving = GameState {
        head: GameHead { stage: stage::PROVING, provingFrom: 10_000, due: 1, ..Default::default() },
        ..Default::default()
    };
    // Still at its lists, the window opens at the lists' deadline.
    let lists =
        GameState { head: GameHead { stage: stage::LISTS, due: 20_000, ..Default::default() }, ..Default::default() };
    for (state, ends) in [(proving, 13_600), (lists, 23_600)] {
        prover.kept(GAME, super::binding(&state, &challenge), async { Ok(vec![1]) }).await.unwrap();
        let sends = Recorded(Default::default());
        let played = prover
            .prove(&side, (&Sessions::of(1_000, &[], &[]), &sends), GAME, (&state, &challenge), true)
            .await
            .unwrap();
        assert_eq!(played, Played::Moved("open session", 5));
        assert_eq!(*sends.0.lock().unwrap(), [(PROOFS, ends)], "by the window's end, not at any time");
        assert_ne!(ends, WHENEVER);
    }
}

/// A statement is kept only while everything it binds stands: the same lists with another step bind another statement.
#[test]
fn a_statement_is_computed_again_when_its_step_changes_with_the_lists_alone_unchanged() {
    use crate::dispute::contract::{ChallengeState, GameHead, GameState, GameTail};
    let state = |lo: u64| GameState {
        head: GameHead { lo, commandSeq: 9, defenderListed: true, ..Default::default() },
        tail: GameTail { defenderList: STATEMENT, ..Default::default() },
    };
    let challenge = ChallengeState::default();
    assert_eq!(super::binding(&state(3), &challenge), super::binding(&state(3), &challenge));
    assert_ne!(super::binding(&state(3), &challenge), super::binding(&state(4), &challenge), "another step");
    let released = ChallengeState { release: OTHER, ..Default::default() };
    assert_ne!(super::binding(&state(3), &challenge), super::binding(&state(3), &released), "another release");
}

/// The prover keeps a game's statement only while what it binds stands: the same binding reads the kept statement, and
/// another computes the statement again.
#[tokio::test]
async fn a_kept_statement_is_read_again_only_for_the_binding_it_was_computed_for() {
    let prover = super::Prover::stand_in(k256::ecdsa::SigningKey::from_slice(&[0x5b; 32]).unwrap());
    let (first, second) = (B256::repeat_byte(1), B256::repeat_byte(2));
    assert_eq!(prover.kept(GAME, first, async { Ok(vec![1]) }).await.unwrap(), vec![1]);
    assert_eq!(prover.kept(GAME, first, async { Ok(vec![9]) }).await.unwrap(), vec![1], "kept for its binding");
    assert_eq!(prover.kept(GAME, second, async { Ok(vec![2]) }).await.unwrap(), vec![2], "computed again");
}
