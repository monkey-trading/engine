#!/usr/bin/env bash
# Runs the parameter votes scenario on an isolated Anvil chain. The chain and the node's test clock warp time together.
#
# A, B and C register and delegate 40, 30 and 30 thousand MONKEY. A close adopts them as the rotation set. Once the set is
# in effect, its members vote on the `ParameterVote` contract, and the custody watcher mirrors each passed proposal into
# the real sequencer. The scenario checks the following:
#
# - With rotation on, the operator's signed house cap change applies while the set is adopted but not yet in effect. It is
#   rejected once the set is in effect.
# - A BTC margin raise that passes with 70% of the weight applies seven warped days after it is logged.
# - An ETH raise that holds 60% never passes, and `/v1/operators` lists it as open.
# - A fast-path stress floor at level 2 applies at once. It survives the operator's key setting its own floor to 0, and it
#   lapses at its lifetime of one day.
# - A fast-path margin cut passes on chain, and the engine rejects it.
# - The operator's signed `SetParams` for the profit fee is rejected while rotation is on.
# - `/v1/house/state` lists the waiting change and the restriction, with their times.
# - Every input counter that the node's log keeps holds the count and the running hash of its contract at its frontier.
#   The node sets the operator's ML-DSA-65 key, so its log runs the latest protocol version.
# - The log replays to its roots.
#
# Needs Anvil, Forge, Python 3, Cargo, and installed Soldeer dependencies. No external RPC or keys are used.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture \
  custody::tests::election_scenario::parameter_votes::dev_scenario_members_vote_parameter_changes_by_stake
