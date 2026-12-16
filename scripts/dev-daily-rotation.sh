#!/usr/bin/env bash
# Runs the daily rotation scenario on two isolated Anvil chains, with time warped by the chains and
# the node's test clock together. On the custody chain, whose finalized block trails its head by two
# blocks, A (the operator in effect's candidate), B and C register with their handover endpoints and
# API hostnames and delegate 50, 30 and 20 thousand MONKEY, and an election close adopts them as a
# rotation set. B and C follow A's signed stream from boot into live replicas, as each member follows
# the operator in effect between its turns, while a load generator places and cancels BTC-USD orders
# on the node holding the turn. The other chain stands in for Ethereum: the node's own relayer relays
# each turn's RANDAO seed from a stand-in beacon node to the seed receiver. Eight days on the set takes
# effect, and five turns are drawn from relayed seeds, each at its draw deadline. At each boundary the
# turn's member takes the keys and only the tail past its replica's tip from the incumbent, unless it
# holds the turn on, and starts from the replica; the incumbent then follows it.
# It checks, at each boundary: that the turn's pair, its admin key and the ML-DSA-65 key its set named,
# is the log's operator, that an admin command signed by the turn's pair applies and the previous
# turn's key is refused; that the handover completes while the vault's finalized view
# still names the incumbent's release; that only the tail's bytes move and no whole-log replay runs
# in the switch, whose window, the wall time from the incumbent's last command to the member's
# TurnTaken, it prints and holds to a budget; that the member's first command is TurnTaken and the
# time in office follows it; and that /v1/operator shows the rotation sets, today's and tomorrow's
# turns, and every assignment with its TurnTaken. The holders post checkpoints. A withdrawal
# approved during A's turn pays through the vault within that turn, with no handover, once a member
# verifies the log through the checkpoint that covers it; a second, approved during B's turn with A
# and C stopped, waits for the check of the checkpoint that covers it, though the vault holds that
# checkpoint, and a verification from B's own release is refused; at the boundary B holds on through
# the check moves to B's new checkpoint and, with A first in the turn's order and down, stays due
# until C follows again and verifies it, releasing the withdrawal with no handover. A stream client
# follows each holder at its hostname, resuming from its seq against the same enclave address, and
# the last member's log replays to its roots. Last, governance turns rotation off and, once the last turn ends, installs that turn's
# own candidate under another release, after which the finalized schedule names no turn. It runs no
# ACME; tls::acme::tests::sealed checks that a member's next turn reuses its certificate.
# Then the successor-fallback leg (#596), on its own Anvil chain with a two-slot take window: with B
# stopped, the holder A trades through the window and the members' callers skip the turn to C, whose
# head latches it; B taking the keys late from C latches nothing once a skip names D, passing over C,
# whose release signed the newest head, and D's head latches within a slot; across a paused chain no skip or promotion is due
# in the first resumed block; and with A refusing every successor, A stops by its own clock before the
# promotion past it, which lands within the bound, and A's checkpoint is refused; for the turn after,
# which no relay seeded, the members' fallback fixers fix its fallback to a block made from its draw deadline.
# Needs Anvil, Forge, Python 3, Cargo, and installed Soldeer dependencies. No external RPC or keys are used.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)

# A failed test keeps its scratch directories, and each child node's `node.log` is in one, which a CI
# runner discards. With SCENARIO_LOG_DIR set they go there, where the job uploads them.
if [[ -n "${SCENARIO_LOG_DIR:-}" ]]; then
  mkdir -p "$SCENARIO_LOG_DIR"
  export TMPDIR="$SCENARIO_LOG_DIR"
fi

# Each test is bounded well under the CI job's 60 minutes (the longest passes in about 12), so a hang
# fails that test by name, with the output it had printed, where the job's own timeout keeps none. The
# tests are built first, so the bound covers the run and not the compile.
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
