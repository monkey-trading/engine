#!/usr/bin/env bash
# Runs the staking reads scenario against an isolated Anvil chain.
#
# Forty candidates register under a cap of 100, and the timelock approves thirty-five of them. Stakers delegate
# to the approved candidates. The scenario then checks the following:
#   - The node lists the approved candidates at `GET /v1/operators` through the registry lens. It reads them at
#     a final block through the custody quorum, with the votes that the chain shows.
#   - Three distribution epochs close, and `GET /v1/monkey/distributions` lists them.
#   - Stakers delegate again, and a later list shows the new votes.
#   - A restart keeps the epoch list.
# The scenario verifies every signed answer and saves it. The script then runs `engine verify-response` on
# each saved answer on its own.
#
# It needs Anvil, Forge, Python 3, Cargo and installed Soldeer dependencies. It uses no external RPC and no
# keys.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
answers="$(mktemp -d)"
trap 'rm -rf "$answers"' EXIT
(cd "$root/contracts" && forge build)
STAKING_READS_ANSWERS="$answers" CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" \
  -p engine-node --lib \
  custody::tests::election_scenario::staking_reads::dev_scenario_the_operator_list_and_distribution_history_are_signed_reads \
  -- --ignored --exact --nocapture
CARGO_INCREMENTAL=0 cargo build --locked --manifest-path "$root/Cargo.toml" -p engine-node
engine="${CARGO_TARGET_DIR:-$root/target}/debug/engine"
read -r signer chain_id vault < "$answers/deployment"
count=0
while IFS=$'\t' read -r n challenge path; do
  "$engine" verify-response --signer "$signer" --pq-key "$answers/pq_key" --chain-id "$chain_id" --vault "$vault" \
    --challenge "$challenge" --path "$path" --headers "$answers/$n.headers" --body "$answers/$n.body"
  count=$((count + 1))
done < "$answers/answers"
# Each read that the scenario makes on every run must be among the saved answers, on whichever route. Those
# reads are the operator list before the delegation, after it and after the restart, the epoch list before
# and after the restart, and the two pages. The scenario's polls for a state to arrive save more of the lists.
# The function `need` fails the script when fewer than `$1` saved answers are for the path `$2`.
need() {
  local have
  have=$(cut -f3 "$answers/answers" | grep -cxF -- "$2" || true)
  [ "$have" -ge "$1" ] || { echo "$have answers of $2 were saved, $1 needed" >&2; exit 1; }
}
need 3 /v1/operators
need 2 /v1/monkey/distributions
need 1 '/v1/monkey/distributions?limit=2'
need 1 '/v1/monkey/distributions?limit=2&before=1'
echo "engine verify-response verified $count answers"
