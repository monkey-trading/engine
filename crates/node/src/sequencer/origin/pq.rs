//! Whether a replay's commands are covered by their signers' ML-DSA seals (`log::journal`). A seal names a command
//! since the last checkpoint, its seal link and cumulative prefix, which must be the ones the replay computed, and
//! its signer's previous seal, which must be the last one the replay found. A signer whose expected identity
//! carries an ML-DSA key requires its seals whatever the log holds: from its first seal on, each of its runs that
//! ends before the log's end must end on a seal, and its runs before its first seal are covered by that seal through
//! the cumulative prefix, which a whole replay requires to come. Stripping a seal therefore breaks the next one's
//! `previous`, or leaves a run end unsealed, or leaves a run before the first seal uncovered, and is refused. The
//! commands after the last seal are covered by ECDSA alone: a replay reports how many.
//!
//! The identity comes from outside the log: an attestation, the node's own key, a follower's configured or attested
//! key, or a caller's key. A `signer` entry, or the replay state of a snapshot a replay goes on from, gives a key only
//! as the identity expects it (`meets`); a signer whose identity names no ML-DSA key is classical, and one the replay
//! was given no identity for is unchecked.

use std::collections::{BTreeMap, VecDeque};

use anyhow::{Context, bail, ensure};
use engine_core::eip712::B256;
use engine_core::types::{AccountId, Millis};
use engine_wire::PqPublicKey;

use crate::log::{CheckpointDomain, PqSeal, SignerKey};
use crate::sequencer::journal::Sealable;

/// What a replay expects of a signer's ML-DSA key, from outside the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Expected {
    /// The key itself, from an attestation or the node's own.
    Key(PqPublicKey),
    /// The key's id, the key coming from the log's `signer` entry.
    KeyId([u8; 32]),
    /// No ML-DSA key: the alpha deployment's, named so by the caller.
    Classical,
    /// The enclave's own key, in its own recovery: its seals verify under it, and from its first seal on each of its
    /// runs ends on one, but its runs before its first seal need no seal to come, as a log a release from before the
    /// seals handed over, or a start that stopped within a second of its first command, holds.
    Own(PqPublicKey),
}

/// The most commands the cover holds since the last checkpoint and seal: a seal names one of the last of them,
/// a second or so behind its writer, and a log with no seals drops the oldest, which its first seal covers through
/// the cumulative prefix.
const HELD: usize = 1 << 16;

/// A command the cover holds, since the last checkpoint: what a seal over it names, and its sealer.
#[derive(Clone, Copy, Debug)]
struct Held {
    command: Sealable,
    /// `None` until the replay computes the prefix, which a range of an audit does not.
    known_prefix: bool,
    sealer: Option<AccountId>,
}

/// A run of consecutive commands one signer sealed in one deployment, within one checkpoint interval.
#[derive(Clone, Copy, Debug)]
struct Run {
    signer: AccountId,
    domain: CheckpointDomain,
    first: u64,
    last: u64,
}

/// The cover of a replay's commands by their signers' seals.
#[derive(Default)]
pub(crate) struct Cover {
    expected: BTreeMap<AccountId, Expected>,
    /// Keys the log's `signer` entries carry, or the snapshot a replay went on from (`resume`), each meeting its
    /// signer's expected identity, if any (`meets`).
    keys: BTreeMap<AccountId, PqPublicKey>,
    /// The commands since the last checkpoint and after the last seal over one of them, oldest first.
    held: VecDeque<Held>,
    /// The open run.
    run: Option<Run>,
    /// Each signer's last seal.
    sealed_by: BTreeMap<AccountId, u64>,
    /// For each signer that has not sealed yet, the first and last seqs of its ended runs, which its first seal must
    /// cover.
    awaiting: BTreeMap<AccountId, (u64, u64)>,
    /// The last command a verified seal names.
    sealed: Option<Sealable>,
    /// The last command a verified seal names that the seal follows with no command between: where a log head, a
    /// member's confirmation and a promotion's start may stand.
    clean: Option<Sealable>,
    /// The last checkpoint's command, or the checkpoint a replay went on from: where a log head may stand when no
    /// clean seal does, as every checkpoint since the seals follows its command's seal.
    base: Option<Sealable>,
    /// The stamp of the first command after the head (`head`), from which the commands no member can yet confirm
    /// run.
    after_head: Option<Millis>,
    /// How many commands follow the last one a verified seal names.
    after: u64,
    /// Seals no expected key verified, since the replay was given no identity for their signers.
    unchecked: u64,
    /// The signers of those seals: what this replay took of them stands under no key (`expect`).
    unchecked_by: std::collections::BTreeSet<AccountId>,
    /// The checkpoint a replay that went on from a snapshot started after: a signer's first seal after it names a
    /// previous seal at or before it, which the replay did not read.
    resumed_at: Option<u64>,
}

/// What a replay's commands' cover came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Coverage {
    /// The last command a verified seal names.
    pub through: Option<u64>,
    /// How many commands follow it.
    pub after: u64,
    /// Whether every seal verified under a key the replay expected; otherwise the cover is unchecked.
    pub checked: bool,
    /// Whether the replay was given identities, and none names an ML-DSA key: the alpha deployment's.
    pub classical: bool,
}

impl std::fmt::Display for Coverage {
    /// "PQ-covered through seq N; M commands after it", or that the cover is unchecked or not required.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.classical {
            return f.write_str("PQ cover not required: the identities given name no ML-DSA key");
        }
        if !self.checked {
            return f.write_str("PQ cover unchecked: no expected ML-DSA key for the log's signers");
        }
        match self.through {
            Some(seq) => write!(f, "PQ-covered through seq {seq}; {} commands after it", self.after),
            None => write!(f, "PQ-covered through no seq; {} commands after it", self.after),
        }
    }
}

impl Cover {
    /// Goes on from the checkpoint at `seq`, a snapshot's, with no seal or `signer` entry before it read; `base`, when
    /// known, is its command, `sealed_by` each signer's last seal through it and `keys` each signer's ML-DSA key from
    /// the `signer` entries before it, as the snapshot carries them: such a signer's run ends after it need seals, its
    /// next seal names that one as its previous, and its seals verify under that key. A carried key is the snapshot's
    /// signer's to vouch for, but must meet its signer's expected identity, set now or later (`expect`).
    /// Error cases:
    /// - a key does not meet the identity expected of its signer (`meets`)
    pub(crate) fn resume(
        &mut self,
        seq: u64,
        base: Option<Sealable>,
        sealed_by: BTreeMap<AccountId, u64>,
        keys: BTreeMap<AccountId, PqPublicKey>,
    ) -> anyhow::Result<()> {
        for (signer, key) in &keys {
            if let Some(expected) = self.expected.get(signer) {
                meets(signer, expected, key).context("the ML-DSA key the snapshot carries")?;
            }
        }
        self.resumed_at = Some(seq);
        self.base = base;
        // A seal that names the checkpoint's command, as every checkpoint since the seals follows one, stands clean
        // there: the snapshot's signer vouches for it, and no command is between them.
        if base.is_some_and(|base| sealed_by.values().any(|sealed| *sealed == base.seq)) {
            (self.clean, self.sealed) = (base, base);
        }
        self.sealed_by = sealed_by;
        self.keys = keys;
        Ok(())
    }

    /// Each signer's last seal, by the seq it names.
    pub(crate) fn sealed_by(&self) -> &BTreeMap<AccountId, u64> {
        &self.sealed_by
    }

    /// Each signer's ML-DSA key, from the log's `signer` entries or the snapshot the replay went on from.
    pub(crate) fn keys(&self) -> &BTreeMap<AccountId, PqPublicKey> {
        &self.keys
    }

    /// Where a log head stands: the last clean seal's command, else the last checkpoint's.
    pub(crate) fn head(&self) -> Option<Sealable> {
        self.clean.or(self.base)
    }

    /// The stamp of the first command after the head (`head`), if any.
    pub(crate) fn after_head(&self) -> Option<Millis> {
        self.after_head
    }

    /// Expects `signer`'s ML-DSA key as `expected`, and whether what the replay already took of `signer` stands under
    /// it. A key the replay took from the log's own `signer` entries is provisional, and one a snapshot it went on from
    /// carries (`resume`) must still meet the expectation: either stands only if it meets it (`meets`). A seal it took
    /// with no key to verify it under stands under none; a last seal a snapshot it went on from carries is the
    /// snapshot's signer's to vouch for, and stands. One that does not stand leaves the expectation unset, for the
    /// caller to replay again expecting it from the start.
    pub(crate) fn expect(&mut self, signer: AccountId, expected: Expected) -> bool {
        let stands = self.key(&signer).is_none_or(|key| meets(&signer, &expected, key).is_ok())
            && !self.unchecked_by.contains(&signer);
        if stands {
            self.expected.insert(signer, expected);
        }
        stands
    }

    /// The ML-DSA keys the replay was given in full, for the checks ahead of it.
    pub(crate) fn expected_keys(&self) -> BTreeMap<AccountId, PqPublicKey> {
        let keys = self.expected.iter().filter_map(|(signer, expected)| match expected {
            Expected::Key(key) | Expected::Own(key) => Some((*signer, key.clone())),
            Expected::KeyId(_) | Expected::Classical => None,
        });
        keys.collect()
    }

    /// Whether the replay was given an identity for `signer` that requires its seals.
    fn requires(&self, signer: &AccountId) -> bool {
        matches!(self.expected.get(signer), Some(Expected::Key(_) | Expected::KeyId(_) | Expected::Own(_)))
    }

    /// The key `signer`'s seals verify under: the expected one, or the log's under the expected id or, with no
    /// identity, the log's own.
    fn key(&self, signer: &AccountId) -> Option<&PqPublicKey> {
        match self.expected.get(signer) {
            Some(Expected::Key(key) | Expected::Own(key)) => Some(key),
            Some(Expected::Classical) => None,
            Some(Expected::KeyId(_)) | None => self.keys.get(signer),
        }
    }

    /// What the replay was given for `signer`: `Some(Some(key))` for an ML-DSA key, the expected one or the log's under
    /// the expected id, `Some(None)` for a classical identity, `None` for none.
    pub(crate) fn expected(&self, signer: &AccountId) -> Option<Option<PqPublicKey>> {
        match self.expected.get(signer)? {
            Expected::Classical => Some(None),
            Expected::Key(_) | Expected::KeyId(_) | Expected::Own(_) => Some(self.key(signer).cloned()),
        }
    }

    /// The key a seal of `seal`'s signer is to verify under, for the checks ahead of the replay.
    pub(crate) fn key_for(&self, seal: &PqSeal) -> Option<PqPublicKey> {
        self.key(&seal.signer).cloned()
    }

    /// Takes a `signer` entry: its key, once it meets the identity expected of its signer (`meets`).
    /// Error cases:
    /// - the key does not decode or does not meet the identity, or the replay holds another key for the signer
    pub(crate) fn signer(&mut self, entry: &SignerKey) -> anyhow::Result<()> {
        let key = entry.key()?;
        if let Some(expected) = self.expected.get(&entry.signer) {
            meets(&entry.signer, expected, &key).with_context(|| format!("the signer entry of {}", entry.signer))?;
        }
        if let Some(known) = self.keys.get(&entry.signer) {
            ensure!(*known == key, "the log carries two ML-DSA keys for {}", entry.signer);
        }
        self.keys.insert(entry.signer, key);
        Ok(())
    }

    /// Takes a command at `seq`, sealed by `sealer` in `domain`, whose seal link is `link` and stamp `ts`, ending the
    /// open run first when the command is another signer's or has no seal.
    /// Error cases:
    /// - the run it ends must end on a seal and does not
    pub(crate) fn command(
        &mut self,
        seq: u64,
        sealer: Option<(AccountId, CheckpointDomain)>,
        link: B256,
        ts: Millis,
    ) -> anyhow::Result<()> {
        if self.run.is_some_and(|run| sealer != Some((run.signer, run.domain))) {
            self.end_run()?;
        }
        if let Some((signer, domain)) = sealer {
            self.run = Some(match self.run {
                Some(run) => Run { last: seq, ..run },
                None => Run { signer, domain, first: seq, last: seq },
            });
        }
        let command = Sealable { seq, link, prefix: B256::ZERO, ts };
        if self.after_head.is_none() && self.head().is_some_and(|head| seq > head.seq) {
            self.after_head = Some(ts);
        }
        self.held.push_back(Held { command, known_prefix: false, sealer: sealer.map(|(signer, _)| signer) });
        if self.held.len() > HELD {
            self.held.pop_front();
        }
        self.after += 1;
        Ok(())
    }

    /// Records the cumulative prefix after the last command taken, which the replay computes after it.
    pub(crate) fn prefix(&mut self, prefix: B256) {
        if let Some(held) = self.held.back_mut() {
            (held.command.prefix, held.known_prefix) = (prefix, true);
        }
    }

    /// Takes a checkpoint, which ends the open run; the seal link restarts there.
    /// Error cases:
    /// - the run must end on a seal and does not
    pub(crate) fn checkpoint(&mut self) -> anyhow::Result<()> {
        self.end_run()?;
        if let Some(command) = self.held.back().filter(|held| held.known_prefix).map(|held| held.command) {
            self.base = Some(command);
            if self.clean.is_none() {
                self.after_head = None;
            }
        }
        self.held.clear();
        Ok(())
    }

    /// Takes `seal`, whose signature `verified` says verified under the key `key_for` gave, or `None` when no key
    /// was known to check it under.
    /// Error cases:
    /// - it names a deployment other than `domain`, a command not since the last checkpoint or not its signer's, a
    ///   link or prefix other than the replay's, or a previous seal other than its signer's last
    /// - its signer's identity requires it and no expected key verified it, or its signature failed
    pub(crate) fn seal(
        &mut self,
        seal: &PqSeal,
        domain: Option<CheckpointDomain>,
        verified: Option<anyhow::Result<()>>,
    ) -> anyhow::Result<()> {
        let named = || format!("the pq seal of seq {} by {}", seal.seq, seal.signer);
        ensure!(domain.is_none_or(|domain| domain == seal.domain), "{} names another deployment", named());
        let held = self.held.iter().find(|held| held.command.seq == seal.seq).copied().with_context(|| {
            format!("{} names no command since the last checkpoint and its signer's last seal", named())
        })?;
        ensure!(held.sealer == Some(seal.signer), "{} names a command its signer did not seal", named());
        ensure!(held.command.link == seal.link, "{} names another seal link than the log's", named());
        ensure!(
            !held.known_prefix || held.command.prefix == seal.prefix,
            "{} names another command prefix than the log's",
            named()
        );
        let previous = self.sealed_by.get(&seal.signer).copied();
        let unread = previous.is_none()
            && self.resumed_at.is_some_and(|at| seal.previous.is_some_and(|previous| previous <= at));
        ensure!(
            seal.previous == previous || unread,
            "{} names {:?} as its signer's previous seal, where the log holds {:?}: a seal was removed or added",
            named(),
            seal.previous,
            previous
        );
        match verified {
            Some(result) => result.with_context(named)?,
            None if self.requires(&seal.signer) => {
                bail!("{} has no ML-DSA key to verify under: the log carries no signer entry for it", named())
            }
            None => {
                self.unchecked += 1;
                self.unchecked_by.insert(seal.signer);
            }
        }
        self.sealed_by.insert(seal.signer, seal.seq);
        self.awaiting.remove(&seal.signer);
        let covered = self.held.iter().position(|held| held.command.seq == seal.seq).expect("found above") + 1;
        self.after = self.held.len().saturating_sub(covered) as u64;
        if covered == self.held.len() {
            self.clean = Some(held.command);
            self.after_head = None;
        }
        self.held.drain(..covered);
        self.sealed = Some(held.command);
        Ok(())
    }

    /// Ends the open run before the log's end: its last command must carry its signer's seal from that signer's first
    /// seal on, a first seal before the snapshot a replay went on from included (`resume`), and before it, that first
    /// seal must come, but for the enclave's own runs, which need none to come.
    /// Error cases:
    /// - the signer requires its seals, has sealed before, and no seal names the run's last command
    fn end_run(&mut self) -> anyhow::Result<()> {
        let Some(run) = self.run.take() else { return Ok(()) };
        if !self.requires(&run.signer) {
            return Ok(());
        }
        match self.sealed_by.get(&run.signer) {
            Some(last) if *last == run.last => Ok(()),
            Some(_) => bail!(
                "the run of seqs {} to {} by {} ends before the log does with no pq seal on its last command",
                run.first,
                run.last,
                run.signer
            ),
            None if matches!(self.expected.get(&run.signer), Some(Expected::Own(_))) => Ok(()),
            None => {
                let first = self.awaiting.get(&run.signer).map_or(run.first, |(first, _)| *first);
                self.awaiting.insert(run.signer, (first, run.last));
                Ok(())
            }
        }
    }

    /// The cover at the replay's end.
    /// Error cases:
    /// - a signer that requires its seals ended runs before the log's end that no seal of its covers
    pub(crate) fn finish(&self) -> anyhow::Result<Coverage> {
        if let Some((signer, runs)) = self.awaiting.iter().next() {
            return Err(uncovered(signer, *runs));
        }
        Ok(self.coverage())
    }

    /// `finish` for `signer` alone, for a replay whose other signers' runs may still be outstanding, as a promoted
    /// member's restart holds its own key's before its first seal.
    /// Error cases:
    /// - `signer` requires its seals and ended runs before the log's end that no seal of its covers
    pub(crate) fn finish_for(&self, signer: &AccountId) -> anyhow::Result<()> {
        self.awaiting.get(signer).map_or(Ok(()), |runs| Err(uncovered(signer, *runs)))
    }

    /// The cover so far, for a replay that goes on.
    pub(crate) fn coverage(&self) -> Coverage {
        let required = self.expected.keys().any(|signer| self.requires(signer));
        let checked = required && self.unchecked == 0 && self.sealed_by.keys().all(|signer| self.requires(signer));
        let classical = !self.expected.is_empty() && !required;
        Coverage { through: self.sealed.map(|sealed| sealed.seq), after: self.after, checked, classical }
    }

    /// The last seal `signer` wrote in the log, for its next seal's `previous`.
    pub(crate) fn last_seal(&self, signer: &AccountId) -> Option<u64> {
        self.sealed_by.get(signer).copied()
    }

    /// The last command a verified seal names with no command between them (see `clean`).
    pub(crate) fn clean(&self) -> Option<Sealable> {
        self.clean
    }

    /// The last command the replay took since the last checkpoint and the last seal, which the next seal names.
    pub(crate) fn last_command(&self) -> Option<Sealable> {
        self.held.back().filter(|held| held.known_prefix).map(|held| held.command)
    }

    /// Whether `signer` has written a seal or a `signer` entry, here or before the snapshot the replay went on from: a
    /// follower holds its entries past its last seal as provisional from then on, and before then takes them as a
    /// release from before the seals wrote them.
    pub(crate) fn seals(&self, signer: &AccountId) -> bool {
        self.sealed_by.contains_key(signer) || self.keys.contains_key(signer)
    }
}

/// The refusal of `signer`'s ended runs, the first and last seqs of which are `first` and `last`, that no seal of its
/// covers.
fn uncovered(signer: &AccountId, (first, last): (u64, u64)) -> anyhow::Error {
    anyhow::anyhow!(
        "seqs {first} to {last} by {signer} end before the log does and no pq seal of {signer} covers them: its seals \
         were removed, or the log is not its"
    )
}

/// Whether `key` meets `expected`, the identity expected of `signer` from outside the log: the expected key itself,
/// or a key with the expected id, and for a classical identity none at all.
/// Error cases:
/// - `key` is another key than the expected one, or its id another than the expected id
/// - the identity names no ML-DSA key
fn meets(signer: &AccountId, expected: &Expected, key: &PqPublicKey) -> anyhow::Result<()> {
    match expected {
        Expected::Key(expected) | Expected::Own(expected) => ensure!(
            key == expected,
            "ML-DSA key 0x{} of {signer} is not the expected 0x{}",
            hex::encode(key.key_id()),
            hex::encode(expected.key_id())
        ),
        Expected::KeyId(id) => ensure!(
            key.key_id() == *id,
            "ML-DSA key 0x{} of {signer} is not the expected 0x{}",
            hex::encode(key.key_id()),
            hex::encode(id)
        ),
        Expected::Classical => bail!("{signer} has an ML-DSA key, which its identity names none of"),
    }
    Ok(())
}

#[cfg(test)]
mod tests;
