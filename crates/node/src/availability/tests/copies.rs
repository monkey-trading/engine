//! A responder that answers from a copy of the log, against a fake contract that keeps a track for each publisher, as
//! `Availability` does. A copy waits a third of the deadline, stops once another publisher's range stands, and
//! publishes on its own track beside the poster's without either moving the other's.

use std::collections::BTreeMap;

use super::*;

const COPY: Address = Address::repeat_byte(0xcd);

/// A publisher's track, with the entries it published and the open entry's bytes.
type Kept = (Track, Vec<Vec<u8>>, Vec<u8>);

/// What runs once a publisher has made a number of publish calls.
type Hook = (Address, usize, Box<dyn FnOnce() + Send>);

/// What runs at the block read of that number, before the read returns, so every read of the block sees its change.
type ReadHook = (usize, Box<dyn FnOnce(&mut Contract) + Send>);

/// The contract the fake keeps: the block's time and number, the challenges and each publisher's track. With
/// `stands_after`, the challenge's range stands once that publisher has made that many publish calls, as if another
/// publisher's range had landed between them.
#[derive(Default)]
struct Contract {
    time: u64,
    number: u64,
    challenges: Vec<Challenge>,
    tracks: BTreeMap<Address, Kept>,
    publishes: BTreeMap<Address, usize>,
    /// Every publish call each publisher sent, the refused included, and every block read.
    attempts: BTreeMap<Address, usize>,
    reads: usize,
    stands_after: Option<(Address, usize)>,
    fail_after: Option<(Address, usize)>,
    /// Runs once that publisher has made that many publish calls.
    on_publish: Option<Hook>,
    on_read: Option<ReadHook>,
}

#[derive(Clone, Default)]
struct Shared(Arc<Mutex<Contract>>);

struct At(Arc<Mutex<Contract>>);

/// One publisher's sends to the shared contract.
struct Publisher {
    shared: Shared,
    address: Address,
}

impl Pin for Shared {
    type Block<'a> = At;

    async fn latest(&self) -> anyhow::Result<At> {
        let mut contract = self.0.lock().unwrap();
        contract.reads += 1;
        if contract.on_read.as_ref().is_some_and(|(at, _)| *at == contract.reads) {
            let (_, hook) = contract.on_read.take().expect("checked");
            hook(&mut contract);
        }
        Ok(At(self.0.clone()))
    }
}

impl Reads for At {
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
        Ok(self.0.lock().unwrap().challenges[id as usize - 1].clone())
    }

    async fn track(&self, _: Address, _: u64, publisher: Address) -> anyhow::Result<Track> {
        Ok(self.0.lock().unwrap().tracks.get(&publisher).map(|(track, _, _)| track.clone()).unwrap_or_default())
    }
}

impl Sending for Publisher {
    async fn send(&self, to: Address, data: Vec<u8>) -> anyhow::Result<u64> {
        assert_eq!(to, CONTRACT);
        let mut contract = self.shared.0.lock().unwrap();
        contract.number += 1;
        if let Ok(call) = boundCall::abi_decode(&data) {
            let challenge = &mut contract.challenges[call.id.to::<usize>() - 1];
            anyhow::ensure!(!challenge.bounded, "AlreadyBounded");
            apply_bounds(challenge, &call.bounds);
            return Ok(contract.number);
        }
        let call = publishCall::abi_decode(&data).expect("a bound or a publish");
        *contract.attempts.entry(self.address).or_default() += 1;
        let made = contract.publishes.get(&self.address).copied().unwrap_or(0);
        anyhow::ensure!(contract.fail_after != Some((self.address, made)), "the endpoint refuses the publication");
        let index = call.id.to::<usize>() - 1;
        anyhow::ensure!(contract.challenges[index].status == 1, "NotOpen");
        let Contract { challenges, tracks, publishes, .. } = &mut *contract;
        let (track, published, open) = tracks.entry(self.address).or_default();
        apply_pieces(&mut challenges[index], track, published, open, &call.pieces);
        *publishes.entry(self.address).or_default() += 1;
        if contract.stands_after == Some((self.address, made + 1)) {
            contract.challenges[index].status = 2;
        }
        let number = contract.number;
        let due = contract.on_publish.as_ref().is_some_and(|(at, calls, _)| (*at, *calls) == (self.address, made + 1));
        let hook = due.then(|| contract.on_publish.take()).flatten();
        drop(contract);
        if let Some((_, _, hook)) = hook {
            hook();
        }
        Ok(number)
    }

    async fn settle(&self) -> anyhow::Result<Option<u64>> {
        Ok(None)
    }
}

impl Shared {
    /// Opens `challenge` now, so it is due a deadline from now.
    fn open(&self, challenge: Challenge) {
        let mut contract = self.0.lock().unwrap();
        contract.time = challenge.dueAt - DEADLINE;
        contract.challenges.push(challenge);
    }

    fn publisher(&self, address: Address) -> Publisher {
        Publisher { shared: self.clone(), address }
    }

    fn published(&self, publisher: Address) -> Vec<Vec<u8>> {
        self.0.lock().unwrap().tracks.get(&publisher).map(|(_, published, _)| published.clone()).unwrap_or_default()
    }
}

/// A responder for `publisher`, answering from `log`, its calls carrying a few entries each, so a range takes several.
fn responder(shared: &Shared, publisher: Address, log: LogSource) -> Responder<Shared, Publisher> {
    let sends = shared.publisher(publisher);
    Responder::new(shared.clone(), sends, (CONTRACT, publisher), log, Duration::from_secs(1)).with_call_bytes(2_000)
}

#[tokio::test]
async fn a_copy_answers_only_once_a_third_of_the_deadline_has_passed() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let own = OwnLog::write("availability-copy-waits");
    let shared = Shared::default();
    shared.open(own.challenge(1));
    let opened = shared.0.lock().unwrap().time;
    let mut copy = responder(&shared, COPY, own.copy());
    copy.step().await.unwrap();
    let raised = alerts.try_recv().expect("the challenge is raised at once");
    assert_eq!((raised["alert"].as_str(), raised["answers_as"].as_str()), ("availability_challenged", "copy"));
    shared.0.lock().unwrap().time = opened + DEADLINE / 3 - 1;
    copy.step().await.unwrap();
    assert_eq!(shared.0.lock().unwrap().number, 0, "nothing sent before a third of the deadline");
    assert!(alerts.try_recv().is_err(), "nothing more raised");
    shared.0.lock().unwrap().time = opened + DEADLINE / 3;
    copy.step().await.unwrap();
    assert!(shared.0.lock().unwrap().challenges[0].bounded, "bounded once a third has passed");
    let published = alerts.try_recv().expect("the copy's publication is raised");
    assert_eq!(published["alert"], "availability_published_from_copy");
    copy.step().await.unwrap();
    assert_eq!(shared.published(COPY), own.entries(1), "the copy publishes the whole range");
    assert_eq!(shared.0.lock().unwrap().challenges[0].status, 2, "the copy's range stands");
    copy.step().await.unwrap();
    // Each resolution ends the episode its alert opened, under the fields the alert was raised with.
    let ended: Vec<_> = std::iter::from_fn(|| resolutions.try_recv().ok()).collect();
    for alert in [&raised, &published] {
        let ends = |resolved: &&_| crate::alerts::resolution::ends_episode(alert, resolved);
        assert!(ended.iter().any(|resolved| ends(&resolved)), "{alert:?} ends in {ended:?}");
    }
    assert!(alerts.try_recv().is_err(), "nothing more raised");
}

#[test]
fn a_handed_log_is_taken_back_when_its_copy_closes_unless_another_was_handed_since() {
    let own = OwnLog::write("availability-handed");
    let (feed, fed) = tokio::sync::watch::channel(None);
    let handed = HandedLog::new(&feed, own.copy());
    assert!(fed.borrow().is_some(), "handed");
    drop(handed);
    assert!(fed.borrow().is_none(), "taken back when the copy closes");
    let handed = HandedLog::new(&feed, own.copy());
    // The serving run's log, from a writer of its own.
    let serving = LogSource::poster(own.dir.clone(), tokio::sync::watch::channel(Default::default()).1);
    feed.send_replace(Some(serving));
    drop(handed);
    assert_eq!(fed.borrow().as_ref().map(|log| log.role), Some(Role::Poster), "another log handed since stays");
}

#[tokio::test]
async fn a_copy_sends_nothing_more_once_its_log_changes() {
    let own = OwnLog::write("availability-copy-log-changes");
    let shared = Shared::default();
    let mut challenge = own.challenge(1);
    apply_bounds(&mut challenge, &bounds::bounds(&own.interval.points, 1).unwrap());
    shared.open(challenge);
    shared.0.lock().unwrap().time += DEADLINE / 3;
    let (feed, fed) = tokio::sync::watch::channel(Some(own.copy()));
    let sends = shared.publisher(COPY);
    let following = Responder::following(shared.clone(), sends, (CONTRACT, COPY), fed, Duration::from_secs(1));
    let mut copy = following.with_call_bytes(2_000);
    // The copy's writer goes after its second call: the member closed it.
    shared.0.lock().unwrap().on_publish = Some((COPY, 2, Box::new(move || drop(feed.send_replace(None)))));
    copy.step().await.unwrap();
    assert_eq!(shared.0.lock().unwrap().attempts[&COPY], 2, "no call once the log changed");
}

/// A copy that holds another checkpoint at a challenged seq judges the challenge again at each poll. It answers once it
/// logs the rebuilt link there whose points root the challenge names, with the same log handed to it.
#[tokio::test]
async fn a_copy_answers_a_link_it_logs_after_another_checkpoint_at_its_seq() {
    let dir = crate::test_support::scratch_dir("availability-copy-link-later");
    let mut log = crate::availability::range::tests_support::Log::default();
    log.commands(0..1200, 0);
    log.checkpoint(1199, None);
    log.commands(1200..2200, 0);
    log.checkpoint(2199, None);
    log.commands(2200..2500, 0);
    log.write(&dir);
    log.link(2199, Some(1199));
    let (_, link) = log.entries.last().unwrap().clone();
    let crate::log::LogEntry::Link(linked) = &link else { panic!("the link is the last entry") };
    let points = linked.work.checkpoint.v3.as_ref().unwrap().points;
    let view = || crate::log::SegmentedLog::open(&dir, |_| Ok(())).unwrap().manifest_view();
    let (manifest, fed) = tokio::sync::watch::channel(view());
    let template = OwnLog::write("availability-copy-link-later-template").challenge(0);
    let shared = Shared::default();
    shared.open(Challenge { seq: 2199, points: FixedBytes::from(points.0), ..template });
    shared.0.lock().unwrap().time += DEADLINE / 3;
    let mut copy = responder(&shared, COPY, LogSource::copy(dir.clone(), fed.clone()));
    copy.step().await.unwrap();
    assert!(!shared.0.lock().unwrap().challenges[0].bounded, "another checkpoint at the seq answers nothing");

    // The copy logs the link, and its manifest moves on, with no other log handed to the responder.
    let written = crate::log::SegmentedLog::open(&dir, |_| Ok(())).unwrap();
    let mut writer = written.into_writer(500, tokio::sync::watch::channel(Default::default()).0).unwrap();
    writer.append(&link).unwrap();
    writer.flush().unwrap();
    drop(writer);
    manifest.send_replace(view());
    copy.step().await.unwrap();
    assert!(shared.0.lock().unwrap().challenges[0].bounded, "the link's range is bounded");
    copy.step().await.unwrap();
    let interval = crate::availability::range::interval(&dir, &fed, 2199, Some(points)).unwrap().unwrap();
    let expected = crate::availability::range::entries_of(&dir, &fed, &interval, 0).unwrap();
    let expected: Vec<Vec<u8>> = expected.into_iter().map(|entry| entry.bytes).collect();
    assert_eq!(shared.published(COPY), expected, "the copy publishes the link's range");
}

#[tokio::test]
async fn a_poster_answers_at_once() {
    let own = OwnLog::write("availability-poster-at-once");
    let shared = Shared::default();
    shared.open(own.challenge(1));
    let mut poster = responder(&shared, RELAYER, own.source());
    poster.step().await.unwrap();
    assert!(shared.0.lock().unwrap().challenges[0].bounded, "the poster bounds the range at once");
}

#[tokio::test]
async fn a_copy_stops_once_another_publishers_range_stands() {
    let own = OwnLog::write("availability-copy-stops");
    let shared = Shared::default();
    let mut challenge = own.challenge(1);
    apply_bounds(&mut challenge, &bounds::bounds(&own.interval.points, 1).unwrap());
    shared.open(challenge);
    let mut copy = responder(&shared, COPY, own.copy());
    // Another publisher's range stands right after the copy's second call.
    {
        let mut contract = shared.0.lock().unwrap();
        contract.time += DEADLINE / 3;
        contract.stands_after = Some((COPY, 2));
    }
    copy.step().await.unwrap();
    let contract = shared.0.lock().unwrap();
    assert_eq!(contract.attempts[&COPY], 2, "no call after the range stands");
    assert!(contract.tracks[&COPY].1.len() < own.entries(1).len(), "the copy's own publication stays partial");
}

#[tokio::test]
async fn a_poster_and_a_copy_publish_on_their_own_tracks_without_conflict() {
    let own = OwnLog::write("availability-two-tracks");
    let shared = Shared::default();
    let mut challenge = own.challenge(1);
    apply_bounds(&mut challenge, &bounds::bounds(&own.interval.points, 1).unwrap());
    shared.open(challenge);
    // The poster publishes two calls, then stops: its node went down.
    shared.0.lock().unwrap().fail_after = Some((RELAYER, 2));
    let mut poster = responder(&shared, RELAYER, own.source());
    poster.step().await.unwrap();
    let partial = shared.published(RELAYER);
    assert!(!partial.is_empty() && partial.len() < own.entries(1).len(), "the poster published part of the range");
    // A third of the deadline on, the copy publishes the whole range on its own track.
    shared.0.lock().unwrap().time += DEADLINE / 3;
    let mut copy = responder(&shared, COPY, own.copy());
    copy.step().await.unwrap();
    assert_eq!(shared.published(COPY), own.entries(1), "the copy's track holds the whole range from its start");
    assert_eq!(shared.published(RELAYER), partial, "the poster's track is as it left it");
    assert_eq!(shared.0.lock().unwrap().challenges[0].status, 2, "the copy's range stands");
    // The poster, back, sends nothing more: the challenge is answered.
    shared.0.lock().unwrap().fail_after = None;
    let before = shared.0.lock().unwrap().number;
    poster.step().await.unwrap();
    assert_eq!(shared.0.lock().unwrap().number, before, "nothing sent for an answered challenge");
}

#[tokio::test]
async fn a_responder_with_no_log_reads_and_sends_nothing() {
    let own = OwnLog::write("availability-no-log");
    let shared = Shared::default();
    shared.open(own.challenge(1));
    let (feed, fed) = tokio::sync::watch::channel(None);
    let sends = shared.publisher(COPY);
    let mut copy = Responder::following(shared.clone(), sends, (CONTRACT, COPY), fed, Duration::from_secs(1));
    shared.0.lock().unwrap().time += DEADLINE / 3;
    copy.step().await.unwrap();
    let read_and_sent = {
        let contract = shared.0.lock().unwrap();
        (contract.number, contract.reads)
    };
    assert_eq!(read_and_sent, (0, 0), "nothing read or sent with no log");
    feed.send_replace(Some(own.copy()));
    copy.step().await.unwrap();
    assert!(shared.0.lock().unwrap().challenges[0].bounded, "answered once a writer hands it the copy");
}

mod rechecks;
