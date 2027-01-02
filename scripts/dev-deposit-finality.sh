#!/usr/bin/env bash
# Runs the deposit finality scenario on the isolated Anvil fixture of `scripts/dev-vault-deposits.sh`. The
# scenario goes through the real RPC quorum, custody watcher and sequencer. It checks the following:
#   - A deposit that the chain has included but not finalised credits the trader at once, as
#     unfinalised principal.
#   - An order may use that unfinalised principal as margin.
#   - The trader can withdraw only finalised cash. A withdrawal of more is rejected.
#   - Once the deposit is final, its principal counts as finalised cash.
#   - A reorganisation that removes a credited deposit before it is final debits the deposit once, under
#     the Critical alert `deposit_reversed`.
#   - Every command of the log then runs again unit by unit, through the replay that
#     `engine replay --micro-steps` uses.
# The scenario approves withdrawals but makes no payout on chain.
set -euo pipefail
export DEPOSIT_FINALITY_SCENARIO=1
exec "$(dirname "$0")/dev-vault-deposits.sh"
