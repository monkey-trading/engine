#!/usr/bin/env bash
# Runs the deposit finality scenario on an isolated Anvil fixture, through the real RPC quorum, watcher and sequencer.
#
# The scenario proves three things: confirmed collateral, approval of withdrawals that depends on finality, and
# reversal of a deposit exactly once. The script runs `scripts/dev-vault-deposits.sh` with
# `DEPOSIT_FINALITY_SCENARIO=1`.
set -euo pipefail
export DEPOSIT_FINALITY_SCENARIO=1
exec "$(dirname "$0")/dev-vault-deposits.sh"
