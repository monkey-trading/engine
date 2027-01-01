//! The judgments, against a copy that shows what a test says.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use engine_core::eip712::B256;

use crate::watch::check::{Checks, Held, Judged, Shown, Verdict, reach_by};

const GRACE: Duration = Duration::from_secs(60);

/// A copy that shows a root and a link at some seqs, is current or not, and has its tip.
#[derive(Default)]
struct Copy {
    tip: Option<u64>,
    operator_head: Option<u64>,
    roots: BTreeMap<u64, B256>,
    links: BTreeMap<u64, B256>,
}

impl Held for Copy {
    fn last_seq(&self) -> Option<u64> {
        self.tip
    }

    fn operator_head(&self) -> Option<u64> {
        self.operator_head
    }

    fn root_at(&mut self, seq: u64) -> Shown {
        shown(self.tip, self.roots.get(&seq), seq)
    }

    fn link_at(&mut self, seq: u64) -> Shown {
        shown(self.tip, self.links.get(&seq), seq)
    }
}

fn shown(tip: Option<u64>, held: Option<&B256>, seq: u64) -> Shown {
    match (held, tip) {
        (Some(held), _) => Shown::Is(*held),
        (None, Some(tip)) if tip >= seq => Shown::Gone,
        (None, _) => Shown::Coming,
    }
}

fn hash(byte: u8) -> B256 {
    B256::from([byte; 32])
}

#[test]
fn a_root_the_copy_holds_matches_and_another_differs() {
    let mut copy = Copy { tip: Some(10), roots: [(5, hash(1))].into(), ..Copy::default() };
    let mut checks = Checks::new(GRACE);
    let now = Instant::now();
    assert_eq!(checks.judge(Judged::Checkpoint(5, hash(1)), &mut copy, now), Verdict::Matches);
    assert_eq!(
        checks.judge(Judged::Checkpoint(5, hash(2)), &mut copy, now),
        Verdict::Differs { held: Some(hash(1)) },
        "a posted root the replay does not reach"
    );
}

#[test]
fn a_seq_the_copy_passed_with_no_root_there_differs_with_nothing_held() {
    let mut copy = Copy { tip: Some(10), ..Copy::default() };
    let verdict = Checks::new(GRACE).judge(Judged::Checkpoint(7, hash(1)), &mut copy, Instant::now());
    assert_eq!(verdict, Verdict::Differs { held: None });
}

#[test]
fn a_head_the_copy_holds_matches_and_one_it_holds_another_link_for_differs() {
    let mut copy = Copy { tip: Some(10), links: [(8, hash(3))].into(), ..Copy::default() };
    let mut checks = Checks::new(GRACE);
    let now = Instant::now();
    assert_eq!(checks.judge(Judged::Head(8, hash(3)), &mut copy, now), Verdict::Matches);
    assert_eq!(checks.judge(Judged::Head(8, hash(4)), &mut copy, now), Verdict::Differs { held: Some(hash(3)) });
}

#[test]
fn a_head_whose_link_the_copy_no_longer_retains_is_neither_matched_nor_a_mismatch() {
    let mut copy = Copy { tip: Some(100_000), ..Copy::default() };
    let verdict = Checks::new(GRACE).judge(Judged::Head(8, hash(3)), &mut copy, Instant::now());
    assert_eq!(verdict, Verdict::Unretained);
}

#[test]
fn a_wait_for_a_posting_that_is_no_longer_posted_is_dropped() {
    let mut copy = Copy { tip: Some(3), ..Copy::default() };
    let mut checks = Checks::new(GRACE);
    let start = Instant::now();
    let gone = Judged::Checkpoint(9, hash(1));
    checks.judge(gone, &mut copy, start);
    checks.retain(|what| *what != gone);
    // Posted again later, it waits from its new sighting, not from the first.
    assert_eq!(checks.judge(gone, &mut copy, start + GRACE), Verdict::Waiting);
}

#[test]
fn commands_the_copy_cannot_get_are_missing_only_after_the_grace() {
    let mut copy = Copy { tip: Some(3), ..Copy::default() };
    let mut checks = Checks::new(GRACE);
    let start = Instant::now();
    let what = Judged::Checkpoint(9, hash(1));
    assert_eq!(checks.judge(what, &mut copy, start), Verdict::Waiting);
    assert_eq!(checks.judge(what, &mut copy, start + GRACE - Duration::from_secs(1)), Verdict::Waiting);
    assert_eq!(checks.judge(what, &mut copy, start + GRACE), Verdict::Missing { from: 4, to: 9, slow: false });
}

#[test]
fn a_copy_that_keeps_taking_commands_toward_the_seq_starts_its_wait_over_and_one_that_stalls_does_not() {
    let mut copy = Copy { tip: Some(3), operator_head: Some(50), ..Copy::default() };
    let mut checks = Checks::new(GRACE);
    let start = Instant::now();
    let what = Judged::Checkpoint(9, hash(1));
    checks.judge(what, &mut copy, start);
    copy.tip = Some(4);
    assert_eq!(checks.judge(what, &mut copy, start + GRACE), Verdict::Waiting, "a copy that moved is catching up");
    assert_eq!(
        checks.judge(what, &mut copy, start + GRACE * 2),
        Verdict::Missing { from: 5, to: 9, slow: false },
        "a copy that stood still for the grace is not"
    );
}

#[test]
fn heartbeats_naming_a_head_past_the_copy_do_not_hold_a_posting_the_operator_cannot_have_covered() {
    // The operator's own heartbeat names a head below the posted seq: no catching up reaches it, whatever the copy takes.
    let mut copy = Copy { tip: Some(3), operator_head: Some(5), ..Copy::default() };
    let mut checks = Checks::new(GRACE);
    let start = Instant::now();
    let what = Judged::Checkpoint(9, hash(1));
    checks.judge(what, &mut copy, start);
    copy.tip = Some(5);
    assert_eq!(checks.judge(what, &mut copy, start + GRACE), Verdict::Missing { from: 6, to: 9, slow: false });
}

#[test]
fn an_empty_copy_names_the_range_from_the_first_command() {
    let mut copy = Copy { tip: None, ..Copy::default() };
    let mut checks = Checks::new(Duration::ZERO);
    let verdict = checks.judge(Judged::Head(4, hash(1)), &mut copy, Instant::now());
    assert_eq!(verdict, Verdict::Missing { from: 0, to: 4, slow: false });
}

/// A copy that receives one command every 10 seconds lacks 100 commands, and has 600 seconds to hold the seq. It waits
/// for the grace in the same way as any copy that keeps moving. It is then found too slow, because at its pace it would
/// take 1,000 seconds.
#[test]
fn a_copy_that_keeps_moving_too_slowly_to_hold_the_seq_in_time_is_missing_once_the_grace_has_passed() {
    let mut copy = Copy { tip: Some(3), operator_head: Some(200), ..Copy::default() };
    let mut checks = Checks::new(GRACE);
    let start = Instant::now();
    let what = Judged::Checkpoint(103, hash(1));
    let reach = Some(start + Duration::from_secs(600));
    for step in 0..6u64 {
        let now = start + Duration::from_secs(10 * step);
        assert_eq!(checks.judge_by(what, &mut copy, now, reach), Verdict::Waiting, "inside the grace, step {step}");
        copy.tip = copy.tip.map(|tip| tip + 1);
    }
    assert_eq!(
        checks.judge_by(what, &mut copy, start + GRACE, reach),
        Verdict::Missing { from: 10, to: 103, slow: true },
        "six commands in the grace leave 94 for 540 seconds"
    );
}

/// A copy whose pace holds the seq before the time given is never missing, though the grace passes many times over.
#[test]
fn a_copy_whose_pace_holds_the_seq_in_time_waits_until_it_holds_it() {
    let mut copy = Copy { tip: Some(3), operator_head: Some(200), ..Copy::default() };
    let mut checks = Checks::new(GRACE);
    let start = Instant::now();
    let what = Judged::Checkpoint(103, hash(1));
    let reach = Some(start + Duration::from_secs(600));
    for step in 0..50u64 {
        let now = start + Duration::from_secs(5 * step);
        assert_eq!(
            checks.judge_by(what, &mut copy, now, reach),
            Verdict::Waiting,
            "two commands each 5 s, step {step}"
        );
        copy.tip = copy.tip.map(|tip| tip + 2);
    }
    copy.roots.insert(103, hash(1));
    assert_eq!(checks.judge_by(what, &mut copy, start + Duration::from_secs(250), reach), Verdict::Matches);
}

/// Once the time given has passed, a copy that has not reached the seq is missing at the first judgment, with no grace,
/// however fast it moves. A fresh wait, as after a restart, is missing at once too.
#[test]
fn past_the_time_given_a_copy_short_of_the_seq_is_missing_at_once_however_fast_it_moves() {
    let mut copy = Copy { tip: Some(3), operator_head: Some(200), ..Copy::default() };
    let mut checks = Checks::new(GRACE);
    let start = Instant::now();
    let what = Judged::Checkpoint(103, hash(1));
    let reach = Some(start);
    assert_eq!(
        checks.judge_by(what, &mut copy, start, reach),
        Verdict::Missing { from: 4, to: 103, slow: true },
        "the first judgment of a wait that begins past the time"
    );
    copy.tip = Some(102);
    assert_eq!(
        checks.judge_by(what, &mut copy, start + Duration::from_secs(1), reach),
        Verdict::Missing { from: 103, to: 103, slow: true },
        "a copy one command short, a second on"
    );
}

/// Before the time given, a copy whose pace falls short is missing only once its wait has lasted the grace.
#[test]
fn before_the_time_given_a_slow_copy_waits_out_the_grace() {
    let mut copy = Copy { tip: Some(3), operator_head: Some(200), ..Copy::default() };
    let mut checks = Checks::new(GRACE);
    let start = Instant::now();
    let what = Judged::Checkpoint(103, hash(1));
    let reach = Some(start + Duration::from_secs(61));
    assert_eq!(checks.judge_by(what, &mut copy, start, reach), Verdict::Waiting);
    copy.tip = Some(4);
    assert_eq!(checks.judge_by(what, &mut copy, start + GRACE / 2, reach), Verdict::Waiting, "inside the grace");
    copy.tip = Some(5);
    assert_eq!(
        checks.judge_by(what, &mut copy, start + GRACE, reach),
        Verdict::Missing { from: 6, to: 103, slow: true },
        "two commands in a minute leave 98 for a second"
    );
}

/// A copy that has stood still for the grace is missing as a stall, even when it is also too slow.
#[test]
fn a_stalled_copy_is_missing_as_a_stall_whatever_time_is_given() {
    let mut copy = Copy { tip: Some(3), ..Copy::default() };
    let mut checks = Checks::new(GRACE);
    let start = Instant::now();
    let what = Judged::Checkpoint(103, hash(1));
    checks.judge_by(what, &mut copy, start, Some(start));
    assert_eq!(
        checks.judge_by(what, &mut copy, start + GRACE, Some(start)),
        Verdict::Missing { from: 4, to: 103, slow: false }
    );
}

/// With no time given, as for a head, a copy that keeps moving is never missing, however slowly it moves.
#[test]
fn with_no_time_given_a_copy_that_keeps_moving_is_never_missing() {
    let mut copy = Copy { tip: Some(3), ..Copy::default() };
    let mut checks = Checks::new(GRACE);
    let start = Instant::now();
    let what = Judged::Head(1_000_000, hash(1));
    for step in 0..20u64 {
        let now = start + Duration::from_secs(30 * step);
        assert_eq!(checks.judge(what, &mut copy, now), Verdict::Waiting, "step {step}");
        copy.tip = copy.tip.map(|tip| tip + 1);
    }
}

/// A copy cut back below the tip its wait began at measures its pace from the cut. It lacks 33 commands, with 100
/// seconds left. Measured from the start of the wait, it received 20 commands in 90 seconds, and would take 148 seconds
/// for the 33. Measured from the cut, it received 60 commands in 60 seconds, and takes 33 seconds for them.
#[test]
fn a_copy_cut_back_below_where_its_wait_began_measures_its_pace_from_the_cut() {
    let mut copy = Copy { tip: Some(50), operator_head: Some(200), ..Copy::default() };
    let mut checks = Checks::new(GRACE);
    let start = Instant::now();
    let what = Judged::Checkpoint(103, hash(1));
    let reach = Some(start + Duration::from_secs(190));
    checks.judge_by(what, &mut copy, start, reach);
    copy.tip = Some(10);
    assert_eq!(checks.judge_by(what, &mut copy, start + Duration::from_secs(30), reach), Verdict::Waiting);
    copy.tip = Some(70);
    assert_eq!(checks.judge_by(what, &mut copy, start + Duration::from_secs(90), reach), Verdict::Waiting);
}

/// The time by which the copy must hold a checkpoint's seq is the lead before its window closes. The poll's chain time
/// places it on the monotonic clock. A time that has already passed is returned as the poll's instant. A window no
/// longer than the lead gives no time, and so does a window that the clock cannot hold.
#[test]
fn the_time_to_hold_a_checkpoint_is_the_lead_before_its_window_closes() {
    let now = Instant::now();
    let lead = Duration::from_secs(540);
    assert_eq!(reach_by(1_000, 3_600, lead, (now, 1_500)), Some(now + Duration::from_secs(2_560)));
    assert_eq!(reach_by(1_000, 3_600, lead, (now, 5_000)), Some(now), "a time passed is the poll's");
    assert_eq!(reach_by(1_000, 541, lead, (now, 1_000)), Some(now + Duration::from_secs(1)), "a second of room");
    assert_eq!(reach_by(1_000, 540, lead, (now, 1_000)), None, "a window no longer than the lead");
    let fraction = Duration::from_millis(540_500);
    assert_eq!(reach_by(1_000, 541, fraction, (now, 1_000)), None, "a fraction of a second counts as a whole one");
    assert_eq!(reach_by(1_000, 1, lead, (now, 1_000)), None, "a development window of a second");
    assert_eq!(reach_by(0, u64::MAX, lead, (now, 0)), None, "a window the clock cannot hold");
}
