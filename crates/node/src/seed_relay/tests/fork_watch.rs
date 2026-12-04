//! The fork watch: a scheduled Ethereum fork the relay does not accept warns, then escalates, and resolves once the
//! relay accepts it or the schedule no longer names it.

use super::*;

/// The beacon node's fork schedule, or the message its read fails with, and the fork versions the relay has come to
/// accept beyond the ones it was deployed with.
pub(super) struct ForkFakes {
    schedule: Mutex<Vec<ScheduledFork>>,
    error: Mutex<Option<String>>,
    relay_error: Mutex<Option<String>>,
    accepted: Mutex<Vec<[u8; 4]>>,
    /// How many times the relay was asked about a version it was not deployed with, and whether it never answers.
    asked: Mutex<usize>,
    hang: Mutex<bool>,
}

impl Default for ForkFakes {
    fn default() -> Self {
        let schedule = Mutex::new(vec![ScheduledFork { version: FULU, epoch: 0 }]);
        Self {
            schedule,
            error: Mutex::new(None),
            relay_error: Mutex::new(None),
            accepted: Mutex::new(Vec::new()),
            asked: Mutex::new(0),
            hang: Mutex::new(false),
        }
    }
}

impl ForkFakes {
    pub(super) fn read(&self) -> anyhow::Result<Vec<ScheduledFork>> {
        match self.error.lock().unwrap().clone() {
            Some(message) => anyhow::bail!(message),
            None => Ok(self.schedule.lock().unwrap().clone()),
        }
    }

    pub(super) async fn ask(&self, version: [u8; 4]) -> anyhow::Result<bool> {
        *self.asked.lock().unwrap() += 1;
        if *self.hang.lock().unwrap() {
            std::future::pending::<()>().await;
        }
        match self.relay_error.lock().unwrap().clone() {
            Some(message) => anyhow::bail!(message),
            None => Ok(self.accepted.lock().unwrap().contains(&version)),
        }
    }
}

impl Fake {
    /// The relay now accepts fork `version`.
    fn accept(&self, version: [u8; 4]) {
        self.watch.accepted.lock().unwrap().push(version);
    }
}

use crate::seed_relay::fork_watch::UNREADABLE_AFTER;

const NEXT: [u8; 4] = [8, 0, 0, 0];
const DAY: u64 = 24 * 60 * 60;

/// A fork of `version` activating `secs` after the receiver's time, on an epoch boundary.
fn fork(fake: &Fake, version: [u8; 4], secs: u64) -> ScheduledFork {
    let now = fake.view.lock().unwrap().time;
    ScheduledFork { version, epoch: (now + secs - GENESIS).div_ceil(SLOTS_PER_EPOCH * SECONDS_PER_SLOT) }
}

/// A fork of `version` that activated at least `secs` before the receiver's time.
fn fork_since(fake: &Fake, version: [u8; 4], secs: u64) -> ScheduledFork {
    let now = fake.view.lock().unwrap().time;
    ScheduledFork { version, epoch: (now - secs - GENESIS) / (SLOTS_PER_EPOCH * SECONDS_PER_SLOT) }
}

fn schedule(fake: &Fake, forks: Vec<ScheduledFork>) {
    *fake.watch.schedule.lock().unwrap() = forks;
}

const FULU_AT_GENESIS: ScheduledFork = ScheduledFork { version: FULU, epoch: 0 };

#[tokio::test]
async fn a_fork_the_relay_refuses_warns_within_the_lead_and_resolves_once_it_accepts() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let fake = Fake::new(slot_past(FINAL + 2));
    let next = fork(&fake, NEXT, 10 * DAY);
    schedule(&fake, vec![FULU_AT_GENESIS, next]);
    let mut relayer = relayer(&fake);
    relayer.poll().await;
    let warned = named(&mut alerts, "seed_relay_fork_unsupported");
    assert_eq!(warned.len(), 1);
    assert_eq!(warned[0]["level"], "WARN");
    let message = &warned[0]["message"];
    for part in ["0x08000000", &format!("epoch {}", next.epoch), &format!("{}", cfg().relay)] {
        assert!(message.contains(part), "{part} missing from {message}");
    }
    assert!(named(&mut resolved, "seed_relay_fork_unsupported").is_empty());
    fake.accept(NEXT);
    relayer.poll().await;
    assert!(named(&mut alerts, "seed_relay_fork_unsupported").is_empty());
    assert_eq!(named(&mut resolved, "seed_relay_fork_unsupported").len(), 1);
}

#[tokio::test]
async fn the_alert_is_critical_inside_the_critical_lead_and_for_a_fork_already_active() {
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let fake = Fake::new(slot_past(FINAL + 2));
    schedule(&fake, vec![FULU_AT_GENESIS, fork(&fake, NEXT, 4 * DAY)]);
    let mut relayer = relayer(&fake);
    relayer.poll().await;
    assert_eq!(named(&mut alerts, "seed_relay_fork_unsupported")[0]["level"], "WARN");
    schedule(&fake, vec![FULU_AT_GENESIS, fork(&fake, NEXT, 2 * DAY)]);
    relayer.poll().await;
    assert_eq!(named(&mut alerts, "seed_relay_fork_unsupported")[0]["level"], "ERROR");
    // A fork that has activated is the current one, and the relay refusing it is as urgent.
    let active = fork_since(&fake, NEXT, DAY);
    assert!(active.epoch * SLOTS_PER_EPOCH * SECONDS_PER_SLOT + GENESIS <= fake.view.lock().unwrap().time);
    schedule(&fake, vec![FULU_AT_GENESIS, active, fork(&fake, GLOAS, 2 * DAY)]);
    relayer.poll().await;
    assert_eq!(named(&mut alerts, "seed_relay_fork_unsupported")[0]["level"], "ERROR");
}

#[tokio::test]
async fn forks_beyond_the_lead_and_superseded_ones_raise_nothing() {
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let fake = Fake::new(slot_past(FINAL + 2));
    // A refused fork beyond the lead, a far-future placeholder the clock cannot hold, and an earlier refused fork
    // that a later accepted one superseded.
    let old = ScheduledFork { version: [1, 0, 0, 0], epoch: 0 };
    let current = ScheduledFork { version: FULU, epoch: 1 };
    let far = ScheduledFork { version: [9, 0, 0, 0], epoch: u64::MAX };
    schedule(&fake, vec![old, current, fork(&fake, NEXT, 30 * DAY), far]);
    relayer(&fake).poll().await;
    assert!(named(&mut alerts, "seed_relay_fork_unsupported").is_empty());
}

#[tokio::test]
async fn a_healthy_poll_resolves_an_episode_a_restart_left_open() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let fake = Fake::new(slot_past(FINAL + 2));
    schedule(&fake, vec![FULU_AT_GENESIS, fork(&fake, NEXT, 10 * DAY)]);
    relayer(&fake).poll().await;
    assert_eq!(named(&mut alerts, "seed_relay_fork_unsupported").len(), 1);
    // The relay is replaced and the node restarts with no memory of the alert: its first healthy poll resolves it,
    // under the key it was raised with, and its later ones log nothing more.
    fake.accept(NEXT);
    let mut restarted = relayer(&fake);
    restarted.poll().await;
    assert_eq!(named(&mut resolved, "seed_relay_fork_unsupported").len(), 1);
    restarted.poll().await;
    assert!(named(&mut resolved, "seed_relay_fork_unsupported").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_restart_onto_a_readable_watch_resolves_the_unreadable_alert_an_earlier_process_raised() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let fake = Fake::new(slot_past(FINAL + 2));
    *fake.watch.error.lock().unwrap() = Some("the beacon node answered 404".to_owned());
    let mut before = relayer(&fake);
    before.poll().await;
    tokio::time::advance(UNREADABLE_AFTER).await;
    before.poll().await;
    assert_eq!(named(&mut alerts, "seed_relay_fork_watch_unreadable").len(), 1);
    // Another beacon node is configured, and the node restarts.
    *fake.watch.error.lock().unwrap() = None;
    relayer(&fake).poll().await;
    assert_eq!(named(&mut resolved, "seed_relay_fork_watch_unreadable").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_watch_changes_nothing_and_warns_once_it_has_gone_on_for_a_while() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let fake = Fake::new(slot_past(FINAL + 2));
    schedule(&fake, vec![FULU_AT_GENESIS, fork(&fake, NEXT, 10 * DAY)]);
    let mut relayer = relayer(&fake);
    relayer.poll().await;
    assert_eq!(named(&mut alerts, "seed_relay_fork_unsupported").len(), 1);
    *fake.watch.error.lock().unwrap() = Some("the beacon node is down".to_owned());
    relayer.poll().await;
    assert!(named(&mut resolved, "seed_relay_fork_unsupported").is_empty());
    assert!(named(&mut alerts, "seed_relay_fork_watch_unreadable").is_empty(), "one failed read is no episode");
    tokio::time::advance(UNREADABLE_AFTER).await;
    relayer.poll().await;
    let warned = named(&mut alerts, "seed_relay_fork_watch_unreadable");
    assert_eq!((warned.len(), warned[0]["level"].as_str()), (1, "WARN"));
    assert!(warned[0]["message"].contains("the beacon node is down"), "{warned:?}");
    relayer.poll().await;
    assert!(named(&mut alerts, "seed_relay_fork_watch_unreadable").is_empty(), "the episode alerts once");
    *fake.watch.error.lock().unwrap() = None;
    relayer.poll().await;
    assert_eq!(named(&mut resolved, "seed_relay_fork_watch_unreadable").len(), 1);
    assert_eq!(named(&mut alerts, "seed_relay_fork_unsupported").len(), 1, "the fork is still refused");
}

#[tokio::test(start_paused = true)]
async fn a_schedule_that_names_no_current_fork_is_an_unreadable_one_and_resolves_nothing() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let fake = Fake::new(slot_past(FINAL + 2));
    let mut relayer = relayer(&fake);
    // Empty, or only forks the clock cannot hold or that are yet to come.
    for forks in [vec![], vec![ScheduledFork { version: NEXT, epoch: u64::MAX }], vec![fork(&fake, NEXT, DAY)]] {
        schedule(&fake, forks);
        relayer.poll().await;
        assert!(named(&mut resolved, "seed_relay_fork_unsupported").is_empty());
    }
    tokio::time::advance(UNREADABLE_AFTER).await;
    relayer.poll().await;
    assert_eq!(named(&mut alerts, "seed_relay_fork_watch_unreadable").len(), 1);
}

#[tokio::test]
async fn the_relay_the_receiver_names_is_the_one_asked_and_a_failed_relay_read_changes_nothing() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let fake = Fake::new(slot_past(FINAL + 2));
    // The receiver names a relay other than the configured one.
    let named_relay = Address::repeat_byte(0x66);
    assert_ne!(named_relay, cfg().relay);
    fake.view.lock().unwrap().relay = named_relay;
    schedule(&fake, vec![FULU_AT_GENESIS, fork(&fake, NEXT, 10 * DAY)]);
    let mut relayer = relayer(&fake);
    relayer.poll().await;
    let warned = named(&mut alerts, "seed_relay_fork_unsupported");
    assert!(warned[0]["message"].contains(&format!("{named_relay}")), "{warned:?}");
    *fake.watch.relay_error.lock().unwrap() = Some("the providers disagree".to_owned());
    relayer.poll().await;
    assert!(named(&mut resolved, "seed_relay_fork_unsupported").is_empty());
    assert!(named(&mut alerts, "seed_relay_fork_unsupported").is_empty());
}

#[tokio::test]
async fn a_schedule_repeating_a_version_asks_the_relay_about_it_once() {
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let fake = Fake::new(slot_past(FINAL + 2));
    fake.accept(NEXT);
    let mut forks = vec![FULU_AT_GENESIS];
    forks.extend((1..=1000).map(|day| fork(&fake, NEXT, day * 60)));
    schedule(&fake, forks);
    relayer(&fake).poll().await;
    assert_eq!(*fake.watch.asked.lock().unwrap(), 1);
    assert!(named(&mut alerts, "seed_relay_fork_unsupported").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_schedule_naming_too_many_versions_is_unreadable_and_asks_the_relay_nothing() {
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let fake = Fake::new(slot_past(FINAL + 2));
    let mut forks = vec![FULU_AT_GENESIS];
    forks.extend((1..=20u8).map(|version| fork(&fake, [version, 1, 0, 0], 60 * u64::from(version))));
    schedule(&fake, forks);
    let mut relayer = relayer(&fake);
    relayer.poll().await;
    tokio::time::advance(UNREADABLE_AFTER).await;
    relayer.poll().await;
    assert_eq!(*fake.watch.asked.lock().unwrap(), 0);
    let warned = named(&mut alerts, "seed_relay_fork_watch_unreadable");
    assert_eq!(warned.len(), 1);
    assert!(warned[0]["message"].contains("more than"), "{warned:?}");
}

#[tokio::test(start_paused = true)]
async fn a_relay_that_never_answers_holds_a_poll_back_for_the_deadline_and_no_longer() {
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let fake = Fake::new(slot_past(FINAL + 2));
    schedule(&fake, vec![FULU_AT_GENESIS, fork(&fake, NEXT, 10 * DAY)]);
    *fake.watch.hang.lock().unwrap() = true;
    let mut relayer = relayer(&fake);
    let began = tokio::time::Instant::now();
    relayer.poll().await;
    assert!(began.elapsed() < Duration::from_secs(60), "{:?}", began.elapsed());
    // The poll went on to relay: both open turns were sent.
    assert_eq!(fake.sent.lock().unwrap().len(), 1);
    tokio::time::advance(UNREADABLE_AFTER).await;
    relayer.poll().await;
    assert_eq!(named(&mut alerts, "seed_relay_fork_watch_unreadable").len(), 1);
}
