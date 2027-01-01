#!/usr/bin/env bash
# Holds the dependencies of the replay dispute guest, `guest/program`, to those of the trading server. The script
# compares the normal dependencies of `engine-core`, for every platform, in two places: the workspace's `Cargo.lock`
# and the guest's own lockfile, `guest/program/Cargo.lock`. The two trees must list the same packages at the same
# versions, except for `sha3`. The guest takes `sha3` from SP1's patches alone, and the script fails when the guest's
# `sha3` comes from anywhere else. The guest therefore runs the release's `engine-core` on the release's dependencies.
#
# CI's guest job runs this script. After a change to the workspace's `Cargo.lock`, seed the guest's lockfile from it
# with `cp Cargo.lock guest/program/Cargo.lock`. Then run `cargo fetch` in `guest/program`, and run
# `cargo update -p sha3@<version> --precise <the patch's version>` there. Then run this script again.
#
# Needs cargo.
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
