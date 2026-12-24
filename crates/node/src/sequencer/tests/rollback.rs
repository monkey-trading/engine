//! The resumption after a rollback at the sequencer: a start that cut its log back sequences `ResumeAfterRollback`
//! ahead of the catch-up its gap owes, under a version that records one, and logs nothing under an earlier one.

use engine_core::eip712::B256;
use engine_core::pre_open::Rollback;

use super::*;

const START: Millis = 1_792_530_000_000;
const DAY: Millis = 86_400_000;

/// A sequencer on a test clock over a new log in `dir`, its genesis run under the newest version its operator
/// activates, the dev operator's pair or, with `hybrid` unset, its ECDSA key alone, trusted at the clock.
fn start(dir: &Path, clock: &Arc<TestClock>, hybrid: bool) -> Sequencer {
    start_in_segments(clock, hybrid, sequencer_config(dir, watch::channel(Manifest::default()).0))
}

/// `start`, over the log and its segments as `base` sets them.
fn start_in_segments(clock: &Arc<TestClock>, hybrid: bool, base: SequencerConfig) -> Sequencer {
    let dev = dev_config().operator().unwrap();
    let cfg = SequencerConfig {
        clock: clock.clone(),
        genesis: genesis_commands(&dev_config().genesis),
        operator: engine_core::auth::Operator { pq_key_id: dev.pq_key_id.filter(|_| hybrid), ..dev },
        ..base
    };
    let mut seq = Sequencer::recover(
        cfg,
        Arc::new(EnclaveKey::test_key()),
        broadcast::channel(16).0,
        mpsc::unbounded_channel().0,
    )
    .unwrap();
    seq.activate_protocol().unwrap();
    seq.genesis(&dev_config().genesis).unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq
}

/// The rollback of a log cut back to `checkpoint_seq`, stamped `from_ms`.
fn rollback(checkpoint_seq: u64, from_ms: Millis) -> Rollback {
    Rollback { checkpoint_seq, checkpoint_root: B256::repeat_byte(7), from_ms, to_ms: from_ms + 1_000 }
}

#[test]
fn a_resumption_after_a_rollback_is_sequenced_alone_before_the_catch_up_its_gap_owes() {
    let dir = scratch_dir("seq-rollback-resume");
    let clock = Arc::new(TestClock::at(START));
    let mut seq = start(&dir, &clock, true);
    assert_eq!(seq.engine.protocol_version(), ProtocolVersion::LATEST);
    assert!(seq.records_rollbacks(), "a start queues the resumption first");
    let (checkpoint, from) = (seq.engine.last_seq().unwrap(), seq.engine.now());
    // Two days on, with rollovers due: the resumption is the next command, and no catch-up tick comes before it.
    clock.advance(Duration::from_millis(2 * DAY as u64));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq.flush().unwrap();
    let before = commands(&log_entries(&dir)).len();
    seq.resume_after_rollback(rollback(checkpoint, from)).unwrap();
    let logged = commands(&log_entries(&dir));
    assert_eq!(logged[before..], [Command::ResumeAfterRollback(rollback(checkpoint, from))], "{logged:?}");
    assert_eq!(seq.engine.rollback().map(|record| record.checkpoint_seq), Some(checkpoint));
    assert!(seq.engine.markets()[&1].pre_open.is_some(), "BTC is in its window");
    let due = seq.engine.next_rollover();
    assert!(due.is_some_and(|due| due < clock.now_ms()), "the rollovers wait for the next command: {due:?}");
    replay(&log_entries(&dir)).unwrap();
}

#[test]
fn under_a_version_that_records_no_rollback_a_resumption_logs_nothing() {
    let dir = scratch_dir("seq-rollback-before");
    let clock = Arc::new(TestClock::at(START));
    let mut seq = start(&dir, &clock, false);
    assert!(seq.engine.protocol_version() < ProtocolVersion::V112);
    assert!(!seq.records_rollbacks(), "a start queues the resumption after the activation");
    let (checkpoint, from) = (seq.engine.last_seq().unwrap(), seq.engine.now());
    seq.flush().unwrap();
    let before = commands(&log_entries(&dir));
    seq.resume_after_rollback(rollback(checkpoint, from)).unwrap();
    seq.flush().unwrap();
    let after = commands(&log_entries(&dir));
    assert_eq!(after[before.len()..], [], "{:?}", &after[before.len()..]);
    assert!(seq.engine.rollback().is_none());
}

/// A rollback kept beside the log is sequenced once it stands against the log, and its record removed at the next
/// start, once the log holds it; a record the log does not bear out is removed and sequences nothing.
#[test]
fn a_kept_rollback_is_sequenced_only_when_it_stands_and_its_record_goes_once_the_log_holds_it() {
    let dir = scratch_dir("seq-rollback-kept");
    let clock = Arc::new(TestClock::at(START));
    let mut seq = start(&dir, &clock, true);
    seq.checkpoint().unwrap();
    seq.flush().unwrap();
    let kept = last_checkpoint(&dir);
    let other = Rollback { checkpoint_root: B256::repeat_byte(9), ..kept.clone() };
    crate::standby::mark_rollback(&dir, other.clone()).unwrap();
    seq.resume_kept_rollback(&dir, other).unwrap();
    seq.flush().unwrap();
    assert_eq!(crate::standby::pending_rollback(&dir).unwrap(), None, "a record the log does not bear out goes");
    assert!(seq.engine.rollback().is_none(), "and sequences nothing");

    crate::standby::mark_rollback(&dir, kept.clone()).unwrap();
    seq.resume_kept_rollback(&dir, kept.clone()).unwrap();
    seq.flush().unwrap();
    assert_eq!(commands(&log_entries(&dir)).last(), Some(&Command::ResumeAfterRollback(kept.clone())));
    assert_eq!(
        crate::standby::pending_rollback(&dir).unwrap(),
        Some(kept.clone()),
        "kept until a start finds it logged"
    );
    let before = commands(&log_entries(&dir)).len();
    seq.resume_kept_rollback(&dir, kept).unwrap();
    seq.flush().unwrap();
    assert_eq!(commands(&log_entries(&dir)).len(), before, "the log holds it already");
    assert_eq!(crate::standby::pending_rollback(&dir).unwrap(), None);
}

/// A promotion's cut back to its predecessor's last seal that drops commands keeps a rollback the start records, with
/// the state root at the seal, and every market then enters its window; a copy that ends on the seal keeps none.
#[tokio::test]
async fn a_promotions_cut_records_a_rollback_that_opens_every_window_and_a_cut_of_nothing_records_none() {
    let dir = scratch_dir("seq-rollback-promotion");
    crate::test_support::sealed_ticks(&dir, 6).await;
    let (sealed, last) = (clean_seals(&dir), last_command(&dir));
    let to = sealed[sealed.len() - 2];
    assert!(to < last.0, "commands follow the seal");
    crate::standby::keep_seal_rollback(&dir, to).unwrap();
    crate::standby::cut_to_seal(&dir, to).unwrap();
    let mut cut = replay(&log_entries(&dir)).unwrap().engine;
    let root = B256::from(cut.state_root());
    let kept = crate::standby::pending_rollback(&dir).unwrap().expect("the cut dropped commands");
    assert_eq!((kept.checkpoint_seq, kept.checkpoint_root, kept.to_ms), (to, B256::ZERO, last.1));
    let kept = crate::standby::named_rollback(&dir, kept, cut.last_seq(), || root).unwrap();

    let clock = Arc::new(TestClock::at(last.1 + 60_000));
    let mut seq = recovered(&dir, &clock);
    assert!(seq.engine.markets()[&1].pre_open.is_none(), "no window before the record");
    assert_eq!(B256::from(seq.state_root()), root, "the root is the state the start resumes from");
    seq.resume_kept_rollback(&dir, kept.clone()).unwrap();
    seq.flush().unwrap();
    assert_eq!(commands(&log_entries(&dir)).last(), Some(&Command::ResumeAfterRollback(kept.clone())));
    let record = seq.engine.rollback().expect("the rollback is recorded");
    assert_eq!((record.checkpoint_seq, record.checkpoint_root, record.to_ms), (to, root, last.1));
    assert!(seq.engine.markets()[&1].pre_open.is_some(), "BTC is in its window");
    assert_eq!(
        crate::standby::pending_rollback(&dir).unwrap(),
        Some(kept.clone()),
        "kept until a start finds it logged"
    );
    seq.resume_kept_rollback(&dir, kept).unwrap();
    assert_eq!(crate::standby::pending_rollback(&dir).unwrap(), None, "and removed once the log holds it");

    let whole = scratch_dir("seq-rollback-promotion-whole");
    crate::test_support::sealed_ticks(&whole, 6).await;
    crate::standby::keep_seal_rollback(&whole, last_command(&whole).0).unwrap();
    assert_eq!(crate::standby::pending_rollback(&whole).unwrap(), None, "a cut that drops nothing keeps no rollback");
}

/// A promotion's cut whose start was refused keeps a record that names no root. A later promoted start whose copy cut
/// nothing, the log having gone on past that seal, removes the record, records no rollback and pages nothing.
#[tokio::test]
async fn a_refused_promotions_record_goes_at_a_later_promoted_start_that_cut_nothing() {
    let dir = scratch_dir("seq-rollback-refused-promotion");
    crate::test_support::sealed_ticks(&dir, 6).await;
    let sealed = clean_seals(&dir);
    let to = sealed[sealed.len() - 2];
    crate::standby::keep_seal_rollback(&dir, to).unwrap();
    crate::standby::cut_to_seal(&dir, to).unwrap();
    let clock = Arc::new(TestClock::at(last_command(&dir).1 + 60_000));
    let mut seq = recovered(&dir, &clock);
    seq.sequence(Command::Tick).unwrap().unwrap();
    seq.flush().unwrap();
    let kept = crate::standby::pending_rollback(&dir).unwrap().expect("the refused start's record");
    assert!(crate::standby::unnamed(&kept));
    let tip = seq.engine.last_seq();
    assert!(tip > Some(to), "the log went on past the seal");
    let kept = crate::standby::named_rollback(&dir, kept, tip, || panic!("no root at another seq")).unwrap();
    let before = commands(&log_entries(&dir)).len();
    let (_guard, mut alerts) = crate::test_support::capture_alerts();
    seq.resume_kept_rollback(&dir, kept).unwrap();
    seq.flush().unwrap();
    assert!(alerts.try_recv().is_err(), "nothing pages");
    assert_eq!(commands(&log_entries(&dir)).len(), before, "no rollback is recorded");
    assert_eq!(crate::standby::pending_rollback(&dir).unwrap(), None);
    assert!(seq.engine.rollback().is_none());
}

/// A record that a later rollback the log records replaces goes with no alert, even where the log no longer bears out
/// its anchor, and a record anchored at or after that rollback's resumption still stands and is sequenced.
#[test]
fn a_record_a_later_rollback_replaces_goes_and_one_after_it_stands() {
    let dir = scratch_dir("seq-rollback-superseded");
    let clock = Arc::new(TestClock::at(START));
    let mut seq = start(&dir, &clock, true);
    seq.checkpoint().unwrap();
    seq.flush().unwrap();
    let first = last_checkpoint(&dir);
    clock.advance(Duration::from_secs(60));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq.resume_after_rollback(first.clone()).unwrap();
    // A record of the first checkpoint from a history its log no longer holds, stamped otherwise.
    let stale = Rollback { from_ms: first.from_ms - 1, ..first.clone() };
    crate::standby::mark_rollback(&dir, stale.clone()).unwrap();
    let (_guard, mut alerts) = crate::test_support::capture_alerts();
    let before = seq.engine.last_seq();
    seq.resume_kept_rollback(&dir, stale).unwrap();
    assert!(alerts.try_recv().is_err(), "nothing pages");
    assert_eq!((seq.engine.last_seq(), crate::standby::pending_rollback(&dir).unwrap()), (before, None));

    // A record anchored at the resumption's own command, stamped as it resumed, stands.
    seq.checkpoint().unwrap();
    seq.flush().unwrap();
    let kept = last_checkpoint(&dir);
    assert_eq!(Some(kept.from_ms), seq.engine.rollback().map(|held| held.resumed_at_ms));
    crate::standby::mark_rollback(&dir, kept.clone()).unwrap();
    seq.resume_kept_rollback(&dir, kept.clone()).unwrap();
    seq.flush().unwrap();
    assert_eq!(commands(&log_entries(&dir)).last(), Some(&Command::ResumeAfterRollback(kept)));
}

/// A record whose anchor's segment has left the host goes before the log is read there, whether a later rollback the
/// log records replaces it or the log went on past it unrecorded: the local window removes only segments behind the
/// tip, where a record that stands has its anchor.
#[test]
fn a_record_whose_anchor_left_the_host_goes_with_no_read_there() {
    for later in [true, false] {
        let dir = scratch_dir(&format!("seq-rollback-trimmed-{later}"));
        let clock = Arc::new(TestClock::at(START));
        let segmented =
            SequencerConfig { segment_commands: 4, ..sequencer_config(&dir, watch::channel(Manifest::default()).0) };
        let mut seq = start_in_segments(&clock, true, segmented);
        seq.checkpoint().unwrap();
        seq.flush().unwrap();
        let first = last_checkpoint(&dir);
        if later {
            seq.resume_after_rollback(first.clone()).unwrap();
        }
        for _ in 0..8 {
            clock.advance(Duration::from_secs(60));
            seq.trust(sample_around(clock.as_ref())).unwrap();
            seq.sequence(Command::Tick).unwrap().unwrap();
        }
        seq.checkpoint().unwrap();
        seq.flush().unwrap();
        if later {
            seq.resume_after_rollback(last_checkpoint(&dir)).unwrap();
            seq.flush().unwrap();
        }
        crate::standby::mark_rollback(&dir, first.clone()).unwrap();
        // The segments up to the one holding the record's anchor leave the host.
        let mut starts: Vec<u64> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.unwrap().file_name().to_str()?.strip_suffix(".jsonl")?.parse().ok())
            .collect();
        starts.sort_unstable();
        let holding = *starts.iter().rev().find(|start| **start <= first.checkpoint_seq).expect("a segment holds it");
        assert!(starts.last() > Some(&holding), "a later segment stays");
        starts.iter().filter(|start| **start <= holding).for_each(|start| {
            std::fs::remove_file(dir.join(format!("{start:020}.jsonl"))).unwrap();
        });
        let (_guard, mut alerts) = crate::test_support::capture_alerts();
        let before = seq.engine.last_seq();
        seq.resume_kept_rollback(&dir, first).unwrap();
        seq.flush().unwrap();
        assert!(alerts.try_recv().is_err(), "nothing pages, later {later}");
        assert_eq!(seq.engine.last_seq(), before, "nothing is sequenced, later {later}");
        assert_eq!(crate::standby::pending_rollback(&dir).unwrap(), None);
    }
}

/// A sequencer on a test clock recovered from the log in `dir`, trusted at the clock.
fn recovered(dir: &Path, clock: &Arc<TestClock>) -> Sequencer {
    let cfg = SequencerConfig {
        clock: clock.clone(),
        genesis: genesis_commands(&dev_config().genesis),
        ..sequencer_config(dir, watch::channel(Manifest::default()).0)
    };
    let key = Arc::new(EnclaveKey::test_key());
    let mut seq = Sequencer::recover(cfg, key, broadcast::channel(16).0, mpsc::unbounded_channel().0).unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq
}

/// The seqs of the commands in `dir`'s log that a `pq` seal follows with no command between, in order.
fn clean_seals(dir: &Path) -> Vec<u64> {
    let (mut last, mut clean) = (None, Vec::new());
    for entry in log_entries(dir) {
        match entry {
            LogEntry::Command(command) => last = Some(command.sequenced.seq),
            LogEntry::Pq(seal) if Some(seal.seq) == last => clean.push(seal.seq),
            _ => {}
        }
    }
    clean
}

/// The seq and stamp of the last command in `dir`'s log.
fn last_command(dir: &Path) -> (u64, Millis) {
    let entries = log_entries(dir);
    let last = entries.iter().rev().find_map(|entry| match entry {
        LogEntry::Command(command) => Some((command.sequenced.seq, command.sequenced.ts)),
        _ => None,
    });
    last.expect("a command")
}

/// The rollback to the last checkpoint the log in `dir` holds, from its command's stamp to a second after it.
fn last_checkpoint(dir: &Path) -> Rollback {
    let entries = log_entries(dir);
    let checkpoint = entries
        .iter()
        .rev()
        .find_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => Some(checkpoint.clone()),
            _ => None,
        })
        .expect("a checkpoint");
    let from_ms = entries
        .iter()
        .find_map(|entry| match entry {
            LogEntry::Command(command) if command.sequenced.seq == checkpoint.seq => Some(command.sequenced.ts),
            _ => None,
        })
        .expect("the checkpoint's command");
    let checkpoint_root = checkpoint.root.parse().unwrap();
    Rollback { checkpoint_seq: checkpoint.seq, checkpoint_root, from_ms, to_ms: from_ms + 1_000 }
}

/// `queue` over the log in `dir` with `kept` beside it: the config's log directory is `dir`.
async fn queued(dir: &Path, clock: &Arc<TestClock>, seq: &mut Sequencer, kept: Rollback) {
    let mut cfg = dev_config();
    cfg.node.log_dir = dir.to_path_buf();
    crate::node::required::queue(&cfg, seq, None, clock.as_ref(), Some(kept)).await.unwrap();
    seq.flush().unwrap();
}

/// On a log that records rollbacks the start's queue sequences the kept record.
#[tokio::test]
async fn a_start_queues_the_kept_record_on_a_log_that_records_rollbacks() {
    let dir = scratch_dir("seq-rollback-queue-new");
    let clock = Arc::new(TestClock::at(START));
    let mut seq = start(&dir, &clock, true);
    seq.checkpoint().unwrap();
    seq.flush().unwrap();
    let kept = last_checkpoint(&dir);
    crate::standby::mark_rollback(&dir, kept.clone()).unwrap();
    let before = commands(&log_entries(&dir)).len();
    queued(&dir, &clock, &mut seq, kept.clone()).await;
    let logged = commands(&log_entries(&dir));
    assert_eq!(logged[before], Command::ResumeAfterRollback(kept), "{:?}", &logged[before..]);
}
