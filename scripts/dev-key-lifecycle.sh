#!/usr/bin/env bash
# Runs the enclave key lifecycle on Anvil under the mock TEE and its stand-in for sealing. The vault's
# signer pair is the enclave's address together with the id of its ML-DSA-65 key. The scenario runs
# these steps:
#   - A first boot is rejected until the timelock makes its release current. The node then waits for
#     the timelock to set the vault's signer pair to its new address and ML-DSA-65 key id.
#   - A restart keeps the keys while a withdrawal is outstanding.
#   - A start without the sealed file is rejected.
#   - An edited config neither opens nor seals keys.
#   - An upgrade takes no keys until the timelock makes it the current release. It then takes no keys
#     until the operator admits the standby key that its enclave sealed. The upgrade then takes the keys,
#     and the old release exits.
#   - The old release's sealed copy of the keys is deleted, and a start of the old release is rejected.
#   - The timelock makes the old release current again, in a new release generation. No keys are sealed
#     for the old release in that generation, so its start is rejected. Once the operator admits its
#     standby key, the old release takes the keys afresh from the running upgrade, which exits.
#   - A second copy of the release runs beside the first. The vault accepts one copy's checkpoint, and
#     the other copy stops on the checkpoint conflict.
# The restart, the upgrade, the release made current again and the second copy each attest the same
# address and ML-DSA-65 key as the first boot.
# Needs Cargo, Forge, Anvil and pinned Soldeer dependencies. Uses no external server or real funds.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
export CARGO_INCREMENTAL=0
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
if [[ -z "${SCENARIO_LOG_DIR:-}" ]]; then
  SCENARIO_LOG_DIR="$(mktemp -d "${TMPDIR:-/tmp}/engine-key-lifecycle.XXXXXX")"
fi
export SCENARIO_LOG_DIR
mkdir -p "$SCENARIO_LOG_DIR"
echo "Key lifecycle scenario artifacts: $SCENARIO_LOG_DIR"

if ! (cd "$root/contracts" && forge build) >"$SCENARIO_LOG_DIR/forge.log" 2>&1; then
  tail -n 30 "$SCENARIO_LOG_DIR/forge.log" >&2
  exit 1
fi
if ! cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  sequencer::withdrawal_scenario::dev_scenario_key_lifecycle -- \
  --ignored --exact --nocapture --test-threads=1 >"$SCENARIO_LOG_DIR/scenario.log" 2>&1; then
  grep -n -m 1 -A 16 -E 'panicked at|Error:|error:' "$SCENARIO_LOG_DIR/scenario.log" >&2 || true
  # A node child's own failure is only in its log, which a CI runner discards.
  for child in "$SCENARIO_LOG_DIR"/key-lifecycle/*/node-*.log; do
    [[ -f "$child" ]] || continue
    echo "--- $child" >&2
    grep -n -m 5 -E ' ERROR |^Error:|panicked at' "$child" >&2 || true
    echo "--- last lines of $child" >&2
    tail -n 20 "$child" | cut -c 1-400 >&2
  done
  tail -n 45 "$SCENARIO_LOG_DIR/scenario.log" >&2
  exit 1
fi
grep -E 'PASS:|^test result:' "$SCENARIO_LOG_DIR/scenario.log"
