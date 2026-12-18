#!/usr/bin/env bash
# Runs the sub-accounts scenarios. First, on a dev node on deterministic time, through the signed API: an owner's
# main account and two sub-accounts each count volume toward one tier that every account reads, each sub-account
# rests orders up to that tier's limit on its own, one sub-account's toxic fills move the owner's one score and
# every account's add-on, a MONKEY period allocates the losses of two accounts to the owner alone, and a bust
# sub-account's write-off is the owner's emission debt; the log replays and a restart recovers it. Then, on Anvil,
# a real node with its TLS API and the deployed vault, SubAccountFactory and MonkeyMinter: an owner opens two
# sub-accounts at the addresses the factory derives, funds the first by a deposit to its address and the second
# by a transfer from its main account, and trades in both until the first is closed out while the second keeps its
# position; a withdrawal signed for a sub-account is refused; the owner alone is entitled to the MONKEY the first's
# loss earns and claims it from the minter; then the node stops, the exit starts against its last checkpoint once that
# is past its window, the second sub-account's claim is paid to its address, and the clone anyone deploys there sweeps
# it to the owner. The node's config pins the code the factory and its implementation run: a start pinning other code
# is refused, before the first start with nothing written and after the last with the log unchanged.
# Needs Cargo, Forge, Anvil and pinned Soldeer dependencies. Uses no external server or real funds. The Anvil
# scenario waits out a ten-minute MONKEY period in real time.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
export CARGO_INCREMENTAL=0
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
if [[ -z "${SCENARIO_LOG_DIR:-}" ]]; then
  SCENARIO_LOG_DIR="$(mktemp -d "${TMPDIR:-/tmp}/engine-sub-accounts.XXXXXX")"
fi
export SCENARIO_LOG_DIR
mkdir -p "$SCENARIO_LOG_DIR"
echo "Sub-accounts scenario artifacts: $SCENARIO_LOG_DIR"

standing=api::access_tests::sub_accounts::standing::dev_scenario_a_sub_accounts_standing_is_its_owners
if ! cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib "$standing" -- --exact \
  >"$SCENARIO_LOG_DIR/standing.log" 2>&1; then
  tail -n 45 "$SCENARIO_LOG_DIR/standing.log" >&2
  exit 1
fi
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' "$SCENARIO_LOG_DIR/standing.log" || {
  echo "the owner's standing scenario did not run" >&2
  exit 1
}
echo "PASS: the owner's standing: one tier, one score and one emission ledger across its accounts"

if ! (cd "$root/contracts" && forge build) >"$SCENARIO_LOG_DIR/forge.log" 2>&1; then
  tail -n 30 "$SCENARIO_LOG_DIR/forge.log" >&2
  exit 1
fi
if ! cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  sequencer::withdrawal_scenario::dev_scenario_sub_accounts_and_the_exit -- \
  --ignored --exact --nocapture --test-threads=1 >"$SCENARIO_LOG_DIR/scenario.log" 2>&1; then
  grep -n -m 1 -A 16 -E 'panicked at|Error:|error:' "$SCENARIO_LOG_DIR/scenario.log" >&2 || true
  # A node child's own failure is only in its log, which a CI runner discards.
  for child in "$SCENARIO_LOG_DIR"/*/node.log; do
    [[ -f "$child" ]] || continue
    echo "--- last lines of $child" >&2
    tail -n 30 "$child" | cut -c 1-400 >&2
  done
  tail -n 45 "$SCENARIO_LOG_DIR/scenario.log" >&2
  exit 1
fi
grep -E 'PASS:|^test result:' "$SCENARIO_LOG_DIR/scenario.log"
