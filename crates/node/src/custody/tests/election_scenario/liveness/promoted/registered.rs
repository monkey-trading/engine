//! The promoted member's registration of its replacement standby key pair, sent as the candidate sends it from the file
//! its node writes: the call stores the key's ML-DSA-65 blob in the key store the vault's verifier reads, and the
//! schedule takes both halves of the vouch the promoted member's own signer pair made.

use alloy::primitives::{Address, Bytes};
use alloy::rpc::types::TransactionRequest;
use anyhow::{Context, ensure};

use super::nodes::Seat;
use crate::checkpoints::scenario::transact;
use crate::custody::tests::election_scenario::chain::Chain;
use crate::standby_key::chain::promotableCall;

/// The gas the written registration is sent with: its key's blob, about 19.3M, the vouch's ML-DSA-65 half, about
/// 1.6M, and the rest, under Anvil's 30M block.
const REGISTRATION_GAS: u64 = 25_000_000;

/// Sends `seat`'s written registration, `standby-registration.json` in its sealing directory, to `schedule` from its
/// candidate's account, and requires the schedule to list the key it names as the candidate's promotable standby key.
/// Error cases:
/// - the file cannot be read or does not parse, the call reverts, or the schedule lists another key
pub(super) async fn send_written(chain: &Chain, seat: &Seat, schedule: Address) -> anyhow::Result<()> {
    let path = seat.dir.join("keys").join("standby-registration.json");
    let written: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    let calldata: Bytes = written["calldata"].as_str().context("the registration's calldata")?.parse()?;
    let key: Address = written["key"].as_str().context("the registration's key")?.parse()?;
    let request = TransactionRequest::default()
        .from(seat.candidate)
        .to(schedule)
        .input(calldata.into())
        .gas_limit(REGISTRATION_GAS);
    let receipt = transact(&chain.provider, request).await;
    ensure!(receipt.status(), "{}'s written registration reverted", seat.name);
    let promotable = chain.view(schedule, promotableCall { candidate: seat.candidate }).await;
    ensure!(promotable == key, "the schedule lists {promotable} as {}'s standby key, not {key}", seat.name);
    println!(
        "PASS: {}'s written registration stored its ML-DSA-65 blob and registered its replacement standby key pair, \
         {} gas",
        seat.name, receipt.gas_used
    );
    Ok(())
}
