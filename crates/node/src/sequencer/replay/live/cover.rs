//! What a replica's cover by its signers' ML-DSA seals holds (`origin::pq`): the identities it expects, the seals it
//! verified, and the settling a replay of the copy to its end does.

use engine_core::types::AccountId;

use crate::sequencer::origin::pq::Expected;
use crate::sequencer::replay::LiveReplay;

impl LiveReplay {
    /// Requires `signer`'s seals under `key`, the ML-DSA key the follower expects of it from its own configuration or
    /// verified attestation, or none for a signer named classical (`Cover`), and whether what the replica already
    /// took of `signer` stands under it: a replica that took another key from the copy's own entries, or seals under
    /// none, is built again expecting the key from the start (`Cover::expect`).
    pub(crate) fn expect(&mut self, signer: AccountId, key: Option<engine_wire::PqPublicKey>) -> bool {
        self.replay.origin.expect(signer, key.map_or(Expected::Classical, Expected::Key))
    }

    /// Holds every `mac` line in a run of this enclave's writes to `journal` (`Origin::hold_journal`): a promoted
    /// member's restart, which replays its own writes from its copy.
    pub(crate) fn hold_journal(&mut self, journal: crate::log::journal::frontier::OwnJournal) {
        self.replay.origin.hold_journal(journal);
    }

    /// Takes `entry`, read at `at`, which the replica stands past, into the runs of this enclave's writes
    /// (`Origin::journal`): a snapshot's checkpoint.
    pub(crate) fn journal_at(&mut self, at: crate::log::Offset, entry: &crate::log::LogEntry) {
        self.replay.origin.journal(entry, Some(at));
    }

    /// The first `mac` line in a run of this enclave's writes that did not verify (`Origin::journal_broken`).
    pub(crate) fn journal_broken(&self) -> Option<crate::log::Offset> {
        self.replay.origin.journal_broken()
    }

    /// The last command a verified seal names with no command between them: where a promotion goes on from, once
    /// the copy's signer seals.
    pub(crate) fn clean(&self) -> Option<crate::sequencer::journal::Sealable> {
        self.replay.origin.cover().clean()
    }

    /// What the replica expects of `signer`'s ML-DSA key (`Cover::expected`).
    pub(crate) fn expected(&self, signer: &AccountId) -> Option<Option<engine_wire::PqPublicKey>> {
        self.replay.origin.cover().expected(signer)
    }

    /// Whether `signer` has written a seal or signer key in the copy: from then on only what its seals name is final.
    pub(crate) fn seals(&self, signer: &AccountId) -> bool {
        self.replay.origin.cover().seals(signer)
    }

    /// Whether the cover holds a seal of `signer`, one the replica verified under the key it expects of `signer`, if
    /// it expects one, or one a snapshot it went on from carries; unlike `seals`, a `signer` entry alone is none.
    pub(crate) fn sealed(&self, signer: &AccountId) -> bool {
        self.replay.origin.cover().sealed_by().contains_key(signer)
    }

    /// Whether every run of `signer`'s that ended before the copy's end is covered by its seals (`Cover::finish_for`).
    /// Error cases:
    /// - `signer` requires its seals and a run of its is not covered
    pub(crate) fn finish_for(&self, signer: &AccountId) -> anyhow::Result<()> {
        self.replay.origin.cover().finish_for(signer)
    }

    /// Settles the cover as a replay of the copy to its end does (`Origin::settle_cover`): every seal deferred to its
    /// run's end is verified in full, and with `whole`, every run that a signer whose seals the replica requires ended
    /// must be covered by that signer's seals.
    /// Error cases:
    /// - a deferred seal does not verify, or with `whole` a run is not covered (`Cover::finish`)
    pub(crate) fn settle_cover(&mut self, whole: bool) -> anyhow::Result<()> {
        self.replay.origin.settle_cover(whole)
    }
}
