#!/usr/bin/env bash
# Checks the watcher image by running it, with no network. <watcher-dir> holds the image's archive,
# `engine-watcher.tar`, and its digest, `engine-watcher.digest`, as scripts/build-watcher-image.sh writes them. The
# script:
#   1. loads the image;
#   2. runs `engine watch --check` in it, on a short config of <deployment>, three providers and a Critical route.
#      The check must build the whole config from the release configurations in the image. It must print the chain
#      and vault that config/release/<deployment>.toml in this checkout specifies. It must also print the status key's
#      pair, which it makes in the short config's data directory, `data`, and say that it serves no status;
#   3. checks that the image's `engine` rejects `--allow-mock`, which only a production build does.
#
# Passes with `PASS: the watcher image builds <deployment>'s config and rejects --allow-mock`. It removes the image it
# loaded when it exits.
#
# Needs Docker, which runs the image for linux/amd64, and Python 3.11 or later, for tomllib.
#
# Usage: scripts/check-watcher-image.sh <watcher-dir> <deployment>
set -euo pipefail
dir=${1:?usage: check-watcher-image.sh <watcher-dir> <deployment>}
deployment=${2:?usage: check-watcher-image.sh <watcher-dir> <deployment>}
dir=$(cd "$dir" && pwd)
cd "$(dirname "$0")/.."
# The line `--check` prints for the deployment's chain and vault.
deployed=$(python3 -I -c 'import sys, tomllib
custody = tomllib.load(open(sys.argv[1], "rb"))["custody"]
print("chain %d, vault %s" % (custody["chain_id"], custody["vault"]))' "config/release/$deployment.toml")
work=$(mktemp -d)

# The archive names its image `engine-watcher`, so `docker load` prints that name, or the image's ID for an archive
# that names none. The script runs the image by whichever `docker load` prints.
loaded=$(docker load -q -i "$dir/engine-watcher.tar" | sed -n 's/^Loaded image ID: //p; s/^Loaded image: //p' | tail -n 1)
[[ -n "$loaded" ]] || { echo "check-watcher-image: docker load printed no image" >&2; exit 1; }
trap 'docker image rm "$loaded" > /dev/null 2>&1 || true; rm -rf "$work"' EXIT
echo "==> 1. the image $(cat "$dir/engine-watcher.digest"), loaded as $loaded"

echo "==> 2. the whole config, built from a short config over the image's release configurations"
cat > "$work/watcher.toml" <<TOML
deployment = "$deployment"
providers = [
  { name = "a", rpc_url = "https://a.example.invalid/rpc" },
  { name = "b", rpc_url = "https://b.example.invalid/rpc" },
  { name = "c", rpc_url = "https://c.example.invalid/rpc" },
]
[alerts]
critical = { url_env = "WATCH_CRITICAL_URL" }
TOML
# The directory is writable, since the check makes the status key in its data directory.
run() {
  docker run --rm --platform linux/amd64 --network none --user "$(id -u):$(id -g)" -v "$work:/watch" \
    -e WATCH_CRITICAL_URL=https://hooks.example.invalid/critical "$loaded" "$@"
}
checked=$(run --check)
echo "$checked"
grep -qxF "$deployed" <<< "$checked" || { echo "the check does not name $deployment's $deployed" >&2; exit 1; }
grep -qE '^status key: address 0x[0-9a-f]{40}, pq_key_id 0x[0-9a-f]{64}$' <<< "$checked" \
  || { echo "the check prints no status key" >&2; exit 1; }
grep -qxF "status: not served" <<< "$checked" || { echo "the check does not say the status is not served" >&2; exit 1; }
[[ -s "$work/data/status-key.json" ]] || { echo "the check made no status key in the data directory" >&2; exit 1; }

echo "==> 3. a production build's refusal of --allow-mock"
if refused=$(run --check --allow-mock 2>&1); then
  echo "the image's engine took --allow-mock: it is not a production build" >&2
  exit 1
fi
grep -qF -- "--allow-mock is refused in a production build" <<< "$refused" \
  || { echo "the image refused --allow-mock otherwise: $refused" >&2; exit 1; }

echo "PASS: the watcher image builds $deployment's config and rejects --allow-mock"
