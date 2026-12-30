use std::sync::{Arc, Mutex};

use alloy::primitives::{Address, B256, Bytes, U256};
use alloy::rpc::types::{Filter, Log};
use alloy::sol_types::{SolCall, SolValue};
use anyhow::bail;
use futures_util::future::BoxFuture;

use super::*;
use crate::dispute::chain::Due;
use crate::dispute::contract::sp1::{
    advanceCall, basefoldStageCall, gkrStageCall, headerStageCall, jaggedStageCall, reachedCall, sessionsCall,
    stepCall, zerocheckStageCall,
};
use crate::dispute::contract::{ProofSession, sessionAtCall, sessionCountOfCall, sessionOfCall};
use crate::dispute::prove::parts::Proof;
use crate::dispute::prove::queue::{Backend, Limit};

const PROOFS: Address = Address::repeat_byte(0x11);
const VERIFIER: Address = Address::repeat_byte(0x22);
const PROGRAMS: Address = Address::repeat_byte(0x33);
const STAGE: Address = Address::repeat_byte(0x44);
const PROGRAM: B256 = B256::repeat_byte(0x9a);
const RELEASE: B256 = B256::repeat_byte(0x77);
const GAME: u64 = 9;
const NOW: u64 = 10_000;

/// The chain a proof plays on. It holds the program that the release records. The game has at most one session of the
/// statement. When it has one, that session opened at `opened`, and `verified` says whether it has verified. The chain
/// records each transaction sent with the time the transaction must land by. Each stage's `step` advances a run by one
/// phase.
struct Chain {
    recorded: B256,
    opened: Option<u64>,
    verified: bool,
    sent: Mutex<Vec<(&'static str, Due)>>,
}

impl Chain {
    fn new(opened: Option<u64>, verified: bool) -> Self {
        Self { recorded: PROGRAM, opened, verified, sent: Mutex::new(Vec::new()) }
    }

    fn sent(&self) -> Vec<&'static str> {
        self.sent.lock().unwrap().iter().map(|(what, _)| *what).collect()
    }

    /// Returns the time that each transaction sent must land by.
    fn dues(&self) -> Vec<Due> {
        self.sent.lock().unwrap().iter().map(|(_, due)| *due).collect()
    }
}

impl Reads for Chain {
    fn time(&self) -> u64 {
        NOW
    }

    fn number(&self) -> u64 {
        1
    }

    async fn view<C: SolCall + Send>(&self, _: Address, call: C) -> anyhow::Result<C::Return> {
        let data = call.abi_encode();
        let out = match data[..4].try_into()? {
            programsCall::SELECTOR => PROGRAMS.abi_encode(),
            programOfCall::SELECTOR => self.recorded.abi_encode(),
            sessionCountOfCall::SELECTOR => U256::from(u8::from(self.opened.is_some())).abi_encode(),
            sessionAtCall::SELECTOR => U256::from(1).abi_encode(),
            sessionOfCall::SELECTOR => ProofSession {
                game: U256::from(GAME),
                verifier: VERIFIER,
                verifierSession: U256::from(5),
                openedAt: self.opened.expect("an opened session is read"),
                statement: B256::ZERO,
            }
            .abi_encode(),
            sessionsCall::SELECTOR => (PROOFS, PROGRAM, B256::ZERO, self.verified).abi_encode_params(),
            headerStageCall::SELECTOR
            | gkrStageCall::SELECTOR
            | zerocheckStageCall::SELECTOR
            | jaggedStageCall::SELECTOR
            | basefoldStageCall::SELECTOR => STAGE.abi_encode(),
            stepCall::SELECTOR => {
                let call = stepCall::abi_decode(&data)?;
                let phase = call.state.first().map_or(0, |&phase| phase) + 1;
                (U256::from(phase), Bytes::from(vec![phase])).abi_encode_params()
            }
            reachedCall::SELECTOR => false.abi_encode(),
            selector => bail!("an unexpected call {selector:?}"),
        };
        Ok(C::abi_decode_returns(&out)?)
    }
}

impl Sends for Chain {
    fn sender(&self) -> Address {
        Address::repeat_byte(0x55)
    }

    async fn send(&self, _: Address, data: Vec<u8>, due: Due) -> anyhow::Result<u64> {
        let what = match data[..4].try_into()? {
            openSessionCall::SELECTOR => "open session",
            decideCall::SELECTOR => "decide",
            advanceCall::SELECTOR => "advance",
            selector => bail!("an unexpected transaction {selector:?}"),
        };
        self.sent.lock().unwrap().push((what, due));
        Ok(3)
    }

    async fn logs(&self, _: Filter) -> anyhow::Result<Vec<Log>> {
        bail!("the proof reads no log")
    }
}

/// A backend holding the guest of `PROGRAM` and one other, whose proofs finish at once, fail with `fails`, or never
/// finish when `holds`.
struct Instant {
    fails: Option<&'static str>,
    holds: bool,
}

impl Backend for Instant {
    fn programs(&self) -> BoxFuture<'_, anyhow::Result<Vec<B256>>> {
        Box::pin(async { Ok(vec![B256::repeat_byte(0x02), PROGRAM]) })
    }

    fn prove(&self, step: Arc<Step>, program: B256, _: Limit) -> BoxFuture<'static, anyhow::Result<Proof>> {
        assert_eq!(program, PROGRAM, "the guest of the release's recorded program");
        let (fails, holds) = (self.fails, self.holds);
        Box::pin(async move {
            if holds {
                std::future::pending::<()>().await;
            }
            if let Some(why) = fails {
                bail!("{why}");
            }
            let transcript = (0..5).map(|part| vec![part]).collect();
            Ok(Proof { statement: step.statement.clone(), transcript, queries: vec![(vec![0], vec![1])] })
        })
    }
}

const DEPLOYMENT: Deployment = Deployment {
    chain_id: 31_337,
    vault: Address::repeat_byte(0x01),
    game: Address::repeat_byte(0x02),
    proofs: PROOFS,
    availability: Address::repeat_byte(0x04),
    move_time: 1_800,
    proof_window: 21_600,
    session_time: 3_600,
};

/// Returns the proof window that closes at `closes_at`. A session may open in it while `NOW` is before `closes_at`.
fn window(closes_at: u64) -> Window {
    Window { opens: NOW < closes_at, closes_at }
}

/// Plays the proof's next move on `chain` with a queue over `backend`, twice when `settle` is set, so a proof made in
/// its own task is ready for the second.
async fn play(chain: &Chain, backend: Instant, window: Window, settle: bool) -> anyhow::Result<Played> {
    let queue = Arc::new(Queue::new(Arc::new(backend), 1));
    let step = Arc::new(Step { input: vec![1], statement: vec![0x11; 576] });
    let proving = Proving { queue: &queue, deployment: DEPLOYMENT, game: GAME, step: &step };
    let played = proving.next_move((chain, chain), RELEASE, window).await;
    if !settle {
        return played;
    }
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    proving.next_move((chain, chain), RELEASE, window).await
}

/// A session opens only once the proof is made. The first poll waits for the proof, and the next opens the session.
/// The opening must land by the end of the proof window.
#[tokio::test]
async fn a_session_opens_once_the_proof_is_made() {
    let chain = Chain::new(None, false);
    let queue = Arc::new(Queue::new(Arc::new(Instant { fails: None, holds: false }), 1));
    let step = Arc::new(Step { input: vec![1], statement: vec![0x11; 576] });
    let proving = Proving { queue: &queue, deployment: DEPLOYMENT, game: GAME, step: &step };
    assert_eq!(proving.next_move((&chain, &chain), RELEASE, window(NOW + 20_000)).await.unwrap(), Played::Waiting);
    assert!(chain.sent().is_empty(), "no session before the proof");
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    let played = proving.next_move((&chain, &chain), RELEASE, window(NOW + 20_000)).await.unwrap();
    assert_eq!((played, chain.sent()), (Played::Moved("open session", 3), vec!["open session"]));
    assert_eq!(chain.dues(), [NOW + 20_000], "by the proof window's end");
}

/// A live session is fed the proof's first missing part, and a verified one decides the game. The feed's transaction
/// and the decision must each land by the end of the session's time.
#[tokio::test]
async fn a_live_session_is_fed_and_a_verified_one_decides() {
    let feeding = Chain::new(Some(NOW - 60), false);
    let played = play(&feeding, Instant { fails: None, holds: false }, window(NOW + 20_000), true).await.unwrap();
    assert_eq!((played, feeding.sent()), (Played::Moved("advance", 3), vec!["advance"]));
    let verified = Chain::new(Some(NOW - 60), true);
    let played = play(&verified, Instant { fails: None, holds: false }, window(NOW + 20_000), false).await.unwrap();
    assert_eq!((played, verified.sent()), (Played::Moved("decide", 3), vec!["decide"]));
    let ends = NOW - 60 + DEPLOYMENT.session_time;
    assert_eq!((feeding.dues(), verified.dues()), (vec![ends], vec![ends]), "by the session's end");
}

/// Once the side has started feeding a session, it keeps feeding it while the session is live, though less than a
/// quarter of the session's time is left. A side that has not started feeding it opens a new session instead.
#[tokio::test]
async fn a_session_the_side_started_feeding_is_fed_past_a_quarter_of_its_time() {
    let queue = Arc::new(Queue::new(Arc::new(Instant { fails: None, holds: false }), 1));
    let step = Arc::new(Step { input: vec![1], statement: vec![0x11; 576] });
    let proving = Proving { queue: &queue, deployment: DEPLOYMENT, game: GAME, step: &step };
    let open = window(NOW + 20_000);
    let fresh = Chain::new(Some(NOW - 60), false);
    assert_eq!(proving.next_move((&fresh, &fresh), RELEASE, open).await.unwrap(), Played::Waiting, "the proof starts");
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(proving.next_move((&fresh, &fresh), RELEASE, open).await.unwrap(), Played::Moved("advance", 3));
    let late = Chain::new(Some(NOW - DEPLOYMENT.session_time + 100), false);
    let kept = proving.next_move((&late, &late), RELEASE, open).await.unwrap();
    assert_eq!(kept, Played::Moved("advance", 3), "the session it feeds, with 100 s left");
    let other = play(&late, Instant { fails: None, holds: false }, open, true).await.unwrap();
    assert_eq!(other, Played::Moved("open session", 3), "a side that never fed it opens a new session");
}

/// A release that records another program than the prover's guest makes no proof verifiable: it is reported at once.
#[tokio::test]
async fn a_release_recording_another_program_is_reported() {
    let chain = Chain { recorded: B256::repeat_byte(0x01), ..Chain::new(None, false) };
    let played = play(&chain, Instant { fails: None, holds: false }, window(NOW + 20_000), false).await.unwrap();
    assert!(matches!(played, Played::Unproved(why) if why.contains("records the guest program")));
}

/// Plays the proof's next move on `chain` in the proof window `asked`. Another statement's proof, which never
/// finishes, takes the queue's one place first, so the proof still waits for the prover.
async fn play_waiting(chain: &Chain, asked: Window) -> anyhow::Result<Played> {
    let queue = Arc::new(Queue::new(Arc::new(Instant { fails: None, holds: true }), 1));
    let other = Arc::new(Step { input: vec![2], statement: vec![0x22; 576] });
    let busy = Proving { queue: &queue, deployment: DEPLOYMENT, game: GAME + 1, step: &other };
    assert_eq!(busy.next_move((chain, chain), RELEASE, window(NOW + 20_000)).await?, Played::Waiting);
    let step = Arc::new(Step { input: vec![1], statement: vec![0x11; 576] });
    let proving = Proving { queue: &queue, deployment: DEPLOYMENT, game: GAME, step: &step };
    proving.next_move((chain, chain), RELEASE, asked).await
}

/// A proof still waiting for the prover with less than a quarter of the window left is reported, and one with exactly
/// a quarter left is not. A window closed with no live session is reported too. A proof being made is not reported,
/// however little of the window is left. A failed proof is an error.
#[tokio::test]
async fn a_proof_that_cannot_finish_in_time_is_reported() {
    let chain = Chain::new(None, false);
    let late = window(NOW + DEPLOYMENT.proof_window / 4 - 1);
    let played = play_waiting(&chain, late).await.unwrap();
    assert!(matches!(played, Played::Unproved(why) if why.contains("window closes in")), "less than a quarter left");
    let quarter = window(NOW + DEPLOYMENT.proof_window / 4);
    assert_eq!(play_waiting(&chain, quarter).await.unwrap(), Played::Waiting, "exactly a quarter left");
    let held = play(&chain, Instant { fails: None, holds: true }, late, true).await.unwrap();
    assert_eq!(held, Played::Waiting, "a proof being made waits, as one within the budget can take most of the window");
    let first = play(&chain, Instant { fails: None, holds: true }, late, false).await.unwrap();
    assert_eq!(first, Played::Waiting, "a proof that the first ask starts is being made, so it waits");
    let closed = play(&chain, Instant { fails: None, holds: false }, window(NOW), false).await.unwrap();
    assert!(matches!(closed, Played::Unproved(why) if why.contains("closed")), "no session and none may open");
    let failed = play(&chain, Instant { fails: Some("out of memory"), holds: false }, window(NOW + 20_000), true).await;
    assert!(failed.unwrap_err().to_string().contains("out of memory"));
}
