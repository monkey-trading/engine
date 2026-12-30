#!/usr/bin/env bash
# Tests the input checks of the protocol papers' build, with no network and no TeX engine.
#
# The first cases run `scripts/check-papers-bundle.sh` on bundle caches built in a temporary directory. They check that
# a cache matching the lock passes, and that `--write` writes a lock that then passes. They check the status with which
# each of these fails: an altered file, an unlisted file, a directory for another digest and an empty cache. They also
# check that `--write` rejects an altered pinned file and leaves the lock as it is.
#
# The last cases run `scripts/build-papers.sh` from a copy of the scripts in a temporary tree. A stub `curl` serves an
# archive whose SHA-256 is wrong, which the build must reject. A stub Tectonic writes known bundle files and PDFs, so
# the build's lock handling runs without a real engine:
#
# - a cache holding a stale file from an earlier build is emptied, and the build passes on the fresh cache;
# - an unlisted file fails the build, on a fresh cache, and on a warm one after the build empties it and builds again;
# - a pinned file with another SHA-256 fails the build, without the advice to rewrite the lock;
# - `--update-lock` fails on a pinned file with another SHA-256, and leaves the lock as it is;
# - a bundle with another digest fails the build, without the advice to rewrite the lock;
# - `--update-lock` empties a warm cache, and writes the lock from the files that the stub read.
#
# Prints one line per case and exits 1 if any case fails. Runs on Linux on x86_64 and macOS on Apple silicon, the
# platforms for which `scripts/build-papers.sh` pins Tectonic. Needs bash, comm, sort, tar and sha256sum or shasum.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
check="$root/scripts/check-papers-bundle.sh"
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
failed=0
pass() { echo "ok   $1"; }
fail() { echo "FAIL $1"; failed=1; }
sha256() { if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi; }

# expect <name> <expected exit> <expected text in the output, or nothing> <command>...
expect() {
  local name=$1 want=$2 text=$3 got=0; shift 3
  "$@" > "$tmp/out" 2>&1 || got=$?
  if [[ "$got" == "$want" ]] && { [[ -z "$text" ]] || grep -qF -- "$text" "$tmp/out"; }; then
    pass "$name"
  else
    fail "$name (exit $got)"; sed 's/^/     /' "$tmp/out"
  fi
}

# The first cases use a bundle cache with two files under the digest `d1`, and a lock written from it.
digest=d1
data="$tmp/cache/data"
mkdir -p "$data/$digest"
printf 'one\n' > "$data/$digest/a.sty"
printf 'two\n' > "$data/$digest/.b.cfg"
lock="$tmp/bundle.lock"
expect "--write writes the lock" 0 "wrote $lock with 2 files" "$check" --write "$data" "$digest" "$lock"
if [[ "$(cut -d' ' -f3 "$lock" | xargs)" == ".b.cfg a.sty" ]]; then
  pass "the lock lists every file, sorted by name"
else
  fail "the lock lists every file, sorted by name"; cat "$lock"
fi
expect "a cache that matches the lock passes" 0 "" "$check" "$data" "$digest" "$lock"
printf '%s  never-read.sty\n' "$(printf 'x' | sha256 | cut -d' ' -f1)" >> "$lock"
expect "a file the lock lists but the build did not read passes" 0 "" "$check" "$data" "$digest" "$lock"
printf 'altered\n' > "$data/$digest/a.sty"
expect "an altered file fails with its own status" 2 "do not rewrite the lock" "$check" "$data" "$digest" "$lock"
before=$(cat "$lock")
expect "--write rejects an altered file" 2 "do not rewrite the lock" "$check" --write "$data" "$digest" "$lock"
if [[ "$(cat "$lock")" == "$before" ]]; then pass "--write leaves the lock as it is"; else
  fail "--write leaves the lock as it is"; fi
printf 'one\n' > "$data/$digest/a.sty"
printf 'three\n' > "$data/$digest/extra.sty"
expect "an unlisted file fails" 1 "missing from $lock" "$check" "$data" "$digest" "$lock"
rm "$data/$digest/extra.sty"
mkdir "$data/d2"
expect "a directory for another digest fails with its own status" 3 "digest d2, not d1" \
  "$check" "$data" "$digest" "$lock"
rmdir "$data/d2"
expect "a missing cache fails with its own status" 3 "read no file" "$check" "$tmp/none" "$digest" "$lock"
mkdir -p "$tmp/empty/$digest"
expect "an empty cache fails with its own status" 3 "read no file" "$check" "$tmp/empty" "$digest" "$lock"

# The last cases copy the build's scripts into a temporary tree. The build then uses the tree's `target/` and
# `papers/`, and never the repository's cache or lock.
tree="$tmp/tree"
mkdir -p "$tree/scripts" "$tree/image" "$tree/papers/shared" "$tree/papers/whitepaper" "$tree/papers/specification"
cp "$root/scripts/build-papers.sh" "$root/scripts/check-papers-bundle.sh" "$tree/scripts/"
cp "$root/image/retry" "$tree/image/"
touch "$tree/papers/whitepaper/whitepaper.tex" "$tree/papers/specification/specification.tex"
pinned_digest=$(sed -n 's/^bundle_digest=//p' "$root/scripts/build-papers.sh")
pinned_sha=$(sed -n "/$(uname -s)-$(uname -m))/,/;;/p" "$root/scripts/build-papers.sh" \
  | sed -n 's/.*sha256=\([0-9a-f]*\).*/\1/p')
[[ -n "$pinned_digest" && -n "$pinned_sha" ]] || { echo "FAIL the build script's pins could not be read"; exit 1; }
export SOURCE_DATE_EPOCH=0

# This stub curl writes an archive of the wrong content wherever `-o` points.
mkdir -p "$tmp/bin"
cat > "$tmp/bin/curl" <<'EOF'
#!/usr/bin/env bash
while [[ $# -gt 0 ]]; do if [[ "$1" == -o ]]; then printf 'not tectonic' > "$2"; fi; shift; done
EOF
chmod +x "$tmp/bin/curl"
expect "an archive with the wrong SHA-256 fails" 1 "Tectonic's SHA-256 is" \
  env PATH="$tmp/bin:$PATH" "$tree/scripts/build-papers.sh" "$tmp/out-archive"
if [[ ! -e "$tree/target/papers/tectonic/tectonic" ]]; then pass "the rejected archive is not unpacked"; else
  fail "the rejected archive is not unpacked"; fi

# This stub Tectonic is installed as if downloaded. It stores `a.sty` under the pinned digest in its cache. When
# `STUB_EXTRA` is set, it also stores `extra.sty` there. It writes each PDF under its input file's name, in the
# directory that `--outdir` gives.
mkdir -p "$tree/target/papers/tectonic"
cat > "$tree/target/papers/tectonic/tectonic" <<'EOF'
#!/usr/bin/env bash
outdir="" input=""
while [[ $# -gt 0 ]]; do
  case "$1" in --outdir) outdir=$2; shift ;; --bundle|--chatter|-Z) shift ;; *) input=$1 ;; esac
  shift
done
bundle="$TECTONIC_CACHE_DIR/bundles/data/$STUB_DIGEST"
mkdir -p "$bundle"
printf 'one\n' > "$bundle/a.sty"
[[ -z "${STUB_EXTRA:-}" ]] || printf 'three\n' > "$bundle/extra.sty"
name=$(basename "$input" .tex)
printf 'pdf of %s\n' "$name" > "$outdir/$name.pdf"
EOF
chmod +x "$tree/target/papers/tectonic/tectonic"
echo "$pinned_sha" > "$tree/target/papers/tectonic/.sha256"
export STUB_DIGEST="$pinned_digest"
printf '%s  a.sty\n' "$(printf 'one\n' | sha256 | cut -d' ' -f1)" > "$tree/papers/bundle.lock"

mkdir -p "$tree/target/papers/cache/bundles/data/$pinned_digest"
printf 'old\n' > "$tree/target/papers/cache/bundles/data/$pinned_digest/stale.sty"
expect "a stale cache is emptied and the build passes on a fresh one" 0 "built again" \
  "$tree/scripts/build-papers.sh" "$tmp/out-stale"
if [[ ! -e "$tree/target/papers/cache/bundles/data/$pinned_digest/stale.sty" ]]; then
  pass "the stale file is gone"
else
  fail "the stale file is gone"
fi
if (cd "$tmp/out-stale" && sha256 -c SHA256SUMS > /dev/null); then pass "the build writes the PDFs' sums"; else
  fail "the build writes the PDFs' sums"; fi

expect "an unlisted file on a warm cache fails the build after it is built again" 1 "built again" \
  env STUB_EXTRA=1 "$tree/scripts/build-papers.sh" "$tmp/out-warm"
advice=$(grep -nF -- "--update-lock" "$tmp/out" | cut -d: -f1)
again=$(grep -nF "built again" "$tmp/out" | cut -d: -f1)
if [[ "$advice" =~ ^[0-9]+$ && "$again" =~ ^[0-9]+$ ]] && (( advice > again )); then
  pass "the warm cache's failure advises --update-lock once, after it builds again"
else
  fail "the warm cache's failure advises --update-lock once, after it builds again"
fi

rm -rf "$tree/target/papers/cache"
expect "an unlisted file on a fresh cache fails the build" 1 "--update-lock" \
  env STUB_EXTRA=1 "$tree/scripts/build-papers.sh" "$tmp/out-unlisted"
if ! grep -qF "built again" "$tmp/out"; then pass "a fresh cache's failure does not build again"; else
  fail "a fresh cache's failure does not build again"; fi

good_lock=$(cat "$tree/papers/bundle.lock")
printf '%s  a.sty\n' "$(printf 'other\n' | sha256 | cut -d' ' -f1)" > "$tree/papers/bundle.lock"
rm -rf "$tree/target/papers/cache"
expect "a pinned file with another SHA-256 fails the build" 1 "do not rewrite the lock" \
  "$tree/scripts/build-papers.sh" "$tmp/out-altered"
if ! grep -qF -- "--update-lock" "$tmp/out"; then pass "an altered file's failure does not advise --update-lock"; else
  fail "an altered file's failure does not advise --update-lock"; fi
altered_lock=$(cat "$tree/papers/bundle.lock")
expect "--update-lock fails on a pinned file with another SHA-256" 2 "do not rewrite the lock" \
  env STUB_EXTRA=1 "$tree/scripts/build-papers.sh" --update-lock "$tmp/out-update-altered"
if [[ "$(cat "$tree/papers/bundle.lock")" == "$altered_lock" ]]; then
  pass "--update-lock leaves the lock as it is"
else
  fail "--update-lock leaves the lock as it is"
fi
printf '%s\n' "$good_lock" > "$tree/papers/bundle.lock"

rm -rf "$tree/target/papers/cache"
expect "a bundle with another digest fails the build" 1 "not $pinned_digest" \
  env STUB_DIGEST=other "$tree/scripts/build-papers.sh" "$tmp/out-digest"
if ! grep -qF -- "--update-lock" "$tmp/out"; then pass "another digest's failure does not advise --update-lock"; else
  fail "another digest's failure does not advise --update-lock"; fi

mkdir -p "$tree/target/papers/cache/bundles/data/$pinned_digest"
printf 'old\n' > "$tree/target/papers/cache/bundles/data/$pinned_digest/stale.sty"
expect "--update-lock writes the lock from the files the build read" 0 "with 2 files" \
  env STUB_EXTRA=1 "$tree/scripts/build-papers.sh" --update-lock "$tmp/out-update"
if [[ "$(cut -d' ' -f3 "$tree/papers/bundle.lock" | xargs)" == "a.sty extra.sty" ]]; then
  pass "the new lock lists the files the build read, and no stale file"; else
  fail "the new lock lists the files the build read, and no stale file"; fi
expect "the build passes against the new lock" 0 "" env STUB_EXTRA=1 "$tree/scripts/build-papers.sh" "$tmp/out-after"

exit "$failed"
