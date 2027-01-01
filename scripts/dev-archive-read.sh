#!/usr/bin/env bash
# Runs the dev scenario for reading the log archive. It runs on a dev node with isolated temporary state, a loopback
# stand-in for the bucket that serves TLS from a test CA, and a stand-in vault. The script runs one engine-node test and
# checks that the test ran.
#
# The scenario does these steps in order:
#   1. The node writes flow. Its uploader puts each whole range below the vault's finalized checkpoint in the bucket.
#   2. The segments that the first ranges of the bucket hold leave the node's disk. `GET /v1/archive/<segment>` then
#      answers `308` with the object of the range that holds the segment's first seq. The segment rebuilds from that
#      object to its manifest line.
#   3. `engine replay --log <the node's URL>` reaches the same roots, commands and signers as the replay of the local
#      log.
#   4. A member with an empty copy backfills it. It reads the older segments from the bucket and the newest from the
#      node.
#   5. The bucket serves other bytes for an object. The backfill then takes its segments from the node. `engine replay`
#      rejects a segment that the node no longer holds, and names the segment.
#   6. `engine exit-proof --log <the node's URL>` prints the same proofs that it prints from the local log.
#
# The script passes with `PASS: the whole log reads from the bucket and the node ...`.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=archive::read::scenario::dev_scenario_archive_read
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact --nocapture 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# Without this check, a renamed or moved test would pass by running no test.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }
