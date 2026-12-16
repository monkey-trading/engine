#!/usr/bin/env bash
# Dev scenario for restarting from checkpoint snapshots, on a node with config/dev.toml's mocks, a
# synthetic signed access source, checkpoints every 100 commands, and `[snapshots]` added, capturing
# every checkpoint:
#   1. run the node, take its enclave address and ML-DSA key id from the attestation line and pin the pair,
#      and check its ML-DSA key from `/v1/attestation`;
#   2. sequence 400 dev deposits and a withdrawal, which mock custody approves and signs, let history
#      catch up and the snapshot writer store the newest checkpoint, stop the node, and restart it
#      from its newest paired cache, taken after the approval;
#   3. sequence 3,600 more (a tenfold log and history), and stop and restart again the same way;
#   4. corrupt the newest cache and restart once more.
# Passes when every restart recovers from a cache past the approval and replays at most one
# checkpoint interval, the log holds one authorization of the withdrawal after every start, history
# serves every deposit and the approval once as soon as the API answers, the dashboard record says it begins
# after the cache (`from_genesis` false), the corrupt cache raises a
# `snapshot_rejected` Warning and recovery uses an earlier cache, and `engine replay` verifies every
# checkpoint the node wrote, the ones after the fallback included. Restart times are printed, not
# gated.
#
# Needs python3, curl, and jq. API_PORT and METRICS_PORT override 18280 and 19664, and
# ACCESS_SOURCE_PORT a free port; SCENARIO_ARTIFACTS keeps the node logs.
set -Eeuo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
api_port="${API_PORT:-18280}"
metrics_port="${METRICS_PORT:-19664}"
export ACCESS_SOURCE_PORT="${ACCESS_SOURCE_PORT:-$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')}"
vault="0x0000000000000000000000000000000000000000"
# Anvil's published account 1, whose key signs the account's declaration and withdrawal.
account="0x70997970C51812dc3A010C7d01b50e0d17dc79C8"
account_key="59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d"
interval=100
node_pid=""
access_fixture_pid=""

cleanup() {
  for pid in "$node_pid" "$access_fixture_pid"; do
    if [[ -n "$pid" ]]; then kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true; fi
  done
  if [[ -n "${SCENARIO_ARTIFACTS:-}" ]]; then
    mkdir -p "$SCENARIO_ARTIFACTS"
    cp "$work"/*.log "$work"/node.toml "$SCENARIO_ARTIFACTS/" 2>/dev/null || true
  fi
  rm -rf "$work"
}
trap cleanup EXIT
step() { echo "==> $*"; }
fail() { echo "FAIL: $*" >&2; tail -n 40 "$work"/*.log >&2 || true; exit 1; }
trap 'fail "the command at line $LINENO failed"' ERR

[ -n "${ENGINE_PREBUILT:-}" ] || (cd "$root" && cargo build -p engine-node --locked --quiet)
engine="$(cargo metadata --format-version 1 --no-deps --manifest-path "$root/Cargo.toml" | jq -r .target_directory)/debug/engine"
source "$root/scripts/dev-access-fixture.sh"
build_access_tools
python3 - "$api_port" "$metrics_port" <<'PY'
import socket, sys
for port in sys.argv[1:]:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", int(port)))
PY

max_drift="$(awk -F'"' '/^max_drift = / { print $2 }' "$root/config/dev.toml")"
[[ "$max_drift" =~ ^[0-9]+s$ ]] || fail "expected time.max_drift in whole seconds, got '$max_drift'"
sample_within="$(( ${max_drift%s} + 15 ))"

step "write the node config with [snapshots] and no signer pin yet"
sed -e "s|127.0.0.1:8080|127.0.0.1:$api_port|" \
  -e "s|127.0.0.1:9464|127.0.0.1:$metrics_port|" \
  -e "s|data/dev|$work|g" \
  -e "s|^segment_commands = .*|segment_commands = $interval|" \
  -e "s|^checkpoint_every = .*|checkpoint_every = $interval|" \
  -e 's|^per_ip = .*|per_ip = { per_second = 100000, burst = 100000 }|' \
  "$root/config/dev.toml" > "$work/node.toml"
printf '\n[snapshots]\ndir = "%s/snapshots"\nretain = 3\ninterval = "0s"\nmax_bytes = 67108864\ntrusted_signers = []\n' \
  "$work" >> "$work/node.toml"
cat >> "$work/node.toml" <<CONFIG

[access]
source = "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266"
endpoint = "http://127.0.0.1:$ACCESS_SOURCE_PORT"
timeout = "2s"
max_age = "30s"
max_response_bytes = 4096
max_in_flight = 8
max_in_flight_per_account = 2
max_in_flight_per_client = 4
reserved_in_flight = 2
CONFIG
for edit in ":$api_port\"" ":$metrics_port\"" "$work/log\"" "checkpoint_every = $interval" "per_second = 100000"; do
  grep -qF "$edit" "$work/node.toml" || fail "config edit missing: $edit"
done

step "start the access source, which clears every client"
start_access_fixture

start_node() {
  "$engine" run --config "$work/node.toml" > "$work/$1.log" 2>&1 &
  node_pid=$!
  started="$(now_ms)"
}
stop_node() {
  kill -TERM "$node_pid"
  wait "$node_pid" || fail "the node exited with an error"
  node_pid=""
}
now_ms() { python3 -c 'import time; print(time.time_ns() // 1000000)'; }
elapsed_ms() { echo $(( $(now_ms) - started )); }
wait_for_log() {
  for _ in $(seq 1 $(( sample_within * 5 ))); do
    grep -q "$2" "$work/$1.log" && return 0
    kill -0 "$node_pid" 2>/dev/null || fail "the node exited"
    sleep 0.2
  done
  fail "$1: no '$2' within ${sample_within}s"
}
# The history route answers 503 until history has taken the log the node recovered.
history_status() {
  curl -sk -o /dev/null -w '%{http_code}' "https://127.0.0.1:$api_port/v1/accounts/$account/history?limit=1" || true
}
wait_for_history() {
  for _ in $(seq 1 600); do
    [[ "$(history_status)" == 200 ]] && return 0
    kill -0 "$node_pid" 2>/dev/null || fail "the node exited"
    sleep 0.05
  done
  fail "history never served"
}
# The account's history events of kind `$1`, deposits unless given, paged with the cursors the route
# returns.
history_events() {
  python3 - "$api_port" "$account" "${1:-deposited}" <<'PY'
import http.client, json, ssl, sys
port, account, kind = int(sys.argv[1]), sys.argv[2], sys.argv[3]
conn = http.client.HTTPSConnection("127.0.0.1", port, context=ssl._create_unverified_context())
count, before = 0, None
while True:
    path = f"/v1/accounts/{account}/history?kind={kind}&limit=200" + (f"&before={before}" if before else "")
    conn.request("GET", path)
    response = conn.getresponse()
    body = json.loads(response.read())
    assert response.status == 200, body
    count += len(body["events"])
    before = body.get("next")
    if before is None:
        break
print(count)
PY
}
# Sequences `$1` dev deposits over one keep-alive connection.
deposit() {
  python3 - "$api_port" "$account" "$1" <<'PY'
import http.client, json, ssl, sys
port, account, n = int(sys.argv[1]), sys.argv[2], int(sys.argv[3])
conn = http.client.HTTPSConnection("127.0.0.1", port, context=ssl._create_unverified_context())
for _ in range(n):
    conn.request("POST", "/v1/dev/deposit", json.dumps({"account": account, "amount": "100"}),
                 {"Content-Type": "application/json"})
    response = conn.getresponse()
    body = response.read()
    assert response.status == 200, body
PY
}
# Signs `$2`, the unsigned body of request kind `$1`, with the account's key, at the account's next
# nonce, which the API answers once it serves reads.
sign() {
  local nonce="" expires_at
  for _ in $(seq 1 200); do
    nonce="$(curl -sk --max-time 5 "https://127.0.0.1:$api_port/v1/accounts/$account/nonce" | jq -r '.next_nonce // empty' 2>/dev/null || true)"
    [[ -n "$nonce" ]] && break
    sleep 0.05
  done
  [[ -n "$nonce" ]] || fail "no nonce for the account"
  expires_at="$(python3 -c 'import time; print(int(time.time() * 1000) + 60000)')"
  SIGNER_KEY="$account_key" "$access_signer" 31337 "$vault" "$nonce" "$expires_at" "$1" "$2"
}
# POSTs the JSON body `$2` to route `$1` and prints the events it answers with.
post() {
  curl -sk --max-time 10 "https://127.0.0.1:$api_port$1" -H 'content-type: application/json' -d "$2"
}
# Records the account's eligibility declaration, which its deposits wait for.
declare_eligibility() {
  local body signed events
  body="{\"account\":\"$account\",\"class\":\"professional\"}"
  signed="$(sign eligibility "$body")"
  events="$(post /v1/eligibility "$signed")"
  jq -e 'any(.[]; .type == "eligibility_attested")' <<< "$events" > /dev/null || fail "no declaration: $events"
}
# Requests a withdrawal of `$1` for the account, which mock custody approves and signs after the
# checkpoint at its seq, and prints that seq once history serves the approval.
withdraw() {
  local body signed events seq
  body="{\"account\":\"$account\",\"amount\":\"$1\"}"
  signed="$(sign withdrawal "$body")"
  events="$(post /v1/withdrawals "$signed")"
  jq -e 'any(.[]; .type == "withdrawal_approved")' <<< "$events" > /dev/null || fail "no approval: $events"
  for _ in $(seq 1 600); do
    seq="$(curl -sk --max-time 5 "https://127.0.0.1:$api_port/v1/accounts/$account/history?kind=withdrawal_approved" \
      | jq -r '.events[0].cursor // empty | split(":")[0]')"
    [[ -n "$seq" ]] && { echo "$seq"; return 0; }
    sleep 0.05
  done
  fail "history never served the approval"
}
# The account's withdrawal authorizations the log holds, read with the node stopped.
authorizations() {
  python3 - "$work/log" "$account" <<'PY'
import json, pathlib, sys
log, account = pathlib.Path(sys.argv[1]), sys.argv[2].lower()
count = 0
for segment in sorted(log.glob("[0-9]*.jsonl")):
    for line in segment.read_text().splitlines():
        entry = json.loads(line)
        if entry.get("entry") == "withdrawal" and entry["account"].lower() == account and entry.get("authorization"):
            count += 1
print(count)
PY
}
# The recovery line's `snapshot_seq` and command count, as "<snapshot_seq> <commands>".
recovery() {
  local line
  line="$(grep 'recovered from log' "$work/$1.log" | tail -n 1)"
  [[ -n "$line" ]] || fail "$1: no recovery line"
  local seq commands
  seq="$(sed -n 's/.*snapshot_seq=\([0-9]*\).*/\1/p' <<< "$line")"
  commands="$(sed -n 's/.*commands=\([0-9]*\).*/\1/p' <<< "$line")"
  echo "${seq:-none} $commands"
}
# Where the dashboard record begins, as "<from_genesis> <begins_seq>", once a command has reached it.
dashboard_begins() {
  local begins
  for _ in $(seq 1 100); do
    begins="$(curl -sk --max-time 5 "https://127.0.0.1:$api_port/v1/stats/series?metric=cash&resolution=1d" \
      | jq -r 'select(.begins_seq != null) | "\(.from_genesis) \(.begins_seq)"')"
    [[ -n "$begins" ]] && { echo "$begins"; return 0; }
    sleep 0.2
  done
  fail "the dashboard record never began"
}
# A recovery from a cache replays only the suffix, so the record says it does not begin at genesis.
expect_suffix_begin() {
  local from_genesis begins_seq
  read -r from_genesis begins_seq <<< "$(dashboard_begins)"
  [[ "$from_genesis" == false ]] || fail "the dashboard record claims the genesis after a recovery from cache $1"
  (( begins_seq > $1 )) || fail "the dashboard record begins at $begins_seq, not after cache $1"
}
newest_cache() { find "$work/snapshots" -maxdepth 1 -name '[0-9]*-[0-9]*.json' | sort | tail -n 1; }
# A burst can outrun history; the scenario restarts a node whose history has caught up.
wait_for_events() {
  for _ in $(seq 1 1200); do
    [[ "$(history_events 2>/dev/null || echo 0)" == "$1" ]] && return 0
    kill -0 "$node_pid" 2>/dev/null || fail "the node exited"
    sleep 0.5
  done
  fail "history never reached $1 events"
}

# The seq of the newest checkpoint snapshot node log `$1` says it stored, or 0.
stored_seq() {
  { grep -o 'checkpoint snapshot stored seq=[0-9]*' "$work/$1.log" || true; } | sed 's/.*seq=//' | sort -n | tail -n 1 | grep . || echo 0
}
# The writer skips a checkpoint while the previous capture is in flight, and a stop in that window
# leaves the newest cache more than a checkpoint interval behind. Waits until the newest checkpoint
# the log holds is the one stored, which also means no capture is in flight. A burst can leave its
# last checkpoint skipped, and nothing captures it before a stop, so each failed wait is followed by
# one more checkpoint interval of deposits, which the idle writer stores.
wait_for_stored_checkpoint() {
  local newest stored
  for _ in $(seq 1 10); do
    for _ in $(seq 1 100); do
      newest="$(curl -sk --max-time 5 "https://127.0.0.1:$api_port/v1/house/state" | jq -r '(.checkpoint.offset // "0:0") | split(":")[0]')"
      stored="$(stored_seq "$1")"
      (( newest > 0 && stored >= newest )) && return 0
      kill -0 "$node_pid" 2>/dev/null || fail "the node exited"
      sleep 0.2
    done
    deposit "$interval"
    deposits=$(( deposits + interval ))
    wait_for_events "$deposits"
  done
  fail "$1: the snapshot writer never stored the newest checkpoint ($stored stored, $newest written)"
}

step "boot once to read the enclave pair and pin it"
start_node boot
wait_for_log boot 'enclave, config, and TLS key attested'
enclave="$(sed -n '/enclave=0x/{s/.*enclave=\(0x[0-9a-fA-F]\{40\}\).*/\1/p;q;}' "$work/boot.log")"
[[ -n "$enclave" ]] || fail "no enclave address in the attestation line"
pq_key_id="$(sed -n '/pq_key_id=0x/{s/.*pq_key_id=\(0x[0-9a-fA-F]\{64\}\).*/\1/p;q;}' "$work/boot.log")"
[[ -n "$pq_key_id" ]] || fail "no ML-DSA key id in the attestation line"
wait_for_log boot 'first trusted time sample: sequencing started'
curl -sk --max-time 10 "https://127.0.0.1:$api_port/v1/attestation" | jq -r .pq_public_key > "$work/pq-key"
[[ "$(tr -d '\n' < "$work/pq-key" | wc -c | tr -d ' ')" == 2604 ]] || fail "no ML-DSA-65 key in the attestation"
stop_node
pin="trusted_signers = [{ address = \"$enclave\", pq_key_id = \"$pq_key_id\" }]"
sed -i.bak "s|^trusted_signers = \[\]|$pin|" "$work/node.toml"
grep -qF "$pin" "$work/node.toml" || fail "pin not written"

# Fails unless the log holds the withdrawal's one authorization and history served its approval once,
# after start `$1`, whose node log names no approval it found unsigned.
expect_one_authorization() {
  [[ "$(authorizations)" == 1 ]] || fail "$1: the log holds $(authorizations) authorizations of the withdrawal"
  [[ "$approvals" == 1 ]] || fail "$1: history served the approval $approvals times"
  if grep -q 'the log ends before this approved withdrawal was signed' "$work/$1.log"; then
    fail "$1: the start found the withdrawal unsigned"
  fi
}

deposits=0
approved_seq=""
for target in 400 4000; do
  step "sequence dev deposits up to $target, then stop"
  start_node "grow-$target"
  wait_for_log "grow-$target" 'first trusted time sample: sequencing started'
  (( deposits > 0 )) || declare_eligibility
  deposit $(( target - deposits ))
  deposits="$target"
  if [[ -z "$approved_seq" ]]; then
    approved_seq="$(withdraw 40)"
    echo "withdrawal approved at seq $approved_seq"
  fi
  wait_for_events "$deposits"
  wait_for_stored_checkpoint "grow-$target"
  approvals="$(history_events withdrawal_approved)"
  stop_node
  expect_one_authorization "grow-$target"

  step "restart from the newest cache with $deposits deposits in the log"
  start_node "restart-$target"
  wait_for_history
  restart_ms="$(elapsed_ms)"
  line="$(recovery "restart-$target")"
  read -r seq commands <<< "$line"
  [[ "$seq" != none ]] || fail "restart with $deposits deposits replayed the whole log"
  (( seq >= approved_seq )) || fail "restart used cache $seq, from before the approval at $approved_seq"
  suffix=$(( commands - seq - 1 ))
  (( suffix <= interval )) || fail "restart replayed $suffix commands after the cache"
  expect_suffix_begin "$seq"
  served="$(history_events)"
  [[ "$served" == "$deposits" ]] || fail "history served $served of $deposits deposits"
  approvals="$(history_events withdrawal_approved)"
  echo "restart scenario: deposits=$deposits log_commands=$commands restart_ms=$restart_ms suffix_commands=$suffix"
  stop_node
  expect_one_authorization "restart-$target"
done

step "corrupt the newest cache and restart"
newest="$(newest_cache)"
newest_seq="$(basename "$newest" | cut -c1-20 | sed 's/^0*//')"
printf '{"payload":' > "$newest"
start_node fallback
wait_for_history
line="$(recovery fallback)"
read -r seq commands <<< "$line"
[[ "$seq" != none ]] || fail "the fallback replayed the whole log"
(( seq < newest_seq )) || fail "recovery used cache $seq, not one before the corrupt $newest_seq"
(( seq >= approved_seq )) || fail "the fallback used cache $seq, from before the approval at $approved_seq"
grep -q 'WARN.*alert="snapshot_rejected"' "$work/fallback.log" || fail "no snapshot_rejected Warning"
expect_suffix_begin "$seq"
served="$(history_events)"
[[ "$served" == "$deposits" ]] || fail "history served $served of $deposits deposits after the fallback"
approvals="$(history_events withdrawal_approved)"
stop_node
expect_one_authorization fallback

step "audit the whole log, including the checkpoints written after the fallback"
"$engine" replay --log "$work/log" --signer "$enclave" --pq-key "$work/pq-key" | tee "$work/replay.log"
grep -q '^verified: ' "$work/replay.log" || fail "replay did not verify"
grep -q '^PQ-covered through seq ' "$work/replay.log" || fail "replay did not report the log's ML-DSA cover"

echo "PASS: each restart used a cache past the approval and a bounded suffix and signed nothing again, and the corrupt cache fell back to an earlier one"
