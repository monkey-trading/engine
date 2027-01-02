//! How a replay checks its command seals: every seal in full, or every seal's form and in full only the
//! first and last seal of each run, as `engine replay` does. A run is the longest stretch of consecutive
//! commands within one checkpoint interval whose seals name one signer and domain. Its last seal signs a
//! link that chains every command, stamp and event set since the interval's start, which the previous
//! checkpoint's seq and root begin, so a valid last seal authenticates every command of the run as one its
//! signer chained. The first seal is checked too, so a run whose seals were relabelled to name the signer of
//! the run after it, merging the two, fails at its first seal, as one relabelled to name the signer of the
//! run before it fails at its last. The seals between are checked only for form: the link leaves seals out.
//! A run ends at a checkpoint, at a command whose seal names another signer, domain or signer epoch, or is of
//! the other seal format, or has none, and where the replay ends or fails, so it never spans a change of the
//! signer or epoch its seals name. A v2 seal signs its seq and epoch too, so a run's ends also authenticate its
//! epoch.
//!
//! # Which replays check which seals
//!
//! `engine replay` checks seals at run ends, unless `--every-seal` is given. The public functions in
//! `sequencer::replay` that accept no `SealChecks` argument, such as `replay_path`, also check seals at run ends.
//!
//! These replays that the node runs check every seal in full:
//!
//! - recovery's replay at a start;
//! - the log-head prefix pass (`log_heads::prefix::verify_from`);
//! - a member's replica build;
//! - the replay of a log copy taken from another node (`replay_copy`).
//!
//! Each of these replays checks the seals on worker threads ahead of the replay where it can (`log::SealsAhead`).
//! When the workers cannot start, the replay checks each seal in place. It also checks each seal in place when the
//! log cannot be read a second time. A seal for which no worker has given a verdict is checked in place too.
//!
//! Other passes over the log check no seal. Among them are these:
//!
//! - The rebuild of the history index at a start. It reads the entries that recovery's replay read, and requires
//!   their fingerprint to match that replay's (`rebuild_history_view`).
//! - A history repair, which runs beside the sequencer. The index it rebuilds must reach the command prefix of a
//!   trusted history head, which binds every command it reads (`rebuild_history_prefix`).
//! - A replay that derives commands' rows again, such as a rollover's financing rows (`history::derived`). A member's
//!   derivation of the rows before its replica's daily snapshot is one (`RowsStore::derive_retained`). Such a replay
//!   checks no more than that each command gives the events that the log holds for the command.
//! - The binding of a posted log head, or of a history head, to a checkpoint by the commands between them
//!   (`log_heads::prefix::since` and `bind_history`). It hashes the commands' bytes and compares the result with a
//!   signed prefix.
//! - The check of the log before a daily snapshot's checkpoint (`replay::verified_back`). It checks that each
//!   command's link extends the one before it, as the snapshot's carried links say.
//! - `engine flow-report`, which applies the log's commands without checking the log's signatures.

use std::collections::BTreeMap;

use anyhow::Context;
use engine_core::eip712::{B256, Signature};
use engine_core::types::AccountId;
use engine_wire::PqPublicKey;

use crate::log::command_seal::signs;
use crate::log::{CommandSeal, PqSeal, SealsAhead};

/// How a replay checks its command seals.
pub(super) enum Seals {
    /// Every seal in full before its command applies: in place, or ahead of the replay (`SealsAhead`).
    Every(Option<SealsAhead>),
    /// Every seal's form, and each run's first seal in full when the run opens and its last when it ends.
    RunEnds(Runs),
}

/// The run a replay checking run ends has open.
#[derive(Default)]
pub(super) struct Runs {
    open: Option<Run>,
    /// Each signer's last `pq` seal, the key it verifies under and whether the replay checked its prefix, checked in
    /// full once the replay ends: through its prefix it covers every command before it, so the seals before it add
    /// nothing to check. One whose prefix the replay does not compute covers only the commands since the last
    /// checkpoint, through its link, so it is checked at the next checkpoint (`verify_unprefixed_pq`).
    last_pq: BTreeMap<AccountId, (PqSeal, PqPublicKey, bool)>,
    /// How many seals were checked in full: each run's first, and its last when it is another.
    #[cfg(test)]
    checked: u64,
}

/// A run: its first and last command's seq, how many seals it holds, and the last command's seal and the
/// digest it signs, whose first seal has been checked in full.
struct Run {
    first: u64,
    last: u64,
    /// How many seals the run holds, counted apart from the seqs, which the engine has yet to check.
    seals: u64,
    /// The last seal, whose deployment, signer and epoch every seal of the run names.
    seal: CommandSeal,
    signature: Signature,
    /// The digest the last seal signs (`CommandSeal::digest`).
    digest: [u8; 32],
}

impl Default for Seals {
    /// Every seal in full, in place.
    fn default() -> Self {
        Seals::Every(None)
    }
}

impl Seals {
    /// Checks `seal`, the seal of the command at `seq` whose link is `link`: in full, or, at run ends,
    /// its form, the open run ending first when `seal` names another signer or domain, and in full when it
    /// opens a run.
    /// Error cases:
    /// - the seal is invalid (`CommandSeal::verify`) or, at run ends, malformed (`CommandSeal::well_formed`)
    /// - the run it ends does not verify (`end_run`), or it opens a run and does not verify
    pub(super) fn check(&mut self, seq: u64, seal: &CommandSeal, link: B256) -> anyhow::Result<()> {
        match self {
            Seals::Every(Some(ahead)) => ahead.verify(seq, seal, link),
            Seals::Every(None) => seal.verify(seq, link),
            Seals::RunEnds(runs) => runs.take(seq, seal, link),
        }
    }

    /// Ends the open run, if any, checking its last seal in full.
    /// Error cases:
    /// - the run's last seal does not verify over its link
    pub(super) fn end_run(&mut self) -> anyhow::Result<()> {
        match self {
            Seals::RunEnds(runs) => runs.end(),
            Seals::Every(_) => Ok(()),
        }
    }

    /// Discards the open run unchecked (`Runs::drop_run`).
    pub(super) fn drop_run(&mut self) {
        if let Seals::RunEnds(runs) = self {
            runs.drop_run();
        }
    }

    /// Whether a run is open, its last seal unchecked.
    pub(super) fn run_open(&self) -> bool {
        matches!(self, Seals::RunEnds(Runs { open: Some(_), .. }))
    }

    /// How many seals were checked in full.
    #[cfg(test)]
    pub(super) fn seals_checked(&self) -> u64 {
        match self {
            Seals::RunEnds(runs) => runs.checked,
            Seals::Every(_) => 0,
        }
    }
}

impl Runs {
    /// Takes `seal`, the seal of the command at `seq` whose link is `link`, into the open run once its
    /// form is checked, ending the open run first when `seal` names another signer, domain or epoch, or is of
    /// the other format; a seal that opens a run is checked in full here.
    /// Error cases:
    /// - the seal is malformed (`CommandSeal::well_formed`), or the run it ends does not verify (`end`)
    /// - it opens a run and does not verify
    fn take(&mut self, seq: u64, seal: &CommandSeal, link: B256) -> anyhow::Result<()> {
        let signature = seal.well_formed().with_context(|| format!("the seal at seq {seq}"))?;
        let names = |seal: &CommandSeal| (seal.signer, seal.domain, seal.epoch);
        if self.open.as_ref().is_some_and(|run| names(&run.seal) != names(seal)) {
            self.end()?;
        }
        let digest = seal.digest(seq, link);
        let (first, seals) = match &self.open {
            Some(run) => (run.first, run.seals + 1),
            None => {
                self.verify(seal.signer, &signature, digest)
                    .with_context(|| format!("the seal at seq {seq} by {}, the first of its run", seal.signer))?;
                (seq, 1)
            }
        };
        self.open = Some(Run { first, last: seq, seals, seal: seal.clone(), signature, digest });
        Ok(())
    }

    /// Ends the open run, if any, checking its last seal in full over its link unless it is the first, which
    /// opening the run checked.
    /// Error cases:
    /// - the seal does not verify: a command of the run, its stamp or events differ from what the seal's
    ///   signer chained, or the seal does
    fn end(&mut self) -> anyhow::Result<()> {
        let Some(Run { first, last, seals, seal, signature, digest }) = self.open.take() else {
            return Ok(());
        };
        if seals == 1 {
            return Ok(());
        }
        let signer = seal.signer;
        self.verify(signer, &signature, digest).with_context(|| {
            format!(
                "the seal at seq {last} by {signer}, which ends the run from seq {first}, does not verify over the \
                 commands since the last checkpoint: one of them, its stamp or its events differ from what \
                 {signer} sealed, or the seal does"
            )
        })
    }

    /// Keeps `seal`, to verify under `key`, as its signer's last, `prefixed` when the replay checked its prefix.
    pub(super) fn defer_pq(&mut self, seal: &PqSeal, key: PqPublicKey, prefixed: bool) {
        self.last_pq.insert(seal.signer, (seal.clone(), key, prefixed));
    }

    /// Verifies each signer's last `pq` seal in full.
    /// Error cases:
    /// - one does not verify under its key
    pub(super) fn verify_deferred_pq(&mut self) -> anyhow::Result<()> {
        std::mem::take(&mut self.last_pq).values().try_for_each(|(seal, key, _)| seal.verify(key))
    }

    /// Verifies in full, at a checkpoint, where the link restarts, each signer's last `pq` seal whose prefix the replay
    /// did not check, as a range of an audit from a snapshot that carries no replay state does not.
    /// Error cases:
    /// - one does not verify under its key
    pub(super) fn verify_unprefixed_pq(&mut self) -> anyhow::Result<()> {
        let unprefixed: Vec<AccountId> =
            self.last_pq.iter().filter(|(_, (_, _, prefixed))| !prefixed).map(|(signer, _)| *signer).collect();
        unprefixed
            .iter()
            .filter_map(|signer| self.last_pq.remove(signer))
            .try_for_each(|(seal, key, _)| seal.verify(&key))
    }

    /// Discards the open run unchecked: a fault before it is the one the replay reports.
    fn drop_run(&mut self) {
        self.open = None;
    }

    /// Checks in full that `signer` signed `digest`, a seal's (`CommandSeal::digest`), with `signature`.
    /// Error cases:
    /// - it did not
    fn verify(&mut self, signer: AccountId, signature: &Signature, digest: [u8; 32]) -> anyhow::Result<()> {
        #[cfg(test)]
        {
            self.checked += 1;
        }
        anyhow::ensure!(signs(signer, signature, digest), "invalid command origin signature");
        Ok(())
    }
}
