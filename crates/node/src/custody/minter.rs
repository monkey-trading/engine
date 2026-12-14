//! The emission schedule the configured `MonkeyMinter` was deployed with, read through the custody quorum at a final
//! block, as the staking contract's terms are: the period budget its MONKEY token's cap was derived from, and its
//! emissions start (`contracts/src/MonkeyMinter.sol`). A start compares the engine's schedule with it
//! (`checkpoints/minter_schedule.rs`).

use alloy::primitives::Address;
use alloy::sol;
use alloy::sol_types::SolCall;
use anyhow::{Context, bail, ensure};
use engine_core::emissions::EmissionSchedule;

use crate::checkpoints::minter_schedule::{MinterPredatesCap, budget_from_cap, start_from_seconds};
use crate::config::CustodySection;
use crate::custody::evm::VaultReader;
use crate::custody::{ContractQuorum, Quorum, read_final_on};

// The minter's getters and its token's cap, as `MonkeyMinter.sol` and `MonkeyToken.sol` declare them.
sol! {
    function monkey() external view returns (address);
    function emissionsStart() external view returns (uint256);
    function cap() external view returns (uint256);
}

/// The emission schedule `minter` was deployed with, read by a strict majority of providers that serve the configured
/// chain and vault token at the credit tag's final block.
/// Error cases:
/// - EVM custody without `[custody.evm]`, or the quorum cannot be built
/// - see `read_on`
pub(crate) async fn read(custody: &CustodySection, minter: Address) -> anyhow::Result<EmissionSchedule> {
    let evm = custody.evm.as_ref().context("custody.provider = \"evm\" needs [custody.evm]")?;
    let quorum = ContractQuorum::connect(custody, "minter_schedule")?;
    read_on(quorum.quorum(), minter, (custody.chain_id, evm.usdc)).await
}

/// `read` over `quorum`, whose providers must serve chain `chain_id` and the vault token `token`. Every call runs at
/// the one final block.
/// Error cases:
/// - the providers lack an identity, finality, header or call quorum, serve another chain or token, or name no final
///   block
/// - `minter` holds no minter, or its token no cap, so an answer does not decode
/// - a cap that no period budget the engine accepts gives (see `budget_from_cap`), or a start past the latest stamp
/// - the providers agree that `minter` reverts `emissionsStart()`, as one deployed before it had one does
///   (`MinterPredatesCap`)
pub(crate) async fn read_on<R: VaultReader + Sync>(
    quorum: &Quorum<R>,
    minter: Address,
    (chain_id, token): (u64, Address),
) -> anyhow::Result<EmissionSchedule> {
    let (block, _, answers) = read_final_on(
        quorum,
        |identity| {
            ensure!(
                (identity.chain_id, identity.token) == (chain_id, Some(token)),
                "the providers serve chain {} and token {:?}, not the configured chain {chain_id} and token {token}",
                identity.chain_id,
                identity.token
            );
            Ok(())
        },
        |_| vec![("minter_token", minter, monkeyCall {}.abi_encode().into())],
    )
    .await
    .context("reading the minter")?;
    let [monkey] = &answers[..] else { bail!("one call answers one value") };
    let monkey = monkeyCall::abi_decode_returns(monkey)
        .with_context(|| format!("the minter's address holds no minter at final block {}", block.number))?;
    let start = quorum
        .call_or_revert_as("minter_emissions_start", block, minter, emissionsStartCall {}.abi_encode().into())
        .await
        .context("reading the minter's emissions start")?
        .ok_or(MinterPredatesCap(minter))?;
    let start = emissionsStartCall::abi_decode_returns(&start).context("decoding the minter's emissions start")?;
    let cap = quorum
        .call_as("minter_token_cap", block, monkey, capCall {}.abi_encode().into())
        .await
        .context("reading MONKEY's cap")?;
    let cap = capCall::abi_decode_returns(&cap).context("decoding MONKEY's cap")?;
    Ok(EmissionSchedule { start_ms: start_from_seconds(start)?, period_budget: budget_from_cap(cap)? })
}
