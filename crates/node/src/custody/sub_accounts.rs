//! The sub-account factory a config names (`[custody.sub_accounts]`, from `V94`), read through the custody quorum
//! at a final block before the node records it: the clone init-code hash the engine derives addresses with must
//! be the minimal clone of the factory's own implementation, and an address the factory derives must be the one
//! the engine derives (`contracts/src/SubAccountFactory.sol`).

use alloy::primitives::{Address, U256};
use alloy::sol;
use alloy::sol_types::SolCall;
use anyhow::{Context, ensure};
use engine_core::sub_accounts::{SubAccountFactory, clone_init_code_hash};
use engine_core::types::AccountId;

use crate::config::CustodySection;
use crate::custody::evm::VaultReader;
use crate::custody::{ContractQuorum, Quorum, read_final_on};

sol! {
    function implementation() external view returns (address);
    function subAccountAddress(address owner, uint256 index) external view returns (address);
}

/// The owner and index whose address the check derives on both sides: any will do.
pub(crate) const PROBE: (AccountId, u8) = (AccountId([0x5a; 20]), 9);

/// What the factory answers at a final block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FactoryReading {
    /// The implementation its clones delegate to.
    pub(crate) implementation: AccountId,
    /// The address it derives for `PROBE`.
    pub(crate) probe: AccountId,
}

impl FactoryReading {
    /// Why `configured` is not the factory read, if it is not.
    pub(crate) fn refusal(&self, configured: &SubAccountFactory) -> Option<String> {
        let hash = clone_init_code_hash(self.implementation);
        if hash != configured.init_code_hash {
            return Some(format!(
                "the factory's clones of {} deploy init code hashing to {hash}, not the configured {}",
                self.implementation, configured.init_code_hash
            ));
        }
        let derived = configured.address(PROBE.0, PROBE.1);
        (derived != self.probe)
            .then(|| format!("the factory derives {} for a probe the engine derives as {derived}", self.probe))
    }
}

/// The factory at `factory`'s answers, read by a strict majority of providers that serve the configured chain
/// and vault token at the credit tag's final block.
/// Error cases:
/// - EVM custody without `[custody.evm]`, or the quorum cannot be built
/// - see `read_on`
pub(crate) async fn read(custody: &CustodySection, factory: AccountId) -> anyhow::Result<FactoryReading> {
    let evm = custody.evm.as_ref().context("custody.provider = \"evm\" needs [custody.evm]")?;
    let quorum = ContractQuorum::connect(custody, "sub_account_factory")?;
    read_on(quorum.quorum(), factory, (custody.chain_id, evm.usdc)).await
}

/// `read` over `quorum`, whose providers must serve chain `chain_id` and the vault token `token`.
/// Error cases:
/// - the providers lack an identity, finality or call quorum, serve another chain or token, or name no final
///   block; the factory has no code there, so its calls revert, or an answer does not decode
pub(crate) async fn read_on<R: VaultReader + Sync>(
    quorum: &Quorum<R>,
    factory: AccountId,
    (chain_id, token): (u64, Address),
) -> anyhow::Result<FactoryReading> {
    let to = Address::from(factory.0);
    let probe = subAccountAddressCall { owner: Address::from(PROBE.0.0), index: U256::from(PROBE.1) };
    let (_, answers) = read_final_on(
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
        |_| {
            vec![
                ("sub_account_implementation", to, implementationCall {}.abi_encode().into()),
                ("sub_account_address", to, probe.abi_encode().into()),
            ]
        },
    )
    .await
    .context("reading the sub-account factory")?;
    let [implementation, probe] = &answers[..] else { anyhow::bail!("two calls answer two values") };
    let implementation =
        implementationCall::abi_decode_returns(implementation).context("decoding the factory's implementation")?;
    let probe = subAccountAddressCall::abi_decode_returns(probe).context("decoding the factory's derived address")?;
    Ok(FactoryReading { implementation: AccountId(implementation.into()), probe: AccountId(probe.into()) })
}

#[cfg(test)]
mod tests;
