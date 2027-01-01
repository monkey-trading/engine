#!/usr/bin/env bash
# Runs the committed custody indexes dev scenario, in two legs with isolated temporary state.
#
#   1. The first leg runs on a dev node on deterministic time. In protocol version `V118`, 5,000 deposits sit above the
#      finalised frontier. The node restarts onto the latest version. That version's activation builds the custody
#      indexes over the deposits, one receipt in each unit. The leg then checks these outcomes:
#      - A credit, a reversal and a replacement each read only their own receipts, according to the read tracker's
#        record.
#      - A frontier advance and a reorganisation apply.
#      - `engine replay --micro-steps` replays every command, including the activation's units, and reaches the
#        logged events, digest and roots.
#      - `engine replay --micro-steps --witness` proves every unit after the activation from its witness.
#      - A restart and a whole replay reach the same root.
#   2. The second leg runs on Anvil. A node whose config sets the operator's ML-DSA-65 key runs on `V118`. It takes the
#      house's deposits and a trader's deposits, and then restarts onto the latest version. That version's activation
#      builds the indexes over the deposits. The node then takes a trade. The node's API serves an exit proof, whose
#      exit terms come from the committed indexes. The leg checks that this proof verifies against the vault's
#      `previewClaim`, as a wallet checks it, and that it is the proof that the public log gives.
#
# Needs Cargo, Forge, Anvil and pinned Soldeer dependencies. It uses no external server or real funds.
#
# The script prints `PASS: the indexes build one receipt a unit, and custody commands read only their own receipts`
# and `PASS: the API's exit proof from the committed custody indexes verifies against the vault's previewClaim`.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
export CARGO_INCREMENTAL=0
if [[ -z "${SCENARIO_LOG_DIR:-}" ]]; then
  SCENARIO_LOG_DIR="$(mktemp -d "${TMPDIR:-/tmp}/engine-custody-indexes.XXXXXX")"
fi
export SCENARIO_LOG_DIR
mkdir -p "$SCENARIO_LOG_DIR"
echo "Custody indexes scenario artifacts: $SCENARIO_LOG_DIR"

echo "==> leg 1: the activation over 5,000 receipts, and custody commands reading their own receipts"
test=api::access_tests::custody_indexes::dev_scenario_custody_commands_read_only_their_own_receipts
if ! cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib "$test" -- --exact --nocapture \
  >"$SCENARIO_LOG_DIR/indexes.log" 2>&1; then
  tail -n 60 "$SCENARIO_LOG_DIR/indexes.log" >&2
  exit 1
fi
grep -E '^==>|^    |PASS:' "$SCENARIO_LOG_DIR/indexes.log"
# The test must report that it ran, because a renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' "$SCENARIO_LOG_DIR/indexes.log" || {
  echo "the custody indexes test did not run" >&2
  exit 1
}

echo "==> leg 2: on Anvil, the API's exit proof verifies against the vault's previewClaim"
if ! (cd "$root/contracts" && forge build) >"$SCENARIO_LOG_DIR/forge.log" 2>&1; then
  tail -n 30 "$SCENARIO_LOG_DIR/forge.log" >&2
  exit 1
fi
exit_test=sequencer::withdrawal_scenario::dev_scenario_custody_indexes_exit_proof
if ! cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib "$exit_test" -- \
  --ignored --exact --nocapture --test-threads=1 >"$SCENARIO_LOG_DIR/exit.log" 2>&1; then
  grep -n -m 1 -A 16 -E 'panicked at|Error:|error:' "$SCENARIO_LOG_DIR/exit.log" >&2 || true
  for child in "$SCENARIO_LOG_DIR"/*/node.log; do
    [[ -f "$child" ]] || continue
    echo "--- last lines of $child" >&2
    tail -n 30 "$child" | cut -c 1-400 >&2
  done
  tail -n 45 "$SCENARIO_LOG_DIR/exit.log" >&2
  exit 1
fi
grep -q '^test result: ok. 1 passed' "$SCENARIO_LOG_DIR/exit.log" || {
  echo "the exit test did not run" >&2
  exit 1
}
grep -E 'PASS:|^test result:' "$SCENARIO_LOG_DIR/exit.log"
