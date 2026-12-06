//! Binary options' launch parameters for the tests and the reference log: the calibration study's proposal for BTC-USD
//! and ETH-USD at the harness's market ids.

use engine_core::binary::BinaryParams;

/// The proposal's parameters (`research/options-calibration/results/binary_proposal.toml`).
pub fn params() -> BinaryParams {
    serde_json::from_str(include_str!("../fixtures/binary_params.json")).expect("the fixture is the proposal's")
}
