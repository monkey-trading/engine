//! The emission schedule `MonkeyMinter` was deployed with against the engine's. The minter derives MONKEY's cap
//! from its period budget and mints no more than its schedule has released, and the operator signs the engine's
//! schedule separately: another budget would strand entitlements past the cap, and another start would have the
//! minter release more than the engine allocates, or later. Neither can change once set. The engine cannot read the
//! chain, so the node compares them: before it sequences an initialisation, and when it opens a log that records
//! one, a carried genesis's included.

use std::fmt;

use alloy::primitives::{Address, U256};
use anyhow::{Context, ensure};
use engine_core::emissions::{EmissionSchedule, Emissions, MAX_PERIOD_BUDGET, PERIODS_PER_HALVING, TokenUnits};
use engine_core::types::{MAX_STAMP_MS, Millis};

/// A minter that answers `monkey()` but reverts `emissionsStart()`: one deployed before the minter refused mints past
/// the emissions released, so no log of this release can be paired with it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MinterPredatesCap(pub(crate) Address);

impl fmt::Display for MinterPredatesCap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the minter {} has no emissionsStart(): it predates the cap on released emissions, and must be replaced, \
             with every contract that takes its token, before this release runs",
            self.0
        )
    }
}

impl std::error::Error for MinterPredatesCap {}

/// The period budget a MONKEY cap was derived from: the cap divided by `2 · PERIODS_PER_HALVING`.
/// Error cases:
/// - a cap that is not `2 · PERIODS_PER_HALVING` times a budget from 1 to `MAX_PERIOD_BUDGET`
pub(crate) fn budget_from_cap(cap: U256) -> anyhow::Result<TokenUnits> {
    let per_budget = U256::from(2 * PERIODS_PER_HALVING);
    ensure!(cap % per_budget == U256::ZERO, "MONKEY cap {cap} is not a whole number of period budgets");
    let budget: u128 = (cap / per_budget).try_into().context("MONKEY cap is past every period budget")?;
    ensure!((1..=MAX_PERIOD_BUDGET).contains(&budget), "MONKEY cap {cap} gives period budget {budget}, out of range");
    Ok(TokenUnits(budget))
}

/// The start in milliseconds that the minter's `emissionsStart()`, in seconds, names.
/// Error cases:
/// - a start past the latest stamp the engine accepts
pub(crate) fn start_from_seconds(seconds: U256) -> anyhow::Result<Millis> {
    let seconds = Millis::try_from(seconds).ok().filter(|seconds| *seconds <= MAX_STAMP_MS / 1000);
    seconds.map(|seconds| seconds * 1000).context("the minter's emissions start is past the latest stamp")
}

/// Refuses an emission schedule other than the minter's.
/// Error cases:
/// - `schedule`'s period budget or start differs from `minter`'s
pub(crate) fn check_schedule(minter: EmissionSchedule, schedule: EmissionSchedule) -> Result<(), String> {
    if schedule.period_budget != minter.period_budget {
        return Err(format!(
            "period budget {} differs from the minter's {}, which sets MONKEY's cap",
            schedule.period_budget, minter.period_budget
        ));
    }
    if schedule.start_ms != minter.start_ms {
        return Err(format!(
            "emissions start {} ms differs from the minter's {} ms, from which it releases MONKEY",
            schedule.start_ms, minter.start_ms
        ));
    }
    Ok(())
}

/// Refuses a log whose recorded emission schedule is not the minter's.
/// Error cases:
/// - the log records emissions with another period budget or start than `minter`
pub(crate) fn check_recorded(minter: EmissionSchedule, emissions: Option<&Emissions>) -> anyhow::Result<()> {
    match emissions {
        Some(emissions) => check_schedule(minter, emissions.schedule).map_err(anyhow::Error::msg),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cap_gives_back_the_budget_it_was_derived_from() {
        for budget in [1, 1_000_000_000_000_000_000, MAX_PERIOD_BUDGET] {
            let cap = U256::from(2 * PERIODS_PER_HALVING) * U256::from(budget);
            assert_eq!(budget_from_cap(cap).unwrap(), TokenUnits(budget));
        }
        let cap = |budget: u128| U256::from(2 * PERIODS_PER_HALVING) * U256::from(budget);
        for bad in [U256::ZERO, cap(5) + U256::from(1), cap(MAX_PERIOD_BUDGET + 1), U256::MAX] {
            assert!(budget_from_cap(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_minters_start_in_seconds_is_the_engines_in_milliseconds() {
        assert_eq!(start_from_seconds(U256::ZERO).unwrap(), 0);
        assert_eq!(start_from_seconds(U256::from(1_798_761_600)).unwrap(), 1_798_761_600_000);
        let last = U256::from(MAX_STAMP_MS / 1000);
        assert_eq!(start_from_seconds(last).unwrap(), MAX_STAMP_MS / 1000 * 1000);
        for bad in [last + U256::from(1), U256::from(u64::MAX), U256::MAX] {
            assert!(start_from_seconds(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_the_minters_budget_and_start_pass() {
        let schedule = |start_ms, budget| EmissionSchedule { start_ms, period_budget: TokenUnits(budget) };
        let minter = schedule(1_000, 7);
        assert_eq!(check_schedule(minter, schedule(1_000, 7)), Ok(()));
        let refused = check_schedule(minter, schedule(1_000, 70)).unwrap_err();
        assert!(refused.contains("70 differs from the minter's 7"), "{refused}");
        for start_ms in [0, 999, 1_001, 2_000] {
            let refused = check_schedule(minter, schedule(start_ms, 7)).unwrap_err();
            assert!(refused.contains(&format!("start {start_ms} ms differs from the minter's 1000 ms")), "{refused}");
        }

        let emissions = |start_ms, budget| Emissions {
            schedule: schedule(start_ms, budget),
            period: 0,
            entitled: TokenUnits(0),
            cancelled: TokenUnits(0),
        };
        assert!(check_recorded(minter, None).is_ok());
        assert!(check_recorded(minter, Some(&emissions(1_000, 7))).is_ok());
        assert!(check_recorded(minter, Some(&emissions(1_000, 8))).is_err());
        assert!(check_recorded(minter, Some(&emissions(1_001, 7))).is_err());
    }
}
