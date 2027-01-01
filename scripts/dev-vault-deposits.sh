#!/usr/bin/env bash
# This script is the dev scenario of vault deposits. It runs a node on `config/anvil.toml` against a local Anvil chain
# and checks that the node credits each deposit exactly once.
#
# The scenario runs these steps:
#   1. It starts Anvil and deploys a mock USDC and the vault.
#   2. It starts a node with `custody.provider = "evm"` against them. Before that, it starts a node that never gets
#      trusted time. That first boot must record no custody progress before the log's first command.
#   3. It deposits as a trader, deposits for the trader from another account, and deposits as the house. It
#      restarts the node part of the way through, once with a forged forward host cursor, and deposits again.
#   4. It reorganises a deposit away before the deposit is final, and then includes the same transaction again.
#
# The script passes when every deposit is credited once, and only after the configured confirmations. It also checks
# that the house's NAV equals the house deposits and that the node's log replays.
#
# Other scenarios run this script with an extra variable set. `RPC_QUORUM_SCENARIO=1` also tests lying providers,
# provider outages and recovery. `ACCESS_ENFORCEMENT_SCENARIO=1` and `QUOTES_SCENARIO=1` source the case files
# `dev-access-cases.sh` and `dev-quotes-cases.sh`. `DEPOSIT_FINALITY_SCENARIO=1` runs only the finality test, which
# is the scenario of `dev-deposit-finality.sh`.
#
# The script needs anvil, forge, cast, curl, jq and python3, and the contract dependencies (`forge soldeer install` in
# contracts/). The variables ANVIL_PORT, API_PORT and METRICS_PORT replace the default ports 8545, 8080 and 9464. The
# variables RPC_A_PORT, RPC_B_PORT and RPC_C_PORT replace the ports of the local proxies, which are 18545, 18546 and
# 18547. ALERT_CLEAR_SECONDS, which is 5 by default, limits how long a provider Warning may stay open.
# TIME_CLEAR_SECONDS, which is 30 by default, limits how long a `trusted_time_no_sample` Warning may stay open. The
# script pays out no withdrawal. It checks that the node rejects withdrawals, because no on-chain payouts exist.
# `dev-withdrawals.sh` tests withdrawals that pay out.
set -euo pipefail

# The node requires a route for Critical alerts. A closed local port stands in for it. The quorum scenario checks
# that the node emits alerts by reading the node log. The alert-routing scenario tests delivery separately.
export ENGINE_ALERTS_CRITICAL_URL="http://127.0.0.1:9/alerts"

root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
anvil_port="${ANVIL_PORT:-8545}"
api_port="${API_PORT:-8080}"
metrics_port="${METRICS_PORT:-9464}"
rpc="http://127.0.0.1:$anvil_port"
# The node serves its API over TLS with a key that it generates at startup, so curl does not verify the certificate.
api="https://127.0.0.1:$api_port"
# Anvil's default test mnemonic. Account 0 deploys the contracts, account 1 trades, and account 2 funds the house.
mnemonic="test test test test test test test test test test test junk"
key() { cast wallet private-key --mnemonic "$mnemonic" --mnemonic-index "$1"; }
deployer_key="$(key 0)"
trader_key="$(key 1)"
house_key="$(key 2)"
trader="$(cast wallet address --private-key "$trader_key" | tr '[:upper:]' '[:lower:]')"
usdc_units=1000000
anvil_pid=""
node_pid=""
access_fixture_pid=""
proxy_pids=()
rpc_a_port="${RPC_A_PORT:-18545}"
rpc_b_port="${RPC_B_PORT:-18546}"
rpc_c_port="${RPC_C_PORT:-18547}"

# Fails when the node log holds an alert that is not in `$1`, a list whose names are separated by `|`. One kind of
# alert is excepted. It is a Warning that a retry clears, such as an RPC provider or a deposit read that has not
# caught up.
# The function tolerates such a Warning and logs it when it resolves within ALERT_CLEAR_SECONDS. It fails when the
# Warning lasts longer or never resolves. A wrong outcome fails the scenario's own checks in any case. `$2` names
# the phase for the failure message.
alert_clear_seconds="${ALERT_CLEAR_SECONDS:-5}"
# A missed public Roughtime round raises the Warning `trusted_time_no_sample` until the next round. The next round
# comes after the config's interval of 10 s plus its query timeout of 15 s. The sequencer halts only after a grace
# period of 60 s.
time_clear_seconds="${TIME_CLEAR_SECONDS:-30}"
audit_alerts() {
  local out status=0 deadline=$((SECONDS + time_clear_seconds + 2))
  while :; do
    out="$(python3 -I "$root/scripts/dev-alert-audit.py" audit "$work/node.log" --allow "$1" \
      --transient 'custody_rpc_provider_failed|custody_rpc_provider_disagreed|custody_rpc_failed|custody_chain_unsettled|trusted_time_no_sample='"$time_clear_seconds" \
      --window "$alert_clear_seconds")" && status=0 || status=$?
    # Status 2 means that a transient alert is open but younger than its window. Wait for the rest of the window, in
    # case the alert clears.
    if [[ "$status" == 2 && "$SECONDS" -lt "$deadline" ]]; then sleep 1; continue; fi
    break
  done
  grep '^tolerated' <<< "$out" || true
  [[ "$status" == 0 ]] || fail "unexpected alert $2: $out"
}

cleanup() {
  [[ -n "$access_fixture_pid" ]] && kill "$access_fixture_pid" 2>/dev/null || true
  [[ -n "$node_pid" ]] && kill "$node_pid" 2>/dev/null || true
  [[ -n "$anvil_pid" ]] && kill "$anvil_pid" 2>/dev/null || true
  for pid in "${proxy_pids[@]}"; do kill "$pid" 2>/dev/null || true; done
  if [[ -n "${SCENARIO_LOG_DIR:-}" ]]; then
    mkdir -p "$SCENARIO_LOG_DIR"
    cp "$work"/*.log "$SCENARIO_LOG_DIR/" 2>/dev/null || true
    if [[ "${DEPOSIT_FINALITY_SCENARIO:-0}" == "1" ]]; then
      cp "$work/anvil.toml" "$SCENARIO_LOG_DIR/finality-config.toml" 2>/dev/null || true
      [[ -d "$work/log" ]] && cp -R "$work/log" "$SCENARIO_LOG_DIR/finality-log" || true
    fi
  fi
  rm -rf "$work"
}
trap cleanup EXIT

step() { echo "==> $*"; }
fail() {
  echo "FAIL: $*" >&2
  [[ -f "$work/node.log" ]] && tail -n 40 "$work/node.log" >&2
  exit 1
}

# Calls the shell function `$1` until it prints `$2`, for up to 20 seconds, and fails if it does not.
wait_for() {
  local got=""
  for _ in $(seq 1 100); do
    got="$("$1")"
    [[ "$got" == "$2" ]] && return 0
    sleep 0.2
  done
  fail "$1: expected $2, got $got"
}

# Waits long enough for several watcher polls, then checks that the shell function `$1` still prints `$2`.
stays() {
  sleep 1.5
  local got
  got="$("$1")"
  [[ "$got" == "$2" ]] || fail "$1: expected $2 to hold, got $got"
}

trader_balance() { curl -sk "$api/v1/accounts/$trader" | jq -r '.balance // "none"'; }
fictional_balance() { curl -sk "$api/v1/accounts/0xabababababababababababababababababababab" | jq -r '.balance // "none"'; }
house_nav() { curl -sk "$api/v1/house" | jq -r '.nav'; }
rescanned_deposits() {
  jq -sr '[.[] | select(.entry == "command" and .cmd.type == "custody_finalised") | .cmd.deposit_count] | last // "none"' "$work"/log/[0-9]*.jsonl 2>/dev/null || echo none
}
progress_tip() {
  jq -sr '[.[] | select(.entry == "command" and .cmd.type == "custody_finalised") | .cmd.block] | last // "none"' "$work"/log/[0-9]*.jsonl
}
pending_deposits() { curl -sf "http://127.0.0.1:$metrics_port/metrics" | awk '$1 == "engine_access_pending_deposits" { print $2 }'; }
log_commands() {
  local n=0 f
  for f in "$work"/log/[0-9]*.jsonl; do
    [[ -f "$f" ]] && n=$((n + $(jq -c 'select(.entry == "command")' "$f" | wc -l)))
  done
  echo "$n"
}
mine() { cast rpc anvil_mine "$(printf '0x%x' "$1")" --rpc-url "$rpc" >/dev/null; }
# A mined receipt makes `cast send` exit with status 0 whether the call took effect or reverted. The script therefore
# checks the receipt's status.
send() {
  local out
  out="$(cast send "$@" --rpc-url "$rpc" --json)" || fail "cast send $1 $2 failed"
  [[ "$(jq -r .status <<<"$out")" == 0x1 ]] || fail "cast send $1 $2 reverted in $(jq -r .transactionHash <<<"$out")"
}
# Publishes the signed transaction `$1` and checks that it took effect, in the same way as `send`.
publish() {
  local out
  out="$(cast publish "$1" --rpc-url "$rpc")" || fail "cast publish failed"
  [[ "$(jq -r .status <<<"$out")" == 0x1 ]] || fail "a published transaction reverted in $(jq -r .transactionHash <<<"$out")"
}

# Starts the node with the config `$1`, which is the scenario's config by default. The node logs to the file `$2`,
# which is node.log by default.
start_node() {
  curl -sk "$api/v1/health" >/dev/null 2>&1 && fail "port $api_port already serves an API"
  "$engine" run --config "${1:-$work/anvil.toml}" >>"${2:-$work/node.log}" 2>&1 &
  node_pid=$!
  for _ in $(seq 1 100); do
    kill -0 "$node_pid" 2>/dev/null || fail "node exited at startup"
    curl -skf "$api/v1/health" >/dev/null && return 0
    sleep 0.2
  done
  fail "node did not come up"
}

stop_node() {
  kill -TERM "$node_pid"
  wait "$node_pid" || fail "node did not shut down cleanly"
  node_pid=""
}

step "The alert audit tolerates a quick-clearing provider warning and fails a persisting one"
python3 -I "$root/scripts/dev-alert-audit.py" selftest

# The build comes first, so that a slow build cannot leave the chain's head stale by the time the node starts.
step "Build the node"
cargo build -q --locked -p engine-node --manifest-path "$root/Cargo.toml"
source "$root/scripts/dev-access-fixture.sh"
build_access_tools
# The target directory may not be the default one, because `CARGO_TARGET_DIR` or `build.target-dir` can move it.
# This command finds the directory that Cargo used.
engine="$(cargo metadata --format-version 1 --no-deps --manifest-path "$root/Cargo.toml" | jq -r .target_directory)/debug/engine"

step "Start Anvil; with one slot per epoch its safe block trails the head by one"
cast block-number --rpc-url "$rpc" >/dev/null 2>&1 && fail "port $anvil_port already serves an RPC"
anvil --port "$anvil_port" --slots-in-an-epoch 1 --silent &
anvil_pid=$!
anvil_up=""
for _ in $(seq 1 50); do
  kill -0 "$anvil_pid" 2>/dev/null || fail "anvil exited at startup"
  cast block-number --rpc-url "$rpc" >/dev/null 2>&1 && anvil_up=yes && break
  sleep 0.2
done
[[ -n "$anvil_up" ]] || fail "anvil did not come up"

step "Deploy the mock USDC, the ML-DSA-65 stack, the vault and the MONKEY minter"
cd "$root/contracts"
# `--constructor-args` takes every argument after it, so the contract comes first and its arguments come last.
create() { forge create --rpc-url "$rpc" --private-key "$deployer_key" --broadcast --json "$@" | jq -r '.deployedTo'; }
usdc="$(create test/mocks/MockUSDC.sol:MockUSDC)"
# The timelock is deployed from account 2, not account 0. Account 0's nonces 0 to 2 therefore stay for the token, the
# vault and the minter, whose addresses `config/anvil.toml` names.
governance="$(forge create --rpc-url "$rpc" --private-key "$house_key" --broadcast --json \
  dependencies/@openzeppelin-contracts-5.7.0/governance/TimelockController.sol:TimelockController \
  --constructor-args 1 "[$trader]" '[0x0000000000000000000000000000000000000000]' \
  0x0000000000000000000000000000000000000000 | jq -r '.deployedTo')"
# The ML-DSA-65 stack and the exit verifier's blueprint are also deployed from a separate account, account 6, for
# the same reason.
source "$root/scripts/dev-pq-stack.sh"
deploy_pq_stack "$(key 6)"
# The vault's guardian is the trader, who is also the timelock's proposer, in the same way as the deployment's
# multisig. The exit period, the claim window and the deposit staleness are thirty days each, which is longer than
# anything that this scenario waits for. The trader stands in for the signer, under the placeholder PQ key id. This
# config posts no checkpoints, so the signer never signs. The vault creates its exit verifier from the blueprint that
# `deploy_exit_verifier_blueprint` deploys below.
deploy_exit_verifier_blueprint "$(key 6)"
vault="$(create src/Vault.sol:Vault --constructor-args "$usdc" "$trader" "$(pq_placeholder_id)" "$pq_verifier" "$exit_verifier_blueprint" \
  "$governance" "$trader" "(2592000,2592000,2592000)" "(900,1,10000,86400,0x0000000000000000000000000000000000000000,1048576)" "[]")"
# The MONKEY period budget is 1 MONKEY. The emission schedule starts at the chain's current time. Both are
# development values, not production parameters.
minter="$(create src/MonkeyMinter.sol:MonkeyMinter --constructor-args "$governance" 1000000000000000000 \
  "$(cast block latest --field timestamp --rpc-url "$rpc")")"

export DEV_DEPOSIT_TOPIC="$(cast keccak 'Deposited(uint256,address,address,uint256)')"
cd "$root"
grep -qi "vault = \"$vault\"" config/anvil.toml || fail "vault deployed at $vault, not the address config/anvil.toml names"
grep -qi "usdc = \"$usdc\"" config/anvil.toml || fail "USDC deployed at $usdc, not the address config/anvil.toml names"
grep -qi "minter = \"$minter\"" config/anvil.toml || fail "minter deployed at $minter, not the address config/anvil.toml names"
for funder_key in "$trader_key" "$house_key"; do
  funder="$(cast wallet address --private-key "$funder_key")"
  send "$usdc" "mint(address,uint256)" "$funder" $((10000000 * usdc_units)) --private-key "$deployer_key"
  send "$usdc" "approve(address,uint256)" "$vault" $((10000000 * usdc_units)) --private-key "$funder_key"
done

step "Start three local RPC proxies"
for port in "$rpc_a_port" "$rpc_b_port" "$rpc_c_port"; do
  python3 "$root/scripts/dev-rpc-proxy.py" --port "$port" --target "$rpc" --lie-file "$work/lie-$port" >"$work/proxy-$port.log" 2>&1 &
  proxy_pids+=("$!")
  for _ in $(seq 1 100); do
    kill -0 "${proxy_pids[${#proxy_pids[@]}-1]}" 2>/dev/null || fail "proxy exited"
    cast block-number --rpc-url "http://127.0.0.1:$port" >/dev/null 2>&1 && break
    sleep 0.1
  done
done

step "A first boot without trusted time records no custody progress"
# The script replaces each token of the original config in a single pass. A replaced port therefore cannot match a
# later replacement.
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
}
pattern = "|".join(map(re.escape, replacements))
print(re.sub(pattern, lambda match: replacements[match[0]], Path(source).read_text()), end="")
PY_CONFIG
if [[ "${DEPOSIT_FINALITY_SCENARIO:-0}" == "1" ]]; then
  step "Prove confirmed collateral, finality-gated approval, and exact-once reversal through the real watcher/quorum/sequencer"
  CARGO_TERM_COLOR=never ENGINE_FINALITY_FIXTURE="$work/anvil.toml" ENGINE_FINALITY_RPC="$rpc" ENGINE_FINALITY_TEST_KEY="$trader_key" \
    cargo test -p engine-node --lib --locked custody::tests::anvil_finality::anvil_confirmation_finality_scenario -- --ignored --exact | tee "$work/finality-test.log"
  grep -q '^test result: ok. 1 passed; 0 failed;' "$work/finality-test.log" || fail "finality scenario did not execute exactly one successful test"
  echo "PASS: immediate trade; finalised-only approval headroom; finality release; canonical debit and Critical"
  echo "Approval eligibility was exercised through the sequencer; no physical payout or HTTP cash-out was attempted."
  exit 0
fi
start_access_fixture
write_access_config "$work/anvil.toml"
# Every Roughtime server in this config points at a closed local port, so no sample arrives and the node sequences
# nothing. The watcher may read the chain. It cannot store finalised progress or unlock principal outside the log.
# The time alerts of this boot are expected, and they go to a separate log file, not node.log.
sed -E 's#^address = ".*"#address = "127.0.0.1:9"#' "$work/anvil.toml" >"$work/anvil-no-time.toml"
start_node "$work/anvil-no-time.toml" "$work/node-no-time.log"
stays log_commands 0
[[ ! -f "$work/custody-cursor.json" ]] || fail "custody persisted a host cursor before trusted sequencing"
stop_node

step "Start the node with EVM custody and replayed progress"
start_node
[[ "$(house_nav)" == "0" ]] || fail "genesis credited house capital under EVM custody"
code="$(curl -sk -o /dev/null -w '%{http_code}' -X POST "$api/v1/dev/deposit" \
  -H 'content-type: application/json' -d "{\"account\":\"$trader\",\"amount\":\"1\"}")"
[[ "$code" == "404" ]] || fail "the mock-only deposit endpoint answered $code under EVM custody"
code="$(curl -sk -o /dev/null -w '%{http_code}' -X POST "$api/v1/withdrawals" \
  -H 'content-type: application/json' -d "{\"account\":\"$trader\",\"amount\":\"1\"}")"
[[ "$code" == "401" ]] || fail "an unsigned withdrawal answered $code under EVM custody"
signed="$(access_request "$trader_key" withdrawal)"
code="$(curl --max-time 10 -sk -o /dev/null -w '%{http_code}' "$api/v1/withdrawals" -H 'content-type: application/json' -d "$signed")"
[[ "$code" == "403" ]] || fail "a never-credited signed withdrawal answered $code"

step "A first trader deposit waits for finality, then for the trader's declaration, and credits once"
send "$vault" "deposit(uint256)" $((1000 * usdc_units)) --private-key "$trader_key"
stays trader_balance none
mine 2
stays trader_balance none
mine 1
wait_for pending_deposits 1
stays trader_balance none
access_attest "$trader_key"
wait_for trader_balance 1000
wait_for pending_deposits 0

step "An allowed signed withdrawal is refused in the log until on-chain payouts exist"
signed="$(access_request "$trader_key" withdrawal)"
events="$(access_post /v1/withdrawals "$signed")"
jq -e 'any(.[]; .type == "withdrawal_rejected" and .reason.kind == "payout_unavailable")' <<< "$events" >/dev/null || fail "EVM payout guard did not refuse the allowed request"
[[ "$(trader_balance)" == "1000" ]] || fail "a refused withdrawal changed the trader balance"

step "A house deposit adds house capital"
send "$vault" "depositToHouse(uint256)" $((5000000 * usdc_units)) --private-key "$house_key"
mine 3
wait_for house_nav 5000000

step "A deposit another account makes for the trader credits the trader"
send "$vault" "depositFor(address,uint256)" "$trader" $((50 * usdc_units)) --private-key "$house_key"
mine 3
wait_for trader_balance 1050
payer="$(cast wallet address --private-key "$house_key" | tr '[:upper:]' '[:lower:]')"
[[ "$(curl -sk "$api/v1/accounts/$payer" | jq -r '.balance // "none"')" == "none" ]] || fail "the paying account was credited"
[[ "$(house_nav)" == "5000000" ]] || fail "a deposit for the trader changed house NAV"

step "A deposit made while the node is down is credited after the restart"
stop_node
send "$vault" "deposit(uint256)" $((250 * usdc_units)) --private-key "$trader_key"
mine 3
start_node
wait_for trader_balance 1300

step "A forged forward host cursor cannot skip replayed custody progress"
stop_node
python3 - "$work/custody-cursor.json" "$vault" <<'PY_CURSOR'
import json
import sys
from pathlib import Path
Path(sys.argv[1]).write_text(json.dumps({"chain_id": 31337, "vault": sys.argv[2], "next_block": 999999,
    "next_deposit_id": 999999, "log_seq": None, "last_block_hash": None, "crediting": None}))
PY_CURSOR
start_node
mine 1
expected_tip="$(cast rpc eth_getBlockByNumber safe false --rpc-url "$rpc" | python3 -c 'import json,sys; print(int(json.load(sys.stdin)["number"], 16) - 2)')"
wait_for progress_tip "$expected_tip"
wait_for rescanned_deposits 4
stays trader_balance 1300
[[ "$(house_nav)" == "5000000" ]] || fail "house NAV changed on the rescan"

step "A deposit reorged away before it is final is never credited"
snapshot="$(cast rpc evm_snapshot --rpc-url "$rpc" | tr -d '"')"
nonce="$(cast nonce "$trader" --rpc-url "$rpc")"
# A deposit takes about 220,000 gas, including the vault's deposit counter, so the limit of 400,000 leaves room.
raw="$(cast mktx "$vault" "deposit(uint256)" $((77 * usdc_units)) --private-key "$trader_key" --nonce "$nonce" \
  --gas-limit 400000 --rpc-url "$rpc")"
publish "$raw"
mine 1
stays trader_balance 1300
cast rpc evm_revert "$snapshot" --rpc-url "$rpc" >/dev/null
mine 5
stays trader_balance 1300

step "The same transaction included again is credited once"
publish "$raw"
mine 3
wait_for trader_balance 1377
mine 3
stays trader_balance 1377

# Ordinary deposits, restarts, rescans and reorganisations must raise no alerts in either mode. An RPC provider may
# still raise a Warning for a short time, for example when it has not yet reached the common final block, and then
# clear it. The function `audit_alerts` tolerates that case.
audit_alerts "" "before fault injection"
expected_deposits=5
if [[ "${RPC_QUORUM_SCENARIO:-0}" == "1" ]]; then
  step "A fictional deposit from one provider is ignored and alerted"
  touch "$work/lie-$rpc_c_port"
  mine 5
  stays trader_balance 1377
  [[ "$(fictional_balance)" == "none" ]] || fail "fictional account was credited"
  grep -q 'alert="custody_rpc_provider_disagreed".*provider="local-c".*operation="deposits"' "$work/node.log" || fail "no provider disagreement alert"
  rm "$work/lie-$rpc_c_port"
  mine 4
  sleep 1
  grep -q 'alert_resolved="custody_rpc_provider_disagreed".*provider="local-c"' "$work/node.log" || fail "disagreement did not resolve"

  step "One stopped provider leaves a quorum that credits a real deposit"
  kill "${proxy_pids[2]}"
  wait "${proxy_pids[2]}" 2>/dev/null || true
  send "$vault" "deposit(uint256)" $((10 * usdc_units)) --private-key "$trader_key"
  mine 3
  wait_for trader_balance 1387
  grep -q 'alert="custody_rpc_provider_failed".*provider="local-c"' "$work/node.log" || fail "no provider outage alert"

  step "Two stopped providers halt crediting with a Critical alert while the API keeps serving"
  kill "${proxy_pids[1]}"
  wait "${proxy_pids[1]}" 2>/dev/null || true
  send "$vault" "deposit(uint256)" $((20 * usdc_units)) --private-key "$trader_key"
  mine 3
  stays trader_balance 1387
  grep -q 'ERROR.*alert="custody_rpc_quorum_lost"' "$work/node.log" || fail "no Critical lost-quorum alert"
  curl -skf "$api/v1/markets" >/dev/null || fail "node stopped serving markets"

  step "Restoring one provider resumes crediting exactly once"
  python3 "$root/scripts/dev-rpc-proxy.py" --port "$rpc_b_port" --target "$rpc" >"$work/proxy-recovered.log" 2>&1 &
  proxy_pids+=("$!")
  wait_for trader_balance 1407
  grep -q 'alert_resolved="custody_rpc_quorum_lost"' "$work/node.log" || fail "lost quorum did not resolve"
  expected_deposits=7
fi

if [[ "${ACCESS_ENFORCEMENT_SCENARIO:-0}" == "1" ]]; then
  source "$root/scripts/dev-access-cases.sh"
fi
if [[ "${QUOTES_SCENARIO:-0}" == "1" ]]; then
  source "$root/scripts/dev-quotes-cases.sh"
fi

step "The log holds one ingress record per deposit and replays"
stop_node
# The genesis credit of zero house capital marks genesis as done. Every other credit is a vault deposit.
deposits="$(jq -c 'select(.entry == "command" and ((.cmd.type == "custody_deposit" and .cmd.action == "credit") or .cmd.type == "access_custody_deposit"))' "$work"/log/[0-9]*.jsonl | wc -l | tr -d ' ')"
[[ "$deposits" == "$expected_deposits" ]] || fail "expected $expected_deposits deposit commands in the log, found $deposits"
# The script reads the whole verdict into a file first, because `grep -q` would exit early and break the replay's pipe.
"$engine" replay --log "$work/log" >"$work/replay.out" || fail "the log does not replay"
grep -q '^verified' "$work/replay.out" || fail "the log does not replay"
# This replays unit by unit, in the way that a replay dispute dissects each command. A frontier advance, a
# reorganisation and a repayment each process one receipt, move or kept deposit in each unit. The replay must reach
# the events, digests and roots that the log holds.
"$engine" replay --log "$work/log" --micro-steps >"$work/micro-steps.out" || fail "the log does not replay unit by unit"
grep -q '^micro-steps verified' "$work/micro-steps.out" || fail "the log does not replay unit by unit"
# The restarts, the rescan and the reorganisation are all expected, so none of them may raise an alert.
if [[ "${RPC_QUORUM_SCENARIO:-0}" == "1" || "${ACCESS_ENFORCEMENT_SCENARIO:-0}" == "1" ]]; then
  allowed_alerts='custody_rpc_provider_failed|custody_rpc_provider_disagreed|custody_rpc_quorum_lost|custody_rpc_failed'
  # The access cases hold deposits and take the screening source down, so retries may fail during the outage.
  [[ "${ACCESS_ENFORCEMENT_SCENARIO:-0}" == "1" ]] && allowed_alerts="$allowed_alerts|access_deposit_held|access_source_failed|access_deposit_retry_failed"
  audit_alerts "$allowed_alerts" "in the fault phase"
else
  audit_alerts "" "in the run"
fi

echo "PASS: every deposit credited or held once after finality; public log replay verifies"
if [[ "${RPC_QUORUM_SCENARIO:-0}" == "1" ]]; then
  echo "PASS: fabricated deposit ignored; one outage credits; two halt; recovery credits once"
fi
if [[ "${QUOTES_SCENARIO:-0}" == "1" ]]; then
  echo "PASS: streamed quote fills within its bound; moved index declines a stale quote"
fi
