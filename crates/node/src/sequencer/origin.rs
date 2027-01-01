//! Read-only origin validation shared by full replay and snapshot suffix replay.

mod gap;
pub(crate) mod pq;
mod seals;
pub(crate) mod tail;

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, bail, ensure};
use engine_core::command::Command;
use engine_core::eip712::B256;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::AccountId;

use crate::log::command_seal::{checkpoint_link, command_link};
use crate::log::{
    Checkpoint, CheckpointDomain, CommandEntry, LogEntry, Offset, PqSeal, ReplayWorkers, SealsAhead, SignerKey,
};
use crate::sequencer::origin::pq::{Cover, Coverage, Expected};
use crate::sequencer::origin::seals::{Runs, Seals};

/// Tracks tentative replay spans until independent authority covers them.
#[derive(Default)]
pub(crate) struct Origin {
    pub(crate) link: B256,
    domain: Option<CheckpointDomain>,
    signer: Option<AccountId>,
    /// Independently attested signers a pure audit accepts in place of one pinned authority.
    attested: Option<BTreeSet<AccountId>>,
    first_untrusted: Option<u64>,
    /// The key that sealed the command at `first_untrusted`, if it carries a seal.
    first_untrusted_by: Option<AccountId>,
    /// Legacy staking references were not in the SMT; checkpoint root coverage cannot attest them.
    unbound_staking: Option<u64>,
    historical_staking: Option<(u64, CheckpointDomain, AccountId)>,
    authorized_signers: BTreeSet<AccountId>,
    /// A copy of another node's log: every command a checkpoint covers must carry a seal by an accepted
    /// signer, as its writer wrote it (see `copy`).
    copy: bool,
    /// How seals are checked: every one in full, in place or ahead of the replay (`check_ahead`), or each
    /// run's first and last in full (`check_run_ends`).
    seals: Seals,
    /// The commands' cover by their signers' ML-DSA seals (`pq`).
    cover: Cover,
    /// Where the replay's read ended (`ended_with`).
    tail: tail::Tail,
    /// Whether a journal MAC is the entry right before the last checkpoint the replay applied, or before the snapshot's
    /// it went on from, as a daily snapshot of that checkpoint carries it (`Carried::mac_before`).
    mac_before: bool,
    /// The offset of the read's last entry and the seal link after it, if it applied one.
    end: Option<(Offset, B256)>,
    /// This enclave's journal, for its own recovery's replay, and where the read stands in its writes (`journal`).
    journal: Option<crate::log::journal::frontier::OwnJournal>,
    run: crate::log::journal::frontier::Run,
    /// Where the read stands after another signer's anchored checkpoint (`journal`).
    after_anchor: crate::log::journal::frontier::AfterAnchor,
    /// At a gap's edge, the seq of the command before the next and the link a checkpoint entry there, which the log
    /// may lack with the gap, restarts the chain at (`gap_edge`).
    edge: Option<(u64, B256)>,
    /// The seq a checkpoint entry the log lacks stood at, as the last command's seal proved (`take_restarted`).
    restarted: Option<u64>,
}

impl Origin {
    /// Pins the independent deployment and current signer used by checkpoint recovery.
    pub(crate) fn new(domain: Option<CheckpointDomain>, signer: Option<AccountId>) -> Self {
        Self { domain, signer, ..Self::default() }
    }

    /// Accepts the independently attested signers, one per signer epoch, instead of one pinned
    /// authority: a command is trusted when its seal is any of them.
    pub(crate) fn with_attested(domain: Option<CheckpointDomain>, attested: BTreeSet<AccountId>) -> Self {
        Self { domain, attested: Some(attested), ..Self::default() }
    }

    /// `with_attested` in `domain`, for a copy of another node's log, which an archive or a predecessor
    /// supplied: every command must carry a seal by one of `attested` unless it is in the copy's tail,
    /// which no checkpoint covers. The writer seals every command, and a seal is part of the command's
    /// identity in the cumulative command prefix, so a copy that dropped or replaced one a checkpoint
    /// covers is refused rather than taken with another prefix than its writer's. A tail from a command
    /// with no seal, or one by a key not accepted (`first_untrusted`), is the caller's to refuse, as a
    /// handover and a takeover do (`require_attested`), or to cut back to the last checkpoint, as a
    /// follower's replica does, for the stream to refill.
    pub(crate) fn copy(domain: CheckpointDomain, attested: BTreeSet<AccountId>) -> Self {
        Self { copy: true, ..Self::with_attested(Some(domain), attested) }
    }

    /// Has the seals of the commands this replay applies from `from` on, in the log at `path`, checked
    /// ahead of them by `workers`, until `stop_checking_ahead` (`SealsAhead`): each is still checked
    /// before its command applies, with the same verdict.
    pub(crate) fn check_ahead(&mut self, path: &Path, from: u64, workers: ReplayWorkers) {
        self.seals = Seals::Every(SealsAhead::start(path, from, self.link, workers, self.cover.expected_keys()));
    }

    /// Checks every later seal's form, and in full only the first and last seal of each run of one signer's
    /// seals, as `engine replay` does (see `seals`), in place of every seal in full.
    pub(crate) fn check_run_ends(&mut self) {
        self.seals = Seals::RunEnds(Runs::default());
    }

    /// Checks every later seal in place, stopping the checks ahead (`check_ahead`).
    pub(crate) fn stop_checking_ahead(&mut self) {
        if let Seals::Every(ahead) = &mut self.seals {
            *ahead = None;
        }
    }

    /// Ends the open run, if any, checking its last seal in full (`check_run_ends`). A replay checking run
    /// ends calls it before it reports any later fault, after the root still due, so a run's failed seal
    /// comes in log order, and before it finishes.
    /// Error cases:
    /// - the run's last seal does not verify over its link
    pub(crate) fn end_run(&mut self) -> anyhow::Result<()> {
        self.seals.end_run()
    }

    /// Discards the open run unchecked (`check_run_ends`): a fault the replay found before it, which it
    /// reports, makes the run moot.
    pub(crate) fn drop_run(&mut self) {
        self.seals.drop_run();
    }

    /// Whether a run is open, its last seal unchecked (`check_run_ends`).
    pub(crate) fn run_open(&self) -> bool {
        self.seals.run_open()
    }

    /// How many seals' verdicts this replay took from the checks ahead (`check_ahead`).
    #[cfg(test)]
    pub(crate) fn seals_taken_ahead(&self) -> u64 {
        match &self.seals {
            Seals::Every(Some(ahead)) => ahead.taken_ahead(),
            _ => 0,
        }
    }

    /// How many seals this replay checked in full at run ends (`check_run_ends`).
    #[cfg(test)]
    pub(crate) fn seals_checked(&self) -> u64 {
        self.seals.seals_checked()
    }

    /// Expects `signer`'s ML-DSA key as `expected`, from outside the log: its seals are then required (`pq`). Whether
    /// what the replay already took of `signer` stands under it (`Cover::expect`).
    pub(crate) fn expect(&mut self, signer: AccountId, expected: Expected) -> bool {
        self.cover.expect(signer, expected)
    }

    /// Takes a `signer` entry, its key a candidate (`Cover::signer`).
    /// Error cases:
    /// - its key does not decode
    pub(crate) fn signer_key(&mut self, entry: &SignerKey) -> anyhow::Result<()> {
        self.cover.signer(entry)
    }

    /// Takes a `pq` seal, its signature checked under the key the cover expects: ahead of the replay or in place,
    /// or, at run ends, its signer's last seal only, once the replay ends (`settle_cover`), since through its prefix
    /// that one covers every command before it, or at the next checkpoint when the replay does not compute the
    /// prefix (`checkpoint`).
    /// Error cases:
    /// - the seal does not stand where the replay is, or does not verify (`Cover::seal`)
    pub(crate) fn pq(&mut self, seal: &PqSeal) -> anyhow::Result<()> {
        // A copy's tail from a command no accepted signer sealed is cut back or refused whatever seals it holds
        // (`copy`): a seal in it, an honest one over the commands a forger resealed, stands for nothing.
        if self.copy && self.first_untrusted.is_some() {
            return Ok(());
        }
        let prefixed = self.cover.prefix_known(seal.seq);
        let verified = self.cover.key_for(seal).map(|key| {
            let verified = match &mut self.seals {
                Seals::Every(Some(ahead)) => ahead.verify_pq(seal, &key),
                Seals::Every(None) => seal.verify(&key),
                Seals::RunEnds(runs) => {
                    runs.defer_pq(seal, key.clone(), prefixed);
                    Ok(())
                }
            };
            (key, verified)
        });
        self.cover.seal(seal, self.domain, verified)
    }

    /// Goes on from the checkpoint at `seq`, a snapshot's, the seals before it unread (`Cover::resume`), its command's
    /// cumulative prefix and stamp `base` when known, and each signer's last seal through it, `sealed_by`, and its
    /// ML-DSA key, `keys`, as the snapshot carries them.
    /// Error cases:
    /// - a key does not meet the identity expected of its signer (`Cover::resume`)
    pub(crate) fn resume_cover(
        &mut self,
        seq: u64,
        base: Option<(B256, engine_core::types::Millis)>,
        sealed_by: std::collections::BTreeMap<AccountId, u64>,
        keys: std::collections::BTreeMap<AccountId, engine_wire::PqPublicKey>,
    ) -> anyhow::Result<()> {
        let base = base.map(|(prefix, ts)| crate::sequencer::journal::Sealable { seq, link: self.link, prefix, ts });
        self.cover.resume(seq, base, sealed_by, keys)
    }

    /// Takes the candidate keys the snapshot a replay goes on from carries (`Cover::resume_candidates`).
    pub(crate) fn resume_candidates(&mut self, candidates: Vec<(AccountId, engine_wire::PqPublicKey)>) {
        self.cover.resume_candidates(candidates);
    }

    /// Takes whether a journal MAC is the entry right before the checkpoint of the snapshot a replay goes on from, as
    /// the snapshot carries it.
    pub(crate) fn resume_mac_before(&mut self, mac_before: bool) {
        self.mac_before = mac_before;
    }

    /// Whether a journal MAC is the entry right before the last checkpoint the replay applied (`mac_before`).
    pub(crate) fn mac_before(&self) -> bool {
        self.mac_before
    }

    /// Records the cumulative prefix after the command last taken, which a seal over it names.
    pub(crate) fn prefix(&mut self, prefix: engine_core::eip712::B256) {
        self.cover.prefix(prefix);
    }

    /// Settles the cover at a replay's end: at run ends, each signer's last seal is checked in full, and with
    /// `whole`, a replay of the log to its end, every run a signer that requires its seals ended must be covered.
    /// Error cases:
    /// - a last seal does not verify, or a run is not covered (`Cover::finish`)
    pub(crate) fn settle_cover(&mut self, whole: bool) -> anyhow::Result<()> {
        if let Seals::RunEnds(runs) = &mut self.seals {
            runs.verify_deferred_pq()?;
        }
        if whole {
            self.cover.finish()?;
        }
        Ok(())
    }

    /// Notes `entry`, applied at `at`, the replay's last command being `last`, as where its read ends (`tail::Tail`),
    /// and in this enclave's writes (`journal`).
    pub(crate) fn ended_with(&mut self, entry: &LogEntry, at: Option<Offset>, last: Option<u64>) {
        self.journal(entry, at);
        self.tail = match at {
            Some(at) if self.after_anchor.end() == Some(at) => tail::Tail::AfterAnchor,
            _ => tail::Tail::after(entry, at, self.link, last),
        };
        self.end = at.map(|at| (at, self.link));
    }

    /// Holds every `mac` line in a run of this enclave's writes from here on to `journal` (`frontier::Run`): its own
    /// recovery's replay, which reads again what the start's walk read, and the segments before it the walk did not.
    pub(crate) fn hold_journal(&mut self, journal: crate::log::journal::frontier::OwnJournal) {
        self.journal = Some(journal);
    }

    /// Takes `entry`, read at `at` and applied or stood past, the seal link after it being the replay's, into the runs
    /// of this enclave's writes (`frontier::Run`) and after another signer's anchored checkpoint
    /// (`frontier::AfterAnchor`), when the replay holds its journal.
    pub(crate) fn journal(&mut self, entry: &LogEntry, at: Option<Offset>) {
        let (Some(journal), Some(at)) = (&self.journal, at) else { return };
        let link = self.link;
        self.run.take(entry, at, journal.signer, |mac| journal.macs(mac, at, link));
        self.after_anchor.take(entry, at, &journal.anchored, journal.signer);
        if journal.ends.contains(&(at, link)) {
            self.run.at_end();
        }
    }

    /// The first `mac` line in a run of this enclave's writes that did not verify (`frontier::Run`).
    pub(crate) fn journal_broken(&self) -> Option<Offset> {
        self.run.broken()
    }

    /// Where the replay's read ended.
    pub(crate) fn tail(&self) -> &tail::Tail {
        &self.tail
    }

    /// The offset of the read's last entry and the seal link after it: where a promoted member's sealed keys name
    /// the copy it verified as its own (`frontier::Anchors::ends`).
    pub(crate) fn end(&self) -> Option<(Offset, B256)> {
        self.end
    }

    /// The commands' cover so far.
    pub(crate) fn coverage(&self) -> Coverage {
        self.cover.coverage()
    }

    /// Takes a rebuilt link at `seq`, the last command's seq, that `signer` signed over the replay's seal link and
    /// prefix there (`Cover::cover_by_link`).
    pub(crate) fn cover_by_link(&mut self, seq: u64, signer: AccountId) {
        self.cover.cover_by_link(seq, signer);
    }

    /// The commands' cover, for the sequencer that goes on from this replay and for a follower's provisional entries.
    pub(crate) fn cover(&self) -> &Cover {
        &self.cover
    }

    /// Checks a present seal before applying a command (`seals`) and retains every uncovered span.
    /// Error cases:
    /// - encoding, domain, events, or the present cryptographic seal is invalid, or at run ends malformed
    /// - at run ends, the run this command's seal, or its lack of one, ends does not verify, or the seal
    ///   opens a run and does not verify
    pub(crate) fn command(&mut self, command: &CommandEntry, version: ProtocolVersion) -> anyhow::Result<()> {
        let link = command_link(self.link, command)?;
        let link = self.edge_link(command, link)?;
        let mut trusted = false;
        let sealer = command.seal.as_ref().map(|seal| (seal.signer, seal.domain));
        self.cover.command(command.sequenced.seq, sealer, link, command.sequenced.ts)?;
        if let Some(seal) = &command.seal {
            ensure!(command.events.is_some(), "sealed command lacks logged events");
            ensure!(self.domain.is_none_or(|domain| domain == seal.domain), "command seal deployment mismatch");
            self.seals.check(command.sequenced.seq, seal, link)?;
            trusted = match &self.attested {
                Some(attested) => attested.contains(&seal.signer) && self.domain == Some(seal.domain),
                None => self.signer == Some(seal.signer) && self.domain == Some(seal.domain),
            };
        } else {
            // A command with no seal ends the run before it, whose last seal is then checked.
            self.seals.end_run()?;
        }
        if !trusted && self.first_untrusted.is_none() {
            self.first_untrusted = Some(command.sequenced.seq);
            self.first_untrusted_by = command.seal.as_ref().map(|seal| seal.signer);
        }
        let staking_trusted = trusted
            || command
                .seal
                .as_ref()
                .is_some_and(|seal| self.domain == Some(seal.domain) && self.authorized_signers.contains(&seal.signer));
        if version < ProtocolVersion::V27
            && matches!(command.sequenced.cmd, Command::Stake { .. } | Command::Unstake { .. })
            && !staking_trusted
        {
            match &command.seal {
                None => {
                    self.unbound_staking.get_or_insert(command.sequenced.seq);
                }
                Some(seal) => {
                    let pending = (command.sequenced.seq, seal.domain, seal.signer);
                    if let Some((first, domain, signer)) = self.historical_staking {
                        if (domain, signer) != (seal.domain, seal.signer) {
                            self.unbound_staking.get_or_insert(first);
                        }
                    } else {
                        self.historical_staking = Some(pending);
                    }
                }
            }
        }
        self.link = link;
        Ok(())
    }

    /// Advances only after every existing checkpoint authority and parent check passed, ending the run
    /// before it (`end_run`), and, at run ends, checking the `pq` seals whose prefix the replay did not compute
    /// (`Runs::verify_unprefixed_pq`), since the chain restarts here.
    /// Error cases:
    /// - the run before it does not verify (`end_run`), or such a `pq` seal does not
    /// - the checkpoint root is malformed, or its authenticated deployment conflicts
    /// - in a copy, it covers a command sealed by no accepted signer
    pub(crate) fn checkpoint(
        &mut self,
        checkpoint: &Checkpoint,
        domain: CheckpointDomain,
        authenticated: bool,
    ) -> anyhow::Result<()> {
        self.seals.end_run()?;
        if let Seals::RunEnds(runs) = &mut self.seals {
            runs.verify_unprefixed_pq()?;
        }
        self.cover.checkpoint()?;
        self.edge = None;
        // The tail is still the entry before the checkpoint's (`ended_with`).
        self.mac_before = matches!(self.tail, tail::Tail::Mac { .. });
        self.link = checkpoint_link(checkpoint)?;
        if authenticated {
            self.authenticate(checkpoint, domain)?;
        }
        Ok(())
    }

    /// Takes every command through `checkpoint`, in `domain`, as vouched for by its signer, whose authority the replay
    /// checked. `checkpoint` is at the last command's seq. It is a checkpoint entry (`checkpoint`), or a rebuilt link
    /// at the last command's seq, where a takeover's cut to it puts it. A link restarts no seal chain and ends no run.
    /// Error cases:
    /// - the checkpoint's signer is no address, or its deployment conflicts with the one authenticated before
    /// - in a copy, it covers a command sealed by no accepted signer
    pub(crate) fn authenticate(&mut self, checkpoint: &Checkpoint, domain: CheckpointDomain) -> anyhow::Result<()> {
        ensure!(self.domain.is_none_or(|previous| previous == domain), "command origin checkpoint deployment mismatch");
        if let Some(seq) = self.first_untrusted.filter(|_| self.copy) {
            bail!(
                "the command at seq {seq} carries no seal by an accepted signer, and the checkpoint at seq {} covers \
                 it: a copy must hold every seal its writer wrote",
                checkpoint.seq
            );
        }
        self.authorized_signers.insert(checkpoint.signer.parse()?);
        if let Some((seq, sealed_domain, signer)) = self.historical_staking.take()
            && (sealed_domain != domain || !self.authorized_signers.contains(&signer))
        {
            self.unbound_staking.get_or_insert(seq);
        }
        self.domain = Some(domain);
        (self.first_untrusted, self.first_untrusted_by) = (None, None);
        Ok(())
    }

    /// The first command since the last authenticated checkpoint that carries no seal by an accepted
    /// signer, if any, with the key that sealed it, if one did: in a copy, where its tail that no accepted
    /// signer vouches for starts (see `copy`).
    pub(crate) fn first_untrusted(&self) -> Option<(u64, Option<AccountId>)> {
        self.first_untrusted.map(|seq| (seq, self.first_untrusted_by))
    }

    /// Adds `signer` to the attested authority: the standby key a promotion made the vault's signer,
    /// which the promotion, not a checkpoint, authenticates (#595).
    pub(crate) fn admit(&mut self, signer: AccountId) {
        if let Some(attested) = self.attested.as_mut() {
            attested.insert(signer);
        }
    }

    /// Pins `signer`, one of the attested signers a live replica accepted, as this replay's recovery
    /// authority, as if recovery had replayed under it: sound only once no command follows the last
    /// checkpoint, which the caller requires `signer` to have signed, or a promotion that `admit`ted
    /// it authenticates the commands after it.
    /// Error cases:
    /// - the replay accepted no attested set naming `signer`, ran in another deployment, or a
    ///   command lacks authenticated coverage
    pub(crate) fn pin(&mut self, domain: CheckpointDomain, signer: AccountId) -> anyhow::Result<()> {
        ensure!(
            self.attested.as_ref().is_some_and(|attested| attested.contains(&signer)) && self.domain == Some(domain),
            "command origin attested authority does not name {signer} in this deployment"
        );
        if let Some(seq) = self.first_untrusted {
            bail!("unauthenticated command tail starts at seq {seq}");
        }
        (self.signer, self.attested) = (Some(signer), None);
        Ok(())
    }

    /// Refuses writable recovery of legacy staking references without genuine command provenance.
    /// Error cases:
    /// - ordinary origin coverage is missing, or a legacy staking seal lacks independent authority
    pub(crate) fn require_recovery(&self, domain: CheckpointDomain, signer: AccountId) -> anyhow::Result<()> {
        self.require_coverage(domain, signer)?;
        self.require_staking_provenance()
    }

    /// Requires complete legacy staking provenance before selecting a writable snapshot suffix.
    /// Error cases:
    /// - a staking seal is missing, or its signer lacks independent authority in this prefix
    pub(crate) fn require_staking_provenance(&self) -> anyhow::Result<()> {
        if let Some(seq) = self.unbound_staking.or(self.historical_staking.map(|pending| pending.0)) {
            bail!("legacy staking command at seq {seq} lacks authenticated reference provenance");
        }
        Ok(())
    }

    /// Refuses unbound audit results and uncovered tails before writes, signing, or activation.
    /// Error cases:
    /// - recovery uses another authority, or any command lacks authenticated coverage
    fn require_coverage(&self, domain: CheckpointDomain, signer: AccountId) -> anyhow::Result<()> {
        ensure!(
            self.domain == Some(domain) && self.signer == Some(signer),
            "command origin recovery authority mismatch"
        );
        if let Some(seq) = self.first_untrusted {
            bail!("unauthenticated command tail starts at seq {seq}");
        }
        Ok(())
    }

    /// Authenticates a tail in an explicit or already verified signed checkpoint deployment.
    /// Error cases:
    /// - authority, deployment, or command coverage is missing or inconsistent
    pub(crate) fn require_audit(&self, signer: AccountId) -> anyhow::Result<()> {
        self.require_coverage(self.domain.context("command origin audit requires a deployment")?, signer)
    }

    /// Authenticates a tail against the independently attested signer set: every command is
    /// sealed by one of them, so a host-appended unsealed tail cannot pass as verified.
    /// Error cases:
    /// - no deployment is recorded, or an unauthenticated command tail starts at `seq`
    pub(crate) fn require_attested(&self, attested: &BTreeSet<AccountId>) -> anyhow::Result<()> {
        ensure!(self.attested.as_ref() == Some(attested), "command origin attested authority mismatch");
        self.require_audit_untrusted()
    }

    /// Refuses an uncovered tail.
    /// Error cases:
    /// - a command after the last authenticated checkpoint was not sealed by an accepted signer
    fn require_audit_untrusted(&self) -> anyhow::Result<()> {
        if let Some(seq) = self.first_untrusted {
            bail!("unauthenticated command tail starts at seq {seq}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
