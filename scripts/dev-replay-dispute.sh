#!/usr/bin/env bash
# Runs the replay dispute scenario on an isolated Anvil chain.
#
# The vault's timelock names the replay dispute game beside its availability contracts. The game has a stand-in
# step verifier and program record, a six-hour challenge window, an hour for each move and eight rounds inside a
# command. A dev node posts its checkpoints there, starts MONKEY emissions and has a trader lose a round trip.
# The scenario checks the following cases.
#   1. A liar challenges an honest checkpoint, and the node defends it through its reserved defence. The
#      defence plays on once the run that opened it ends, as at a turn's handover, to the last micro-step,
#      where no one proves it. The game is inconclusive and the checkpoint stands. A fifth of the challenger's
#      bond becomes the vault's house capital, because the reserved defence posted no bond.
#   2. The member that opens an honest checkpoint's reserved defence stops. Once its move has waited half a
#      move's time, the member that holds the key next takes the defence over. A liar asks for the
#      checkpoint's last command to be published. The node's responder publishes it through `Availability`
#      while the game's clocks wait, and the game resumes. The node proves the last micro-step, and its
#      defence takes the challenger's bond less the vault's fifth. The publisher's gas is paid from the liar's
#      deposit.
#   3. A checkpoint is signed with the node's key over the log's prefix, with a false root at a MONKEY period
#      close more than 16^4 commands past the vault's latest. The watcher's dispute part challenges it, and a
#      liar defends it. The commands dissect in five rounds and the close's micro-steps in eight. The liar
#      pads its list, and two verification sessions open, of which the first decides. A second liar defends
#      with a command prefix forked past the parent, which the watcher takes as its own. The watcher narrows
#      to a command it cannot open and is timed out. The checkpoint is struck with its signer.
# Then the scenario runs on a vault whose checkpoint store accepts at most 64 commands after a checkpoint's
# parent. The node reads that cap through the custody quorum.
#   4. The node's relayer cannot pay while the node sequences more than three caps of commands. The vault
#      keeps its latest checkpoint. The node signs a main chain of full links and a fallback chain beside it,
#      and no link is over the cap.
#   5. The relayer can pay again. It posts the main chain link by link. The node is restarted after the first
#      link and posts the rest. No fallback link is posted.
#   6. A second outage outlasts the timestamp tolerance of a checkpoint that covers fewer commands than the
#      cap. The store rejects that checkpoint. The fallback chain posts with the node's next checkpoint over
#      it, and a withdrawal pays after them. A restart replays the log and posts on.
#   7. Checkpoints signed with the node's key pass the store's checks at exactly the cap. One command past the
#      cap, the store rejects them with `IntervalTooLong`.
# Then the scenario runs on an Anvil chain whose blocks hold Arbitrum's 32 million gas.
#   8. The verifier's stand-in game opens a session of the deployed `Sp1StepVerifier` for its fixture proof.
#      The side's session code feeds the proof's parts to the verifier, one transaction for each part or
#      query group, until the proof verifies and the game decides. `scripts/dev-replay-proof.sh` proves a
#      disputed step itself, on a machine that can prove.
# The script prints `PASS: five rounds of commands and eight inside the close; ...`, `PASS: over seq ...` and
# `PASS: the side fed the fixture proof to the deployed verifier ...` when it passes.
#
# It needs Anvil, Forge, Cargo and installed Soldeer dependencies. It uses no external RPC and no keys.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
dispute=custody::tests::election_scenario::replay_dispute::dev_scenario_a_false_root_is_struck_and_honest_roots_stand
cap=custody::tests::election_scenario::replay_dispute::cap::dev_scenario_checkpoints_keep_to_the_cap_through_posting_outages
session=dispute::prove::session::scenario::dev_scenario_the_side_feeds_the_fixture_proof_to_the_deployed_verifier_until_it_decides
output=$(CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture --test-threads=1 "$dispute" "$cap" "$session" 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# Fails the script when the test was renamed or moved. A filter that matches no test
# would otherwise run nothing and pass.
grep -q '^test result: ok. 3 passed' <<<"$output" || { echo "the dev scenario tests did not run" >&2; exit 1; }
