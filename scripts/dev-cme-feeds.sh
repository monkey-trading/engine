#!/usr/bin/env bash
# Runs the CME Group feed's dev scenario.
#
# Two loopback stand-ins, each behind TLS that a test CA certifies, replace CME's OAuth token endpoint and its market
# data WebSocket. They issue bearer tokens that last twelve seconds, and they answer each login after the first one
# and a half seconds late. They also restate the top of book of US 500's contracts every 500 ms. A loopback Massive
# stand-in runs beside them, and the sequencer prices US 500 from the two sources.
#
# The scenario checks these outcomes:
#   - The feed refreshes each token before it expires, and switches to a connection that it opened beside the old one
#     on the next refresh. US 500 therefore fills throughout two rollovers, and CME's quotes never pause for more than
#     900 ms.
#   - Once the token endpoint rejects the feed, the alerts `venue_token_failed` and then `venue_feed_down` fire, and
#     US 500 goes unpriced.
#   - No credential or token reaches a log line.
#   - The written log replays.
#
# Needs only Cargo. The stand-ins are local, so the scenario uses no CME account or key.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  feeds::tests::cme::dev_scenario_cme_feeds -- --ignored --exact --nocapture
