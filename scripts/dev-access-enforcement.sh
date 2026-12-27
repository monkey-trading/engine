#!/usr/bin/env bash
# Runs the API and direct-vault access scenario, including the ordinary finality/restart checks, and the
# node's reuse of a screening decision for an account and its address while it is fresh.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
# A ten-second freshness bound, so the cases that wait for the node's kept decisions to run out wait
# seconds, not minutes, while a refresh has room to land: one starts about halfway through a decision's
# attachable life, so the fixture's one-second answer arrives with over 2.5 s to spare.
ACCESS_MAX_AGE="${ACCESS_MAX_AGE:-10s}" ACCESS_ENFORCEMENT_SCENARIO=1 "$root/scripts/dev-vault-deposits.sh"
