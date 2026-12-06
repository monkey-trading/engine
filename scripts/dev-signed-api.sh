#!/usr/bin/env bash
# Dev scenario for signed API answers, on a node with config/dev.toml's mocks, a quiet log (no mock
# quotes, an hourly tick) and one-second stream heartbeats:
#   1. read the enclave's hybrid identity, its address and ML-DSA-65 key, from /v1/attestation (a
#      mock one here; a real client verifies the attestation first);
#   2. GET /v1/markets with a fresh challenge verifies with both signatures through
#      `engine verify-response`, under the key the attestation names and under the same key from a
#      file; the same body with one byte changed fails, the same response checked under another
#      challenge fails, and with its X-Engine-Signature-PQ stripped, altered, or swapped from another
#      response it fails;
#   3. a signed stream from the start of the log, 20 frames, verifies with `engine verify-frames`
#      under the attested hybrid identity, at the times they arrived, with n 0..19 and its first frame
#      an ML-DSA chain point; the same frames with one removed fail at the gap, and checked as the
#      answer to a request from another start fail;
#   4. a live signed stream on the quiet log gets a verifying heartbeat, a chain point, at least every
#      interval; the same heartbeats with their points removed after the first fail at the first that
#      arrives more than the interval and 2 s after the oldest unconfirmed one, and with one point
#      swapped from another heartbeat fail at that heartbeat at once.
# Passes with `PASS: responses verify with both signatures and frames with their chain points; tampering,
# replay, gaps, a removed point and a stripped, altered or swapped ML-DSA signature fail`.
#
# Needs curl, jq, and python3, which reads the WebSocket stream. API_PORT and METRICS_PORT override
# 18280 and 19564.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
api_port="${API_PORT:-18280}"
metrics_port="${METRICS_PORT:-19564}"
api="https://127.0.0.1:$api_port"
node_pid=""

cleanup() {
  [[ -n "$node_pid" ]] && kill "$node_pid" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

step() { echo "==> $*"; }
fail() {
  echo "FAIL: $*" >&2
  [[ -f "$work/node.log" ]] && tail -n 40 "$work/node.log" >&2
  exit 1
}

# 32 random bytes as 64 hex characters.
challenge() { od -An -N32 -tx1 /dev/urandom | tr -d ' \n'; }

# Saves the first `$2` text messages of the stream at `$1` (path and query) to `$3`, one a line,
# and each one's arrival in milliseconds after the upgrade to `$4`. The node's certificate is
# self-signed, so this skips the CA check as `curl -k` does.
capture() {
  python3 -I - 127.0.0.1 "$api_port" "$@" <<'PY'
import base64, os, socket, ssl, struct, sys, time

host, port, path, count, frames_out, arrivals_out = sys.argv[1], int(sys.argv[2]), sys.argv[3], int(sys.argv[4]), sys.argv[5], sys.argv[6]
context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
context.check_hostname = False
context.verify_mode = ssl.CERT_NONE
sock = context.wrap_socket(socket.create_connection((host, port), timeout=30), server_hostname=host)
key = base64.b64encode(os.urandom(16)).decode()
sock.sendall((f"GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
              f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n").encode())
stream = sock.makefile("rb")
status = stream.readline()
if b" 101 " not in status:
    sys.exit(f"the upgrade was refused: {status!r}")
while stream.readline() not in (b"\r\n", b""):
    pass
opened = time.monotonic()


def read(n):
    data = stream.read(n)
    if len(data) != n:
        sys.exit("the stream ended")
    return data


frames, arrivals, message = [], [], b""
while len(frames) < count:
    first, second = read(2)
    length = second & 0x7F
    if length == 126:
        length = struct.unpack(">H", read(2))[0]
    elif length == 127:
        length = struct.unpack(">Q", read(8))[0]
    if second & 0x80:
        sys.exit("a server frame is never masked")
    payload, opcode = read(length), first & 0x0F
    if opcode == 8:
        sys.exit("the node closed the stream")
    if opcode in (0, 1):
        message += payload
        if first & 0x80:
            frames.append(message.decode())
            arrivals.append(round((time.monotonic() - opened) * 1000))
            message = b""
with open(frames_out, "w") as out:
    out.write("\n".join(frames) + "\n")
with open(arrivals_out, "w") as out:
    out.write("\n".join(map(str, arrivals)) + "\n")
PY
}

step "build the node"
[ -n "${ENGINE_PREBUILT:-}" ] || (cd "$root" && cargo build -p engine-node --locked --quiet)
engine="$(cargo metadata --format-version 1 --no-deps --manifest-path "$root/Cargo.toml" | jq -r .target_directory)/debug/engine"

step "write the node config: no mock quotes, an hourly tick, one-second heartbeats"
sed -e "s|^listen = \"127.0.0.1:8080\"|listen = \"127.0.0.1:$api_port\"|" \
  -e "s|^listen = \"127.0.0.1:9464\"|listen = \"127.0.0.1:$metrics_port\"|" \
  -e "s|^log_dir = .*|log_dir = \"$work/log\"|" \
  -e "s|^dir = \"data/dev/history\"|dir = \"$work/history\"|" \
  -e "s|dir = \"data/dev/alerts\"|dir = \"$work/alerts\"|" \
  -e 's|^tick = .*|tick = "1h"|' \
  -e 's|^heartbeat_interval = .*|heartbeat_interval = "1s"|' \
  -e 's|mid = "\([0-9.]*\)" }|mid = "\1", stop_after = "0s" }|' \
  "$root/config/dev.toml" > "$work/node.toml"
for edit in ":$api_port\"" ":$metrics_port\"" "$work/log\"" "$work/history\"" 'tick = "1h"' 'heartbeat_interval = "1s"'; do
  grep -qF "$edit" "$work/node.toml" || fail "config edit missing: $edit"
done
[[ "$(grep -c 'stop_after = "0s"' "$work/node.toml")" == "$(grep -c 'mid = "' "$work/node.toml")" ]] \
  || fail "not every mock market is silenced"
chain_id="$(awk -F' = ' '/^chain_id = / { print $2; exit }' "$work/node.toml")"
vault="$(awk -F'"' '/^vault = / { print $2; exit }' "$work/node.toml")"

# The first trusted time sample may wait max_drift for a slow Roughtime server; genesis follows it.
max_drift="$(awk -F'"' '/^max_drift = / { print $2 }' "$root/config/dev.toml")"
[[ "$max_drift" =~ ^[0-9]+s$ ]] || fail "expected time.max_drift in whole seconds, got '$max_drift'"
ready_within="$(( ${max_drift%s} + 15 ))"

# Waits until the node signs an answer. A restarted node serves its recovered markets before its first
# trusted time sample, and signs only once trusted time bounds the host clock, so an answer asked for
# earlier is unsigned.
wait_until_signed() {
  local started
  started="$(date +%s)"
  until curl -sk -D "$work/signed.headers" -o /dev/null -H "X-Engine-Challenge: $(challenge)" "$api/v1/markets" 2>/dev/null \
    && grep -qi '^x-engine-time:' "$work/signed.headers"; do
    (( $(date +%s) - started <= ${ready_within} )) || fail "no signed answer within ${ready_within}s of boot"
    kill -0 "$node_pid" 2>/dev/null || fail "the node exited"
    sleep 0.2
  done
}

step "run the node and wait for genesis"
"$engine" run --config "$work/node.toml" > "$work/node.log" 2>&1 &
node_pid=$!
started="$(date +%s)"
until [[ "$(curl -sk "$api/v1/markets" 2>/dev/null | jq 'if type == "array" then length else 0 end' 2>/dev/null)" =~ ^[1-9] ]]; do
  (( $(date +%s) - started <= ready_within )) || fail "no markets within ${ready_within}s of boot"
  kill -0 "$node_pid" 2>/dev/null || fail "the node exited"
  sleep 0.2
done
wait_until_signed

step "read the enclave's address and ML-DSA key from the attestation"
curl -sfk -o "$work/attestation.json" "$api/v1/attestation" || fail "GET /v1/attestation failed"
signer="$(jq -r .enclave_address "$work/attestation.json")"
[[ "$signer" =~ ^0x[0-9a-f]{40}$ ]] || fail "no enclave address in the attestation: $signer"
jq -r .pq_public_key "$work/attestation.json" > "$work/pq-key"
[[ "$(tr -d '\n' < "$work/pq-key" | wc -c | tr -d ' ')" == 2604 ]] || fail "no ML-DSA-65 key in the attestation"
# Answers and frames verify under both halves of the attested identity.
answer=(--signer "$signer" --chain-id "$chain_id" --vault "$vault")
hybrid=("${answer[@]}" --attestation "$work/attestation.json")

step "GET /v1/markets with a fresh challenge verifies with both signatures"
sent="$(challenge)"
curl -sfk -D "$work/headers" -o "$work/body" -H "X-Engine-Challenge: $sent" "$api/v1/markets" \
  || fail "GET /v1/markets failed"
pq_chars="$(grep -i '^x-engine-signature-pq:' "$work/headers" | cut -d' ' -f2 | tr -d '\r\n' | wc -c | tr -d ' ')"
[[ "$pq_chars" == 4412 ]] || fail "no 4412-character ML-DSA signature on the answer: $pq_chars"
"$engine" verify-response "${hybrid[@]}" --challenge "$sent" --path /v1/markets \
  --headers "$work/headers" --body "$work/body" | grep -q "and ML-DSA key 0x" || fail "the response did not verify"
"$engine" verify-response "${answer[@]}" --pq-key "$work/pq-key" --challenge "$sent" --path /v1/markets \
  --headers "$work/headers" --body "$work/body" > /dev/null || fail "the response did not verify under the key file"

step "the response with its ML-DSA signature stripped, altered, or swapped from another answer fails"
house="$(challenge)"
curl -sfk -D "$work/house.headers" -o /dev/null -H "X-Engine-Challenge: $house" "$api/v1/house" \
  || fail "GET /v1/house failed"
other_pq="$(grep -i '^x-engine-signature-pq:' "$work/house.headers" | cut -d' ' -f2 | tr -d '\r')"
grep -vi '^x-engine-signature-pq:' "$work/headers" > "$work/headers.stripped"
python3 -I - "$work/headers" "$work/headers.altered" "$work/headers.swapped" "$other_pq" <<'PY'
import sys

# newline="" keeps each header line's \r\n, as curl -D saved it.
headers, altered, swapped, other = open(sys.argv[1], newline="").read(), sys.argv[2], sys.argv[3], sys.argv[4]
name = "x-engine-signature-pq: "
start = headers.lower().index(name) + len(name)
flipped = "B" if headers[start] == "A" else "A"
open(altered, "w", newline="").write(headers[:start] + flipped + headers[start + 1:])
end = headers.index("\r", start)
open(swapped, "w", newline="").write(headers[:start] + other + headers[end:])
PY
for case in "stripped:no ML-DSA signature" "altered:ML-DSA signature is not the attested key's" \
  "swapped:ML-DSA signature is not the attested key's"; do
  if out="$("$engine" verify-response "${hybrid[@]}" --challenge "$sent" --path /v1/markets \
    --headers "$work/headers.${case%%:*}" --body "$work/body" 2>&1)"; then
    fail "a response with its ML-DSA signature ${case%%:*} verified"
  fi
  grep -q "${case#*:}" <<< "$out" || fail "unexpected refusal of an ML-DSA signature ${case%%:*}: $out"
done

step "the body with one byte changed fails"
python3 -I - "$work/body" "$work/body.changed" <<'PY'
import sys

body = bytearray(open(sys.argv[1], "rb").read())
body[len(body) // 2] ^= 0x01
open(sys.argv[2], "wb").write(body)
PY
if out="$("$engine" verify-response "${hybrid[@]}" --challenge "$sent" --path /v1/markets \
  --headers "$work/headers" --body "$work/body.changed" 2>&1)"; then
  fail "a changed body verified"
fi
grep -q "not the attested key's" <<< "$out" || fail "unexpected refusal of a changed body: $out"

step "the same response checked under another challenge fails"
grep -v -i '^x-engine-challenge:' "$work/headers" > "$work/headers.unechoed"
for headers in "$work/headers" "$work/headers.unechoed"; do
  if out="$("$engine" verify-response "${hybrid[@]}" --challenge "$(challenge)" --path /v1/markets \
    --headers "$headers" --body "$work/body" 2>&1)"; then
    fail "the response verified under another challenge"
  fi
  grep -qE "echoes another challenge|not the attested key's" <<< "$out" || fail "unexpected refusal: $out"
done

step "a signed stream of 20 frames from the start of the log verifies, its first frame a chain point"
streamed="$(challenge)"
from_start="/v1/stream?from=0&signed=1&challenge=$streamed"
capture "$from_start" 20 "$work/frames" "$work/frame-arrivals" || fail "the signed stream could not be read"
jq -se 'map(.n) == [range(0; 20)] and (.[0].pq | length) == 4412' "$work/frames" > /dev/null \
  || fail "frames are not n 0..19 from a chain point"
"$engine" verify-frames "${hybrid[@]}" --challenge "$streamed" --path "$from_start" --frames "$work/frames" \
  --arrivals "$work/frame-arrivals" --heartbeat-interval-ms 1000 > "$work/frames.verified" \
  || fail "the stream did not verify"
grep -q "and ML-DSA key 0x" "$work/frames.verified" || fail "unexpected verdict: $(cat "$work/frames.verified")"

step "the same frames fail as the answer to a request from another start"
if out="$("$engine" verify-frames "${hybrid[@]}" --challenge "$streamed" --path "${from_start/from=0/from=5}" \
  --frames "$work/frames" 2>&1)"; then
  fail "frames verified as the answer to another start"
fi
grep -q "not the attested key's" <<< "$out" || fail "unexpected refusal of another start: $out"

step "the same frames with one removed fail at the gap"
sed '10d' "$work/frames" > "$work/frames.gap"
if out="$("$engine" verify-frames "${hybrid[@]}" --challenge "$streamed" --path "$from_start" \
  --frames "$work/frames.gap" 2>&1)"; then
  fail "frames with a gap verified"
fi
grep -q "line 10" <<< "$out" && grep -q "frame 10 arrived where frame 9 was due" <<< "$out" \
  || fail "unexpected refusal of a gap: $out"

step "a live signed stream on the quiet log gets a heartbeat, a chain point, each interval"
live="$(challenge)"
live_only="/v1/stream?signed=1&challenge=$live"
capture "$live_only" 7 "$work/beats" "$work/beat-arrivals" || fail "the live signed stream could not be read"
jq -se 'all(.[]; (.msg | fromjson | .type == "heartbeat" and (.head | test("^[0-9]+:[0-9]+$"))) and (.pq | length) == 4412)' \
  "$work/beats" > /dev/null || fail "a live frame on the quiet log is not a heartbeat with a point: $(cat "$work/beats")"
"$engine" verify-frames "${hybrid[@]}" --challenge "$live" --path "$live_only" --frames "$work/beats" \
  --arrivals "$work/beat-arrivals" --heartbeat-interval-ms 1000 > "$work/beats.verified" \
  || fail "the heartbeats did not verify"
grep -q "confirmed through n 6$" "$work/beats.verified" || fail "unexpected verdict: $(cat "$work/beats.verified")"
# At most the one-second interval apart, with a second for a loaded machine.
awk 'NR == 1 && $1 > 2000 { exit 1 } NR > 1 && $1 - last > 2000 { exit 1 } { last = $1 }' "$work/beat-arrivals" \
  || fail "a heartbeat came late: $(tr '\n' ' ' < "$work/beat-arrivals")ms after the upgrade"

step "the heartbeats with their points removed after the first fail at the deadline"
jq -c 'if .n > 0 then del(.pq) else . end' "$work/beats" > "$work/beats.stripped"
if out="$("$engine" verify-frames "${hybrid[@]}" --challenge "$live" --path "$live_only" \
  --frames "$work/beats.stripped" --arrivals "$work/beat-arrivals" --heartbeat-interval-ms 1000 2>&1)"; then
  fail "heartbeats with their points removed verified: $out"
fi
grep -q "no ML-DSA signature confirmed frame 1 within 3000 ms" <<< "$out" || fail "unexpected refusal: $out"
# The refusal comes at the first heartbeat past frame 1's deadline, not before it.
line="$(sed -n 's/^Error: line \([0-9]*\).*/\1/p' <<< "$out")"
[[ "$line" =~ ^[0-9]+$ ]] || fail "no failing line: $out"
awk -v line="$line" 'NR == 2 { first = $1 } NR == line - 1 && $1 - first > 3000 { exit 1 }
  NR == line && $1 - first <= 3000 { exit 1 }' "$work/beat-arrivals" \
  || fail "the refusal at line $line is not at the deadline: $(tr '\n' ' ' < "$work/beat-arrivals")"

step "a heartbeat whose point is swapped from another heartbeat fails at once"
jq -c --slurpfile beats "$work/beats" 'if .n == 2 then .pq = $beats[3].pq else . end' "$work/beats" \
  > "$work/beats.forged"
if out="$("$engine" verify-frames "${hybrid[@]}" --challenge "$live" --path "$live_only" \
  --frames "$work/beats.forged" --arrivals "$work/beat-arrivals" --heartbeat-interval-ms 1000 2>&1)"; then
  fail "a heartbeat with a swapped point verified"
fi
grep -q "line 3" <<< "$out" && grep -q "the ML-DSA signature is not the attested key's" <<< "$out" \
  || fail "unexpected refusal: $out"

step "stop the node"
kill -TERM "$node_pid"
wait "$node_pid" || fail "node exited with an error"
node_pid=""

echo "PASS: responses verify with both signatures and frames with their chain points; tampering, replay, gaps, a removed point and a stripped, altered or swapped ML-DSA signature fail"
