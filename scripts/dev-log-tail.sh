#!/usr/bin/env bash
# This script runs the log tail's dev scenario. It runs on a dev node with isolated temporary state. It uses a
# loopback stand-in for the bucket, behind TLS from a test CA. It also uses a stand-in vault that takes the node's
# checkpoints and finalizes the predecessor of each one. The scenario checks that:
#   1. The node's uploader puts each whole range below the vault's finalized checkpoint in the bucket. It also puts
#      in the bucket the tail of each new checkpoint, before the vault finalizes that checkpoint. The tail runs from
#      the first range that the bucket lacks to the checkpoint's own seq.
#   2. A copy that parts from the vault's history after an earlier checkpoint uploads its own tail under another key.
#      A returning operator's copy does this. Every object that is already in the bucket stays as it was.
#   3. The node, the copy and their uploaders are stopped, and no node or mirror serves the log. In that state, the
#      following command prints the proofs that the node's disk gives, for an account and for the house:
#      `engine exit-proof --log <the log's URL in the bucket> --seq <latestSeq> --state-root <latestRoot>`.
#   4. `engine replay` from the bucket alone reaches the vault's root, through the node's commands and checkpoints.
#
# The scenario passes when it prints `PASS: the bucket alone holds the log through the vault's latest checkpoint`.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=archive::read::tail::scenario::dev_scenario_log_tail
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact --nocapture 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }
