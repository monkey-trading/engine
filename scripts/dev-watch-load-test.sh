#!/usr/bin/env bash
# This script tests the load checks of the watcher scenario, which are in `scripts/dev-watch-load.sh`. It runs the
# checks on crafted load logs. `scripts/dev-watch.sh` runs it before its other steps.
#
# The load is judged to have grown when every trader has cancelled a resting order and has filled both a market
# order and a limit order. The load is not judged to have grown in these cases:
#   - a trader has no market fill;
#   - a trader is absent from the log;
#   - the log holds only rejections;
#   - there is no log at all.
#
# The script ends with `PASS: the load checks`.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
source scripts/dev-watch-load.sh
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
load_traders=3
load_log="$work/load.log"
zero="$(load_counts)"
[[ "$zero" == "0 0 0 0 0 0 0 0 0 " ]] || { echo "FAIL: no log counts as zeros: $zero" >&2; exit 1; }
! load_grew "$zero" || { echo "FAIL: no log counts as growth" >&2; exit 1; }
expect() {
  local name="$1" want="$2" got=grew
  load_grew "$zero" || got=still
  [[ "$got" == "$want" ]] || { echo "FAIL: $name: the load $got, expected $want; $(load_summary)" >&2; exit 1; }
}
healthy() { local trader; for trader in 0 1 2; do printf 'rested %s\ncancelled %s\nmarket %s\nlimit %s\n' "$trader" "$trader" "$trader" "$trader"; done; }
healthy > "$load_log"
expect "every trader cancels and fills both kinds" grew
healthy | grep -v '^market 1$' > "$load_log"
echo 'refused market 1: {"kind":"slippage"}' >> "$load_log"
expect "a trader without a market fill" still
healthy | grep -v ' 2$' > "$load_log"
expect "a trader absent" still
printf 'refused market 0: x\nrefused limit 1: x\nrefused rested 2: x\n' > "$load_log"
expect "refusals alone" still
[[ "$(load_summary)" == *"refused market 0"* ]] || { echo "FAIL: the summary drops a refusal's trader: $(load_summary)" >&2; exit 1; }
echo "PASS: the load checks"
