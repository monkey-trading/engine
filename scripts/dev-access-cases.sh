#!/usr/bin/env bash
# Holds the access cases of the scenario in `scripts/dev-access-enforcement.sh`. The scenario sources this file after the
# ordinary Anvil deposit scenario. Each rejection is also checked in the public log.
#
# The node reuses a decision for an account and its address while the decision is fresh. A case that changes what the
# source answers must therefore wait for the decisions that the node made before it to run out.

# Anvil mines only for transactions. With no blocks, the waits for decisions to run out would add up to more than the
# custody watchdog's 300 s. Each wait therefore mines a block to keep the chain's head advancing.
access_tick() { mine 1; }

access_expect_refusal() {
  local private_key="$1" reason="$2" kind route signed events
  for kind in order withdrawal; do
    route=/v1/orders
    [[ "$kind" == withdrawal ]] && route=/v1/withdrawals
    signed="$(access_request "$private_key" "$kind")"
    events="$(access_post "$route" "$signed")"
    jq -e --arg reason "$reason" 'any(.[]; (.type == "order_rejected" or .type == "withdrawal_rejected") and .reason.kind == "access" and .reason.reason == $reason)' \
      <<< "$events" >/dev/null || fail "expected $reason from $route: $events"
  done
}

# Posts the trader's signed order on `side` and sets `order_took` to the number of seconds that the POST took. The
# function fails unless the order filled. A second argument names a rejection reason that the function expects instead
# of a fill.
#
# The order is a limit order through the book, as `access_order_body` describes. It fills at the current price, however
# long the source keeps it waiting and however far the mock feed moves meanwhile.
#
# Call this function directly and never in a command substitution. A failure inside a substitution would end only the
# substitution, and the caller would read an empty time.
access_timed_order() {
  local side="$1" expected="${2:-}" signed response events
  signed="$(ACCESS_ORDER_SIDE="$side" ACCESS_ORDER_THROUGH_BOOK=1 access_request "$trader_key" order)" \
    || fail "a $side order could not be built"
  response="$(curl --max-time 10 -sk -w '\n%{time_total}' "$api/v1/orders" -H 'content-type: application/json' -d "$signed")" \
    || fail "a $side order got no answer"
  order_took="${response##*$'\n'}"
  events="${response%$'\n'*}"
  [[ "$order_took" =~ ^[0-9]+([.][0-9]+)?$ ]] || fail "a $side order gave no time: $response"
  if [[ -z "$expected" ]]; then
    jq -e 'any(.[]; .type == "fill")' <<< "$events" >/dev/null || fail "a $side order did not fill: $events"
  else
    jq -e --arg reason "$expected" 'any(.[]; .type == "order_rejected" and .reason.reason == $reason)' <<< "$events" >/dev/null \
      || fail "a $side order was not refused with $expected: $events"
  fi
}

# Fails unless the time `$1` in seconds is at least `$3` when `$2` is `at_least`, or below `$3` when `$2` is `below`.
access_took() {
  python3 -c 'import sys; took, how, bound = float(sys.argv[1]), sys.argv[2], float(sys.argv[3]); sys.exit(0 if (took >= bound if how == "at_least" else took < bound) else 1)' "$1" "$2" "$3" \
    || fail "$4 took $1 s, not $2 $3 s"
}

# Sends the timed order on `side`, with its expected rejection reason if there is one, and checks its time against
# `bound`.
access_timed() {
  local how="$1" bound="$2" label="$3"
  shift 3
  access_timed_order "$@"
  access_took "$order_took" "$how" "$bound" "$label"
}

access_funding_reference() {
  local receipt
  receipt="$(cast send "$@" --rpc-url "$rpc" --json)"
  python3 -c 'import json,sys; r=json.load(sys.stdin); v=sys.argv[1].lower(); logs=[x for x in r["logs"] if x["address"].lower()==v]; assert len(logs)==1,logs; n=logs[0]["logIndex"]; n=int(n,16) if isinstance(n,str) else n; print("%020d:%s:%s:%d" % (int(r["blockNumber"],16), r["blockHash"], r["transactionHash"], n))' "$vault" <<< "$receipt"
}

access_held_reason() { curl --max-time 2 -sk "$api/v1/access/holds/$access_reference" | jq -r '.reason // "none"'; }

access_hold() {
  local reason="$1"
  mine 3
  wait_for access_held_reason "$reason"
  expected_deposits=$((expected_deposits + 1))
}

step "An eligible client fills signed API orders; forwarding headers cannot override the socket peer"
for side in buy sell; do
  signed="$(ACCESS_ORDER_SIDE="$side" access_request "$trader_key" order)"
  events="$(access_post /v1/orders "$signed")"
  jq -e 'any(.[]; .type == "fill")' <<< "$events" >/dev/null || fail "eligible $side order did not fill: $events"
done

step "A trader's first order waits on the source, its next orders reuse the decision, a refresh keeps a steady trader from waiting, a refusal is reused, and an expired decision is fetched again"
# The source answers each call one second late, so the time of an order that asks the source shows the delay.
ACCESS_SOURCE_DELAY_MS=1000 access_set_fixture clear
access_decisions_run_out
calls="$(access_calls "$trader")"
access_timed at_least 1 "the first order after the trader's decision ran out" buy
[[ "$(access_calls "$trader")" == $((calls + 1)) ]] || fail "the first order did not ask the source once"
for side in sell buy sell; do
  access_timed below 0.5 "an order on a fresh decision" "$side"
done
[[ "$(access_calls "$trader")" == $((calls + 1)) ]] || fail "orders on a fresh decision asked the source"
# Send one order every second for three freshness bounds. No order waits, and only the background refreshes ask the
# source.
bound="${ACCESS_MAX_AGE%s}"
steady_until=$((SECONDS + 3 * bound))
steady=0
while ((SECONDS < steady_until)); do
  side=buy
  ((steady % 2)) && side=sell
  access_timed below 0.5 "a steady trader's order" "$side"
  steady=$((steady + 1))
  sleep 1
done
# The trader ends flat, so that the house's NAV, which the later cases hold fixed, does not move with the price.
if ((steady % 2)); then
  access_timed below 0.5 "a steady trader's closing order" sell
  steady=$((steady + 1))
fi
refreshes=$(($(access_calls "$trader") - calls - 1))
((refreshes >= 2)) || fail "a steady trader's $steady orders saw $refreshes refreshes"
echo "a steady trader's $steady orders waited on no call; the source answered $refreshes refreshes"
# After the trader is idle for more than twice the bound, its decision runs out with no refresh, and its next order asks
# the source again.
access_sleep $((2 * bound + 2))
calls="$(access_calls "$trader")"
access_timed at_least 1 "the first order after an idle spell" buy
[[ "$(access_calls "$trader")" == $((calls + 1)) ]] || fail "an expired decision was not fetched again"
access_timed below 0.5 "the next order" sell
# The node asks the source once for a sanctioned account's rejection. It reuses the rejection for the account's next
# order and withdrawal.
ACCESS_SOURCE_DELAY_MS=1000 access_set_fixture clear "$trader"
access_decisions_run_out
calls="$(access_calls "$trader")"
access_timed at_least 1 "the first refused order" buy account_sanctioned
access_timed below 0.5 "a refused order on the kept refusal" buy account_sanctioned
events="$(access_post /v1/withdrawals "$(access_request "$trader_key" withdrawal)")"
jq -e 'any(.[]; .type == "withdrawal_rejected" and .reason.reason == "account_sanctioned")' <<< "$events" >/dev/null \
  || fail "a withdrawal on the kept refusal was not refused: $events"
[[ "$(access_calls "$trader")" == $((calls + 1)) ]] || fail "a refused account made the node ask the source again"
access_set_fixture clear
access_decisions_run_out
expected_balance="$(trader_balance)"
expected_nav="$(house_nav)"

step "US and sanctioned jurisdictions refuse authenticated orders and EVM withdrawals in the public log"
for classification in united_states sanctioned unknown; do
  access_set_fixture clear "$trader" "$classification"
  access_decisions_run_out
  reason="$classification"
  [[ "$classification" == sanctioned ]] && reason=sanctioned_jurisdiction
  [[ "$classification" == unknown ]] && reason=jurisdiction_unknown
  access_expect_refusal "$trader_key" "$reason"
done

step "Account sanctions and unavailable, stale, unknown and forged sources all fail closed"
access_set_fixture clear "$trader"
access_decisions_run_out
access_expect_refusal "$trader_key" account_sanctioned
for mode in unavailable stale unknown forged; do
  access_set_fixture "$mode"
  access_decisions_run_out
  case "$mode" in unavailable) reason=source_unavailable;; stale) reason=evidence_stale;; unknown) reason=account_unknown;; forged) reason=source_invalid;; esac
  access_expect_refusal "$trader_key" "$reason"
done
access_set_fixture clear

step "A screening outage remains pending across restart and automatically credits exactly once after recovery"
access_set_fixture unavailable
access_reference="$(access_funding_reference "$vault" 'depositFor(address,uint256)' "$trader" $((10 * usdc_units)) --private-key "$house_key")"
mine 3
access_pending_amount() { curl --max-time 2 -sk "$api/v1/access/pending/$access_reference" | jq -r '.amount // "none"'; }
access_pending_gauge() { curl --max-time 2 -sf "http://127.0.0.1:$metrics_port/metrics" | awk '$1 == "engine_access_pending_deposits" { print $2 }'; }
wait_for access_pending_amount 10
wait_for access_pending_gauge 1
expected_deposits=$((expected_deposits + 1))
[[ "$(trader_balance)" == "$expected_balance" ]] || fail "an outage deposit credited before screening"
stop_node
access_set_fixture clear
start_node
expected_balance="$(python3 -c 'from decimal import Decimal; import sys; print(Decimal(sys.argv[1]) + Decimal(10))' "$expected_balance")"
wait_for trader_balance "$expected_balance"
[[ "$(access_pending_amount)" == none ]] || fail "credited deposit remains pending"
wait_for access_pending_gauge 0
[[ "$(house_nav)" == "$expected_nav" ]] || fail "outage retry changed house NAV"
grep -Fq 'alert_resolved="access_source_failed"' "$work/node.log" || fail "screening recovery did not resolve its outage alert"

step "A never-credited signer cannot order; its deposit waits pending through a US declaration until an allowed one"
new_key="$(key 3)"
new_account="$(cast wallet address --private-key "$new_key")"
new_balance() { curl --max-time 2 -sk "$api/v1/accounts/$new_account" | jq -r '.balance // "none"'; }
signed="$(access_request "$new_key" order)"
code="$(curl --max-time 10 -sk -o /dev/null -w '%{http_code}' "$api/v1/orders" -H 'content-type: application/json' -d "$signed")"
[[ "$code" == "403" ]] || fail "a never-credited order answered $code"
access_reference="$(access_funding_reference "$vault" 'depositFor(address,uint256)' "$new_account" $((10 * usdc_units)) --private-key "$house_key")"
mine 3
wait_for access_pending_amount 10
expected_deposits=$((expected_deposits + 1))
stays new_balance none
new_class() { curl --max-time 2 -sk "$api/v1/accounts/$new_account/eligibility" | jq -r '.class // "none"'; }
access_set_fixture clear "$new_account" united_states
signed="$(access_signed_body "$new_key" eligibility "{\"account\":\"$new_account\",\"class\":\"professional\"}")"
events="$(access_post /v1/eligibility "$signed")"
jq -e 'length == 1 and .[0].type == "eligibility_rejected" and .[0].reason.kind == "access" and .[0].reason.reason == "united_states"' \
  <<< "$events" >/dev/null || fail "a declaration from a US peer was not publicly refused: $events"
[[ "$(new_class)" == none ]] || fail "a refused declaration was recorded"
stays new_balance none
[[ "$(access_pending_amount)" == 10 ]] || fail "a refused declaration released its pending deposit"
access_set_fixture clear
access_attest "$new_key"
wait_for new_balance 10
[[ "$(access_pending_amount)" == none ]] || fail "a credited deposit remains pending"

step "A fresh wallet declares and registers a session key with no deposit, and an order stays refused until a deposit credits it"
never_credited="account has never been credited"
must_declare="a never-credited account must declare first"
fresh_key="$(key 4)"
fresh_account="$(cast wallet address --private-key "$fresh_key" | tr '[:upper:]' '[:lower:]')"
session_key="$(key 5)"
session_account="$(cast wallet address --private-key "$session_key" | tr '[:upper:]' '[:lower:]')"
spare_account="$(cast wallet address --private-key "$(key 6)" | tr '[:upper:]' '[:lower:]')"
fresh_balance() { curl --max-time 2 -sk "$api/v1/accounts/$fresh_account" | jq -r '.balance // "none"'; }
fresh_nonce() { curl --max-time 2 -sk "$api/v1/accounts/$fresh_account/nonce" | jq -r .next_nonce; }
session_nonce() { curl --max-time 2 -sk "$api/v1/accounts/$session_account/nonce" | jq -r .next_nonce; }
session_expiry="$(python3 -c 'import time; print(int(time.time() * 1000) + 3600000)')"
fresh_registration() { echo "{\"account\":\"$fresh_account\",\"session_key\":\"$1\",\"expires_at\":$session_expiry}"; }
fresh_declaration="{\"account\":\"$fresh_account\",\"class\":\"professional\"}"
access_expect_forbidden /v1/orders "$(access_request "$fresh_key" order)" "$never_credited"
signed="$(access_signed_body "$fresh_key" session_key_registration "$(fresh_registration "$session_account")")"
access_expect_forbidden /v1/session-keys "$signed" "$must_declare"
signed="$(access_signed_body "$fresh_key" session_key_revocation "{\"account\":\"$fresh_account\",\"session_key\":\"$session_account\"}")"
access_expect_forbidden /v1/session-keys "$signed" "$must_declare" DELETE
[[ "$(fresh_nonce)" == 0 ]] || fail "a refused registration used the wallet's nonce"
access_attest "$fresh_key"
[[ "$(curl --max-time 2 -sk "$api/v1/accounts/$fresh_account/eligibility" | jq -r .class)" == professional ]] || fail "the declaration was not recorded"
access_expect_forbidden /v1/eligibility "$(access_signed_body "$fresh_key" eligibility "$fresh_declaration")" "account has already declared"
[[ "$(fresh_nonce)" == 1 ]] || fail "a second declaration used the wallet's nonce"
signed="$(access_signed_body "$fresh_key" session_key_registration "$(fresh_registration "$session_account")")"
events="$(access_post /v1/session-keys "$signed")"
jq -e 'length == 1 and .[0].type == "session_key_registered"' <<< "$events" >/dev/null || fail "the registration did not apply: $events"
# A wallet may also revoke a session key before its first deposit. The test registers a second key and then revokes it.
signed="$(access_signed_body "$fresh_key" session_key_registration "$(fresh_registration "$spare_account")")"
events="$(access_post /v1/session-keys "$signed")"
jq -e '.[0].type == "session_key_registered"' <<< "$events" >/dev/null || fail "the second registration did not apply: $events"
signed="$(access_signed_body "$fresh_key" session_key_revocation "{\"account\":\"$fresh_account\",\"session_key\":\"$spare_account\"}")"
events="$(curl --max-time 10 -skf -X DELETE "$api/v1/session-keys" -H 'content-type: application/json' -d "$signed")"
jq -e 'length == 1 and .[0].type == "session_key_revoked"' <<< "$events" >/dev/null || fail "the revocation did not apply: $events"
access_expect_forbidden /v1/orders "$(access_request "$fresh_key" order)" "$never_credited"
access_expect_forbidden /v1/orders "$(access_session_order "$session_key" "$fresh_account")" "$never_credited"
[[ "$(session_nonce)" == 0 ]] || fail "a refused order used the session key's nonce"
# These are the reads that the console makes for a wallet with no account. The history and nonce endpoints answer, and
# the account endpoint does not.
fresh_history() { curl --max-time 2 -sk "$api/v1/accounts/$fresh_account/history" | jq -r '[.events[]?.type] | unique | join(",")'; }
wait_for fresh_history "eligibility_attested,session_key_registered,session_key_revoked"
[[ "$(fresh_balance)" == none ]] || fail "a wallet with no deposit has an account"

step "A deposit after the declaration credits at its first screening, and the session key fills orders with no further account signature, across a restart"
fresh_nonce_before="$(fresh_nonce)"
access_reference="$(access_funding_reference "$vault" 'depositFor(address,uint256)' "$fresh_account" $((1000 * usdc_units)) --private-key "$house_key")"
fresh_reference="$access_reference"
mine 3
wait_for fresh_balance 1000
expected_deposits=$((expected_deposits + 1))
events="$(access_post /v1/orders "$(access_session_order "$session_key" "$fresh_account")")"
jq -e 'any(.[]; .type == "fill")' <<< "$events" >/dev/null || fail "the session key's order did not fill: $events"
stop_node
start_node
[[ "$(curl --max-time 2 -sk "$api/v1/accounts/$fresh_account/eligibility" | jq -r .class)" == professional ]] || fail "the declaration did not survive the restart"
# The feed needs a moment after a restart. An attempt that the node rejects uses a session nonce and no account
# signature.
session_sell_fills() {
  local events
  events="$(access_post /v1/orders "$(ACCESS_ORDER_SIDE=sell access_session_order "$session_key" "$fresh_account")" || true)"
  jq -e 'any(.[]?; .type == "fill")' <<< "$events" >/dev/null 2>&1 && echo filled || echo unfilled
}
wait_for session_sell_fills filled
[[ "$(fresh_nonce)" == "$fresh_nonce_before" ]] || fail "the session key's orders used the wallet's nonce"
[[ "$(session_nonce)" -ge 2 ]] || fail "the session key's orders did not use its own nonces"
expected_nav="$(house_nav)"

step "A sanctioned payer cannot fund an eligible beneficiary or the house by direct vault calls"
payer="$(cast wallet address --private-key "$house_key")"
access_set_fixture clear "$payer"
access_reference="$(access_funding_reference "$vault" 'depositFor(address,uint256)' "$trader" $((10 * usdc_units)) --private-key "$house_key")"
access_hold payer_sanctioned
access_reference="$(access_funding_reference "$vault" 'depositToHouse(uint256)' $((10 * usdc_units)) --private-key "$house_key")"
access_hold payer_sanctioned

step "Contract-wallet funding is screened as the wallet, independently of its transaction sender"
wallet="$(cd "$root/contracts" && create test/mocks/MockWallet.sol:MockWallet --constructor-args "$trader")"
send "$usdc" 'mint(address,uint256)' "$wallet" $((10 * usdc_units)) --private-key "$deployer_key"
access_set_fixture clear "$wallet"
access_reference="$(access_funding_reference "$wallet" 'fund(address,uint256)' "$vault" $((10 * usdc_units)) --private-key "$deployer_key")"
access_hold payer_sanctioned
[[ "$(trader_balance)" == "$expected_balance" ]] || fail "sanctioned payer changed trader balance"
[[ "$(house_nav)" == "$expected_nav" ]] || fail "held collateral changed house NAV"
# Counters belong to one process, so the test reads the held-deposit count before the restart below.
metrics="$(curl --max-time 2 -sf "http://127.0.0.1:$metrics_port/metrics")"
grep -Fq 'engine_rejections_total{event="deposit_held",reason="access"}' <<< "$metrics" || fail "held-deposit metric missing"

step "Sanctioned holds remain uncredited after source recovery, a restart and loss of the local cursor"
access_set_fixture clear
stop_node
rm "$work/custody-cursor.json"
start_node
wait_for rescanned_deposits "$expected_deposits"
[[ "$(access_held_reason)" == payer_sanctioned ]] || fail "a sanctioned hold was released"
[[ "$(trader_balance)" == "$expected_balance" ]] || fail "restart credited a sanctioned hold"
[[ "$(house_nav)" == "$expected_nav" ]] || fail "restart changed held collateral accounting"
grep -Fq 'alert="access_deposit_held"' "$work/node.log" || fail "held collateral has no operator alert"
step "A client past its fresh-account share is told to retry later, traders are unaffected, a pending deposit declares past the empty share, and the refusal clears on refill"
# Each client has a share of two requests, which refills at one request every ten seconds. The shared budget comes from
# the configuration.
sed -E 's/^per_client = .*/per_client = { per_minute = 6, burst = 2 }/' "$work/anvil.toml" > "$work/anvil-budgets.toml"
grep -Fq 'per_client = { per_minute = 6, burst = 2 }' "$work/anvil-budgets.toml" || fail "the low share was not written"
stop_node
start_node "$work/anvil-budgets.toml"
setup_key="$(key 7)"
setup_account="$(cast wallet address --private-key "$setup_key" | tr '[:upper:]' '[:lower:]')"
late_key="$(key 8)"
late_account="$(cast wallet address --private-key "$late_key" | tr '[:upper:]' '[:lower:]')"
paid_key="$(key 9)"
paid_account="$(cast wallet address --private-key "$paid_key" | tr '[:upper:]' '[:lower:]')"
# The node registers only the key's address, so the test needs no private key.
setup_session=0x00000000000000000000000000000000000000a1
late_nonce() { curl --max-time 2 -sk "$api/v1/accounts/$late_account/nonce" | jq -r .next_nonce; }
paid_balance() { curl --max-time 2 -sk "$api/v1/accounts/$paid_account" | jq -r '.balance // "none"'; }
# Prints three values of a POST, separated by `|`. They are the status, the Retry-After header in seconds, which is 0
# when the header is absent, and the error text.
budget_post() {
  local route="$1" body="$2" out
  out="$(curl --max-time 10 -sk -D "$work/budget.headers" -o "$work/budget.body" -w '%{http_code}' "$api$route" \
    -H 'content-type: application/json' -d "$body")"
  echo "$out|$(awk 'tolower($1) == "retry-after:" { print $2 + 0 }' "$work/budget.headers" | grep . || echo 0)|$(jq -r '.error // "ok"' "$work/budget.body" 2>/dev/null || echo ok)"
}
budget_code() { budget_post "$@" | cut -d'|' -f1; }
late_declaration="{\"account\":\"$late_account\",\"class\":\"professional\"}"
late_declares() { budget_code /v1/eligibility "$(access_signed_body "$late_key" eligibility "$late_declaration")"; }
# The health endpoint answers before the node has trusted time, but the node sequences a request only after it has
# trusted time. The test therefore waits for an order to fill, which spends none of the fresh-account budgets, before it
# spends the share.
trader_fills() {
  local events
  events="$(access_post /v1/orders "$(ACCESS_ORDER_SIDE=buy access_request "$trader_key" order)" || true)"
  jq -e 'any(.[]?; .type == "fill")' <<< "$events" >/dev/null 2>&1 && echo filled || echo unfilled
}
wait_for trader_fills filled

# A deposit for a wallet that has not declared waits as pending. The wallet has paid, but it is not yet set up.
access_reference="$(access_funding_reference "$vault" 'depositFor(address,uint256)' "$paid_account" $((10 * usdc_units)) --private-key "$house_key")"
mine 3
wait_for access_pending_amount 10
expected_deposits=$((expected_deposits + 1))
paid_declaration="{\"account\":\"$paid_account\",\"class\":\"professional\"}"

# Everything from here to the paid declaration takes about two seconds. That is inside the ten seconds that the share
# takes to refill a token. The test signs every body first, so that nothing slow sits between the proof that the share is
# empty and the post of the paid wallet.
paid_body="$(access_signed_body "$paid_key" eligibility "$paid_declaration")"
late_body="$(access_signed_body "$late_key" eligibility "$late_declaration")"
setup_declaration="{\"account\":\"$setup_account\",\"class\":\"professional\"}"
setup_body="$(access_signed_body "$setup_key" eligibility "$setup_declaration")"
[[ "$(budget_code /v1/eligibility "$setup_body")" == 200 ]] || fail "a fresh wallet's declaration was refused within the share"
registration="{\"account\":\"$setup_account\",\"session_key\":\"$setup_session\",\"expires_at\":$session_expiry}"
registration_body="$(access_signed_body "$setup_key" session_key_registration "$registration")"
[[ "$(budget_code /v1/session-keys "$registration_body")" == 200 ]] || fail "a fresh wallet's registration was refused within the share"

# The client's share is spent, so the node tells a second wallet when to try again. The wallet whose deposit is pending
# has paid, so its declaration needs no token from the empty share. The test posts that declaration right after.
IFS='|' read -r code retry message <<< "$(budget_post /v1/eligibility "$late_body")"
paid_code="$(budget_code /v1/eligibility "$paid_body")"
[[ "$code" == 429 && "$retry" -ge 1 && "$retry" -le 10 ]] || fail "a second wallet answered $code with Retry-After $retry"
[[ "$message" == "too many new wallets are being set up; try again later" ]] || fail "a second wallet was told: $message"
[[ "$paid_code" == 200 ]] || fail "a wallet with a pending deposit was refused past the empty share"
[[ "$(late_nonce)" == 0 ]] || fail "a refused declaration used the wallet's nonce"
[[ "$(trader_fills)" == filled ]] || fail "the credited trader's order was affected by the exhausted share"
wait_for paid_balance 10

# The rejection ends when the share refills.
wait_for late_declares 200
[[ "$(curl --max-time 2 -sk "$api/v1/accounts/$late_account/eligibility" | jq -r .class)" == professional ]] || fail "the refilled declaration was not recorded"

jq -se '
  [ .[] | select(.entry == "command") | .events[]? | select(.type == "order_rejected" or .type == "withdrawal_rejected") | .reason.reason ] as $reasons |
  ["united_states","sanctioned_jurisdiction","jurisdiction_unknown","account_sanctioned","source_unavailable","evidence_stale","account_unknown","source_invalid"] |
  all(.[]; . as $required | $reasons | index($required) != null)
' "$work"/log/[0-9]*.jsonl >/dev/null || fail "an API access refusal is missing from the public log"
jq -se --arg account "$new_account" '
  any(.[] | select(.entry == "command") | .events[]?; .type == "eligibility_rejected" and .account == ($account | ascii_downcase) and .reason.reason == "united_states")
' "$work"/log/[0-9]*.jsonl >/dev/null || fail "the refused US declaration is missing from the public log"
jq -se --arg account "$fresh_account" --arg reference "$fresh_reference" '
  [ .[] | select(.entry == "command") ] as $commands |
  ($commands | map(.events // [] | any(.type == "session_key_registered" and .account == $account)) | index(true)) as $registered |
  ($commands | map(.cmd.type == "access_custody_deposit" and .cmd.receipt.beneficiary.account == $account) | index(true)) as $deposited |
  $registered != null and $deposited != null and $registered < $deposited and
  ($commands | any(.cmd.type == "retry_deposit_screening" and .cmd.chain_ref == $reference) | not) and
  ($commands | any(.[]; .events // [] | any(.type == "deposit_pending" and .chain_ref == $reference)) | not)
' "$work"/log/[0-9]*.jsonl >/dev/null || fail "the wallet did not register before its deposit, or the deposit needed a retry"
if grep -Eq '127\.0\.0\.1|203\.0\.113\.99' "$work"/log/[0-9]*.jsonl; then fail "an IP address leaked into the public log"; fi
echo "PASS: signed, screened eligibility; setup before a first deposit; API access refusals; direct payer and contract-wallet holds survive restart"
