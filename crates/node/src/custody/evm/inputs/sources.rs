//! The contracts the vault's input proof resolves each source to, read as `InputProof.sourceOf` reads them: the
//! vault's deposit counter; through the vault's registry its staking contract and the registry itself; the
//! registry's schedule while the schedule's log heads follow this vault; and that schedule's governance record's vote
//! and fault proof contracts. Each is read through the quorum at the withdrawal-finality tag's block, and counts where
//! its `inputCount()` answers one word, as the proof reads it. With an input proof configured, every poll reads them
//! once `SOURCES_READ_EVERY` has passed since the last good read, since the record can be filled and a schedule named
//! after a start, and publishes them with the read's time to the input hold, which holds checkpoints while one counts
//! and the log does not count it, and once the list is `custody::SOURCES_STALE_AFTER` old. A read that fails pages
//! Warning `input_sources_unread` once until one succeeds. Each counting contract the log will not count pages
//! Critical once: `input_source_unconfigured` where the configuration does not name it for its source, and
//! `input_source_uncounted` where the configuration names it but the counters the log recorded leave it out, which
//! only a new log recovers. A read that finds otherwise ends the episode, and the first good read after a start ends
//! each of these episodes an earlier process may have left open.

use std::time::Duration;

use alloy::primitives::{Address, Bytes};
use alloy::sol;
use alloy::sol_types::SolCall;
use engine_core::inputs::{InputCounters, InputSource};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tracing::{debug, error, info, warn};

use crate::custody::Provable;
use crate::custody::credit::query;
use crate::custody::evm::inputs::{depositInputsCall, inputCountCall};
use crate::custody::evm::{BlockRef, DepositWatcher, VaultReader};
use crate::custody::stall::PollError;
use crate::sequencer::Request;

/// How long a read of the input proof's sources stands before the next.
const SOURCES_READ_EVERY: Duration = Duration::from_secs(10 * 60);

/// A counting contract the configuration does not name for its source.
const UNCONFIGURED: &str = "input_source_unconfigured";
/// A counting contract the configuration names that the counters the log recorded leave out.
const UNCOUNTED: &str = "input_source_uncounted";

sol! {
    function registry() external view returns (address);
    function staking() external view returns (address);
    function schedule() external view returns (address);
    function logHeads() external view returns (address);
    function vault() external view returns (address);
    function governanceRecord() external view returns (address);
    function vote() external view returns (address);
    function faultProof() external view returns (address);
}

impl<V: VaultReader> DepositWatcher<V> {
    /// With an input proof configured, reads, pages and publishes its sources at `release`, the withdrawal-finality
    /// tag's block, once `SOURCES_READ_EVERY` has passed since the last good read, as the module states. A failed read
    /// keeps the last published sources, with their read's time.
    /// Error cases:
    /// - fatal: the sequencer has stopped
    pub(in crate::custody::evm) async fn read_input_sources(
        &mut self,
        tx: &mpsc::Sender<Request>,
        release: Option<BlockRef>,
    ) -> Result<(), PollError> {
        let due = self.inputs.sources_read.is_none_or(|read| read.elapsed() >= SOURCES_READ_EVERY);
        let (Some(at), true, Some(_)) = (release, due, self.inputs.hold.lag) else { return Ok(()) };
        let sources = match self.input_sources(at).await {
            Ok(sources) => sources,
            Err(e) if self.inputs.unread => {
                debug!("the contracts the input proof resolves are still unread: {e:#}");
                return Ok(());
            }
            Err(e) => {
                warn!(alert = "input_sources_unread", "could not read the contracts the input proof resolves: {e:#}");
                self.inputs.unread = true;
                return Ok(());
            }
        };
        let counted = query(tx, |engine| engine.input_counters().cloned()).await.map_err(PollError::Fatal)?;
        let first = !std::mem::replace(&mut self.inputs.settled, true);
        if std::mem::take(&mut self.inputs.unread) || first {
            info!(alert_resolved = "input_sources_unread", "the contracts the input proof resolves are read");
        }
        for (source, provable) in InputSource::ALL.into_iter().zip(sources) {
            self.page_source(source, provable, counted.as_ref(), first);
        }
        let read = Instant::now();
        self.inputs.hold.provable.publish(sources, read.into_std());
        self.inputs.sources_read = Some(read);
        Ok(())
    }

    /// Pages `source`, resolved to `provable`, once an episode where the log will not count it, as the module states,
    /// and ends its episode where it will: one this process opened, or with `first`, one an earlier process may have.
    fn page_source(&mut self, source: InputSource, provable: Provable, counted: Option<&InputCounters>, first: bool) {
        let alert = match provable {
            Provable::Unconfigured(contract) => Some((UNCONFIGURED, contract, "the configuration does not name")),
            Provable::Configured(contract) if counted.is_some_and(|counted| counted.get(source).is_none()) => {
                Some((UNCOUNTED, contract, "the log does not count, which only a new log recovers"))
            }
            _ => None,
        };
        let paged = self.inputs.paged.iter().find(|(paged, _)| *paged == source).map(|(_, alert)| *alert);
        for open in [UNCONFIGURED, UNCOUNTED] {
            let ends = paged == Some(open) || (first && paged.is_none());
            if ends && alert.is_none_or(|(name, ..)| name != open) {
                info!(alert_resolved = open, %source, "the input proof finds no uncounted {source} contract");
            }
        }
        self.inputs.paged.retain(|(paged, _)| *paged != source);
        let Some((name, contract, why)) = alert else { return };
        if paged != Some(name) {
            error!(
                alert = name,
                %source,
                "the input proof can prove the {source}'s events at {contract}, which {why}, so no checkpoint is signed"
            );
        }
        self.inputs.paged.push((source, name));
    }

    /// Each source's contract as the input proof resolves it in block `at`, against the contract the configuration
    /// names for it; the vault's deposit counter is the one it names.
    /// Error cases:
    /// - a read fails or lacks a quorum
    async fn input_sources(&self, at: BlockRef) -> anyhow::Result<[Provable; InputSource::ALL.len()]> {
        let vault = self.cursor.vault;
        let deposits = self.address(at, vault, depositInputsCall {}.abi_encode()).await?;
        let registry = self.address(at, vault, registryCall {}.abi_encode()).await?;
        let (mut staking, mut schedule) = (Address::ZERO, Address::ZERO);
        if !registry.is_zero() {
            staking = self.address(at, registry, stakingCall {}.abi_encode()).await?;
            schedule = self.address(at, registry, scheduleCall {}.abi_encode()).await?;
        }
        if !schedule.is_zero() {
            let heads = self.address(at, schedule, logHeadsCall {}.abi_encode()).await?;
            if self.address(at, heads, vaultCall {}.abi_encode()).await? != vault {
                schedule = Address::ZERO;
            }
        }
        let (mut vote, mut fault_proof) = (Address::ZERO, Address::ZERO);
        if !schedule.is_zero() {
            let record = self.address(at, schedule, governanceRecordCall {}.abi_encode()).await?;
            vote = self.address(at, record, voteCall {}.abi_encode()).await?;
            fault_proof = self.address(at, record, faultProofCall {}.abi_encode()).await?;
        }
        let resolved = [deposits, staking, registry, schedule, vote, fault_proof];
        let mut configured = self.configured_sources();
        configured[0] = Some(deposits);
        let mut sources = [Provable::None; InputSource::ALL.len()];
        for (i, contract) in resolved.into_iter().enumerate() {
            if contract.is_zero() || !self.counts(at, contract).await? {
                continue;
            }
            sources[i] = match configured[i] == Some(contract) {
                true => Provable::Configured(contract),
                false => Provable::Unconfigured(contract),
            };
        }
        Ok(sources)
    }

    /// The contract the configuration names for each chain source, in the digest's order.
    fn configured_sources(&self) -> [Option<Address>; InputSource::ALL.len()] {
        let mut configured = [None; InputSource::ALL.len()];
        for (source, contract) in self.chain_sources() {
            configured[InputSource::ALL.iter().position(|each| *each == source).expect("a source")] = Some(contract);
        }
        configured
    }

    /// The address `to` answers `data` with in block `at`, as a Solidity call decodes it: zero where the call reverts,
    /// `to` has no code, or the answer is not one clean address word.
    /// Error cases:
    /// - the read fails or lacks a quorum
    async fn address(&self, at: BlockRef, to: Address, data: Vec<u8>) -> anyhow::Result<Address> {
        if to.is_zero() {
            return Ok(Address::ZERO);
        }
        let answer = self.vault.contract_call_or_revert(at, to, Bytes::from(data)).await?;
        Ok(answer.and_then(|word| address_word(&word)).unwrap_or_default())
    }

    /// Whether `contract` answers `inputCount()` with one word in block `at`, as the input proof reads a count.
    /// Error cases:
    /// - the read fails or lacks a quorum
    async fn counts(&self, at: BlockRef, contract: Address) -> anyhow::Result<bool> {
        let answer = self.vault.contract_call_or_revert(at, contract, inputCountCall {}.abi_encode().into()).await?;
        Ok(answer.is_some_and(|word| word.len() == 32))
    }
}

/// The address `word` holds, one ABI word whose top twelve bytes are zero.
fn address_word(word: &[u8]) -> Option<Address> {
    let (padding, address) = word.split_at_checked(12).filter(|_| word.len() == 32)?;
    padding.iter().all(|byte| *byte == 0).then(|| Address::from_slice(address))
}
