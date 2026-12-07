//! What a replica records as it applies the copy's entries, and the signers' ML-DSA keys it expects before it reads
//! them.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::ensure;
use engine_core::types::AccountId;

use crate::history::derived::RowsStore;
use crate::history::marks::fold::MarkFold;
use crate::log::journal::frontier::OwnJournal;
use crate::log_check::answer::CheckedHeads;
use crate::sequencer::replay::LiveReplay;
use crate::stats::Stats;

/// What a replica records as it applies entries: the dashboard record, the folded marks, the checkpoints it
/// verified and the store of each command's derived rows; the signers whose ML-DSA keys it expects before it reads
/// the copy, as a promotion's rebuild holds the outgoing signer's seals to its live replica's key, and a promoted
/// member's restart its own and the outgoing signer's to the keys it sealed (`Expect`); and the journal a promoted
/// member's restart holds the MACs of its own writes in the copy to (`LiveReplay::hold_journal`).
pub(crate) type Records = (
    Option<Stats>,
    Option<Rc<RefCell<MarkFold>>>,
    Option<CheckedHeads>,
    Option<Arc<RowsStore>>,
    Vec<Expect>,
    Option<OwnJournal>,
);
/// A signer and the ML-DSA key a replica expects of it (`LiveReplay::expect`).
pub(crate) type Expect = (AccountId, Option<engine_wire::PqPublicKey>);

/// `replica`, recording what `records` names as it applies each entry (see `Follower::open_pinned`), its dashboard
/// record put at `record`, the one a daily snapshot the replica starts from carries (`Stats::restore`), or started
/// over when there is none.
/// Error cases:
/// - the replica's expectation of a signer's key does not stand on what it took before it read the copy
pub(super) fn recording_from(
    mut replica: LiveReplay,
    (stats, marks, checked, rows, expect, journal): &Records,
    record: Option<crate::stats::Record>,
) -> anyhow::Result<LiveReplay> {
    for (signer, key) in expect {
        ensure!(replica.expect(*signer, key.clone()), "the replica took {signer}'s seals under another key");
    }
    if let Some(journal) = journal {
        replica.hold_journal(journal.clone());
    }
    match (stats, record) {
        (Some(stats), Some(record)) => {
            stats.restore(record);
            replica.record_stats_continuing(stats.clone());
        }
        (Some(stats), None) => replica.record_stats_with(stats.clone()),
        (None, _) => {}
    }
    if let Some(checked) = checked {
        replica.record_checked_with(checked.clone());
    }
    if let Some(rows) = rows {
        replica.store_rows_in(rows.clone());
    }
    if let Some(marks) = marks {
        // Each build folds the copy's marks from its start, and none of a tail an earlier one dropped.
        marks.borrow_mut().restart();
        let marks = marks.clone();
        replica.sample_marks_with(Box::new(move |market, ts, mark| marks.borrow_mut().sample(market, ts, mark)));
    }
    Ok(replica)
}
