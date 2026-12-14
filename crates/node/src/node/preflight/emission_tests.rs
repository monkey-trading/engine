//! Startup refuses a log whose emission schedule differs from the configured minter's, its period budget or its
//! start, and a minter that cannot be read, with a Critical alert for each.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use alloy::primitives::Address;
use anyhow::anyhow;
use engine_core::emissions::{EmissionSchedule, Emissions, TokenUnits};
use engine_core::types::AccountId;

use crate::checkpoints::minter_schedule::MinterPredatesCap;
use crate::checkpoints::{CheckpointChain, Poster, VaultState, View};
use crate::config::NodeConfig;
use crate::log::{Checkpoint, CheckpointDomain};
use crate::node::preflight::{emission_preflight, held_schedule};
use crate::test_support::{ANVIL_CONFIG, capture_alerts, dev_config};

/// A chain on which `minter` was deployed with the schedule, or cannot be read, or, `outdated`, reverts
/// `emissionsStart()` as a minter deployed before it had one does; the preflight must ask for that minter's.
struct MinterChain {
    minter: Address,
    schedule: Option<EmissionSchedule>,
    outdated: bool,
    reads: Arc<AtomicUsize>,
}

impl CheckpointChain for MinterChain {
    async fn state(&self, _: View) -> anyhow::Result<VaultState> {
        unreachable!("the emission preflight reads only the minter")
    }

    async fn post(&self, _: &Checkpoint) -> anyhow::Result<()> {
        unreachable!("the emission preflight posts nothing")
    }

    async fn minter_schedule(&self, minter: Address) -> anyhow::Result<EmissionSchedule> {
        assert_eq!(minter, self.minter, "the preflight reads the configured minter");
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.outdated {
            return Err(MinterPredatesCap(minter).into());
        }
        self.schedule.ok_or_else(|| anyhow!("the minter has no MONKEY token"))
    }
}

/// The schedule starting at `start_ms` with `budget` a period.
fn schedule(start_ms: i64, budget: u128) -> EmissionSchedule {
    EmissionSchedule { start_ms, period_budget: TokenUnits(budget) }
}

#[tokio::test]
async fn startup_refuses_another_schedule_than_the_minters_and_an_unreadable_minter() {
    let (_guard, mut alerts) = capture_alerts();
    let cfg = evm_config();
    let minter = Some(schedule(600_000, 7));
    let recorded = |schedule| Emissions { schedule, period: 3, entitled: TokenUnits(0), cancelled: TokenUnits(0) };
    // A log with no schedule yet, or the minter's, starts, and the API learns the minter's schedule.
    for emissions in [None, Some(recorded(schedule(600_000, 7)))] {
        let read = emission_preflight(&cfg, &poster(&cfg, minter), emissions.as_ref()).await;
        assert_eq!(read.unwrap(), schedule(600_000, 7));
    }
    assert!(alerts.try_recv().is_err(), "a matching schedule raises nothing");

    let mismatches = [
        (schedule(600_000, 8), "8 differs from the minter's 7"),
        (schedule(599_999, 7), "start 599999 ms differs from the minter's 600000 ms"),
        (schedule(1_200_000, 7), "start 1200000 ms differs from the minter's 600000 ms"),
    ];
    for (logged, reason) in mismatches {
        let refused = emission_preflight(&cfg, &poster(&cfg, minter), Some(&recorded(logged))).await.unwrap_err();
        assert!(refused.to_string().contains(reason), "{refused:#}");
        let alert = alerts.try_recv().expect("a mismatch raises Critical");
        assert_eq!((alert["alert"].as_str(), alert["level"].as_str()), ("emission_schedule_mismatch", "ERROR"));
    }

    assert!(emission_preflight(&cfg, &poster(&cfg, None), None).await.is_err());
    let alert = alerts.try_recv().expect("an unreadable minter raises Critical");
    assert_eq!((alert["alert"].as_str(), alert["level"].as_str()), ("checkpoint_startup_failed", "ERROR"));
}

/// A member's start reads the minter while its replica records no emissions yet, and keeps the schedule: an
/// `InitEmissions` its catch-up or tail adds after that read is checked against it, with no other read and the same
/// alert.
#[tokio::test]
async fn a_schedule_the_tail_adds_is_checked_against_the_one_read_before() {
    let (_guard, mut alerts) = capture_alerts();
    let cfg = evm_config();
    let poster = poster(&cfg, Some(schedule(600_000, 7)));
    let held = emission_preflight(&cfg, &poster, None).await.unwrap();
    assert_eq!(poster.chain.reads.load(Ordering::SeqCst), 1);
    let recorded = |schedule| Emissions { schedule, period: 0, entitled: TokenUnits(0), cancelled: TokenUnits(0) };

    assert_eq!(held_schedule(Some(held), None).unwrap(), Some(held));
    assert_eq!(held_schedule(Some(held), Some(&recorded(schedule(600_000, 7)))).unwrap(), Some(held));
    assert!(alerts.try_recv().is_err(), "the minter's schedule raises nothing");
    for (logged, reason) in [
        (schedule(600_001, 7), "start 600001 ms differs from the minter's 600000 ms"),
        (schedule(600_000, 6), "6 differs from the minter's 7"),
    ] {
        let refused = held_schedule(Some(held), Some(&recorded(logged))).unwrap_err();
        assert!(refused.to_string().contains(reason), "{refused:#}");
        let alert = alerts.try_recv().expect("a mismatch raises Critical");
        assert_eq!((alert["alert"].as_str(), alert["level"].as_str()), ("emission_schedule_mismatch", "ERROR"));
    }
    assert_eq!(poster.chain.reads.load(Ordering::SeqCst), 1, "the check of the final log read the minter again");
    // A start that read no minter, as without `[checkpoints]`, holds nothing to compare.
    assert_eq!(held_schedule(None, Some(&recorded(schedule(0, 1)))).unwrap(), None);
}

/// A minter deployed before the cap on released emissions has no start to compare: the start refuses it under its own
/// Critical, naming the minter and what to do.
#[tokio::test]
async fn startup_names_a_minter_that_predates_the_released_emissions_cap() {
    let (_guard, mut alerts) = capture_alerts();
    let cfg = evm_config();
    let mut outdated = poster(&cfg, Some(schedule(600_000, 7)));
    outdated.chain.outdated = true;
    let refused = emission_preflight(&cfg, &outdated, None).await.unwrap_err();
    let minter = cfg.custody.evm.as_ref().unwrap().minter;
    assert_eq!(refused.downcast_ref::<MinterPredatesCap>(), Some(&MinterPredatesCap(minter)));
    let text = refused.to_string();
    assert!(text.contains(&minter.to_string()) && text.contains("must be replaced"), "{text}");
    let alert = alerts.try_recv().expect("an outdated minter raises Critical");
    assert_eq!((alert["alert"].as_str(), alert["level"].as_str()), ("minter_outdated", "ERROR"));
    assert!(alerts.try_recv().is_err(), "one alert, not also `checkpoint_startup_failed`");
}

#[tokio::test]
async fn startup_refuses_checkpoints_without_a_minter_to_read() {
    let (_guard, mut alerts) = capture_alerts();
    let mock = dev_config();
    assert!(mock.custody.evm.is_none());
    let refused = emission_preflight(&mock, &poster(&evm_config(), Some(schedule(0, 7))), None).await.unwrap_err();
    assert!(refused.to_string().contains("not EVM"), "{refused:#}");
    let alert = alerts.try_recv().expect("no minter raises Critical");
    assert_eq!((alert["alert"].as_str(), alert["level"].as_str()), ("checkpoint_startup_failed", "ERROR"));
}

// ── Helpers ──

/// `config/anvil.toml`, whose EVM custody names a minter.
fn evm_config() -> NodeConfig {
    toml::from_str(&std::fs::read_to_string(ANVIL_CONFIG).unwrap()).unwrap()
}

/// A checkpoint worker over a chain on which `cfg`'s minter was deployed with `schedule`, or cannot be read.
fn poster(cfg: &NodeConfig, schedule: Option<EmissionSchedule>) -> Poster<MinterChain> {
    let minter = cfg.custody.evm.as_ref().unwrap().minter;
    Poster {
        chain: MinterChain { minter, schedule, outdated: false, reads: Arc::default() },
        registry: None,
        domain: CheckpointDomain { chain_id: 31337, vault: AccountId([0; 20]) },
        signer: AccountId([1; 20]),
        retry: Duration::from_millis(1),
        pending_deposits_critical_after: Duration::from_secs(1),
        post_withheld: Default::default(),
        episodes: Default::default(),
        relayer_gas: None,
    }
}
