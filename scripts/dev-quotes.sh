#!/usr/bin/env bash
# Runs the executable quotes dev scenario, on the Anvil chain and node of the vault deposit scenario.
#
# The script sets `QUOTES_SCENARIO=1` and runs `scripts/dev-vault-deposits.sh`, which sources
# `scripts/dev-quotes-cases.sh` with the trader funded and eligible. The scenario checks four things:
#   1. A signed stream connection asks for the trader's quotes in market 1 and receives verified frames.
#   2. A market order sent at the streamed ask with a 5 bps bound fills at or below the bound.
#   3. The mock feed moves the index and a new quote arrives. A buy at the old ask with no slippage allowed
#      is rejected with `slippage`.
#   4. Quote messages arrive no closer together than the configured interval, and every frame verifies
#      with `engine verify-frames`.
# The script passes with `PASS: streamed quote fills within its bound; moved index declines a stale quote`.
#
# It needs what `scripts/dev-vault-deposits.sh` needs: anvil, forge, cast, curl, jq, python3 and the contract
# dependencies. The port variables of that script apply.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
QUOTES_SCENARIO=1 "$root/scripts/dev-vault-deposits.sh"
