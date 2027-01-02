//! The carried replay state kept up to date entry by entry beside an engine that applies the same commands,
//! as a replay folds it: the stats worker keeps one over its copy of the engine, seeded from the replay a
//! start ends with, so the node's daily snapshots carry what a replay of the log holds at their checkpoints
//! with no work on the sequencer's thread. It checks nothing: the log it folds is the node's own, and every
//! replay of it compares a snapshot's state with its own (`Replay::carried`).

use std::collections::{BTreeMap, VecDeque};

use anyhow::{Context, ensure};
use engine_core::command::Sequenced;
use engine_core::eip712::B256;
use engine_core::event::Event;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::AccountId;
use engine_core::{Engine, Fixed};
use engine_wire::PqPublicKey;

use crate::log::{Checkpoint, PrefixRing};
use crate::sequencer::SignedWithdrawal;
use crate::sequencer::replay::live::Link;
use crate::sequencer::replay::{Carried, Replay};

/// The replay state after the entries folded so far.
#[derive(Clone, Debug)]
pub(crate) struct Fold {
    /// All of the state but `links` and `authorized`, which are kept here as a replay keeps them.
    state: Carried,
    links: VecDeque<Link>,
    authorized: BTreeMap<(AccountId, u64), SignedWithdrawal>,
    /// Approvals the last command made that the engine does not keep, awaiting their withdrawal entries.
    approved: VecDeque<(AccountId, Fixed, u64)>,
    /// The access source's failure episode, as a replay follows it.
    access: crate::sequencer::access::AccessAlerts,
    /// The seq of the checkpoint folded last, while no entry has followed it.
    at_checkpoint: Option<u64>,
    /// Whether the entry folded last is a journal MAC, which a checkpoint after it notes (`Carried::mac_before`).
    after_mac: bool,
}

impl Fold {
    /// The fold `replay` holds after the entry it applied last.
    /// Error cases:
    /// - the replay is of one range of a log or from a recovery cache that carries no replay state, or of a log
    ///   whose commands carry no events
    pub(in crate::sequencer) fn of(replay: &Replay) -> anyhow::Result<Self> {
        ensure!(
            replay.folds(),
            "a replay of one range of a log, or from a recovery cache that carries no replay state, holds no whole fold"
        );
        let (payout_order, signed, authorized) = match &replay.cached {
            Some(cached) => cached.whole(replay),
            None => (replay.payout_order.clone(), replay.signed.clone(), replay.authorized.clone()),
        };
        ensure!(replay.logs_events || replay.commands == 0, "a fold is of a log whose commands carry events");
        let at_checkpoint = replay
            .last_signed_checkpoint
            .as_ref()
            .filter(|_| replay.last_offset.is_some() && replay.last_offset == replay.last_checkpoint_offset)
            .map(|checkpoint| checkpoint.seq);
        let state = Carried {
            commands: replay.commands,
            command_prefix: B256::from(replay.command_prefix),
            links: Vec::new(),
            checkpoints: replay.checkpoints,
            accounting: replay.accounting,
            genesis: replay.genesis.clone(),
            activations: replay.activations.clone(),
            params_seq: replay.params_seq,
            checkpoint_signers: replay.signers_seen.clone(),
            checkpoint_roots: replay.payout_checkpoints.clone(),
            takings: replay.takings.applied_throughout(),
            payout_order,
            signed,
            authorized: Vec::new(),
            deferred: replay.deferred.clone(),
            requires_checkpoint_gate: replay.requires_checkpoint_gate,
            access_failed_since: None,
            sealed_by: replay.origin.cover().sealed_by().clone(),
            pq_keys: replay.origin.cover().keys().iter().map(|(signer, key)| (*signer, key.to_base64())).collect(),
            pq_candidates: replay.origin.cover().candidates().iter().map(|(by, key)| (*by, key.to_base64())).collect(),
            mac_before: replay.origin.mac_before(),
            points: None,
        };
        let (links, approved, access) = (replay.recent.clone(), replay.approved.clone(), replay.access_alerts.clone());
        let after_mac = matches!(replay.origin.tail(), crate::sequencer::origin::tail::Tail::Mac { .. });
        Ok(Self { state, links, authorized, approved, access, at_checkpoint, after_mac })
    }

    /// The state a daily snapshot of the checkpoint at `seq`, folded last, carries.
    /// Error cases:
    /// - the entry folded last is not a checkpoint at `seq`
    pub(crate) fn carried(&self, seq: u64) -> anyhow::Result<Carried> {
        ensure!(
            self.at_checkpoint == Some(seq) && self.approved.is_empty(),
            "the fold is not at the checkpoint at seq {seq}, but after {:?}",
            self.links.back().map(|link| link.seq)
        );
        let mut carried = self.state.clone();
        carried.links = self.links.iter().copied().collect();
        carried.authorized = self.authorized.values().cloned().collect();
        carried.access_failed_since = self.access.failed_since();
        Ok(carried)
    }

    /// The SHA-256 of everything the fold holds, by which a test compares two folds of one log.
    #[cfg(test)]
    pub(crate) fn digest(&self) -> [u8; 32] {
        let mut state = self.state.clone();
        state.links = self.links.iter().copied().collect();
        state.authorized = self.authorized.values().cloned().collect();
        let encoded = serde_json::to_vec(&(state, &self.approved, self.at_checkpoint)).expect("a fold encodes");
        <sha2::Sha256 as sha2::Digest>::digest(encoded).into()
    }

    /// Folds a command `engine` applied, `sequenced`, which gave `events` and moved the engine from protocol
    /// `before`, with its cumulative command prefix `link` and its seal's signer, as a replay folds it.
    /// Error cases:
    /// - the checkpoint accounting refuses the events
    pub(crate) fn command(
        &mut self,
        engine: &Engine,
        sequenced: &Sequenced,
        events: &[Event],
        before: ProtocolVersion,
        (link, sealer): (B256, Option<AccountId>),
    ) -> anyhow::Result<()> {
        self.access.observe(engine, &sequenced.cmd, events);
        let (seq, ts, state) = (sequenced.seq, sequenced.ts, &mut self.state);
        state.genesis.command(sequenced, events);
        if crate::sequencer::house::applied_set_params(&sequenced.cmd, events) {
            state.params_seq = Some(seq);
        }
        if engine.protocol_version() != before {
            state.activations.push((engine.protocol_version(), seq));
        }
        state.accounting.apply(&sequenced.cmd, events).with_context(|| format!("folding seq {seq}"))?;
        state.takings.stamped(seq, ts);
        state.takings.command(seq, events);
        let kept = |account: AccountId, nonce: u64| engine.withdrawal_approval(account, nonce).is_some();
        for (index, event) in events.iter().enumerate() {
            if let Event::WithdrawalApproved { account, nonce, .. } = event
                && kept(*account, *nonce)
            {
                state.payout_order.push(((*account, *nonce), index));
            }
        }
        self.approved = events
            .iter()
            .filter_map(|event| match event {
                Event::WithdrawalApproved { account, amount, nonce } if !kept(*account, *nonce) => {
                    Some((*account, *amount, *nonce))
                }
                _ => None,
            })
            .collect();
        state.commands += 1;
        state.command_prefix = link;
        self.links.push_back(Link { seq, link, ts, sealer });
        if self.links.len() > PrefixRing::CAPACITY {
            self.links.pop_front();
        }
        (self.at_checkpoint, self.after_mac) = (None, false);
        Ok(())
    }

    /// Folds an entry other than a command, as a replay folds the one it accepts:
    ///
    /// - a withdrawal or a checkpoint;
    /// - a `pq` seal, whose command becomes its signer's last seal and whose candidate key is adopted when the seal
    ///   verifies under it (`adopt`), and which closes the genesis when it names the genesis credit
    ///   (`GenesisProgress::sealed`);
    /// - a `signer` entry, whose key becomes a candidate unless its signer has one adopted;
    /// - a MAC, which folds only that a checkpoint right after it follows a MAC (`Carried::mac_before`).
    ///
    /// Error cases:
    /// - as `withdrawal` and `checkpoint`, or a `signer` entry's key does not decode
    pub(crate) fn entry(&mut self, entry: &crate::log::LogEntry) -> anyhow::Result<()> {
        use crate::log::LogEntry;
        let folded = match entry {
            LogEntry::Withdrawal(withdrawal) => self.withdrawal(withdrawal),
            LogEntry::Checkpoint(checkpoint) => self.checkpoint(checkpoint),
            LogEntry::Pq(seal) => {
                self.state.sealed_by.insert(seal.signer, seal.seq);
                self.state.genesis.sealed(seal.seq);
                self.adopt(seal);
                Ok(())
            }
            // Encoded as the replay's cover encodes the key it decoded, so the two folds carry the same bytes.
            LogEntry::Signer(signer) => {
                let key = signer.key()?.to_base64();
                if !self.state.pq_keys.contains_key(&signer.signer) {
                    let candidates = &mut self.state.pq_candidates;
                    candidates.retain(|held| *held != (signer.signer, key.clone()));
                    candidates.push((signer.signer, key));
                    if candidates.len() > crate::sequencer::origin::pq::CANDIDATES {
                        let signers: Vec<AccountId> = candidates.iter().map(|(by, _)| *by).collect();
                        candidates.remove(crate::sequencer::origin::pq::evicted(&signers));
                    }
                }
                Ok(())
            }
            LogEntry::Command(_) | LogEntry::Mac(_) => Ok(()),
        };
        self.after_mac = matches!(entry, LogEntry::Mac(_));
        folded
    }

    /// Adopts, for `seal`'s signer with no key adopted, the newest of its candidate keys that `seal` verifies under, its
    /// other candidates going, as the replay's cover does once the seal stands (`Cover::seal`).
    fn adopt(&mut self, seal: &crate::log::PqSeal) {
        let state = &mut self.state;
        if state.pq_keys.contains_key(&seal.signer) {
            return;
        }
        let verifies = |key: &String| PqPublicKey::from_base64(key).is_ok_and(|key| seal.verify(&key).is_ok());
        let candidates = state.pq_candidates.iter().rev().filter(|(by, _)| *by == seal.signer);
        if let Some((_, key)) = candidates.map(|(by, key)| (*by, key.clone())).find(|(_, key)| verifies(key)) {
            state.pq_candidates.retain(|(by, _)| *by != seal.signer);
            state.pq_keys.insert(seal.signer, key);
        }
    }

    /// Folds a withdrawal entry, as a replay folds the one it accepts.
    /// Error cases:
    /// - an untyped entry signs neither a deferred approval nor the next one its command made
    pub(crate) fn withdrawal(&mut self, withdrawal: &SignedWithdrawal) -> anyhow::Result<()> {
        let key = (withdrawal.account, withdrawal.nonce);
        if withdrawal.authorization.is_some() {
            self.authorized.insert(key, withdrawal.clone());
        } else if let Some(seq) = withdrawal.approved_seq {
            let deferred = (seq, withdrawal.account, withdrawal.amount, withdrawal.nonce);
            let at = self.state.deferred.iter().position(|value| *value == deferred);
            self.state.deferred.remove(at.context("the fold holds no such deferred approval")?);
        } else {
            ensure!(
                self.approved.front() == Some(&(withdrawal.account, withdrawal.amount, withdrawal.nonce)),
                "the fold holds no such approval awaiting its signature"
            );
            self.approved.pop_front();
        }
        self.state.signed.insert(key);
        (self.at_checkpoint, self.after_mac) = (None, false);
        Ok(())
    }

    /// Folds a checkpoint entry, as a replay folds the one it accepts.
    /// Error cases:
    /// - the checkpoint's root or signer does not parse
    pub(crate) fn checkpoint(&mut self, checkpoint: &Checkpoint) -> anyhow::Result<()> {
        let state = &mut self.state;
        if checkpoint.deferred_withdrawals {
            let approved = self.approved.drain(..);
            state.deferred.extend(approved.map(|(account, amount, nonce)| (checkpoint.seq, account, amount, nonce)));
        }
        state.requires_checkpoint_gate |= checkpoint.parent.is_some();
        state.checkpoint_roots.insert(checkpoint.seq, checkpoint.root.parse().context("the checkpoint's root")?);
        state.checkpoint_signers.insert(checkpoint.signer.parse().context("the checkpoint's signer")?);
        state.checkpoints += 1;
        state.genesis.checkpoint();
        state.mac_before = self.after_mac;
        (self.at_checkpoint, self.after_mac) = (Some(checkpoint.seq), false);
        Ok(())
    }
}
