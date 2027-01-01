#!/usr/bin/env bash
# Runs the scenario that delivers production secrets into the attested enclave, under the mock TEE.
#
# The mock TEE's quotes prove nothing, and its sealing is a public stand-in that is labelled as one. Every value in this
# scenario is an obviously fake `FAKE-…` string. A node runs on the chain of `config/anvil.toml`. Its config sets three
# RPC provider keys and two alert webhook URLs as delivered secrets. It also sets a vendor key that no bundle ever
# holds. The environment holds decoys for values that the config does not read from the environment. The scenario checks
# the following:
#
# 1. With nothing sealed, the node holds and serves only its delivery listener.
# 2. Three kinds of delivery are rejected. The first bundle is for another release or config. The operator did not sign
#    the second. The operator signed the third with the ECDSA half of its key alone, and the delivery is rejected because
#    the config also contains the operator's ML-DSA-65 key.
# 3. The bundle is encrypted to the node's attested one-time key and delivered. The node goes on starting. A deposit
#    credits through the keyed providers, and the webhook receives a page.
# 4. A restart opens the sealed bundle with no delivery. The keyed providers and the webhook are in use again.
# 5. A rotation that reaches the running node is sealed at once, and the node says that it needs a restart. What runs
#    keeps its keys until then. After the restart, only the new key and the new webhook are used.
# 6. The attested version shows a host's older sealed copy, and a new delivery repairs it. A sealed file that
#    cannot be opened raises an alert and holds the node until the operator delivers again.
#
# The scenario passes when each of those holds, the log replays, and no value appears in the node's logs, its public log,
# its other data, its metrics or a page.
#
# Needs anvil, forge, cast, curl, jq, and python3, and the contract dependencies, which `forge soldeer install` in
# `contracts/` installs. The scenario runs on private temporary data and its own free ports, with no real secret. A
# synthetic signed access source clears the deposits, in the same way as in the vault deposit scenario.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
# The decoy value that the environment holds for settings that the config does not read from it.
decoy=FAKE-environment-decoy
mkdir -p "$work/operator" "$work/stand-ins"
# Anvil's default test mnemonic. Account 0 deploys, account 1 trades, and account 2 funds the timelock's deployment.
mnemonic="test test test test test test test test test test test junk"
key() { cast wallet private-key --mnemonic "$mnemonic" --mnemonic-index "$1"; }
deployer_key="$(key 0)"
trader_key="$(key 1)"
house_key="$(key 2)"
trader="$(cast wallet address --private-key "$trader_key" | tr '[:upper:]' '[:lower:]')"
usdc_units=1000000
digest="$(printf '5a%.0s' $(seq 1 48))"
node_pid=""
access_fixture_pid=""
pids=()

read -r anvil_port api_port metrics_port listen_port hook_port rpc_a rpc_b rpc_c ACCESS_SOURCE_PORT <<< "$(python3 -I - <<'PY'
import socket
probes = [socket.socket() for _ in range(9)]
for probe in probes:
    probe.bind(("127.0.0.1", 0))
print(*(probe.getsockname()[1] for probe in probes))
PY
)"
rpc="http://127.0.0.1:$anvil_port"
api="https://127.0.0.1:$api_port"

export ACCESS_SOURCE_PORT

cleanup() {
  [[ -n "$node_pid" ]] && kill "$node_pid" 2>/dev/null || true
  [[ -n "$access_fixture_pid" ]] && kill "$access_fixture_pid" 2>/dev/null || true
  for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done
  if [[ -n "${SCENARIO_LOG_DIR:-}" ]]; then
    mkdir -p "$SCENARIO_LOG_DIR"
    cp "$work"/*.log "$SCENARIO_LOG_DIR/" 2>/dev/null || true
  fi
  rm -rf "$work"
}
trap cleanup EXIT

step() { echo "==> $*"; }
fail() {
  echo "FAIL: $*" >&2
  [[ -f "$work/node.log" ]] && grep -vE ' (TRACE|DEBUG) ' "$work/node.log" | tail -n 40 >&2
  exit 1
}

# Polls the shell function `$1` until it prints `$2`, for up to 40 seconds.
wait_for() {
  local got=""
  for _ in $(seq 1 200); do
    got="$("$1")"
    [[ "$got" == "$2" ]] && return 0
    sleep 0.2
  done
  fail "$1: expected $2, got $got"
}

trader_balance() { curl -sk "$api/v1/accounts/$trader" | jq -r '.balance // "none"'; }
pending_deposits() { curl -sf "http://127.0.0.1:$metrics_port/metrics" | awk '$1 == "engine_access_pending_deposits" { print $2 }'; }
secret_missing_alerts() { grep -c 'ERROR.*alert="secret_missing"' "$work/node.log" || true; }
health() { curl -sk -o /dev/null -w '%{http_code}' "$api/v1/health" || true; }
mine() { cast rpc anvil_mine "$(printf '0x%x' "$1")" --rpc-url "$rpc" >/dev/null; }
# Sends a transaction with `cast send` and fails unless its status is 0x1. A mined receipt makes `cast` exit 0
# whether the call took effect or reverted, so the script reads the status.
send() {
  local out
  out="$(cast send "$@" --rpc-url "$rpc" --json)" || fail "cast send $1 $2 failed"
  [[ "$(jq -r .status <<<"$out")" == 0x1 ]] || fail "cast send $1 $2 reverted in $(jq -r .transactionHash <<<"$out")"
}
deposit() { send "$vault" "deposit(uint256)" $(($1 * usdc_units)) --private-key "$trader_key"; mine 3; }

# Prints the pages that the webhook stand-in received at the path `/hooks/$1`, as `<alert> <status>` lines.
pages() { jq -r --arg path "/hooks/$1" 'select(.path == $path) | "\(.body.alert) \(.body.status)"' "$work/stand-ins/pages.jsonl" 2>/dev/null || true; }
paged() { pages "$hook_path" | grep -cx "$page" || true; }
wait_for_page() {
  hook_path="$1" page="$2"
  for _ in $(seq 1 200); do
    [[ "$(paged)" != 0 ]] && return 0
    sleep 0.2
  done
  fail "$1 was never paged $2: $(pages "$1" | tr '\n' ';')"
}

# Starts the node in the background, with the flags `$@` added, and does not wait for its API.
launch() {
  # These variables are decoys. The config reads none of them, so the node must never use a value from them.
  MASSIVE_API_KEY="$decoy" ENGINE_ALERTS_CRITICAL_URL="http://127.0.0.1:$hook_port/hooks/$decoy" \
    "$engine" run --config "$work/node.toml" --mock-launch-digest "$digest" "$@" >>"$work/node.log" 2>&1 &
  node_pid=$!
}
wait_up() {
  for _ in $(seq 1 300); do
    kill -0 "$node_pid" 2>/dev/null || fail "node exited at startup"
    [[ "$(health)" == 200 ]] && return 0
    sleep 0.2
  done
  fail "node did not come up"
}
stop_node() {
  kill -TERM "$node_pid"
  wait "$node_pid" || fail "node did not shut down cleanly"
  node_pid=""
}
wait_listening() {
  for _ in $(seq 1 150); do
    kill -0 "$node_pid" 2>/dev/null || fail "node exited while holding"
    python3 -I -c "import socket,sys; socket.create_connection(('127.0.0.1', $listen_port), 1).close()" 2>/dev/null && return 0
    sleep 0.2
  done
  fail "the delivery listener did not come up"
}

# Runs `engine admin` on `$config` and appends what it prints to the tool log. It sets no backtrace, so the last error
# that the tool prints has none under it. It signs with both halves of the dev operator's key, and reads the
# ML-DSA-65 half from its published file. It signs with the ECDSA half alone when `$pq` is `no`.
admin() {
  local pq_flags=(--pq-key-file "$root/config/dev-operator-pq.json")
  [[ "${pq:-yes}" == no ]] && pq_flags=()
  # shellcheck disable=SC2086 # admin_flags is empty or one flag.
  OPERATOR_PQ_PASSPHRASE="published dev passphrase" RUST_BACKTRACE=0 RUST_LIB_BACKTRACE=0 "$engine" admin \
    --config "${config:-$work/node.toml}" --key-file "${key_file:-$work/operator/operator.key}" "${pq_flags[@]}" \
    ${admin_flags:-} "$@" >>"$work/tool.log" 2>&1
}
deliver() { admin deliver-secrets --to "127.0.0.1:$listen_port" --release "${release:-$work/operator/release.toml}" --secrets-file "$1" --allow-mock; }
status() { admin secrets-status --to "127.0.0.1:$listen_port" --release "$work/operator/release.toml" --allow-mock; }
# Fails unless the last eight lines that the tool printed contain `$1`.
tool_said() { tail -n 8 "$work/tool.log" | grep -q "$1" || fail "the tool did not say $1: $(tail -n 8 "$work/tool.log")"; }
refused() {
  local why="$1"; shift
  if "$@"; then fail "a delivery that should be refused was not: $why"; fi
  tool_said "$why"
}

# The tags of the bundles that the scenario delivers, one for each version that it rotates through, and the name of each
# value in a bundle.
tags=(v1 v2 v3)
names=(rpc-a rpc-b rpc-c critical warning)
# Prints every value that the scenario delivers or plants, one on each line. These are the keys and webhook paths of
# each bundle, and the environment's decoy. The checks search for each value whole. The bare prefix `FAKE` can turn up
# by chance in random data. Examples are the base64 ML-DSA seals and signatures of the public log, and the random name
# of the work directory. A whole value cannot turn up by chance.
values() {
  local tag name
  for tag in "${tags[@]}"; do for name in "${names[@]}"; do echo "FAKE-$name-$tag"; done; done
  echo "$decoy"
}

# Writes a bundle at version `$1`, with keys and webhook paths that carry the tag `$2`. It fails unless every value in
# the bundle is one that `values` prints, because the checks search only for those.
bundle() {
  local unsearched
  cat >"$work/operator/$2.toml" <<TOML
version = $1
[secrets]
rpc_a_key = "FAKE-rpc-a-$2"
rpc_b_key = "FAKE-rpc-b-$2"
rpc_c_key = "FAKE-rpc-c-$2"
alerts_critical_url = "http://127.0.0.1:$hook_port/hooks/FAKE-critical-$2"
alerts_warning_url = "http://127.0.0.1:$hook_port/hooks/FAKE-warning-$2"
TOML
  unsearched="$(grep -ohE 'FAKE-[A-Za-z0-9-]+' "$work/operator/$2.toml" | grep -vxFf <(values) || true)"
  [[ -z "$unsearched" ]] || fail "bundle $2 holds values the checks do not search for: $unsearched"
}
# Sets the keys with the tags `$@` as the valid keys at each keyed provider, as the overlap of a rotation does.
provider_keys() {
  local letter tag
  for letter in a b c; do
    : >"$work/stand-ins/keys-$letter"
    for tag in "$@"; do echo "FAKE-rpc-$letter-$tag" >>"$work/stand-ins/keys-$letter"; done
  done
}
# Prints the keys that have reached the providers since `forget_keys_seen` last ran, one line for each distinct key.
keys_seen() {
  local letter
  for letter in a b c; do
    if [[ -f "$work/stand-ins/hits-$letter" ]]; then sed 's#^/v2/##' "$work/stand-ins/hits-$letter"; fi
  done | sort -u
}
keys_seen_line() { keys_seen | tr '\n' ' '; }
forget_keys_seen() { rm -f "$work"/stand-ins/hits-*; }

step "Build the node"
[ -n "${ENGINE_PREBUILT:-}" ] || cargo build -q --locked -p engine-node --manifest-path "$root/Cargo.toml"
source "$root/scripts/dev-access-fixture.sh"
build_access_tools
engine="$(cargo metadata --format-version 1 --no-deps --manifest-path "$root/Cargo.toml" | jq -r .target_directory)/debug/engine"

step "Start Anvil and deploy the mock USDC and the vault"
anvil --port "$anvil_port" --slots-in-an-epoch 1 --silent &
pids+=("$!")
for _ in $(seq 1 50); do cast block-number --rpc-url "$rpc" >/dev/null 2>&1 && break; sleep 0.2; done
cd "$root/contracts"
create() { forge create --rpc-url "$rpc" --private-key "$deployer_key" --broadcast --json "$@" | jq -r '.deployedTo'; }
usdc="$(create test/mocks/MockUSDC.sol:MockUSDC)"
governance="$(forge create --rpc-url "$rpc" --private-key "$house_key" --broadcast --json \
  dependencies/@openzeppelin-contracts-5.7.0/governance/TimelockController.sol:TimelockController \
  --constructor-args 1 "[$trader]" '[0x0000000000000000000000000000000000000000]' \
  0x0000000000000000000000000000000000000000 | jq -r '.deployedTo')"
# The ML-DSA stack deploys from a deployer of its own, so that the vault and the minter keep the addresses that
# `config/anvil.toml` sets. The trader stands in for the signer, which posts nothing in this scenario. The signer's PQ
# key id is the placeholder.
source "$root/scripts/dev-pq-stack.sh"
deploy_pq_stack "$(key 6)"
# This blueprint is the code from which the vault creates its exit verifier.
deploy_exit_verifier_blueprint "$(key 6)"
vault="$(create src/Vault.sol:Vault --constructor-args "$usdc" "$trader" "$(pq_placeholder_id)" "$pq_verifier" "$exit_verifier_blueprint" \
  "$governance" "$trader" "(2592000,2592000,2592000)" "(900,1,10000,86400,0x0000000000000000000000000000000000000000,1048576)" "[]")"
# The MONKEY period budget is 1 MONKEY, and the emission schedule starts at the chain's current time. Both are
# development values, and neither is a production parameter.
minter="$(create src/MonkeyMinter.sol:MonkeyMinter --constructor-args "$governance" 1000000000000000000 \
  "$(cast block latest --field timestamp --rpc-url "$rpc")")"
cd "$root"
grep -qi "vault = \"$vault\"" config/anvil.toml || fail "vault deployed at $vault, not the address config/anvil.toml names"
grep -qi "minter = \"$minter\"" config/anvil.toml || fail "minter deployed at $minter, not the address config/anvil.toml names"
send "$usdc" "mint(address,uint256)" "$trader" $((1000000 * usdc_units)) --private-key "$deployer_key"
send "$usdc" "approve(address,uint256)" "$vault" $((1000000 * usdc_units)) --private-key "$trader_key"

start_access_fixture

step "Start the keyed RPC providers and the webhook stand-in"
provider_keys v1
for pair in "a:$rpc_a" "b:$rpc_b" "c:$rpc_c"; do
  python3 -I "$root/scripts/dev-rpc-proxy.py" --port "${pair#*:}" --target "$rpc" \
    --keys-file "$work/stand-ins/keys-${pair%%:*}" --hits-file "$work/stand-ins/hits-${pair%%:*}" >/dev/null 2>&1 &
  pids+=("$!")
done
python3 -I - "$hook_port" "$work/stand-ins/pages.jsonl" >/dev/null 2>&1 <<'PY' &
import http.server, json, sys
port, out = int(sys.argv[1]), sys.argv[2]
class Hook(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["content-length"])))
        with open(out, "a") as pages:
            pages.write(json.dumps({"path": self.path, "body": body}) + "\n")
        self.send_response(200)
        self.end_headers()
    def log_message(self, *_):
        pass
http.server.HTTPServer(("127.0.0.1", port), Hook).serve_forever()
PY
pids+=("$!")

step "Write a config that names every secret and holds none, and the release that lists it"
python3 -I - "$root/config/anvil.toml" "$work" "$rpc_a" "$rpc_b" "$rpc_c" "$api_port" "$metrics_port" "$listen_port" \
  "$root/config/dev.toml" >"$work/node.toml" <<'PY'
import re, sys
from pathlib import Path
source, work, rpc_a, rpc_b, rpc_c, api, metrics, listen, dev = sys.argv[1:]
text = Path(source).read_text()
# The dev operator's ML-DSA-65 key, which `dev.toml` sets. With this key, the node activates the protocol version that
# uses the hybrid operator key, and the operator signs each bundle with both halves.
pq_line = next(line for line in Path(dev).read_text().splitlines() if line.startswith("pq_public_key = "))
public_key = next(line for line in text.splitlines() if line.startswith("public_key = "))
text = text.replace(public_key + "\n", public_key + "\n" + pq_line + "\n", 1)
for literal, replacement in {
    "data/anvil": work,
    "127.0.0.1:8080": "127.0.0.1:" + api,
    "127.0.0.1:9464": "127.0.0.1:" + metrics,
    '"http://127.0.0.1:8545"': '"http://127.0.0.1:%s/v2/{rpc_a_key}"' % rpc_a,
    '"http://127.0.0.1:8546"': '"http://127.0.0.1:%s/v2/{rpc_b_key}"' % rpc_b,
    '"http://127.0.0.1:8547"': '"http://127.0.0.1:%s/v2/{rpc_c_key}"' % rpc_c,
    'url_env = "ENGINE_ALERTS_CRITICAL_URL"': 'url_secret = "alerts_critical_url"\n[alerts.warning]\nurl_secret = "alerts_warning_url"',
    'level = "info"': 'level = "trace"',
    'use_published_mock_key = true # Public development identity; forbidden with real attestation.':
        'use_published_mock_key = false\n[tee.sealing]\ndir = "%s/keys"\n[tee.sealing.secrets]\nlisten = "127.0.0.1:%s"' % (work, listen),
    'provider = "mock"\ninterval': 'provider = "venues"\ninterval',
    # BTC-USD's listing includes the vendor connection below among its sources. The listing uses the symbol that the
    # connection quotes.
    'sources = [{ name = "coinbase", product = "BTC-USD" }':
        'sources = [{ name = "massive", product = "C.EURUSD" }, { name = "coinbase", product = "BTC-USD" }',
}.items():
    assert literal in text, literal
    text = text.replace(literal, replacement)
vendor = """
[feeds.venues]
timeout = "10s"
reconnect_min = "1s"
reconnect_max = "10s"
stale_after = "10s"
min_quote_spacing = "100ms"
ping_interval = "500ms"
max_delay = "2s"
[[feeds.venues.connections]]
venue = "massive"
url = "wss://socket.massive.com/forex"
api_key_secret = "massive_api_key"
symbols = [{ market = 1, symbol = "C.EURUSD" }]

"""
text = text.replace("# Trusted time. The sequencer", vendor + "# Trusted time. The sequencer", 1)
print(text, end="")
PY
write_access_config "$work/node.toml"
grep -qFf <(values) "$work/node.toml" && fail "the config holds a value"
release_toml() {
  cat <<TOML
format = 2
name = "dev-production-secrets"
launch_digest = "0x$1"
policy = "0x0"
guest_features = "0x201"
[[cpu_models]]
product_name = "Genoa"
family = 0x19
model = 0xA0
stepping = 0x02
minimum_tcb = { boot_loader = 0, tee = 0, snp = 0, microcode = 0 }
[config_hashes]
"node.toml" = "0x$2"
TOML
}
sha256() { python3 -I -c 'import hashlib,sys; print(hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest())' "$1"; }
config_hash="$(sha256 "$work/node.toml")"
release_toml "$digest" "$config_hash" >"$work/operator/release.toml"
printf '0x%s\n' "$(printf '42%.0s' $(seq 1 32))" >"$work/operator/operator.key"
bundle 1 v1

step "With nothing sealed the node holds, serving only its delivery listener"
launch --new-key
wait_listening
[[ "$(health)" != 200 ]] || fail "the API serves without the chain's keys"
wait_for secret_missing_alerts 6
status
tool_said "sealed version none, running version none, lacking \[alerts_critical_url, alerts_warning_url, massive_api_key, rpc_a_key, rpc_b_key, rpc_c_key\]"

step "A bundle for another release or config, one the operator did not sign, and one with its ECDSA half alone, are refused"
release_toml "$(printf '6b%.0s' $(seq 1 48))" "$config_hash" >"$work/operator/other-code.toml"
release="$work/operator/other-code.toml" refused "launch measurement" deliver "$work/operator/v1.toml"
release_toml "$digest" "$(printf 'ab%.0s' $(seq 1 32))" >"$work/operator/other-list.toml"
release="$work/operator/other-list.toml" refused "lists no config" deliver "$work/operator/v1.toml"
cp "$work/node.toml" "$work/operator/other.toml"
echo "# another config" >>"$work/operator/other.toml"
release_toml "$digest" "$(sha256 "$work/operator/other.toml")" >"$work/operator/other-listed.toml"
config="$work/operator/other.toml" release="$work/operator/other-listed.toml" \
  refused "the enclave runs config" deliver "$work/operator/v1.toml"
printf '0x%s\n' "$(printf '77%.0s' $(seq 1 32))" >"$work/operator/stranger.key"
key_file="$work/operator/stranger.key" admin_flags="--rotated" \
  refused "not the operator key in effect" deliver "$work/operator/v1.toml"
# This command signs with the operator's ECDSA key and has no ML-DSA-65 half. The enclave requires both halves.
pq=no admin_flags="--rotated" refused "carries no ML-DSA-65 signature" deliver "$work/operator/v1.toml"
status
tool_said "sealed version none"
[[ "$(health)" != 200 ]] || fail "a refused bundle ended the hold"

step "The bundle is encrypted to the node's attested key and delivered, and the node goes on starting"
deliver "$work/operator/v1.toml"
tool_said "sealed: version 1"
tool_said "these integrations stay off: massive_api_key"
wait_up

step "A deposit credits through the keyed providers, and the delivered webhook is paged"
deposit 1000
wait_for pending_deposits 1
access_attest "$trader_key"
wait_for trader_balance 1000
wait_for keys_seen_line "FAKE-rpc-a-v1 FAKE-rpc-b-v1 FAKE-rpc-c-v1 "
wait_for_page FAKE-critical-v1 "secret_missing firing"

step "The vendor whose key no bundle holds stays off, and nothing fell back to the environment"
grep -q 'ERROR.*alert="secret_missing".*secret=massive_api_key' "$work/node.log" || fail "no alert for the vendor key"
grep -q "starting venue feed" "$work/node.log" && fail "the vendor connection started without its delivered key"
grep -q "$decoy" "$work/stand-ins/pages.jsonl" && fail "a page went to the environment's webhook"

step "A restart opens the sealed bundle with no delivery, and both are in use again"
stop_node
cp "$work"/keys/*.secrets.json "$work/operator/sealed-v1.json"
sealed_file="$(ls "$work"/keys/*.secrets.json)"
# Removes the alert outbox, so that the alert that stays open pages again.
rm -rf "$work/alerts"
: >"$work/stand-ins/pages.jsonl"
forget_keys_seen
launch
wait_up
deposit 100
wait_for trader_balance 1100
wait_for keys_seen_line "FAKE-rpc-a-v1 FAKE-rpc-b-v1 FAKE-rpc-c-v1 "
wait_for_page FAKE-critical-v1 "secret_missing firing"
status
tool_said "sealed version 1, running version 1"

step "A rotation reaching the running node is sealed, says it needs a restart, and changes nothing that runs"
provider_keys v1 v2
bundle 2 v2
deliver "$work/operator/v2.toml"
tool_said "sealed: version 2"
tool_said "restart required"
wait_for_page FAKE-warning-v1 "secrets_restart_required firing"
status
tool_said "sealed version 2, running version 1"
forget_keys_seen
deposit 10
wait_for trader_balance 1110
wait_for keys_seen_line "FAKE-rpc-a-v1 FAKE-rpc-b-v1 FAKE-rpc-c-v1 "

step "After a restart only the rotated key and webhook are used, with the old key revoked"
stop_node
provider_keys v2
forget_keys_seen
: >"$work/stand-ins/pages.jsonl"
launch
wait_up
deposit 10
wait_for trader_balance 1120
wait_for keys_seen_line "FAKE-rpc-a-v2 FAKE-rpc-b-v2 FAKE-rpc-c-v2 "
wait_for_page FAKE-warning-v2 "secrets_restart_required resolved"
status
tool_said "sealed version 2, running version 2"

step "A host's older sealed copy shows in the attested version, and a new delivery repairs it"
stop_node
cp "$work/operator/sealed-v1.json" "$sealed_file"
provider_keys v1 v2 v3
launch
wait_up
status
tool_said "sealed version 1, running version 1"
bundle 3 v3
deliver "$work/operator/v3.toml"
tool_said "sealed: version 3"
tool_said "restart required"

step "A sealed file that no longer opens is an alert and a hold, until the operator delivers again"
stop_node
echo "the host altered this" >"$sealed_file"
launch
wait_listening
status
tool_said "sealed version none"
grep -q 'ERROR.*alert="secrets_unreadable"' "$work/node.log" || fail "no alert for the sealed file"
[[ "$(health)" != 200 ]] || fail "the API serves without the chain's keys"
deliver "$work/operator/v3.toml"
tool_said "sealed: version 3"
wait_up
provider_keys v3
forget_keys_seen
deposit 10
wait_for trader_balance 1130
wait_for keys_seen_line "FAKE-rpc-a-v3 FAKE-rpc-b-v3 FAKE-rpc-c-v3 "
curl -sf "http://127.0.0.1:$metrics_port/metrics" >"$work/metrics.log" || fail "the metrics did not answer"
stop_node

step "The log replays"
"$engine" replay --log "$work/log" >"$work/replay.log" 2>&1 || fail "the log does not replay: $(tail -n 5 "$work/replay.log")"

step "No value appears in the node's logs, its public log, its other data, its metrics, or a page"
grep -q "sealed a delivered secrets bundle" "$work/node.log" || fail "the node log holds none of the delivery's lines"
for path in "$work"/*; do
  # The check skips only the operator's own files and the stand-ins, which hold the values by design.
  case "$(basename "$path")" in operator | stand-ins) continue ;; esac
  if grep -rqaFf <(values) "$path"; then fail "a value appears in $path: $(grep -rlaFf <(values) "$path" | head -n 3)"; fi
done
# This `grep` reads every body. With `-q`, it would stop at the first match, and `jq`'s writes would then fail under
# `pipefail`.
jq -r '.body | tostring' "$work/stand-ins/pages.jsonl" | grep -Ff <(values) >/dev/null && fail "a page's body holds a value"

echo "PASS: delivered, sealed, restarted, rotated, restored, and repaired, with no value outside the enclave"
