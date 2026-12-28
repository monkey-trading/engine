//! Deposit watchers over the fake chain.

use std::path::Path;

use crate::config::EvmCustodySection;
use crate::custody::evm::DepositWatcher;
use crate::custody::tests::fakes::{CHAIN_ID, FakeChain, VAULT, evm_toml};

/// A watcher over `chain` with its cursor in `dir`, after a log ending at `log_seq`.
pub(in crate::custody::tests) fn watcher(
    chain: &FakeChain,
    dir: &Path,
    max_block_range: u64,
    log_seq: Option<u64>,
) -> DepositWatcher<FakeChain> {
    watcher_with_confirmations(chain, dir, max_block_range, log_seq, 0)
}

/// A watcher whose final block sits `confirmations` below the tagged block.
pub(in crate::custody::tests) fn watcher_with_confirmations(
    chain: &FakeChain,
    dir: &Path,
    max_block_range: u64,
    log_seq: Option<u64>,
    confirmations: u64,
) -> DepositWatcher<FakeChain> {
    let toml = evm_toml(dir, max_block_range).replace("confirmations = 0", &format!("confirmations = {confirmations}"));
    let cfg: EvmCustodySection = toml::from_str(&toml).unwrap();
    DepositWatcher::start_legacy(chain.clone(), &cfg, CHAIN_ID, VAULT, log_seq).unwrap()
}

/// A watcher whose release-tag budget differs from the batch-posting budget, through the
/// configuration wiring production uses.
pub(in crate::custody::tests) fn watcher_with_finality_budget(
    chain: &FakeChain,
    dir: &Path,
    max_block_range: u64,
    log_seq: Option<u64>,
    finality_stalled_after: &str,
) -> DepositWatcher<FakeChain> {
    let toml = evm_toml(dir, max_block_range)
        .replace("finality_stalled_after = \"1s\"", &format!("finality_stalled_after = \"{finality_stalled_after}\""));
    let cfg: EvmCustodySection = toml::from_str(&toml).unwrap();
    DepositWatcher::start_legacy(chain.clone(), &cfg, CHAIN_ID, VAULT, log_seq).unwrap()
}
