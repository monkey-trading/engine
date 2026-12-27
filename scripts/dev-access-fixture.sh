#!/usr/bin/env bash
# Sourced by local Anvil scenarios. The source signs synthetic classifications with Anvil key 0.
# ACCESS_MAX_AGE sets the freshness bound (30s by default), and ACCESS_SOURCE_DELAY_MS, read when the
# fixture is set, how long the source takes to answer (none by default).

build_access_tools() {
  # CI builds both once and hands them to the scenarios that set ENGINE_PREBUILT.
  if [ -z "${ENGINE_PREBUILT:-}" ]; then
    cargo build -q --locked -p engine-node --example access_source --manifest-path "$root/Cargo.toml"
    cargo build -q --locked -p engine-core --example sign_request --manifest-path "$root/Cargo.toml"
  fi
  access_target="$(cargo metadata --format-version 1 --no-deps --manifest-path "$root/Cargo.toml" | jq -r .target_directory)"
  access_signer="$access_target/debug/examples/sign_request"
}

start_access_fixture() {
  local port="${ACCESS_SOURCE_PORT:-18846}"
  printf '%s\n' '{"mode":"clear","jurisdictions":{},"sanctioned":[]}' > "$work/access-fixture.json"
  "$access_target/debug/examples/access_source" "127.0.0.1:$port" 31337 "$vault" "$work/access-fixture.json" \
    > "$work/access-source.log" 2>&1 &
  access_fixture_pid=$!
  for _ in $(seq 1 100); do
    kill -0 "$access_fixture_pid" 2>/dev/null || fail "access fixture source exited"
    if curl --max-time 2 -sf "http://127.0.0.1:$port" -H 'content-type: application/json' \
      -d '{"request_hash":"0x0000000000000000000000000000000000000000000000000000000000000000","account":null,"payer":null,"peer":null}' >/dev/null; then
      return 0
    fi
    sleep 0.1
  done
  fail "access fixture source did not start"
}

write_access_config() {
  cat >> "$1" <<EOF

[access]
source = "$(cast wallet address --private-key "$deployer_key")"
endpoint = "http://127.0.0.1:${ACCESS_SOURCE_PORT:-18846}"
timeout = "2s"
max_age = "${ACCESS_MAX_AGE:-30s}"
max_response_bytes = 4096
max_in_flight = 8
max_in_flight_per_account = 2
max_in_flight_per_client = 4
reserved_in_flight = 2
EOF
}

access_signed_body() {
  local private_key="$1" kind="$2" body="$3" account nonce expires_at
  account="$(jq -r .account <<< "$body")"
  # A session key signs on its own nonce sequence: ACCESS_NONCE_OF names it.
  nonce="$(curl --max-time 5 -skf "$api/v1/accounts/${ACCESS_NONCE_OF:-$account}/nonce" | jq -er .next_nonce)"
  expires_at="$(python3 -c 'import time; print(int(time.time() * 1000) + 60000)')"
  SIGNER_KEY="${private_key#0x}" "$access_signer" 31337 "$vault" "$nonce" "$expires_at" "$kind" "$body"
}

access_post() {
  curl --max-time 10 -skf "$api$1" -H 'content-type: application/json' \
    -H 'x-forwarded-for: 203.0.113.99' -H 'forwarded: for=203.0.113.99' -d "$2"
}

access_attest() {
  local private_key="$1" account signed events
  account="$(cast wallet address --private-key "$private_key")"
  for _ in $(seq 1 150); do
    if [[ "$(curl --max-time 2 -sk "$api/v1/accounts/$account/eligibility" | jq -r '.class // "none"')" == professional ]]; then
      return 0
    fi
    signed="$(access_signed_body "$private_key" eligibility "{\"account\":\"$account\",\"class\":\"professional\"}")"
    events="$(access_post /v1/eligibility "$signed" || true)"
    if jq -e 'any(.[]?; .type == "eligibility_attested")' <<< "$events" >/dev/null 2>&1; then return 0; fi
    sleep 0.2
  done
  fail "signed eligibility declaration was not recorded"
}

# The order body for `account`: a market order quoted at the market's mark, or with ACCESS_ORDER_THROUGH_BOOK a limit through it.
access_order_body() {
  local account="$1" mark
  mark="$(curl --max-time 5 -skf "$api/v1/markets" | jq -er '.[] | select(.id == 1) | .mark')"
  local side="${ACCESS_ORDER_SIDE:-buy}" kind
  kind="{\"kind\":\"market\",\"quoted\":\"$mark\"}"
  if [[ -n "${ACCESS_ORDER_THROUGH_BOOK:-}" ]]; then
    # A limit 5% through the book, far past the mock feed's move over any wait, fills at the current price
    # where a market order's slippage bound (at most the market's own) would refuse a move over the wait.
    kind="$(awk -v mark="$mark" -v side="$side" 'BEGIN { printf "{\"kind\":\"limit\",\"price\":\"%.2f\"}", mark * (side == "buy" ? 1.05 : 0.95) }')"
  fi
  echo "{\"account\":\"$account\",\"client_id\":46,\"market\":1,\"side\":\"$side\",\"qty\":\"0.01\",\"kind\":$kind}"
}

access_request() {
  local private_key="$1" kind="$2" account body
  account="$(cast wallet address --private-key "$private_key")"
  if [[ "$kind" == withdrawal ]]; then
    body="{\"account\":\"$account\",\"amount\":\"1\"}"
  else
    body="$(access_order_body "$account")"
  fi
  access_signed_body "$private_key" "$kind" "$body"
}

# An order for `account` that its session key signs, on the key's own nonce sequence.
access_session_order() {
  local session_key="$1" account="$2"
  ACCESS_NONCE_OF="$(cast wallet address --private-key "$session_key")" \
    access_signed_body "$session_key" order "$(access_order_body "$account")"
}

# Fails unless the request, sent with method `$4` (POST by default), answers 403 with the error `$3`.
access_expect_forbidden() {
  local route="$1" signed="$2" expected="$3" method="${4:-POST}" response code body
  response="$(curl --max-time 10 -sk -X "$method" -w '\n%{http_code}' "$api$route" -H 'content-type: application/json' -d "$signed")"
  code="${response##*$'\n'}"
  body="${response%$'\n'*}"
  [[ "$code" == 403 && "$(jq -r .error <<< "$body")" == "$expected" ]] || fail "$method $route answered $code $body, expected 403 $expected"
}

access_set_fixture() {
  python3 - "$work/access-fixture.json" "$1" "${2:-}" "${3:-}" "${ACCESS_SOURCE_DELAY_MS:-0}" <<'PY'
import json, os, sys
path, mode, account, jurisdiction, delay_ms = sys.argv[1:]
fixture = {"mode": mode, "jurisdictions": {}, "sanctioned": [], "delay_ms": int(delay_ms)}
if jurisdiction:
    fixture["jurisdictions"][account.lower()] = jurisdiction
elif account:
    fixture["sanctioned"].append(account.lower())
with open(path + ".new", "w") as out:
    json.dump(fixture, out)
os.replace(path + ".new", path)
PY
}

# The calls the source has answered for `account`.
access_calls() {
  local account
  account="$(tr '[:upper:]' '[:lower:]' <<< "$1")"
  curl --max-time 2 -sf "http://127.0.0.1:${ACCESS_SOURCE_PORT:-18846}/calls" | jq -r --arg account "$account" '.[$account] // 0'
}

# Waits until every decision the source made before now has run out on the node, refreshes in flight
# included, so each account's next request carries a decision made after now, or asks for one.
access_decisions_run_out() {
  local bound="${ACCESS_MAX_AGE:-30s}"
  access_sleep $((2 * ${bound%s} + 2))
}

# Sleeps `seconds` in slices of at most 60, calling `access_tick` after each if the scenario defines one,
# so a scenario on a chain that mines only for transactions can keep its head moving through a long wait.
access_sleep() {
  local left="$1" slice
  while ((left > 0)); do
    slice=$((left < 60 ? left : 60))
    sleep "$slice"
    left=$((left - slice))
    if declare -F access_tick >/dev/null; then access_tick; fi
  done
}
