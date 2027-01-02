//! A promoted member's start (#595). Once the schedule's promotion makes its standby key the vault's
//! signer, in a block the custody quorum agrees on, the member starts sequencing in process from its
//! copy, only if the copy holds both prefixes the promotion fixed: the outgoing epoch's latest head,
//! matched by link, and the vault's latest accepted checkpoint, matched by root. First it takes what
//! the members hold past its copy: from the member whose enclave confirmed the head, then from every
//! other member of the turn's set, round after round while one gives entries, then from the outgoing
//! operator's archive and its mirrors, each entry checked against the copy's seal chain, so it keeps
//! every command a member confirmed and its start check finds no member holding more. If it still
//! lacks a prefix, it raises Critical `promotion_start_refused` naming the range and keeps following,
//! so the next promotion passes it. It records the promotion beside its keys (`promotion.json`), reseals the standby key as
//! the turn's keys under the promotion's generation before its first command, takes the certificate
//! its standby obtained for its TLS key into its certificate store, and starts.
//!
//! A promotion after a strike that retired the outgoing signer first cuts the copy back to the checkpoint it fixed.
//! When the strike left the vault no checkpoint, the promotion fixed none, and the copy goes back to its genesis end
//! instead (`fixed`, `genesis`).
//!
//! A restart while the record stands resumes from the copy (`resume_promoted`), never through the cut
//! back to the vault's anchor a takeover makes: while the schedule at the latest agreed block records
//! the same promotion, with the same commitments, the vault names the key in the promotion's epoch, and
//! the registry names this release in the promotion's generation, it opens the resealed keys and starts
//! from its copy as the first start did, holding the outgoing signer to the identity the promotion
//! sealed with them; a release or generation moved on ends this release's term. A
//! promotion the latest block no longer records keeps it stopped until a final block passes the
//! promotion's time: then, if the final block records it, it resumes; if not, it quarantines what it
//! sequenced under it, setting the copy, the record and the resealed keys aside so nothing reopens
//! them, raises Critical `promotion_reorged`, and starts over as a member with a new standby key. A
//! promotion whose epoch the vault has since left ended as any turn does: the member follows, and the
//! record goes once a final block at or past the start's records the promotion.

use std::collections::BTreeSet;
use std::path::Path;

use alloy::primitives::{Address, B256};
use anyhow::Context;
use engine_core::types::AccountId;
use futures_util::future::BoxFuture;
use rcgen::PublicKeyData as _;
use sha2::{Digest as _, Sha256};
use tracing::{debug, error, info, warn};

use crate::checkpoints::CheckpointChain;
use crate::node::member::standby::Standby;
use crate::node::member::turn::Opened;
use crate::node::member::{Member, PostedHead, Replica, Sampling};
use crate::node::ready::{Moved, Ready, Start};
use crate::standby_key::chain::{Promotion, StandbyDomain};
use crate::tee::keys::{SealedEnd, SealedIdentity};
use crate::tee::sealing::KeyStore;

/// A promoted member's restart that refused its copy as the keys it resealed name it: the member stops.
#[derive(Debug)]
pub(crate) struct PromotedCopyRefused;

impl std::fmt::Display for PromotedCopyRefused {
    /// What happened.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the promoted copy does not stand as the keys it resealed name it")
    }
}

impl std::error::Error for PromotedCopyRefused {}

/// What a start finds of an earlier promotion's record.
pub(super) enum Resumed {
    /// No record, or one whose term has ended: the member follows.
    None,
    /// The same promotion stands: the member starts from its copy.
    Start(Box<Start>),
    /// The latest block lacks the promotion and no final block has passed it: the member waits.
    Wait,
}

impl<C: CheckpointChain, H: PostedHead, T: Sampling> Member<'_, C, H, T> {
    /// Starts this member as the operator `promotion` made it, from `opened`, its copy and replica.
    /// Error cases:
    /// - the copy does not stand under the outgoing signer's identity, its seals do not cover it or it does not end on
    ///   one (`outgoing::covered`), a rebuild of it does not replay (`refused_for_good`), cut back to that signer's
    ///   last seal it does not read back to it (`read_back`), or it lacks a prefix the promotion fixed once every
    ///   member was asked for the gap (Critical `promotion_start_refused`)
    /// - past a strike that left the vault no checkpoint, the copy holds no genesis end that this member's config would
    ///   write, or its genesis carried from another source than the source vault's last accepted checkpoint
    ///   (`fixed::struck_decision`, Critical `promotion_start_refused`)
    /// - the vault's record (`outgoing::recorded`) or, for a rebuild, the copy or the chain cannot be read, the copy's
    ///   genesis end or a carried genesis's source vault cannot be read, or the cut, the reseal, the record or the
    ///   start's reads fail: the start is tried again; a stop ends the member
    pub(super) async fn start_promoted(
        &mut self,
        standby: Standby,
        promotion: Promotion,
        opened: Opened,
        operator: Option<&crate::standby::Followed>,
    ) -> anyhow::Result<Start> {
        let (mut follower, mut stats, mut history, mut marks) = opened;
        let before = follower.replica().last_seq().unwrap_or(0);
        // A rebuild from the copy on disk holds the outgoing signer's seals to the key its live replica held them to.
        let expect: Vec<_> = outgoing(follower.replica()).into_iter().collect();
        let keep = [promotion.head_seq, promotion.checkpoint_seq];
        let (deadline, mut refused) = (tokio::time::Instant::now() + gap::BUDGET, BTreeSet::new());
        while let Some(source) =
            Box::pin(gap::fetch(&standby, &promotion, &mut follower, operator, (deadline, &refused))).await
        {
            // A refused entry may have left the replica ahead of the copy: it is built again from the copy.
            warn!(?source, "the copy refused a source's entries for the gap: asking the others on a rebuilt replica");
            refused.insert(source);
            // A rebuild whose copy does not replay stays so however often it is read; any other failure is retried.
            (follower, stats, history, marks) =
                match Box::pin(self.open_admitting(None, (None, expect.clone(), None), &keep)).await {
                    Err(e) if refused_for_good(&e) => {
                        return Err(refuse_start(standby, &promotion, e.context("the copy rebuilt for the gap")).await);
                    }
                    rebuilt => rebuilt.context("rebuilding the copy for the gap")?,
                };
        }
        // The copy stands only under its last signer's identity as a follower checked it or the vault records it.
        let recorded = recorded(follower.replica(), &self.operator_keys, &standby, promotion.signer_epoch).await?;
        let confirmed = match confirm_outgoing(follower.replica(), &self.operator_keys, recorded.as_ref()) {
            Ok(Some(confirmed)) => {
                match Box::pin(self.open_admitting(None, (None, vec![confirmed], None), &keep)).await {
                    Ok(rebuilt) => {
                        (follower, stats, history, marks) = rebuilt;
                        confirm_outgoing(follower.replica(), &self.operator_keys, recorded.as_ref()).and_then(|again| {
                            again.map_or(Ok(()), |_| Err(anyhow::anyhow!("the rebuilt replica expects no key")))
                        })
                    }
                    Err(e) if refused_for_good(&e) => {
                        Err(e.context("the copy does not stand under the outgoing signer's confirmed key"))
                    }
                    Err(e) => {
                        return Err(e.context("rebuilding the copy under the outgoing signer's confirmed key"));
                    }
                }
            }
            confirmed => confirmed.map(drop),
        };
        if let Err(e) = confirmed {
            return Err(refuse_start(standby, &promotion, e).await);
        }
        // A struck outgoing epoch's key signed what the log does not support. The promotion goes on from the checkpoint
        // it fixed, the vault's latest that the strike left. When the strike left the vault none, it goes on from the
        // copy's genesis end. It drops every command after that point, as a takeover does, and the start records the
        // rollback first.
        // The decision reads the copy and the source vault and cuts nothing. A failed read is tried again, as a failed
        // open of the copy is.
        let struck = match struck_decision(self.cfg, follower.replica(), &promotion).await? {
            Struck::Refused(refused) => return Err(refuse_start(standby, &promotion, refused).await),
            Struck::Cut(fixed) => Some(fixed),
            Struck::Keep => None,
        };
        if let Some(fixed) = struck {
            let to = fixed.seq();
            warn!(
                to,
                tip = ?follower.replica().last_seq(),
                ?fixed,
                "the outgoing epoch was struck: the promotion goes on from the point its copy is cut back to"
            );
            drop((follower, stats, history, marks));
            cut_back(&self.cfg.node.log_dir, &fixed)?;
            (follower, stats, history, marks) =
                match Box::pin(self.open_admitting(None, (None, expect.clone(), None), &keep)).await {
                    Err(e) if refused_for_good(&e) => {
                        return Err(refuse_start(standby, &promotion, e.context("the copy cut back")).await);
                    }
                    rebuilt => rebuilt?,
                };
            if follower.replica().last_seq() != Some(to) {
                let ended = anyhow::anyhow!(
                    "the copy cut back to seq {to} reads back ending at {:?}",
                    follower.replica().last_seq()
                );
                return Err(refuse_start(standby, &promotion, ended).await);
            }
        }
        // The outgoing signer's commands past its last seal are provisional: the promotion goes on from that seal,
        // so every run end in the log stays sealed. A copy that already ends on that seal is kept whole; one with no
        // seal of the signer was refused above.
        else if let Some(clean) = provisional(follower.replica()) {
            warn!(to = clean.seq, tip = ?follower.replica().last_seq(), "the promotion goes on from the outgoing signer's last seal");
            let expect = outgoing(follower.replica()).map_or(expect, |identity| vec![identity]);
            drop((follower, stats, history, marks));
            cut_with_rollback(&self.cfg.node.log_dir, &clean)?;
            // A cut copy that does not replay, or not to that seal, stays so however often it is read: the start is
            // refused, as the restart's is; a copy that cannot be read, a failed read of the chain and a stop are not.
            (follower, stats, history, marks) =
                match Box::pin(self.open_admitting(None, (None, expect, None), &keep)).await {
                    Err(e) if refused_for_good(&e) => {
                        return Err(refuse_start(standby, &promotion, e.context("the cut copy")).await);
                    }
                    rebuilt => rebuilt?,
                };
            // The copy read again from disk holds exactly the commands the live replica held under that seal.
            if let Err(changed) = read_back(follower.replica(), &clean) {
                return Err(refuse_start(standby, &promotion, changed).await);
            }
        }
        // The vault's checkpoint at the copy's tip may be one no member received: the copy's state
        // there anchors the start when its root is the vault's.
        if follower.replica().last_seq() == Some(promotion.checkpoint_seq) {
            follower.capture_tip();
        }
        // The copy stands as a whole replay of it would under the outgoing signer's identity, each of that signer's
        // runs covered by its seals and the copy ending on one, and holds both prefixes the promotion fixed.
        let identity = outgoing(follower.replica());
        let standing = covered(&mut follower, identity.as_ref(), true).and_then(|()| {
            missing(follower.replica(), &promotion).map_or(Ok(()), |missing| {
                Err(anyhow::anyhow!("its copy lacks {missing}, which no member could give it"))
            })
        });
        if let Err(e) = standing {
            return Err(refuse_start(standby, &promotion, e).await);
        }
        let tip = follower.replica().last_seq().unwrap_or(0);
        let candidate = standby.candidate();
        let dir = self.cfg.tee.sealing.as_ref().context("a member seals its keys")?.dir.clone();
        Record::new(candidate, standby.address(), promotion, tip + 1).write(&dir)?;
        let keys = standby.into_keys().await?;
        // A restart before this member's first write finds no journal MAC of its own in the copy, which may end in a
        // listed segment none can follow: the copy's end as its replica verified it, with the lines its writer took
        // since the last MAC, is sealed with the keys instead, in the reseal, the write after which a restart resumes
        // the promotion, so the restart keeps the copy. The outgoing signer's identity, which no entry of the copy
        // binds, is sealed beside it for every restart. Lines a read could not know (`journal::lines`) bind nothing.
        if let Some((at, link)) = follower.replica().end() {
            let sealed = identity.as_ref().map(|(signer, key)| SealedIdentity::of(*signer, key));
            let lines = follower.lines().unwrap_or(B256::ZERO);
            keys.end_promotion_at(SealedEnd { seq: at.seq, index: at.index, link, lines }, sealed);
        }
        // Resealed before the first command, so a restart opens the key as the turn's keys only.
        let store = keys.reseal(promotion.generation)?;
        self.launch(store, promotion, candidate, (follower, stats, history, marks), before).await
    }

    /// Starts this member, the operator `promotion` made it, from its copy in `opened` under the
    /// resealed keys in `store`, `before` being the copy's tip when the promotion was seen.
    /// Error cases:
    /// - the start's reads fail (see `Ready::read_promoted`)
    async fn launch(
        &mut self,
        store: KeyStore,
        promotion: Promotion,
        candidate: AccountId,
        (follower, stats, history, marks): Opened,
        before: u64,
    ) -> anyhow::Result<Start> {
        let tip = follower.replica().last_seq().unwrap_or(0);
        let enclave = store.keys().enclave_key()?;
        let signer = AccountId(enclave.address());
        // Before the start's reads open the member's certificate store, a restart's included.
        let tls_key_sha256 = Sha256::digest(store.keys().tls_key()?.subject_public_key_info()).into();
        crate::node::member::standby::certificate::promoted(self.cfg, &self.start, &tls_key_sha256);
        let (takings, previous) = (follower.replica().takings(), store.keys().log_check);
        let reassigned = crate::node::log_check::read_promoted(&self.vault, takings, previous, &promotion).await?;
        let read = Ready::read_promoted(
            self.cfg,
            &self.start,
            &self.metrics,
            (signer, enclave.pq_public_key()),
            candidate,
            follower.replica(),
            promotion,
            self.time.sample(),
        );
        let mut ready = read.await?;
        ready.reassigned = Some(reassigned);
        info!(turn = promotion.turn, position = promotion.position, %signer, after = tip,
            "promoted: starting from the copy under the standby key");
        let moved = Moved { after: before, entries: tip.saturating_sub(before), bytes: 0 };
        Ok(Start { replica: Replica { follower, stats, history, marks }, store, ready, moved, feeds: None })
    }

    /// A start's check for an earlier promotion's record (see the module doc): the start from the copy
    /// while the same promotion stands, a wait while the chain has not settled it, and otherwise the
    /// record cleared, or the promotion's history quarantined, for the member to follow.
    /// Error cases:
    /// - the record, the chain or the resealed keys cannot be read, or the copy cannot be read for a reason a retry may
    ///   not meet again; the caller waits
    /// - the copy's tail is not this enclave's, or it ends short of the end the keys seal, does not replay under the
    ///   identities they name, does not end on the outgoing signer's seal (`outgoing::covered`) or lacks a prefix the
    ///   promotion fixed (Critical `log_tail_unauthenticated`, `TailUnauthenticated`, `EndUnauthenticated` or
    ///   `PromotedCopyRefused`): the member stops
    pub(super) async fn resume_promoted(&mut self) -> anyhow::Result<Resumed> {
        let sealing = self.cfg.tee.sealing.as_ref().context("a member seals its keys")?;
        let Some(record) = Record::load(&sealing.dir)? else { return Ok(Resumed::None) };
        let key_file = crate::tee::sealing::file_for(&sealing.dir, &self.release, record.generation);
        if record.quarantining {
            quarantine(&self.cfg.node.log_dir, &sealing.dir, &key_file, &record)?;
            return Ok(Resumed::None);
        }
        let opened = KeyStore::open(&sealing.dir, self.sealer.as_ref(), self.release.config_sha256, record.generation)?;
        let Some(store) =
            opened.filter(|store| store.keys().enclave_key().is_ok_and(|key| key.address() == record.key.0))
        else {
            // The reseal never completed: the standby seal still holds the key, and opens as the
            // promotion's while it stands (`Standby::open`).
            return Ok(Resumed::None);
        };
        let log_heads = self.cfg.log_heads.as_ref().context("[log_heads]")?.contract;
        let chain = crate::custody::StandbyReader::connect_named(&self.cfg.custody, log_heads, "promotion")?;
        let vault = Address::from(self.cfg.custody.vault.parse::<AccountId>()?.0);
        let read: BoxFuture<'_, anyhow::Result<(Standing, u64)>> = Box::pin(async {
            let domain = StandbyDomain::read(&chain, self.cfg.custody.chain_id, vault).await?;
            let standing = record.standing_at_start(&chain, &domain, B256::from(self.release.id()), &sealing.dir);
            Ok((standing.await?, record.carried(&chain, &domain).await?))
        });
        let (standing, carried) = read.await?;
        let promotion = Promotion { carried, ..record.promotion() };
        let dirs = (self.cfg.node.log_dir.as_path(), sealing.dir.as_path(), key_file.as_path());
        if let Some(resumed) = settle(standing, &record, dirs)? {
            return Ok(resumed);
        }
        // The promotion's fixed head and checkpoint stay checkable however far the copy has run past.
        let keep = [promotion.head_seq, promotion.checkpoint_seq];
        // The copy is this enclave's own log since the promotion: its journal binds its tail, as a start's does, and
        // the replica built from it holds its own seals to its key. The anchors outside it are read before anything is
        // cut, and a read that fails stops the start: the vault's latest checkpoint, which this key posts, the posted
        // log head or the outgoing epoch's head the promotion fixed, whichever is later, and the checkpoint the
        // promotion fixed, from which the walk starts on a copy built from a snapshot or trimmed by the local window
        // before this key's first seal.
        let latest = self.vault.observe(crate::checkpoints::View::Latest, &[]).await?;
        let parent = match &latest.state.checkpoint {
            Some((seq, root)) => {
                Some(crate::log::CheckpointParent { has_checkpoint: true, seq: *seq, root: root.parse()? })
            }
            None => None,
        };
        let posted = match &self.heads {
            Some(heads) => heads.posted_head().await?.map(|(_, head)| head),
            None => None,
        };
        let head = crate::log_heads::Head { seq: promotion.head_seq, link: promotion.head_link };
        let posted = posted.into_iter().chain([head]).max_by_key(|head| head.seq);
        let fixed = (promotion.checkpoint_seq > 0).then(|| crate::tee::keys::Head {
            seq: promotion.checkpoint_seq,
            root: promotion.checkpoint_root.to_string(),
        });
        let anchored = (parent, fixed, posted, store.keys().promotion_end);
        // The key is opened again after the open's wait, so no future holds it across one.
        crate::node::recovery::recover_tail(self.cfg, &store.keys().enclave_key()?, anchored.clone())?;
        // The replica holds the outgoing signer's entries and seals to the identity the promotion confirmed and sealed
        // with the keys, which neither the end nor a MAC binds, never to the copy's own `signer` entries.
        let (expecting, identity) = restart_expects(&store.keys(), record.key)?;
        // A copy that does not replay under them is refused for good, as a tail an anchor names is; a copy that cannot
        // be read (`log::unreadable`), a failed read of the chain and a stop are not.
        // Its own writes in the copy, from the sealed end on, are held to its journal again as the replica reads them.
        let journal = crate::node::recovery::own_journal(self.cfg, &store.keys().enclave_key()?, anchored.clone())?;
        let admitting = (Some(record.key), expecting, Some(journal));
        let mut opened = match Box::pin(self.open_admitting(None, admitting, &keep)).await {
            Err(e) if refused_for_good(&e) => return Err(refuse_copy(e)),
            opened => opened?,
        };
        let (key, replica, lines) = (store.keys().enclave_key()?, opened.0.replica(), opened.0.lines());
        let (tail, end, broken) = (replica.tail(), replica.end(), replica.journal_broken());
        let read = crate::log::journal::frontier::ReadEnd { tail, end, lines, broken };
        crate::node::recovery::authenticate_tail(self.cfg, &key, anchored, &read)?;
        // This key's runs before its first seal are outstanding after a crash, so the cover is settled but not finished.
        covered(&mut opened.0, identity.as_ref(), false).map_err(refuse_copy)?;
        if let Some(missing) = missing(opened.0.replica(), &promotion) {
            return Err(refuse_copy(anyhow::anyhow!("it lacks {missing}")));
        }
        let before = opened.0.replica().last_seq().unwrap_or(0);
        info!(
            turn = record.turn,
            position = record.position,
            from_seq = record.from_seq,
            "the promotion stands: resuming from the copy"
        );
        let start = self.launch(store, promotion, record.candidate, opened, before).await?;
        Ok(Resumed::Start(Box::new(start)))
    }
}

/// Pages Critical `log_tail_unauthenticated` for the promoted copy a restart refused, `refused`, and marks the refusal
/// (`PromotedCopyRefused`), for the member to stop (`standby::unauthenticated_tail`): reading the copy again refuses it
/// again.
fn refuse_copy(refused: anyhow::Error) -> anyhow::Error {
    let refused = refused.context(PromotedCopyRefused);
    error!(alert = "log_tail_unauthenticated", "refusing to serve: {refused:#}");
    refused
}

/// Pages Critical `promotion_start_refused` for `promotion` with why the promoted member cannot start from its copy,
/// `refused`, and stops the standby side, so the next promotion passes this member; returns `refused`.
pub(in crate::node::member) async fn refuse_start(
    standby: Standby,
    promotion: &Promotion,
    refused: anyhow::Error,
) -> anyhow::Error {
    error!(
        alert = "promotion_start_refused",
        turn = promotion.turn,
        position = promotion.position,
        "the promoted member cannot start: {refused:#}; the next promotion passes it"
    );
    standby.stop().await;
    refused
}

/// What a start does with an earlier promotion's `record` whose promotion the chain shows `standing`,
/// with the copy in `log_dir`, the sealing directory `sealing` and the resealed keys in `key`: `None`
/// while it stands, for the start to resume from the copy; otherwise follow or wait, and once a reorg
/// removed it, follow with its history quarantined.
/// Error cases:
/// - the record cannot be removed, or the quarantine fails
fn settle(
    standing: Standing,
    record: &Record,
    (log_dir, sealing, key): (&Path, &Path, &Path),
) -> anyhow::Result<Option<Resumed>> {
    match standing {
        Standing::Stands => Ok(None),
        Standing::Ended => {
            info!(
                turn = record.turn,
                "the promotion's signer epoch has ended, or the registry names another release or generation: the \
                 member follows"
            );
            std::fs::remove_file(sealing.join(RECORD)).context("removing the promotion record")?;
            Ok(Some(Resumed::None))
        }
        Standing::Passed => {
            info!(
                turn = record.turn,
                "the promotion's term has ended at the latest block, before a final block records it: the member \
                 follows and keeps the record until one does"
            );
            Ok(Some(Resumed::None))
        }
        Standing::Unsettled => {
            warn!(
                turn = record.turn,
                position = record.position,
                "the latest block no longer records the promotion that made this key the vault's signer, and no final \
                 block has settled it: waiting, signing nothing"
            );
            Ok(Some(Resumed::Wait))
        }
        Standing::Behind => {
            debug!(turn = record.turn, "the latest agreed block is older than the promotion's: waiting");
            Ok(Some(Resumed::Wait))
        }
        Standing::Gone => {
            quarantine(log_dir, sealing, key, record)?;
            Ok(Some(Resumed::None))
        }
    }
}

/// Sets aside what a promotion a reorg removed left: the copy, which holds what this member sequenced
/// under it, the resealed keys and the record, each renamed beside where it was, so no start reopens
/// them and the member rebuilds its copy from the archive. Raises Critical `promotion_reorged`.
/// Error cases:
/// - a rename fails
fn quarantine(log_dir: &Path, sealing: &Path, key: &Path, record: &Record) -> anyhow::Result<()> {
    // The phase is recorded first, so a start after a crash at any rename below finishes the rest.
    if !record.quarantining {
        Record { quarantining: true, ..*record }.write(sealing)?;
    }
    // The promotion's block time keeps a later promotion at the same assignment from reusing the name.
    let suffix = format!("quarantined-{}-{}-{}", record.turn, record.position, record.at);
    let aside = |path: &Path| -> anyhow::Result<()> {
        let mut renamed = path.as_os_str().to_owned();
        renamed.push(format!(".{suffix}"));
        match std::fs::rename(path, &renamed) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).with_context(|| format!("setting {} aside", path.display())),
        }
    };
    let sync = |dir: &Path| std::fs::File::open(dir).and_then(|dir| dir.sync_all());
    aside(key)?;
    sync(sealing).context("syncing the sealing directory")?;
    aside(log_dir)?;
    if let Some(parent) = log_dir.parent() {
        sync(parent).context("syncing the log's directory")?;
    }
    // The record goes last: until it does, every start finishes the quarantine.
    aside(&sealing.join(RECORD))?;
    sync(sealing).context("syncing the sealing directory")?;
    error!(
        alert = "promotion_reorged",
        turn = record.turn,
        position = record.position,
        "a final block no longer records the promotion that made this key the vault's signer: the history \
         sequenced from seq {} is quarantined beside the log ({suffix}), the key is set aside, and the member \
         registers a new standby key",
        record.from_seq
    );
    Ok(())
}

mod fixed;
mod gap;
mod genesis;
pub(crate) use fixed::missing;
#[cfg(test)]
use fixed::struck_resume;
use fixed::{Struck, cut_back, struck_decision};
mod outgoing;
use outgoing::{confirm_outgoing, covered, cut_with_rollback, outgoing, provisional, recorded, restart_expects};
mod record;
pub(crate) use record::{RECORD, Record, Standing};
mod refusals;
use refusals::read_back;
pub(in crate::node::member) use refusals::refused_for_good;
#[cfg(test)]
mod tests;
pub(crate) mod watch;
