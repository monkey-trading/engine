//! The start's read of the configured `InputProof` at the withdrawal-finality tag's block: its allowed lag, once it has
//! code there, serves the vault and the vault names it among its dispute contracts; and, with none configured, the
//! vault's deposit counter with code there.

use std::time::Duration;

use alloy::primitives::{Address, Bytes};
use alloy::sol_types::SolCall;

use crate::custody::chain::BlockLink;
use crate::custody::evm::{BlockRef, Finality, StakingEvent, VaultDeposit, VaultIdentity, VaultReader};
use crate::custody::input_proof::{read_deposit_counter, read_input_lag};
use crate::custody::quorum::Quorum;
use crate::custody::tests::fakes::FakeChain;

alloy::sol! {
    function vault() external view returns (address);
    function allowedLag() external view returns (uint64);
    function isDisputeContract(address account) external view returns (bool);
    function depositInputs() external view returns (address);
}

const VAULT: Address = Address::repeat_byte(0x7a);
const INPUT_PROOF: Address = Address::repeat_byte(0x1f);
const COUNTER: Address = Address::repeat_byte(0xd1);
/// Twelve hours.
const LAG: u64 = 43_200;

/// A provider over a fake chain whose `InputProof` serves `served`, whose vault names `named` among its dispute
/// contracts, and whose vault's `depositInputs()` names `counter`, reverting with none; the input proof and `COUNTER`
/// have code from block `deployed`.
#[derive(Clone)]
struct Provider {
    chain: FakeChain,
    served: Address,
    named: Option<Address>,
    counter: Option<Address>,
    deployed: u64,
}

impl VaultReader for Provider {
    async fn identity(&self) -> anyhow::Result<VaultIdentity> {
        self.chain.identity().await
    }

    async fn finality(&self) -> anyhow::Result<Finality> {
        self.chain.finality().await
    }

    async fn withdrawal_finality(&self) -> anyhow::Result<Finality> {
        self.chain.withdrawal_finality().await
    }

    async fn headers(&self, from: u64, to: u64) -> anyhow::Result<Vec<BlockLink>> {
        self.chain.headers(from, to).await
    }

    async fn deposits(&self, from: u64, to: u64) -> anyhow::Result<Vec<VaultDeposit>> {
        self.chain.deposits(from, to).await
    }

    async fn deposit_count(&self, at: BlockRef) -> anyhow::Result<u64> {
        self.chain.deposit_count(at).await
    }

    async fn staking_events(&self, from: u64, to: BlockRef) -> anyhow::Result<Vec<StakingEvent>> {
        self.chain.staking_events(from, to).await
    }

    async fn contract_call(&self, at: BlockRef, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        Ok(match (to, data.get(..4)) {
            (INPUT_PROOF, _) if at.number < self.deployed => Bytes::new(),
            (INPUT_PROOF, Some(selector)) if selector == vaultCall::SELECTOR => {
                vaultCall::abi_encode_returns(&self.served).into()
            }
            (INPUT_PROOF, Some(selector)) if selector == allowedLagCall::SELECTOR => {
                allowedLagCall::abi_encode_returns(&LAG).into()
            }
            (VAULT, _) => {
                let call = isDisputeContractCall::abi_decode(&data)?;
                isDisputeContractCall::abi_encode_returns(&(Some(call.account) == self.named)).into()
            }
            _ => anyhow::bail!("execution reverted"),
        })
    }

    async fn contract_call_or_revert(&self, _at: BlockRef, to: Address, data: Bytes) -> anyhow::Result<Option<Bytes>> {
        anyhow::ensure!(to == VAULT && data == depositInputsCall {}.abi_encode(), "only the deposit counter is read");
        Ok(self.counter.map(|counter| depositInputsCall::abi_encode_returns(&counter).into()))
    }

    async fn contract_code(&self, at: BlockRef, address: Address) -> anyhow::Result<Bytes> {
        let coded = address == COUNTER && at.number >= self.deployed;
        Ok(if coded { Bytes::from_static(&[0x60]) } else { Bytes::new() })
    }
}

/// A quorum of three providers over chains whose credit and withdrawal-finality tags name block 5, every contract
/// deployed.
fn quorum(served: Address, named: Option<Address>) -> Quorum<Provider> {
    providers(Provider { chain: FakeChain::default(), served, named, counter: None, deployed: 0 }, 5)
}

/// Three providers as `provider`, over chains whose credit tag names block 5 and withdrawal-finality tag `released`.
fn providers(provider: Provider, released: u64) -> Quorum<Provider> {
    let providers = (0..3)
        .map(|i| {
            let chain = FakeChain::default();
            {
                let mut state = chain.0.lock().unwrap();
                (state.head, state.final_block, state.withdrawal_block) = (5, Some(5), Some(released));
            }
            (format!("p{i}"), Provider { chain, ..provider.clone() })
        })
        .collect();
    Quorum::new(providers).unwrap()
}

#[tokio::test]
async fn an_input_proof_over_the_vault_that_names_it_gives_its_allowed_lag() {
    let lag = read_input_lag(&quorum(VAULT, Some(INPUT_PROOF)), VAULT, INPUT_PROOF).await.unwrap();
    assert_eq!(lag, Duration::from_secs(LAG));
}

#[tokio::test]
async fn an_input_proof_the_vault_does_not_name_among_its_dispute_contracts_is_refused() {
    for named in [None, Some(Address::repeat_byte(0x2f))] {
        let refused = read_input_lag(&quorum(VAULT, named), VAULT, INPUT_PROOF).await.unwrap_err();
        assert!(format!("{refused:#}").contains("does not name InputProof"), "{refused:#}");
    }
}

#[tokio::test]
async fn an_input_proof_over_another_vault_is_refused() {
    let other = Address::repeat_byte(0x7b);
    let refused = read_input_lag(&quorum(other, Some(INPUT_PROOF)), VAULT, INPUT_PROOF).await.unwrap_err();
    assert!(format!("{refused:#}").contains(&format!("serves vault {other}")), "{refused:#}");
}

#[tokio::test]
async fn an_input_proof_with_no_code_at_the_withdrawal_finality_tag_is_refused_whatever_the_credit_tag_holds() {
    let provider =
        Provider { chain: FakeChain::default(), served: VAULT, named: Some(INPUT_PROOF), counter: None, deployed: 4 };
    let refused = read_input_lag(&providers(provider.clone(), 3), VAULT, INPUT_PROOF).await.unwrap_err();
    assert!(format!("{refused:#}").contains("has no code at the withdrawal-finality tag's block 3"), "{refused:#}");
    let lag = read_input_lag(&providers(provider, 4), VAULT, INPUT_PROOF).await.unwrap();
    assert_eq!(lag, Duration::from_secs(LAG));
}

#[tokio::test]
async fn a_vault_counts_its_deposits_only_in_a_counter_with_code_at_the_withdrawal_finality_tag() {
    let read = |counter, released| async move {
        let provider = Provider { chain: FakeChain::default(), served: VAULT, named: None, counter, deployed: 4 };
        read_deposit_counter(&providers(provider, released), VAULT).await
    };
    assert_eq!(read(Some(COUNTER), 4).await.unwrap(), Some(COUNTER));
    assert_eq!(
        read(Some(COUNTER), 3).await.unwrap(),
        None,
        "no code at the counter there, though the credit tag's has"
    );
    assert_eq!(read(Some(Address::ZERO), 4).await.unwrap(), None, "no counter named");
    assert_eq!(read(None, 4).await.unwrap(), None, "a vault that keeps none reverts");
}
