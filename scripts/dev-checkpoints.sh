#!/usr/bin/env bash
# Runs the checkpoint scenario against an isolated Anvil chain.
#
# The scenario checks these outcomes:
#   - The node posts checkpoints, and a strict replay of its log verifies them.
#   - A replay rejects a log in which a checkpoint signature was edited.
#   - The checkpoint poster rejects startup on a log that was truncated.
#   - USDC sent to the vault outside a deposit raises a warning and is held, and withdrawals keep running.
#   - A collateral shortfall pauses withdrawals.
#
# Besides that test, the script runs two more. One checks that two scenario transactions sent together share a block.
# The other checks that the cost of capturing the production gate's accounting work stays bounded as accounts and
# deposit references grow.
#
# Needs Python 3, Anvil, Forge, Cargo, and installed Soldeer dependencies. It uses no external RPC or keys.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  checkpoints::scenario::dev_scenario_posts_replays_refuses_truncation_and_pauses_shortfall -- --ignored --exact
# A scenario transaction that is sent beside another one shares its block, so Anvil never leaves one pending.
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  checkpoints::scenario::transact::tests::two_transactions_sent_together_share_a_block_instead_of_one_waiting_unmined \
  -- --ignored --exact
# The cost of capturing the production gate's accounting work must stay bounded as accounts and deposit references grow.
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  sequencer::checkpoints::accounting_tests::gated_work_capture_scaling -- --ignored --exact --nocapture
