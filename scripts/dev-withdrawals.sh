#!/usr/bin/env bash
# Runs the actual local TLS API/stream, EVM custody quorum, checkpoint poster and Vault withdrawal
# scenario, including SIGKILL before approval logging and after durable authorization delivery, the
# checkpoint store's stamp bound and stored fields, on a vault with a 60 s challenge window and a cap of
# a tenth of its USDC a withdrawal refused inside its checkpoint's window and paid after it and one past
# the cap refused until its checkpoint is no longer young and then paid, the payouts read naming both
# times, a checkpoint of the node's own the vault refuses for good superseded by the next over its
# parent, and the guardian's pause and signer retirement through to the timelock's new epoch.
# The vault pays a claim only when both signature halves verify. The scenario checks that the vault
# rejects each of these claims:
#   - a claim with an altered ECDSA half;
#   - a claim with an altered ML-DSA half;
#   - a claim with no ML-DSA half;
#   - a claim with a checkpoint's ML-DSA half in place of its own.
# After the crash that follows an authorization's durable delivery, the restarted node's stream
# delivers both of the trader's unpaid authorizations again.
# The one delivered just before the crash keeps its `nonce` and its `approved_seq`, the sequence
# number of the command that approved the withdrawal.
# Needs Cargo, Forge, Anvil and pinned Soldeer dependencies. Uses no external server or real funds.
# The scenario stores its logs in the directory that `SCENARIO_LOG_DIR` sets. When `SCENARIO_LOG_DIR`
# is unset, the scenario creates a temporary directory and prints its path.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
export CARGO_INCREMENTAL=0
export CARGO_BUILD_JOBS=2
if [[ -z "${SCENARIO_LOG_DIR:-}" ]]; then
  SCENARIO_LOG_DIR="$(mktemp -d "${TMPDIR:-/tmp}/engine-withdrawals.XXXXXX")"
fi
export SCENARIO_LOG_DIR
mkdir -p "$SCENARIO_LOG_DIR"
echo "Withdrawal scenario artifacts: $SCENARIO_LOG_DIR"

if ! (cd "$root/contracts" && forge build) >"$SCENARIO_LOG_DIR/forge.log" 2>&1; then
  tail -n 30 "$SCENARIO_LOG_DIR/forge.log" >&2
  exit 1
fi
if ! cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  sequencer::withdrawal_scenario::dev_scenario_signed_withdrawals_and_fifo -- \
  --ignored --exact --nocapture --test-threads=1 >"$SCENARIO_LOG_DIR/scenario.log" 2>&1; then
  grep -n -m 1 -A 16 -E 'panicked at|Error:|error:' "$SCENARIO_LOG_DIR/scenario.log" >&2 || true
  # A node child's own failure is only in its log, which a CI runner discards.
  for child in "$SCENARIO_LOG_DIR"/*/node.log; do
    [[ -f "$child" ]] || continue
    echo "--- $child" >&2
    grep -n -m 5 -E ' ERROR |^Error:|panicked at' "$child" >&2 || true
    echo "--- checkpoints in $(dirname "$child")/log (seq, root, parent seq)" >&2
    cat "$(dirname "$child")"/log/[0-9]*.jsonl 2>/dev/null \
      | jq -c 'select(.entry == "checkpoint") | [.seq, .root[0:18], .parent.seq]' 2>/dev/null | tr '\n' ' ' >&2 || true
    echo >&2
    echo "--- last lines of $child" >&2
    tail -n 30 "$child" | cut -c 1-400 >&2
  done
  tail -n 45 "$SCENARIO_LOG_DIR/scenario.log" >&2
  exit 1
fi
grep -E 'PASS:|^test result:' "$SCENARIO_LOG_DIR/scenario.log"
