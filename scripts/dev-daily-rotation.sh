#!/usr/bin/env bash
# Runs the daily rotation scenario on two isolated Anvil chains.
#
# The chains' time and the node's test clock are warped together. The scenario has two legs, and the script runs each
# leg as a test.
#
# The first leg runs the daily turns.
#   - The custody chain is one of the two chains. Its finalized block trails its head by two blocks. On it, A (the
#     candidate of the operator in effect), B and C register with their handover endpoints and API hostnames. They
#     delegate 50, 30 and 20 thousand MONKEY, and an election close adopts them as a rotation set.
#   - B and C follow A's signed stream from boot into live replicas, in the way that each member follows the operator
#     in effect between its turns. A load generator places and cancels BTC-USD orders on the node that holds the turn.
#   - The other chain stands in for Ethereum. The node's own relayer relays each turn's RANDAO seed from a stand-in
#     beacon node to the seed receiver.
#   - Eight days later the set takes effect, and five turns are drawn from relayed seeds, each at its draw deadline.
#   - At each boundary, the turn's member takes the keys from the incumbent. It takes only the tail past its replica's
#     tip, unless that member already holds the turn on through the boundary. It then starts from the replica, and
#     the incumbent follows it.
#
# At each boundary the scenario checks these outcomes:
#   - The turn's pair is the log's operator. The pair is the admin key and the ML-DSA-65 key that the set named. An
#     admin command that the pair signs applies, and the previous turn's key is rejected.
#   - The handover completes while the vault's finalized view still lists the incumbent's release.
#   - Only the tail's bytes move, and no whole-log replay runs in the switch. The scenario prints the switch's window,
#     which is the wall time from the incumbent's last command to the member's `TurnTaken`, and holds it to a budget.
#   - The member's first command is `TurnTaken`, and the time in office follows it.
#   - `/v1/operator` shows the rotation sets, today's and tomorrow's turns, and every assignment with its
#     `TurnTaken`.
#
# The scenario also checks these outcomes:
#   - The holders post checkpoints.
#   - A withdrawal approved during A's turn pays through the vault within that turn, with no handover. It pays once a
#     member verifies the log through the checkpoint that covers it.
#   - A second withdrawal is approved during B's turn, while A and C are stopped. It waits for the check of the
#     checkpoint that covers it, although the vault holds that checkpoint. A verification from B's own release is
#     rejected. At the boundary that B holds on through, the check moves to B's new checkpoint. A is first in the
#     turn's order and is down, so the check stays due until C follows again and verifies it. That releases the
#     withdrawal with no handover.
#   - A stream client follows each holder at its hostname. It resumes from its sequence number against the same
#     enclave address.
#   - The last member's log replays to its roots.
#   - Governance turns rotation off. Once the last turn ends, governance installs that turn's own candidate under
#     another release, and the finalized schedule then lists no turn.
#   - The scenario runs no ACME. The test `tls::acme::tests::sealed` checks that a member's next turn reuses its
#     certificate.
#
# The second leg is the successor-fallback leg. It runs on its own Anvil chain, with a take window of two slots.
#   - B is stopped before its boundary. The holder A trades through the take window, and nothing is promoted. The
#     members' callers skip the turn to C. The latest agreed block shows the skip, and the newest head's release is
#     A's, so C asks A first. Once C holds the keys, its head latches its assignment.
#   - At the next boundary, B takes the keys late from C. A skip names D and passes over C, whose release signed the
#     newest head. B's first head lands only after that skip, so it latches nothing. D's head latches D's assignment
#     within a slot.
#   - Block production pauses across the next boundary and then resumes. No skip or promotion is due in the first
#     resumed block, and A, the turn's member, takes the turn.
#   - At the boundary after that, A refuses every successor. A stops by its own clock before the promotion past it,
#     and that promotion lands within the bound. A's checkpoint is rejected afterwards.
#   - No relay seeded the turn after that. The members' fallback fixers fix its fallback to the hash of a block that
#     is made from its draw deadline.
#
# Needs Anvil, Forge, Python 3, Cargo, and installed Soldeer dependencies. It uses no external RPC or keys.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)

# A failed test keeps its scratch directories. Each child node's `node.log` is in one of them, and a CI runner discards
# the directories. When `SCENARIO_LOG_DIR` is set, the directories go there, and the CI job uploads them from there.
if [[ -n "${SCENARIO_LOG_DIR:-}" ]]; then
  mkdir -p "$SCENARIO_LOG_DIR"
  export TMPDIR="$SCENARIO_LOG_DIR"
fi

# Each test has a time limit, `ROTATION_TEST_SECS`, which defaults to 1,200 seconds. The limit applies only where the
# `timeout` command exists. It is well under the CI job's limit of 60 minutes, and the longest test passes in about 12
# minutes. A hang therefore fails that test by name, with the output that the test had printed. The job's own timeout
# keeps no output. The tests are built first, so the limit covers the run and not the compile.
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib --no-run
bound="${ROTATION_TEST_SECS:-1200}"
bounded_test() {
  local test="$1" status=0
  echo "==> $test (at most ${bound}s)"
  if command -v timeout >/dev/null; then
    CARGO_INCREMENTAL=0 timeout --kill-after=30 "$bound" cargo test --locked --manifest-path "$root/Cargo.toml" \
      -p engine-node --lib -- --ignored --exact --nocapture "$test" || status=$?
  else
    CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" \
      -p engine-node --lib -- --ignored --exact --nocapture "$test" || status=$?
  fi
  if [[ $status -eq 124 ]]; then
    echo "FAIL: $test did not finish within ${bound}s; its last PASS line above names the stage it completed" >&2
  fi
  return "$status"
}

bounded_test custody::tests::election_scenario::daily_turns::dev_scenario_each_daily_turn_takes_the_keys_at_its_boundary
bounded_test custody::tests::election_scenario::liveness::fallback::dev_scenario_a_down_successor_falls_back_to_the_next_member
