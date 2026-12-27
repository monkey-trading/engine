//! The watch against a fake contract: it raises `price_challenged` once for each open challenge and resolves it as the
//! challenge ends, a start's read reaches back over every challenge a page a poll, a reorganisation ends what it undid,
//! and a failed read counts nothing.

use std::sync::{Arc, Mutex};

use alloy::primitives::{Address, B256};

use super::*;
use crate::test_support::{Alert, capture_alerts_and_resolutions};
use crate::vote::chain::{Opening, Quote};

const CONTRACT: Address = Address::repeat_byte(0xaa);

/// The contract's challenges, by id from 1, whether the next challenge read fails, and the challenges as the final block
/// holds them, the latest's when `None`.
#[derive(Default)]
struct World {
    challenges: Vec<Challenge>,
    fail: bool,
    finals: Option<Vec<Challenge>>,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<World>>);

/// A block: the latest, or the final one.
struct Block(Arc<Mutex<World>>, bool);

impl Pin for Fake {
    type Block<'a> = Block;

    async fn latest(&self) -> anyhow::Result<Block> {
        Ok(Block(self.0.clone(), false))
    }

    async fn finalized(&self) -> anyhow::Result<Block> {
        Ok(Block(self.0.clone(), true))
    }
}

impl Block {
    fn challenges(&self, world: &World) -> Vec<Challenge> {
        match (self.1, &world.finals) {
            (true, Some(finals)) => finals.clone(),
            _ => world.challenges.clone(),
        }
    }
}

impl Reads for Block {
    async fn count(&self, _: Address) -> anyhow::Result<u64> {
        let world = self.0.lock().unwrap();
        Ok(self.challenges(&world).len() as u64)
    }

    async fn challenge(&self, contract: Address, id: u64) -> anyhow::Result<Challenge> {
        assert_eq!(contract, CONTRACT);
        let mut world = self.0.lock().unwrap();
        anyhow::ensure!(!std::mem::take(&mut world.fail), "no quorum on the read");
        // The contract answers an id it holds no challenge at with an empty one.
        Ok(self.challenges(&world).get(id as usize - 1).cloned().unwrap_or_default())
    }
}

impl Fake {
    /// Opens a challenge of the checkpoint at `seq` by `challenger`, returning its id.
    fn open(&self, seq: u64, challenger: u8) -> u64 {
        let mut world = self.0.lock().unwrap();
        world.challenges.push(challenge(seq, challenger));
        world.challenges.len() as u64
    }

    /// Resolves challenge `id` with `outcome`, or closes it when `outcome` is `None`.
    fn end(&self, id: u64, outcome: Option<u8>) {
        let opening = &mut self.0.lock().unwrap().challenges[id as usize - 1].opening;
        (opening.status, opening.outcome, opening.quorum) = match outcome {
            Some(outcome) => (RESOLVED, outcome, true),
            None => (CLOSED, 0, false),
        };
    }
}

/// An open challenge of the coinbase quote under the checkpoint at `seq`, by `challenger`.
fn challenge(seq: u64, challenger: u8) -> Challenge {
    Challenge {
        opening: Opening {
            challenger: Address::repeat_byte(challenger),
            checkpointSeq: seq,
            status: OPEN,
            subject: B256::from(U256::from(seq)),
            commitEnds: 43_200,
            revealEnds: 86_400,
            ..Opening::default()
        },
        quote: Quote { seq: seq - 1, market: 1, source: "coinbase".into(), ..Quote::default() },
        ..Challenge::default()
    }
}

fn watch(fake: &Fake) -> Watch<Fake> {
    Watch::new(fake.clone(), CONTRACT, Duration::from_secs(1))
}

/// Every alert waiting on `rx`.
fn drain(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Alert>) -> Vec<Alert> {
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

#[tokio::test]
async fn an_open_challenge_is_raised_once_and_resolved_when_the_vote_ends() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let fake = Fake::default();
    let mut watch = watch(&fake);
    watch.step().await.unwrap();
    assert!(drain(&mut alerts).is_empty(), "nothing open, nothing raised");
    let upheld = fake.open(40, 0xc1);
    let rejected = fake.open(41, 0xc2);
    watch.step().await.unwrap();
    let raised = drain(&mut alerts);
    assert_eq!(raised.len(), 2, "{raised:?}");
    assert_eq!(raised[0]["alert"], "price_challenged");
    assert_eq!((raised[0]["challenge"].as_str(), raised[0]["seq"].as_str()), ("1", "40"));
    assert!(raised[0]["message"].contains("\"coinbase\" quote of market 1 at seq 39"), "{}", raised[0]["message"]);
    watch.step().await.unwrap();
    assert!(drain(&mut alerts).is_empty(), "an open challenge is raised once");
    fake.end(upheld, Some(UPHELD));
    fake.end(rejected, Some(REJECTED));
    watch.step().await.unwrap();
    let resolved = drain(&mut resolutions);
    assert_eq!(resolved.len(), 2, "{resolved:?}");
    assert!(crate::alerts::resolution::ends_episode(&raised[0], &resolved[0]), "the resolve ends the raise's episode");
    assert!(crate::alerts::resolution::ends_episode(&raised[1], &resolved[1]), "the resolve ends the raise's episode");
    assert!(resolved[0]["message"].contains("upheld"), "{}", resolved[0]["message"]);
    assert!(resolved[1]["message"].contains("rejected"), "{}", resolved[1]["message"]);
    watch.step().await.unwrap();
    assert!(drain(&mut alerts).is_empty() && drain(&mut resolutions).is_empty(), "nothing more");
}

#[tokio::test]
async fn a_start_reaches_back_over_every_challenge_a_page_a_poll() {
    let (_guard, mut alerts, _resolutions) = capture_alerts_and_resolutions();
    let fake = Fake::default();
    for seq in 1..=300 {
        let id = fake.open(seq + 1, 0xc1);
        if ![1, 100, 290].contains(&id) {
            fake.end(id, Some(REJECTED));
        }
    }
    let mut watch = watch(&fake);
    let mut raised = Vec::new();
    for _ in 0..6 {
        watch.step().await.unwrap();
        raised.push(drain(&mut alerts).iter().map(|alert| alert["challenge"].clone()).collect::<Vec<_>>());
    }
    // 237 to 300, then 173 to 236, 109 to 172, 45 to 108 and 1 to 44.
    assert_eq!(raised, [vec!["290"], vec![], vec![], vec!["100"], vec!["1"], vec![]]);
    fake.open(500, 0xc1);
    watch.step().await.unwrap();
    assert_eq!(drain(&mut alerts)[0]["challenge"], "301", "a new challenge is read once the start's read is done");
}

#[tokio::test]
async fn a_reorganisation_ends_what_it_undid_and_raises_what_it_put_in_its_place() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let fake = Fake::default();
    fake.open(40, 0xc1);
    fake.open(41, 0xc1);
    let mut watch = watch(&fake);
    watch.step().await.unwrap();
    let raised = drain(&mut alerts);
    // Another challenger's challenge lands at id 1, and id 2 is undone.
    fake.0.lock().unwrap().challenges = vec![challenge(40, 0xc2)];
    watch.step().await.unwrap();
    let resolved = drain(&mut resolutions);
    assert_eq!(resolved.len(), 2, "{resolved:?}");
    for resolve in &resolved {
        // A start's read goes from the newest down.
        let raise = raised.iter().find(|raise| raise["challenge"] == resolve["challenge"]).expect("raised before");
        assert!(crate::alerts::resolution::ends_episode(raise, resolve), "{raise:?} {resolve:?}");
        assert!(resolve["message"].contains("reorganisation"), "{}", resolve["message"]);
    }
    let again = drain(&mut alerts);
    assert_eq!(again.len(), 1, "{again:?}");
    assert_eq!(again[0]["challenge"], "1");
}

#[tokio::test]
async fn a_failed_read_counts_nothing_and_is_made_again() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let fake = Fake::default();
    let id = fake.open(40, 0xc1);
    let mut watch = watch(&fake);
    fake.0.lock().unwrap().fail = true;
    assert!(watch.step().await.is_err());
    assert!(drain(&mut alerts).is_empty());
    watch.step().await.unwrap();
    assert_eq!(drain(&mut alerts).len(), 1, "the start's read made again");
    fake.end(id, None);
    fake.0.lock().unwrap().fail = true;
    assert!(watch.step().await.is_err());
    assert!(drain(&mut resolutions).is_empty(), "a failed read resolves nothing");
    watch.step().await.unwrap();
    let resolved = drain(&mut resolutions);
    assert!(resolved[0]["message"].contains("closed"), "{}", resolved[0]["message"]);
}

#[tokio::test]
async fn a_challenge_that_ended_while_the_node_was_down_is_resolved_at_the_start() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let fake = Fake::default();
    let id = fake.open(40, 0xc1);
    watch(&fake).step().await.unwrap();
    let raised = drain(&mut alerts);
    // The node stops, and the vote ends while it is down.
    fake.end(id, Some(REJECTED));
    let mut restarted = watch(&fake);
    restarted.step().await.unwrap();
    let resolved = drain(&mut resolutions);
    assert_eq!(resolved.len(), 1, "{resolved:?}");
    assert!(crate::alerts::resolution::ends_episode(&raised[0], &resolved[0]), "the earlier run's episode ends");
    assert!(drain(&mut alerts).is_empty(), "nothing raised for an ended challenge");
    restarted.step().await.unwrap();
    assert!(drain(&mut resolutions).is_empty(), "and it is resolved once");
}

#[tokio::test]
async fn an_end_a_reorganisation_undoes_before_it_is_final_raises_the_alert_again() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let fake = Fake::default();
    let id = fake.open(40, 0xc1);
    let mut watch = watch(&fake);
    watch.step().await.unwrap();
    assert_eq!(drain(&mut alerts).len(), 1);
    // The vote resolves at the latest block, while the final block still shows it open.
    let open = fake.0.lock().unwrap().challenges.clone();
    fake.0.lock().unwrap().finals = Some(open.clone());
    fake.end(id, Some(REJECTED));
    watch.step().await.unwrap();
    assert_eq!(drain(&mut resolutions).len(), 1, "the end resolves the alert");
    watch.step().await.unwrap();
    assert!(drain(&mut resolutions).is_empty() && drain(&mut alerts).is_empty(), "a held end logs nothing again");
    assert!(watch.ending.contains_key(&id), "and is read again until it is final");
    // A reorganisation drops the resolution: the challenge is open again and holds the checkpoint again.
    fake.0.lock().unwrap().challenges = open;
    watch.step().await.unwrap();
    let again = drain(&mut alerts);
    assert_eq!(again.len(), 1, "{again:?}");
    assert_eq!(again[0]["challenge"], "1");
    // It ends again, and once the final block shows that, the end is forgotten.
    fake.end(id, Some(REJECTED));
    fake.0.lock().unwrap().finals = None;
    watch.step().await.unwrap();
    assert_eq!(drain(&mut resolutions).len(), 1);
    assert!(watch.ending.is_empty(), "a final end is not read again");
}
