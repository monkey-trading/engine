#!/usr/bin/env bash
# Runs the operator election scenario against an isolated Anvil. It runs two tests.
#
# The first test checks the following:
#
# 1. Four accounts stake. Two of them register as candidates, with self-bonds and with both halves of their admin key
#    pairs. The timelock approves the releases of both candidates.
# 2. One staker delegates amounts to both candidates, moves amounts between them, takes amounts back, and unstakes past
#    its undelegated stake. The unstake reduces each delegation in proportion. The other stakers delegate.
# 3. A close while rotation is off elects no one.
# 4. The timelock turns rotation on, and a later close elects the leader by those tallies. The custody watcher mirrors the
#    election through three local RPC proxies into the sequencer. The log of the sequencer runs the latest protocol
#    version.
# 5. After the effective time, the admin commands of the deployer's pair are rejected, and those of the elected pair
#    apply. The elected address with another ML-DSA-65 key is rejected. The elected candidate's self-bond cannot be
#    unstaked. The log replays.
#
# The second test runs on a node's sequencer under the dev genesis, on deterministic time. It checks the following:
#
# - A listing at every size cap lists. A listing past a cap is rejected, and the rejection names the cap.
# - A price that names a 33-byte source, a 17 MiB admin command, a 65th benchmark name and a 257-byte reference are each
#   rejected, and each rejection names the cap.
# - Six elections queue behind a held staking mirror, each in a leaf of its own. They apply in order as the mirror passes
#   their times.
# - A restart and a replay of the log reach the same root.
#
# Needs Anvil, Forge, Python 3, Cargo, and installed Soldeer dependencies. No external RPC or keys are used.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  custody::tests::election_scenario::dev_scenario_stakers_elect_the_key_that_signs_from_the_effective_time \
  -- --ignored --exact
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  sequencer::tests::operator::size_caps::dev_scenario_inputs_past_their_caps_are_refused_and_six_queued_elections_apply_in_order \
  -- --exact
