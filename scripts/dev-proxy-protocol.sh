#!/usr/bin/env bash
# Runs the scenario for the client address behind a pass-through proxy.
#
# The node uses the mocks of `config/dev.toml`, a synthetic signed access source, and `[api.proxy_protocol] trusted =
# ["::1/128"]`. A loopback forwarder stands in for the proxy. It connects from `::1`, prepends a PROXY protocol v2
# header that carries the address of the client that its port stands for, and relays the bytes without reading them.
# The scenario uses curl and short Python probes, and checks the following:
#
# 1. Two client addresses behind the forwarder have separate request limits. A client that spends its limit does not
#    affect the other client, which is still served.
# 2. An account declares from an address that the source places in the United States. The declaration is rejected in the
#    public log. The account then declares from an allowed address, and the declaration is admitted. An order from the US
#    address is rejected, and an order from the allowed address fills. The `X-Forwarded-For` header has no effect on any
#    of this.
# 3. A connection from the forwarder that opens with a LOCAL header, as a health check does, is served as the proxy's
#    own connection.
# 4. A connection from outside the trusted range that sends a header is closed. So is a connection from the forwarder
#    that sends no header.
#
# The limiter's bucket refills at one request a second, which is the slowest rate that the config allows. The scenario
# probes the limit over one connection, so that a slow runner cannot refill the bucket between two requests unnoticed.
#
# Needs python3, curl, and jq, and the public Roughtime servers that `config/dev.toml` sets. The variables `API_PORT`,
# `METRICS_PORT`, `ACCESS_SOURCE_PORT` and `FORWARDER_PORT` override the ports 18480, 19864, 18846 and 18490. The
# forwarder takes the port in `FORWARDER_PORT` and the next six ports. `SCENARIO_ARTIFACTS` names a directory that keeps
# the logs.
set -Eeuo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
api_port="${API_PORT:-18480}"
metrics_port="${METRICS_PORT:-19864}"
source_port="${ACCESS_SOURCE_PORT:-18846}"
fwd="${FORWARDER_PORT:-18490}"
vault="0x0000000000000000000000000000000000000000"
# This is Anvil's published account 1. The node's mock TEE accepts published keys.
trader_key="59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d"
trader="0x70997970C51812dc3A010C7d01b50e0d17dc79C8"
node_pid=""
source_pid=""
forwarder_pid=""

cleanup() {
  for pid in "$node_pid" "$source_pid" "$forwarder_pid"; do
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
fail() { echo "FAIL: $*" >&2; tail -n 40 "$work"/node.log >&2 || true; exit 1; }
trap 'fail "the command at line $LINENO failed"' ERR

# The forwarder's ports. Each port is a proxy that sends the header of one client address. The last two ports send no
# header and a LOCAL header.
allowed_a=$fwd; allowed_b=$((fwd + 1)); us=$((fwd + 2)); spare_a=$((fwd + 3)); spare_b=$((fwd + 4)); headerless=$((fwd + 5)); local_check=$((fwd + 6))
allowed_a_ip="203.0.113.7"; allowed_b_ip="203.0.113.9"; us_ip="198.51.100.5"

step "build the node and the scenario's tools"
[ -n "${ENGINE_PREBUILT:-}" ] || cargo build -q --locked -p engine-node --manifest-path "$root/Cargo.toml"
source "$root/scripts/dev-access-fixture.sh"
build_access_tools
engine="$(cargo metadata --format-version 1 --no-deps --manifest-path "$root/Cargo.toml" | jq -r .target_directory)/debug/engine"

step "start the access source, which places $us_ip in the United States and the other client addresses nowhere"
printf '{"mode":"clear","jurisdictions":{},"sanctioned":[],"peers":{"%s":"allowed","%s":"allowed","%s":"united_states"}}\n' \
  "$allowed_a_ip" "$allowed_b_ip" "$us_ip" > "$work/access-fixture.json"
"$access_target/debug/examples/access_source" "127.0.0.1:$source_port" 31337 "$vault" "$work/access-fixture.json" \
  > "$work/access-source.log" 2>&1 &
source_pid=$!

step "write the node config: dual-stack listener, proxy range ::1, access source, a small request burst"
burst=100
sed -e "s|127.0.0.1:8080|[::]:$api_port|" \
  -e "s|127.0.0.1:9464|127.0.0.1:$metrics_port|" \
  -e "s|data/dev|$work|g" \
  -e "s|^per_ip = .*|per_ip = { per_second = 1, burst = $burst }|" \
  "$root/config/dev.toml" > "$work/node.toml"
cat >> "$work/node.toml" <<EOF

[api.proxy_protocol]
trusted = ["::1/128"]

[access]
source = "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266"
endpoint = "http://127.0.0.1:$source_port"
timeout = "2s"
max_age = "30s"
max_response_bytes = 4096
max_in_flight = 8
max_in_flight_per_account = 2
max_in_flight_per_client = 4
reserved_in_flight = 2
EOF
for edit in "[::]:$api_port" "per_ip = { per_second = 1, burst = $burst }" 'trusted = ["::1/128"]'; do
  grep -qF "$edit" "$work/node.toml" || fail "config edit missing: $edit"
done

step "start the forwarder: each port prepends the header for its client; one prepends none, the last a LOCAL header"
python3 - "$fwd" "$api_port" "$allowed_a_ip" "$allowed_b_ip" "$us_ip" 203.0.113.50 203.0.113.51 none local <<'PY' > "$work/forwarder.log" 2>&1 &
import asyncio, random, socket, struct, sys

first_port, node_port, *claims = int(sys.argv[1]), int(sys.argv[2]), *sys.argv[3:]
SIGNATURE = b"\r\n\r\n\x00\r\nQUIT\n"


def header(client):
    # The header is version 2 with the command PROXY, for TCP over IPv4. It holds the client's address, and then the
    # proxy-side address.
    addresses = socket.inet_aton(client) + socket.inet_aton("192.0.2.1")
    ports = struct.pack("!HH", random.randint(1024, 65535), 443)
    return SIGNATURE + bytes([0x21, 0x11]) + struct.pack("!H", 12) + addresses + ports


async def pipe(reader, writer):
    try:
        while data := await reader.read(65536):
            writer.write(data)
            await writer.drain()
    except OSError:
        pass
    finally:
        writer.close()


def forward(client):
    async def handle(reader, writer):
        upstream_reader, upstream_writer = await asyncio.open_connection("::1", node_port)
        if client == "local":
            # The command LOCAL carries no addresses. It marks the proxy's own connection.
            upstream_writer.write(SIGNATURE + bytes([0x20, 0x00]) + struct.pack("!H", 0))
        elif client != "none":
            upstream_writer.write(header(client))
        await asyncio.gather(pipe(reader, upstream_writer), pipe(upstream_reader, writer))

    return handle


async def main():
    for offset, client in enumerate(claims):
        await asyncio.start_server(forward(client), "127.0.0.1", first_port + offset)
    await asyncio.Event().wait()


asyncio.run(main())
PY
forwarder_pid=$!

step "start the node"
max_drift="$(awk -F'"' '/^max_drift = / { print $2 }' "$root/config/dev.toml")"
[[ "$max_drift" =~ ^[0-9]+s$ ]] || fail "expected time.max_drift in whole seconds, got '$max_drift'"
sample_within="$(( ${max_drift%s} + 15 ))"
"$engine" run --config "$work/node.toml" > "$work/node.log" 2>&1 &
node_pid=$!
for _ in $(seq 1 $(( sample_within * 5 ))); do
  grep -q 'first trusted time sample: sequencing started' "$work/node.log" && break
  kill -0 "$node_pid" 2>/dev/null || fail "the node exited"
  sleep 0.2
done
grep -q 'first trusted time sample: sequencing started' "$work/node.log" || fail "the node never started sequencing"

direct="https://127.0.0.1:$api_port"
via() { echo "https://127.0.0.1:$1"; }
status() { curl -sk --max-time 5 -o /dev/null -w '%{http_code}' "$@"; }
expect() { [[ "$2" == "$3" ]] || fail "$1: expected '$3', got '$2'"; }
wait_for() {
  local got=""
  for _ in $(seq 1 150); do
    got="$("$1" "$2")"
    [[ "$got" == "$3" ]] && return 0
    sleep 0.2
  done
  fail "$1 $2: expected $3, got $got"
}
marked() { curl --max-time 5 -sk "$direct/v1/markets" | jq -r '[.[]? | select(.id == 1) | .mark | values] | first // "none"'; }
mark_set() { [[ "$(marked)" == none ]] && echo no || echo yes; }
wait_for mark_set "" yes

# Prints a signed request body for the trader. The argument `$1` is the kind of the request, and `$2` is the unsigned
# body. The nonce to sign comes from the node, and the expiry comes from the clock.
signed() {
  local nonce expires_at
  nonce="$(curl --max-time 5 -skf "$direct/v1/accounts/$trader/nonce" | jq -er .next_nonce)"
  expires_at="$(python3 -c 'import time; print(int(time.time() * 1000) + 60000)')"
  SIGNER_KEY="$trader_key" "$access_signer" 31337 "$vault" "$nonce" "$expires_at" "$1" "$2"
}
# Posts the body `$3` to the path `$2` through the forwarder port `$1`. The forwarding headers claim loopback and an
# allowed address, but only the address in the proxy's header counts.
post_via() {
  curl --max-time 10 -skf "$(via "$1")$2" -H 'content-type: application/json' \
    -H 'x-forwarded-for: 127.0.0.1' -H 'forwarded: for=203.0.113.7' -d "$3"
}
trader_balance() {
  curl --max-time 5 -sk "$direct/v1/accounts/$trader" | jq -r '.balance // "none" | if . == "none" then . else tonumber | floor | tostring end'
}

step "an unclaimed account's deposit waits for a declaration; one from a US address is refused in the log"
events="$(curl --max-time 10 -skf "$direct/v1/dev/deposit" -H 'content-type: application/json' \
  -d "{\"account\":\"$trader\",\"amount\":\"1000\"}")"
jq -e 'any(.[]; .type == "deposit_pending")' <<< "$events" > /dev/null || fail "the deposit did not wait: $events"
declaration="{\"account\":\"$trader\",\"class\":\"professional\"}"
events="$(post_via "$us" /v1/eligibility "$(signed eligibility "$declaration")")"
jq -e 'length == 1 and .[0].type == "eligibility_rejected" and .[0].reason.reason == "united_states"' <<< "$events" \
  > /dev/null || fail "a declaration behind the proxy from a US address was not refused: $events"
expect "balance after the refused declaration" "$(trader_balance)" none

step "the same declaration from an allowed address is recorded and the deposit credited"
events="$(post_via "$allowed_a" /v1/eligibility "$(signed eligibility "$declaration")")"
jq -e 'any(.[]; .type == "eligibility_attested")' <<< "$events" > /dev/null || fail "an allowed declaration failed: $events"
wait_for trader_balance "" 1000

step "an order is refused from the US address and filled from an allowed one"
mark="$(marked)"
order="{\"account\":\"$trader\",\"client_id\":1,\"market\":1,\"side\":\"buy\",\"qty\":\"0.01\",\"kind\":{\"kind\":\"market\",\"quoted\":\"$mark\"}}"
events="$(post_via "$us" /v1/orders "$(signed order "$order")")"
jq -e 'any(.[]; .type == "order_rejected" and .reason.kind == "access" and .reason.reason == "united_states")' \
  <<< "$events" > /dev/null || fail "an order from the US address was not refused: $events"
events="$(post_via "$allowed_b" /v1/orders "$(signed order "$order")")"
jq -e 'any(.[]; .type == "fill")' <<< "$events" > /dev/null || fail "an order from an allowed address did not fill: $events"

step "clients behind one proxy have their own request limits"
# One client spends its burst and is rejected, and its next request, a moment later, is rejected too.
# Both requests run in one process over one connection. The bucket refills one token each second. A request that
# follows the rejection by less than a second must therefore be rejected. A stall of a second or more, which the
# probe measures, excuses a request that is served, and the probe then runs again.
python3 - "$spare_a" "$burst" <<'PY' || fail "a client behind the proxy was not limited as configured"
import http.client, ssl, sys, time

port, burst, refill = int(sys.argv[1]), int(sys.argv[2]), 1.0
context = ssl.create_default_context()
context.check_hostname, context.verify_mode = False, ssl.CERT_NONE
connection = http.client.HTTPSConnection("127.0.0.1", port, context=context, timeout=10)


def health():
    connection.request("GET", "/v1/health")
    response = connection.getresponse()
    response.read()
    return response.status


for attempt in range(1, 6):
    for sent in range(1, 3 * burst):
        if health() == 429:
            break
    else:
        sys.exit("never limited after %d requests" % (3 * burst))
    limited_at = time.monotonic()
    again = health()
    waited = time.monotonic() - limited_at
    print("limited after %d requests; the next, %.3fs later, got %d" % (sent, waited, again))
    if again == 429:
        break
    if waited < refill:
        sys.exit("the limited client was served %.3fs after a refusal, before its bucket could refill" % waited)
else:
    sys.exit("a stalled runner refilled the bucket on every attempt")
PY
expect "another client behind the same proxy" "$(status "$(via "$spare_b")/v1/health")" 200
expect "a direct client" "$(status "$direct/v1/health")" 200
expect "the first client, from the proxy's own address" "$(status "$(via "$allowed_a")/v1/health")" 200

step "a LOCAL header is the proxy's own connection and is served without an alert"
expect "the forwarder's LOCAL port" "$(status "$(via "$local_check")/v1/health")" 200
if grep -q 'alert="api_proxy_header_refused"' "$work/node.log"; then fail "a LOCAL header raised the refusal alert"; fi

step "a header from outside the trusted range is refused, and a trusted peer without one is too"
python3 - "$api_port" "$us_ip" <<'PY'
import socket, struct, sys

port, client = int(sys.argv[1]), sys.argv[2]
header = (
    b"\r\n\r\n\x00\r\nQUIT\n"
    + bytes([0x21, 0x11])
    + struct.pack("!H", 12)
    + socket.inet_aton(client)
    + socket.inet_aton("192.0.2.1")
    + struct.pack("!HH", 40000, 443)
)
# These connections come from 127.0.0.1, which is not the proxy. The node does not read the header as a proxy header,
# and the connection ends.
for payload in (header, b"PROXY TCP4 %s 192.0.2.1 40000 443\r\n" % client.encode()):
    with socket.create_connection(("127.0.0.1", port), timeout=5) as conn:
        conn.sendall(payload)
        try:
            data = conn.recv(4096)
        except ConnectionResetError:
            data = b""
        # The node may raise an alert, and then it closes the connection or resets it. The node never sends a
        # response.
        assert b"HTTP/" not in data, data
        conn.settimeout(5)
        try:
            while conn.recv(4096):
                pass
        except ConnectionResetError:
            pass
PY
if curl -sk --max-time 5 -o /dev/null "$(via "$headerless")/v1/health"; then fail "a trusted peer without a header was served"; fi
expect "the forwarder's other ports" "$(status "$(via "$allowed_a")/v1/health")" 200
grep -q 'alert="api_proxy_header_refused"' "$work/node.log" || fail "a trusted peer's missing header raised no alert"
if grep -Eq "$us_ip|$allowed_a_ip" "$work"/log/[0-9]*.jsonl; then fail "a client address leaked into the public log"; fi

echo "PASS: per-client limits and screening use the proxied address; forged headers are refused"
