use std::path::PathBuf;

use alloy::primitives::{Address, B256};
use alloy::rpc::types::{Filter, Log};
use alloy::sol_types::{SolCall, SolValue};
use anyhow::bail;
use engine_core::machine::InputCommitment;

use super::{Deployment, Proving, Side, Window, names_input, proof_window, proving};
use crate::dispute::chain::{Due, Reads, Sends, WHENEVER};
use crate::dispute::claims::LogClaims;
use crate::dispute::contract::{ChallengeState, GameClaim, GameHead, GameState, StepStatement, stage};
use crate::log::{self, LogEntry};

const DEPLOYMENT: Deployment = Deployment {
    chain_id: 31_337,
    vault: Address::repeat_byte(0x01),
    game: Address::repeat_byte(0x02),
    proofs: Address::repeat_byte(0x03),
    availability: Address::repeat_byte(0x04),
    move_time: 600,
    proof_window: 3_600,
    session_time: 1_800,
};

#[test]
fn a_side_proves_past_the_proof_window_until_every_session_could_have_decided() {
    let from = 10_000;
    // Proving opened at `provingFrom`, whatever the lists' deadline was.
    let head = GameHead { stage: stage::PROVING, provingFrom: from, due: 1, ..Default::default() };
    let end = proof_window(&DEPLOYMENT, &GameState { head, ..Default::default() });
    assert_eq!(end, from + 3_600, "the window from proving's opening");
    let window = |opens| Proving::Prove(Window { opens, closes_at: from + 3_600 });
    assert_eq!(proving(&DEPLOYMENT, end, from), window(true));
    assert_eq!(proving(&DEPLOYMENT, end, from + 3_599), window(true));
    // A session opened at the window's last second decides until a session's time past the window.
    assert_eq!(proving(&DEPLOYMENT, end, from + 3_600), window(false));
    assert_eq!(proving(&DEPLOYMENT, end, from + 5_399), window(false));
    assert_eq!(proving(&DEPLOYMENT, end, from + 5_400), Proving::Timeout);
    // A game still at its lists opens its proving at the lists' deadline.
    let head = GameHead { stage: stage::LISTS, due: from + 7, provingFrom: 1, ..Default::default() };
    assert_eq!(proof_window(&DEPLOYMENT, &GameState { head, ..Default::default() }), from + 7 + 3_600);
}

#[test]
fn the_games_input_is_the_logs_whatever_stamp_the_defender_opened_with() {
    let own = InputCommitment { root: B256::repeat_byte(1), len: 300, seal: Some(B256::repeat_byte(2)) };
    let mut state = GameState::default();
    (state.tail.inputRoot, state.head.inputLength, state.tail.inputSeal) = (own.root, own.len, B256::repeat_byte(2));
    state.head.stamp = 12_345;
    assert!(names_input(own, &state), "a stamp is no part of I");
    state.head.inputLength = 301;
    assert!(!names_input(own, &state), "another length is another I");
}

/// The newest node reference log, whose last commands run under a version whose steps have witnesses.
fn reference() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/reference/v120.jsonl")
}

/// A chain the statement of a game with no list posted reads nothing of.
struct Unread;

impl Reads for Unread {
    fn time(&self) -> u64 {
        0
    }

    fn number(&self) -> u64 {
        0
    }

    async fn view<C: SolCall + Send>(&self, _: Address, _: C) -> anyhow::Result<C::Return> {
        bail!("the statement reads nothing")
    }
}

impl Sends for Unread {
    fn sender(&self) -> Address {
        Address::ZERO
    }

    async fn send(&self, _: Address, _: Vec<u8>, _: Due) -> anyhow::Result<u64> {
        bail!("the statement sends nothing")
    }

    async fn logs(&self, _: Filter) -> anyhow::Result<Vec<Log>> {
        bail!("the statement reads no list")
    }
}

#[tokio::test]
async fn a_step_from_an_init_naming_another_stamp_is_proven_malformed() {
    let mut commands = 0;
    log::read_file(&reference(), |entry| {
        commands += u64::from(matches!(entry, LogEntry::Command(_)));
        Ok(())
    })
    .unwrap();
    let claims = LogClaims::new(&reference());
    let seq = commands - 1;
    let (mut before, _, disputed) = claims.before(seq).unwrap();
    let stamp = u64::try_from(disputed.entry.sequenced.ts).unwrap();
    // The game's INIT names the defender's stamp, one past the command's.
    let init = engine_core::machine::Continuation::init(
        seq,
        disputed.entry.sequenced.ts + 1,
        disputed.input.commitment(),
        disputed.chunked,
    );
    let agreed = GameClaim { root: B256::from(before.state_root()), second: init.hash() };
    let mut state = GameState::default();
    (state.head.commandSeq, state.head.lo, state.head.stamp) = (seq, 0, stamp + 1);
    state.tail.agreed = agreed.clone();
    let side = Side { deployment: DEPLOYMENT, claims: &claims, prover: None, publishes: false };
    let step = side.step(&Unread, &Unread, 4, &state, &ChallengeState::default()).await.unwrap();
    let statement = StepStatement::abi_decode(&step.statement).unwrap();
    assert!(statement.malformed, "the defender's stamp is not the command's");
    assert_eq!((statement.preRoot, statement.preContinuation), (agreed.root, agreed.second), "from the game's INIT");
    assert_eq!(engine_core::guest::run(&step.input).unwrap().encode(), step.statement, "the guest states it");
    assert_eq!(
        (statement.postRoot, statement.postContinuation, statement.postHalt),
        (B256::ZERO, B256::ZERO, B256::ZERO)
    );
    assert_eq!((statement.firstWeight, statement.secondWeight), (0, 0));
}

/// The challenger takes as its own every defender claim naming another prefix than its log's, so a defender that forks
/// the prefix onto a command it can publish is never disputed at the fork; a claim on the log's prefix is answered
/// with the log's.
#[test]
fn the_challenger_takes_a_forked_defender_claim_as_its_own() {
    use crate::dispute::contract::GameClaim;
    use crate::dispute::play::answer_claims;
    let claim = |root: u8, prefix: u8| GameClaim { root: B256::repeat_byte(root), second: B256::repeat_byte(prefix) };
    let log = vec![claim(1, 1), claim(2, 2), claim(3, 3), claim(4, 4)];
    // The entries' own prefix, over events no replay computes, differs from the last point on.
    let logged = [B256::repeat_byte(1), B256::repeat_byte(2), B256::repeat_byte(3), B256::repeat_byte(8)];
    let theirs = vec![claim(1, 1), claim(9, 2), claim(3, 7), claim(4, 8)];
    let mine = answer_claims((log, &logged), &theirs);
    assert_eq!(mine[..3], [claim(1, 1), claim(2, 2), claim(3, 7)], "a forked prefix taken as the challenger's own");
    assert_eq!(mine[3], claim(4, 4), "the entries' own prefix disputed, not taken");
}

/// A posted list is read as the guest reads it: a key no witness gives is dropped, so an opponent's list naming one
/// leaves the statement computable, and bytes that are no list read as none.
#[test]
fn a_posted_list_is_read_as_the_guest_reads_it() {
    use crate::dispute::play::read_list;
    let posted =
        br#"[{"account":"0x1111111111111111111111111111111111111111"},{"key":{"collection":"unknown","key":"0"}}]"#;
    let read = read_list(posted);
    assert_eq!(read.len(), 1, "the unknown collection's key dropped: {read:?}");
    assert!(read_list(b"not a list").is_empty());
}

/// What the store holds at a challenged checkpoint's seq.
#[derive(Clone, Copy)]
enum Record {
    /// The posting challenged.
    Standing,
    /// Nothing: another dispute struck it.
    Struck,
    /// Another posting of the same state: the next signer's at the same seq and root, under another epoch and time.
    Reposted,
}

/// A challenge of checkpoint 9 with a game still playing, the store's record at its seq, its games by slot, none where
/// none is given, and the calls the side sends, each with its deadline.
struct Struck {
    record: Record,
    games: Vec<crate::dispute::contract::GameHead>,
    sent: std::sync::Mutex<Vec<(Vec<u8>, Due)>>,
}

impl Reads for Struck {
    fn time(&self) -> u64 {
        1_000
    }

    fn number(&self) -> u64 {
        1
    }

    async fn view<C: SolCall + Send>(&self, _: Address, call: C) -> anyhow::Result<C::Return> {
        use crate::checkpoints::store::{StoredCheckpoint, checkpointAtCall};
        use crate::dispute::contract::{GameTail, OPEN, challengeOfCall, gameAtCall};
        let root = B256::repeat_byte(9);
        let out = match call.abi_encode()[..4].try_into()? {
            challengeOfCall::SELECTOR => {
                let (status, seq, epoch, live) = (OPEN, 9, 2, 1);
                ChallengeState { status, seq, epoch, postedAt: 500, openedAt: 900, live, root, ..Default::default() }
                    .abi_encode()
            }
            checkpointAtCall::SELECTOR => {
                // A struck checkpoint reads as never posted: every field zero.
                let (signer, epoch, posted_at, root) = match self.record {
                    Record::Standing => (Address::repeat_byte(0x55), 2, 500, root),
                    Record::Struck => (Address::ZERO, 0, 0, B256::ZERO),
                    Record::Reposted => (Address::repeat_byte(0x66), 3, 600, root),
                };
                let zero = B256::ZERO;
                let (prefix, inputs, points, release) = (zero, zero, zero, zero);
                let (position, stamp, turn, generation) = (0, 0, 0, 0);
                StoredCheckpoint {
                    root,
                    prefix,
                    inputs,
                    sealLink: zero,
                    points,
                    release,
                    signer,
                    epoch,
                    position,
                    stamp,
                    turn,
                    generation,
                    postedAt: posted_at,
                }
                .abi_encode()
            }
            gameAtCall::SELECTOR => {
                let slot = usize::try_from(
                    gameAtCall::abi_decode(&call.abi_encode())?.game % alloy::primitives::U256::from(4),
                )?;
                (self.games.get(slot).cloned().unwrap_or_default(), GameTail::default()).abi_encode_params()
            }
            selector => bail!("an unexpected read {selector:?}"),
        };
        Ok(C::abi_decode_returns(&out)?)
    }
}

impl Sends for Struck {
    fn sender(&self) -> Address {
        Address::repeat_byte(0x99)
    }

    async fn send(&self, _: Address, data: Vec<u8>, due: Due) -> anyhow::Result<u64> {
        self.sent.lock().unwrap().push((data, due));
        Ok(2)
    }

    async fn logs(&self, _: Filter) -> anyhow::Result<Vec<Log>> {
        Ok(Vec::new())
    }
}

/// A challenge whose checkpoint another dispute struck, or the next signer posted again at its seq, is closed at once,
/// its game still playing, so its hold on the seq ends; one whose checkpoint stands waits for its games.
#[tokio::test]
async fn a_challenge_whose_checkpoint_was_struck_is_closed_while_its_games_play() {
    use crate::dispute::contract::closeCall;
    let claims = LogClaims::new(std::path::Path::new("/nonexistent"));
    let side = Side { deployment: DEPLOYMENT, claims: &claims, prover: None, publishes: false };
    let standing = Struck { record: Record::Standing, games: Vec::new(), sent: Default::default() };
    assert_eq!(side.settle(&standing, &standing, 3).await.unwrap(), super::Played::Waiting);
    assert!(standing.sent.lock().unwrap().is_empty(), "nothing sent while the checkpoint stands");
    for record in [Record::Struck, Record::Reposted] {
        let gone = Struck { record, games: Vec::new(), sent: Default::default() };
        assert_eq!(side.settle(&gone, &gone, 3).await.unwrap(), super::Played::Moved("close", 2));
        let sent = gone.sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 1, "one call");
        assert_eq!(closeCall::abi_decode(&sent[0].0).unwrap().id, alloy::primitives::U256::from(3));
        assert_eq!(sent[0].1, WHENEVER, "a close anyone may send at any time");
    }
}

/// A game its party abandoned holds its challenge open no longer: a side no party to it times it out once its move is
/// past due, and leaves one not yet due and its own alone, and resumes one suspended for a publication.
#[tokio::test]
async fn a_side_times_out_a_game_its_party_abandoned_while_the_challenge_plays() {
    use crate::dispute::contract::{GameHead, resumeCall, stage, timeoutCall};
    use alloy::primitives::U256;
    let claims = LogClaims::new(std::path::Path::new("/nonexistent"));
    let side = Side { deployment: DEPLOYMENT, claims: &claims, prover: None, publishes: false };
    let playing = |defender: u8, due: u64| GameHead {
        defender: Address::repeat_byte(defender),
        stage: stage::COMMANDS,
        due,
        ..Default::default()
    };
    // The side's own game and a stranger's not yet due, then a stranger's past due.
    let games = vec![playing(0x99, 10), playing(0x77, 2_000), playing(0x88, 999)];
    let abandoned = Struck { record: Record::Standing, games, sent: Default::default() };
    assert_eq!(side.settle(&abandoned, &abandoned, 3).await.unwrap(), super::Played::Moved("timeout", 2));
    let sent = abandoned.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "one call");
    assert_eq!(timeoutCall::abi_decode(&sent[0].0).unwrap().game, U256::from(14), "the abandoned game timed out");
    assert_eq!(sent[0].1, WHENEVER, "a timeout anyone may send at any time");
    // A stranger's game suspended for a publication is resumed, which plays it on or ends it.
    let games = vec![playing(0x99, 10), GameHead { suspended: true, ..playing(0x77, 2_000) }];
    let suspended = Struck { record: Record::Standing, games, sent: Default::default() };
    assert_eq!(side.settle(&suspended, &suspended, 3).await.unwrap(), super::Played::Moved("resume", 2));
    let sent = suspended.sent.lock().unwrap().clone();
    assert_eq!(resumeCall::abi_decode(&sent[0].0).unwrap().game, U256::from(13), "the suspended game resumed");
    assert_eq!(sent[0].1, 1_000, "due at once, as the game's clock already runs");
}

/// A move only this side may make goes by the deadline of the game's state, which the move reads itself.
#[tokio::test]
async fn a_sides_own_move_carries_its_games_deadline() {
    use crate::dispute::contract::listCall;
    let claims = LogClaims::new(std::path::Path::new("/nonexistent"));
    let side = Side { deployment: DEPLOYMENT, claims: &claims, prover: None, publishes: false };
    let fake = Struck { record: Record::Standing, games: Vec::new(), sent: Default::default() };
    let call = listCall { game: alloy::primitives::U256::from(4), entries: Default::default() };
    let state = GameState { head: GameHead { due: 1_234, ..Default::default() }, ..Default::default() };
    assert_eq!(side.own(&fake, &state, "list", call).await.unwrap(), super::Played::Moved("list", 2));
    assert_eq!(fake.sent.lock().unwrap()[0].1, 1_234);
}

/// A request for the disputed command's publication sets `maxDeposit` to the availability bond that `reads` returns,
/// and not to the replay bond. The bond is read from the escrow that the game identifies. The game then rejects the
/// request when the bond rises before the request lands.
#[tokio::test]
async fn a_request_sends_the_availability_bond_read_as_its_maximum_deposit() {
    use crate::dispute::contract::requestCall;
    use crate::dispute::fake::BondChain;
    use alloy::primitives::U256;
    let claims = LogClaims::new(std::path::Path::new("/nonexistent"));
    let side = Side { deployment: DEPLOYMENT, claims: &claims, prover: None, publishes: false };
    let (game, escrow) = (DEPLOYMENT.game, Address::repeat_byte(0xe5));
    let availability = U256::from(5_000_000_000u64);
    let chain = BondChain::new(game, escrow, [availability, U256::from(1), U256::from(25_000_000_000u64)]);
    let state = GameState { head: GameHead { due: 1_234, ..Default::default() }, ..Default::default() };
    assert_eq!(side.request(&chain, &chain, 13, &state).await.unwrap(), super::Played::Moved("request", 2));
    let sent = chain.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "one call");
    assert_eq!((sent[0].0, sent[0].2), (game, 1_234), "to the game, by the move's deadline");
    let call = requestCall::abi_decode(&sent[0].1).unwrap();
    assert_eq!(call.game, U256::from(13));
    assert_eq!(call.maxDeposit, availability, "the request's maximum is the availability bond read");
    let read = [(game, "escrow()"), (escrow, "bondOf(uint8)")];
    assert_eq!(*chain.read.lock().unwrap(), read, "it reads the game's escrow, then its bond");
}
