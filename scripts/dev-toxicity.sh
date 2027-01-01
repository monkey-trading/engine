#!/usr/bin/env bash
# This script is the dev scenario of the toxicity score, which applies in protocol version `V54` and later. It runs
# one `engine-node` library test. Loopback stand-ins for Coinbase and Kraken price BTC-USD through a sequencer at the
# latest protocol version. The test uses the dev genesis, in which the markout floor of BTC-USD is a labelled
# fixture of 1 bp.
#
# The test checks these results:
#   1. A toxic client buys 25 times. After each buy, the stand-ins move 1 bp in the client's favour a moment later.
#      The client pays no add-on until 20 fills have been scored. It then pays the add-on of the tier that the test
#      computes from the moves.
#   2. An edgeless client makes 25 fills on shuffled sides while the books wander on their own. The client stays at
#      the best price.
#   3. The toxic client makes round trips at the index between moves. They leave its score at its tier.
#   4. The log replays to every root, and a restart recovers the same score.
#
# The script needs only Cargo, because the venues are local stand-ins. It takes about four minutes, or about eight
# minutes when it starts within four minutes before the top of an hour, which is the score's decay step. In that case
# the test waits until the hour has passed.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  feeds::tests::toxicity::dev_scenario_toxicity -- --ignored --exact --nocapture
