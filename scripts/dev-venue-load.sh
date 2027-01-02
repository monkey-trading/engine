#!/usr/bin/env bash
# This script is the venue load dev scenario. It runs one `engine-node` library test, or with `--soak` the manual soak.
#
# The load scenario prices BTC-USD and ETH-USD from loopback stand-ins for Coinbase and Kraken. It uses the feed
# timings of the production template, and the node's monitor watches the result. The stand-ins send what the venues
# send. They send Coinbase's full books, which are 4 MB for BTC-USD and 2 MB for ETH-USD. They send both venues'
# update rates. They also send each pong in stream order, behind the data that was sent before it.
#
# Links between the feeds and the stand-ins inject these faults, one at a time:
#   - a stalled Coinbase connection and a dropped Coinbase connection;
#   - a slow link;
#   - ETH-USD going quiet;
#   - ETH-USD served ten minutes behind, as happened on 16 November 2026;
#   - an outage of both venues;
#   - an outage of trusted time.
#
# The node alerts while a market is unpriced. Every market must be priced again within 10 s after its venues stream
# again. After an outage of both venues or of trusted time, the limit is 10 s plus `reconnect_max`. The scenario then
# opens a second connection to each venue and stalls and drops each connection in turn. Every market must stay
# priced throughout. The scenario needs only Cargo, because the venues are local stand-ins, and it takes about six
# minutes.
#
# With `--soak [minutes]`, the script runs the manual soak instead. The soak is for use before each release and never
# runs in CI. It prices the crypto markets of the production template, BTC-USD, ETH-USD and SOL-USD, from the live
# venues. It uses every connection that the template opens for them, and it runs for 30 minutes unless another
# duration is given. Every two minutes, it drops each connection alone in turn, and then all connections together. No
# market may be unpriced for longer than 10 s, whether during a drop or between drops. Each time a market is
# unpriced, the soak prints for how long. At the end, it prints each market's price commands for each second, at
# the median second and in the busiest second. The stand-ins of the node load scenario (`dev-load.sh`) replay this
# rate. The soak needs Cargo and the public feeds of the venues.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
test="feeds::tests::venue_load::dev_scenario_venue_load"
if [[ "${1:-}" == "--soak" ]]; then
  export SOAK_MINUTES="${2:-30}"
  test="feeds::tests::venue_soak::soak_live_venues"
fi
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  "$test" -- --ignored --exact --nocapture
