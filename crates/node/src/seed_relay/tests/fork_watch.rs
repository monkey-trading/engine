//! The fork watch: a scheduled Ethereum fork the relay does not accept warns, then escalates, and resolves once the
//! relay accepts it or the schedule no longer names it.

use super::*;

/// The beacon node's fork schedule, or the message its read fails with, and the fork versions the relay has come to
/// accept beyond the ones it was deployed with.
pub(super) struct ForkFakes {
    schedule: Mutex<Vec<ScheduledFork>>,
    error: Mutex<Option<String>>,
    accepted: Mutex<Vec<[u8; 4]>>,
}

impl Default for ForkFakes {
    fn default() -> Self {
        let schedule = Mutex::new(vec![ScheduledFork { version: FULU, epoch: 0 }]);
        Self { schedule, error: Mutex::new(None), accepted: Mutex::new(Vec::new()) }
    }
}

impl ForkFakes {
    pub(super) fn read(&self) -> anyhow::Result<Vec<ScheduledFork>> {
        match self.error.lock().unwrap().clone() {
            Some(message) => anyhow::bail!(message),
            None => Ok(self.schedule.lock().unwrap().clone()),
        }
    }

    pub(super) fn accepts(&self, version: [u8; 4]) -> bool {
        self.accepted.lock().unwrap().contains(&version)
    }
}

impl Fake {
    /// The relay now accepts fork `version`.
    fn accept(&self, version: [u8; 4]) {
        self.watch.accepted.lock().unwrap().push(version);
    }
}

const NEXT: [u8; 4] = [8, 0, 0, 0];
const DAY: u64 = 24 * 60 * 60;

/// A fork of `version` activating `secs` after the receiver's time, on an epoch boundary.
fn fork(fake: &Fake, version: [u8; 4], secs: u64) -> ScheduledFork {
    let now = fake.view.lock().unwrap().time;
    ScheduledFork { version, epoch: (now + secs - GENESIS).div_ceil(SLOTS_PER_EPOCH * SECONDS_PER_SLOT) }
}

fn schedule(fake: &Fake, forks: Vec<ScheduledFork>) {
    *fake.watch.schedule.lock().unwrap() = forks;
}

#[tokio::test]
async fn a_fork_the_relay_refuses_warns_within_the_lead_and_resolves_once_it_accepts() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let fake = Fake::new(slot_past(FINAL + 2));
    let next = fork(&fake, NEXT, 10 * DAY);
    schedule(&fake, vec![ScheduledFork { version: FULU, epoch: 0 }, next]);
    let mut relayer = relayer(&fake);
    relayer.poll().await;
    let warned = named(&mut alerts, "seed_relay_fork_unsupported");
    assert_eq!(warned.len(), 1);
    assert_eq!(warned[0]["level"], "WARN");
    assert_eq!(warned[0]["fork_version"], "0x08000000");
    assert_eq!(warned[0]["fork_epoch"], next.epoch.to_string());
    assert_eq!(warned[0]["relay"], format!("{}", cfg().relay));
    // The episode stays open while the relay refuses the fork.
    relayer.poll().await;
    assert_eq!(named(&mut alerts, "seed_relay_fork_unsupported").len(), 1);
    assert!(named(&mut resolved, "seed_relay_fork_unsupported").is_empty());
    fake.accept(NEXT);
    relayer.poll().await;
    assert!(named(&mut alerts, "seed_relay_fork_unsupported").is_empty());
    assert_eq!(named(&mut resolved, "seed_relay_fork_unsupported").len(), 1);
}

#[tokio::test]
async fn the_alert_is_critical_inside_the_critical_lead_and_after_the_activation() {
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let fake = Fake::new(slot_past(FINAL + 2));
    schedule(&fake, vec![ScheduledFork { version: FULU, epoch: 0 }, fork(&fake, NEXT, 2 * DAY)]);
    let mut relayer = relayer(&fake);
    relayer.poll().await;
    let raised = named(&mut alerts, "seed_relay_fork_unsupported");
    assert_eq!((raised.len(), raised[0]["level"].as_str()), (1, "ERROR"), "{raised:?}");
    // A fork already active is the current one, and the relay refusing it is as urgent.
    schedule(&fake, vec![ScheduledFork { version: FULU, epoch: 0 }, fork(&fake, NEXT, 0)]);
    relayer.poll().await;
    let raised = named(&mut alerts, "seed_relay_fork_unsupported");
    assert_eq!((raised.len(), raised[0]["level"].as_str()), (1, "ERROR"), "{raised:?}");
}

#[tokio::test]
async fn forks_beyond_the_lead_and_superseded_ones_raise_nothing() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let fake = Fake::new(slot_past(FINAL + 2));
    // A refused fork beyond the lead, a far-future placeholder the clock cannot hold, and an earlier refused fork
    // that a later accepted one superseded.
    let old = ScheduledFork { version: [1, 0, 0, 0], epoch: 0 };
    let current = ScheduledFork { version: FULU, epoch: 1 };
    let far = ScheduledFork { version: [9, 0, 0, 0], epoch: u64::MAX };
    schedule(&fake, vec![old, current, fork(&fake, NEXT, 30 * DAY), far]);
    let mut relayer = relayer(&fake);
    relayer.poll().await;
    assert!(named(&mut alerts, "seed_relay_fork_unsupported").is_empty());
    assert!(named(&mut resolved, "seed_relay_fork_unsupported").is_empty());
}

#[tokio::test]
async fn a_fork_dropped_from_the_schedule_resolves_and_an_unreadable_schedule_changes_nothing() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let fake = Fake::new(slot_past(FINAL + 2));
    schedule(&fake, vec![ScheduledFork { version: FULU, epoch: 0 }, fork(&fake, NEXT, 10 * DAY)]);
    let mut relayer = relayer(&fake);
    relayer.poll().await;
    assert_eq!(named(&mut alerts, "seed_relay_fork_unsupported").len(), 1);
    *fake.watch.error.lock().unwrap() = Some("the beacon node is down".to_owned());
    relayer.poll().await;
    assert!(named(&mut resolved, "seed_relay_fork_unsupported").is_empty());
    *fake.watch.error.lock().unwrap() = None;
    schedule(&fake, vec![ScheduledFork { version: FULU, epoch: 0 }]);
    relayer.poll().await;
    assert_eq!(named(&mut resolved, "seed_relay_fork_unsupported").len(), 1);
}
