//! The strike scenario's stage, as the faults scenario sets it: the schedule over the vault with its seed receiver and
//! an `ArbSys` stand-in, and A, B and C staked, registered with 2,000 MONKEY self-bonds, approved, delegating to
//! themselves, with rotation on and a standby key each that the vault's first signer vouches for.

use std::sync::Arc;

use alloy::primitives::{Address, B256, Bytes};
use alloy::sol_types::{SolCall, SolValue};
use k256::ecdsa::SigningKey;
use serde_json::json;

use super::super::super::chain::{Chain, Parameters, delegateCall, setParametersCall, setRotationCall};
use super::super::super::{CONFIG_HASH, DIGEST_A, DIGEST_B, monkey};
use super::super::{DAY_SECS, DIGEST_C, KEYS, RULE, STAKES, SWITCH_BUDGET_SECS, setCustodyCall, setRegistryCall};
use crate::checkpoints::scenario::deploy;
use crate::tee::EnclaveKey;
use crate::tee::sealing::Release;

/// Each member's self-bond, in whole MONKEY.
pub(super) const BOND: u64 = 2_000;

/// The schedule's contracts: its seed receiver, the schedule and its log heads.
pub(super) struct Schedule {
    pub receiver: Address,
    pub schedule: Address,
    pub log_heads: Address,
}

/// A, B and C: their accounts, the releases their standby keys are registered for, and those keys.
pub(super) struct Members {
    pub accounts: [Address; 3],
    pub releases: [B256; 3],
    pub standbys: Vec<Arc<EnclaveKey>>,
}

/// Deploys the schedule with the faults scenario's heartbeat rule, its seed receiver and the `ArbSys` stand-in its
/// `witness` reads, and names it on `chain`.
pub(super) async fn schedule(chain: &mut Chain) -> Schedule {
    let stand_in = deploy(&chain.provider, chain.accounts[0], "ChainArbSys.sol/ChainArbSys.json", &[]).await;
    let code: Bytes = chain.provider.request("eth_getCode", (stand_in, "latest")).await.expect("the stand-in's code");
    chain.rpc("anvil_setCode", json!(["0x0000000000000000000000000000000000000064", code])).await;
    let receiver = deploy(
        &chain.provider,
        chain.accounts[0],
        "SeedReceiver.sol/SeedReceiver.json",
        &(chain.accounts[9], 1_606_824_023u64, DAY_SECS).abi_encode_params(),
    )
    .await;
    let (schedule, log_heads) = chain.deploy_schedule_with(receiver, RULE, SWITCH_BUDGET_SECS).await;
    chain.schedule = Some(schedule);
    Schedule { receiver, schedule, log_heads }
}

/// Stakes, registers and approves A, B and C, has each delegate its stake to itself and register a standby key that
/// `signing`, the vault's first signer, vouches for, and turns rotation on with the schedule `schedule` over the vault.
pub(super) async fn members(chain: &mut Chain, signing: &EnclaveKey, schedule: Address) -> Members {
    let accounts = [chain.accounts[2], chain.accounts[3], chain.accounts[4]];
    let keys = KEYS.map(|key| SigningKey::from_slice(&key).expect("an admin key"));
    let digests = [DIGEST_A, DIGEST_B, DIGEST_C];
    let releases = digests.map(|digest| B256::from(Release { launch_digest: digest, config_sha256: CONFIG_HASH }.id()));
    for i in 0..3 {
        chain.stake(accounts[i], monkey(STAKES[i])).await;
        chain.register(accounts[i], &keys[i], monkey(BOND), digests[i]).await;
    }
    let daily = Parameters { epochLength: DAY_SECS, ..super::super::super::dev_parameters().0 };
    let mut calls = vec![
        (chain.registry, setParametersCall { parameters: daily }.abi_encode()),
        (chain.registry, setCustodyCall { vault_: chain.vault, schedule_: schedule }.abi_encode()),
        (chain.vault, setRegistryCall { registry_: chain.registry }.abi_encode()),
    ];
    calls.extend((0..3).map(|i| (chain.registry, chain.approval(accounts[i], digests[i]))));
    calls.push((chain.registry, setRotationCall { enabled: true }.abi_encode()));
    chain.govern_each(calls).await;
    let standbys: Vec<Arc<EnclaveKey>> = (0..3).map(|_| Arc::new(EnclaveKey::generate())).collect();
    for i in 0..3 {
        let delegate = delegateCall { candidate: accounts[i], amount: monkey(STAKES[i]) };
        chain.send(accounts[i], chain.staking, delegate.abi_encode()).await;
        let pair = (Address::from(standbys[i].address()), standbys[i].pq_public_key());
        chain.register_standby(accounts[i], releases[i], pair, signing).await;
    }
    Members { accounts, releases, standbys }
}
