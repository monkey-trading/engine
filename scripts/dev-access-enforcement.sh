#!/usr/bin/env bash
# Runs the API and direct-vault access scenario, including the ordinary finality/restart checks, and the
# node's reuse of a screening decision for an account and its address while it is fresh.
#
# The cases in `scripts/dev-access-cases.sh` check the following:
#   - An eligible client's signed orders fill.
#   - A trader's first order after the trader's screening decision has run out waits for the screening
#     source. The trader's next orders reuse the new decision and do not call the source. The scenario
#     counts the source's calls to check both.
#   - A trader who orders every second never waits, because the node refreshes the trader's decision in
#     the background. The node must answer each of the trader's orders within half a second. The
#     source's call count must show at least two background refreshes.
#   - A screening decision that rejects a sanctioned account is reused for the account's next order and
#     withdrawal.
#   - An expired decision is fetched again.
#   - Orders and withdrawals are rejected in each of these cases:
#     - the jurisdiction is the US;
#     - the jurisdiction is sanctioned;
#     - the jurisdiction is unknown;
#     - the account is sanctioned;
#     - the screening source is unavailable;
#     - the source's evidence is stale;
#     - the source does not know the account;
#     - the source's answer is forged.
#   - A deposit made during a screening outage stays pending across a restart. The deposit credits exactly
#     once after the source recovers.
#   - A fresh wallet with no deposit declares its eligibility and registers a session key. The wallet's
#     orders stay rejected until a deposit credits it.
#   - A sanctioned payer cannot fund an eligible account or the house by direct vault calls. A contract
#     wallet's funding is screened as the wallet.
#   - Deposits held for a sanctioned payer stay uncredited after the source recovers and after a restart.
#     They also stay uncredited after the node's custody cursor file, `custody-cursor.json`, is deleted.
#     That file stores how far the custody watcher has read the chain.
#   - Each client address has a share of the budget for requests from wallets that have never had a
#     deposit credited. A client past its share is told to retry later. A wallet whose deposit is
#     pending can still declare its eligibility when the share is empty.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
# A ten-second freshness bound, so the cases that wait for the node's kept decisions to run out wait
# seconds, not minutes, while a refresh has room to land: one starts about halfway through a decision's
# attachable life, so the fixture's one-second answer arrives with over 2.5 s to spare.
ACCESS_MAX_AGE="${ACCESS_MAX_AGE:-10s}" ACCESS_ENFORCEMENT_SCENARIO=1 "$root/scripts/dev-vault-deposits.sh"
