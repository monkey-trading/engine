//! The responder against a fake contract that applies its calls as `Availability` does: it bounds and publishes a
//! challenge of its own checkpoint from wherever its publication stands, never over a call that may still land, finds
//! the open challenges a start's read reaches back to, raises and resolves its alerts, and answers no challenge of a
//! checkpoint its log does not hold.

use std::sync::{Arc, Mutex};

use alloy::primitives::{Address, FixedBytes, U256};
use alloy::sol_types::SolCall;

use super::*;
use crate::availability::book::START_SCAN;
use crate::availability::chain::{Bounds, Challenge, Track, boundCall, publishCall};
use crate::availability::range::tests_support::OwnLog;
use crate::test_support::{capture_alerts, capture_alerts_and_resolutions};

mod commands;
mod copies;

const CONTRACT: Address = Address::repeat_byte(0xaa);
const RELAYER: Address = Address::repeat_byte(0xbb);
const DEADLINE: u64 = 7_200;

/// The contract's state the fake keeps: the block's time and number, the challenges, and the relayer's publication.
#[derive(Default)]
struct World {
    time: u64,
    number: u64,
    challenges: Vec<Challenge>,
    track: Track,
    /// The entries published so far, as the pieces carried them.
    published: Vec<Vec<u8>>,
    open_piece: Vec<u8>,
    calls: Vec<&'static str>,
    /// The pieces of the last publish call, and whether publish calls fail.
    last_pieces: Vec<u8>,
    fail_publish: bool,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<World>>);

struct Block(Arc<Mutex<World>>);

impl Pin for Fake {
    type Block<'a> = Block;

    async fn latest(&self) -> anyhow::Result<Block> {
        Ok(Block(self.0.clone()))
    }
}

impl Reads for Block {
    fn time(&self) -> u64 {
        self.0.lock().unwrap().time
    }

    fn number(&self) -> u64 {
        self.0.lock().unwrap().number
    }

    async fn count(&self, _: Address) -> anyhow::Result<u64> {
        Ok(self.0.lock().unwrap().challenges.len() as u64)
    }

    async fn deadline(&self, _: Address) -> anyhow::Result<u64> {
        Ok(DEADLINE)
    }

    async fn challenge(&self, _: Address, id: u64) -> anyhow::Result<Challenge> {
        // The contract answers an id it holds no challenge at with an empty one.
        let world = self.0.lock().unwrap();
        Ok(world.challenges.get(id as usize - 1).cloned().unwrap_or_else(|| Challenge {
            status: 0,
            dueAt: 0,
            ..empty()
        }))
    }

    async fn track(&self, _: Address, _: u64, publisher: Address) -> anyhow::Result<Track> {
        assert_eq!(publisher, RELAYER);
        Ok(self.0.lock().unwrap().track.clone())
    }
}

impl Sending for Fake {
    async fn send(&self, to: Address, data: Vec<u8>) -> anyhow::Result<u64> {
        assert_eq!(to, CONTRACT);
        let mut world = self.0.lock().unwrap();
        world.number += 1;
        if let Ok(call) = boundCall::abi_decode(&data) {
            world.calls.push("bound");
            let challenge = &mut world.challenges[call.id.to::<usize>() - 1];
            apply_bounds(challenge, &call.bounds);
        } else {
            let call = publishCall::abi_decode(&data).expect("a bound or a publish");
            if world.fail_publish {
                anyhow::bail!("the endpoint refuses the publication");
            }
            world.calls.push("publish");
            world.last_pieces = call.pieces.to_vec();
            let World { challenges, track, published, open_piece, .. } = &mut *world;
            let challenge = &mut challenges[call.id.to::<usize>() - 1];
            apply_pieces(challenge, track, published, open_piece, &call.pieces);
        }
        Ok(world.number)
    }

    async fn settle(&self) -> anyhow::Result<Option<u64>> {
        Ok(None)
    }
}

#[tokio::test]
async fn a_challenge_of_its_own_checkpoint_is_bounded_and_published_and_its_alerts_end() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let own = OwnLog::write("availability-own");
    let fake = Fake::default();
    fake.open(own.challenge(1));
    let mut responder =
        Responder::new(fake.clone(), fake.clone(), (CONTRACT, RELAYER), own.source(), Duration::from_secs(1));
    responder.step().await.unwrap();
    assert_eq!(fake.0.lock().unwrap().calls, ["bound"]);
    let raised = alerts.try_recv().expect("an alert raised during the step");
    assert_eq!(raised["alert"], "availability_challenged");
    assert_eq!(raised["challenge"], "1");
    responder.step().await.unwrap();
    {
        let world = fake.0.lock().unwrap();
        assert!(world.calls[1..].iter().all(|call| *call == "publish"));
        assert_eq!(world.published, own.entries(1), "every entry of the range, in order");
        assert_eq!(world.challenges[0].status, 2, "the range stands and the challenge is lost");
    }
    responder.step().await.unwrap();
    let resolved = resolutions.try_recv().expect("a resolve logged during the step");
    assert_eq!(resolved["alert_resolved"], "availability_challenged");
    assert!(crate::alerts::resolution::ends_episode(&raised, &resolved), "the resolve ends the raise's episode");
    assert!(alerts.try_recv().is_err(), "nothing more raised");
}

#[tokio::test]
async fn a_publication_goes_on_from_where_the_relayers_track_stands() {
    let own = OwnLog::write("availability-resume");
    let fake = Fake::default();
    let mut challenge = own.challenge(1);
    apply_bounds(&mut challenge, &bounds::bounds(&own.interval.points, 1).unwrap());
    fake.open(challenge);
    {
        // The relayer had published the range's first three entries before a restart.
        let mut world = fake.0.lock().unwrap();
        let entries = own.entries(1);
        let World { challenges, track, published, open_piece, .. } = &mut *world;
        let pieces =
            pieces::calls_from(&own.range(1)[..3], Place { seq: own.range(1)[0].seq, chunks: 0 }, CALL_PIECES).unwrap();
        apply_pieces(&mut challenges[0], track, published, open_piece, &pieces.concat());
        assert_eq!(published.len(), 3);
        assert_eq!(&published[..], &entries[..3]);
    }
    let mut responder =
        Responder::new(fake.clone(), fake.clone(), (CONTRACT, RELAYER), own.source(), Duration::from_secs(1));
    responder.step().await.unwrap();
    let world = fake.0.lock().unwrap();
    assert_eq!(world.published, own.entries(1), "nothing published twice");
    assert_eq!(world.challenges[0].status, 2);
}

#[tokio::test]
async fn past_half_its_deadline_an_open_challenge_raises_availability_unanswered_once() {
    let (_guard, mut alerts) = capture_alerts();
    let own = OwnLog::write("availability-unanswered");
    let fake = Fake::default();
    fake.open(own.challenge(1));
    // Sends fail: nothing lands.
    let mut responder =
        Responder::new(fake.clone(), Failing, (CONTRACT, RELAYER), own.source(), Duration::from_secs(1));
    responder.step().await.unwrap();
    assert_eq!(alerts.try_recv().expect("an alert raised during the step")["alert"], "availability_challenged");
    fake.0.lock().unwrap().time += DEADLINE / 2;
    responder.step().await.unwrap();
    let unanswered = alerts.try_recv().expect("an alert raised during the step");
    assert_eq!(unanswered["alert"], "availability_unanswered");
    assert_eq!(unanswered["level"], "ERROR");
    responder.step().await.unwrap();
    assert!(alerts.try_recv().is_err(), "raised once");
}

#[tokio::test]
async fn a_challenge_of_a_checkpoint_the_log_does_not_hold_is_raised_but_never_answered_or_paged_as_unanswered() {
    let (_guard, mut alerts) = capture_alerts();
    let own = OwnLog::write("availability-foreign");
    let fake = Fake::default();
    let mut forged = own.challenge(1);
    forged.points = FixedBytes::from([7; 32]);
    fake.open(forged);
    let mut elsewhere = own.challenge(0);
    elsewhere.seq = 77;
    fake.open(elsewhere);
    let mut responder =
        Responder::new(fake.clone(), fake.clone(), (CONTRACT, RELAYER), own.source(), Duration::from_secs(1));
    responder.step().await.unwrap();
    assert!(fake.0.lock().unwrap().calls.is_empty());
    for challenge in ["1", "2"] {
        let raised = alerts.try_recv().expect("an alert raised during the step");
        assert_eq!((raised["alert"].as_str(), raised["challenge"].as_str()), ("availability_challenged", challenge));
    }
    // Neither is kept: a checkpoint the log holds only with another points root, or holds no entry for, is judged
    // again at the next poll.
    assert!(responder.owned.is_empty(), "judged again at the next poll");
    let read: Vec<u64> = responder.scanned.values().map(|scanned| scanned.entries).collect();
    assert_eq!(read.len(), 2, "each challenge's checkpoint has its progress kept");
    fake.0.lock().unwrap().time += DEADLINE / 2;
    responder.step().await.unwrap();
    let again: Vec<u64> = responder.scanned.values().map(|scanned| scanned.entries).collect();
    assert_eq!(again, read, "a log that has not grown is not read again for them");
    assert!(alerts.try_recv().is_err(), "no challenge it cannot answer is paged as unanswered");
}

#[tokio::test]
async fn a_starts_read_reaches_back_past_a_page_to_every_challenge_still_open() {
    let own = OwnLog::write("availability-back");
    let fake = Fake::default();
    fake.open(own.challenge(1));
    for _ in 0..START_SCAN + 40 {
        let mut elsewhere = own.challenge(0);
        elsewhere.seq = 77;
        fake.open(elsewhere);
    }
    let mut responder =
        Responder::new(fake.clone(), fake.clone(), (CONTRACT, RELAYER), own.source(), Duration::from_secs(1));
    responder.step().await.unwrap();
    assert!(fake.0.lock().unwrap().calls.is_empty(), "the first page holds the newest challenges alone");
    responder.step().await.unwrap();
    assert_eq!(fake.0.lock().unwrap().calls, ["bound"], "the next page reaches the oldest, its own");
}

#[tokio::test]
async fn nothing_is_sent_while_a_call_sent_earlier_may_still_land() {
    let own = OwnLog::write("availability-pending");
    let fake = Fake::default();
    fake.open(own.challenge(1));
    let pending = Pending { fake: fake.clone(), landed: Mutex::new(Err(())) };
    let mut responder =
        Responder::new(fake.clone(), pending, (CONTRACT, RELAYER), own.source(), Duration::from_secs(1));
    responder.step().await.unwrap();
    assert!(fake.0.lock().unwrap().calls.is_empty(), "a pending call holds every send");
    *responder.sending.landed.lock().unwrap() = Ok(Some(40));
    responder.step().await.unwrap();
    assert!(fake.0.lock().unwrap().calls.is_empty(), "once it lands, the next poll reads at or past its block");
    assert_eq!(responder.landed, 40);
    *responder.sending.landed.lock().unwrap() = Ok(None);
    fake.0.lock().unwrap().number = 40;
    responder.step().await.unwrap();
    assert_eq!(fake.0.lock().unwrap().calls, ["bound"]);
}

/// A publication standing where the log cannot go on, as a late call from before a restart leaves it, is filled out
/// to its end so the contract discards it: at a chunk count the entry does not have, and on another prefix.
#[tokio::test]
async fn a_publication_standing_off_the_log_is_abandoned() {
    let own = OwnLog::write("availability-abandon");
    for (chunks, prefix) in [(2, None), (0, Some(FixedBytes::from([9; 32])))] {
        let fake = Fake::default();
        let mut challenge = own.challenge(1);
        apply_bounds(&mut challenge, &bounds::bounds(&own.interval.points, 1).unwrap());
        let (next, end) = (challenge.firstSeq + 1, challenge.endSeq);
        fake.open(challenge.clone());
        {
            let mut world = fake.0.lock().unwrap();
            let start = pieces::prefix_before(&own.range(1), B256::from(challenge.startPrefix.0), next).unwrap();
            world.track = Track {
                started: true,
                nextSeq: next,
                chunks,
                prefix: prefix.unwrap_or(FixedBytes::from(start.0)),
                ..Track::default()
            };
        }
        let mut responder =
            Responder::new(fake.clone(), fake.clone(), (CONTRACT, RELAYER), own.source(), Duration::from_secs(1));
        responder.step().await.unwrap();
        let world = fake.0.lock().unwrap();
        assert_eq!(world.calls, ["publish"], "one call, the filler");
        assert_eq!(world.last_pieces, pieces::abandon(Place { seq: next, chunks }, end));
    }
}

/// A read below the relayer's last call still reads the challenges and raises their alerts, and sends nothing.
#[tokio::test]
async fn a_read_below_the_relayers_last_call_alerts_but_sends_nothing() {
    let (_guard, mut alerts) = capture_alerts();
    let own = OwnLog::write("availability-fenced");
    let fake = Fake::default();
    fake.open(own.challenge(1));
    let mut responder =
        Responder::new(fake.clone(), fake.clone(), (CONTRACT, RELAYER), own.source(), Duration::from_secs(1));
    responder.landed = 1_000;
    responder.step().await.unwrap();
    assert_eq!(alerts.try_recv().expect("an alert raised during the step")["alert"], "availability_challenged");
    assert!(fake.0.lock().unwrap().calls.is_empty());
}

/// A challenge is read again until its deadline passes, so one a reorganisation opens again after it closed is
/// answered again.
#[tokio::test]
async fn a_challenge_opened_again_before_its_deadline_is_answered_again() {
    let own = OwnLog::write("availability-reopened");
    let fake = Fake::default();
    fake.open(own.challenge(1));
    let mut responder =
        Responder::new(fake.clone(), fake.clone(), (CONTRACT, RELAYER), own.source(), Duration::from_secs(1));
    responder.step().await.unwrap();
    responder.step().await.unwrap();
    assert_eq!(fake.0.lock().unwrap().challenges[0].status, 2, "published");
    responder.step().await.unwrap();
    {
        let mut world = fake.0.lock().unwrap();
        let World { challenges, track, published, calls, .. } = &mut *world;
        (challenges[0].status, *track) = (1, Track::default());
        published.clear();
        calls.clear();
    }
    responder.step().await.unwrap();
    let world = fake.0.lock().unwrap();
    assert!(world.calls.iter().all(|call| *call == "publish") && !world.calls.is_empty(), "published again");
    assert_eq!(world.challenges[0].status, 2);
}

/// A reorganisation that undoes a challenge and opens another at its id is read again: the cursor goes back to the
/// count, the undone one's alert resolves under the fields it was raised with, and the new challenge is answered.
#[tokio::test]
async fn a_challenge_opened_at_an_id_a_reorganisation_undid_is_answered() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let own = OwnLog::write("availability-rewind");
    let fake = Fake::default();
    let mut elsewhere = own.challenge(0);
    elsewhere.seq = 77;
    fake.open(elsewhere);
    let mut responder =
        Responder::new(fake.clone(), fake.clone(), (CONTRACT, RELAYER), own.source(), Duration::from_secs(1));
    responder.step().await.unwrap();
    let raised = alerts.try_recv().expect("an alert raised during the step");
    fake.0.lock().unwrap().challenges.clear();
    responder.step().await.unwrap();
    let resolved = resolutions.try_recv().expect("a resolve logged during the step");
    assert!(crate::alerts::resolution::ends_episode(&raised, &resolved), "resolved under the raised fields");
    fake.open(own.challenge(1));
    responder.step().await.unwrap();
    assert_eq!(fake.0.lock().unwrap().calls, ["bound"], "the challenge now at id 1 is answered");
}

/// A reorganisation that puts another open challenge at an open one's id ends the first one's alerts under the fields
/// they were raised with, and raises the new one's.
#[tokio::test]
async fn an_open_challenge_replaced_at_its_id_ends_its_alerts_and_raises_the_new_ones() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let own = OwnLog::write("availability-replaced-open");
    let fake = Fake::default();
    let mut elsewhere = own.challenge(0);
    elsewhere.seq = 77;
    fake.open(elsewhere);
    let mut responder =
        Responder::new(fake.clone(), fake.clone(), (CONTRACT, RELAYER), own.source(), Duration::from_secs(1));
    responder.step().await.unwrap();
    let raised = alerts.try_recv().expect("an alert raised during the step");
    fake.0.lock().unwrap().challenges[0] = own.challenge(1);
    responder.step().await.unwrap();
    let resolved = resolutions.try_recv().expect("a resolve logged during the step");
    assert!(crate::alerts::resolution::ends_episode(&raised, &resolved), "resolved under the raised fields");
    let again = alerts.try_recv().expect("an alert raised during the step");
    assert_eq!((again["alert"].as_str(), again["seq"].as_str()), ("availability_challenged", "2499"));
}

/// A reorganisation that puts a challenge of another range at an id whose range was read publishes that range, not the
/// one read for the id before.
#[tokio::test]
async fn a_challenge_of_another_range_at_the_same_id_publishes_its_own_range() {
    let own = OwnLog::write("availability-replaced");
    let fake = Fake::default();
    fake.open(own.challenge(1));
    let mut responder =
        Responder::new(fake.clone(), fake.clone(), (CONTRACT, RELAYER), own.source(), Duration::from_secs(1));
    responder.step().await.unwrap();
    fake.0.lock().unwrap().fail_publish = true;
    responder.step().await.unwrap();
    {
        let mut world = fake.0.lock().unwrap();
        let mut replaced = own.challenge(0);
        apply_bounds(&mut replaced, &bounds::bounds(&own.interval.points, 0).unwrap());
        (world.challenges[0], world.fail_publish) = (replaced, false);
    }
    responder.step().await.unwrap();
    assert_eq!(fake.0.lock().unwrap().published, own.entries(0), "range 0, read again for the new challenge");
}

// ── Helpers ──

/// Sends that never land.
struct Failing;

impl Sending for Failing {
    async fn send(&self, _: Address, _: Vec<u8>) -> anyhow::Result<u64> {
        anyhow::bail!("the endpoint refuses")
    }

    async fn settle(&self) -> anyhow::Result<Option<u64>> {
        Ok(None)
    }
}

/// The fake's sends behind a call sent earlier: pending while `landed` is an error, then landed at its block.
struct Pending {
    fake: Fake,
    landed: Mutex<Result<Option<u64>, ()>>,
}

impl Sending for Pending {
    async fn send(&self, to: Address, data: Vec<u8>) -> anyhow::Result<u64> {
        self.fake.send(to, data).await
    }

    async fn settle(&self) -> anyhow::Result<Option<u64>> {
        let landed = *self.landed.lock().unwrap();
        landed.map_err(|()| anyhow::anyhow!("still pending"))
    }
}

impl Fake {
    fn open(&self, challenge: Challenge) {
        let mut world = self.0.lock().unwrap();
        world.time = world.time.max(challenge.dueAt - DEADLINE);
        world.challenges.push(challenge);
    }
}

/// Records the range `bounds` proves, as `Availability.bound` does once they check.
fn apply_bounds(challenge: &mut Challenge, bounds: &Bounds) {
    challenge.index = bounds::range_index(challenge.index as usize, bounds.count as usize) as u32;
    let (start, end) = (&bounds.start, &bounds.end);
    challenge.firstSeq = if start.seq == 0 && start.prefix == FixedBytes::ZERO { 0 } else { start.seq + 1 };
    (challenge.endSeq, challenge.startPrefix, challenge.endPrefix, challenge.bounded) =
        (end.seq, start.prefix, end.prefix, true);
}

/// Applies `pieces` to `track` as `Availability.publish` does, keeping each whole entry, and ends the challenge as
/// lost once its last entry arrives.
fn apply_pieces(
    challenge: &mut Challenge,
    track: &mut Track,
    published: &mut Vec<Vec<u8>>,
    open: &mut Vec<u8>,
    pieces: &[u8],
) {
    if !track.started {
        (track.started, track.nextSeq, track.prefix) = (true, challenge.firstSeq, challenge.startPrefix);
    }
    let mut at = 0;
    while at < pieces.len() {
        let flags = pieces[at];
        let length = u32::from_be_bytes([0, pieces[at + 1], pieces[at + 2], pieces[at + 3]]) as usize;
        open.extend_from_slice(&pieces[at + 4..at + 4 + length]);
        at += 4 + length;
        if flags & 0x01 == 0 {
            track.chunks += 1;
            continue;
        }
        let bytes = std::mem::take(open);
        let identity = crate::log::identity_of_bytes(&bytes, flags & 0x02 == 0);
        track.prefix = FixedBytes::from(crate::log::extend_command_prefix(track.prefix.0, identity.digest));
        published.push(bytes);
        track.chunks = 0;
        if track.nextSeq == challenge.endSeq {
            challenge.status = 2;
            return;
        }
        track.nextSeq += 1;
    }
    track.calldataBytes += U256::from(pieces.len());
}

/// A challenge with nothing set.
fn empty() -> Challenge {
    Challenge {
        challenger: Address::ZERO,
        seq: 0,
        index: 0,
        dueAt: 0,
        postedAt: 0,
        epoch: 0,
        position: 0,
        status: 0,
        bounded: false,
        command: false,
        turn: 0,
        firstSeq: 0,
        endSeq: 0,
        bond: U256::ZERO,
        points: FixedBytes::ZERO,
        startPrefix: FixedBytes::ZERO,
        endPrefix: FixedBytes::ZERO,
    }
}
