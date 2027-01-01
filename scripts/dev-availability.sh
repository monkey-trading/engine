#!/usr/bin/env bash
# Runs the availability scenario on an isolated Anvil chain. The vault names its holds, and an Availability contract
# over a bond escrow at the interim bonds. The challenge window is ten minutes. The deadline is thirty minutes, and the
# scenario warps the chain's time past it. A dev node posts its checkpoints to the vault.
#
# A watcher's availability part reads the chain through the custody quorum, as `engine watch` does. It bonds its
# challenges from a key of its own. The scenario checks these steps in order:
#   1. A trader's withdrawal is authorized against a checkpoint that is past its window.
#   2. The watcher challenges the first range of the node's later checkpoint, which the watcher's copy lacks. The
#      challenge holds that checkpoint, while the authorization against the earlier checkpoint pays.
#   3. The node's availability responder publishes the range in several transactions. The hold ends, and the forfeited
#      bond pays the responder's relayer.
#   4. A second challenge of the same range is rejected.
#   5. The watcher reads the range back as the node's log, and the check of `engine replay --published` holds the log to
#      the range.
#   6. A watcher's copy that nothing else served the range takes it from the chain. It then takes the node's later
#      entries, without the checkpoint entry that the node withheld at the end of the range. The copy's roots are the
#      vault's roots.
#   7. `engine replay` over the node's log, without the whole segments of the range, replays from the watcher's files and
#      from the chain to the state of the whole log. It names the gap.
#   8. The node stops answering right after the watcher challenges its newest checkpoint. A member's copy of its log
#      publishes the range from a relayer of its own, once a third of the deadline has passed. The hold ends, and nothing
#      is struck.
#   9. A checkpoint forged with the node's key, over a history that the node's log does not hold, is challenged by the
#      watcher at four times the bond. It goes unanswered, and while it is held it gives no claim root past its window.
#      When the deadline passes, the watcher strikes it. The strike retires the signer and returns the watcher's bond.
#
# The script needs Anvil, Forge, Cargo and installed Soldeer dependencies. It uses no external RPC and no external keys.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture \
  custody::tests::election_scenario::availability::dev_scenario_a_challenged_range_is_published_and_an_unanswered_one_strikes
