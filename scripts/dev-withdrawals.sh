#!/usr/bin/env bash
# This script runs the withdrawal dev scenario against real components on one machine. They are the TLS API and
# stream, the EVM custody quorum, the checkpoint poster and the Vault contract on Anvil.
#
# The scenario checks these cases:
#   - The scenario kills the node with SIGKILL at two points. The first is before the node logs an approval. The
#     second is after it durably delivers an authorization.
#   - The scenario signs a checkpoint with the node's key, with a timestamp more than the store's tolerance before
#     block time. The store rejects it, both while the node holds its next checkpoint queued and after that
#     checkpoint is submitted. The node's next checkpoint posts each time. Every field that the store keeps of the
#     vault's latest checkpoint matches the log's entry.
#   - The vault has a 60 s challenge window and a cap of a tenth of its USDC. A withdrawal is rejected inside its
#     checkpoint's window, and paid after the window. A withdrawal past the cap is rejected until its checkpoint is no
#     longer young, and is then paid. The payouts endpoint names both times.
#   - When the vault rejects a checkpoint of the node's own for good, the node supersedes it. The next checkpoint is
#     signed over the rejected checkpoint's parent.
#   - The guardian pauses withdrawals and retires the signer, through to the timelock's new epoch.
#
# The script runs `forge build` in `contracts/`, then the ignored `engine-node` scenario test. It writes each log to
# `SCENARIO_LOG_DIR`, which is a new temporary directory when the variable is unset. On a failure, it prints the
# relevant part of those logs. It needs Cargo, Forge, Anvil and the pinned Soldeer dependencies. It uses no external
# server and no real funds.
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
  # A child node writes its failure only to its own log, and a CI runner discards that log. The loop prints it here.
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
