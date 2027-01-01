#!/usr/bin/env bash
# This script runs the dev scenario for the house loss trigger, which applies in protocol version `V62` and later.
#
# Loopback Coinbase and Kraken stand-ins price BTC-USD through a sequencer at the latest protocol version. The
# sequencer runs under the dev genesis with production's loss threshold of zero at level 2 and a cooldown of 30 s.
# The scenario runs this sequence twice:
#   1. A client buys at level 0. The stand-ins move in the client's favour until the house has lost money over the
#      day.
#   2. BTC rises to level 2 on that move. At that moment, the house's loss is at most the loss from that one move.
#      The client's next buy pays level 2's spread.
#   3. The stand-ins move back until the house is ahead. BTC stays at level 2 through the cooldown, and then steps
#      down.
#   4. The client's close pays the band alone.
# The log then replays to every root, and a restart recovers the same loss.
#
# The script needs only Cargo, because the venues are local stand-ins. It takes about a minute and a half.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
test=feeds::tests::loss_trigger::dev_scenario_loss_trigger
output=$(CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib "$test" \
  -- --ignored --exact --nocapture 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }
