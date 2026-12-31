//! A posted checkpoint whose entry a gap the copy took from chain lacks: what the copy holds there is still compared, a
//! root that differs paging Critical `watch_root_mismatch` and a prefix or stamp Critical `watch_checkpoint_mismatch`;
//! the seal link, points root, epoch and assignment no entry stands for page Warning `watch_checkpoint_unauthenticated`
//! every poll the posting stays. A copy that the operator served the entry before the gap's next command holds it,
//! and the store is compared with it.

use std::collections::BTreeSet;
use std::path::Path;

use alloy::primitives::{Address, B256};

use super::copy::{DOMAIN, checkpoints, open, signer};
use super::poll::{Scripted, block, config, posted, ticks, watcher};
use crate::availability::gaps::GapLog;
use crate::availability::published::{Origin, Published, Ranges};
use crate::checkpoints::store::StoredCheckpoint;
use crate::custody::Observed;
use crate::log::{CommandEntry, LogEntry, Offset, offset_of};
use crate::standby::Follower;
use crate::test_support::{capture_alerts_and_resolutions, cut_after_checkpoint, log_entries, scratch_dir};
use crate::watch::Watcher;
use crate::watch::following::{Deployment, Following};

/// A copy of the log in `operator`, under `label`, through its checkpoint before `first`, with the gap file beside it,
/// that took seqs `first` to `last` from a range published on chain; its directory and its follower.
fn filled(operator: &Path, label: &str, (first, last): (u64, u64)) -> (std::path::PathBuf, Follower) {
    let base = scratch_dir(label);
    let copy = base.join("copy");
    std::fs::create_dir_all(&copy).unwrap();
    for file in std::fs::read_dir(operator).unwrap().map(Result::unwrap) {
        std::fs::copy(file.path(), copy.join(file.file_name())).unwrap();
    }
    cut_after_checkpoint(&copy, first - 1);
    let commands: Vec<CommandEntry> = log_entries(operator)
        .into_iter()
        .filter_map(|entry| match entry {
            LogEntry::Command(command) if (first..=last).contains(&command.sequenced.seq) => Some(command),
            _ => None,
        })
        .collect();
    let origin = Origin { seq: last, posted_at: 1, points: B256::repeat_byte(1) };
    let range = Published { first_seq: first, entries: commands, origin, challenge: 1 };
    let mut follower = open(&copy);
    follower.fill_gaps_into(GapLog::open(&base.join("gaps.json")).unwrap()).unwrap();
    assert!(follower.fill(&range).unwrap(), "the copy takes the range");
    (copy, follower)
}

/// The JSON lines of the operator's entries after seq `last`, and those at `last` after its command too when `served`.
fn after(operator: &Path, last: u64, served: bool) -> Vec<u8> {
    let (mut previous, mut tail) = (None, Vec::new());
    for entry in log_entries(operator) {
        let offset = offset_of(previous, &entry).unwrap();
        previous = Some(offset);
        if offset.seq > last || (served && offset > Offset::start_of(last)) {
            tail.extend(serde_json::to_vec(&entry).unwrap());
            tail.push(b'\n');
        }
    }
    tail
}

/// `filled`, then the operator's entries after the range: without those at `last`, the checkpoint entry among them,
/// unless `served`, so the next command chains from the checkpoint entry the gap lacks.
pub(super) fn gapped(operator: &Path, label: &str, (first, last): (u64, u64), served: bool) -> Follower {
    let (_, mut follower) = filled(operator, label, (first, last));
    let tail = after(operator, last, served);
    follower.take_tail(Offset::start_of(last), &tail).expect("the copy takes the operator's later entries");
    follower
}

/// A watcher that starts over a copy holding a gap at its end, marked checked, with the gap file beside it opens the
/// copy at its tip and takes the operator's next command over the checkpoint entry the gap lacks.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_opens_a_copy_through_its_gap_file() {
    let (operator, dir) = (scratch_dir("watch-gap-start"), scratch_dir("watch-gap-start-data"));
    ticks(&operator, 12).await;
    let held = checkpoints(&operator);
    let ((before, _), (last, _)) = (held[0], held[1]);
    let (copy, follower) = filled(&operator, "watch-gap-start-copy", (before + 1, last));
    let tip = follower.tip();
    drop(follower);
    std::fs::write(copy.join("backfill.checked"), b"").unwrap();
    let cfg = config(&dir);
    let deployment = Deployment { chain_id: DOMAIN.chain_id, vault: DOMAIN.vault };
    let signers = BTreeSet::from([signer()]);
    let key_id = cfg.follow.pq_key_id.expect("the test config gives the key id");
    let opened = Following::open(&copy, deployment, &cfg.follow, (signer(), key_id, &signers), (&[], None)).await;
    let (mut following, _heads) = opened.expect("the copy opens through its gap");
    let follower = following.follower().unwrap();
    assert_eq!(follower.tip(), tip, "at its tip");
    let head = follower.head().unwrap();
    follower.take_tail(head, &after(&operator, last, false)).expect("the next command chains over the gap's edge");
}

#[tokio::test]
async fn a_checkpoint_a_gap_lacks_pages_a_warning_until_what_the_copy_holds_differs() {
    let (operator, dir) = (scratch_dir("watch-gap-operator"), scratch_dir("watch-gap-data"));
    ticks(&operator, 12).await;
    let held = checkpoints(&operator);
    let ((before, _), (last, root)) = (held[0], held[1]);
    let follower = gapped(&operator, "watch-gap-copy", (before + 1, last), false);
    assert_eq!(follower.replica().gap_lacking_checkpoint(last), Some((before + 1, last)));
    let link = follower.replica().link_at(last).expect("the link at the checkpoint's seq");
    let observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: Some((last, root)),
        head: None,
        finalized: Some(block(20)),
    };
    let cfg = config(&dir);
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let chain = Scripted { observed, verdict: None, asked: Default::default(), events: vec![posted(last, root, 5)] };
    let mut watcher = watcher(&cfg, &operator, chain, 0);
    let deployment = Deployment { chain_id: DOMAIN.chain_id, vault: DOMAIN.vault };
    watcher.following = Following::over(follower, deployment, cfg.follow.clone());
    watcher.quotes = crate::watch::quotes::Part::keeping(&dir);
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    let record = |prefix: B256| StoredCheckpoint {
        root: alloy::primitives::B256::from(root.0),
        prefix,
        stamp: u64::try_from(link.ts).unwrap(),
        signer: Address::from(signer().0),
        epoch: observed.epoch,
        ..StoredCheckpoint::absent()
    };
    for _ in 0..2 {
        watcher.stored.insert((last, root), record(link.link.0.into()));
        watcher.judge(&observed).unwrap();
        let paged = alerts.try_recv().expect("a page for the entry the gap lacks");
        assert_eq!(paged["alert"], "watch_checkpoint_unauthenticated");
        let (seq, first, end) = (last.to_string(), (before + 1).to_string(), last.to_string());
        let named = (paged["seq"].as_str(), paged["gap_first"].as_str(), paged["gap_last"].as_str());
        assert_eq!(named, (seq.as_str(), first.as_str(), end.as_str()));
        assert!(!watcher.matched.contains(&(last, root)), "the posting stays open");
    }
    let agreed = |watcher: &Watcher<'_, Scripted>| {
        watcher.quotes.found().agreed.iter().map(|agreed| (agreed.id.seq, agreed.id.prefix)).collect::<Vec<_>>()
    };
    let prefix = B256::from(link.link.0);
    assert_eq!(agreed(&watcher), [(last, prefix)], "the quote check may challenge in it: its root and prefix match");
    assert!(resolved.try_recv().is_err(), "nothing resolves while the vault holds the posting");
    // A posting of an ended epoch whose entry the gap lacks stays unauthenticated.
    watcher.stored.insert((last, root), StoredCheckpoint { epoch: observed.epoch - 1, ..record(link.link.0.into()) });
    watcher.judge(&observed).unwrap();
    assert_eq!(
        alerts.try_recv().expect("a page whichever epoch posted it")["alert"],
        "watch_checkpoint_unauthenticated"
    );
    assert!(resolved.try_recv().is_err(), "the page stays open");

    watcher.stored.insert((last, root), record(B256::repeat_byte(0x77)));
    watcher.judge(&observed).unwrap();
    let paged = alerts.try_recv().expect("a page for the prefix");
    assert_eq!((paged["alert"].as_str(), paged["field"].as_str()), ("watch_checkpoint_mismatch", "prefix"));
    assert!(agreed(&watcher).is_empty(), "nor once its prefix differs");
    let ended = resolved.try_recv().expect("the warning's episode resolves");
    assert_eq!(ended["alert_resolved"], "watch_checkpoint_unauthenticated");
    let gap = (ended["gap_first"].as_str(), ended["gap_last"].as_str());
    assert_eq!(gap, ((before + 1).to_string().as_str(), last.to_string().as_str()), "under the key it was raised with");
    // What the store keeps is read again at each poll, final or not: a strike that leaves nothing there resolves it.
    watcher.stored.insert((last, root), record(link.link.0.into()));
    watcher.judge(&observed).unwrap();
    assert_eq!(alerts.try_recv().expect("the warning again")["alert"], "watch_checkpoint_unauthenticated");
    while resolved.try_recv().is_ok() {}
    watcher.read_stored(&observed).await;
    assert!(watcher.stored[&(last, root)].signer.is_zero(), "the record is read again");
    watcher.judge(&observed).unwrap();
    let ended = resolved.try_recv().expect("the warning resolves once the store keeps nothing there");
    assert_eq!(ended["alert_resolved"], "watch_checkpoint_unauthenticated");
}

/// The prefix and stamp at a checkpoint a gap's edge proved stay compared however far past it the replica goes, and
/// once a head moving off its seq has let its link go: a posting there judged late pages the Warning while they match,
/// and Critical `watch_checkpoint_mismatch` on the prefix, or the stamp, once it differs.
#[tokio::test]
async fn a_proved_checkpoints_prefix_and_stamp_stay_compared_past_the_retained_links() {
    let (operator, dir) = (scratch_dir("watch-gap-kept-operator"), scratch_dir("watch-gap-kept-data"));
    ticks(&operator, crate::sequencer::replay::RETAINED_LINKS + 40).await;
    let held = checkpoints(&operator);
    let ((before, _), (last, root)) = (held[0], held[1]);
    let mut follower = gapped(&operator, "watch-gap-kept-copy", (before + 1, last), false);
    let tip = follower.tip().map(|(seq, _)| seq).expect("the copy's tip");
    assert!(tip - last > crate::sequencer::replay::RETAINED_LINKS as u64, "the replica passed the retained links");
    follower.release(last);
    assert!(follower.replica().link_at(last).is_none(), "the replica holds no link there");
    let proved = follower.replica().proved(last).expect("the gap's edge proved the checkpoint");
    let observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: Some((last, root)),
        head: None,
        finalized: Some(block(20)),
    };
    let cfg = config(&dir);
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let chain = Scripted { observed, verdict: None, asked: Default::default(), events: vec![posted(last, root, 5)] };
    let mut watcher = watcher(&cfg, &operator, chain, 0);
    let deployment = Deployment { chain_id: DOMAIN.chain_id, vault: DOMAIN.vault };
    watcher.following = Following::over(follower, deployment, cfg.follow.clone());
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    let record = |prefix: B256, stamp: u64| StoredCheckpoint {
        root: alloy::primitives::B256::from(root.0),
        prefix,
        stamp,
        signer: Address::from(signer().0),
        epoch: observed.epoch,
        ..StoredCheckpoint::absent()
    };
    // The stamp the replay took is the command's at the checkpoint's seq, as the operator's log holds it.
    let stamp = log_entries(&operator)
        .into_iter()
        .find_map(|entry| match entry {
            LogEntry::Command(command) if command.sequenced.seq == last => Some(command.sequenced.ts),
            _ => None,
        })
        .expect("the command at the checkpoint's seq");
    assert_eq!(proved.stamp, u64::try_from(stamp).unwrap());
    watcher.stored.insert((last, root), record(proved.prefix.0.into(), proved.stamp));
    watcher.judge(&observed).unwrap();
    assert_eq!(alerts.try_recv().expect("the warning")["alert"], "watch_checkpoint_unauthenticated");
    for (field, prefix, stamp) in
        [("prefix", B256::repeat_byte(0x77), proved.stamp), ("stamp", proved.prefix.0.into(), 1)]
    {
        watcher.stored.insert((last, root), record(prefix, stamp));
        watcher.judge(&observed).unwrap();
        let paged = alerts.try_recv().expect("a page for the field");
        assert_eq!((paged["alert"].as_str(), paged["field"].as_str()), ("watch_checkpoint_mismatch", field));
    }
}

/// A copy that the operator served the gap's checkpoint entry before its next command holds the entry, whose root the
/// replay checked as it took it, and names no gap lacking it.
#[tokio::test]
async fn a_checkpoint_entry_served_at_the_gaps_end_is_held() {
    let operator = scratch_dir("watch-gap-served");
    ticks(&operator, 12).await;
    let held = checkpoints(&operator);
    let ((before, _), (last, root)) = (held[0], held[1]);
    let follower = gapped(&operator, "watch-gap-served-copy", (before + 1, last), true);
    assert_eq!(follower.replica().gap_lacking_checkpoint(last), None);
    assert_eq!(follower.replica().root_at(last), Some(root), "the served entry's root");
}

/// `engine watch`'s following takes the rest of a range from the ranges it keeps when the copy holds the range's first
/// command, pages Critical `watch_published_mismatch` once for a range that does not extend the copy and Warning
/// `watch_published_untaken` for one it cannot record, resolving that as another range pages or once the copy takes
/// one, and the copy opens again through its gap from the gap file, as a start opens it.
#[tokio::test(flavor = "multi_thread")]
async fn following_takes_the_rest_of_a_kept_range_and_opens_again_through_it() {
    let (operator, dir) = (scratch_dir("watch-gap-following"), scratch_dir("watch-gap-following-data"));
    ticks(&operator, 12).await;
    let held = checkpoints(&operator);
    let ((before, _), (last, _)) = (held[0], held[1]);
    let base = scratch_dir("watch-gap-following-copy");
    let copy = base.join("copy");
    std::fs::create_dir_all(&copy).unwrap();
    for file in std::fs::read_dir(&operator).unwrap().map(Result::unwrap) {
        std::fs::copy(file.path(), copy.join(file.file_name())).unwrap();
    }
    cut_after_checkpoint(&copy, before);
    let commands: Vec<CommandEntry> = log_entries(&operator)
        .into_iter()
        .filter_map(|entry| match entry {
            LogEntry::Command(command) if (before + 1..=last).contains(&command.sequenced.seq) => Some(command),
            _ => None,
        })
        .collect();
    let mut follower = open(&copy);
    // The stream served the range's first command alone.
    let mut line = serde_json::to_vec(&LogEntry::Command(commands[0].clone())).unwrap();
    line.push(b'\n');
    let head = follower.head().unwrap();
    follower.take_tail(head, &line).unwrap();
    let gaps = base.join("gaps.json");
    follower.fill_gaps_into(GapLog::open(&gaps).unwrap()).unwrap();
    let cfg = config(&dir);
    let deployment = Deployment { chain_id: DOMAIN.chain_id, vault: DOMAIN.vault };
    let mut following = Following::over(follower, deployment, cfg.follow.clone());
    let origin = Origin { seq: last, posted_at: 1, points: B256::repeat_byte(1) };
    let range = |entries: Vec<CommandEntry>, challenge: u64| {
        let ranges = Ranges::default();
        ranges.add(Published { first_seq: before + 1, entries, origin, challenge });
        ranges
    };
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let missing = BTreeSet::from([last]);
    following.fill(&range(commands.clone(), 1), &BTreeSet::new());
    let tip = following.follower().unwrap().tip().map(|(seq, _)| seq);
    assert_eq!(tip, Some(before + 1), "no fill while the judge does not hold the posting missing");
    // A range that does not extend the copy's sealed history is another history: Critical, once.
    let mut forged = commands.clone();
    forged[1].seal = Some(crate::tee::EnclaveKey::test_key().seal_command(DOMAIN, B256::repeat_byte(9)));
    following.fill(&range(forged.clone(), 1), &missing);
    let paged = alerts.try_recv().expect("a page for the range that does not extend the copy");
    assert_eq!((paged["alert"].as_str(), paged["challenge"].as_str()), ("watch_published_mismatch", "1"));
    following.fill(&range(forged, 1), &missing);
    assert!(alerts.try_recv().is_err(), "the range pages once");
    assert_eq!(following.follower().unwrap().tip().map(|(seq, _)| seq), Some(before + 1));
    // A range the copy cannot record its gap for pages the Warning, which another range's page resolves.
    let staged = gaps.with_extension("staged");
    std::fs::create_dir_all(&staged).unwrap();
    following.fill(&range(commands.clone(), 1), &missing);
    let paged = alerts.try_recv().expect("a page for the range the copy does not take");
    assert_eq!((paged["alert"].as_str(), paged["challenge"].as_str()), ("watch_published_untaken", "1"));
    following.fill(&range(commands.clone(), 2), &missing);
    let ended = resolved.try_recv().expect("the first page resolves as another range pages");
    assert_eq!((ended["alert_resolved"].as_str(), ended["challenge"].as_str()), ("watch_published_untaken", "1"));
    assert_eq!(alerts.try_recv().expect("a page for the other range")["challenge"].as_str(), "2");
    std::fs::remove_dir(&staged).unwrap();
    following.fill(&range(commands, 2), &missing);
    let ended = resolved.try_recv().expect("the page resolves once the copy takes the range");
    assert_eq!(ended["alert_resolved"], "watch_published_untaken");
    let tip = following.follower().unwrap().tip();
    assert_eq!(tip.map(|(seq, _)| seq), Some(last));
    drop(following);
    let spans = GapLog::open(&gaps).unwrap().spans(Some(u64::MAX));
    assert_eq!(spans, [(before + 2, last)], "the copy recorded the part it took from chain");
    let signer = signer();
    let reopened = Follower::open_with_gaps(
        (&copy, crate::test_support::SEGMENT_COMMANDS, crate::log::ReplayWorkers::available()),
        (DOMAIN, signer, [signer].into()),
        (None, None, None, None, Vec::new(), None),
        (None, &[]),
        None,
        |_| Ok(()),
        &spans,
    )
    .unwrap();
    assert_eq!(reopened.tip(), tip, "the copy opens again through its gap");
}

/// A poll whose chain read fails lets go of the block the last poll read, so the availability part, which fills the copy
/// where a posting stands at that block, acts on nothing until a poll reads again.
#[tokio::test]
async fn a_failed_poll_lets_go_of_the_block_the_last_poll_read() {
    let (operator, dir) = (scratch_dir("watch-gap-unread-operator"), scratch_dir("watch-gap-unread-data"));
    ticks(&operator, 3).await;
    let observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: None,
        head: None,
        finalized: Some(block(20)),
    };
    let cfg = config(&dir);
    let chain = Scripted { observed, verdict: None, asked: Default::default(), events: Vec::new() };
    let mut watcher = watcher(&cfg, &operator, chain, 0);
    watcher.observed = Some((observed.at, observed.time, observed.finalized));
    watcher.take_read(Err(anyhow::anyhow!("no provider answered"))).await.expect("a failed read is noted");
    assert!(watcher.observed.is_none(), "nothing acts on the last poll's block");
}
