#!/usr/bin/env bash
# Runs the replay dispute scenario on an isolated Anvil chain. The vault's timelock names the replay dispute game beside
# its availability contracts, with a stand-in step verifier and program record, a six-hour challenge window, an hour a
# move and eight rounds inside a command, and a dev node posts its checkpoints there, starts MONKEY emissions and has a
# trader lose a round trip. It checks:
#   1. a liar challenges an honest checkpoint and the node defends it through its reserved defence, which plays on
#      once the run that opened it ends, as at a turn's handover, to the last micro-step, where no one proves it: the
#      game is inconclusive, the checkpoint stands, and a fifth of the challenger's bond is the vault's house capital,
#      the reserved defence having posted no bond;
#   2. The member that opens an honest checkpoint's reserved defence stops. Once its move has waited half a move's time,
#      the member that holds the key next takes the defence over. A liar asks for the checkpoint's last command to be
#      published. The node's responder publishes it through Availability while the game's clocks wait, and the game
#      resumes. The node proves the last micro-step, and its defence takes the challenger's bond less the vault's fifth.
#      The publisher's gas is paid from the liar's deposit.
#   3. a checkpoint signed with the node's key over the log's prefix, with a false root at a MONKEY period close more
#      than 16^4 commands past the vault's latest: the watcher's dispute part challenges it, a liar defends it, the
#      commands dissect in five rounds and the close's micro-steps in eight, the liar pads its list, two verification
#      sessions open, the first decides; a second liar defends with a command prefix forked past the parent, which the
#      watcher takes as its own, so it narrows to a command it cannot open and is timed out; and the checkpoint is struck
#      with its signer.
# Then, on a vault whose checkpoint store takes at most 64 commands after a checkpoint's parent, with the cap the node
# reads through the custody quorum:
#   4. the node's relayer cannot pay while the node sequences more than three caps of commands: the vault keeps its
#      latest checkpoint and the node signs a main chain of full links and a fallback chain beside it, none over the cap;
#   5. paid again, the relayer posts the main chain link by link, the node restarted after the first link posting the
#      rest, and no fallback link;
#   6. a second outage outlasts the stamp tolerance of a checkpoint covering fewer commands than the cap: the store
#      refuses it, the fallback chain posts with the node's next checkpoint over it, a withdrawal pays after them, and
#      a restart replays the log and posts on;
#   7. checkpoints signed with the node's key pass the store's checks at exactly the cap and are refused with
#      `IntervalTooLong` one command past it.
# Then, on an Anvil whose blocks hold Arbitrum's 32 million gas:
#   8. the verifier's stand-in game opens a session of the deployed `Sp1StepVerifier` for its fixture proof, and the
#      side's session code feeds the proof's parts to it, one transaction a part or query group, until it verifies and
#      decides. `scripts/dev-replay-proof.sh` proves a disputed step itself, on a machine that can prove.
# Then, on a vault whose checkpoints the chain's clock has carried past their challenge window:
#   9. A stand-in origin serves daily snapshots written from the node's log. They are at its last three settled
#      checkpoints and at one more whose window is open. The newest settled one is altered after it was signed. A
#      checkpoint with a false root is posted past them. The watcher's dispute part passes over the unsettled snapshot
#      and rejects and pages the altered one. It starts its states from the newest snapshot the vault vouches for, with
#      no state before it, and challenges the false checkpoint.
# Passes with `PASS: five rounds of commands and eight inside the close; ...`, `PASS: over seq ...`,
# `PASS: the side fed the fixture proof to the deployed verifier ...` and `PASS: the altered snapshot at ...`.
# Needs Anvil, Forge, Cargo, and installed Soldeer dependencies. No external RPC or keys are used.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
dispute=custody::tests::election_scenario::replay_dispute::dev_scenario_a_false_root_is_struck_and_honest_roots_stand
cap=custody::tests::election_scenario::replay_dispute::cap::dev_scenario_checkpoints_keep_to_the_cap_through_posting_outages
session=dispute::prove::session::scenario::dev_scenario_the_side_feeds_the_fixture_proof_to_the_deployed_verifier_until_it_decides
snapshot=custody::tests::election_scenario::replay_dispute::snapshot::dev_scenario_the_watcher_starts_its_disputes_from_a_verified_snapshot
output=$(CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture --test-threads=1 "$dispute" "$cap" "$session" "$snapshot" 2>&1) || {
  echo "$output"
  exit 1
}
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 4 passed' <<<"$output" || { echo "the dev scenario tests did not run" >&2; exit 1; }
