use std::sync::{Arc, Mutex};
use std::time::Duration;

use alloy::primitives::{Address, B256};
use alloy::rpc::types::{Filter, Log};
use anyhow::bail;
use tokio::time::{Instant, sleep};

use super::DeadlineSends;
use crate::dispute::chain::{Due, Refusal, Sends, Submits, WHENEVER};

/// How a submission of the fake endpoint fares, by the first byte of its data.
const REFUSED: u8 = 0xee;
const UNSENT: u8 = 0xdd;
const DROPPED: u8 = 0xcc;
const SLOW: u8 = 0xbb;
const REVERTS: u8 = 0xaa;

/// An endpoint whose transactions land `lands_after` after their submission. `taken` holds the nonces of the
/// account's transactions the chain holds, landed or waiting; `pending_nonce` reads the first nonce not taken, as a
/// node counts its pending transactions up to the first gap. The first byte of a send's data says how it fares:
/// refused at its estimate, not sent, sent and then dropped, which frees its nonce, landing three times as slowly, or
/// landing and reverting. While `hold` is set, a submission waits for a permit of `held`. While `lags` is set, the count
/// leaves out the transactions still waiting to land, as an endpoint that has not seen them yet would.
struct Fake {
    lands_after: Duration,
    taken: Mutex<std::collections::BTreeSet<u64>>,
    landed: Mutex<std::collections::BTreeSet<u64>>,
    lags: std::sync::atomic::AtomicBool,
    counted: Mutex<u32>,
    /// Each submission in turn: its data's first byte and its nonce.
    submitted: Mutex<Vec<(u8, Option<u64>)>>,
    submitting: Mutex<bool>,
    held: tokio::sync::Semaphore,
    hold: bool,
}

impl Fake {
    fn new(pending: u64, lands_after: Duration, hold: bool) -> Arc<Self> {
        Arc::new(Self {
            lands_after,
            taken: Mutex::new((0..pending).collect()),
            landed: Mutex::new((0..pending).collect()),
            lags: std::sync::atomic::AtomicBool::new(false),
            counted: Mutex::new(0),
            submitted: Mutex::new(Vec::new()),
            submitting: Mutex::new(false),
            held: tokio::sync::Semaphore::new(0),
            hold,
        })
    }

    fn submitted(&self) -> Vec<(u8, Option<u64>)> {
        self.submitted.lock().unwrap().clone()
    }
}

impl Submits for Arc<Fake> {
    fn sender(&self) -> Address {
        Address::repeat_byte(0x11)
    }

    async fn pending_nonce(&self) -> anyhow::Result<u64> {
        *self.counted.lock().unwrap() += 1;
        let counted = match self.lags.load(std::sync::atomic::Ordering::SeqCst) {
            true => self.landed.lock().unwrap().clone(),
            false => self.taken.lock().unwrap().clone(),
        };
        Ok((0..).find(|nonce| !counted.contains(nonce)).expect("a free nonce"))
    }

    async fn submit(&self, _: Address, data: Vec<u8>, nonce: Option<u64>) -> anyhow::Result<B256> {
        assert!(!std::mem::replace(&mut *self.submitting.lock().unwrap(), true), "two submissions at once");
        if self.hold {
            // A test that gives too few permits fails here, on paused time at once, rather than hanging.
            let permit = tokio::time::timeout(Duration::from_secs(3_600), self.held.acquire()).await;
            permit.expect("a permit to submit within an hour").unwrap().forget();
        }
        *self.submitting.lock().unwrap() = false;
        self.submitted.lock().unwrap().push((data[0], nonce));
        match data[0] {
            REFUSED => return Err(Refusal("the estimate reverts".to_owned()).into()),
            UNSENT => bail!("replay dispute send timed out"),
            _ => {}
        }
        let nonce = nonce.expect("a nonce for every submission");
        assert!(self.taken.lock().unwrap().insert(nonce), "nonce {nonce} sent twice");
        // The hash carries the data's first byte and the nonce, which `landed` reads back.
        let mut hash = [0; 32];
        hash[0] = data[0];
        hash[24..].copy_from_slice(&nonce.to_be_bytes());
        Ok(B256::from(hash))
    }

    async fn landed(&self, hash: B256) -> anyhow::Result<u64> {
        sleep(if hash[0] == SLOW { self.lands_after * 3 } else { self.lands_after }).await;
        let nonce = u64::from_be_bytes(hash[24..].try_into().unwrap());
        if hash[0] == DROPPED {
            // The chain dropped it: its nonce is free again.
            self.taken.lock().unwrap().remove(&nonce);
            bail!("the move's transaction {hash} has not landed");
        }
        self.landed.lock().unwrap().insert(nonce);
        if hash[0] == REVERTS {
            return Err(Refusal(format!("the move's transaction {hash} reverted")).into());
        }
        Ok(nonce)
    }

    async fn logs(&self, _: Filter) -> anyhow::Result<Vec<Log>> {
        Ok(Vec::new())
    }
}

/// Sends `tag` due at `due` through `sends`, as a game's task does.
async fn send(sends: &DeadlineSends<Arc<Fake>>, tag: u8, due: Due) -> anyhow::Result<u64> {
    sends.send(Address::ZERO, vec![tag], due).await
}

/// While one send submits, those waiting go in deadline order, and among sends due together in the order they asked.
#[tokio::test(start_paused = true)]
async fn the_earliest_due_goes_first_whatever_the_order_sends_asked_in() {
    let fake = Fake::new(0, Duration::from_secs(1), true);
    let sends = Arc::new(DeadlineSends::new(fake.clone()));
    let mut tasks = tokio::task::JoinSet::new();
    for (tag, due) in [(1, 50), (2, 300), (3, 100), (4, WHENEVER), (5, 100), (6, 200)] {
        let sends = sends.clone();
        tasks.spawn(async move { send(&sends, tag, due).await });
        // Each asks before the next, the first while none waits.
        sleep(Duration::from_millis(1)).await;
    }
    fake.held.add_permits(6);
    while let Some(sent) = tasks.join_next().await {
        sent.unwrap().unwrap();
    }
    let order: Vec<u8> = fake.submitted().iter().map(|(tag, _)| *tag).collect();
    assert_eq!(order, [1, 3, 5, 6, 2, 4], "the first already submitting, then by deadline, then by asking");
}

/// Sends in flight together each take the next nonce, counted once, and each waits for its own landing while the next
/// is submitted: five land in about the time one takes.
#[tokio::test(start_paused = true)]
async fn sends_in_flight_take_one_nonce_each_and_land_together() {
    let fake = Fake::new(7, Duration::from_secs(120), false);
    let sends = Arc::new(DeadlineSends::new(fake.clone()));
    let start = Instant::now();
    let mut tasks = tokio::task::JoinSet::new();
    for tag in 1..=5 {
        let sends = sends.clone();
        tasks.spawn(async move { send(&sends, tag, 1_000).await });
    }
    while let Some(sent) = tasks.join_next().await {
        sent.unwrap().unwrap();
    }
    let nonces: Vec<Option<u64>> = fake.submitted().iter().map(|(_, nonce)| *nonce).collect();
    assert_eq!(nonces, [Some(7), Some(8), Some(9), Some(10), Some(11)]);
    assert_eq!(*fake.counted.lock().unwrap(), 1, "the nonce counted once, at the first send");
    assert!(start.elapsed() < Duration::from_secs(121), "all landed together: {:?}", start.elapsed());
}

/// A refused estimate takes no nonce, and a transaction that reverts uses its own. A submission that fails otherwise,
/// and a transaction that does not land, leave the next nonce to be counted again, so a dropped transaction's nonce is
/// taken again and leaves no gap.
#[tokio::test(start_paused = true)]
async fn only_a_send_that_went_out_moves_the_nonce_and_a_dropped_one_is_replaced_at_its_own() {
    let fake = Fake::new(3, Duration::from_secs(1), false);
    let sends = DeadlineSends::new(fake.clone());
    send(&sends, 1, 10).await.unwrap();
    assert!(send(&sends, REFUSED, 10).await.is_err());
    send(&sends, 2, 10).await.unwrap();
    assert!(send(&sends, UNSENT, 10).await.is_err());
    send(&sends, 3, 10).await.unwrap();
    assert!(send(&sends, DROPPED, 10).await.is_err());
    send(&sends, 4, 10).await.unwrap();
    assert!(send(&sends, REVERTS, 10).await.is_err());
    send(&sends, 5, 10).await.unwrap();
    let submitted = fake.submitted();
    assert_eq!(
        submitted,
        [
            (1, Some(3)),
            (REFUSED, Some(4)),
            (2, Some(4)),
            (UNSENT, Some(5)),
            (3, Some(5)),
            (DROPPED, Some(6)),
            (4, Some(6)),
            (REVERTS, Some(7)),
            (5, Some(8)),
        ],
        "the refused estimate's nonce reused, the failed send's counted again, the dropped one taken again"
    );
    assert_eq!(*fake.counted.lock().unwrap(), 3, "counted at the first send, after the failed one and the dropped one");
}

/// A nonce found unknown while another send submits stays unknown past that send, so the next counts it again.
#[tokio::test(start_paused = true)]
async fn a_nonce_forgotten_during_a_submission_is_counted_again_after_it() {
    let fake = Fake::new(0, Duration::from_secs(5), true);
    let sends = Arc::new(DeadlineSends::new(fake.clone()));
    fake.held.add_permits(1);
    // The first goes out at nonce 0 and is dropped five seconds on, while the second submits.
    let dropped = tokio::spawn({
        let sends = sends.clone();
        async move { send(&sends, DROPPED, 10).await }
    });
    sleep(Duration::from_secs(1)).await;
    let second = tokio::spawn({
        let sends = sends.clone();
        async move { send(&sends, 2, 10).await }
    });
    sleep(Duration::from_secs(10)).await;
    assert!(dropped.await.unwrap().is_err());
    // One submission each for the second, the third and the fourth.
    fake.held.add_permits(3);
    second.await.unwrap().unwrap();
    send(&sends, 3, 10).await.unwrap();
    send(&sends, 4, 10).await.unwrap();
    let submitted = fake.submitted();
    assert_eq!(
        submitted,
        [(DROPPED, Some(0)), (2, Some(1)), (3, Some(0)), (4, Some(2))],
        "the third takes the dropped nonce again, and the fourth counts again past the second's"
    );
}

/// A transaction dropped below one still in flight: the send that takes the dropped nonce again leaves the one in
/// flight alone, and so does the send after it.
#[tokio::test(start_paused = true)]
async fn a_dropped_nonce_taken_again_skips_the_nonces_still_in_flight() {
    let fake = Fake::new(0, Duration::from_secs(5), false);
    let sends = Arc::new(DeadlineSends::new(fake.clone()));
    let spawn = |tag: u8| {
        let sends = sends.clone();
        tokio::spawn(async move { send(&sends, tag, 10).await })
    };
    // At nonce 0, dropped five seconds on; at nonce 1, landing fifteen seconds on.
    let (dropped, slow) = (spawn(DROPPED), spawn(SLOW));
    sleep(Duration::from_secs(6)).await;
    assert!(dropped.await.unwrap().is_err());
    send(&sends, 3, 10).await.unwrap();
    send(&sends, 4, 10).await.unwrap();
    slow.await.unwrap().unwrap();
    let submitted = fake.submitted();
    assert_eq!(submitted, [(DROPPED, Some(0)), (SLOW, Some(1)), (3, Some(0)), (4, Some(2))], "nonce 1 still in flight");
}

/// An endpoint whose count has not yet seen a transaction still waiting to land: a send after a failed submission
/// counts again and skips the nonce in flight.
#[tokio::test(start_paused = true)]
async fn a_count_that_lags_the_transactions_in_flight_is_skipped_past_them() {
    let fake = Fake::new(0, Duration::from_secs(5), false);
    fake.lags.store(true, std::sync::atomic::Ordering::SeqCst);
    let sends = Arc::new(DeadlineSends::new(fake.clone()));
    let slow = tokio::spawn({
        let sends = sends.clone();
        async move { send(&sends, SLOW, 10).await }
    });
    sleep(Duration::from_millis(1)).await;
    assert!(send(&sends, UNSENT, 10).await.is_err());
    send(&sends, 3, 10).await.unwrap();
    slow.await.unwrap().unwrap();
    assert_eq!(fake.submitted(), [(SLOW, Some(0)), (UNSENT, Some(1)), (3, Some(1))], "nonce 0 still in flight");
}

/// A send dropped while it waits gives up its place, and one dropped while it submits leaves the nonce to be counted
/// again, though one was known before it: neither keeps the others waiting.
#[tokio::test(start_paused = true)]
async fn a_send_dropped_waiting_or_submitting_keeps_no_one_waiting() {
    let fake = Fake::new(0, Duration::from_secs(1), true);
    let sends = Arc::new(DeadlineSends::new(fake.clone()));
    // A first send makes the next nonce known, 1.
    fake.held.add_permits(1);
    send(&sends, 9, 10).await.unwrap();
    let submitting = tokio::spawn({
        let sends = sends.clone();
        async move { send(&sends, 1, 10).await }
    });
    sleep(Duration::from_millis(1)).await;
    let waiting = tokio::spawn({
        let sends = sends.clone();
        async move { send(&sends, 2, 5).await }
    });
    sleep(Duration::from_millis(1)).await;
    waiting.abort();
    submitting.abort();
    let _ = (waiting.await, submitting.await);
    *fake.submitting.lock().unwrap() = false;
    // The chain took the dropped submission's transaction at nonce 1 before the drop.
    fake.taken.lock().unwrap().insert(1);
    fake.held.add_permits(1);
    send(&sends, 3, 10).await.unwrap();
    assert_eq!(fake.submitted(), [(9, Some(0)), (3, Some(2))], "the nonce counted again, past the one taken");
    assert_eq!(*fake.counted.lock().unwrap(), 2, "the dropped submission left the nonce to count again");
}

/// Sixteen challenges at once on a chain where a transaction takes two minutes to land: each opening, then the first
/// move once the opening landed, all within the first move's 30 minutes. One at a time, the same 32 transactions would
/// take 64 minutes.
#[tokio::test(start_paused = true)]
async fn sixteen_challenges_open_and_make_their_first_moves_inside_the_first_moves_time() {
    const MOVE_TIME: Duration = Duration::from_secs(30 * 60);
    let fake = Fake::new(0, Duration::from_secs(120), false);
    let sends = Arc::new(DeadlineSends::new(fake.clone()));
    let start = Instant::now();
    let due = MOVE_TIME.as_secs();
    let mut games = tokio::task::JoinSet::new();
    for game in 0..16u8 {
        let sends = sends.clone();
        games.spawn(async move {
            send(&sends, game, due).await?;
            // The first move is computed once the opening landed, then sent by the same deadline.
            sleep(Duration::from_secs(5)).await;
            send(&sends, game, due).await
        });
    }
    while let Some(played) = games.join_next().await {
        played.unwrap().unwrap();
    }
    assert_eq!(fake.submitted().len(), 32);
    let took = start.elapsed();
    assert!(took < MOVE_TIME, "every first move landed inside the first move's time: {took:?}");
    assert!(took < Duration::from_secs(5 * 60), "in about the time two transactions take: {took:?}");
}
