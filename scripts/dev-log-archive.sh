#!/usr/bin/env bash
# This script runs the log archive's dev scenario. It runs on a dev node with isolated temporary state. It uses a
# loopback stand-in for the bucket, behind TLS from a test CA, which checks each upload's signature. It also uses a
# stand-in vault. The scenario checks that:
#   1. Each whole range of the log goes up compressed, and reads back as the node's copy of it. This happens once the
#      vault has finalized a checkpoint past the range, and not before.
#   2. While the bucket is down, the node keeps sequencing, its waiting ranges grow, and `archive_upload_lagging`
#      fires. When the bucket is back, the node catches up and the alert clears.
#   3. While the node's uploader is stopped, a member's copy of the log uploads the ranges that the bucket lacks. The
#      copy is cut into other segments. It uploads each range as the node builds it, and it changes no object that
#      is already in the bucket.
#   4. A copy that holds the vault's finalized checkpoint at another root, as a superseded tail does, raises
#      `archive_copy_superseded` and uploads nothing.
#   5. After the node restarts, its uploader resumes at the first missing range, and reads back only the range before
#      it.
#   6. A range whose object reads back as something other than the node's copy raises `archive_object_mismatch`.
#      Nothing past that range goes up while the node keeps sequencing.
#
# The scenario passes when it prints `PASS: the bucket holds every finalized range ...`.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=archive::scenario::dev_scenario_log_archive
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact --nocapture 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }
