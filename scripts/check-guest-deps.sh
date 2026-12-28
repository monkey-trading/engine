#!/usr/bin/env bash
# Holds the replay dispute's guest (guest/program) to the trading server's engine-core: engine-core's dependency tree in
# the guest's own lockfile, on every platform, is the workspace's, package for package and version for version, but for
# sha3, which the guest takes from SP1's patches alone, so the guest runs the release's engine-core on the release's
# dependencies. CI's guest job runs it; after a change to the workspace's Cargo.lock, seed the guest's from it
# (`cp Cargo.lock guest/program/Cargo.lock`, then `cargo fetch` and `cargo update -p sha3@<version> --precise
# <the patch's version>` in guest/program) and run it again. Needs cargo.
#
# Usage: scripts/check-guest-deps.sh
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
tree() {
  cargo tree --manifest-path "$1" --locked -p engine-core -e normal --prefix none --target all | sed 's/ (\*)$//' | sort -u
}
workspace="$(tree "$root/Cargo.toml")"
guest="$(tree "$root/guest/program/Cargo.toml")"
if ! diff <(grep -v '^sha3 v' <<<"$workspace") <(grep -v '^sha3 v' <<<"$guest"); then
  echo "check-guest-deps: engine-core's dependencies in guest/program/Cargo.lock differ from the workspace's" >&2
  exit 1
fi
unpatched="$(grep '^sha3 v' <<<"$guest" | grep -v 'github.com/sp1-patches/RustCrypto-hashes' || true)"
if [[ -n "$unpatched" ]]; then
  echo "check-guest-deps: the guest takes sha3 from outside SP1's patches: $unpatched" >&2
  exit 1
fi
echo "check-guest-deps: engine-core's dependencies in the guest are the workspace's, sha3 from SP1's patches"
