//! Startup refuses a log whose emission schedule differs from the configured minter's, its period budget or its
//! start, and a minter that cannot be read, with a Critical alert for each.

use std::time::Duration;

use alloy::primitives::Address;
use anyhow::anyhow;
use engine_core::emissions::{EmissionSchedule, Emissions, TokenUnits};
use engine_core::types::AccountId;

use crate::checkpoints::{CheckpointChain, Poster, VaultState, View};
use crate::config::NodeConfig;
use crate::log::{Checkpoint, CheckpointDomain};
use crate::node::preflight::emission_preflight;
use crate::test_support::{ANVIL_CONFIG, capture_alerts, dev_config};

/// A chain on which `minter` was deployed with the schedule, or cannot be read; the preflight must ask for that
/// minter's.
struct MinterChain {
    minter: Address,
    schedule: Option<EmissionSchedule>,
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
        chain: MinterChain { minter, schedule },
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
