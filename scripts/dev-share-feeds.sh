#!/usr/bin/env bash
# Runs the dev scenario of the US share markets.
#
# Loopback stand-ins for Massive's stocks feed and Alpaca's consolidated (SIP) feed quote Apple while its
# market is closed. Each stand-in is behind TLS, with a certificate from a test CA. A relisting opens the
# market two seconds later. Only quotes after the open, from both sources, fill a resting limit order at their
# index. When Alpaca stops, and then when Massive stops, each stop leaves Apple unpriced until the feed is back.
# The node raises `venue_feed_down` for a stopped feed. No key ID or secret key reaches a log line, and the
# written log replays.
#
# The stand-in key pair of Alpaca reaches its feed through the `key_pair` environment variables `key_id_env`
# and `secret_key_env`.
#
# It needs only Cargo. The stand-ins are local, so the scenario uses no vendor account and no key.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  feeds::tests::shares::dev_scenario_share_feeds -- --ignored --exact --nocapture
