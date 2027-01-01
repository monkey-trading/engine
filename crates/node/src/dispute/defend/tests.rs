use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use alloy::primitives::{Address, B256, Bytes, U256};
use alloy::sol_types::{SolCall, SolValue};
use anyhow::bail;

use super::{Defender, reserved_digest, take_over_digest};
use crate::checkpoints::store::checkpointAtCall;
use crate::dispute::alerts::LOST_REACH;
use crate::dispute::claims::LogClaims;
use crate::dispute::contract::{
    ChallengeState, GameHead, GameTail, OPEN, challengeCountCall, challengeOfCall, checkpointSignerCall, gameAtCall,
    reservedDigestCall, signerAtEpochCall, signerEpochCall, stage, takeOverDigestCall, takenOverAtCall,
};
use crate::dispute::play::Deployment;
use crate::standby_key::chain::{AgreedBlock, StandbyChain};
use crate::tee::EnclaveKey;

/// The key slot a defender reads, which a test empties as a run's end does.
type KeySlot = tokio::sync::watch::Sender<Option<Arc<EnclaveKey>>>;

const GAME: Address = Address::repeat_byte(0x0a);
const RELAYER: Address = Address::repeat_byte(0x0b);
const MOVE_TIME: u64 = 600;
const DEPLOYMENT: Deployment = Deployment {
    chain_id: 31_337,
    vault: Address::repeat_byte(0x01),
    game: GAME,
    proofs: Address::repeat_byte(0x02),
    availability: Address::repeat_byte(0x03),
    move_time: MOVE_TIME,
    proof_window: 3_600,
    session_time: 3_600,
};

/// The game as the defender reads it: one open challenge, the signer of its epoch, its reserved slot, the latest
/// block's number and time, the challenges the final block holds, and the reads to fail next.
struct Game {
    signer: Address,
    /// The challenge's status, and at the final block when that differs.
    status: u8,
    final_status: Option<u8>,
    head: GameHead,
    number: u64,
    time: u64,
    final_count: u64,
    /// How many of the next challenge reads fail.
    failing_reads: u32,
    /// The reserved digest the game gives, when not the one its terms give.
    digest: Option<B256>,
    /// How many challenges the latest block holds, every one the challenge above; the reserved game of the first is
    /// `head`, and of each other the one `heads` holds, or none.
    count: u64,
    heads: std::collections::BTreeMap<u64, GameHead>,
    /// A game whose reads by a play wait until notified.
    slow: Option<(u64, Arc<tokio::sync::Notify>)>,
    /// The vault's signer epoch in force and its signer, the challenge's epoch 2 and its signer unless a promotion
    /// moved them on.
    current: (u64, Address),
    /// Whether another dispute struck the challenged checkpoint, which the store then reads as never posted.
    struck: bool,
    /// When each challenge opened, by id, where not at 1,000.
    opened: std::collections::BTreeMap<u64, u64>,
    /// The due time of the move in which the reserved game 4 last changed hands.
    taken_over_at: u64,
    /// Whether a take-over the relayer submits finds the holder's move landed first, which the game then refuses.
    holder_moves_first: bool,
    /// Whether a take-over the relayer submits lands only once the move's time has run out, which the game then refuses.
    takes_over_late: bool,
    /// Whether a take-over that lands late finds the game timed out against the defence.
    ends_lost: bool,
    /// Whether a take-over the relayer submits finds the relayer already holding the defence, which the game refuses.
    another_takes_over: bool,
    /// How many reads of reserved game 4 still show the given address holding it after the relayer took it over. An
    /// agreed block before the take-over's receipt shows the game in this way.
    trailing: (u32, Address),
    /// How many reads of reserved game 4 fail once the relayer holds it.
    failing_held_reads: u32,
}

/// The game every reader reads.
struct Chain(Mutex<Game>);

/// A reader of the chain, and whether it has a block pinned: a real reader's block holds its session, so a second pin
/// waits for the first to drop, which the fake fails on instead of hanging.
struct Reader {
    chain: Arc<Chain>,
    pinned: AtomicBool,
    /// Whether a play reads with it, not the poll.
    plays: bool,
}

struct Block<'a> {
    reader: &'a Reader,
    chain: &'a Chain,
    final_block: bool,
}

impl Drop for Block<'_> {
    fn drop(&mut self) {
        self.reader.pinned.store(false, Ordering::SeqCst);
    }
}

impl Reader {
    fn new(chain: &Arc<Chain>, plays: bool) -> Self {
        Self { chain: chain.clone(), pinned: AtomicBool::new(false), plays }
    }

    fn pin(&self, final_block: bool) -> anyhow::Result<Block<'_>> {
        assert!(
            !self.pinned.swap(true, Ordering::SeqCst),
            "a block is already pinned: the reader's session would wait forever"
        );
        Ok(Block { reader: self, chain: &self.chain, final_block })
    }
}

impl AgreedBlock for Block<'_> {
    fn time(&self) -> u64 {
        self.chain.0.lock().unwrap().time
    }

    fn number(&self) -> u64 {
        self.chain.0.lock().unwrap().number
    }

    fn hash(&self) -> B256 {
        B256::ZERO
    }

    async fn call(&self, _: &'static str, _: Address, data: Bytes) -> anyhow::Result<Bytes> {
        // A play's read of the slow game waits, as does any read of its reserved digest, which only an opening makes, and
        // with game 0 slow any read of the store, which only the settling pass makes.
        let slow = self.chain.0.lock().unwrap().slow.clone();
        if let Some((game, notify)) = slow {
            let read = match data[..4].try_into()? {
                gameAtCall::SELECTOR if self.reader.plays => gameAtCall::abi_decode(&data)?.game,
                reservedDigestCall::SELECTOR => reservedDigestCall::abi_decode(&data)?.id * U256::from(4),
                checkpointAtCall::SELECTOR => U256::ZERO,
                _ => U256::MAX,
            };
            if read == U256::from(game) {
                notify.notified().await;
            }
        }
        let mut game = self.chain.0.lock().unwrap();
        let out = match data[..4].try_into()? {
            challengeCountCall::SELECTOR if self.final_block => U256::from(game.final_count).abi_encode(),
            challengeCountCall::SELECTOR => U256::from(game.count).abi_encode(),
            challengeOfCall::SELECTOR => {
                if game.failing_reads > 0 {
                    game.failing_reads -= 1;
                    bail!("the challenge read failed");
                }
                let status = if self.final_block { game.final_status.unwrap_or(game.status) } else { game.status };
                let id = u64::try_from(challengeOfCall::abi_decode(&data)?.id)?;
                let opened_at = game.opened.get(&id).copied().unwrap_or(1_000);
                ChallengeState { status, seq: 9, epoch: 2, openedAt: opened_at, live: 1, ..Default::default() }
                    .abi_encode()
            }
            // A struck checkpoint's every field reads zero.
            checkpointAtCall::SELECTOR if game.struck => vec![0; 13 * 32],
            signerAtEpochCall::SELECTOR => game.signer.abi_encode(),
            signerEpochCall::SELECTOR => game.current.0.abi_encode(),
            checkpointSignerCall::SELECTOR => game.current.1.abi_encode(),
            gameAtCall::SELECTOR => {
                let at = u64::try_from(gameAtCall::abi_decode(&data)?.game)?;
                let mut head =
                    if at == 4 { game.head.clone() } else { game.heads.get(&at).cloned().unwrap_or_default() };
                if at == 4 && head.defender == RELAYER {
                    if game.failing_held_reads > 0 {
                        game.failing_held_reads -= 1;
                        bail!("the reserved game's read failed");
                    }
                    if game.trailing.0 > 0 {
                        game.trailing.0 -= 1;
                        head.defender = game.trailing.1;
                    }
                }
                (head, GameTail::default()).abi_encode_params()
            }
            reservedDigestCall::SELECTOR => {
                let read = reservedDigestCall::abi_decode(&data)?;
                let id = u64::try_from(read.id)?;
                game.digest.unwrap_or_else(|| reserved_digest(&DEPLOYMENT, id, read.defender)).abi_encode()
            }
            takeOverDigestCall::SELECTOR => {
                let read = takeOverDigestCall::abi_decode(&data)?;
                let (at, last) = (u64::try_from(read.game)?, game.taken_over_at);
                let digest = take_over_digest(&DEPLOYMENT, at, (read.from, read.to), last);
                game.digest.unwrap_or(digest).abi_encode()
            }
            takenOverAtCall::SELECTOR => game.taken_over_at.abi_encode(),
            selector => bail!("an unexpected read {selector:?}"),
        };
        Ok(out.into())
    }
}

/// The chain as one reader reads it: the defender's poll and each of its plays reads with a reader of its own.
impl StandbyChain for Reader {
    type Block<'a> = Block<'a>;

    async fn latest(&self) -> anyhow::Result<Block<'_>> {
        self.pin(false)
    }

    async fn finalized(&self) -> anyhow::Result<Block<'_>> {
        self.pin(true)
    }
}

/// A defender of one challenge of a checkpoint its key signed, holding the key in the slot it returns.
fn defender(failing_reads: u32, refusing: bool) -> (Defender<Reader, Relayer>, Arc<Chain>, KeySlot) {
    defender_reading(failing_reads, refusing, 4)
}

/// `defender`, with `readers` readers for its plays.
fn defender_reading(
    failing_reads: u32,
    refusing: bool,
    readers: usize,
) -> (Defender<Reader, Relayer>, Arc<Chain>, KeySlot) {
    let key = Arc::new(EnclaveKey::generate());
    let signer = Address::from(key.address());
    let head = GameHead::default();
    let (status, final_status, digest) = (OPEN, None, None);
    let (number, time, final_count, count) = (1, 1_000, 0, 1);
    let (heads, slow, struck) = (Default::default(), None, false);
    let game = Game {
        signer,
        status,
        final_status,
        head,
        number,
        time,
        final_count,
        failing_reads,
        digest,
        count,
        heads,
        slow,
        current: (2, signer),
        struck,
        opened: Default::default(),
        taken_over_at: 0,
        holder_moves_first: false,
        takes_over_late: false,
        ends_lost: false,
        another_takes_over: false,
        trailing: (0, Address::ZERO),
        failing_held_reads: 0,
    };
    let chain = Arc::new(Chain(Mutex::new(game)));
    let relayer = Relayer::new(&chain, refusing);
    let claims = LogClaims::new(std::path::Path::new("/nonexistent"));
    let (slot, held) = tokio::sync::watch::channel(Some(key));
    let readers = (0..readers).map(|_| Reader::new(&chain, true)).collect();
    let defender =
        Defender::new((Reader::new(&chain, false), readers), relayer, DEPLOYMENT, held, claims, (None, Duration::ZERO));
    (defender, chain, slot)
}

/// One poll, with every play it started played out, as the next poll takes it.
async fn poll(defender: &mut Defender<Reader, Relayer>) {
    defender.poll().await.unwrap();
    defender.settle_plays().await;
}

#[tokio::test]
async fn a_challenge_whose_read_failed_is_read_again_at_the_next_poll() {
    let (mut defender, chain, _key) = defender(1, false);
    assert!(defender.poll().await.is_err(), "the read fails");
    assert_eq!(defender.cursor.last_read(), 0, "a challenge is counted read only once read");
    poll(&mut defender).await;
    assert_eq!(chain.0.lock().unwrap().head.defender, RELAYER, "the reserved defence opened at the next poll");
    assert_eq!(defender.watched.open.get(&1), Some(&Some(2)), "open, landed in the block after the read");
}

#[tokio::test]
async fn a_reserved_defence_refused_is_tried_again_and_alerted_until_it_opens() {
    let (mut defender, chain, _key) = defender(0, true);
    poll(&mut defender).await;
    assert_eq!(defender.watched.open.get(&1), Some(&None), "the refused defence is not open");
    assert!(defender.watched.failed.contains(&1), "and is alerted on");
    *defender.shared.sends.sends.refusing.lock().unwrap() = false;
    poll(&mut defender).await;
    assert_eq!(defender.watched.open.get(&1), Some(&Some(2)), "the next poll opened it");
    assert!(!defender.watched.failed.contains(&1), "and the alert resolved");
    assert_eq!(*defender.shared.sends.sends.sent.lock().unwrap(), 1);
    assert_eq!(chain.0.lock().unwrap().head.defender, RELAYER);
}

/// A challenge of another signer's checkpoint is watched while it is open, so a run that takes that key later finds
/// it, but the node opens nothing for it and pages nothing.
#[tokio::test]
async fn a_challenge_of_another_signers_checkpoint_is_not_defended() {
    let (mut defender, chain, _key) = defender(0, false);
    chain.0.lock().unwrap().signer = Address::repeat_byte(0x77);
    poll(&mut defender).await;
    assert_eq!(defender.watched.open.get(&1), Some(&None), "watched, not defended");
    assert!(defender.shared.sends.sends.openings.lock().unwrap().is_empty(), "nothing opened");
    assert!(defender.watched.alerted.is_empty(), "nothing paged");
    assert_eq!(defender.cursor.last_read(), 1);
}

/// A reorganisation that puts a challenge of this node's checkpoint at an id read as another's is found at the next
/// poll, as the id is read again until it is final or past its first move.
#[tokio::test]
async fn a_challenge_a_reorganisation_replaced_is_read_again_until_settled() {
    let (mut defender, chain, _key) = defender(0, false);
    let ours = chain.0.lock().unwrap().signer;
    chain.0.lock().unwrap().signer = Address::repeat_byte(0x77);
    poll(&mut defender).await;
    assert_eq!(chain.0.lock().unwrap().head.defender, Address::ZERO, "another signer's, not defended");
    chain.0.lock().unwrap().signer = ours;
    poll(&mut defender).await;
    assert_eq!(chain.0.lock().unwrap().head.defender, RELAYER, "the replaced challenge is defended");
    // Final, it is still read while its reserved defence can open, and no more once its first move has passed.
    chain.0.lock().unwrap().final_count = 1;
    poll(&mut defender).await;
    assert_eq!(defender.cursor.due(1, 64).count(), 1, "final, inside its first move");
    chain.0.lock().unwrap().time = 1_000 + MOVE_TIME;
    poll(&mut defender).await;
    assert_eq!(defender.cursor.due(1, 64).count(), 0, "settled past its first move");
}

/// A run that takes the key while a final challenge's reserved defence can still open finds it: the defender read the
/// challenge while it followed, with no key, and reads it again until its first move has passed.
#[tokio::test]
async fn a_run_that_takes_the_key_opens_a_final_challenges_reserved_defence() {
    let (mut defender, chain, key) = defender(0, false);
    let held = key.send_replace(None);
    chain.0.lock().unwrap().final_count = 1;
    poll(&mut defender).await;
    assert_eq!(defender.watched.open.get(&1), Some(&None), "watched while following");
    assert_eq!(chain.0.lock().unwrap().head.defender, Address::ZERO, "nothing opened while following");
    key.send_replace(held);
    poll(&mut defender).await;
    assert_eq!(chain.0.lock().unwrap().head.defender, RELAYER, "the reserved defence opened");
    assert!(defender.watched.alerted.contains_key(&1), "and the challenge pages");
}

/// A reserved defence a reorganisation took is opened again once a read at or past the block it landed in shows the
/// slot empty, and not before, when a read that does not show it yet says nothing of it.
#[tokio::test]
async fn a_reserved_defence_a_reorganisation_took_is_opened_again() {
    let (mut defender, chain, _key) = defender(0, false);
    poll(&mut defender).await;
    assert_eq!(defender.watched.open.get(&1), Some(&Some(2)));
    // A read of the latest block, still before the defence's, shows the slot empty: nothing is sent.
    chain.0.lock().unwrap().head.defender = Address::ZERO;
    poll(&mut defender).await;
    assert_eq!(*defender.shared.sends.sends.sent.lock().unwrap(), 1, "a read before the landing says nothing of it");
    // At the landing block the slot is still empty: a reorganisation took it.
    chain.0.lock().unwrap().number = 2;
    poll(&mut defender).await;
    assert_eq!(*defender.shared.sends.sends.sent.lock().unwrap(), 2, "opened again");
    assert_eq!(chain.0.lock().unwrap().head.defender, RELAYER);
}

/// A defence whose move comes due unmade raises Critical `replay_move_failed`, which ends with the challenge.
#[tokio::test]
async fn a_defence_whose_move_came_due_unmade_is_alerted_on() {
    let (mut defender, chain, _key) = defender(0, false);
    {
        let mut game = chain.0.lock().unwrap();
        game.head = GameHead { defender: RELAYER, stage: stage::COMMANDS, due: 1_000, ..Default::default() };
        game.number = 5;
    }
    poll(&mut defender).await;
    assert!(defender.watched.moves.raised(1), "the post came due unmade");
    {
        let mut game = chain.0.lock().unwrap();
        (game.status, game.final_status) = (3, Some(OPEN));
        game.head.stage = stage::OVER;
    }
    poll(&mut defender).await;
    assert!(defender.watched.moves.raised(1), "an end no final block holds lets nothing go");
    chain.0.lock().unwrap().final_status = None;
    poll(&mut defender).await;
    assert!(!defender.watched.moves.raised(1), "the alert ends once a final block holds the challenge ended");
}

/// A defence the relayer holds plays on once the run that opened it ends, as a member's does when it hands over its
/// turn: its move due unmade still pages, while the challenge's own alert, the turn's, ends.
#[tokio::test]
async fn a_defence_plays_on_after_the_turn_passes() {
    let (mut defender, chain, key) = defender(0, false);
    poll(&mut defender).await;
    assert_eq!(chain.0.lock().unwrap().head.defender, RELAYER, "opened while the run held the key");
    assert!(defender.watched.alerted.contains_key(&1));
    key.send_replace(None);
    {
        let mut game = chain.0.lock().unwrap();
        game.head = GameHead { defender: RELAYER, stage: stage::COMMANDS, due: 1_000, ..Default::default() };
        game.number = 5;
    }
    poll(&mut defender).await;
    assert!(defender.watched.alerted.is_empty(), "the turn's alert ends with it");
    assert!(defender.watched.open.contains_key(&1), "the defence is still played");
    assert!(defender.watched.moves.raised(1), "and its move due unmade pages");
}

/// A checkpoint of an epoch a promotion ended, whose key no process holds, is defended under the key in force: the
/// reserved defence opens and the challenge pages.
#[tokio::test]
async fn the_signer_in_force_defends_an_ended_epochs_checkpoint() {
    let (mut defender, chain, key) = defender(0, false);
    let held = Address::from(key.borrow().as_ref().unwrap().address());
    {
        let mut game = chain.0.lock().unwrap();
        game.signer = Address::repeat_byte(0x77);
        game.current = (3, held);
    }
    poll(&mut defender).await;
    assert_eq!(chain.0.lock().unwrap().head.defender, RELAYER, "opened under the key in force");
    assert!(defender.watched.alerted.contains_key(&1), "and the challenge pages");
}

/// Another holder of the key in the reserved slot, as the member that held the turn when the challenge opened, is no
/// failure of this node's: nothing is sent and nothing pages but the challenge.
#[tokio::test]
async fn another_holders_reserved_defence_pages_no_failure() {
    let (mut defender, chain, _key) = defender(0, false);
    chain.0.lock().unwrap().head.defender = Address::repeat_byte(0x77);
    poll(&mut defender).await;
    assert!(defender.watched.failed.is_empty(), "no replay_defence_failed");
    assert_eq!(*defender.shared.sends.sends.sent.lock().unwrap(), 0, "nothing sent");
    assert!(defender.watched.alerted.contains_key(&1), "the challenge itself pages");
}

/// A defence that ended against the node while the process was down is reported at a start that holds no key, as a
/// member's that follows; one whose challenge opened past `LOST_REACH` ago is not.
#[tokio::test]
async fn a_defence_lost_while_the_process_was_down_is_reported_at_its_start() {
    for (time, reported) in [(1_000, true), (1_000 + LOST_REACH, false)] {
        let (mut defender, chain, key) = defender(0, false);
        key.send_replace(None);
        lose(&chain);
        {
            let mut game = chain.0.lock().unwrap();
            (game.status, game.time) = (3, time);
        }
        poll(&mut defender).await;
        assert_eq!(defender.watched.moves.reported_lost(1), reported, "at {time}");
    }
}

/// A defence another caller ended against the node, a missed move's timeout between two polls, raises Critical
/// `replay_defence_lost` once, while its challenge is open.
#[tokio::test]
async fn a_defence_timed_out_between_two_polls_is_alerted_on() {
    let (mut defender, chain, _key) = defender(0, false);
    lose(&chain);
    poll(&mut defender).await;
    assert!(defender.watched.moves.reported_lost(1), "the lost defence pages");
}

/// A defence that ended against the node with its challenge, as the timeout of the last game ends both, is reported
/// before the challenge is let go.
#[tokio::test]
async fn a_defence_lost_with_its_challenge_is_reported_before_the_challenge_is_let_go() {
    let (_guard, mut alerts) = crate::test_support::capture_alerts();
    let (mut defender, chain, _key) = defender(0, false);
    poll(&mut defender).await;
    assert_eq!(defender.watched.open.get(&1), Some(&Some(2)), "defended");
    lose(&chain);
    chain.0.lock().unwrap().status = 3;
    poll(&mut defender).await;
    assert!(defender.watched.open.is_empty(), "the ended challenge is let go");
    let mut raised = Vec::new();
    while let Ok(alert) = alerts.try_recv() {
        raised.push(alert["alert"].clone());
    }
    assert!(raised.iter().any(|alert| alert == "replay_defence_lost"), "{raised:?}");
}

/// A challenge whose end the latest block shows and no final block holds yet is watched on, as a reorganisation can still
/// undo the end, and let go once a final block holds it.
#[tokio::test]
async fn an_ended_challenge_is_let_go_only_once_a_final_block_holds_its_end() {
    let (mut defender, chain, _key) = defender(0, false);
    poll(&mut defender).await;
    {
        let mut game = chain.0.lock().unwrap();
        (game.status, game.final_status) = (3, Some(OPEN));
    }
    poll(&mut defender).await;
    assert!(defender.watched.open.contains_key(&1), "the end is not final");
    chain.0.lock().unwrap().final_status = None;
    poll(&mut defender).await;
    assert!(defender.watched.open.is_empty(), "let go once final");
}

/// Ends the reserved game against the relayer's defence: the challenger won it.
fn lose(chain: &Chain) {
    let mut game = chain.0.lock().unwrap();
    let (stage, outcome) = (stage::OVER, crate::dispute::contract::outcome::CHALLENGER_WON);
    game.head = GameHead { defender: RELAYER, stage, outcome, ..Default::default() };
}

mod plays;
mod relayer;
mod take_over;
use relayer::Relayer;
