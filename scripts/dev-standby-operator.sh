#!/usr/bin/env bash
# Runs the standby operator scenario against an isolated Anvil chain.
#
# A runs as the operator in effect, with rotation on and payouts paused. B follows A's real stream into a copy.
# Then A fails, and the liveness rule promotes B. The timelock installs only B's registered enclave, and B
# resumes at A's last checkpoint that the vault accepted. The paused authorization is reissued under B's signer
# epoch and pays once, and the log replays across the change of signer. A second promotion, with no qualifying
# standby, reverts.
#
# It needs Anvil, Forge, Python 3, Cargo and installed Soldeer dependencies. It uses no external RPC and no
# keys.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  sequencer::withdrawal_scenario::dev_scenario_a_standby_takes_over_from_a_failed_operator \
  -- --ignored --exact
