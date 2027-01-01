#!/usr/bin/env bash
# Runs the browser-origin allowlist scenario against a dev node, and checks it with curl.
#
# The node uses the mocks of `config/dev.toml` and sets `api.allowed_origins = ["http://localhost:3000"]`. The
# scenario checks these outcomes:
#   1. A preflight request and a `GET /v1/markets` from the listed origin carry that exact origin back.
#   2. The same requests from `http://evil.test` carry no CORS headers.
#   3. A stream upgrade from the evil origin gets status 403, and from the listed origin it gets 101.
#   4. `/v1/admin` gets no CORS headers and no successful preflight, even from the listed origin.
#   5. A request that the rate limiter rejects with status 429 still carries the listed origin. Once the burst is
#      spent and the next token is taken, a preflight from the listed origin is also rejected with 429. The one
#      exception is a stall of a second or more, measured since the last rejection, which lets the bucket refill.
#
# Needs curl, jq and python3, and the public Roughtime servers that `config/dev.toml` lists. `API_PORT` and
# `METRICS_PORT` override the default ports 18380 and 19764. `SCENARIO_ARTIFACTS` names a directory that keeps the
# node's log.
set -Eeuo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
api_port="${API_PORT:-18380}"
metrics_port="${METRICS_PORT:-19764}"
listed="http://localhost:3000"
evil="http://evil.test"
base="https://127.0.0.1:$api_port"
node_pid=""

cleanup() {
  if [[ -n "$node_pid" ]]; then kill "$node_pid" 2>/dev/null || true; wait "$node_pid" 2>/dev/null || true; fi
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

[ -n "${ENGINE_PREBUILT:-}" ] || (cd "$root" && cargo build -p engine-node --locked --quiet)
engine="$(cargo metadata --format-version 1 --no-deps --manifest-path "$root/Cargo.toml" | jq -r .target_directory)/debug/engine"

max_drift="$(awk -F'"' '/^max_drift = / { print $2 }' "$root/config/dev.toml")"
[[ "$max_drift" =~ ^[0-9]+s$ ]] || fail "expected time.max_drift in whole seconds, got '$max_drift'"
sample_within="$(( ${max_drift%s} + 15 ))"

step "write the node config with one allowed origin and a small request burst"
sed -e "s|127.0.0.1:8080|127.0.0.1:$api_port|" \
  -e "s|127.0.0.1:9464|127.0.0.1:$metrics_port|" \
  -e "s|data/dev|$work|g" \
  -e 's|^per_ip = .*|per_ip = { per_second = 1, burst = 40 }|' \
  "$root/config/dev.toml" |
  sed -e "s|^allowed_origins = .*|allowed_origins = [\"$listed\"]|" \
  > "$work/node.toml"
for edit in ":$api_port\"" "burst = 40" "allowed_origins = [\"$listed\"]"; do
  grep -qF "$edit" "$work/node.toml" || fail "config edit missing: $edit"
done

"$engine" run --config "$work/node.toml" > "$work/node.log" 2>&1 &
node_pid=$!
for _ in $(seq 1 $(( sample_within * 5 ))); do
  grep -q 'first trusted time sample: sequencing started' "$work/node.log" && break
  kill -0 "$node_pid" 2>/dev/null || fail "the node exited"
  sleep 0.2
done
grep -q 'first trusted time sample: sequencing started' "$work/node.log" || fail "the node never started sequencing"

# Prints the value of the response header $1 of a curl call, matched without regard to case. It prints nothing when the
# header is absent. The arguments after $1 are the curl request's arguments.
header() {
  local name="$1"; shift
  curl -sk -D - -o /dev/null "$@" | tr -d '\r' | awk -F': ' -v n="$(tr 'A-Z' 'a-z' <<< "$name")" 'tolower($1) == n { print $2 }'
}
status() { curl -sk -o /dev/null -w '%{http_code}' "$@"; }
expect() { [[ "$2" == "$3" ]] || fail "$1: expected '$3', got '$2'"; }
# Requests a WebSocket upgrade with the Origin header $1 and prints the status code. curl cuts the connection off after
# the status line.
upgrade_status() {
  curl -sk -o /dev/null -w '%{http_code}' --max-time 3 -H "Origin: $1" -H 'Connection: Upgrade' \
    -H 'Upgrade: websocket' -H 'Sec-WebSocket-Version: 13' -H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==' \
    "$base/v1/stream" || true
}

step "the listed origin gets its own origin back on a preflight and a read"
expect "preflight status" "$(status -X OPTIONS -H "Origin: $listed" -H 'Access-Control-Request-Method: POST' "$base/v1/orders")" 204
expect "preflight origin" "$(header Access-Control-Allow-Origin -X OPTIONS -H "Origin: $listed" -H 'Access-Control-Request-Method: POST' "$base/v1/orders")" "$listed"
expect "preflight headers" "$(header Access-Control-Allow-Headers -X OPTIONS -H "Origin: $listed" -H 'Access-Control-Request-Method: POST' "$base/v1/orders")" "Content-Type, X-Engine-Challenge, X-Engine-Version"
expect "read status" "$(status -H "Origin: $listed" "$base/v1/markets")" 200
expect "read origin" "$(header Access-Control-Allow-Origin -H "Origin: $listed" "$base/v1/markets")" "$listed"
expect "read vary" "$(header Vary -H "Origin: $listed" "$base/v1/markets")" "Origin"

step "another origin gets no CORS headers"
expect "evil read status" "$(status -H "Origin: $evil" "$base/v1/markets")" 200
expect "evil read origin" "$(header Access-Control-Allow-Origin -H "Origin: $evil" "$base/v1/markets")" ""
expect "evil preflight origin" "$(header Access-Control-Allow-Origin -X OPTIONS -H "Origin: $evil" -H 'Access-Control-Request-Method: POST' "$base/v1/orders")" ""
expect "evil preflight status" "$(status -X OPTIONS -H "Origin: $evil" -H 'Access-Control-Request-Method: POST' "$base/v1/orders")" 405

step "the stream refuses an unlisted origin before the upgrade"
expect "evil upgrade" "$(upgrade_status "$evil")" 403
expect "listed upgrade" "$(upgrade_status "$listed")" 101

step "the operator's admin route is closed to browsers"
expect "admin preflight status" "$(status -X OPTIONS -H "Origin: $listed" -H 'Access-Control-Request-Method: POST' "$base/v1/admin")" 405
expect "admin preflight origin" "$(header Access-Control-Allow-Origin -X OPTIONS -H "Origin: $listed" -H 'Access-Control-Request-Method: POST' "$base/v1/admin")" ""
expect "admin post origin" "$(header Access-Control-Allow-Origin -X POST -H "Origin: $listed" -H 'Content-Type: application/json' -d '{}' "$base/v1/admin")" ""

step "a rate-limited refusal still carries the listed origin"
# The bucket refills one token each second, which is the slowest rate that the config allows. A rejection leaves the
# bucket anywhere below one token, so a preflight right after a rejection may find the token that it needs. A served
# request that follows a rejection takes that token. The bucket then holds less than the time since the rejection, in
# seconds. A preflight less than a second after the rejection must therefore be rejected too. Only a measured stall of
# a second or more may excuse a preflight that is served. A new probe then repeats the check.
refill_ms=1000
now_ms() { python3 -c 'import time; print(time.time_ns() // 1000000)'; }
preflight() { status -X OPTIONS -H "Origin: $listed" -H 'Access-Control-Request-Method: POST' "$base/v1/orders"; }
probe() { curl -sk -D - -o /dev/null -H "Origin: $listed" "$base/v1/health" | tr -d '\r'; }
after_refusal=""
for _attempt in 1 2 3 4 5; do
  limited=""
  for _ in $(seq 1 80); do
    # The time before the request is never later than the server's check of the request. A span that is measured from
    # this time is therefore never too short.
    sent_at="$(now_ms)"
    response="$(probe)"
    if [[ "$(head -n 1 <<< "$response")" == *" 429"* ]]; then limited="$response"; limited_at="$sent_at"; break; fi
  done
  [[ -n "$limited" ]] || fail "the rate limiter never answered 429"
  grep -qix "access-control-allow-origin: $listed" <<< "$limited" || fail "the 429 carries no allowed origin: $limited"
  # Spend the token that refills next. Keep the time of the latest rejection before that token was spent.
  served=""
  for _ in $(seq 1 80); do
    sent_at="$(now_ms)"
    response="$(probe)"
    if [[ "$(head -n 1 <<< "$response")" == *" 429"* ]]; then limited_at="$sent_at"; else served=1; break; fi
  done
  [[ -n "$served" ]] || fail "the rate limiter never refilled a token"
  after_refusal="$(preflight)"
  waited_ms=$(( $(now_ms) - limited_at ))
  echo "limited; the preflight ${waited_ms}ms after the last refusal got $after_refusal"
  [[ "$after_refusal" == 429 ]] && break
  (( waited_ms >= refill_ms )) || fail "limited preflight: expected '429', got '$after_refusal' ${waited_ms}ms after a refusal, before its bucket could refill"
done
expect "limited preflight status" "$after_refusal" 429

echo "PASS: browser origins"
