//! The minter's emission schedule read through the custody quorum: its token's cap and its emissions start at the
//! final block, from providers serving the configured chain and token, a provider that answers otherwise outvoted, and
//! a minter the providers agree reverts its start refused by name.

use std::sync::{Arc, Mutex};

use alloy::primitives::{Address, Bytes, U256};
use alloy::sol_types::SolCall;
use engine_core::emissions::{EmissionSchedule, PERIODS_PER_HALVING, TokenUnits};

use crate::checkpoints::minter_schedule::MinterPredatesCap;
use crate::custody::chain::BlockLink;
use crate::custody::evm::{BlockRef, Finality, StakingEvent, VaultDeposit, VaultIdentity, VaultReader};
use crate::custody::minter::{capCall, emissionsStartCall, monkeyCall, read_on};
use crate::custody::quorum::Quorum;
use crate::custody::tests::fakes::{CHAIN_ID, FakeChain, USDC_TOKEN};

const MINTER: Address = Address::repeat_byte(0x3e);
const MONKEY: Address = Address::repeat_byte(0x4d);
/// The final block's number, below the head the fake chains report.
const FINAL_BLOCK: u64 = 5;
/// The minter's emissions start, in seconds.
const START: u64 = 1_798_761_600;
const BUDGET: u128 = 1_000_000_000_000_000_000;
const CONFIGURED: (u64, Address) = (CHAIN_ID, USDC_TOKEN);

/// What one provider answers for the minter: its emissions start in seconds, or a revert when `None`, and its token's
/// cap.
#[derive(Clone, Copy)]
struct Answers {
    start: Option<u64>,
    cap: U256,
}

/// A provider over a fake chain whose minter and token give `answers`; it records the block each call runs at.
#[derive(Clone)]
struct Provider {
    chain: FakeChain,
    answers: Answers,
    called_at: Arc<Mutex<Vec<BlockRef>>>,
}

impl VaultReader for Provider {
    async fn identity(&self) -> anyhow::Result<VaultIdentity> {
        self.chain.identity().await
    }

    async fn finality(&self) -> anyhow::Result<Finality> {
        self.chain.finality().await
    }

    async fn headers(&self, from: u64, to: u64) -> anyhow::Result<Vec<BlockLink>> {
        self.chain.headers(from, to).await
    }

    async fn deposits(&self, _: u64, _: u64) -> anyhow::Result<Vec<VaultDeposit>> {
        unreachable!("the minter's read reads no deposits")
    }

    async fn deposit_count(&self, _: BlockRef) -> anyhow::Result<u64> {
        unreachable!("the minter's read reads no deposit count")
    }

    async fn staking_events(&self, _: u64, _: BlockRef) -> anyhow::Result<Vec<StakingEvent>> {
        unreachable!("the minter's read reads no events")
    }

    async fn contract_call(&self, at: BlockRef, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        self.called_at.lock().unwrap().push(at);
        match (to, &data[..4]) {
            (MINTER, selector) if selector == monkeyCall::SELECTOR => {
                Ok(monkeyCall::abi_encode_returns(&MONKEY).into())
            }
            (MONKEY, selector) if selector == capCall::SELECTOR => {
                Ok(capCall::abi_encode_returns(&self.answers.cap).into())
            }
            _ => panic!("only the minter's token and the token's cap are called plainly"),
        }
    }

    async fn contract_call_or_revert(&self, at: BlockRef, to: Address, data: Bytes) -> anyhow::Result<Option<Bytes>> {
        self.called_at.lock().unwrap().push(at);
        assert_eq!((to, &data[..4]), (MINTER, &emissionsStartCall::SELECTOR[..]), "only the start may revert");
        Ok(self.answers.start.map(|start| emissionsStartCall::abi_encode_returns(&U256::from(start)).into()))
    }
}

#[tokio::test]
async fn the_minters_schedule_is_read_at_the_final_block() {
    let (quorum, called_at) = quorum([honest(); 3], None);
    let schedule = read_on(&quorum, MINTER, CONFIGURED).await.unwrap();
    assert_eq!(schedule, EmissionSchedule { start_ms: START as i64 * 1000, period_budget: TokenUnits(BUDGET) });
    // Every call ran at the final block, by number and hash, though the head is past it.
    let finality = quorum.finality().await.unwrap();
    let tagged = finality.tagged.expect("a final block");
    assert!(finality.head > tagged.number && tagged.number == FINAL_BLOCK, "{finality:?}");
    let calls = called_at.lock().unwrap().clone();
    assert_eq!(calls.len(), 9, "three calls on each of three providers");
    assert!(calls.iter().all(|at| *at == tagged), "{calls:?} against {tagged:?}");
}

/// The issue's case: one endpoint answering another start or cap than the minter's cannot pass its schedule off as the
/// minter's, nor can one answering a revert make the minter look outdated.
#[tokio::test]
async fn one_provider_answering_another_start_or_cap_or_a_revert_is_outvoted() {
    let deployed = EmissionSchedule { start_ms: START as i64 * 1000, period_budget: TokenUnits(BUDGET) };
    for lying in [
        Answers { start: Some(START + 86_400), ..honest() },
        Answers { cap: cap(BUDGET / 2), ..honest() },
        Answers { start: None, ..honest() },
    ] {
        let schedule = read_on(&quorum([lying, honest(), honest()], None).0, MINTER, CONFIGURED).await.unwrap();
        assert_eq!(schedule, deployed);
    }
}

#[tokio::test]
async fn providers_that_agree_on_no_start_or_cap_are_refused() {
    let early = Answers { start: Some(START - 1), ..honest() };
    let late = Answers { start: Some(START + 1), ..honest() };
    let error = read_on(&quorum([early, honest(), late], None).0, MINTER, CONFIGURED).await.unwrap_err();
    assert!(format!("{error:#}").contains("reading the minter's emissions start"), "{error:#}");

    let low = Answers { cap: cap(BUDGET - 1), ..honest() };
    let high = Answers { cap: cap(BUDGET + 1), ..honest() };
    let error = read_on(&quorum([low, honest(), high], None).0, MINTER, CONFIGURED).await.unwrap_err();
    assert!(format!("{error:#}").contains("reading MONKEY's cap"), "{error:#}");
}

#[tokio::test]
async fn a_minter_the_providers_agree_reverts_its_start_is_refused_by_name() {
    let outdated = Answers { start: None, ..honest() };
    for answers in [[outdated; 3], [outdated, outdated, honest()]] {
        let error = read_on(&quorum(answers, None).0, MINTER, CONFIGURED).await.unwrap_err();
        assert_eq!(error.downcast_ref::<MinterPredatesCap>(), Some(&MinterPredatesCap(MINTER)), "{error:#}");
    }
}

#[tokio::test]
async fn providers_of_another_chain_or_token_are_refused_before_any_call() {
    let elsewhere = VaultIdentity { chain_id: CHAIN_ID + 1, token: Some(USDC_TOKEN) };
    let other_token = VaultIdentity { chain_id: CHAIN_ID, token: Some(Address::repeat_byte(1)) };
    for identity in [elsewhere, other_token] {
        let (quorum, called_at) = quorum([honest(); 3], Some(identity));
        let error = read_on(&quorum, MINTER, CONFIGURED).await.unwrap_err();
        assert!(format!("{error:#}").contains("not the configured chain"), "{error:#}");
        assert!(called_at.lock().unwrap().is_empty(), "no call ran");
    }
}

#[tokio::test]
async fn a_cap_that_gives_no_period_budget_is_refused() {
    let uneven = Answers { cap: cap(BUDGET) + U256::from(1), ..honest() };
    let error = read_on(&quorum([uneven; 3], None).0, MINTER, CONFIGURED).await.unwrap_err();
    assert!(format!("{error:#}").contains("not a whole number of period budgets"), "{error:#}");
}

// ── Helpers ──

/// The deployed minter's answers.
fn honest() -> Answers {
    Answers { start: Some(START), cap: cap(BUDGET) }
}

/// The cap a minter deployed with a period budget of `budget` gives its token.
fn cap(budget: u128) -> U256 {
    U256::from(2 * PERIODS_PER_HALVING) * U256::from(budget)
}

/// A quorum of three providers over fake chains final at `FINAL_BLOCK`, whose heads are past it, the `i`th giving
/// `answers[i]` and naming `identity`, the configured chain and token when `None`, and the blocks their calls ran at.
fn quorum(answers: [Answers; 3], identity: Option<VaultIdentity>) -> (Quorum<Provider>, Arc<Mutex<Vec<BlockRef>>>) {
    let called_at = Arc::new(Mutex::new(Vec::new()));
    let providers = answers
        .into_iter()
        .enumerate()
        .map(|(i, answers)| {
            let chain = FakeChain::default();
            {
                let mut state = chain.0.lock().unwrap();
                state.head = FINAL_BLOCK + 4;
                state.final_block = Some(FINAL_BLOCK);
                state.identity = identity;
            }
            (format!("p{i}"), Provider { chain, answers, called_at: called_at.clone() })
        })
        .collect();
    (Quorum::new(providers).unwrap(), called_at)
}
