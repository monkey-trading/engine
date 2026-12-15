#!/usr/bin/env bash
# Dev scenario for `engine watch`, on a local Anvil chain with a node on a config derived from
# config/anvil.toml and a watcher on a config derived from config/watch.toml:
#   1. follows: the node sequences under its own price feed and posts a checkpoint every 50 commands and its
#      log heads; the watcher backfills its copy from the node's archive, follows the signed stream, replays,
#      matches every checkpoint the vault accepts and every head LogHeads holds, and raises no alert;
#   2. a restart with nothing kept: the watcher's copy is rebuilt from the node's archive, replayed, and followed on,
#      and it matches the checkpoints the vault goes on to accept;
#   3. a false checkpoint: a checkpoint extending the vault's latest with a false root, signed with the mock
#      TEE's published test key, is posted at a seq the copy has passed with no checkpoint entry; the watcher raises
#      Critical `watch_root_mismatch` naming the seq and the posted root, and that the copy holds no checkpoint
#      there, within a few polls of the posting;
#   4. a restart that keeps its copy raises it again;
#   5. a watcher that starts after the node has refused the foreign checkpoint and stopped reads the archive's bucket
#      alone (`scripts/dev-watch-late.sh`, an engine-node lib test on the in-process bucket stand-in, as
#      `dev-log-tail.sh` is): it matches the node's checkpoints, and the false checkpoint, which extends the vault's
#      latest and so sits over commands no tail holds, raises `watch_log_missing` naming them.
#
# The vault is deployed with the published mock enclave identity's pair (0x5975c1…, config/test-keys.toml, and its
# ML-DSA-65 key's id) as its checkpoint signer, the identity the node's mock TEE signs with, so the false checkpoint
# passes the vault's ECDSA check: the scenario plays the thief that holds the signing key. The thief holds the ML-DSA
# half too, so the vault checks that half through a stand-in that accepts every signature
# (`contracts/test/mocks/MockPqVerifier.sol`), as no tool here signs ML-DSA with the mock key; the watcher judges
# roots, never signatures.
#
# Needs anvil, forge, cast, cargo, curl, jq, and python3, plus the contract dependencies (`forge soldeer install`
# in contracts/) and the public Roughtime servers config/anvil.toml names. Set ENGINE_PREBUILT=1 to skip the cargo
# build, as CI's scenario lane does. ANVIL_PORT, RPC_{A,B,C}_PORT, API_PORT, METRICS_PORT and WATCH_METRICS_PORT
# override 20545, 20546-20548, 20443, 20464 and 20465. SCENARIO_LOG_DIR keeps the logs.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
anvil_port="${ANVIL_PORT:-20545}"
api_port="${API_PORT:-20443}"
metrics_port="${METRICS_PORT:-20464}"
watch_metrics_port="${WATCH_METRICS_PORT:-20465}"
rpc_a_port="${RPC_A_PORT:-20546}"
rpc_b_port="${RPC_B_PORT:-20547}"
rpc_c_port="${RPC_C_PORT:-20548}"
rpc="http://127.0.0.1:$anvil_port"
api="https://127.0.0.1:$api_port"
# Anvil's default test mnemonic: account 0 deploys, 2 deploys the timelock, 3 relays checkpoints, 4 relays log
# heads, 5 relays the false checkpoint, 6 deploys the ML-DSA verifier's stand-in.
mnemonic="test test test test test test test test test test test junk"
key() { cast wallet private-key --mnemonic "$mnemonic" --mnemonic-index "$1"; }
mine() { cast rpc anvil_mine "$(printf '0x%x' "$1")" --rpc-url "$rpc" >/dev/null; }
deployer_key="$(key 0)"
house_key="$(key 2)"
checkpoint_relayer="0x90F79bf6EB2c4f870365E785982E1f101E93b906"
heads_relayer="0x15d34AAf54267DB7D7c367839AAf71A00a2C6A65"
thief_relayer_key="$(key 5)"
# The published mock enclave identity (32 bytes of 0x43, config/test-keys.toml): the vault's checkpoint signer.
mock_key="0x4343434343434343434343434343434343434343434343434343434343434343"
mock_enclave="0x5975c152fE58cDcB7E25586A3c9b994A16dbB615"
false_root="0x6666666666666666666666666666666666666666666666666666666666666666"
anvil_pid=""
node_pid=""
watch_pid=""
proxy_pids=()

# A closed local port stands in for the Critical and Warning routes; the alert-routing scenario tests delivery.
export ENGINE_ALERTS_CRITICAL_URL="http://127.0.0.1:9/alerts"
export ENGINE_WATCH_CRITICAL_URL="http://127.0.0.1:9/alerts"
export ENGINE_WATCH_WARNING_URL="http://127.0.0.1:9/alerts"

cleanup() {
  [[ -n "$watch_pid" ]] && { kill "$watch_pid" 2>/dev/null || true; wait "$watch_pid" 2>/dev/null || true; }
  [[ -n "$node_pid" ]] && { kill "$node_pid" 2>/dev/null || true; wait "$node_pid" 2>/dev/null || true; }
  [[ -n "$anvil_pid" ]] && { kill "$anvil_pid" 2>/dev/null || true; wait "$anvil_pid" 2>/dev/null || true; }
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

for port in "$anvil_port" "$rpc_a_port" "$rpc_b_port" "$rpc_c_port" "$api_port" "$metrics_port" "$watch_metrics_port"; do
  if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then fail "port $port is in use"; fi
done

step "Build the node (skipped when ENGINE_PREBUILT names CI's artifact build)"
[ -n "${ENGINE_PREBUILT:-}" ] || cargo build -q --locked -p engine-node --manifest-path "$root/Cargo.toml"
# Wherever Cargo put it: `CARGO_TARGET_DIR` or `build.target-dir` may move the target directory.
engine="$(cargo metadata --format-version 1 --no-deps --manifest-path "$root/Cargo.toml" | jq -r .target_directory)/debug/engine"

step "Start Anvil; with one slot per epoch its safe block trails the head by one"
anvil --port "$anvil_port" --slots-in-an-epoch 1 --silent &
anvil_pid=$!
anvil_up=""
for _ in $(seq 1 50); do
  kill -0 "$anvil_pid" 2>/dev/null || fail "anvil exited at startup"
  cast block-number --rpc-url "$rpc" >/dev/null 2>&1 && anvil_up=yes && break
  sleep 0.2
done
[[ -n "$anvil_up" ]] || fail "anvil did not come up"

step "Deploy the mock USDC, the vault (signer: the mock enclave's pair), the MONKEY minter, and LogHeads"
cd "$root/contracts"
# `--constructor-args` takes every argument after it, so the contract and its arguments go last.
create() { forge create --rpc-url "$rpc" --private-key "$deployer_key" --broadcast --json "$@" | jq -r '.deployedTo'; }
usdc="$(create test/mocks/MockUSDC.sol:MockUSDC)"
# A separate local deployer preserves the token, vault and minter addresses at account 0's nonces 0 to 2, exactly
# as scripts/dev-vault-deposits.sh deploys them, so config/anvil.toml's addresses still hold.
governance="$(forge create --rpc-url "$rpc" --private-key "$house_key" --broadcast --json \
  dependencies/@openzeppelin-contracts-5.7.0/governance/TimelockController.sol:TimelockController \
  --constructor-args 1 "[0x70997970C51812dc3A010C7d01b50e0d17dc79C8]" '[0x0000000000000000000000000000000000000000]' \
  0x0000000000000000000000000000000000000000 | jq -r '.deployedTo')"
# The verifier's stand-in answers every query with `PqVerifier.verify`'s selector, its accepting word; from a deployer
# of its own for the same reason.
source "$root/scripts/dev-pq-stack.sh"
mock_pq_id="$(cast keccak "$(mock_enclave_pq_key)")"
pq_verifier="$(forge create --rpc-url "$rpc" --private-key "$(key 6)" --broadcast --json \
  test/mocks/MockPqVerifier.sol:MockPqVerifier --constructor-args "$(cast sig 'verify(bytes32,bytes32,bytes)')" \
  | jq -r '.deployedTo')"
vault="$(create src/Vault.sol:Vault --constructor-args "$usdc" "$mock_enclave" "$mock_pq_id" "$pq_verifier" \
  "$governance" 0x70997970C51812dc3A010C7d01b50e0d17dc79C8 2592000 2592000 2592000)"
# The MONKEY period budget, 1 MONKEY, and the emission schedule's start, the chain's time now, are development values.
minter="$(create src/MonkeyMinter.sol:MonkeyMinter --constructor-args "$governance" 1000000000000000000 \
  "$(cast block latest --field timestamp --rpc-url "$rpc")")"
logheads="$(create src/LogHeads.sol:LogHeads --constructor-args "$vault")"
cd "$root"
# The node reads the vault at the finalized tag, which trails Anvil's head by two blocks with one slot per epoch:
# advance past the deployments so the tag names a block that holds their code.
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
# Rewrite original config tokens once so destination ports cannot cascade into later matches. A checkpoint every
# 50 commands, and segments of 100 commands, give the watcher many checkpoints and listed segments to backfill.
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
for edit in "127.0.0.1:$api_port" "$work/log" "segment_commands = 100" "checkpoint_every = 50" "[log_heads]"; do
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

vault_has_checkpoint() { [[ "$(cast call "$vault" "hasCheckpoint()(bool)" --rpc-url "$rpc")" == true ]]; }
vault_latest_seq() { cast call "$vault" "latestSeq()(uint64)" --rpc-url "$rpc" | awk '{print $1}'; }
vault_latest_root() { cast call "$vault" "latestRoot()(bytes32)" --rpc-url "$rpc"; }
# The greatest seq the node's log on disk holds.
last_log_seq() { jq -s 'map(select(.seq != null) | .seq) | max' "$work"/log/[0-9]*.jsonl; }
# The greatest seq the watcher's copy holds.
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
python3 - "$root/config/watch.toml" "$work" "$rpc_a_port" "$rpc_b_port" "$rpc_c_port" "$api_port" "$watch_metrics_port" "$pq_key_id" >"$work/watch.toml" <<'PY_WATCH'
import re
import sys
from pathlib import Path

source, work, rpc_a, rpc_b, rpc_c, api, metrics, pq = sys.argv[1:]
replacements = {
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
for edit in "127.0.0.1:$api_port" "$work/watch\"" "$pq_key_id" "127.0.0.1:$watch_metrics_port"; do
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
# The seq of the first `watch_root_mismatch` the watcher's log shows after line $1, else empty.
mismatch_line() { tail -n +"$(($1 + 1))" "$work/watch.log" | grep 'alert="watch_root_mismatch"' | head -n 1 || true; }
log_lines() { wc -l <"$work/watch.log" | tr -d ' '; }

step "Leg 1 (follows): the watcher builds its copy from the archive and the stream and matches what the vault holds"
: >"$work/watch.log"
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
# Several checkpoints are posted and matched while it follows.
matched=""
for _ in $(seq 1 120); do
  [[ "$(grep -c 'the vault.s checkpoint matches the replay' "$work/watch.log" || true)" -ge 3 ]] && matched=yes && break
  sleep 0.5
done
[[ -n "$matched" ]] || fail "the watcher matched fewer than three posted checkpoints"
if grep -q 'alert=' "$work/watch.log"; then fail "the watcher raised an alert while the operator was honest: $(grep 'alert=' "$work/watch.log" | head -n 3)"; fi
[[ -n "$(find "$work/watch/evidence" -name heads.jsonl -size +0 2>/dev/null)" ]] || echo "note: no signed head arrived on the stream yet"
echo "PASS: leg 1 (follows): copy at seq $(copy_seq) of $(last_log_seq); $(grep -c 'the vault.s checkpoint matches the replay' "$work/watch.log") checkpoints matched; no alert"

step "Leg 2 (restart from the archive): a watcher that keeps nothing rebuilds its copy from the node's archive"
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
echo "PASS: leg 2 (restart from the archive): the copy opened from the archive at ${opened##*tip=} and the vault's checkpoints match"

step "Leg 3 (a false checkpoint): the signer's key posts a root the log does not reach; the watcher pages"
# The digest `Vault.postCheckpoint` verifies: keccak256(abi.encodePacked("engine.checkpoint.v2", chainid, vault,
# seq, root, hasParent, parentSeq, parentRoot)), signed raw, as the enclave key signs it.
checkpoint_digest() {
  python3 - "$@" <<'PY_DIGEST'
import sys

chain_id, vault, seq, root, parent_seq, parent_root = sys.argv[1:]
data = b"engine.checkpoint.v2"
data += int(chain_id).to_bytes(8, "big") + bytes.fromhex(vault.removeprefix("0x"))
data += int(seq).to_bytes(8, "big") + bytes.fromhex(root.removeprefix("0x"))
data += b"\x01" + int(parent_seq).to_bytes(8, "big") + bytes.fromhex(parent_root.removeprefix("0x"))
sys.stdout.write("0x" + data.hex())
PY_DIGEST
}
before="$(log_lines)"
false_seq=""
for attempt in 1 2 3 4 5 6 7 8; do
  parent_seq="$(vault_latest_seq)"
  parent_root="$(vault_latest_root)"
  # A command the log holds with no checkpoint of its own: the next one after the vault's latest.
  false_seq=$((parent_seq + 1))
  data="$(checkpoint_digest 31337 "$vault" "$false_seq" "$false_root" "$parent_seq" "$parent_root")"
  signature="$(cast wallet sign --no-hash --private-key "$mock_key" "$(cast keccak "$data")")"
  [[ "$signature" =~ ^0x[0-9a-f]{130}$ ]] || fail "no 65-byte signature for the false checkpoint"
  posted_at="$(date +%s)"
  # cast exits zero on a mined receipt that reverted, so the receipt's status decides whether the post landed.
  # The ML-DSA half is any bytes: the vault's verifier stand-in accepts them.
  out="$(cast send "$vault" "postCheckpoint(uint64,bytes32,bool,uint64,bytes32,bytes,bytes)" "$false_seq" "$false_root" \
    true "$parent_seq" "$parent_root" "$signature" 0x00 --gas-limit 1000000 --private-key "$thief_relayer_key" \
    --rpc-url "$rpc" --json)" ||
    fail "the false post failed (cast's error is above)"
  [[ "$(jq -r .status <<<"$out")" == 0x1 ]] && break
  # The node's own post landed between the read and the send (a stale parent): read it again.
  echo "the false post reverted (attempt $attempt); reading the vault's latest again"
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
latency=$(($(date +%s) - posted_at))
grep -qF "seq=$false_seq" <<<"$paged" || fail "the page does not name seq $false_seq: $paged"
grep -qF "$false_root" <<<"$paged" || fail "the page does not name the posted root: $paged"
grep -q "replay none: the copy holds no checkpoint there" <<<"$paged" || fail "the page does not say what the copy holds: $paged"
echo "PASS: leg 3 (false checkpoint): Critical watch_root_mismatch for seq $false_seq about ${latency}s after the post"

step "Leg 4 (restart): a watcher that keeps its copy pages the same"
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
# CI's prebuilt lane has no compiled lib tests, and `dev-scenario-tests` runs the same test on its cached build.
if [[ -n "${WATCH_SKIP_LATE:-}" ]]; then
  echo "SKIP: leg 5 (late start): WATCH_SKIP_LATE is set; scripts/dev-watch-late.sh runs it"
  echo "dev-watch: all legs passed"
  exit 0
fi
# The in-process legs: a real sequencer uploads to the loopback bucket stand-in under a stand-in vault, a false
# checkpoint is posted, the node stops, and a watcher with nothing kept reads the bucket (scripts/dev-watch-late.sh).
"$root/scripts/dev-watch-late.sh" >"$work/late.log" 2>&1 || { tail -n 30 "$work/late.log" >&2; fail "the late-start test failed"; }
grep -q '^PASS: a late watcher reads the bucket alone' "$work/late.log" || fail "the late-start test did not pass"
echo "PASS: leg 5 (late start): $(grep '^PASS: a late watcher' "$work/late.log")"
echo "dev-watch: all legs passed"
