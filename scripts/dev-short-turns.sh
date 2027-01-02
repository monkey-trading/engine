#!/usr/bin/env bash
# Runs the short-turns scenario on a development build with five-minute operator turns, on real nodes and true
# time.
#
# The build uses the `short-turns` feature, which a production build rejects. The scenario runs on an isolated
# Anvil chain whose blocks stand in for Arbitrum's. It has these steps:
#   1. A, B and C register with standby keys that the vault's signer vouches for, and a close adopts them. The
#      turn in effect at that time is drawn for A.
#   2. The chain then runs on true time. A, B and C run the node binary's own start as child processes. A
#      holds the turn, and B and C follow it.
#   3. Once A's log has named the set a turn ahead, the next two turns are drawn for B and then C.
#   4. At each of the two boundaries, the turn's member takes the keys by itself and logs `TurnTaken`. Its
#      admin key signs, and the previous turn's admin key is rejected.
#   5. The incumbent C is killed. The liveness callers of the members promote the next member, whose node
#      serves from its copy under its standby key. The log replays across the change of signer.
# Each member prices the market from a loopback venue stand-in and opens its connection a minute before its own
# turn. No node pages `market_no_price`. The log shows no gap as long as `alerts.no_price_after` across either
# boundary. The promoted member prices within its start budget. The scenario takes about twenty minutes.
#
# It needs Anvil, Forge, Cargo and installed Soldeer dependencies. It uses no external RPC and no keys.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --features short-turns \
  --lib -- --ignored --exact --nocapture \
  custody::tests::election_scenario::liveness::promoted::short_turns::dev_scenario_five_minute_turns_hand_over_and_promote
