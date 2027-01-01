//! The judgments, against a copy that shows what a test says.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use engine_core::eip712::B256;

use crate::watch::check::{Checks, Held, Judged, Shown, Verdict};

const GRACE: Duration = Duration::from_secs(60);

/// A copy that shows a root and a link at some seqs, is current or not, and has its tip.
#[derive(Default)]
struct Copy {
    tip: Option<u64>,
    operator_head: Option<u64>,
    roots: BTreeMap<u64, B256>,
    links: BTreeMap<u64, B256>,
    /// Whether no rebuilt link may stand at a passed seq, as the store's cap places one.
    no_links: bool,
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

    fn may_hold_link(&self, _seq: u64) -> bool {
        !self.no_links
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
    let mut copy = Copy { tip: Some(10), no_links: true, ..Copy::default() };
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
    assert_eq!(checks.judge(what, &mut copy, start + GRACE), Verdict::Missing { from: 4, to: 9 });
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
        Verdict::Missing { from: 5, to: 9 },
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
    assert_eq!(checks.judge(what, &mut copy, start + GRACE), Verdict::Missing { from: 6, to: 9 });
}

#[test]
fn an_empty_copy_names_the_range_from_the_first_command() {
    let mut copy = Copy { tip: None, ..Copy::default() };
    let mut checks = Checks::new(Duration::ZERO);
    let verdict = checks.judge(Judged::Head(4, hash(1)), &mut copy, Instant::now());
    assert_eq!(verdict, Verdict::Missing { from: 0, to: 4 });
}

/// A posting at a seq the copy has passed with no root there waits, as a rebuilt link stands after the commands since
/// its seq. It waits for a head the operator names after the posting was first judged, as the head before may predate
/// the link, and for the copy to pass it. Then, with still no root there, the posting differs.
#[test]
fn a_passed_seq_waits_for_the_operators_head_before_it_differs() {
    let mut copy = Copy { tip: Some(30), operator_head: Some(20), ..Copy::default() };
    let mut checks = Checks::new(GRACE);
    let now = Instant::now();
    let posted = Judged::Checkpoint(5, hash(1));
    assert_eq!(checks.judge(posted, &mut copy, now), Verdict::Waiting, "the head the copy passed may predate the link");
    copy.operator_head = Some(40);
    assert_eq!(checks.judge(posted, &mut copy, now), Verdict::Waiting, "a link may follow the new head's command");
    copy.tip = Some(41);
    assert_eq!(
        checks.judge(posted, &mut copy, now),
        Verdict::Differs { held: None },
        "the copy passed a head the operator named after the posting was first judged"
    );
}

/// A posting at a passed seq where a link may stand waits while the copy catches up toward the head the operator named
/// at the first judgment. The wait ends once the copy stalls for the grace, or at `LINK_WAIT_CEILING`. Past that head,
/// the wait runs at most the grace though the operator names no newer head. It then differs, and stays so.
#[test]
fn a_wait_for_a_link_at_a_passed_seq_ends_at_the_grace_and_stays_ended() {
    let mut copy = Copy { tip: Some(10), operator_head: Some(20), ..Copy::default() };
    let mut checks = Checks::new(GRACE);
    let now = Instant::now();
    let posted = Judged::Checkpoint(5, hash(1));
    assert_eq!(checks.judge(posted, &mut copy, now), Verdict::Waiting);
    copy.tip = Some(15);
    assert_eq!(checks.judge(posted, &mut copy, now + GRACE), Verdict::Waiting, "catching up toward the head");
    copy.tip = Some(18);
    assert_eq!(checks.judge(posted, &mut copy, now + 2 * GRACE), Verdict::Waiting, "still catching up");
    assert_eq!(checks.judge(posted, &mut copy, now + 3 * GRACE), Verdict::Differs { held: None }, "stalled");
    let other = Judged::Checkpoint(6, hash(1));
    copy.tip = Some(21);
    assert_eq!(checks.judge(other, &mut copy, now), Verdict::Waiting, "past the head, no newer one named");
    assert_eq!(checks.judge(other, &mut copy, now + GRACE), Verdict::Differs { held: None });
    assert_eq!(checks.judge(other, &mut copy, now + GRACE), Verdict::Differs { held: None }, "and stays ended");
}

/// A posting at a passed seq where a link may stand waits at most `LINK_WAIT_CEILING` from its first judgment. The
/// operator names a head the copy never reaches, and the copy keeps taking commands toward it. A grace longer than the
/// ceiling does not lengthen the wait.
#[test]
fn a_wait_for_a_link_ends_at_its_ceiling_whatever_head_is_named() {
    let ceiling = crate::watch::check::LINK_WAIT_CEILING;
    for grace in [GRACE, ceiling * 2] {
        let mut copy = Copy { tip: Some(10), operator_head: Some(1 << 62), ..Copy::default() };
        let mut checks = Checks::new(grace);
        let now = Instant::now();
        let posted = Judged::Checkpoint(5, hash(1));
        let mut at = now;
        while at < now + ceiling {
            assert_eq!(checks.judge(posted, &mut copy, at), Verdict::Waiting, "the copy moves toward the named head");
            copy.tip = copy.tip.map(|tip| tip + 1);
            at += GRACE / 2;
        }
        let verdict = checks.judge(posted, &mut copy, now + ceiling);
        assert_eq!(verdict, Verdict::Differs { held: None }, "at the ceiling, with a grace of {grace:?}");
    }
}

/// A false root at a passed seq where no rebuilt link may stand differs at once, whatever head the operator names.
#[test]
fn a_passed_seq_where_no_link_may_stand_differs_at_once() {
    let mut copy = Copy { tip: Some(10), operator_head: Some(20), no_links: true, ..Copy::default() };
    let mut checks = Checks::new(GRACE);
    assert_eq!(
        checks.judge(Judged::Checkpoint(5, hash(1)), &mut copy, Instant::now()),
        Verdict::Differs { held: None }
    );
}

/// A posting that waits for a link entry where the copy took the state keeps its wait's start across judgments that
/// find the root, so the wait ends at the grace. A wait that ended on a newer head the copy passed stays ended.
#[test]
fn a_wait_for_a_link_entry_ends_at_the_grace_across_judgments() {
    let mut copy = Copy { tip: Some(10), operator_head: Some(20), roots: [(5, hash(1))].into(), ..Copy::default() };
    let mut checks = Checks::new(GRACE);
    let (now, posted) = (Instant::now(), Judged::Checkpoint(5, hash(1)));
    assert_eq!(checks.judge(posted, &mut copy, now), Verdict::Matches);
    assert_eq!(checks.wait_for_head(posted, &copy, now), Some(Verdict::Waiting));
    assert_eq!(checks.judge(posted, &mut copy, now + GRACE), Verdict::Matches);
    assert_eq!(checks.wait_for_head(posted, &copy, now + GRACE), None, "the grace ran from the first judgment");
    let other = Judged::Checkpoint(6, hash(1));
    assert_eq!(checks.wait_for_head(other, &copy, now), Some(Verdict::Waiting));
    (copy.operator_head, copy.tip) = (Some(30), Some(31));
    assert_eq!(checks.wait_for_head(other, &copy, now), None, "the copy is past a newer head");
    copy.operator_head = Some(40);
    assert_eq!(checks.wait_for_head(other, &copy, now), None, "and the wait stays ended");
}

/// A link wait that began with no head known, as at a watcher's start before the stream's first heartbeat, goes on
/// while the copy catches up, and waits for the copy to pass the first head the operator then names.
#[test]
fn a_wait_begun_with_no_head_waits_for_the_first_head_named() {
    let mut copy = Copy { tip: Some(10), ..Copy::default() };
    let mut checks = Checks::new(GRACE);
    let (now, posted) = (Instant::now(), Judged::Checkpoint(5, hash(1)));
    assert_eq!(checks.judge(posted, &mut copy, now), Verdict::Waiting, "no head known");
    copy.tip = Some(15);
    assert_eq!(checks.judge(posted, &mut copy, now + GRACE), Verdict::Waiting, "the copy moves");
    copy.operator_head = Some(30);
    copy.tip = Some(20);
    assert_eq!(checks.judge(posted, &mut copy, now + 2 * GRACE), Verdict::Waiting, "short of the first head named");
    copy.tip = Some(31);
    assert_eq!(checks.judge(posted, &mut copy, now + 2 * GRACE), Verdict::Differs { held: None });
}
