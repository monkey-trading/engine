//! A member's copy whose tail the operator in effect's log refuses as a rollback, when a final block
//! shows no log will ever extend it: an orphaned promotion's tail (commands a promoted key sealed
//! under a promotion a reorg removed), or a superseded one (commands an ended signer epoch's key
//! sealed past the head that epoch posted last, or any it sealed when it posted none, which the
//! promotion that ended it fixed with the vault's checkpoint and the successor's log holds: a failed
//! operator's unconfirmed tail, restarted as a member; or any it sealed in an epoch a strike marked, whose heads the
//! promotion fixed none of, as its successor resumed from the vault's checkpoint before them). The member
//! sets the copy aside as evidence and rebuilds it from that operator's archive.

use std::ffi::OsString;
use std::path::Path;

use alloy::primitives::{Address, B256};
use alloy::sol_types::SolCall;
use anyhow::Context;
use engine_core::types::{AccountId, Millis};
use futures_util::future::BoxFuture;
use tracing::{error, warn};

use crate::custody::StandbyReader;
use crate::handover::assigned::skip_taken::{self, SkipTaken};
use crate::liveness::chain::{StoredHead, stored_head};
use crate::log_check::own_candidates;
use crate::node::member::standby::applies;
use crate::node::member::turn::Opened;
use crate::node::member::{Member, PostedHead, Sampling};
use crate::sequencer::replay::LiveReplay;
use crate::standby::Followed;
use crate::standby_key::chain::{AgreedBlock, StandbyChain, recent_signers};

/// How far past the last stamp of a copy's tail a final block must be before the tail's key counts as
/// one no promotion named: block times may trail true time, and a promotion's block comes before its
/// member's first stamp.
const ORPHAN_MARGIN_S: u64 = 300;

/// What a final block shows of a copy's tail that the followed enclave's log refuses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tail {
    /// A key no recent signer epoch names sealed it (`orphaned`).
    Orphaned,
    /// The key of signer epoch `epoch`, which has ended, sealed it past `head_seq`, the head that
    /// epoch posted last (`superseded`).
    Superseded { epoch: u64, head_seq: u64 },
}

/// Whether a copy whose last command `sealer` sealed at `stamp_ms`, refused by the log of the followed
/// enclave `followed`, holds an orphaned promotion's tail: another key, which the vault at a final block
/// `ORPHAN_MARGIN_S` past the stamp, at `final_time_s`, names in none of its recent epochs (`named`).
fn orphaned(sealer: AccountId, followed: AccountId, stamp_ms: Millis, final_time_s: u64, named: &[AccountId]) -> bool {
    let settled =
        u64::try_from(stamp_ms / 1000).is_ok_and(|stamp| final_time_s >= stamp.saturating_add(ORPHAN_MARGIN_S));
    sealer != followed && settled && !named.contains(&sealer)
}

/// The signer epoch a copy's tail was sealed in, once it has ended: the newest of `epochs` (the vault's
/// recent signer epochs at a final block, oldest first) naming `sealer`, below the vault's `latest`.
fn ended_epoch(sealer: AccountId, latest: u64, epochs: &[(u64, AccountId)]) -> Option<u64> {
    let named = epochs.iter().rev().find(|(_, signer)| *signer == sealer);
    named.map(|(epoch, _)| *epoch).filter(|epoch| *epoch < latest)
}

/// Whether a copy ending at `last_seq`, holding the prefix `held` at the seq of `head`, the head an
/// ended epoch posted last, runs past that head on its history: `LogHeads` takes no head of an epoch
/// once it has ended, and a promotion fixes this one, so nothing past it binds a successor. An epoch
/// that posted no head bound nothing past the vault's checkpoint its promotion fixed, which the
/// successor's log holds: any tail it sealed is superseded.
fn superseded((head_seq, head_link): (u64, B256), held: Option<B256>, last_seq: u64) -> bool {
    head_seq == 0 || (last_seq > head_seq && held == Some(head_link))
}

alloy::sol! {
    function epochStruck(uint64 epoch) external view returns (bool);
}

/// What a final block shows of the vault's recent signers, and of the last head of the epoch a copy's
/// tail was sealed in, once that epoch has ended: none counted for an epoch a strike marked, as no promotion fixes
/// such an epoch's head.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Final {
    /// The block's time, in seconds.
    time: u64,
    /// The keys the vault names in its recent signer epochs.
    named: Vec<AccountId>,
    /// The ended epoch, and the newest head `LogHeads` holds for it.
    ended: Option<(u64, StoredHead)>,
}

/// Who may have written a copy's provisional tail, as its records say (`taken`), for `owns`.
struct Taken {
    /// The seq of the copy's latest `TurnTaken`, and the turn it names.
    seq: u64,
    turn: u64,
    /// The members that may have sequenced from that `TurnTaken` through the tail's end: its own, and each the schedule
    /// promoted or skipped to after it, as the log mirrored them (`Takings::sequenced`).
    candidates: std::collections::BTreeSet<AccountId>,
    /// Whether a later turn than the `TurnTaken`'s had begun by the tail's end.
    later_turn: bool,
}

/// What the final block `block` shows for a tail `sealer` sealed, with the vault and `LogHeads` at
/// `contracts`.
/// Error cases:
/// - a read fails
async fn read_final(
    block: &impl AgreedBlock,
    (vault, log_heads): (Address, Address),
    sealer: AccountId,
) -> anyhow::Result<Final> {
    let (latest, epochs) = recent_signers(block, vault).await?;
    let ended = match ended_epoch(sealer, latest, &epochs) {
        Some(epoch) if struck(block, vault, epoch).await? => Some((epoch, StoredHead::default())),
        Some(epoch) => Some((epoch, stored_head(block, log_heads, epoch).await?)),
        None => None,
    };
    Ok(Final { time: block.time(), named: epochs.into_iter().map(|(_, signer)| signer).collect(), ended })
}

/// Whether a strike marked signer epoch `epoch` at `block` (`CheckpointStore.epochStruck`); false on a vault deployed
/// before strikes, which reverts the read.
/// Error cases:
/// - the read fails for another reason
async fn struck(block: &impl AgreedBlock, vault: Address, epoch: u64) -> anyhow::Result<bool> {
    let store = crate::checkpoints::store::address(AccountId(vault.0.0));
    match block.call("standby_epoch_struck", store, epochStruckCall { epoch }.abi_encode().into()).await {
        Ok(out) => Ok(epochStruckCall::abi_decode_returns(&out)?),
        Err(e) if format!("{e:#}").contains("revert") => Ok(false),
        Err(e) => Err(e),
    }
}

/// What `seen` shows of the tail of `replica`, which the log of the followed enclave `followed`
/// refuses: `None` when neither rule sets it aside.
fn tail_of(seen: &Final, replica: &LiveReplay, followed: AccountId) -> Option<Tail> {
    let (sealer, last_seq) = (replica.tip_sealer()?, replica.last_seq()?);
    let stamp = replica.link_at(last_seq)?.ts;
    if sealer == followed {
        return None;
    }
    if orphaned(sealer, followed, stamp, seen.time, &seen.named) {
        return Some(Tail::Orphaned);
    }
    let (epoch, head) = seen.ended?;
    let held = replica.link_at(head.seq).map(|link| link.link);
    superseded((head.seq, head.link), held, last_seq).then_some(Tail::Superseded { epoch, head_seq: head.seq })
}

/// Moves the copy at `dir` aside to `<dir>.<suffix>` and syncs its parent, returning where it went.
/// Error cases:
/// - the rename or the sync fails
fn set_aside(dir: &Path, suffix: &str) -> std::io::Result<OsString> {
    let mut aside = dir.as_os_str().to_owned();
    aside.push(format!(".{suffix}"));
    std::fs::rename(dir, &aside)?;
    dir.parent().map_or(Ok(()), |parent| std::fs::File::open(parent)?.sync_all())?;
    Ok(aside)
}

impl<C: crate::checkpoints::CheckpointChain, H: PostedHead, T: Sampling> Member<'_, C, H, T> {
    /// What the member does with its copy when the log of `operator`, the operator in effect, refuses the copy's tail,
    /// `evidence` saying how: a tail another signer sealed past its last clean seal, which a promotion went on from, is
    /// provisional and cut back to that seal (`standby::ProvisionalScan`, `cut_provisional`), never below the clean
    /// seal its replica verified, and never a tail this node wrote (`owns`); an orphaned or superseded tail, a
    /// replaced operator's own among them, is set aside (`set_aside_tail`), the copy in `follower` closed either way for
    /// the next open to follow on from there; otherwise, or when the cut fails, it pages the rollback.
    pub(in crate::node::member) async fn rolled_back(
        &mut self,
        follower: &mut Option<Opened>,
        operator: &Followed,
        evidence: &str,
    ) {
        let replica = follower.as_ref().map(|(replica, ..)| replica.replica());
        let verified = replica.and_then(LiveReplay::clean).map(|clean| clean.seq);
        let (cfg, sealer, release) = (self.cfg, self.sealer.as_ref(), self.release);
        // Asked only once the copy holds a provisional tail: the keys' every read derives a sealing key.
        let own = || {
            let sealed = || sealed_enclaves(cfg, sealer, release.config_sha256);
            let records = replica.and_then(|replica| taken(replica.takings(), replica.last_seq()?));
            let operator = cfg.operator().map(|operator| operator.address);
            let own = replica.zip(operator.ok()).map(|(replica, operator)| own_candidates(replica.engine(), operator));
            let seal = |seq| sealer_at(&cfg.node.log_dir, seq);
            let skipped = || cfg.tee.sealing.as_ref().and_then(|sealing| skip_taken::newest(&sealing.dir, &release));
            owns(replica.and_then(LiveReplay::tip_sealer), records, own.as_ref(), seal, skipped, sealed)
        };
        if let Some(seq) = self.provisional.cut(&cfg.node.log_dir, operator.enclave, verified, own) {
            *follower = None;
            if !self.cut_provisional(seq) {
                self.episodes.rolled_back(&operator.origin, evidence);
            }
        } else if let Some((replica, ..)) = follower.as_ref()
            && Box::pin(self.set_aside_tail(replica, operator.enclave)).await
        {
            *follower = None;
        } else {
            self.episodes.rolled_back(&operator.origin, evidence);
        }
    }

    /// Cuts the copy, which no follower holds open, back to the command at `seq`, the one its provisional tail follows
    /// (`rolled_back`), for the next open to follow the operator in effect on from there, with no rollback page: what it
    /// drops is a failed operator's provisional tail. Whether it did; a cut that fails leaves the rollback to page.
    fn cut_provisional(&self, seq: u64) -> bool {
        warn!(seq, "the copy's tail past its last signer's last seal is provisional: it goes on from that seal");
        crate::standby::cut_to_seal(&self.cfg.node.log_dir, seq)
            .inspect_err(|e| warn!("cutting the copy's provisional tail failed: {e:#}"))
            .is_ok()
    }

    /// Sets the copy aside when the operator in effect's log refuses it and a final block shows its tail
    /// is an orphaned promotion's or a superseded epoch's (see `Tail`): the member then rebuilds its copy
    /// from that operator's archive, and the set-aside copy keeps the tail as evidence. Raises Critical
    /// `promotion_reorged` for an orphaned tail and Warning `superseded_tail_set_aside` for a superseded
    /// one. Returns whether it did; a failed read leaves the copy, and the rollback page, as they were.
    pub(in crate::node::member) async fn set_aside_tail(
        &self,
        follower: &crate::standby::Follower,
        followed: AccountId,
    ) -> bool {
        let replica = follower.replica();
        let (Some(sealer), Some(seq)) = (replica.tip_sealer(), replica.last_seq()) else { return false };
        if sealer == followed || !applies(self.cfg) {
            return false;
        }
        let read = async {
            let log_heads = self.cfg.log_heads.as_ref().context("[log_heads]")?.contract;
            let chain = StandbyReader::connect_named(&self.cfg.custody, log_heads, "orphans")?;
            let vault = Address::from(self.cfg.custody.vault.parse::<AccountId>()?.0);
            let block = chain.finalized().await?;
            read_final(&block, (vault, log_heads), sealer).await
        };
        let read: BoxFuture<'_, anyhow::Result<Final>> = Box::pin(read);
        let tail = match read.await.map(|seen| tail_of(&seen, replica, followed)) {
            Ok(Some(tail)) => tail,
            Ok(None) => return false,
            Err(e) => {
                warn!("reading whether the copy's tail can be set aside failed: {e:#}");
                return false;
            }
        };
        let dir = &self.cfg.node.log_dir;
        let suffix = match tail {
            Tail::Orphaned => format!("orphaned-{seq}"),
            Tail::Superseded { .. } => format!("superseded-{seq}"),
        };
        let aside = match set_aside(dir, &suffix) {
            Ok(aside) => aside,
            Err(e) => {
                warn!(path = %dir.display(), "setting the copy aside failed: {e}");
                return false;
            }
        };
        let aside = Path::new(&aside).display();
        match tail {
            Tail::Orphaned => error!(
                alert = "promotion_reorged",
                key = %sealer,
                seq,
                "the copy's tail through seq {seq} was sealed by {sealer}, which a final block names in no signer \
                 epoch: a reorg removed the promotion that named it; the copy is set aside ({aside}) and rebuilt \
                 from the operator in effect's archive"
            ),
            Tail::Superseded { epoch, head_seq } => warn!(
                alert = "superseded_tail_set_aside",
                key = %sealer,
                epoch,
                seq,
                "the copy's commands {}..={seq} were sealed by {sealer} past the last head its signer epoch \
                 {epoch} posted, and a final block shows that epoch ended: the operator in effect's log does not \
                 hold them; the copy is set aside ({aside}) and rebuilt from that operator's archive",
                head_seq + 1
            ),
        }
        true
    }
}

/// The key that sealed the command at `seq` in the copy in `dir`, if the copy holds it sealed and can be read.
fn sealer_at(dir: &Path, seq: u64) -> Option<AccountId> {
    let segments = crate::log::list_segments(dir).ok()?;
    let (_, path) = segments.iter().rev().find(|(first, _)| *first <= seq)?;
    let file = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    let mut found = None;
    // The read stops at the command, or ends at the segment's end or a line it cannot read: either way, done.
    let _ = crate::log::read_lines(file, |n, line| match crate::log::parse_line(n, line) {
        Ok(Some(crate::log::LogEntry::Command(command))) if command.sequenced.seq == seq => {
            found = command.seal.map(|seal| seal.signer);
            Err(crate::log::Stop.into())
        }
        _ => Ok(()),
    });
    found
}

/// What the copy's `takings` say of who may have written its tail, ending at the command at `tip` (`Taken`); `None`
/// when no `TurnTaken` names who held the turn then.
fn taken(takings: &crate::log_check::Takings, tip: u64) -> Option<Taken> {
    let (seq, _) = takings.last()?;
    let sequencers = takings.sequenced(None, tip)?;
    let (turn, candidates) = (sequencers.in_office.0, sequencers.candidates);
    Some(Taken { seq, turn, candidates, later_turn: takings.began_by(tip) > takings.began_by(seq) })
}

/// Whether the copy's provisional tail is this node's own writes as the operator: its sealer, `sealer` as the replica
/// holds it, is one of the keys this node sealed (`sealed`), unless `taken` shows another member's turn under that
/// same key: the copy's latest `TurnTaken`, sealed by it (read through `sealer_at`), names none of this node's
/// candidates, `own` when known, nor does any promotion or skip mirrored after it, nor the skip that passed this member
/// that turn under that key, as the record beside its keys tells (`skipped`, a skip's mirror reaching the log only once
/// it is final), and no later turn had begun by the tail's end.
/// Handovers pass a turn's keys from member to member, so a member that held them in an earlier turn holds the same
/// address, and such a turn's commands are its own member's; a key a promotion put in office past that `TurnTaken` is
/// the promoted member's alone, and a turn reassigned since, or begun after it, has a member this cannot name. A
/// sealer, or keys, it cannot read count as its own: the caller then cuts nothing, and sets the copy aside or pages.
fn owns(
    sealer: Option<AccountId>,
    taken: Option<Taken>,
    own: Option<&std::collections::BTreeSet<AccountId>>,
    sealer_at: impl FnOnce(u64) -> Option<AccountId>,
    skipped: impl FnOnce() -> Option<SkipTaken>,
    sealed: impl FnOnce() -> Option<std::collections::BTreeSet<AccountId>>,
) -> bool {
    let Some(sealer) = sealer else { return true };
    let another = taken.is_some_and(|taken| {
        !taken.later_turn
            && own.is_some_and(|own| taken.candidates.is_disjoint(own))
            && sealer_at(taken.seq) == Some(sealer)
            && !skipped().is_some_and(|skip| skip.turn == taken.turn && skip.key == sealer)
    });
    if another {
        return false;
    }
    sealed().is_none_or(|sealed| sealed.contains(&sealer))
}

/// The enclave addresses of the keys this node sealed as the operator in `cfg`'s sealing directory, in this release,
/// `sealer` running the config whose SHA-256 is `config_sha256` (`KeyStore::sealed_enclaves`); `None`, under a warning,
/// when they cannot be read.
fn sealed_enclaves(
    cfg: &crate::config::NodeConfig,
    sealer: &dyn crate::tee::sealing::Sealer,
    config_sha256: [u8; 32],
) -> Option<std::collections::BTreeSet<AccountId>> {
    let Some(sealing) = &cfg.tee.sealing else { return Some(Default::default()) };
    crate::tee::sealing::KeyStore::sealed_enclaves(&sealing.dir, sealer, config_sha256)
        .inspect_err(|e| warn!("reading the keys this node sealed failed: {e:#}"))
        .ok()
}

#[cfg(test)]
mod tests;
