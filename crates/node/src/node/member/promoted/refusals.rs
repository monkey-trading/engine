//! Which failures of a promoted member's start, or of its restart, refuse its copy for good: those that reading the
//! same bytes again meets again. A stop, a copy that cannot be read and a failed read of the chain are tried again.

use crate::node::member::turn::{CopyRefused, Stopping};
use crate::sequencer::journal::Sealable;
use crate::sequencer::replay::LiveReplay;

/// Whether an open of the copy that failed with `e` refused the copy for good: it does not replay (`CopyRefused`),
/// and the failure was neither a stop (`Stopping`) nor a read that failed for want of reading it (`log::unreadable`).
pub(in crate::node::member) fn refused_for_good(e: &anyhow::Error) -> bool {
    e.is::<CopyRefused>() && !e.is::<Stopping>() && !crate::log::unreadable(e)
}

/// Checks that `replica`, the copy read again from disk after the promotion cut it back to the clean seal `clean`,
/// holds exactly the commands the live replica held under that seal: it ends at the seal's command, with its prefix.
/// Error cases:
/// - it ends at another command, or with another prefix: the copy changed on disk under the cut
pub(super) fn read_back(replica: &LiveReplay, clean: &Sealable) -> anyhow::Result<()> {
    let (last, link) = (replica.last_seq(), replica.head_link());
    anyhow::ensure!(
        (last, link) == (Some(clean.seq), clean.prefix),
        "the copy changed on disk under the promotion's cut: it ends at seq {last:?} with prefix {link}, where its \
         replica held seq {} with prefix {}",
        clean.seq,
        clean.prefix
    );
    Ok(())
}
