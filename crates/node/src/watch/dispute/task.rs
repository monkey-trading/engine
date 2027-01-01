//! Runs the watcher's disputes on a task of their own. A long replay or a send waiting to land therefore holds neither
//! following nor judging. The main loop hands the task what each poll found, and the task plays from the newest.

use std::path::PathBuf;

use alloy::primitives::B256;
use tokio::sync::watch;
use tracing::{error, warn};

use crate::custody::{BlockRef, WatchReader};
use crate::watch::dispute::Disputes;

/// What a poll of the main loop found: the agreed block, its time and the final block then, the postings the judge
/// finds differ, and the copy the follower holds.
#[derive(Clone, Debug)]
pub(crate) struct Poll {
    pub observed: (BlockRef, u64, Option<BlockRef>),
    pub differs: Vec<(u64, B256)>,
    pub copy: Option<PathBuf>,
}

/// What the task runs for each poll: the watcher's disputes with their reader, or a test's stand-in.
trait Player: Send + 'static {
    /// Brings the states up to the copy in `poll`. After a start, this can take hours.
    /// Error cases:
    /// - the follower failed in a way no later pass mends, which stops the task
    fn follow(&mut self, poll: &Poll) -> impl Future<Output = anyhow::Result<()>> + Send;

    /// Plays `poll` from the states as they stand.
    fn play(&mut self, poll: Poll) -> impl Future<Output = ()> + Send;

    /// Returns why the disputes are failing, for the watcher's status, or none while they work.
    fn failing(&self) -> Option<String> {
        None
    }
}

/// The watcher's disputes, and the reader they read the chain through.
struct Watched {
    disputes: Disputes,
    reader: WatchReader,
}

impl Player for Watched {
    async fn follow(&mut self, poll: &Poll) -> anyhow::Result<()> {
        let copy = self.disputes.copy_for(poll.copy.clone());
        self.disputes.follow(&copy).await
    }

    async fn play(&mut self, Poll { observed, differs, copy }: Poll) {
        // The reader admits its providers before it reads, as the main loop's does at each observation.
        if let Err(e) = self.reader.admit().await {
            warn!("the replay disputes' custody quorum admits no provider: {e:#}");
            self.disputes.poll_failed = Some(format!("the custody quorum admits no provider: {e:#}"));
            return;
        }
        // The states followed the copy before this poll was taken, so the play acts on the chain as it is now.
        self.disputes.play(&self.reader, observed, &differs, copy).await;
    }

    fn failing(&self) -> Option<String> {
        self.disputes.failing()
    }
}

/// Why the disputes are failing before the task's first follow has brought the states up to the copy.
const CATCHING_UP: &str = "the replay dispute's states are catching up with the copy";

/// The handle of the disputes' task.
pub(crate) struct DisputeTask {
    polls: watch::Sender<Option<Poll>>,
    /// Why the disputes are failing, as the task last found after a follow or a play. It starts as `CATCHING_UP`, since
    /// the task plays nothing until its first follow, which can take hours after a start.
    failing: watch::Receiver<Option<String>>,
    task: tokio::task::JoinHandle<()>,
}

impl DisputeTask {
    /// Starts `disputes` on a task of their own, reading the chain through `reader`. The task plays a poll each time
    /// the main loop hands it one, from the newest one handed, and skips those handed while it played.
    pub(crate) fn spawn(disputes: Disputes, reader: WatchReader) -> Self {
        Self::playing(Watched { disputes, reader })
    }

    /// Starts `player` on a task of its own. The task first brings the states up to the copy, which can take hours after
    /// a start. It then plays the newest poll handed meanwhile, from the states as they stand. That poll's block and time
    /// are the chain's as it is now. A follower that fails for good ends the task, so the watcher stops.
    fn playing(mut player: impl Player) -> Self {
        let (polls, mut handed) = watch::channel(None::<Poll>);
        let (failed, failing) = watch::channel(Some(CATCHING_UP.to_owned()));
        let task = tokio::spawn(async move {
            while handed.changed().await.is_ok() {
                let Some(poll) = handed.borrow_and_update().clone() else { continue };
                if let Err(e) = player.follow(&poll).await {
                    error!("the watcher's replay disputes stop: {e:#}");
                    return;
                }
                failed.send_replace(player.failing());
                let Some(poll) = handed.borrow_and_update().clone() else { continue };
                player.play(poll).await;
                failed.send_replace(player.failing());
            }
        });
        Self { polls, failing, task }
    }

    /// Checks that the task still runs.
    /// Error cases:
    /// - the task has stopped, as after a panic: no dispute would be played, so the watcher stops
    pub(crate) fn running(&self) -> anyhow::Result<()> {
        anyhow::ensure!(!self.task.is_finished(), "the watcher's replay disputes stopped: no dispute is played");
        Ok(())
    }

    /// Returns why the disputes are failing, for the watcher's status, or none while they work, as the task last found.
    pub(crate) fn failing(&self) -> Option<String> {
        self.failing.borrow().clone()
    }

    /// Hands the task what this poll found.
    /// Error cases:
    /// - as `running`
    pub(crate) fn hand(&self, poll: Poll) -> anyhow::Result<()> {
        self.running()?;
        self.polls.send_replace(Some(poll));
        Ok(())
    }

    /// Takes back the poll last handed, as after a failed observation of the chain: its block and time no longer stand,
    /// so the task plays nothing until the main loop hands it another.
    pub(crate) fn withdraw(&self) {
        self.polls.send_replace(None);
    }
}

impl Drop for DisputeTask {
    /// Ends the task with the watcher: dropping its disputes stops a follower's pass under way, so the process exits.
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::sync::{mpsc, oneshot};

    use super::*;

    /// A long first follow, as after a start, leaves the task to play the newest poll handed meanwhile, and only that.
    #[tokio::test]
    async fn a_long_follow_plays_the_newest_poll() {
        let (started, following) = oneshot::channel();
        let (release, gate) = oneshot::channel();
        let (played, mut plays) = mpsc::unbounded_channel();
        let task = DisputeTask::playing(Slow { first: Some((started, gate)), played });
        task.hand(poll(1)).unwrap();
        following.await.unwrap();
        task.hand(poll(2)).unwrap();
        task.hand(poll(3)).unwrap();
        release.send(()).unwrap();
        assert_eq!(plays.recv().await, Some(3), "the newest poll played");
        let more = tokio::time::timeout(Duration::from_millis(200), plays.recv()).await;
        assert!(more.is_err(), "no poll played twice: {more:?}");
    }

    /// A task that stopped, as after a panic, fails its checks, so the watcher stops.
    #[tokio::test]
    async fn a_stopped_task_fails_its_checks() {
        let task = DisputeTask::playing(Panics);
        task.running().unwrap();
        task.hand(poll(1)).unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while task.running().is_ok() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the task stops");
        assert!(task.hand(poll(2)).is_err());
    }

    /// A follower that fails for good, as one whose thread panicked, ends the task, so the watcher stops.
    #[tokio::test]
    async fn a_follower_that_fails_for_good_stops_the_task() {
        let task = DisputeTask::playing(Fails);
        task.hand(poll(1)).unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while task.running().is_ok() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the task stops");
        assert!(task.hand(poll(2)).is_err());
    }

    /// A poll taken back while the task follows, as after a failed observation of the chain, is not played once the
    /// follow ends. The next poll handed is.
    #[tokio::test]
    async fn a_poll_taken_back_during_a_follow_is_not_played() {
        let (started, following) = oneshot::channel();
        let (release, gate) = oneshot::channel();
        let (played, mut plays) = mpsc::unbounded_channel();
        let task = DisputeTask::playing(Slow { first: Some((started, gate)), played });
        task.hand(poll(1)).unwrap();
        following.await.unwrap();
        task.withdraw();
        release.send(()).unwrap();
        let none = tokio::time::timeout(Duration::from_millis(200), plays.recv()).await;
        assert!(none.is_err(), "the poll taken back is not played: {none:?}");
        task.hand(poll(2)).unwrap();
        assert_eq!(plays.recv().await, Some(2), "the next poll handed is played");
    }

    /// The handle reports the disputes as catching up until the first follow ends. After that, it reports why they
    /// fail as the task found after it last played, for the watcher's status.
    #[tokio::test]
    async fn the_handle_reports_why_the_disputes_fail() {
        let (started, following) = oneshot::channel();
        let (release, gate) = oneshot::channel();
        let task = DisputeTask::playing(Failing { first: Some((started, gate)), played: false });
        assert_eq!(task.failing().as_deref(), Some(CATCHING_UP), "nothing followed yet");
        task.hand(poll(1)).unwrap();
        following.await.unwrap();
        assert_eq!(task.failing().as_deref(), Some(CATCHING_UP), "the first follow is under way");
        release.send(()).unwrap();
        let reported = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(why) = task.failing().filter(|why| why != CATCHING_UP) {
                    return why;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the failure is reported");
        assert_eq!(reported, "the last poll failed", "the report after the play");
    }

    /// A poll whose custody quorum admits no provider fails the dispute check, as the play reports it.
    #[tokio::test]
    async fn a_quorum_that_admits_no_provider_fails_the_dispute_check() {
        use crate::watch::dispute::reads::tests::{disputes, unreachable_reader};
        let mut watched = Watched { disputes: disputes(), reader: unreachable_reader() };
        assert_eq!(watched.failing(), None);
        watched.play(poll(1)).await;
        let why = watched.failing().expect("the play failed");
        assert!(why.contains("custody quorum"), "{why}");
    }

    /// Dropping the handle ends the task, and with it the player.
    #[tokio::test]
    async fn dropping_the_handle_ends_the_task() {
        let (held, mut dropped) = mpsc::unbounded_channel::<u64>();
        let task = DisputeTask::playing(Stalls { _held: held });
        task.hand(poll(1)).unwrap();
        drop(task);
        let ended = tokio::time::timeout(Duration::from_secs(10), dropped.recv()).await;
        assert_eq!(ended.expect("the player drops"), None);
    }

    // ── Helpers ──

    /// Returns a poll at the block numbered `time`, at `time`.
    fn poll(time: u64) -> Poll {
        Poll { observed: (BlockRef { number: time, hash: B256::ZERO }, time, None), differs: Vec::new(), copy: None }
    }

    /// A player whose first follow says it started, then waits to be released. It reports the time of each poll it
    /// plays.
    struct Slow {
        first: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
        played: mpsc::UnboundedSender<u64>,
    }

    impl Player for Slow {
        async fn follow(&mut self, _: &Poll) -> anyhow::Result<()> {
            if let Some((started, gate)) = self.first.take() {
                started.send(()).unwrap();
                gate.await.unwrap();
            }
            Ok(())
        }

        async fn play(&mut self, poll: Poll) {
            self.played.send(poll.observed.1).unwrap();
        }
    }

    /// A player whose first follow says it started and then waits to be released, and whose disputes fail once it
    /// has played.
    struct Failing {
        first: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
        played: bool,
    }

    impl Player for Failing {
        async fn follow(&mut self, _: &Poll) -> anyhow::Result<()> {
            if let Some((started, gate)) = self.first.take() {
                started.send(()).unwrap();
                gate.await.unwrap();
            }
            Ok(())
        }

        async fn play(&mut self, _: Poll) {
            self.played = true;
        }

        fn failing(&self) -> Option<String> {
            self.played.then(|| "the last poll failed".to_owned())
        }
    }

    /// A player that panics as it follows.
    struct Panics;

    impl Player for Panics {
        async fn follow(&mut self, _: &Poll) -> anyhow::Result<()> {
            panic!("a test player's panic");
        }

        async fn play(&mut self, _: Poll) {}
    }

    /// A player whose follower fails for good.
    struct Fails;

    impl Player for Fails {
        async fn follow(&mut self, _: &Poll) -> anyhow::Result<()> {
            anyhow::bail!("the follower's thread panicked")
        }

        async fn play(&mut self, _: Poll) {
            panic!("no poll plays once the follower failed");
        }
    }

    /// A player whose follow never ends. It holds a sender, which closes once the player drops.
    struct Stalls {
        _held: mpsc::UnboundedSender<u64>,
    }

    impl Player for Stalls {
        async fn follow(&mut self, _: &Poll) -> anyhow::Result<()> {
            std::future::pending::<()>().await;
            Ok(())
        }

        async fn play(&mut self, _: Poll) {}
    }
}
