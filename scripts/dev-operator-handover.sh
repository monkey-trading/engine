#!/usr/bin/env bash
# Runs the operator handover scenario against an isolated Anvil.
#
# The scenario checks the following:
#
# 1. A runs as the operator in effect, with rotation on, and authorizes a withdrawal. The withdrawal pays before the
#    election warp. The vault's 24-hour authorization lifetime runs at chain time, and the seven-day election notice
#    outruns it.
# 2. An election names B. After its effective time, B reads A's handover endpoint from the registry and fetches the
#    published log. B takes the keys and the final log segments, and continues at the sequence number after A's final
#    checkpoint. The vault accepts B's checkpoints. A exits.
# 3. A's stale sealed copy is rejected when A tries to open it.
# 4. A re-election of A hands the keys back.
# 5. C is a third member that has followed since before B's election. C is elected and takes the whole log from A onto
#    its set-aside copy. A re-election hands the keys back to A in the same way.
# 6. A then upgrades with rotation on. A's candidacy moves to a release that the timelock approved. That release takes the
#    keys and the whole log from A, and continues under the same signer.
#
# Needs Anvil, Forge, Python 3, Cargo, and installed Soldeer dependencies. No external RPC or keys are used.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  sequencer::withdrawal_scenario::dev_scenario_an_elected_operator_takes_over \
  -- --ignored --exact
