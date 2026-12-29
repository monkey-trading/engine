//! The runner's speed against a fast runner's, which the switch's bar is scaled by. It follows `common::rerun`, the
//! scale the latency benchmarks use: the same variable, range and rounding. It measures a workload of its own, because
//! `common::rerun`'s runs on engine-core's whole test harness, and reaching that would make every change to the
//! harness run the daily rotation job.

use std::hint::black_box;
use std::sync::OnceLock;
use std::time::Instant;

use serde_json::{Value, json};

/// Set to `1` by CI's daily rotation job: only there is the bar scaled. Locally the 1 s budget applies as written.
const SCALE_ENV: &str = "ENGINE_BENCH_SCALE_TO_RUNNER";
/// What `reference_workload` takes on a fast runner, in microseconds, the best of its `REPS`: 9,995 us measured
/// beside `common::rerun`'s reference workload (46,607 us, which takes 56,000 us on the fast runner) on one machine,
/// so 9,995 x 56,000 / 46,607.
const REFERENCE_US: u128 = 12_000;
/// The scale's range in thousandths: never below 1, never above 2.5, so a runner slower than that still fails.
const MIN_PERMILLE: u128 = 1_000;
const MAX_PERMILLE: u128 = 2_500;
const ROWS: u64 = 4_000;
const PASSES: usize = 4;
const REPS: usize = 3;

/// The scale of a runner that took `measured_us` on the reference workload against `reference_us` on the fast
/// runner, in thousandths, held to the range.
fn scale_permille(measured_us: u128, reference_us: u128) -> u128 {
    (measured_us * 1_000 / reference_us.max(1)).clamp(MIN_PERMILLE, MAX_PERMILLE)
}

/// `bar_us` at a scale in thousandths, rounded up.
pub(super) fn scaled_with(bar_us: u128, permille: u128) -> u128 {
    (bar_us * permille).div_ceil(1_000)
}

/// This process's scale in thousandths: 1,000 unless `SCALE_ENV` is set, else the reference workload's time against
/// `REFERENCE_US`, measured once and printed.
pub(super) fn runner_permille() -> u128 {
    static SCALE: OnceLock<u128> = OnceLock::new();
    *SCALE.get_or_init(|| {
        if std::env::var_os(SCALE_ENV).is_none() {
            return MIN_PERMILLE;
        }
        let measured = reference_workload();
        let permille = scale_permille(measured, REFERENCE_US);
        println!("LATENCY runner reference_us={measured} fast_runner_us={REFERENCE_US} scale={permille}");
        permille
    })
}

/// The best time of `REPS` runs of the workload a switch is made of: encoding, decoding and reading log entries.
fn reference_workload() -> u128 {
    let rows: Vec<Value> = (0..ROWS)
        .map(|i| json!({"seq": i, "ts": i * 7, "cmd": {"account": format!("0x{i:040x}"), "qty": (i % 97).to_string()}}))
        .collect();
    let once = || {
        let started = Instant::now();
        let mut total = 0;
        for _ in 0..PASSES {
            for row in &rows {
                let text = serde_json::to_vec(row).expect("a row encodes");
                let back: Value = serde_json::from_slice(&text).expect("a row decodes");
                total += back["seq"].as_u64().expect("a seq") + text.len() as u64;
            }
        }
        black_box(total);
        started.elapsed().as_micros()
    };
    (0..REPS).map(|_| once()).min().expect("a rep")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scale_is_held_to_its_range_and_rounds_a_bar_up() {
        assert_eq!(scale_permille(10, 1_000), 1_000);
        assert_eq!(scale_permille(1_600, 1_000), 1_600);
        assert_eq!(scale_permille(9_000, 1_000), 2_500);
        assert_eq!(scaled_with(1_000_000, 1_600), 1_600_000);
        assert_eq!(scaled_with(1, 1_001), 2);
    }
}
