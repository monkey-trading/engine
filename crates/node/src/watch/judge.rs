//! What a poll makes of what the chain shows: each posted checkpoint and the posted head judged against the
//! copy, the alerts raised for what does not hold and resolved when it no longer shows, the signed heads the
//! stream carried kept, and the progress saved.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use engine_core::eip712::B256;
use tracing::{error, info, warn};

use crate::custody::Observed;
use crate::watch::Watcher;
use crate::watch::chain::HeadVerdict;
use crate::watch::chain::WatchChain;
use crate::watch::check::{Judged, Verdict};
use crate::watch::reads::read_again;
use crate::watch::state::State;

/// Where an open posting was seen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Seen {
    /// Read by the walk in this block.
    At(u64),
    /// Only as the vault's latest, in the agreed block of this number: its own block is at or before it.
    Latest(u64),
    /// In the progress file, at a block the progress had passed.
    Carried,
}

/// An alert a poll found open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Open {
    /// A posting the copy holds another root or link for.
    Differs(Judged),
    /// A posting whose commands the copy cannot get.
    Missing(Judged),
    /// A posted head whose link the copy has passed and no longer retains.
    Unchecked(Judged),
    /// A posted head the copy does not hold whose ML-DSA half does not verify: signed by the ECDSA key alone.
    Forged(Judged),
    /// A signed head from the stream the copy holds another link for, under this signer epoch.
    StreamHead(u64),
    /// A posted checkpoint whose fields the store keeps differ from the copy's entry at its seq, and the field.
    Fields(Judged, &'static str),
    /// A posted checkpoint whose entry a gap the copy took from chain lacks, and the gap's first and last seq.
    Unauthenticated(Judged, u64, u64),
    /// A posted checkpoint the log holds as a rebuilt link, whose root the copy could not replay to.
    Rebuilt(Judged),
    /// The replay refused the operator's log.
    Refused,
}

/// The fields of a checkpoint that a link signed again, or rebuilt over another parent, may carry differently at the same
/// seq and root: its points root, epoch, assignment and signer. Its root, prefix, inputs digest, seal link and stamp
/// are the state's and the log's at the seq, which no signing changes.
const RESIGNABLE: [&str; 7] = ["points root", "epoch", "turn", "position", "release", "generation", "signer"];

/// What the vault's checkpoint store keeps of a posted checkpoint, against the copy.
enum Fields {
    /// The store's record is not read yet, or the copy has yet to read the log past the posting's seq.
    Unread,
    Match,
    /// The named field differs, as the message says.
    Differ(&'static str, String),
    /// The copy's gap from the first to the last seq lacks the entry: what the replica holds matches, and the fields
    /// only an entry stands for are unchecked.
    Unauthenticated(u64, u64),
    /// The log holds the checkpoint as a rebuilt link, logged after its seq: every field matches the link, and the
    /// copy could not replay to its seq, so its root and its other fields are the link's own, unchecked.
    Rebuilt,
}

/// Compares `stored`, what the checkpoint store keeps at `seq`, with the copy: with the v3 checkpoint entry the replay
/// verified there, every field (`StoredCheckpoint::check`). With none, the prefix and stamp of the command the replica
/// holds there, or that a gap's edge proved a checkpoint at (`LiveReplay::proved`), and the inputs digest the replica
/// holds there, which it keeps for good where the edge proved one (`LiveReplay::inputs_at`); then, once the replica has
/// read past `seq` itself, the posting differs while its signer epoch is `epoch`, the vault's current one, as the log
/// holds no v3 checkpoint there to sign its seal link, points root, epoch or assignment. One whose entry a gap the copy
/// took from chain lacks, as the next command's seal proved, is unauthenticated in those fields, whichever epoch posted
/// it. Otherwise one of an ended epoch matches: a promotion leaves the outgoing key's last checkpoint so when its entry
/// reached no member. Until the replica reads past `seq` the posting waits, and before the snapshot the replica went on
/// from, it compares what it holds. A store that keeps nothing there, which a posting's own transaction never leaves,
/// has nothing to compare.
fn fields(
    stored: Option<&crate::checkpoints::store::StoredCheckpoint>,
    replica: &crate::sequencer::replay::LiveReplay,
    (seq, epoch): (u64, u64),
) -> Fields {
    let Some(stored) = stored else { return Fields::Unread };
    if stored.signer.is_zero() {
        return Fields::Match;
    }
    let differs = |e: anyhow::Error| {
        let field = e.downcast_ref::<crate::checkpoints::store::Differs>().map_or("record", |d| d.field);
        Fields::Differ(field, format!("{e:#}"))
    };
    // A rebuilt link at the seq stands for it when the store's record is the link's rather than the entry's, as when a
    // promoted key rebuilt a seq the outgoing key had logged a checkpoint at and never posted.
    let link = replica.rebuilt_link(seq).filter(|link| stored.check(link).is_ok());
    if let Some(entry) = replica.verified_checkpoint(seq).filter(|_| link.is_none()) {
        return stored.check(entry).map_or_else(differs, |()| Fields::Match);
    }
    // A link's root is checked where the replica took the state at its seq (`LiveReplay::want_link_roots`), and its
    // prefix, stamp and inputs digest below, as a posting's with no entry are.
    if link.is_some() && replica.root_at(seq).is_none() {
        return Fields::Rebuilt;
    }
    if let Some(other) = replica.rebuilt_link(seq).filter(|_| link.is_none()) {
        return stored.check(other).map_or_else(differs, |()| Fields::Rebuilt);
    }
    // A checkpoint a gap's edge proved is compared on the prefix and stamp the replay took there, which nothing lets go
    // of. Another is compared on the link the replica holds at its seq, or else on the checkpoint entry it verified
    // there, as for a link at the seq of an entry whose command the replica no longer retains.
    let entry = replica.verified_checkpoint(seq).and_then(|entry| entry.v3.as_ref());
    let held = match replica.proved(seq) {
        Some(proved) => Some((proved.prefix, proved.stamp.to_string())),
        None => replica.link_at(seq).map(|held| (held.link, held.ts.to_string())),
    };
    let held = held.or_else(|| entry.map(|v3| (v3.prefix, v3.stamp.to_string())));
    // In the store's order; the inputs digest wherever the replica holds it at the seq.
    let inputs = replica.inputs_at(seq).map(|inputs| inputs.to_string());
    let compared = [
        held.as_ref().map(|(prefix, _)| ("prefix", prefix.to_string(), B256::from(stored.prefix.0).to_string())),
        inputs.map(|inputs| ("inputs", inputs, B256::from(stored.inputs.0).to_string())),
        held.map(|(_, stamp)| ("stamp", stamp, stored.stamp.to_string())),
    ];
    if let Some((field, held, vault)) = compared.into_iter().flatten().find(|(_, held, vault)| held != vault) {
        return Fields::Differ(
            field,
            format!("checkpoint {seq}'s {field} is {vault} in the vault, and the copy holds {held}"),
        );
    }
    if link.is_some() {
        return Fields::Match;
    }
    match (replica.walked(seq), replica.gap_lacking_checkpoint(seq)) {
        // A gap's missing entry stays unauthenticated whichever epoch posted it.
        (Some(true), Some((first, last))) => Fields::Unauthenticated(first, last),
        (Some(true), None) if stored.epoch < epoch => {
            warn!(
                seq,
                epoch = stored.epoch,
                "the log holds no checkpoint at seq {seq}, which an ended epoch's key posted"
            );
            Fields::Match
        }
        (Some(true), None) => Fields::Differ(
            "entry",
            format!(
                "the log holds no v3 checkpoint at seq {seq}, which the vault's posting names, so no seal link, \
                 points root, epoch or assignment of the log's stands for it"
            ),
        ),
        (Some(false), _) => Fields::Match,
        (None, _) => Fields::Unread,
    }
}

/// The judgment of `stored`, a posted link at `seq` the replica took no state at, on the prefix, stamp and inputs
/// digest the copy's replay to `seq` reached.
fn replayed_fields(
    seq: u64,
    stored: &crate::checkpoints::store::StoredCheckpoint,
    reached: &crate::watch::links::Reached,
) -> Fields {
    let compared = [
        ("prefix", reached.claim.logged.to_string(), B256::from(stored.prefix.0).to_string()),
        ("inputs", reached.inputs.to_string(), B256::from(stored.inputs.0).to_string()),
        ("stamp", reached.stamp.to_string(), stored.stamp.to_string()),
    ];
    match compared.into_iter().find(|(_, held, vault)| held != vault) {
        Some((field, held, vault)) => Fields::Differ(
            field,
            format!("rebuilt link {seq}'s {field} is {vault} in the vault, and the copy's replay reaches {held}"),
        ),
        None => Fields::Match,
    }
}

impl<C: WatchChain> Watcher<'_, C> {
    /// Judges what `observed`, the events scanned so far and the postings still open show against the copy.
    /// Error cases:
    /// - the progress cannot be written
    pub(super) fn judge(&mut self, observed: &Observed) -> anyhow::Result<()> {
        let now = Instant::now();
        let mut open = BTreeSet::new();
        let blocks: BTreeMap<(u64, B256), u64> =
            self.scan.events().iter().map(|event| ((event.seq, event.root), event.block)).collect();
        let mut postings: BTreeSet<(u64, B256)> = blocks.keys().copied().collect();
        postings.extend(observed.latest);
        // An open posting first seen as the latest, before its block was read, gets its block once it is read.
        for (posting, seen) in &mut self.open_postings {
            if let (Seen::Latest(_), Some(read)) = (*seen, blocks.get(posting)) {
                *seen = Seen::At(*read);
            }
        }
        // A posting seen past the progress that a whole pass over the chain no longer shows was undone by a
        // reorganisation: it is no longer posted, so it is not judged, and its alert resolves. One the progress file
        // holds, or at a block the progress has passed, was final when it was kept; one read, or seen as the latest,
        // at a block past the pass's last is one the pass could not show.
        if self.scan.pass_done() {
            let (settled, target) = (self.scan.settled_through(), self.scan.target());
            let (latest, saved) = (observed.latest, &self.saved_open);
            self.open_postings.retain(|posting, seen| {
                saved.contains(posting)
                    || matches!(seen, Seen::At(block) if *block <= settled || *block > target)
                    || matches!(seen, Seen::Latest(at) if *at > target)
                    || blocks.contains_key(posting)
                    || latest == Some(*posting)
            });
        }
        postings.extend(self.open_postings.keys().copied());
        // A match is kept only while its posting is in this pass or open, so settling always finds it.
        self.matched.retain(|posting| postings.contains(posting));
        if let Some(why) = self.following.refused() {
            error!(alert = "watch_replay_refused", "the replay refused the operator's log and following ended: {why}");
            open.insert(Open::Refused);
        }
        let link_cap = self.link_cap;
        if let Some(follower) = self.following.follower() {
            if let Some(cap) = link_cap {
                follower.want_link_roots(cap);
            }
            // A chain of links the vault takes next starts at its latest checkpoint.
            if let Some((seq, _)) = observed.latest {
                follower.anchor_posted(seq);
            }
        }
        let judged = self.following.follower().is_some();
        if let Some(follower) = self.following.follower() {
            for posting in &postings {
                if self.matched.contains(posting) {
                    continue;
                }
                let (seq, root) = *posting;
                let what = Judged::Checkpoint(seq, root);
                // A rebuilt link's root is the one the copy replays to at its seq (`links`).
                let verdict = match self.link_roots.verdict(seq, root, follower) {
                    Some(verdict) => verdict,
                    None => self.checks.judge(what, follower, now),
                };
                let stored = self.stored.get(posting);
                let mut verdict = verdict;
                // While a replay to a link runs, the posting is still compared with the link the copy holds.
                let replaying = self.link_roots.running(seq);
                let compared = (matches!(verdict, Verdict::Matches) || replaying).then(|| {
                    let fields = fields(stored, follower.replica(), (seq, observed.epoch));
                    // A link the copy replayed to is held to the prefix, stamp and inputs digest the replay reached
                    // there, as a posting with no entry is; it stays unauthenticated only where the replay failed.
                    match (fields, self.link_roots.reached(seq), stored) {
                        (Fields::Rebuilt, Some(reached), Some(stored)) => replayed_fields(seq, stored, &reached),
                        (fields, ..) => fields,
                    }
                });
                // A field that differs from the link's own is a mismatch whatever root the replay reaches.
                if replaying && matches!(compared, Some(Fields::Differ(..))) {
                    verdict = Verdict::Matches;
                }
                // A link stands in the log after the commands since its seq. A copy that took the state where one may
                // stand, and holds no entry there yet, waits to pass the operator's head before the entry is missing.
                // A posting that differs from the copy's checkpoint there only in what a link signed again, or over
                // another parent, may carry waits the same way. The copy's link may be of an earlier epoch than the
                // vault's record, or its entry one the vault refused beside a link the copy has yet to read.
                let link_epoch =
                    follower.replica().rebuilt_link(seq).and_then(|link| link.v3.as_ref()).map(|v3| v3.epoch);
                let resigned = stored.zip(link_epoch).is_some_and(|(stored, epoch)| epoch < stored.epoch);
                let may_link = resigned || follower.replica().may_hold_link(seq);
                let compared = match compared {
                    Some(Fields::Differ(field, why))
                        if may_link && (field == "entry" || RESIGNABLE.contains(&field)) =>
                    {
                        match self.checks.wait_for_head(what, follower, now) {
                            Some(waiting) => {
                                verdict = waiting;
                                None
                            }
                            None => Some(Fields::Differ(field, why)),
                        }
                    }
                    compared => compared,
                };
                match (verdict, compared) {
                    (Verdict::Matches, Some(Fields::Unread)) => {}
                    (Verdict::Matches, Some(Fields::Differ(field, why))) => {
                        error!(
                            alert = "watch_checkpoint_mismatch", seq, field, posted_root = %root,
                            "the vault stored a checkpoint whose fields differ from the copy's: {why}"
                        );
                        self.open_postings.entry(*posting).or_insert(seen_at(&blocks, posting, observed));
                        // A posting compared on the copy's link keeps it while the episode is open, so the replica
                        // passing its window changes neither the field nor the verdict.
                        follower.keep_link_present(seq);
                        open.insert(Open::Fields(what, field));
                    }
                    (Verdict::Matches, Some(Fields::Rebuilt)) => {
                        warn!(
                            alert = "watch_checkpoint_unauthenticated", seq, posted_root = %root,
                            "the log holds the checkpoint at seq {seq} as a rebuilt link, logged after the copy had \
                             passed its seq: its fields match the link, and the copy could not replay to its seq to \
                             check its root"
                        );
                        self.open_postings.entry(*posting).or_insert(seen_at(&blocks, posting, observed));
                        if !self.reread.contains(posting) {
                            self.reread.push_back(*posting);
                        }
                        open.insert(Open::Rebuilt(what));
                    }
                    (Verdict::Matches, Some(Fields::Unauthenticated(first, last))) => {
                        warn!(
                            alert = "watch_checkpoint_unauthenticated", seq, gap_first = first, gap_last = last,
                            posted_root = %root,
                            "the copy took seqs {first} to {last} from chain, which lack the checkpoint entry at seq \
                             {seq}: its root, prefix, inputs digest and stamp match the copy, and its seal link, \
                             points root, epoch and assignment are unauthenticated; the copy has passed seq {seq}, so \
                             only an entry read from outside the copy could close this"
                        );
                        self.open_postings.entry(*posting).or_insert(seen_at(&blocks, posting, observed));
                        follower.keep_link_present(seq);
                        // What the store keeps is read again at the posting's turn in the queue, final or not. A
                        // strike leaves nothing there, which resolves the page. A posting again at the same seq and
                        // root is compared.
                        read_again(&mut self.reread, *posting);
                        open.insert(Open::Unauthenticated(what, first, last));
                    }
                    // A posting in a block not yet final may be replaced by one with the same seq and root and other
                    // fields, so its match stays provisional. Its record is let go, so it is judged again only on a
                    // record read later. It waits its turn in the queue for that read, so the provisional postings
                    // never hold back the first read of a newer posting, however many of them wait.
                    (Verdict::Matches, _)
                        if !blocks.get(posting).is_some_and(|block| final_through(observed, *block)) =>
                    {
                        self.stored.remove(posting);
                        read_again(&mut self.reread, *posting);
                    }
                    (Verdict::Matches, _) => {
                        info!(seq, root = %root, "the vault's checkpoint matches the replay");
                        self.matched.insert(*posting);
                        self.open_postings.remove(posting);
                        self.stored.remove(posting);
                        follower.forget_root(seq);
                    }
                    (Verdict::Differs { held }, _) => {
                        let replay = held.map_or_else(
                            || "none: the copy holds no checkpoint there and had passed it".to_owned(),
                            |root| root.to_string(),
                        );
                        error!(
                            alert = "watch_root_mismatch", seq, posted_root = %root,
                            "the vault accepted a checkpoint whose root the replay does not reach: posted {root}, replay {replay}"
                        );
                        self.open_postings.entry(*posting).or_insert(seen_at(&blocks, posting, observed));
                        open.insert(Open::Differs(what));
                    }
                    (Verdict::Missing { from, to }, _) => {
                        warn!(
                            alert = "watch_log_missing", seq, posted = %root, kind = "checkpoint",
                            "the copy cannot get commands {from} to {to}, which a posted checkpoint covers"
                        );
                        self.open_postings.entry(*posting).or_insert(seen_at(&blocks, posting, observed));
                        open.insert(Open::Missing(what));
                    }
                    // A false root must not wait unpaged for a replay that can outlast the challenge window.
                    (Verdict::Waiting, _) if self.link_roots.running(seq) => {
                        warn!(
                            alert = "watch_checkpoint_unauthenticated", seq, posted_root = %root,
                            "the log holds the checkpoint at seq {seq} as a rebuilt link, logged after the copy had \
                             passed its seq with no state taken there: the copy is replaying to its seq to check its \
                             root"
                        );
                        self.open_postings.entry(*posting).or_insert(seen_at(&blocks, posting, observed));
                        open.insert(Open::Rebuilt(what));
                    }
                    (Verdict::Waiting | Verdict::Unretained, _) => {}
                }
            }
            if let Some((seq, link)) = observed.head {
                // The link of a head it replaces is let go, unless a posting not yet matched names its seq; the
                // newest's is kept while it stays the newest.
                if let Some(previous) = self.last_head.replace(seq).filter(|previous| *previous != seq)
                    && !postings.iter().any(|posting| posting.0 == previous && !self.matched.contains(posting))
                {
                    follower.release(previous);
                }
                let what = Judged::Head(seq, link);
                let head = (observed.epoch, (seq, link));
                let checked = self.head_checked.as_ref().filter(|(checked, _)| *checked == head).map(|(_, v)| v);
                let forged = match checked {
                    Some(HeadVerdict::Forged(why)) => Some(why.clone()),
                    _ => None,
                };
                let unread = if self.head_unread == Some(head) { "; its ML-DSA half could not be checked" } else { "" };
                match (self.checks.judge(what, follower, now), forged) {
                    // A head the copy does not hold that the operator's ML-DSA key never signed is a forgery by the
                    // ECDSA key alone, not the operator's history: the key is exposed.
                    (Verdict::Differs { .. } | Verdict::Missing { .. } | Verdict::Unretained, Some(why)) => {
                        error!(
                            alert = "watch_head_forged", seq, posted_link = %link,
                            "the LogHeads contract holds a head of signer epoch {} the copy does not, whose ML-DSA half does not verify, so the enclave's ECDSA key signed it alone: {why}",
                            observed.epoch
                        );
                        open.insert(Open::Forged(what));
                    }
                    (Verdict::Differs { held }, None) => {
                        error!(
                            alert = "watch_head_mismatch", seq, posted_link = %link, source = "log_heads",
                            "the LogHeads contract holds a head the copy does not: posted {link}, copy {}{unread}",
                            held.map_or_else(|| "none".to_owned(), |link| link.to_string())
                        );
                        open.insert(Open::Differs(what));
                    }
                    (Verdict::Missing { from, to }, None) => {
                        warn!(
                            alert = "watch_log_missing", seq, posted = %link, kind = "head",
                            "the copy cannot get commands {from} to {to}, which a posted log head covers{unread}"
                        );
                        open.insert(Open::Missing(what));
                    }
                    (Verdict::Unretained, _) => {
                        warn!(
                            alert = "watch_head_unchecked", seq, posted_link = %link,
                            "the LogHeads contract holds a head the copy has passed and no longer retains the link of"
                        );
                        open.insert(Open::Unchecked(what));
                    }
                    (Verdict::Matches | Verdict::Waiting, _) => {}
                }
            }
            while let Ok(head) = self.head_rx.try_recv() {
                self.heads.keep(head);
            }
            self.heads.retry();
            if let Err(e) = self.following.stream_status(observed.epoch) {
                error!(
                    alert = "watch_head_mismatch",
                    epoch = observed.epoch,
                    source = "stream",
                    "a head the operator signed names a link the copy does not hold: {e:#}"
                );
                open.insert(Open::StreamHead(observed.epoch));
            }
        }
        if !judged {
            // Nothing was checked this poll, so nothing is resolved: the alerts open stay open.
            open.extend(self.open.iter().filter(|alert| !matches!(alert, Open::Refused)));
        }
        self.checks.retain(|what| match what {
            Judged::Checkpoint(seq, root) => postings.contains(&(*seq, *root)),
            Judged::Head(seq, link) => observed.head == Some((*seq, *link)),
        });
        self.link_roots.retain(|seq| postings.iter().any(|posting| posting.0 == seq));
        self.resolve(open);
        self.settle(observed)
    }

    /// Resolves the alerts the last poll had open that this one does not find.
    fn resolve(&mut self, open: BTreeSet<Open>) {
        for gone in self.open.difference(&open) {
            match gone {
                Open::Differs(Judged::Checkpoint(seq, root)) => {
                    info!(alert_resolved = "watch_root_mismatch", seq = *seq, posted_root = %root, "the checkpoint is no longer posted");
                }
                Open::Differs(Judged::Head(seq, link)) => {
                    info!(alert_resolved = "watch_head_mismatch", seq = *seq, posted_link = %link, source = "log_heads", "the head is no longer posted");
                }
                Open::Missing(Judged::Checkpoint(seq, root)) => {
                    info!(alert_resolved = "watch_log_missing", seq = *seq, posted = %root, kind = "checkpoint", "the copy holds the commands");
                }
                Open::Missing(Judged::Head(seq, link)) => {
                    info!(alert_resolved = "watch_log_missing", seq = *seq, posted = %link, kind = "head", "the copy holds the commands");
                }
                Open::StreamHead(epoch) => {
                    info!(
                        alert_resolved = "watch_head_mismatch",
                        epoch = *epoch,
                        source = "stream",
                        "the copy holds the heads' links"
                    );
                }
                Open::Unchecked(Judged::Head(seq, link)) => {
                    info!(alert_resolved = "watch_head_unchecked", seq = *seq, posted_link = %link, "the head is no longer posted");
                }
                Open::Forged(Judged::Head(seq, link)) => {
                    info!(alert_resolved = "watch_head_forged", seq = *seq, posted_link = %link, "the forged head is no longer posted");
                }
                Open::Fields(Judged::Checkpoint(seq, root), field) => {
                    info!(alert_resolved = "watch_checkpoint_mismatch", seq = *seq, field = *field, posted_root = %root, "the checkpoint's stored field matches the copy, or it is no longer posted");
                }
                Open::Unauthenticated(Judged::Checkpoint(seq, root), first, last) => {
                    info!(alert_resolved = "watch_checkpoint_unauthenticated", seq = *seq, gap_first = *first, gap_last = *last, posted_root = %root, "the checkpoint is no longer posted, or its fields differ");
                }
                Open::Rebuilt(Judged::Checkpoint(seq, root)) => {
                    info!(
                        alert_resolved = "watch_checkpoint_unauthenticated",
                        seq = *seq,
                        posted_root = %root,
                        "the checkpoint is no longer posted, the copy's replay checked its root, or its fields differ"
                    );
                }
                Open::Unchecked(Judged::Checkpoint(..))
                | Open::Rebuilt(Judged::Head(..))
                | Open::Forged(Judged::Checkpoint(..))
                | Open::Fields(Judged::Head(..), _)
                | Open::Unauthenticated(Judged::Head(..), ..)
                | Open::Refused => {}
            }
        }
        self.open = open;
    }

    /// Moves the progress over the finalized blocks whose events all matched or are open, and saves it with the open
    /// postings it went past.
    /// Error cases:
    /// - the progress cannot be written
    fn settle(&mut self, observed: &Observed) -> anyhow::Result<()> {
        let (matched, open, inputs) = (&self.matched, &self.open_postings, self.inputs.as_ref());
        // A posting whose input counters are held but not judged once final waits for that judgment too.
        let moved = self.scan.settle(observed.finalized.map(|block| block.number), |event| {
            let posting = (event.seq, event.root);
            (matched.contains(&posting) || open.contains_key(&posting))
                && inputs.is_none_or(|inputs| !inputs.pending(&posting))
        });
        let settled = self.scan.settled_through();
        // What the replica kept for a posting that has settled is let go, the walk never reading it again, unless the
        // newest head is at its seq.
        if let Some(follower) = self.following.follower() {
            for (posting, block) in blocks_of(&self.scan) {
                if block <= settled && self.matched.contains(&posting) && self.last_head != Some(posting.0) {
                    follower.release(posting.0);
                }
            }
        }
        // An open posting seen at a block past the progress is found again by the walk; one at or before it is not.
        let saved = &self.saved_open;
        let kept: Vec<(u64, B256)> = self
            .open_postings
            .iter()
            .filter(|(posting, seen)| saved.contains(posting) || matches!(seen, Seen::At(block) if *block <= settled))
            .map(|(posting, _)| *posting)
            .collect();
        if moved || kept != self.saved_open {
            let state = State {
                chain_id: self.cfg.custody.chain_id,
                vault: self.cfg.custody.vault.clone(),
                settled_through: settled,
                open: kept.clone(),
            };
            self.state.save(&state)?;
            self.saved_open = kept;
        }
        Ok(())
    }
}

/// Whether `block` is final at the poll that read `observed`.
fn final_through(observed: &Observed, block: u64) -> bool {
    observed.finalized.is_some_and(|finalized| block <= finalized.number)
}

/// Where `posting`, judged at the poll that read `observed`, was seen: in the block the walk read it in, or else as
/// the vault's latest in the poll's agreed block.
fn seen_at(blocks: &BTreeMap<(u64, B256), u64>, posting: &(u64, B256), observed: &Observed) -> Seen {
    blocks.get(posting).map_or(Seen::Latest(observed.at.number), |block| Seen::At(*block))
}

/// The postings the scan holds, with the block each was read at.
fn blocks_of(scan: &crate::watch::chain::Scan) -> Vec<((u64, B256), u64)> {
    scan.events().iter().map(|event| ((event.seq, event.root), event.block)).collect()
}
