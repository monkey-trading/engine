#!/usr/bin/env bash
# Runs the seed relay scenario on two isolated Anvil chains.
#
# One chain stands in for Ethereum. Its built-in EIP-4788 contract records the block roots of a stand-in
# beacon node. The other chain stands in for Arbitrum. A stand-in bridge on it delivers the Inbox's tickets
# from the relay's aliased address. The node's relayer is built from a node config and reads each chain
# through three local RPC proxies. The scenario checks the following:
#   - The relayer proves and relays three daily seeds, which the receiver records as their epochs' mixes.
#   - A relay that proves another epoch's mix reverts on Ethereum.
#   - A seed from another sender, or for another epoch, reverts on Arbitrum.
#   - With the beacon node stopped, relaying fails with `seed_relay_failed`.
#   - Once the next turn's draw deadline passes, `seed_missing` fires, and the turn draws from the fallback
#     seed. The fallback seed includes the hash of the Arbitrum block in which its first fix landed.
#
# It needs Anvil, Forge, Python 3, Cargo and installed Soldeer dependencies. It uses no external RPC and no
# keys.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  seed_relay::tests::scenario::dev_scenario_three_daily_seeds_reach_arbitrum_and_a_missing_one_alerts \
  -- --ignored --exact
