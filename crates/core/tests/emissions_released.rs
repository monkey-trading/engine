//! The emissions `MonkeyMinter` lets mint by a block's time (`contracts/test/MonkeyMinterReleased.t.sol`):
//! `fixtures/emissions_released.json` must be exactly what the engine has finalised, allocated or
//! cancelled, by a command at each of its times, for each of its schedules, beside the schedule
//! constants the minter mirrors.

mod common;

use common::Harness;
use common::emissions::{funded, round_trip};
use engine_core::access::AccessPolicy;
use engine_core::command::{AdminCommand, Command};
use engine_core::emissions::{EmissionSchedule, MAX_PERIOD_BUDGET, PERIOD_MS, PERIODS_PER_HALVING, TokenUnits};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::MAX_STAMP_MS;
use serde_json::{Value, json};

const FIXTURE: &str = include_str!("fixtures/emissions_released.json");

/// The latest whole second the engine stamps.
const LAST_SECOND: i64 = MAX_STAMP_MS / 1_000;

/// `n` halvings of ten-minute periods, in seconds.
fn eras(n: i64) -> i64 {
    n * PERIODS_PER_HALVING as i64 * (PERIOD_MS / 1_000)
}

/// A log at the latest protocol, as `Harness::emitting_at` builds it, whose emission schedule starts at
/// `start` seconds with `budget` a period.
fn emitting_from(start: i64, budget: u128) -> Harness {
    let mut h = common::close_spread::harness();
    h.admin(AdminCommand::SetAccessPolicy(AccessPolicy {
        source: common::close_spread::source_key(),
        max_age_ms: 10 * common::session_keys::HOUR_MS,
    }));
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST });
    let schedule = EmissionSchedule { start_ms: start * 1_000, period_budget: TokenUnits(budget) };
    h.operator_admin(AdminCommand::InitEmissions(schedule));
    h
}

/// What the engine has finalised by a command at each of `times`, in seconds, in order: every period
/// budget it allocated or cancelled. Each also equals the schedule's budgets of the periods ended by then.
fn released(h: &mut Harness, times: &[i64]) -> Value {
    let schedule = h.engine.emissions().expect("emissions are initialised").schedule;
    let readings: Vec<Value> = times
        .iter()
        .map(|&at| {
            h.advance_to(at * 1_000);
            h.cmd(Command::Tick);
            let emissions = h.engine.emissions().unwrap();
            let finalised = emissions.entitled.0 + emissions.cancelled.0;
            let ended = schedule.period_at(at * 1_000).unwrap_or(0);
            assert_eq!(finalised, schedule.budgets(0, ended), "at {at}");
            json!({ "at": at, "released": TokenUnits(finalised) })
        })
        .collect();
    json!({
        "start": schedule.start_ms / 1_000,
        "period_budget": schedule.period_budget,
        "released": readings,
    })
}

#[test]
fn the_minters_released_vectors_are_what_the_engine_finalises() {
    // The deployment's schedule (`ops/runbooks/production-deployment.toml`): each boundary around the
    // first period and the first halving, a year in, and the last budget, of one base unit, in era 76.
    let start = 1_798_761_600;
    let deployment = released(
        &mut emitting_from(start, 100_000 * 10u128.pow(18)),
        &[
            start - 1,
            start,
            start + 599,
            start + 600,
            start + 601,
            start + 86_400,
            start + eras(1) - 1,
            start + eras(1),
            start + eras(1) + 600,
            start + eras(2) + 1_234_567,
            start + eras(76) + 599,
            start + eras(76) + 600,
            start + eras(77),
            LAST_SECOND,
        ],
    );

    // A log that allocates its first period to a loss, so part of what it finalised is entitled.
    let mut h = Harness::emitting(1_000_003);
    let [a] = funded(&mut h);
    round_trip(&mut h, &[(a, "1")], "100000", "99900");
    let start = h.engine.emissions().unwrap().schedule.start_ms / 1_000;
    let allocating = released(&mut h, &[start + 600, start + eras(1) + 599, start + eras(3) + 4_200, start + eras(20)]);
    assert_eq!(h.engine.entitlement(a), TokenUnits(1_000_003), "period 0's budget is the loss's");

    // A budget that halves to zero after two eras, from an odd second.
    let start = 1_792_504_807;
    let rounding = released(
        &mut emitting_from(start, 3),
        &[start + 599, start + 600, start + eras(1) - 1, start + eras(1) + 600, start + eras(2), start + eras(2) + 600],
    );

    // The largest budget, whose sums reach the top of 128 bits, to its last nonzero era.
    let start = 1_800_000_000;
    let largest = released(
        &mut emitting_from(start, MAX_PERIOD_BUDGET),
        &[start + 600, start + eras(1) + 600, start + eras(112) + 600, start + eras(113), LAST_SECOND],
    );

    let computed = json!({
        "period_seconds": PERIOD_MS / 1_000,
        "periods_per_halving": PERIODS_PER_HALVING,
        "max_period_budget": TokenUnits(MAX_PERIOD_BUDGET),
        "last_second": LAST_SECOND,
        "schedules": [deployment, allocating, rounding, largest],
    });
    let pretty = serde_json::to_string_pretty(&computed).unwrap();
    assert_eq!(serde_json::from_str::<Value>(FIXTURE).unwrap(), computed, "expected:\n{pretty}");
}
