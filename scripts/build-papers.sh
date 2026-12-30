#!/usr/bin/env bash
# Builds the protocol papers in papers/ into PDFs. Each paper `papers/<name>/<name>.tex` becomes `<out-dir>/<name>.pdf`,
# and `<out-dir>/SHA256SUMS` lists the SHA-256 of every PDF.
#
# The build is reproducible: a commit builds to the same bytes from any checkout path. CI builds the papers twice, from
# two checkouts at different paths, and fails if the two builds differ by a byte. Four inputs are pinned:
#
# - The TeX engine is Tectonic, at the release below. Its archive downloads once into target/papers and is checked
#   against its SHA-256.
# - Tectonic reads the TeX Live files that a paper needs from a bundle, which it downloads file by file into a cache
#   under target/papers. The bundle is TeX Live 2022's, at a fixed URL, and its own digest must be the one below.
# - Every file that the build reads from the bundle must have the SHA-256 that papers/bundle.lock gives it. A file that
#   the lock does not list fails the build, so a new package needs a new lock, which `--update-lock` writes.
# - The build date is the commit's time, unless the caller sets SOURCE_DATE_EPOCH. Tectonic's deterministic mode
#   writes that date into each PDF, derives the PDF's identifier from fixed inputs, and hides the checkout's path.
#
# Tectonic is pinned for Linux on x86_64 and macOS on Apple silicon only. A release builds its papers on Linux.
#
# `--update-lock` empties the cache, builds every paper, and writes papers/bundle.lock from the files the build read.
# Review the lock's diff before committing it, since the lock is what makes the bundle's files trusted.
#
# Needs bash, curl, tar, git and sha256sum or shasum. The out-dir must be new or empty.
#
# Usage: scripts/build-papers.sh [--update-lock] <out-dir>
set -euo pipefail

tectonic_version=0.17.0
bundle_url=https://data1b.fullyjustified.net/tlextras-2022.0r0.tar
# The bundle's `SHA256SUM` file, which Tectonic reads to name its cache directory for the bundle.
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
  "$root/image/retry" curl -fsSL -o "$tool_dir/$archive" \
    "https://github.com/tectonic-typesetting/tectonic/releases/download/tectonic%40$tectonic_version/$archive"
  got="$(digest "$tool_dir/$archive" | cut -d' ' -f1)"
  [[ "$got" == "$sha256" ]] || { echo "build-papers: Tectonic's SHA-256 is $got, not $sha256" >&2; exit 1; }
  tar -xzf "$tool_dir/$archive" -C "$tool_dir" tectonic
  rm "$tool_dir/$archive"
  echo "$sha256" > "$tool_dir/.sha256"
fi

cache="$root/target/papers/cache"
if $update_lock; then
  rm -rf "$cache"
fi
export TECTONIC_CACHE_DIR="$cache"
if [[ -z "${SOURCE_DATE_EPOCH:-}" ]]; then
  SOURCE_DATE_EPOCH="$(git -C "$root" log -1 --format=%ct)"
fi
export SOURCE_DATE_EPOCH

mkdir -p "$out"
for paper in "${papers[@]}"; do
  "$tectonic" --chatter minimal --bundle "$bundle_url" -Z deterministic-mode -Z search-path="$root/papers/shared" \
    --outdir "$out" "$root/papers/$paper/$paper.tex"
done

# Tectonic keeps each bundle's files in a directory named after the bundle's digest. Another directory there means
# that the URL served another bundle, whose files the lock does not cover. The bundle's files sit directly in that
# directory, and a name may start with a dot.
shopt -s nullglob dotglob
data="$cache/bundles/data"
for found in "$data"/*/; do
  if [[ "$(basename "$found")" != "$bundle_digest" ]]; then
    echo "build-papers: $bundle_url served a bundle with digest $(basename "$found"), not $bundle_digest" >&2
    exit 1
  fi
done
[[ -d "$data/$bundle_digest" ]] || { echo "build-papers: Tectonic read no file from the bundle" >&2; exit 1; }

# Each file the build read from the bundle, with its SHA-256, in the form that sha256sum writes, sorted by name.
read_files="$(cd "$data/$bundle_digest" && digest -- * | LC_ALL=C sort -k2)"
lock="$root/papers/bundle.lock"
if $update_lock; then
  printf '%s\n' "$read_files" > "$lock"
  echo "build-papers: wrote $lock with $(wc -l < "$lock" | tr -d ' ') files"
else
  unlocked="$(LC_ALL=C comm -23 <(printf '%s\n' "$read_files" | LC_ALL=C sort) <(LC_ALL=C sort "$lock"))"
  if [[ -n "$unlocked" ]]; then
    echo "build-papers: these bundle files are missing from papers/bundle.lock, or differ from it:" >&2
    printf '%s\n' "$unlocked" >&2
    echo "build-papers: after a package change, run scripts/build-papers.sh --update-lock and review the lock's diff" >&2
    exit 1
  fi
fi

(cd "$out" && digest "${papers[@]/%/.pdf}" > SHA256SUMS)
cat "$out/SHA256SUMS"
