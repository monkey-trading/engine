//! The scenario node's chain-facing pieces: the checkpoint worker and the custody section.

use std::sync::Arc;
use std::time::Duration;

use alloy::sol;
use engine_core::Fixed;
use engine_core::carry::CarryPart;
use engine_core::emissions::EmissionSchedule;
use engine_core::staking::StakingConfig;
use engine_core::types::{AccountId, Millis};
use tokio::sync::{mpsc, watch};

use super::super::chain::{Chain, monkeyCall};
use super::super::{COOLDOWN_SECS, DISTRIBUTION_EPOCH_SECS, T0_SECS};
use crate::checkpoints::{CheckpointRpc, Poster};
use crate::config::{
    CarrySection, CheckpointSection, CustodySection, FinalityTag, Genesis, NodeConfig, RpcProviderSection, TeeProvider,
};
use crate::log::CheckpointDomain;
use crate::log_check::Due;
use crate::log_check::ask::Asker;
use crate::sequencer::Request;
use crate::tee::EnclaveKey;
use crate::tee::sealing::KeyStore;
use crate::trusted_time::TrustedClock;

sol! {
    function cap() external view returns (uint256);
    function emissionsStart() external view returns (uint256);
    function checkpointSigner() external view returns (address);
    function signerEpoch() external view returns (uint64);
    function signerAtEpoch(uint64 epoch) external view returns (address);
}

/// The checkpoint worker posting to the chain's vault at the latest block from `relayer`, under the store's interval
/// cap `max_interval`, taking a checkpoint as final at the chain's `poster_finality`. On a chain with an interval cap it keeps the checkpoint work registry it shares with the
/// sequencer, as a node's does, so the sequencer holds a checkpoint back while the last is on its way to finality;
/// over any other chain the sequencer signs at its pace whatever is on its way.
pub(super) fn poster(
    chain: &Chain,
    dir: &std::path::Path,
    key: &EnclaveKey,
    (relayer, max_interval): (alloy::primitives::Address, Option<u64>),
) -> Poster<CheckpointRpc> {
    let section: CheckpointSection = toml::from_str(&format!(
        "rpc_url = {:?}\nrelayer = '{relayer:#x}'\nretry_interval = '40ms'\nrpc_timeout = '2s'",
        chain.url
    ))
    .unwrap();
    let domain = CheckpointDomain { chain_id: 31337, vault: AccountId(chain.vault.into()) };
    let signer = AccountId(key.address());
    Poster {
        chain: CheckpointRpc::new(&section, domain, chain.usdc, chain.poster_finality, 0, dir, signer)
            .unwrap()
            .with_max_interval(max_interval),
        registry: chain.interval_cap.map(|_| Default::default()),
        domain,
        signer,
        retry: section.retry_interval,
        pending_deposits_critical_after: Duration::from_secs(1),
        post_withheld: Default::default(),
        episodes: Default::default(),
        relayer_gas: None,
        struck: Default::default(),
    }
}

/// The store's interval cap a posting node over `chain` checkpoints by, read through `custody`'s quorum as a node's
/// start reads it (`custody::store_cap`): a chain started with `Chain::start_with_interval_cap`'s, and none on any other.
pub(super) async fn interval_cap(chain: &Chain, custody: &CustodySection, posting: bool) -> Option<u64> {
    let cap = chain.interval_cap.filter(|_| posting)?;
    let limits = (Duration::from_millis(40), Duration::from_secs(30));
    let read = crate::custody::store_cap::read(custody, AccountId(chain.vault.into()), limits).await.unwrap();
    assert_eq!(read, Some(cap), "the store's cap as the custody quorum reads it");
    read
}

/// A seat's asking for the log check: the vault read at the chain's release tag, and the members' promotable
/// standby keys through `custody`'s quorum, questions
/// signed with `key`, quotes verified against the mock TEE's platform `store` seals under, at
/// `trusted` time.
pub(super) fn asker(
    (chain, custody): (&Chain, &crate::config::CustodySection),
    sequencer: &mpsc::Sender<Request>,
    due: watch::Receiver<Option<Due>>,
    (store, key): (&KeyStore, Arc<EnclaveKey>),
    trusted: TrustedClock,
) -> Asker<CheckpointRpc> {
    let section: CheckpointSection = toml::from_str(&format!(
        "rpc_url = {:?}\nrelayer = '{:#x}'\nretry_interval = '40ms'\nrpc_timeout = '2s'",
        chain.url, chain.accounts[9]
    ))
    .unwrap();
    let domain = CheckpointDomain { chain_id: 31337, vault: AccountId(chain.vault.into()) };
    let vault = CheckpointRpc::read_only(&section, domain, chain.usdc, chain.release_tag, 0).unwrap();
    let quorum = Arc::new(crate::custody::ReleaseReader::connect_log_check(custody).unwrap());
    let platform = (domain, TeeProvider::Mock, Vec::new(), store.platform());
    Asker::new((vault, quorum), sequencer, due, platform, key, trusted)
}

/// The signer epoch the sequencer seals and signs under: the vault's while it names `key` as its signer, as a node's
/// checkpoint setup reads it, and the first otherwise, as before the vault names a key a scenario starts under.
pub(super) async fn signer_epoch(chain: &Chain, key: &EnclaveKey) -> u64 {
    let signer = chain.view(chain.vault, checkpointSignerCall {}).await;
    match signer.0.0 == key.address() {
        true => chain.view(chain.vault, signerEpochCall {}).await,
        false => 1,
    }
}

/// What the vault records of the keys before the one in force, for a start under a later epoch's key over a log
/// earlier keys signed, as a node's start reads it from the vault (`node::signer_history`): each epoch's signer, and
/// every checkpoint in the log in `dir` that the vault holds as it is there.
pub(crate) async fn earlier_signers(chain: &Chain, dir: &std::path::Path) -> crate::checkpoints::SignerHistory {
    let current = chain.view(chain.vault, signerEpochCall {}).await;
    let mut epochs = std::collections::BTreeMap::new();
    for epoch in 1..=current {
        epochs.insert(epoch, AccountId(chain.view(chain.vault, signerAtEpochCall { epoch }).await.0.0));
    }
    let store = crate::checkpoints::store::address(AccountId(chain.vault.into()));
    let mut checkpoints = Vec::new();
    for (_, path) in crate::log::list_segments(dir).expect("the log's segments list") {
        for entry in crate::test_support::file_entries(&path) {
            let crate::log::LogEntry::Checkpoint(checkpoint) = entry else { continue };
            let held = chain.view(store, crate::checkpoints::store::checkpointAtCall { seq: checkpoint.seq }).await;
            if !held.signer.is_zero() && format!("{:#x}", held.root) == checkpoint.root {
                let (seq, root, signer, signer_epoch) =
                    (checkpoint.seq, checkpoint.root, AccountId(held.signer.0.0), held.epoch);
                checkpoints.push(crate::checkpoints::AcceptedCheckpoint { seq, root, signer, signer_epoch });
            }
        }
    }
    crate::checkpoints::SignerHistory { checkpoints, epochs, ..Default::default() }
}

/// The governance the chain's vote contract runs, when it has one.
pub(super) fn governance(chain: &Chain) -> Option<engine_core::governance::GovernanceConfig> {
    chain.vote.map(|(vote, ttl)| engine_core::governance::GovernanceConfig {
        vote: AccountId(vote.into()),
        restriction_ttl_ms: ttl,
    })
}

/// The fault proof contract the chain runs and its penalty, when it has one.
pub(super) fn fault_proof(chain: &Chain) -> Option<engine_core::operator_faults::FaultProofConfig> {
    chain.fault_proof.map(|(contract, penalty)| engine_core::operator_faults::FaultProofConfig {
        contract: AccountId(contract.into()),
        penalty,
    })
}

/// EVM custody over the chain's proxies, crediting at the latest block and releasing at the chain's
/// release tag, with the staking contract, the registry, and any schedule mirrored.
pub(crate) fn custody_section(chain: &Chain, dir: &std::path::Path, mut custody: CustodySection) -> CustodySection {
    let anvil: crate::config::NodeConfig =
        toml::from_str(&std::fs::read_to_string(crate::test_support::ANVIL_CONFIG).unwrap()).unwrap();
    let mut evm = anvil.custody.evm.unwrap();
    evm.providers = chain
        .proxies
        .iter()
        .enumerate()
        .map(|(index, url)| {
            toml::from_str::<RpcProviderSection>(&format!("name = 'scenario-{index}'\nrpc_url = '{url}'")).unwrap()
        })
        .collect();
    evm.usdc = chain.usdc;
    evm.minter = chain.minter;
    evm.finality_tag = FinalityTag::Latest;
    evm.withdrawal_finality_tag = chain.release_tag;
    evm.confirmations = 0;
    evm.start_block = 0;
    evm.poll_interval = Duration::from_millis(30);
    evm.cursor_path = dir.join("custody.json");
    evm.staking = Some(
        toml::from_str(&format!(
            "contract = '{:#x}'\ncursor_path = '{}'\ndeployment_block = {}\n[registry]\ncontract = '{:#x}'{}{}{}{}",
            chain.staking,
            dir.join("staking.json").display(),
            chain.staking_deployed,
            chain.registry,
            chain.lens.map(|lens| format!("\nlens = '{lens:#x}'")).unwrap_or_default(),
            chain.schedule.map(|schedule| format!("\nschedule = '{schedule:#x}'")).unwrap_or_default(),
            chain
                .vote
                .map(|(vote, ttl)| format!("\n[registry.vote]\ncontract = '{vote:#x}'\nrestriction_ttl = '{ttl}ms'"))
                .unwrap_or_default(),
            chain
                .fault_proof
                .map(|(contract, penalty)| format!(
                    "\n[registry.fault_proof]\ncontract = '{contract:#x}'\npenalty = {{ initial_bps = {}, decay = '{}ms' }}",
                    penalty.initial_bps, penalty.decay_ms
                ))
                .unwrap_or_default()
        ))
        .unwrap(),
    );
    custody.chain_id = 31337;
    custody.evm = Some(evm);
    custody
}

/// `genesis` for the scenarios: no house capital, the flat 10% profit fee (the holding-time fee has a
/// scenario of its own), and staking from a fresh node's start (`start_ms`).
pub(super) fn scenario_genesis(chain: &Chain, mut genesis: Genesis) -> Genesis {
    genesis.house_capital = Fixed::ZERO;
    genesis.params.profit_fee_curve.clear();
    genesis.staking = Some(StakingConfig {
        liquidity_floor: Fixed::from_int(1_000_000),
        epoch_ms: DISTRIBUTION_EPOCH_SECS as Millis * 1000,
        start_ms: start_ms(chain),
        cooldown_ms: COOLDOWN_SECS as Millis * 1000,
    });
    genesis
}

/// Where a fresh node's clock starts: the scenarios' start, or the start a carried genesis names.
pub(super) fn start_ms(chain: &Chain) -> Millis {
    chain.carry.as_ref().map_or(T0_SECS as Millis * 1000, |(_, _, at)| *at)
}

/// The dev config with an operator that names no ML-DSA-65 key, as `config/anvil.toml`'s names none, so the operator
/// signs with ECDSA alone and its logs stay at `V107`, where the registry's elections, installations and turns hand over
/// an admin address alone. A chain setting `hybrid_operator` runs the dev config's pair instead.
pub(in crate::custody::tests::election_scenario) fn scenario_config() -> NodeConfig {
    let mut cfg = crate::test_support::dev_config();
    cfg.operator.pq_public_key = None;
    cfg
}

/// The config a node whose fresh log carries the state `chain.carry` names starts under, its log and custody
/// cursors in `dir`: EVM custody over the chain, and the scenario genesis with `[genesis.carry]`.
pub(in crate::custody::tests::election_scenario) fn carry_config(chain: &Chain, dir: &std::path::Path) -> NodeConfig {
    let (source, file, _) = chain.carry.clone().expect("the chain names a carry");
    let mut cfg = scenario_config();
    cfg.custody.provider = crate::config::CustodyProvider::Evm;
    cfg.custody.vault = format!("{:#x}", chain.vault);
    cfg.custody = custody_section(chain, dir, cfg.custody);
    cfg.genesis = scenario_genesis(chain, cfg.genesis);
    cfg.genesis.carry = Some(CarrySection { vault: AccountId(source.into()), file });
    cfg
}

/// The parts a fresh node's genesis carries: none unless `chain.carry` names a source, and then those a start
/// takes once the chain shows the move done (`carry::boot::carried_parts`), at the minter's emission schedule.
pub(super) async fn carried(chain: &Chain, dir: &std::path::Path, clock: &dyn crate::clock::Clock) -> Vec<CarryPart> {
    if chain.carry.is_none() {
        return Vec::new();
    }
    let schedule = minter_schedule(chain).await;
    let cfg = carry_config(chain, dir);
    crate::carry::boot::carried_parts(&cfg, Some(schedule), clock).await.expect("the carry applies")
}

/// The emission schedule the minter was deployed with: the period budget its MONKEY cap was derived from, and its
/// start.
pub(in crate::custody::tests::election_scenario) async fn minter_schedule(chain: &Chain) -> EmissionSchedule {
    use crate::checkpoints::minter_schedule::{budget_from_cap, start_from_seconds};
    let monkey = chain.view(chain.minter, monkeyCall {}).await;
    let cap = chain.view(monkey, capCall {}).await;
    let start = chain.view(chain.minter, emissionsStartCall {}).await;
    let period_budget = budget_from_cap(cap).expect("the minter's cap gives a budget");
    EmissionSchedule { start_ms: start_from_seconds(start).expect("the minter's start is a stamp"), period_budget }
}
