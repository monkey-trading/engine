#!/usr/bin/env bash
# This script is the dev scenario of `engine watch`, the log watcher. It runs a node on a local Anvil chain, with a
# config derived from `config/anvil.toml`, and a watcher with a config derived from `config/watch.toml`.
#
# The scenario has six legs:
#   1. Follows. The node trades under a steady load of signed orders from three funded accounts. The load has market
#      orders, limit orders that go through the book, and limit orders that rest and are cancelled, all through the
#      API. The node posts a checkpoint every 50 commands, and it posts its log heads. The watcher fills its copy of
#      the log from the node's archive, follows the signed stream and replays. It matches every checkpoint that the
#      vault accepts and every head that `LogHeads` holds, and it raises no alert.
#   2. Restart from the archive. The watcher restarts with nothing kept, under the load. It rebuilds its copy from
#      the node's archive, replays, follows on, and matches the checkpoints that the vault goes on to accept.
#   2b. The short config. A second watcher starts from the short config that a release's watcher image starts from.
#      The short config gives three providers and the alert routes. The watcher reads the deployment from the node's
#      own configuration, in the way that it reads a release's. It reads the operators' ML-DSA-65 key id from the
#      vault, and that id must be the id of the node's attested key. The watcher builds its copy from the archive and
#      matches the vault's checkpoints with no alert.
#   3. A false checkpoint, in the middle of the load. The scenario posts a v3 checkpoint to the vault's checkpoint
#      store. The checkpoint extends the vault's latest checkpoint and has a false root. It is signed with the
#      published test key of the mock TEE, at a seq that the copy has passed and that has no checkpoint entry. The
#      watcher that restarted in leg 2 raises the Critical alert `watch_root_mismatch`. The alert names the seq and
#      the posted root, and it says that the copy holds no checkpoint there. The alert must come no later than the
#      first block after the block of the posting, plus the watcher's poll interval. The scenario measures the time
#      against the timestamps of the blocks.
#   4. Restart after the false checkpoint. The node rejects the foreign checkpoint and stops with the alert
#      `checkpoint_conflict`, which ends the load. A restart of the watcher that keeps its copy raises the alert
#      again.
#   5. A late start. `scripts/dev-watch-late.sh` runs an `engine-node` library test on the in-process stand-in for
#      the bucket, in the same way as `dev-log-tail.sh`. In that test, a watcher that starts after the node has
#      stopped reads the archive's bucket alone. It matches the node's checkpoints. The false checkpoint extends the
#      vault's latest checkpoint, so it covers commands that no tail holds. The watcher raises `watch_log_missing`
#      and names those commands.
#   6. The proof. `scripts/dev-watch-proves.sh` runs an `engine-node` library test on the Anvil stage of the strike
#      scenario. The test uses a chain of its own, with rotation on and bonded members. A watcher that is configured
#      to prove runs on that chain. A thief forges a checkpoint with the key of epoch 2 at a seq that the node's log
#      seals differently. In the next block, the watcher commits to a proof of the forged checkpoint against the head
#      that the node posted to `LogHeads`. The watcher strikes in the block after that. The vault then strikes
#      epoch 2 and pauses. A copier of the submitted proof is paid nothing. The fault proof holds half of the member's
#      self-bond for the member's appeal. Once the challenge window has passed, the watcher's recipient holds the
#      other half.
#
# Anvil mines a block every second, as a live chain does, so the block after a posting arrives on its own. A block's
# timestamp is the second in which it was mined, so the bound in leg 3 allows the whole second of the next block.
#
# The vault is deployed with the pair of the published mock enclave identity as its checkpoint signer. The address of
# that identity is 0x5975c1…, and `config/test-keys.toml` publishes its key. The pair also includes the id of the
# identity's ML-DSA-65 key. The node's mock TEE signs with this identity. The false checkpoint therefore passes both
# signature checks of the checkpoint store, because the scenario plays a thief that holds both halves of the signing
# key. The store checks the ML-DSA half through the vault's ML-DSA-65 stack (`scripts/dev-pq-stack.sh`). The false
# checkpoint's ML-DSA half is signed under the mock enclave's published seed (`crates/node/examples/mock_pq_sign.rs`).
#
# The script needs anvil, forge, cast, cargo, curl, jq and python3. It also needs the contract dependencies
# (`forge soldeer install` in contracts/) and the public Roughtime servers that `config/anvil.toml` names. Setting
# ENGINE_PREBUILT=1 skips the cargo build and the build of the access tools (`dev-access-fixture.sh`), as the
# scenario lane of CI does. Setting WATCH_SKIP_LATE or WATCH_SKIP_PROVES skips leg 5 or leg 6, which compile the
# node's library tests. The variables ANVIL_PORT, RPC_A_PORT, RPC_B_PORT, RPC_C_PORT, API_PORT, METRICS_PORT,
# WATCH_METRICS_PORT, ACCESS_SOURCE_PORT and SHORT_METRICS_PORT replace the default ports 20545, 20546, 20547, 20548,
# 20443, 20464, 20465, 20466 and 20467. SCENARIO_LOG_DIR names a directory in which to keep the logs.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
anvil_port="${ANVIL_PORT:-20545}"
api_port="${API_PORT:-20443}"
metrics_port="${METRICS_PORT:-20464}"
watch_metrics_port="${WATCH_METRICS_PORT:-20465}"
short_metrics_port="${SHORT_METRICS_PORT:-20467}"
rpc_a_port="${RPC_A_PORT:-20546}"
rpc_b_port="${RPC_B_PORT:-20547}"
rpc_c_port="${RPC_C_PORT:-20548}"
rpc="http://127.0.0.1:$anvil_port"
api="https://127.0.0.1:$api_port"
# Anvil's default test mnemonic. Account 0 deploys the contracts, and account 2 deploys the timelock. Account 3
# relays checkpoints, account 4 relays log heads, and account 5 relays the false checkpoint. Account 6 deploys the
# ML-DSA-65 stack, the blob of the mock enclave's key and the exit verifier's blueprint. Accounts 7 to 9 trade.
mnemonic="test test test test test test test test test test test junk"
key() { cast wallet private-key --mnemonic "$mnemonic" --mnemonic-index "$1"; }
mine() { cast rpc anvil_mine "$(printf '0x%x' "$1")" --rpc-url "$rpc" >/dev/null; }
deployer_key="$(key 0)"
house_key="$(key 2)"
checkpoint_relayer="0x90F79bf6EB2c4f870365E785982E1f101E93b906"
heads_relayer="0x15d34AAf54267DB7D7c367839AAf71A00a2C6A65"
thief_relayer_key="$(key 5)"
# The published mock enclave identity, whose key is 32 bytes of 0x43 and is listed in `config/test-keys.toml`. It is
# the vault's checkpoint signer.
mock_key="0x4343434343434343434343434343434343434343434343434343434343434343"
mock_enclave="0x5975c152fE58cDcB7E25586A3c9b994A16dbB615"
false_root="0x6666666666666666666666666666666666666666666666666666666666666666"
trader_keys=("$(key 7)" "$(key 8)" "$(key 9)")
usdc_units=1000000
# The scenario's watcher polls every 250 ms. Leg 3 allows the page to come as late as one poll interval after the end
# of the timestamp's second of the first block that follows the posting.
watch_poll_ms=250
export ACCESS_SOURCE_PORT="${ACCESS_SOURCE_PORT:-20466}"
load_pids=()
anvil_pid=""
node_pid=""
watch_pid=""
short_pid=""
proxy_pids=()

# A closed local port stands in for the Critical and Warning alert routes. The alert-routing scenario tests delivery.
export ENGINE_ALERTS_CRITICAL_URL="http://127.0.0.1:9/alerts"
export ENGINE_WATCH_CRITICAL_URL="http://127.0.0.1:9/alerts"
export ENGINE_WATCH_WARNING_URL="http://127.0.0.1:9/alerts"

cleanup() {
  for pid in ${load_pids[@]+"${load_pids[@]}"}; do
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
  done
  [[ -n "$watch_pid" ]] && { kill "$watch_pid" 2>/dev/null || true; wait "$watch_pid" 2>/dev/null || true; }
  [[ -n "$short_pid" ]] && { kill "$short_pid" 2>/dev/null || true; wait "$short_pid" 2>/dev/null || true; }
  [[ -n "$node_pid" ]] && { kill "$node_pid" 2>/dev/null || true; wait "$node_pid" 2>/dev/null || true; }
  [[ -n "$anvil_pid" ]] && { kill "$anvil_pid" 2>/dev/null || true; wait "$anvil_pid" 2>/dev/null || true; }
  [[ -n "${access_fixture_pid:-}" ]] && { kill "$access_fixture_pid" 2>/dev/null || true; wait "$access_fixture_pid" 2>/dev/null || true; }
  for pid in ${proxy_pids[@]+"${proxy_pids[@]}"}; do
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
  done
  if [[ -n "${SCENARIO_LOG_DIR:-}" ]]; then
    mkdir -p "$SCENARIO_LOG_DIR"
    cp "$work"/*.log "$SCENARIO_LOG_DIR/" 2>/dev/null || true
    cp "$work"/*.toml "$SCENARIO_LOG_DIR/" 2>/dev/null || true
  fi
  rm -rf "$work"
}
trap cleanup EXIT

step() { echo "==> $*"; }
fail() {
  echo "FAIL: $*" >&2
  [[ -f "$work/node.log" ]] && { echo "--- node.log, last 20 lines:" >&2; tail -n 20 "$work/node.log" >&2; }
  [[ -f "$work/watch.log" ]] && { echo "--- watch.log, last 40 lines:" >&2; tail -n 40 "$work/watch.log" >&2; }
  exit 1
}

for port in "$anvil_port" "$rpc_a_port" "$rpc_b_port" "$rpc_c_port" "$api_port" "$metrics_port" "$watch_metrics_port" \
  "$ACCESS_SOURCE_PORT"; do
  if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then fail "port $port is in use"; fi
done

step "Check the load's bookkeeping against crafted logs"
"$root/scripts/dev-watch-load-test.sh" || fail "the load's checks do not hold"

step "Build the node and the ML-DSA signer (skipped when ENGINE_PREBUILT names CI's artifact build)"
if [ -z "${ENGINE_PREBUILT:-}" ]; then
  cargo build -q --locked -p engine-node --manifest-path "$root/Cargo.toml"
  cargo build -q --locked -p engine-node --example mock_pq_sign --manifest-path "$root/Cargo.toml"
fi
# The target directory may not be the default one, because `CARGO_TARGET_DIR` or `build.target-dir` can move it.
# This command finds the directory that Cargo used.
target="$(cargo metadata --format-version 1 --no-deps --manifest-path "$root/Cargo.toml" | jq -r .target_directory)"
engine="$target/debug/engine"
mock_pq_sign="$target/debug/examples/mock_pq_sign"
# This sources the fixture that provides the synthetic access source, with which the node screens requests, and the
# request signer that the load uses.
source "$root/scripts/dev-access-fixture.sh"
build_access_tools

step "Start Anvil, a block a second; with one slot per epoch its safe block trails the head by one"
anvil --port "$anvil_port" --block-time 1 --slots-in-an-epoch 1 --silent &
anvil_pid=$!
anvil_up=""
for _ in $(seq 1 50); do
  kill -0 "$anvil_pid" 2>/dev/null || fail "anvil exited at startup"
  cast block-number --rpc-url "$rpc" >/dev/null 2>&1 && anvil_up=yes && break
  sleep 0.2
done
[[ -n "$anvil_up" ]] || fail "anvil did not come up"

step "Deploy the mock USDC, the ML-DSA-65 stack, the vault (signer: the mock enclave's pair), the MONKEY minter, and LogHeads"
cd "$root/contracts"
# `--constructor-args` takes every argument after it, so the contract comes first and its arguments come last.
create() { forge create --rpc-url "$rpc" --private-key "$deployer_key" --broadcast --json "$@" | jq -r '.deployedTo'; }
usdc="$(create test/mocks/MockUSDC.sol:MockUSDC)"
# The timelock is deployed from account 2, not account 0. Account 0's nonces 0 to 2 therefore stay for the token, the
# vault and the minter, in the same way as `scripts/dev-vault-deposits.sh` deploys them. The addresses in
# `config/anvil.toml` then still hold.
governance="$(forge create --rpc-url "$rpc" --private-key "$house_key" --broadcast --json \
  dependencies/@openzeppelin-contracts-5.7.0/governance/TimelockController.sol:TimelockController \
  --constructor-args 1 "[0x70997970C51812dc3A010C7d01b50e0d17dc79C8]" '[0x0000000000000000000000000000000000000000]' \
  0x0000000000000000000000000000000000000000 | jq -r '.deployedTo')"
# The ML-DSA-65 stack is deployed from a separate account, for the same reason. The mock enclave's key blob is
# deployed there too. The vault checks the ML-DSA half of each checkpoint against that blob.
source "$root/scripts/dev-pq-stack.sh"
deploy_pq_stack "$(key 6)"
mock_pq_id="$(deploy_pq_key "$(key 6)" "$(mock_enclave_pq_key)")" || fail "deploying the mock enclave's key blob failed"
# The vault creates its exit verifier from this blueprint.
deploy_exit_verifier_blueprint "$(key 6)"
vault="$(create src/Vault.sol:Vault --constructor-args "$usdc" "$mock_enclave" "$mock_pq_id" "$pq_verifier" "$exit_verifier_blueprint" \
  "$governance" 0x70997970C51812dc3A010C7d01b50e0d17dc79C8 "(2592000,2592000,2592000)" "(900,1,10000,86400,0x0000000000000000000000000000000000000000,1048576)" "[]")"
# The MONKEY period budget is 1 MONKEY, and the emission schedule starts at the chain's current time. Both are
# development values.
minter="$(create src/MonkeyMinter.sol:MonkeyMinter --constructor-args "$governance" 1000000000000000000 \
  "$(cast block latest --field timestamp --rpc-url "$rpc")")"
logheads="$(create src/LogHeads.sol:LogHeads --constructor-args "$vault")"
cd "$root"
# The node reads the vault at the finalized tag. With one slot per epoch, that tag trails Anvil's head by two blocks.
# Mining these blocks advances the tag past the deployments, so that the tag names a block that holds their code.
mine 16
grep -qi "vault = \"$vault\"" config/anvil.toml || fail "vault deployed at $vault, not the address config/anvil.toml names"
grep -qi "usdc = \"$usdc\"" config/anvil.toml || fail "USDC deployed at $usdc, not the address config/anvil.toml names"
grep -qi "minter = \"$minter\"" config/anvil.toml || fail "minter deployed at $minter, not the address config/anvil.toml names"
grep -qi "log_heads = \"$logheads\"" config/watch.toml || fail "LogHeads deployed at $logheads, not the address config/watch.toml names"
[[ "$(cast call "$vault" "checkpointSignerPq()(bytes32)" --rpc-url "$rpc")" == "$mock_pq_id" ]] \
  || fail "the vault's PQ key id is not the mock enclave's $mock_pq_id"
echo "vault $vault, log heads $logheads"

step "Start three local RPC proxies for the custody quorum"
for port in "$rpc_a_port" "$rpc_b_port" "$rpc_c_port"; do
  python3 "$root/scripts/dev-rpc-proxy.py" --port "$port" --target "$rpc" >"$work/proxy-$port.log" 2>&1 &
  proxy_pids+=("$!")
  for _ in $(seq 1 100); do
    kill -0 "${proxy_pids[${#proxy_pids[@]}-1]}" 2>/dev/null || fail "proxy exited"
    cast block-number --rpc-url "http://127.0.0.1:$port" >/dev/null 2>&1 && break
    sleep 0.1
  done
done

step "Write the node's config: anvil.toml's rewrites plus [checkpoints] and [log_heads]"
# The script replaces each token of the original config in a single pass. A replaced port therefore cannot match a
# later replacement. A checkpoint every 50 commands, and segments of 100 commands, give the watcher many checkpoints
# and listed segments to backfill.
# The trading load and both watchers of leg 2b reach the API from one address. In production, each would normally
# have an address of its own. The node's `per_ip` and `per_ip_connections` rates are therefore ten times the rates in
# `config/anvil.toml`. At the rates of `config/anvil.toml`, the API can reject a watcher's backfill with a 429 answer.
python3 - "$root/config/anvil.toml" "$work" "$rpc_a_port" "$rpc_b_port" "$rpc_c_port" "$api_port" "$metrics_port" >"$work/anvil.toml" <<'PY_CONFIG'
import re
import sys
from pathlib import Path

source, work, rpc_a, rpc_b, rpc_c, api, metrics = sys.argv[1:]
replacements = {
    "data/anvil": work,
    "127.0.0.1:8545": "127.0.0.1:" + rpc_a,
    "127.0.0.1:8546": "127.0.0.1:" + rpc_b,
    "127.0.0.1:8547": "127.0.0.1:" + rpc_c,
    "127.0.0.1:8080": "127.0.0.1:" + api,
    "127.0.0.1:9464": "127.0.0.1:" + metrics,
    "segment_commands = 1000": "segment_commands = 100",
    "checkpoint_every = 1000": "checkpoint_every = 50",
    "per_ip = { per_second = 50, burst = 100 }": "per_ip = { per_second = 500, burst = 1000 }",
    "per_ip_connections = { per_second = 100, burst = 200 }": "per_ip_connections = { per_second = 1000, burst = 2000 }",
}
pattern = "|".join(map(re.escape, replacements))
print(re.sub(pattern, lambda match: replacements[match[0]], Path(source).read_text()), end="")
PY_CONFIG
cat >> "$work/anvil.toml" <<CONFIG

[checkpoints]
rpc_url = "http://127.0.0.1:$anvil_port"
relayer = "$checkpoint_relayer"
retry_interval = "2s"
rpc_timeout = "5s"

[log_heads]
contract = "$logheads"
relayer = "$heads_relayer"
interval = "10s"
read_interval = "2s"
CONFIG
start_access_fixture
write_access_config "$work/anvil.toml"
for edit in "127.0.0.1:$api_port" "$work/log" "segment_commands = 100" "checkpoint_every = 50" "[log_heads]" "[access]" \
  "per_ip = { per_second = 500, burst = 1000 }" "per_ip_connections = { per_second = 1000, burst = 2000 }"; do
  grep -qF "$edit" "$work/anvil.toml" || fail "config edit missing: $edit"
done

step "Start the node"
mine 3
"$engine" run --config "$work/anvil.toml" >"$work/node.log" 2>&1 &
node_pid=$!
for _ in $(seq 1 100); do
  kill -0 "$node_pid" 2>/dev/null || fail "node exited at startup"
  curl -skf "$api/v1/health" >/dev/null && break
  sleep 0.2
done
curl -skf "$api/v1/health" >/dev/null || fail "node did not come up"

step "Fund the house and three traders through the vault, and start the trading load"
# A mined receipt makes `cast send` exit with status 0 whether the call took effect or reverted. The script therefore
# checks the receipt's status.
send() {
  local out
  out="$(cast send "$@" --rpc-url "$rpc" --json)" || fail "cast send $1 $2 failed"
  [[ "$(jq -r .status <<<"$out")" == 0x1 ]] || fail "cast send $1 $2 reverted in $(jq -r .transactionHash <<<"$out")"
}
balance_of() { curl -sk "$api/v1/accounts/$1" | jq -r '.balance // "none"'; }
house="$(cast wallet address --private-key "$house_key")"
send "$usdc" "mint(address,uint256)" "$house" $((5000000 * usdc_units)) --private-key "$deployer_key"
send "$usdc" "approve(address,uint256)" "$vault" $((5000000 * usdc_units)) --private-key "$house_key"
send "$vault" "depositToHouse(uint256)" $((5000000 * usdc_units)) --private-key "$house_key"
traders=()
for trader_key in "${trader_keys[@]}"; do
  trader="$(cast wallet address --private-key "$trader_key")"
  traders+=("$trader")
  send "$usdc" "mint(address,uint256)" "$trader" $((10000 * usdc_units)) --private-key "$deployer_key"
  send "$usdc" "approve(address,uint256)" "$vault" $((10000 * usdc_units)) --private-key "$trader_key"
  send "$vault" "deposit(uint256)" $((10000 * usdc_units)) --private-key "$trader_key"
done
# A trader's deposit is credited once the deposit is final and the trader has declared its eligibility.
for trader_key in "${trader_keys[@]}"; do access_attest "$trader_key"; done
for trader in "${traders[@]}"; do
  credited=""
  for _ in $(seq 1 120); do
    [[ "$(balance_of "$trader")" == 10000 ]] && credited=yes && break
    sleep 0.5
  done
  [[ -n "$credited" ]] || fail "trader $trader was not credited: balance $(balance_of "$trader")"
done
[[ "$(curl -sk "$api/v1/house" | jq -r .nav)" == 5000000 ]] || fail "the house's deposit was not credited"

# This is the load. Each trader runs a loop of its own. In each round, the trader rests a buy limit order at half the
# mark and cancels it, sends a market order, and sends a limit order 5% through the book. The sides of the market and
# limit orders alternate each round. Every request is signed with the trader's next nonce. Each outcome is a line of
# load.log. A rejected request is logged with its reason, and the load goes on after a rejection.
next_nonce() { curl --max-time 5 -skf "$api/v1/accounts/$1/nonce" | jq -er .next_nonce; }
# Posts the request `$5` of kind `$4` to the route `$3`, signed by the key `$1` for the account `$2`, and prints the
# answer. The API reads nonces from a copy of the engine that applies each batch only once the batch is durable. The
# function therefore waits for the copy to pass this request's nonce.
load_request() {
  local key="$1" account="$2" route="$3" kind="$4" body="$5" nonce expires signed raw answer
  nonce="$(next_nonce "$account")" \
    || { echo "nonce unread: http $(curl --max-time 5 -sk -o /dev/null -w '%{http_code}' "$api/v1/accounts/$account/nonce")"; return; }
  expires=$(($(date +%s) * 1000 + 60000))
  signed="$(SIGNER_KEY="${key#0x}" "$access_signer" 31337 "$vault" "$nonce" "$expires" "$kind" "$body" 2>&1)" \
    || { echo "unsigned: $signed"; return; }
  # An answer with no body is logged as its status and time.
  raw="$(curl --max-time 10 -sk -w '\n%{http_code} %{time_total}s' "$api$route" -H 'content-type: application/json' \
    -d "$signed")"
  answer="${raw%$'\n'*}"
  [[ -n "$answer" ]] || answer="http ${raw##*$'\n'}"
  for _ in $(seq 1 20); do
    [[ "$(next_nonce "$account" || echo 0)" -gt "$nonce" ]] && break
    sleep 0.1
  done
  echo "$answer"
}
# Prints the outcome of the answer `$3` for load.log. When the answer holds an event of type `$2`, the outcome is `$1`,
# which is a kind and a trader's index. Otherwise, the outcome is `refused`, the label `$1` and the reason.
outcome() {
  if jq -e --arg type "$2" 'any(.[]?; .type == $type)' <<<"$3" >/dev/null 2>&1; then
    echo "$1"
  else
    local why
    why="$(jq -c 'if type == "array" then ([.[] | select(.type | endswith("rejected")) | .reason][0] // map(.type))
      else (.error? // .) end' <<<"$3" 2>/dev/null | head -n 1)"
    echo "refused $1: ${why:-$(tr -d '\n' <<<"${3:-no answer}")}" | cut -c1-160
  fi
}
# Runs one trader's loop. The argument `$1` is the trader's index in `trader_keys` and `traders`.
run_load() {
  set +e
  local round=0 side key="${trader_keys[$1]}" account="${traders[$1]}" mark answer order_id kind through label
  while true; do
    side=buy
    ((round % 2)) && side=sell
    round=$((round + 1))
    if ! mark="$(curl --max-time 5 -skf "$api/v1/markets" | jq -er '.[] | select(.id == 1) | .mark')"; then
      echo "failed $1"
      sleep 1
      continue
    fi
    kind="$(awk -v mark="$mark" 'BEGIN { printf "{\"kind\":\"limit\",\"price\":\"%.2f\"}", mark / 2 }')"
    answer="$(load_request "$key" "$account" /v1/orders order \
      "{\"account\":\"$account\",\"client_id\":$((round * 10 + 1)),\"market\":1,\"side\":\"buy\",\"qty\":\"0.01\",\"kind\":$kind}")"
    outcome "rested $1" order_accepted "$answer"
    order_id="$(jq -er '.[]? | select(.type == "order_accepted") | .order_id' <<<"$answer" 2>/dev/null)"
    if [[ -n "$order_id" ]]; then
      answer="$(load_request "$key" "$account" /v1/orders/cancel cancel "{\"account\":\"$account\",\"order_id\":$order_id}")"
      outcome "cancelled $1" order_cancelled "$answer"
    fi
    # This reads the mark again, because the resting order and its cancel took some time. A market order quotes the
    # mark that it expects to fill near.
    mark="$(curl --max-time 5 -skf "$api/v1/markets" | jq -er '.[] | select(.id == 1) | .mark')" || mark=""
    [[ -n "$mark" ]] || { echo "failed $1"; sleep 1; continue; }
    # This is assigned separately, because bash 3.2 ends a command substitution at a quoted `)` inside a `for` list.
    through="$(awk -v mark="$mark" -v side="$side" 'BEGIN { printf "{\"kind\":\"limit\",\"price\":\"%.2f\"}", mark * (side == "buy" ? 1.05 : 0.95) }')"
    for kind in "{\"kind\":\"market\",\"quoted\":\"$mark\"}" "$through"; do
      label="market $1"
      [[ "$kind" == "$through" ]] && label="limit $1"
      answer="$(load_request "$key" "$account" /v1/orders order \
        "{\"account\":\"$account\",\"client_id\":$((round * 10 + 2)),\"market\":1,\"side\":\"$side\",\"qty\":\"0.01\",\"kind\":$kind}")"
      outcome "$label" fill "$answer"
    done
    sleep 0.2
  done
}
for index in "${!trader_keys[@]}"; do
  run_load "$index" >>"$work/load.log" 2>/dev/null &
  load_pids+=("$!")
done
# The bookkeeping of the load. `scripts/dev-watch-load-test.sh` tests it against crafted logs.
load_log="$work/load.log"
load_traders=${#trader_keys[@]}
source "$root/scripts/dev-watch-load.sh"
# Fails unless every trader's loop is alive. The failure message names the phase `$1`.
load_alive() {
  local pid
  for pid in "${load_pids[@]}"; do
    kill -0 "$pid" 2>/dev/null || fail "a trader's load stopped $1: $(load_summary)"
  done
}
# Fails unless every trader's loop is alive and each trader has cancelled an order, filled a market order and filled
# a limit order since the counts `$1`. The failure message names the leg `$2`.
load_moved() {
  load_alive "during $2"
  load_grew "$1" || fail "a trader did not cancel, fill a market order and fill a limit during $2: $(load_summary)"
}
# This is `load_moved`, but it first gives every trader up to a minute, counted from the counts `$1`, to go round its
# loop. One trader's round of four signed requests, each of which waits for its nonce, can last longer than a short
# leg.
load_through() {
  local _
  for _ in $(seq 1 120); do
    load_grew "$1" && break
    sleep 0.5
  done
  load_moved "$1" "$2"
}
loaded=""
for _ in $(seq 1 120); do
  load_grew "$(load_counts | sed 's/[0-9][0-9]*/0/g')" && loaded=yes && break
  load_alive "at its start"
  sleep 0.5
done
[[ -n "$loaded" ]] || fail "a trader's load did not cancel, fill a market order and fill a limit: $(load_summary)"
echo "the load is running: $(load_summary)"

vault_has_checkpoint() { [[ "$(cast call "$vault" "hasCheckpoint()(bool)" --rpc-url "$rpc")" == true ]]; }
vault_latest_seq() { cast call "$vault" "latestSeq()(uint64)" --rpc-url "$rpc" | awk '{print $1}'; }
vault_latest_root() { cast call "$vault" "latestRoot()(bytes32)" --rpc-url "$rpc"; }
# Prints the greatest seq that the node's log on disk holds.
last_log_seq() { jq -s 'map(select(.seq != null) | .seq) | max' "$work"/log/[0-9]*.jsonl; }
# Prints the greatest seq that the watcher's copy holds.
copy_seq() { jq -s 'map(select(.seq != null) | .seq) | max' "$work"/watch/copy/[0-9]*.jsonl 2>/dev/null || echo null; }
step "Wait for the node to post a few checkpoints"
posted=""
for _ in $(seq 1 300); do
  kill -0 "$node_pid" 2>/dev/null || fail "node exited while posting"
  if vault_has_checkpoint && [[ "$(vault_latest_seq)" -ge 100 ]]; then posted=yes; break; fi
  sleep 0.5
done
[[ -n "$posted" ]] || fail "the node posted no checkpoint past seq 100 within 150s"
echo "the vault holds a checkpoint at seq $(vault_latest_seq)"

step "Write the watcher's config from config/watch.toml"
pq_key_id="$(curl -sk "$api/v1/attestation" | jq -r .pq_public_key | base64 -d | xxd -p -c 100000 | sed 's/^/0x/' | xargs cast keccak)"
[[ "$pq_key_id" =~ ^0x[0-9a-f]{64}$ ]] || fail "no ML-DSA key id from the node's attestation: $pq_key_id"
python3 - "$root/config/watch.toml" "$work" "$rpc_a_port" "$rpc_b_port" "$rpc_c_port" "$api_port" "$watch_metrics_port" "$pq_key_id" \
  "$watch_poll_ms" >"$work/watch.toml" <<'PY_WATCH'
import re
import sys
from pathlib import Path

source, work, rpc_a, rpc_b, rpc_c, api, metrics, pq, poll_ms = sys.argv[1:]
replacements = {
    'poll_interval = "1s"': f'poll_interval = "{poll_ms}ms"',
    "data/watch-alerts": work + "/watch-alerts",
    "data/watch": work + "/watch",
    "127.0.0.1:8545": "127.0.0.1:" + rpc_a,
    "127.0.0.1:8546": "127.0.0.1:" + rpc_b,
    "127.0.0.1:8547": "127.0.0.1:" + rpc_c,
    "127.0.0.1:8080": "127.0.0.1:" + api,
    "127.0.0.1:9465": "127.0.0.1:" + metrics,
    "0x0000000000000000000000000000000000000000000000000000000000000000": pq,
}
pattern = "|".join(map(re.escape, replacements))
print(re.sub(pattern, lambda match: replacements[match[0]], Path(source).read_text()), end="")
PY_WATCH
for edit in "127.0.0.1:$api_port" "$work/watch\"" "$pq_key_id" "127.0.0.1:$watch_metrics_port" \
  "poll_interval = \"${watch_poll_ms}ms\""; do
  grep -qF "$edit" "$work/watch.toml" || fail "watch config edit missing: $edit"
done

start_watch() {
  "$engine" watch --config "$work/watch.toml" --allow-mock >>"$work/watch.log" 2>&1 &
  watch_pid=$!
}
stop_watch() {
  kill -TERM "$watch_pid" 2>/dev/null || true
  wait "$watch_pid" 2>/dev/null || true
  watch_pid=""
}
# Prints the first `watch_root_mismatch` line that the watcher's log shows after line `$1`. It prints nothing when
# there is no such line.
mismatch_line() { tail -n +"$(($1 + 1))" "$work/watch.log" | grep 'alert="watch_root_mismatch"' | head -n 1 || true; }
log_lines() { wc -l <"$work/watch.log" | tr -d ' '; }

step "Leg 1 (follows): the watcher builds its copy from the archive and the stream and matches what the vault holds"
: >"$work/watch.log"
leg_counts="$(load_counts)"
start_watch
caught=""
for _ in $(seq 1 240); do
  kill -0 "$watch_pid" 2>/dev/null || fail "the watcher exited at startup"
  ours="$(last_log_seq)"
  held="$(copy_seq)"
  if [[ "$held" =~ ^[0-9]+$ && "$ours" =~ ^[0-9]+$ && $((ours - held)) -lt 100 && "$held" -gt 150 ]]; then caught=yes; break; fi
  sleep 0.5
done
[[ -n "$caught" ]] || fail "the watcher's copy (seq $(copy_seq)) did not catch up with the node's log (seq $(last_log_seq))"
# The node posts several checkpoints while the watcher follows, and the watcher matches them.
matched=""
for _ in $(seq 1 120); do
  [[ "$(grep -c 'the vault.s checkpoint matches the replay' "$work/watch.log" || true)" -ge 3 ]] && matched=yes && break
  sleep 0.5
done
[[ -n "$matched" ]] || fail "the watcher matched fewer than three posted checkpoints"
if grep -q 'alert=' "$work/watch.log"; then fail "the watcher raised an alert while the operator was honest: $(grep 'alert=' "$work/watch.log" | head -n 3)"; fi
[[ -n "$(find "$work/watch/evidence" -name heads.jsonl -size +0 2>/dev/null)" ]] || echo "note: no signed head arrived on the stream yet"
load_through "$leg_counts" "leg 1"
echo "PASS: leg 1 (follows): copy at seq $(copy_seq) of $(last_log_seq); $(grep -c 'the vault.s checkpoint matches the replay' "$work/watch.log") checkpoints matched; no alert; under load"

step "Leg 2 (restart from the archive): a watcher that keeps nothing rebuilds its copy from the node's archive"
leg_counts="$(load_counts)"
stop_watch
rm -rf "$work/watch"
before="$(log_lines)"
start_watch
opened=""
for _ in $(seq 1 240); do
  opened="$(tail -n +"$((before + 1))" "$work/watch.log" | grep 'the copy is open' | head -n 1 || true)"
  [[ -n "$opened" ]] && break
  kill -0 "$watch_pid" 2>/dev/null || fail "the watcher started from nothing exited"
  sleep 0.5
done
[[ "$opened" == *"tip=Some"* ]] || fail "the watcher started from nothing opened no copy from the archive: $opened"
matched=""
for _ in $(seq 1 120); do
  [[ "$(tail -n +"$((before + 1))" "$work/watch.log" | grep -c 'the vault.s checkpoint matches the replay' || true)" -ge 2 ]] && matched=yes && break
  sleep 0.5
done
[[ -n "$matched" ]] || fail "the rebuilt watcher matched fewer than two checkpoints"
if tail -n +"$((before + 1))" "$work/watch.log" | grep -q 'alert='; then fail "the rebuilt watcher raised an alert: $(grep 'alert=' "$work/watch.log" | head -n 3)"; fi
load_through "$leg_counts" "leg 2"
echo "PASS: leg 2 (restart from the archive): the copy opened from the archive at ${opened##*tip=} and the vault's checkpoints match; under load"

step "Leg 2b (the short config): a watcher from three providers and an alert route, the deployment read from its release"
# The release's configuration of this deployment is the node's own configuration. It names the API's origin in the
# way that a release names its public domain.
mkdir -p "$work/release"
cp "$work/anvil.toml" "$work/release/anvil.toml"
printf '\n[api.tls.acme]\ndomain = "127.0.0.1:%s"\ndirectory_url = "https://acme.invalid/directory"\ncontact = "mailto:acme@example.com"\n' \
  "$api_port" >>"$work/release/anvil.toml"
cat >"$work/watcher.toml" <<TOML
deployment = "anvil"
data_dir = "$work/watch-short"
metrics = { listen = "127.0.0.1:$short_metrics_port" }
danger_accept_invalid_certs = true
providers = [
  { name = "local-a", rpc_url = "http://127.0.0.1:$rpc_a_port" },
  { name = "local-b", rpc_url = "http://127.0.0.1:$rpc_b_port" },
  { name = "local-c", rpc_url = "http://127.0.0.1:$rpc_c_port" },
]
[alerts]
critical = { url_env = "ENGINE_WATCH_CRITICAL_URL" }
warning = { url_env = "ENGINE_WATCH_WARNING_URL" }
TOML
short=("$engine" watch --release "$work/release" --config "$work/watcher.toml" --allow-mock)
checked="$("${short[@]}" --check)" || fail "the short config does not check"
grep -qxF "operators: https://127.0.0.1:$api_port" <<<"$checked" || fail "the check names other operators: $checked"
grep -qxF "operators' ML-DSA-65 key id: read from the vault" <<<"$checked" \
  || fail "the check does not read the key id from the vault: $checked"
"${short[@]}" >"$work/watch-short.log" 2>&1 &
short_pid=$!
opened=""
for _ in $(seq 1 240); do
  opened="$(grep 'the copy is open' "$work/watch-short.log" | head -n 1 || true)"
  [[ -n "$opened" ]] && break
  kill -0 "$short_pid" 2>/dev/null || fail "the short-config watcher exited: $(tail -n 5 "$work/watch-short.log")"
  sleep 0.5
done
[[ "$opened" == *"tip=Some"* ]] || fail "the short-config watcher opened no copy from the archive: $opened"
grep "the operators' ML-DSA-65 key is the one the vault records" "$work/watch-short.log" | grep -qF "key_id=$pq_key_id" \
  || fail "the short-config watcher did not read the attested key id $pq_key_id from the vault"
matched=""
for _ in $(seq 1 120); do
  [[ "$(grep -c 'the vault.s checkpoint matches the replay' "$work/watch-short.log" || true)" -ge 2 ]] && matched=yes && break
  sleep 0.5
done
[[ -n "$matched" ]] || fail "the short-config watcher matched fewer than two checkpoints"
if grep -q 'alert=' "$work/watch-short.log"; then fail "the short-config watcher raised an alert: $(grep 'alert=' "$work/watch-short.log" | head -n 3)"; fi
kill -TERM "$short_pid" 2>/dev/null || true
wait "$short_pid" 2>/dev/null || true
short_pid=""
echo "PASS: leg 2b (the short config): the deployment read from its release, the key id from the vault, and the vault's checkpoints match"

step "Leg 3 (a false checkpoint, mid-load): the signer's key posts a root the log does not reach; the watcher pages"
# The vault's checkpoint store. It accepts and stores the vault's checkpoints.
store="$(cast call "$vault" "checkpointStore()(address)" --rpc-url "$rpc")"
# The store's checkpoint tuple has these fields in order: seq, root, hasParent, parentSeq, parentRoot, prefix, stamp,
# inputs, epoch, turn, position, release, generation, sealLink and points. The field `stamp` is the timestamp.
checkpoint_type="(uint64,bytes32,bool,uint64,bytes32,bytes32,uint64,bytes32,uint64,uint64,uint16,bytes32,uint64,bytes32,bytes32)"
zero_word="0x0000000000000000000000000000000000000000000000000000000000000000"
# Prints the false checkpoint as a tuple. Its seq is `$1`, and its parent is the seq `$2` with the root `$3`. Its
# timestamp is `$4` ms, and its signer epoch is `$5`. Its prefix, inputs, seal link and points are zero. Its assignment
# is zero too, because no turn runs.
false_checkpoint() { echo "($1,$false_root,true,$2,$3,$zero_word,$4,$zero_word,$5,0,0,$zero_word,0,$zero_word,$zero_word)"; }
# Prints the bytes that `CheckpointStore.checkpointDigest` hashes for `false_checkpoint "$@"`. They are the
# `abi.encodePacked` encoding of "engine.checkpoint.v3", the chain id, the vault's address, which is not the store's
# address, and every field in order. They are 323 bytes long.
checkpoint_preimage() {
  python3 - "$vault" "$false_root" "$zero_word" "$@" <<'PY_DIGEST'
import sys

vault, root, zero, seq, parent_seq, parent_root, stamp, epoch = sys.argv[1:]
word = lambda value: bytes.fromhex(value.removeprefix("0x"))
u64 = lambda value: int(value).to_bytes(8, "big")
data = b"engine.checkpoint.v3" + u64(31337) + word(vault) + u64(seq) + word(root)
data += b"\x01" + u64(parent_seq) + word(parent_root) + word(zero) + u64(stamp) + word(zero) + u64(epoch)
data += u64(0) + (0).to_bytes(2, "big") + word(zero) + u64(0) + word(zero) + word(zero)
assert len(data) == 323, len(data)
sys.stdout.write("0x" + data.hex())
PY_DIGEST
}
# Prints the timestamp, in milliseconds, that the store holds for the checkpoint `$1`. It is the tenth word of the
# checkpoint's record.
stored_stamp() {
  local record
  record="$(cast call "$store" "checkpointAt(uint64)" "$1" --rpc-url "$rpc")"
  cast to-dec "0x${record:$((2 + 9 * 64)):64}"
}
before="$(log_lines)"
# The false checkpoint is posted while the load is filling and cancelling orders.
leg_counts="$(load_counts)"
load_through "$leg_counts" "leg 3, before the post"
# Prints why `postCheckpoint` would revert now for the false checkpoint `$1`, with the signatures `$2` and `$3`, as
# `cast call` reports it. It prints nothing when the call would not revert.
post_reverts() {
  cast call "$store" "postCheckpoint($checkpoint_type,bytes,bytes)" "$1" "$2" "$3" --gas-limit 3000000 \
    --from "$(cast wallet address --private-key "$thief_relayer_key")" --rpc-url "$rpc" 2>&1 >/dev/null || true
}
# Returns success when the revert message `$1` shows that the vault's latest checkpoint has moved, because another
# post extended it first.
stale_parent() {
  local error
  for error in 'CheckpointParentMismatch()' 'CheckpointNotExtended()'; do
    [[ "$1" == *"$(cast sig "$error")"* || "$1" == *"${error%()}"* ]] && return 0
  done
  return 1
}
false_seq=""
for attempt in 1 2 3 4 5 6 7 8; do
  parent_seq="$(vault_latest_seq)"
  parent_root="$(vault_latest_root)"
  # This is a command that the log holds and that has no checkpoint of its own. It is the command after the vault's
  # latest checkpoint.
  false_seq=$((parent_seq + 1))
  # The checkpoint's timestamp is the time of the latest block, to which the store holds a timestamp. When the parent's
  # timestamp is later, the checkpoint takes that one, because no timestamp may precede its parent's. The checkpoint
  # is signed under the vault's current signer epoch.
  stamp=$(($(cast block latest --field timestamp --rpc-url "$rpc") * 1000))
  parent_stamp="$(stored_stamp "$parent_seq")"
  if ((parent_stamp > stamp)); then stamp="$parent_stamp"; fi
  epoch="$(cast call "$vault" "signerEpoch()(uint64)" --rpc-url "$rpc" | awk '{print $1}')"
  checkpoint="$(false_checkpoint "$false_seq" "$parent_seq" "$parent_root" "$stamp" "$epoch")"
  digest="$(cast keccak "$(checkpoint_preimage "$false_seq" "$parent_seq" "$parent_root" "$stamp" "$epoch")")"
  [[ "$(cast call "$store" "checkpointDigest($checkpoint_type)(bytes32)" "$checkpoint" --rpc-url "$rpc")" == "$digest" ]] \
    || fail "the scenario's v3 digest is not the checkpoint store's"
  signature="$(cast wallet sign --no-hash --private-key "$mock_key" "$digest")"
  [[ "$signature" =~ ^0x[0-9a-f]{130}$ ]] || fail "no 65-byte signature for the false checkpoint"
  # This is the checkpoint's ML-DSA half. It is a signature over `engine.hybrid.v1 ‖ digest`, in the way that the enclave
  # signs.
  pq_signature="$("$mock_pq_sign" "$digest")" || fail "no ML-DSA half for the false checkpoint"
  # The store's ML-DSA check is real. The store rejects the same checkpoint when its ML-DSA half is junk.
  why="$(post_reverts "$checkpoint" "$signature" 0x00)"
  if stale_parent "$why"; then
    echo "the vault's latest moved (attempt $attempt); reading it again"
    false_seq=""
    continue
  fi
  [[ "$why" == *"$(cast sig 'InvalidPqSignature()')"* || "$why" == *InvalidPqSignature* ]] \
    || fail "the checkpoint store did not refuse a junk ML-DSA half: ${why:-it took it}"
  # `cast` exits with status 0 for a mined receipt that reverted, so the receipt's status decides whether the post
  # landed. The store's ML-DSA check costs about 1.6 million gas.
  out="$(cast send "$store" "postCheckpoint($checkpoint_type,bytes,bytes)" "$checkpoint" "$signature" "$pq_signature" \
    --gas-limit 3000000 --private-key "$thief_relayer_key" --rpc-url "$rpc" --json)" ||
    fail "the false post failed (cast's error is above)"
  if [[ "$(jq -r .status <<<"$out")" == 0x1 ]]; then
    received_ms="$(python3 -c 'import time; print(int(time.time() * 1000))')"
    break
  fi
  # The script retries only when the node's own post landed between the read and the send, which leaves a stale
  # parent.
  why="$(post_reverts "$checkpoint" "$signature" "$pq_signature")"
  stale_parent "$why" || fail "the false post reverted: ${why:-and replays without a revert}"
  echo "the false post reverted on a stale parent (attempt $attempt); reading the vault's latest again"
  false_seq=""
done
[[ -n "$false_seq" ]] || fail "the false checkpoint did not land in 8 attempts"
[[ "$(vault_latest_root)" == "$false_root" ]] || fail "the vault's latest root is not the false root"
echo "the vault accepted a checkpoint at seq $false_seq with root $false_root"
paged=""
for _ in $(seq 1 60); do
  line="$(mismatch_line "$before")"
  [[ -n "$line" ]] && paged="$line" && break
  kill -0 "$watch_pid" 2>/dev/null || fail "the watcher exited after the false post"
  sleep 0.5
done
[[ -n "$paged" ]] || fail "the watcher raised no watch_root_mismatch within 30s of the false post"
# This checks the bound against the chain. The page must come no later than the first block after the posting's block,
# plus the poll interval. Block timestamps are whole seconds, so that block existed by the end of the second of its
# timestamp.
posted_block=$(($(jq -r .blockNumber <<<"$out")))
posted_ts="$(cast block "$posted_block" --field timestamp --rpc-url "$rpc")"
for _ in $(seq 1 50); do
  next_ts="$(cast block $((posted_block + 1)) --field timestamp --rpc-url "$rpc" 2>/dev/null || true)"
  [[ "$next_ts" =~ ^[0-9]+$ ]] && break
  sleep 0.2
done
[[ "$next_ts" =~ ^[0-9]+$ ]] || fail "no block followed the posting's block $posted_block"
# A chain whose timestamps are ahead of the wall clock would loosen the bound.
((posted_ts * 1000 <= received_ms + 1000)) || fail "block $posted_block's timestamp $posted_ts is ahead of the receipt at ${received_ms} ms"
paged_ms="$(python3 -c 'import sys, datetime; print(int(datetime.datetime.fromisoformat(sys.argv[1].replace("Z", "+00:00")).timestamp() * 1000))' "${paged%% *}")"
deadline_ms=$(((next_ts + 1) * 1000 + watch_poll_ms))
echo "posting: block $posted_block at ${posted_ts}s, receipt at ${received_ms} ms; next block at ${next_ts}s; page at ${paged_ms} ms," \
  "$((paged_ms - posted_ts * 1000)) ms after the posting block's second; deadline ${deadline_ms} ms (next block's second + ${watch_poll_ms} ms poll)"
((paged_ms <= deadline_ms)) || fail "the page came $((paged_ms - deadline_ms)) ms after the first block after the posting plus the poll interval"
grep -qF "seq=$false_seq" <<<"$paged" || fail "the page does not name seq $false_seq: $paged"
grep -qF "$false_root" <<<"$paged" || fail "the page does not name the posted root: $paged"
grep -q "replay none: the copy holds no checkpoint there" <<<"$paged" || fail "the page does not say what the copy holds: $paged"
echo "PASS: leg 3 (false checkpoint): Critical watch_root_mismatch for seq $false_seq, $((paged_ms - posted_ts * 1000)) ms after its block's second, within the next block and a poll; under load"

step "Leg 4 (restart): the node refuses the foreign checkpoint and stops; a watcher that keeps its copy pages the same"
stopped=""
for _ in $(seq 1 120); do
  kill -0 "$node_pid" 2>/dev/null || { stopped=yes; break; }
  sleep 0.5
done
[[ -n "$stopped" ]] || fail "the node did not stop after the foreign checkpoint"
wait "$node_pid" 2>/dev/null || true
node_pid=""
grep -q 'alert="checkpoint_conflict"' "$work/node.log" || fail "the node stopped without checkpoint_conflict"
for pid in "${load_pids[@]}"; do
  kill "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
done
load_pids=()
echo "the node stopped on checkpoint_conflict, which ended the load: $(load_summary)"
stop_watch
before="$(log_lines)"
start_watch
paged=""
for _ in $(seq 1 120); do
  line="$(mismatch_line "$before")"
  [[ -n "$line" ]] && paged="$line" && break
  kill -0 "$watch_pid" 2>/dev/null || fail "the restarted watcher exited"
  sleep 0.5
done
[[ -n "$paged" ]] || fail "the watcher that kept its copy did not page again"
grep -qF "seq=$false_seq" <<<"$paged" || fail "the restarted page does not name seq $false_seq: $paged"
grep -qF "$false_root" <<<"$paged" || fail "the restarted page does not name the posted root: $paged"
echo "PASS: leg 4 (restart): the page names seq $false_seq and the posted root"

step "Leg 5 (a late start): a watcher that starts after the node has stopped reads the bucket alone"
# The prebuilt lane of CI has no compiled library tests, and the job `dev-scenario-tests` runs the same test on its
# cached build.
if [[ -n "${WATCH_SKIP_LATE:-}" ]]; then
  echo "SKIP: leg 5 (late start): WATCH_SKIP_LATE is set; scripts/dev-watch-late.sh runs it"
else
  # In the test, a real sequencer uploads to the loopback stand-in for the bucket under a stand-in vault, and a false
  # checkpoint is posted. The node then stops, and a watcher with nothing kept reads the bucket
  # (`scripts/dev-watch-late.sh`).
  "$root/scripts/dev-watch-late.sh" >"$work/late.log" 2>&1 || { tail -n 30 "$work/late.log" >&2; fail "the late-start test failed"; }
  grep -q '^PASS: a late watcher reads the bucket alone' "$work/late.log" || fail "the late-start test did not pass"
  echo "PASS: leg 5 (late start): $(grep '^PASS: a late watcher' "$work/late.log")"
fi

step "Leg 6 (proves and is paid): a watcher proves a forged checkpoint on chain and collects the struck member's bond"
# The prebuilt lane of CI has no compiled library tests. The job `dev-daily-rotation` runs the same test beside the
# strike scenario.
if [[ -n "${WATCH_SKIP_PROVES:-}" ]]; then
  echo "SKIP: leg 6 (proves and is paid): WATCH_SKIP_PROVES is set; scripts/dev-watch-proves.sh runs it"
else
  "$root/scripts/dev-watch-proves.sh" >"$work/proves.log" 2>&1 || { tail -n 40 "$work/proves.log" >&2; fail "the proof test failed"; }
  grep -q '^PASS: past the challenge window the watcher settled the reward' "$work/proves.log" || fail "the proof test did not pass"
  grep '^PASS:' "$work/proves.log"
  echo "PASS: leg 6 (proves and is paid)"
fi
echo "dev-watch: all legs passed"
