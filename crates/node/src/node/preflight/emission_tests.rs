//! Startup refuses a log whose emission schedule differs from the configured minter's, its period budget or its
//! start, and a minter that cannot be read, with a Critical alert for each.

use anyhow::anyhow;
use engine_core::emissions::{EmissionSchedule, Emissions, TokenUnits};

use crate::checkpoints::minter_schedule::MinterPredatesCap;
use crate::config::NodeConfig;
use crate::node::preflight::{check_minter, emission_preflight, held_schedule};
use crate::test_support::{ANVIL_CONFIG, capture_alerts, dev_config};

/// The schedule starting at `start_ms` with `budget` a period.
fn schedule(start_ms: i64, budget: u128) -> EmissionSchedule {
    EmissionSchedule { start_ms, period_budget: TokenUnits(budget) }
}

#[test]
fn startup_refuses_another_schedule_than_the_minters_and_an_unreadable_minter() {
    let (_guard, mut alerts) = capture_alerts();
    let minter = schedule(600_000, 7);
    let recorded = |schedule| Emissions { schedule, period: 3, entitled: TokenUnits(0), cancelled: TokenUnits(0) };
    // A log with no schedule yet, or the minter's, starts, and the API learns the minter's schedule.
    for emissions in [None, Some(recorded(schedule(600_000, 7)))] {
        assert_eq!(check_minter(Ok(minter), emissions.as_ref()).unwrap(), schedule(600_000, 7));
    }
    assert!(alerts.try_recv().is_err(), "a matching schedule raises nothing");

    let mismatches = [
        (schedule(600_000, 8), "8 differs from the minter's 7"),
        (schedule(599_999, 7), "start 599999 ms differs from the minter's 600000 ms"),
        (schedule(1_200_000, 7), "start 1200000 ms differs from the minter's 600000 ms"),
    ];
    for (logged, reason) in mismatches {
        let refused = check_minter(Ok(minter), Some(&recorded(logged))).unwrap_err();
        assert!(refused.to_string().contains(reason), "{refused:#}");
        let alert = alerts.try_recv().expect("a mismatch raises Critical");
        assert_eq!((alert["alert"].as_str(), alert["level"].as_str()), ("emission_schedule_mismatch", "ERROR"));
    }

    let unread = anyhow!("the providers disagree on minter_emissions_start");
    assert!(check_minter(Err(unread), None).is_err());
    let alert = alerts.try_recv().expect("an unreadable minter raises Critical");
    assert_eq!((alert["alert"].as_str(), alert["level"].as_str()), ("checkpoint_startup_failed", "ERROR"));
}

/// A member's start reads the minter while its replica records no emissions yet, and keeps the schedule: an
/// `InitEmissions` its catch-up or tail adds after that read is checked against it, with the same alert. `held_schedule`
/// takes no reader, so the check reads nothing.
#[test]
fn a_schedule_the_tail_adds_is_checked_against_the_one_read_before() {
    let (_guard, mut alerts) = capture_alerts();
    let held = check_minter(Ok(schedule(600_000, 7)), None).unwrap();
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
    // A start that read no minter, as without `[checkpoints]`, holds nothing to compare.
    assert_eq!(held_schedule(None, Some(&recorded(schedule(0, 1)))).unwrap(), None);
}

/// A minter deployed before the cap on released emissions has no start to compare: the start refuses it under its own
/// Critical, naming the minter and what to do.
#[test]
fn startup_names_a_minter_that_predates_the_released_emissions_cap() {
    let (_guard, mut alerts) = capture_alerts();
    let minter = evm_config().custody.evm.unwrap().minter;
    let refused = check_minter(Err(MinterPredatesCap(minter).into()), None).unwrap_err();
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
    let refused = emission_preflight(&mock, None).await.unwrap_err();
    assert!(refused.to_string().contains("not EVM"), "{refused:#}");
    let alert = alerts.try_recv().expect("no minter raises Critical");
    assert_eq!((alert["alert"].as_str(), alert["level"].as_str()), ("checkpoint_startup_failed", "ERROR"));
}

// ── Helpers ──

/// `config/anvil.toml`, whose EVM custody names a minter.
fn evm_config() -> NodeConfig {
    toml::from_str(&std::fs::read_to_string(ANVIL_CONFIG).unwrap()).unwrap()
}
