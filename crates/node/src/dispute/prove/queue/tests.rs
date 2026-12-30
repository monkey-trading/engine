use std::sync::atomic::{AtomicUsize, Ordering};

use alloy::primitives::keccak256;
use tokio::sync::Notify;

use super::*;

/// The program every test asks for.
const PROGRAM: B256 = B256::repeat_byte(0x9a);
/// A first byte of a statement whose first proof fails and whose later proofs succeed, and one whose proof's task
/// panics.
const FAILS_FIRST: u8 = 0xf0;
const PANICS: u8 = 0xf1;

/// A backend whose proofs each wait until the test lets them finish. It records the order the proofs started in, each
/// one's time limit, and how often it was asked for its programs.
#[derive(Default)]
struct Held {
    started: Mutex<Vec<(u8, Limit)>>,
    finish: Notify,
    proving: AtomicUsize,
    most_at_once: AtomicUsize,
    asked_programs: AtomicUsize,
}

/// The backend the queue holds: the test's `Held`, shared with each proof's task.
struct Fake(Arc<Held>);

impl Backend for Fake {
    fn programs(&self) -> BoxFuture<'_, anyhow::Result<Vec<B256>>> {
        self.0.asked_programs.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(vec![PROGRAM]) })
    }

    fn prove(&self, step: Arc<Step>, program: B256, limit: Limit) -> BoxFuture<'static, anyhow::Result<Proof>> {
        assert_eq!(program, PROGRAM, "the program asked for");
        let first = step.statement[0];
        let attempt = {
            let mut started = self.0.started.lock().unwrap();
            started.push((first, limit));
            started.iter().filter(|(started, _)| *started == first).count()
        };
        let proving = self.0.proving.fetch_add(1, Ordering::SeqCst) + 1;
        self.0.most_at_once.fetch_max(proving, Ordering::SeqCst);
        let held = Arc::clone(&self.0);
        Box::pin(async move {
            held.finish.notified().await;
            held.proving.fetch_sub(1, Ordering::SeqCst);
            match first {
                FAILS_FIRST if attempt == 1 => anyhow::bail!("the prover ran out of memory"),
                PANICS => panic!("the prover's task panicked"),
                _ => Ok(Proof { statement: step.statement.clone(), transcript: Vec::new(), queries: Vec::new() }),
            }
        })
    }
}

/// Returns a backend and a queue over it that makes `at_once` proofs at a time.
fn queue(at_once: usize) -> (Arc<Held>, Arc<Queue>) {
    let held = Arc::new(Held::default());
    (Arc::clone(&held), Arc::new(Queue::new(Arc::new(Fake(held)), at_once)))
}

/// Returns the step whose statement starts with `first`, and the statement's hash.
fn step(first: u8) -> (B256, Arc<Step>) {
    let statement = vec![first; 576];
    (keccak256(&statement), Arc::new(Step { input: vec![first], statement }))
}

/// Asks `queue` at the chain's time `now` for the proof of the step starting with `first`, whose window closes at
/// `deadline`.
fn ask_at(queue: &Arc<Queue>, first: u8, deadline: u64, now: u64) -> Status {
    let (hash, step) = step(first);
    queue.proof(Ask { hash, step: &step, program: PROGRAM, deadline, keep_until: deadline + 3_600 }, now)
}

/// Asks in the same way as `ask_at`, at time 100.
fn ask(queue: &Arc<Queue>, first: u8, deadline: u64) -> Status {
    ask_at(queue, first, deadline, 100)
}

/// Returns the first bytes of the proofs started so far, in order.
fn started(held: &Held) -> Vec<u8> {
    held.started.lock().unwrap().iter().map(|(first, _)| *first).collect()
}

/// Lets the running proofs finish and the queue start the next. The tasks run first to where they wait, and again once
/// told to finish.
async fn finish_running(held: &Held) {
    settle().await;
    held.finish.notify_waiters();
    settle().await;
}

/// Lets every task that can run, run.
async fn settle() {
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
}

/// With one proof at a time, those waiting run by their proof windows, the one closing first first, whatever order
/// they were asked for in. A proof waiting reads as waiting, and one being made as proving.
#[tokio::test]
async fn proofs_waiting_together_run_by_the_window_that_closes_first() {
    let (held, queue) = queue(1);
    assert!(matches!(ask(&queue, 1, 900), Status::Proving));
    settle().await;
    assert!(matches!(ask(&queue, 2, 800), Status::Waiting));
    assert!(matches!(ask(&queue, 3, 700), Status::Waiting));
    assert_eq!(started(&held), [1], "one at a time");
    finish_running(&held).await;
    finish_running(&held).await;
    finish_running(&held).await;
    assert_eq!(started(&held), [1, 3, 2], "the window closing first runs first");
    assert!(matches!(ask(&queue, 2, 800), Status::Ready(proof) if proof.statement[0] == 2));
    assert_eq!(held.most_at_once.load(Ordering::SeqCst), 1);
}

/// Two games asking for the proof of one statement get one proof. It is ordered by the earlier of their windows while
/// that window is open, and its time limit is the later window's, so the game whose window closes later is served
/// after the earlier window has closed. The clock is paused, so the time limit reads exactly.
#[tokio::test(start_paused = true)]
async fn a_shared_proof_is_ordered_by_its_earliest_open_window_and_limited_by_its_latest() {
    let start = Instant::now();
    let (held, shared) = queue(1);
    ask(&shared, 1, 900);
    ask(&shared, 2, 800);
    ask(&shared, 3, 850);
    // A second game narrowed to the statement starting with 3, with an earlier deadline than the one starting with 2.
    ask(&shared, 3, 600);
    finish_running(&held).await;
    finish_running(&held).await;
    finish_running(&held).await;
    assert_eq!(started(&held), [1, 3, 2], "statement 3 once, moved up by its earlier deadline");
    let limit = *held.started.lock().unwrap()[1].1.borrow();
    assert_eq!(limit - start, Duration::from_secs(850 - 100), "limited by the later window, not the earlier");
    // A window that has closed no longer orders the proof. At 700, statement 5's window that closed at 600 gives way
    // to its other game's, which closes at 1,000, after statement 6's at 900.
    let (later, again) = queue(1);
    ask_at(&again, 4, 2_000, 700);
    ask_at(&again, 5, 600, 100);
    ask_at(&again, 6, 900, 700);
    ask_at(&again, 5, 1_000, 700);
    finish_running(&later).await;
    finish_running(&later).await;
    finish_running(&later).await;
    assert_eq!(started(&later), [4, 6, 5], "statement 5 runs by its open window, after 6");
}

/// A proof that ends hands the prover to the waiting proof whose earliest open window closes first, read at the time
/// it ends. A window that closed since the latest ask orders nothing, and a proof whose windows have all closed goes
/// after every proof with a window still open. The clock is paused, so the chain's time reads exactly.
#[tokio::test(start_paused = true)]
async fn a_proof_that_ends_starts_the_proof_whose_open_window_closes_first() {
    let (held, queue) = queue(1);
    ask_at(&queue, 1, 2_000, 100);
    settle().await;
    // Statement 5 is shared by a game whose window closes at 600 and one whose window closes at 1,000.
    ask_at(&queue, 5, 600, 100);
    ask_at(&queue, 5, 1_000, 100);
    ask_at(&queue, 6, 800, 100);
    // Statement 7's one window closes at 300.
    ask_at(&queue, 7, 300, 100);
    // The proof running ends at about 700 by the chain's time, with no ask since 100.
    tokio::time::advance(Duration::from_secs(600)).await;
    finish_running(&held).await;
    finish_running(&held).await;
    finish_running(&held).await;
    assert_eq!(started(&held), [1, 6, 5, 7], "by the windows open at 700, then the proof with none open");
}

/// A game that asks for a proof already being made, with a later window, moves the proof's limit to that window, so
/// the proof is not cut short at the earlier one.
#[tokio::test(start_paused = true)]
async fn a_later_window_moves_the_limit_of_a_proof_being_made() {
    let start = Instant::now();
    let (held, queue) = queue(1);
    ask_at(&queue, 1, 700, 100);
    settle().await;
    let limit = held.started.lock().unwrap()[0].1.clone();
    assert_eq!(*limit.borrow() - start, Duration::from_secs(600));
    ask_at(&queue, 1, 2_500, 100);
    assert_eq!(*limit.borrow() - start, Duration::from_secs(2_400), "moved to the later window");
}

/// A proof that an ask starts reads as being made at once, so a first ask late in the window is not reported as
/// waiting for the prover.
#[tokio::test]
async fn a_proof_started_by_its_ask_reads_as_being_made() {
    let (_, queue) = queue(1);
    assert!(matches!(ask(&queue, 1, 900), Status::Proving), "started by the ask");
    assert!(matches!(ask(&queue, 2, 900), Status::Waiting), "behind it");
}

/// Up to `at_once` proofs run together.
#[tokio::test]
async fn up_to_at_once_proofs_run_together() {
    let (held, queue) = queue(2);
    for first in 1..=3 {
        ask(&queue, first, 900);
    }
    settle().await;
    assert_eq!(held.most_at_once.load(Ordering::SeqCst), 2);
    finish_running(&held).await;
    finish_running(&held).await;
    assert_eq!(started(&held).len(), 3);
}

/// A failed proof is made again once `RETRY` has passed, and reads as failed at every ask, while the retry waits and
/// while it runs. Once an attempt succeeds, the proof reads as ready with that attempt's proof, and no further attempt
/// starts. A proof whose task panics reads as failed too, rather than waiting for ever.
#[tokio::test(start_paused = true)]
async fn a_failed_proof_reads_as_failed_across_its_retries_until_one_succeeds() {
    let (held, queue) = queue(1);
    ask(&queue, FAILS_FIRST, 900);
    finish_running(&held).await;
    assert!(matches!(ask(&queue, FAILS_FIRST, 900), Status::Failed(error) if error.contains("out of memory")));
    tokio::time::advance(RETRY - Duration::from_secs(1)).await;
    assert!(matches!(ask(&queue, FAILS_FIRST, 900), Status::Failed(_)), "within its wait");
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(matches!(ask(&queue, FAILS_FIRST, 900), Status::Failed(_)), "made again, still failed until it succeeds");
    settle().await;
    assert_eq!(started(&held), [FAILS_FIRST, FAILS_FIRST]);
    assert!(matches!(ask(&queue, FAILS_FIRST, 900), Status::Failed(_)), "while the retry runs");
    finish_running(&held).await;
    let ready = ask(&queue, FAILS_FIRST, 900);
    assert!(matches!(ready, Status::Ready(proof) if proof.statement[0] == FAILS_FIRST), "the retry succeeded");
    tokio::time::advance(RETRY).await;
    assert!(matches!(ask(&queue, FAILS_FIRST, 900), Status::Ready(_)), "still ready once a retry would be due");
    settle().await;
    assert_eq!(started(&held), [FAILS_FIRST, FAILS_FIRST], "no third attempt");
    ask(&queue, PANICS, 900);
    finish_running(&held).await;
    assert!(matches!(ask(&queue, PANICS, 900), Status::Failed(error) if error.contains("without a result")));
}

/// A proof is forgotten once its game no longer needs it, so a later ask makes it again; one still needed is kept.
#[tokio::test]
async fn a_proof_is_forgotten_once_its_game_no_longer_needs_it() {
    let (held, queue) = queue(1);
    let (hash, step) = step(1);
    let ask = || Ask { hash, step: &step, program: PROGRAM, deadline: 900, keep_until: 1_000 };
    queue.proof(ask(), 100);
    finish_running(&held).await;
    assert!(matches!(queue.proof(ask(), 1_000), Status::Ready(_)), "needed until 1,000");
    assert!(matches!(queue.proof(ask(), 1_001), Status::Proving), "forgotten, so made again");
    settle().await;
    assert_eq!(started(&held), [1, 1]);
}

/// The backend's programs are asked for once, however often the queue is.
#[tokio::test]
async fn the_backends_programs_are_asked_for_once() {
    let (held, queue) = queue(1);
    assert_eq!(queue.programs().await.unwrap(), [PROGRAM]);
    assert_eq!(queue.programs().await.unwrap(), [PROGRAM]);
    assert_eq!(held.asked_programs.load(Ordering::SeqCst), 1);
}
