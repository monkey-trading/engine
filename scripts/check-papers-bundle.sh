#!/usr/bin/env bash
# Checks the files that a build of the protocol papers read from Tectonic's TeX bundle against papers/bundle.lock, or
# writes the lock from those files. `scripts/build-papers.sh` runs it after Tectonic has built every paper.
#
# Tectonic stores a bundle's files in `<data-dir>/<digest>/`, where the digest is the bundle's own `SHA256SUM`. The
# check fails in each of these cases:
#
# - The data directory holds a directory for another digest. The bundle's URL then served another bundle, whose files
#   the lock does not cover. The script exits 3.
# - The directory for the expected digest is missing or empty. Tectonic then read no file from the bundle. The script
#   exits 3.
# - A file in that directory is missing from the lock. The script exits 1, since a new package's files need a new lock.
# - A file in that directory has another SHA-256 than the lock gives it. The TeX Live 2022 bundle never changes, so the
#   bundle or the cache served other content for a pinned file. The script exits 2, and a new lock is not the fix.
#
# A file that the lock lists but the build did not read passes, because papers that load fewer packages read fewer
# files.
#
# With `--write`, the script makes the same checks, except that a file missing from the lock passes. It then writes the
# lock from the files, sorted by name. A file whose SHA-256 differs from the lock's still fails with status 2. The
# script then leaves the lock as it is, so a new lock never takes in altered content for a pinned file.
#
# Needs bash, comm, sort and sha256sum or shasum.
#
# Usage: scripts/check-papers-bundle.sh [--write] <data-dir> <digest> <lock>
set -euo pipefail

usage="usage: check-papers-bundle.sh [--write] <data-dir> <digest> <lock>"
write=false
if [[ "${1:-}" == --write ]]; then
  write=true
  shift
fi
data="${1:?$usage}"
digest="${2:?$usage}"
lock="${3:?$usage}"
sha256() { if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi; }

# The bundle's files sit directly in the digest's directory, and a file's name may start with a dot.
shopt -s nullglob dotglob
for found in "$data"/*/; do
  if [[ "$(basename "$found")" != "$digest" ]]; then
    echo "check-papers-bundle: the bundle's URL served a bundle with digest $(basename "$found"), not $digest" >&2
    exit 3
  fi
done
files=("$data/$digest"/*)
if (( ${#files[@]} == 0 )); then
  echo "check-papers-bundle: Tectonic read no file from the bundle with digest $digest" >&2
  exit 3
fi

# Each file read from the bundle, with its SHA-256, in the form that sha256sum writes, sorted by name.
read_files="$(cd "$data/$digest" && sha256 -- * | LC_ALL=C sort -k2)"
# `pinned` is the lock that the read files are compared with. When `--write` creates the lock, it compares them with an
# empty one.
pinned="$lock"
if $write && [[ ! -e "$lock" ]]; then
  pinned=/dev/null
fi
# The read files whose hash and name do not appear together in the lock. Each one is either altered or unlisted.
unlocked="$(LC_ALL=C comm -23 <(printf '%s\n' "$read_files" | LC_ALL=C sort) <(LC_ALL=C sort "$pinned"))"
locked_names="$(cut -d' ' -f3- "$pinned" | LC_ALL=C sort)"
altered="$(cut -d' ' -f3- <<<"$unlocked" | LC_ALL=C sort | LC_ALL=C comm -12 - <(printf '%s\n' "$locked_names"))"
unlisted="$(cut -d' ' -f3- <<<"$unlocked" | LC_ALL=C sort | LC_ALL=C comm -23 - <(printf '%s\n' "$locked_names"))"
if [[ -n "$altered" ]]; then
  echo "check-papers-bundle: these bundle files differ from the SHA-256 that $lock pins:" >&2
  printf '%s\n' "$altered" >&2
  echo "check-papers-bundle: the bundle or the cache served other content for a pinned file," \
    "so do not rewrite the lock" >&2
  exit 2
fi
if $write; then
  printf '%s\n' "$read_files" > "$lock"
  echo "check-papers-bundle: wrote $lock with $(wc -l < "$lock" | tr -d ' ') files"
  exit 0
fi
[[ -n "$unlisted" ]] || exit 0
echo "check-papers-bundle: these bundle files are missing from $lock:" >&2
printf '%s\n' "$unlisted" >&2
exit 1
