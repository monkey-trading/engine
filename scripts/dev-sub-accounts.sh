#!/usr/bin/env bash
# This script runs the two dev scenarios of sub-accounts. Each scenario is an `engine-node` library test.
#
# The first scenario runs on a dev node on deterministic time and uses the signed API. An owner has a main account and
# two sub-accounts, and the scenario checks the following results:
#   - The three accounts count volume toward one tier, and every account reads that tier.
#   - Each sub-account rests orders up to that tier's limit on its own.
#   - One sub-account's toxic fills change the owner's single score and every account's add-on.
#   - A MONKEY period allocates the losses of two accounts to the owner alone.
#   - The write-off of a bankrupt sub-account is the owner's emission debt.
#   - The log replays, and a restart recovers the state.
#
# The second scenario runs a real node with its TLS API on Anvil, with the vault, `SubAccountFactory` and
# `MonkeyMinter` deployed. The scenario runs these steps in order:
#   1. An owner opens two sub-accounts at the addresses that the factory derives.
#   2. The owner funds the first sub-account by a deposit to its address, and funds the second by a transfer from the
#      main account.
#   3. The owner trades in both sub-accounts until the first is closed out while the second keeps its position.
#   4. A withdrawal signed for a sub-account is rejected.
#   5. Only the owner is entitled to the MONKEY that the first sub-account's loss earns. The owner claims it from the
#      minter.
#   6. The node stops, and the exit starts against the last checkpoint that the vault holds. The exit pays the second
#      sub-account's claim to its address. A clone that anyone deploys at that address then sweeps the claim to the
#      owner.
#
# The node's config pins the code that the factory and its implementation run. A start that pins other code is rejected.
# A start that pins other factory code before the node's first start writes nothing. A start that pins other
# implementation code after the node's last start leaves the log unchanged.
#
# The script needs Cargo, Forge, Anvil and the pinned Soldeer dependencies. It uses no external server and no real
# funds. The second scenario waits for a ten-minute MONKEY period to pass in real time.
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
  # The failure of a child node process appears only in that process's log, which a CI runner discards.
  for child in "$SCENARIO_LOG_DIR"/*/node.log; do
    [[ -f "$child" ]] || continue
    echo "--- last lines of $child" >&2
    tail -n 30 "$child" | cut -c 1-400 >&2
  done
  tail -n 45 "$SCENARIO_LOG_DIR/scenario.log" >&2
  exit 1
fi
grep -E 'PASS:|^test result:' "$SCENARIO_LOG_DIR/scenario.log"
