#!/usr/bin/env bash
# Checks that no committed reference log has changed since a base ref, which defaults to origin/main. The script exits
# 1 when a log was changed, renamed or deleted, and 0 otherwise.
#
# A reference log is written once for each protocol version and is never regenerated. Adding the log of a new
# protocol version is the only change that a branch may make to these directories.

set -euo pipefail

cd "$(dirname "$0")/.."

base=${1:-origin/main}
dirs=(crates/core/tests/reference crates/node/tests/reference)

# The lower-case `a` in `--diff-filter` excludes added files. Every other status is a change to a committed log.
changed=$(git diff --name-status --diff-filter=a "$base"...HEAD -- "${dirs[@]}")
if [[ -n "$changed" ]]; then
  echo "Committed reference logs must never change; a rule change ships as a new protocol version with its own log:"
  echo "$changed"
  exit 1
fi
echo "Committed reference logs are unchanged since $base."
