#!/usr/bin/env bash
# Builds the protocol papers in papers/ into PDFs. Each paper `papers/<name>/<name>.tex` becomes `<out-dir>/<name>.pdf`,
# and `<out-dir>/SHA256SUMS` lists the SHA-256 of every PDF.
#
# The build is reproducible. A commit builds to the same bytes from any checkout path, on Linux on x86_64 and on macOS
# on Apple silicon. CI builds the papers twice, from two checkouts at different paths, and fails if the two builds
# differ by a byte. Four inputs are pinned:
#
# - The TeX engine is Tectonic, at the release below. Its archive downloads once into target/papers, and the script
#   checks the archive against its SHA-256 before it unpacks it.
# - Tectonic downloads the TeX Live files that a paper reads, one at a time, from a bundle into a cache under
#   target/papers. The bundle is TeX Live 2022's, at a fixed URL, and its own digest must be the one below.
# - Every file that the build reads from the bundle must have the SHA-256 that papers/bundle.lock gives it.
#   `scripts/check-papers-bundle.sh` makes that check. A paper that loads a new package therefore fails the build until
#   `--update-lock` writes a new lock.
# - The build date is the commit's time, unless the caller sets SOURCE_DATE_EPOCH. Tectonic's deterministic mode
#   writes that date into each PDF, derives the PDF's identifier from fixed inputs, and hides the checkout's path.
#
# The cache persists between builds, so it can hold files that an earlier version of the papers read. When the lock
# check fails on a cache that an earlier build filled, the script empties the cache and builds once more. Only a
# failure on a fresh cache fails the build.
#
# Tectonic is pinned for Linux on x86_64 and macOS on Apple silicon only. A release builds its papers on Linux.
#
# `--update-lock` empties the cache, builds every paper, and writes papers/bundle.lock from the files that the build
# read. It fails and leaves the lock as it is when a file the lock pins has another SHA-256. Review the lock's diff
# before committing it, because each line of the lock makes a bundle file trusted.
#
# Needs bash, curl, tar, git and sha256sum or shasum. The out-dir must be new or empty.
#
# Usage: scripts/build-papers.sh [--update-lock] <out-dir>
set -euo pipefail

tectonic_version=0.17.0
bundle_url=https://data1b.fullyjustified.net/tlextras-2022.0r0.tar
# The digest in the bundle's `SHA256SUM` file. Tectonic names its cache directory for the bundle after this digest.
bundle_digest=6ffe055852f8faf66c0acbe1a7fb27f87b869a90bad1204f3bf4d9683f597c7c
papers=(whitepaper specification)

root="$(cd "$(dirname "$0")/.." && pwd)"
update_lock=false
if [[ "${1:-}" == --update-lock ]]; then
  update_lock=true
  shift
fi
out="${1:?usage: build-papers.sh [--update-lock] <out-dir>}"
if [[ -e "$out" && -n "$(ls -A "$out")" ]]; then
  echo "build-papers: $out is not empty: the papers go into a new or empty directory" >&2
  exit 1
fi

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64)
    archive=tectonic-$tectonic_version-x86_64-unknown-linux-musl.tar.gz
    sha256=8533d07f9ccbd7a65824b9e0459041bca34af1eb33daba48f59215593753a3b7 ;;
  Darwin-arm64)
    archive=tectonic-$tectonic_version-aarch64-apple-darwin.tar.gz
    sha256=a3f1cac7c5678f01661a92212f58480ae3b0634115d880dbc59e2953ded45667 ;;
  *) echo "build-papers: Tectonic is pinned for Linux on x86_64 and macOS on Apple silicon only" >&2; exit 1 ;;
esac
digest() { if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi; }

tool_dir="$root/target/papers/tectonic"
tectonic="$tool_dir/tectonic"
if [[ "$(cat "$tool_dir/.sha256" 2>/dev/null)" != "$sha256" ]]; then
  rm -rf "$tool_dir"
  mkdir -p "$tool_dir"
  # A stalled transfer fails after 60 seconds below 1,000 bytes a second, so `retry` can try again.
  "$root/image/retry" curl -fsSL --connect-timeout 30 --speed-limit 1000 --speed-time 60 -o "$tool_dir/$archive" \
    "https://github.com/tectonic-typesetting/tectonic/releases/download/tectonic%40$tectonic_version/$archive"
  got="$(digest "$tool_dir/$archive" | cut -d' ' -f1)"
  [[ "$got" == "$sha256" ]] || { echo "build-papers: Tectonic's SHA-256 is $got, not $sha256" >&2; exit 1; }
  tar -xzf "$tool_dir/$archive" -C "$tool_dir" tectonic
  rm "$tool_dir/$archive"
  echo "$sha256" > "$tool_dir/.sha256"
fi

if [[ -z "${SOURCE_DATE_EPOCH:-}" ]]; then
  SOURCE_DATE_EPOCH="$(git -C "$root" log -1 --format=%ct)"
fi
export SOURCE_DATE_EPOCH
cache="$root/target/papers/cache"
export TECTONIC_CACHE_DIR="$cache"
lock="$root/papers/bundle.lock"

build() {
  mkdir -p "$out"
  for paper in "${papers[@]}"; do
    "$tectonic" --chatter minimal --bundle "$bundle_url" -Z deterministic-mode -Z search-path="$root/papers/shared" \
      --outdir "$out" "$root/papers/$paper/$paper.tex"
  done
}

fresh=false
if $update_lock || [[ ! -d "$cache" ]]; then
  rm -rf "$cache"
  fresh=true
fi
# Checks the files the build read against the lock, and sets `status` to the check's exit status:
# - 1 for a file the lock lacks;
# - 2 for a file whose SHA-256 differs from the lock's;
# - 3 for a bundle with another digest, or a cache that holds no file.
check() {
  status=0
  "$root/scripts/check-papers-bundle.sh" "$cache/bundles/data" "$bundle_digest" "$lock" || status=$?
}

build
if $update_lock; then
  "$root/scripts/check-papers-bundle.sh" --write "$cache/bundles/data" "$bundle_digest" "$lock"
else
  check
  if (( status != 0 )) && ! $fresh; then
    echo "build-papers: the cache may hold files from an earlier build, so it is emptied and the papers built again" >&2
    rm -rf "$cache"
    build
    check
  fi
  if (( status != 0 )); then
    # Only a file the lock lacks is one that a new lock can take in.
    if (( status == 1 )); then
      echo "build-papers: after a package change, run scripts/build-papers.sh --update-lock," \
        "and review the lock's diff" >&2
    fi
    exit 1
  fi
fi

(cd "$out" && digest "${papers[@]/%/.pdf}" > SHA256SUMS)
cat "$out/SHA256SUMS"
