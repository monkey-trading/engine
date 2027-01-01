#!/usr/bin/env bash
# Runs the access scenario for the API and for direct calls to the vault. The scenario includes the ordinary checks of
# finality and restart. It also checks that the node reuses a screening decision for an account and its address while
# the decision is fresh.
#
# The script sets a short freshness bound and then runs `scripts/dev-vault-deposits.sh` with the access cases enabled.
# `scripts/dev-access-cases.sh` holds the cases.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
# The freshness bound is ten seconds. The cases that wait for the node's stored decisions to run out therefore wait for
# seconds and not minutes. A refresh still has room to finish, because a refresh starts about halfway through the time
# in which a decision can be attached to a request. The fixture's one-second answer arrives with more than 2.5 s to
# spare.
ACCESS_MAX_AGE="${ACCESS_MAX_AGE:-10s}" ACCESS_ENFORCEMENT_SCENARIO=1 "$root/scripts/dev-vault-deposits.sh"
