#!/usr/bin/env bash
# Runs the availability scenario on an isolated Anvil chain. The vault names its holds and an Availability contract over
# a bond escrow at the interim bonds, with a ten-minute challenge window and a thirty-minute deadline the scenario warps
# past, and a dev node posts its checkpoints there.
# A watcher's availability part reads the chain through the custody quorum, as `engine watch` does, and bonds its
# challenges from a key of its own. It checks: a trader's withdrawal is authorized against a checkpoint past its window;
# the watcher challenges the first range of the node's later checkpoint, which its copy lacks, and the challenge holds
# it while the authorization against the earlier checkpoint pays; the node's availability responder publishes the range
# in several transactions, the hold ends and the forfeited bond pays its relayer; a second challenge of the same range
# is refused; the watcher reads the range back as the node's log, and `engine replay --published`'s check holds the log
# to it; a watcher's copy that nothing else served the range takes it from chain, then the node's later entries
# without the checkpoint entry the node withheld at the range's end, and its roots are the vault's; `engine replay`
# over the node's log without the range's whole segments replays from the watcher's files and from chain to the whole
# log's state, naming the gap. The node then stops answering right after the watcher challenges its newest checkpoint.
# A member's copy of its log publishes the range from a relayer of its own once a third of the deadline has passed.
# The hold ends and nothing is struck. Last, a checkpoint forged with the node's key over a history its log does not
# hold, challenged by the watcher at four times the bond, goes unanswered, gives no claim root past its window while
# held, and once the deadline passes the watcher strikes it, retiring the signer and returning the watcher's bond.
# Needs Anvil, Forge, Python 3, Cargo, and installed Soldeer dependencies. Python 3 runs the custody quorum's
# three local RPC proxies. No external RPC or keys are used.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture \
  custody::tests::election_scenario::availability::dev_scenario_a_challenged_range_is_published_and_an_unanswered_one_strikes
