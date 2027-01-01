//! Whether the operator's stream extends the standby's copy. The enclave seals every command over
//! `command_link`, a hash chain that restarts at each checkpoint, so the link after the copy's last
//! entry pins the copy's history. A resumed stream starts at the copy's last command and must
//! repeat it, and the entries after it, exactly, their hex signatures and signer read as bytes.
//! Every later command must be sealed, over the link that extends the copy, by the followed
//! enclave or one a checkpoint the copy holds names — the
//! history a handover re-seals under a new key still counts. A signed heartbeat naming a head
//! behind the copy, a repeat that differs, or an entry that does not chain means the operator's
//! log no longer holds the copy's history. The copy then takes nothing more, and stays as it is.

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use anyhow::Context as _;
use engine_core::eip712::{self, B256};
use engine_core::types::AccountId;

use crate::availability::published::Ranges;
use crate::log::command_seal::{checkpoint_link, command_link};
use crate::log::{Checkpoint, CheckpointDomain, LogEntry, Offset, offset_of, same_command};

/// The copy's command-origin chain, and its last command with the entries after it.
#[derive(Clone)]
pub(crate) struct Chain {
    domain: CheckpointDomain,
    /// Every enclave that may seal the log's commands: the followed one, and each a checkpoint the
    /// copy holds names — a checkpoint authenticates its signer, since only that enclave's key
    /// makes a signature that recovers to it — so history sealed before a handover still counts
    /// as extending the copy.
    signers: BTreeSet<AccountId>,
    /// The link after the copy's last entry.
    link: B256,
    /// The copy's last command, then every entry after it, which a resumed stream repeats first.
    tail: Vec<(Offset, LogEntry)>,
    /// How many tail entries this connection has repeated; `None` once it has repeated them all.
    repeat: Option<usize>,
    /// The operator's head as its last signed heartbeat named it: how far behind the copy is.
    operator_head: Option<Offset>,
    /// The last command a `pq` seal of its sealer follows with no command between, as this chain took them.
    clean: Option<u64>,
    /// The ranges published on chain the copy is held to, a watcher's: a command at a published seq that differs
    /// from the published one does not extend the copy.
    published: Option<Ranges>,
    /// At a gap's edge in a watcher's copy, the link a checkpoint entry the copy lacks there restarts the chain at,
    /// which the next command may chain from instead of the last command's link (`gap_edge`).
    edge: Option<B256>,
}

/// What an entry the operator streams is to the copy.
#[derive(Debug, PartialEq)]
pub(super) enum Step {
    /// One of the copy's own entries, repeated: there is nothing to append.
    Repeated,
    /// The copy's next entry, and the link after it.
    Extends(B256),
}

/// The operator's log no longer extends the copy: the copy's head, and what showed it.
#[derive(Debug, PartialEq)]
pub(super) struct Rollback {
    pub copy_head: Option<Offset>,
    pub evidence: String,
}

impl fmt::Display for Rollback {
    /// The copy's head and the evidence.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.copy_head {
            Some(head) => write!(formatter, "the operator's log does not extend the copy, which ends at {head}: "),
            None => write!(formatter, "the operator's log does not extend the empty copy: "),
        }?;
        formatter.write_str(&self.evidence)
    }
}

impl std::error::Error for Rollback {}

impl Chain {
    /// An empty copy's chain, for the commands the enclave `standby.enclave` names seals in `domain`.
    pub(super) fn new(domain: CheckpointDomain, enclave: AccountId) -> Self {
        let signers = [enclave].into_iter().collect();
        Self {
            domain,
            signers,
            link: B256::default(),
            tail: Vec::new(),
            repeat: None,
            operator_head: None,
            clean: None,
            published: None,
            edge: None,
        }
    }

    /// Notes that the copy stands at a gap's edge, a range published on chain taken in place of the log's entries:
    /// the next command may chain from `restart`, the link a checkpoint entry the copy lacks there restarts at.
    pub(super) fn gap_edge(&mut self, restart: B256) {
        self.edge = Some(restart);
    }

    /// Takes `link` as the link after the copy's last entry, the one its replica's seal checks hold to, for a copy
    /// whose files a gap leaves without a checkpoint entry `record` would restart the chain at.
    pub(super) fn relink(&mut self, link: B256) {
        self.link = link;
    }

    /// Holds the copy to `ranges` from now on.
    pub(super) fn hold_to(&mut self, ranges: Ranges) {
        self.published = Some(ranges);
    }

    /// Takes the copy's next entry as read from its own files, which hold only what the stream or
    /// the archive gave it: its links are computed, not checked, and for a copy read from a command
    /// after its first, from the first checkpoint read on, as the link restarts there
    /// (`open_copy_replayed`). Its checkpoints' signers join the set that may seal what comes next:
    /// the copy is the trusted local artifact.
    /// Error cases:
    /// - the entry does not follow the last one, or its link cannot be computed
    pub(super) fn record(&mut self, entry: LogEntry) -> anyhow::Result<()> {
        let offset = offset_of(self.head(), &entry)?;
        let link = match &entry {
            LogEntry::Command(command) => command_link(self.link, command)?,
            LogEntry::Checkpoint(checkpoint) => {
                if let Ok(signer) = checkpoint.signer.parse::<AccountId>() {
                    self.signers.insert(signer);
                }
                checkpoint_link(checkpoint)?
            }
            LogEntry::Withdrawal(_) | LogEntry::Pq(_) | LogEntry::Mac(_) | LogEntry::Signer(_) | LogEntry::Link(_) => {
                self.link
            }
        };
        self.extend(offset, entry, link);
        Ok(())
    }

    /// Takes an entry `check` found to extend the copy, once the copy has it.
    pub(super) fn extend(&mut self, offset: Offset, entry: LogEntry, link: B256) {
        if matches!(entry, LogEntry::Command(_)) {
            self.tail.clear();
        }
        // A command or checkpoint the copy takes moves it past a gap's edge; one it refuses leaves the edge in place.
        if matches!(entry, LogEntry::Command(_) | LogEntry::Checkpoint(_)) {
            self.edge = None;
        }
        if let (LogEntry::Pq(seal), Some((_, LogEntry::Command(command)))) = (&entry, self.tail.first())
            && command.sequenced.seq == seal.seq
            && command.seal.as_ref().is_some_and(|by| by.signer == seal.signer)
        {
            self.clean = Some(seal.seq);
        }
        self.tail.push((offset, entry));
        self.link = link;
    }

    /// The link after the copy's last entry.
    #[cfg(test)]
    pub(super) fn link(&self) -> B256 {
        self.link
    }

    /// The last command a `pq` seal of its sealer follows with no command between, as this chain took them: a copy's
    /// own files at its open, then the stream and the archive, so a seal the host takes out of the copy later lowers
    /// no cut below it (`standby_cut`).
    pub(super) fn clean(&self) -> Option<u64> {
        self.clean
    }

    /// The offset of the copy's last entry, or `None` for an empty copy.
    pub(super) fn head(&self) -> Option<Offset> {
        self.tail.last().map(|(offset, _)| *offset)
    }

    /// The seq a resumed stream starts at: the copy's last command's, or 0 for an empty copy.
    pub(super) fn resume_seq(&self) -> u64 {
        self.tail.first().map_or(0, |(offset, _)| offset.seq)
    }

    /// Starts a connection, which repeats the tail before anything new.
    pub(super) fn begin(&mut self) {
        self.repeat = Some(0);
    }

    /// Takes the next entries from outside a connection, a range published on chain: nothing is repeated first.
    pub(super) fn take_new(&mut self) {
        self.repeat = None;
    }

    /// Starts a tail that follows the copy's entry at `after`, its last command or a later entry at
    /// that seq: it repeats the entries past `after` the copy holds before anything new.
    pub(super) fn begin_after(&mut self, after: Offset) {
        self.repeat = self.tail.iter().position(|(offset, _)| *offset > after);
    }

    /// Admits `enclave`, the vault's signer, as one that may seal the copy's next commands: a
    /// follower that re-resolves the operator in effect follows whichever enclave the vault names.
    pub(super) fn admit(&mut self, enclave: AccountId) {
        self.signers.insert(enclave);
    }

    /// Whether this connection has repeated the whole tail, or for an empty copy has extended it:
    /// the operator's log holds the copy's.
    pub(super) fn confirmed(&self) -> bool {
        self.repeat.is_none()
    }

    /// Checks a signed heartbeat's head: an operator's flushed head never trails what it streamed.
    /// Error cases:
    /// - the head is behind the copy's
    pub(super) fn heartbeat(&mut self, head: Option<Offset>) -> Result<(), Rollback> {
        match (self.head(), head) {
            (Some(copy), Some(head)) if head < copy => Err(self.rollback(format!(
                "its signed head is {head}, so it no longer holds the copy's entries after {head} through {copy}"
            ))),
            (Some(copy), None) => Err(self.rollback(format!(
                "its signed head is empty, so it no longer holds the copy's entries through {copy}"
            ))),
            _ => {
                self.operator_head = head;
                Ok(())
            }
        }
    }

    /// The operator's head as its last signed heartbeat named it, if one has.
    pub(super) fn operator_head(&self) -> Option<Offset> {
        self.operator_head
    }

    /// Checks the operator's next streamed entry: a repeat of the tail, or the copy's next entry.
    /// Error cases:
    /// - a repeat differs from the copy's entry, or skips one
    /// - a new entry does not follow the copy's head, or a command does not carry the followed
    ///   enclave's seal, for this deployment, over the link that extends the copy
    pub(super) fn check(&mut self, offset: Offset, entry: &LogEntry) -> Result<Step, Rollback> {
        if let Some(index) = self.repeat {
            let Some((expected, copied)) = self.tail.get(index) else {
                // An empty copy has nothing to repeat: its first entry is new.
                self.repeat = None;
                return self.check(offset, entry);
            };
            if offset != *expected || !repeats(copied, entry) {
                let copy = self.head().expect("a repeat has a tail");
                let seen = if offset == *expected {
                    format!("its entry at {expected} differs from the copy's")
                } else {
                    format!("it sent {offset} where the copy holds {expected}")
                };
                return Err(self.rollback(format!(
                    "{seen}, so it no longer holds the copy's entries from {expected} through {copy}"
                )));
            }
            self.repeat = (index + 1 < self.tail.len()).then_some(index + 1);
            return Ok(Step::Repeated);
        }
        let head = self.head();
        if offset_of(head, entry).ok() != Some(offset) {
            return Err(self.rollback(format!("its entry at {offset} does not follow the copy's head")));
        }
        // At a gap's edge, a checkpoint entry the copy lacks may have restarted the chain before this command.
        let edge = if matches!(entry, LogEntry::Command(_)) { self.edge } else { None };
        let not_next = |why: String| self.rollback(format!("its entry at {offset} does not extend the copy: {why}"));
        match entry {
            LogEntry::Command(command) => {
                let next = head.map_or(0, |head| head.seq + 1);
                if command.sequenced.seq != next {
                    return Err(not_next(format!("the copy's next command is seq {next}")));
                }
                let seal = command.seal.as_ref().ok_or_else(|| not_next("it carries no command seal".into()))?;
                if seal.domain != self.domain {
                    return Err(not_next(format!(
                        "it is sealed for chain {} and vault {}, not this deployment",
                        seal.domain.chain_id, seal.domain.vault
                    )));
                }
                if !self.signers.contains(&seal.signer) {
                    return Err(not_next(format!(
                        "it is sealed by {}, which no checkpoint the copy holds names",
                        seal.signer
                    )));
                }
                let mut link = command_link(self.link, command).map_err(|e| not_next(format!("{e:#}")))?;
                if let Some(restart) = edge
                    && seal.verify(command.sequenced.seq, link).is_err()
                {
                    link = command_link(restart, command).map_err(|e| not_next(format!("{e:#}")))?;
                }
                seal.verify(command.sequenced.seq, link)
                    .map_err(|_| not_next("its seal does not chain onto the copy's history".into()))?;
                if let Some(published) = self.published.as_ref().and_then(|ranges| ranges.at(next))
                    && !same_command(&published, command)
                {
                    return Err(not_next("it differs from the command the range published on chain holds".into()));
                }
                Ok(Step::Extends(link))
            }
            LogEntry::Checkpoint(checkpoint) => {
                if checkpoint.seq != offset.seq {
                    return Err(not_next(format!("it is a checkpoint for seq {}", checkpoint.seq)));
                }
                // Only a signature that recovers to the signer it names admits the signer: a forged
                // checkpoint checks nothing, and a stale or replayed one fails the same way.
                let signer = match admit_checkpoint(checkpoint, &self.domain) {
                    Ok(signer) => signer,
                    Err(why) => return Err(not_next(format!("{why:#}"))),
                };
                let link = checkpoint_link(checkpoint).map_err(|e| not_next(format!("{e:#}")))?;
                self.signers.insert(signer);
                Ok(Step::Extends(link))
            }
            // A rebuilt link is a checkpoint at an earlier seq, whose signature admits its signer as a checkpoint's does,
            // and chains nothing. The replica holds its ML-DSA half to the key the log adopted for its signer.
            LogEntry::Link(link) => {
                if link.work.checkpoint.seq > offset.seq {
                    return Err(not_next(format!("it is a link for seq {}", link.work.checkpoint.seq)));
                }
                link.verify(None).map_err(|why| not_next(format!("{why:#}")))?;
                let signer = admit_checkpoint(&link.work.checkpoint, &self.domain)
                    .map_err(|why| not_next(format!("{why:#}")))?;
                self.signers.insert(signer);
                Ok(Step::Extends(self.link))
            }
            // A seal, MAC or signer key chains nothing: the replica checks a seal under the followed signer's key.
            LogEntry::Withdrawal(_) | LogEntry::Pq(_) | LogEntry::Mac(_) | LogEntry::Signer(_) => {
                Ok(Step::Extends(self.link))
            }
        }
    }

    /// Takes the entries of the segment file at `path` as the copy's next ones, only if every one
    /// of them extends it; otherwise the chain is unchanged.
    /// Error cases:
    /// - the file cannot be read, or an entry does not extend the copy (a `Rollback` in the chain)
    pub(super) fn extend_with(&mut self, path: &Path) -> anyhow::Result<()> {
        let mut next = self.clone();
        next.repeat = None;
        crate::log::read_file(path, |entry| {
            let offset = offset_of(next.head(), &entry)?;
            let Step::Extends(link) = next.check(offset, &entry)? else {
                unreachable!("a chain with no repeat pending takes only new entries")
            };
            next.extend(offset, entry, link);
            Ok(())
        })?;
        *self = next;
        Ok(())
    }

    /// A rollback seen against the copy's current head.
    fn rollback(&self, evidence: String) -> Rollback {
        Rollback { copy_head: self.head(), evidence }
    }
}

/// The rollback anywhere in `error`'s chain of causes, if any.
pub(super) fn rollback_of(error: &anyhow::Error) -> Option<&Rollback> {
    error.chain().find_map(|cause| cause.downcast_ref::<Rollback>())
}

/// Whether `repeated`, an entry the operator streams again, is the copy's `copied`: the same entry,
/// its hex signatures and signer compared as the bytes they hold, as replay reads them, and a
/// checkpoint with or without the deployment it names, which replay reads from the log when it is
/// absent and the signature binds either way. The archive a copy was backfilled from may spell them
/// otherwise, or leave the deployment out; a checkpoint's root replay reads as written
/// (`admit_checkpoint`).
fn repeats(copied: &LogEntry, repeated: &LogEntry) -> bool {
    copied == repeated || spelt(copied) == spelt(repeated)
}

/// `entry` with its hex signatures and signer spelt as its writer spells them, a command's seal as the
/// command prefix reads it (`CommandSeal::respelt`).
pub(crate) fn spelt(entry: &LogEntry) -> LogEntry {
    let respelt = |text: &str| {
        hex::decode(text.strip_prefix("0x").unwrap_or(text))
            .map_or_else(|_| text.to_owned(), |bytes| format!("0x{}", hex::encode(bytes)))
    };
    let mut entry = entry.clone();
    match &mut entry {
        LogEntry::Command(command) => {
            if let Some(seal) = command.seal.as_ref().and_then(|seal| seal.respelt().ok().flatten()) {
                command.seal = Some(seal);
            }
        }
        LogEntry::Checkpoint(checkpoint)
        | LogEntry::Link(crate::log::LinkEntry { work: crate::checkpoints::Work { checkpoint, .. }, .. }) => {
            checkpoint.signature = respelt(&checkpoint.signature);
            checkpoint.signer = respelt(&checkpoint.signer);
            checkpoint.domain = None;
        }
        LogEntry::Withdrawal(withdrawal) => withdrawal.signature = respelt(&withdrawal.signature),
        LogEntry::Pq(_) | LogEntry::Mac(_) | LogEntry::Signer(_) => {}
    }
    entry
}

/// Whether a streamed checkpoint may enter the copy: its root must be spelt as the writer spells it,
/// `0x` and lower-case hex, which replay compares as written, and its signature must recover to the
/// signer it names, over the digest its own fields name. Returns the admitted signer.
/// Error cases:
/// - the root is spelt otherwise, the named signer does not parse, the root or signature is
///   malformed, the signature recovers to no key, or it recovers to another enclave than the entry names
pub(crate) fn admit_checkpoint(checkpoint: &Checkpoint, domain: &CheckpointDomain) -> anyhow::Result<AccountId> {
    let written = checkpoint.root.strip_prefix("0x").is_some_and(|digits| {
        digits.len() == 64 && digits.bytes().all(|digit| matches!(digit, b'0'..=b'9' | b'a'..=b'f'))
    });
    anyhow::ensure!(written, "its checkpoint root {} is not spelt as replay reads it", checkpoint.root);
    let named = checkpoint.signer.parse::<AccountId>().context("its checkpoint names no signer")?;
    let recovered = checkpoint_signer(checkpoint, domain).context("its checkpoint signature checks nothing")?;
    anyhow::ensure!(named == recovered, "its checkpoint signature recovers to another enclave than it names");
    Ok(named)
}

/// The enclave a checkpoint's signature recovers to, over the digest its own fields name
/// (`signature::digest_of`): v3's covers its v3 fields and the recorded parent, v2's the parent, v1's
/// neither. A historical entry without a domain is read against the copy's deployment.
/// Error cases:
/// - the root or signature is malformed, or the signature recovers to no key
fn checkpoint_signer(checkpoint: &Checkpoint, domain: &CheckpointDomain) -> anyhow::Result<AccountId> {
    let domain = checkpoint.domain.as_ref().unwrap_or(domain);
    let digest = crate::checkpoints::signature::digest_of(checkpoint, *domain)?;
    let bytes =
        hex::decode(checkpoint.signature.trim_start_matches("0x")).context("decoding the checkpoint signature")?;
    let signature: [u8; 65] =
        bytes.as_slice().try_into().map_err(|_| anyhow::anyhow!("the checkpoint signature is not 65 bytes"))?;
    eip712::recover(&digest.into(), &eip712::Signature::from(signature))
        .context("the checkpoint signature recovers to no key")
}

#[cfg(test)]
mod published_tests;
#[cfg(test)]
mod tests;
