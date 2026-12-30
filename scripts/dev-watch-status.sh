# shellcheck shell=bash
# The variables below that it does not assign are dev-watch.sh's.
# shellcheck disable=SC2154
# Sourced by scripts/dev-watch.sh, this script runs the leg that checks the watchers' signed status. Three watchers, A,
# B and C, each sign their status and serve it on an HTTPS listener of their own. The node lists them in `[[watchers]]`,
# with a fourth entry under an address that no watcher signs with.
#
# `status_keys` makes the three status keys with `engine watch --check` before the node starts. It then writes the list
# into the node's config. `status_leg` runs after leg 2, in these steps:
#   1. all three watchers are healthy, and the fourth entry is unverified;
#   2. C stops, and turns silent within two intervals of its last status;
#   3. B's chain providers stop, B turns behind within two intervals, and the node raises `watchers_below_two`;
#   4. B's providers come back, and the alert resolves.
#
# It needs these variables and helpers from dev-watch.sh: work, engine, rpc, api, metrics_port, fail, step,
# watch_config and proxy_pids.

status_ports=("${STATUS_A_PORT:-20468}" "${STATUS_B_PORT:-20469}" "${STATUS_C_PORT:-20470}")
status_metrics=("" "${STATUS_B_METRICS_PORT:-20471}" "${STATUS_C_METRICS_PORT:-20472}")
starved_ports=("${STARVED_A_PORT:-20473}" "${STARVED_B_PORT:-20474}" "${STARVED_C_PORT:-20475}")
status_pids=("" "" "")
starved_pids=()

# Makes a self-signed certificate for localhost in `$1`, valid past the listener's 14-day warning.
status_certificate() {
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 30 -subj /CN=localhost \
    -addext subjectAltName=DNS:localhost -keyout "$1/key.pem" -out "$1/cert.pem" >/dev/null 2>&1 \
    || fail "openssl made no certificate in $1"
}

# Appends watcher `$1` (0 to 2)'s `[listen]` section to its config `$2`.
status_listen() {
  local dir
  dir="$(dirname "$2")"
  cat >>"$2" <<LISTEN

[listen]
address = "127.0.0.1:${status_ports[$1]}"
certificate = "$dir/cert.pem"
key = "$dir/key.pem"
LISTEN
}

# Prints watcher `$1`'s config directory. A's is the scenario's own directory, which legs 1 to 4 use.
status_dir() { if [[ "$1" == 0 ]]; then echo "$work"; else echo "$work/status-$1"; fi; }

# Prints the pair that `engine watch --check` prints for config `$1`, as "address pq_key_id". The check makes the key
# if there is none.
status_pair() {
  local line
  line="$("$engine" watch --config "$1" --check --allow-mock 2>&1 | grep '^status key:' || true)"
  [[ "$line" =~ address\ (0x[0-9a-fA-F]{40}),\ pq_key_id\ (0x[0-9a-f]{64}) ]] || fail "no status key in --check: $line"
  echo "${BASH_REMATCH[1]} ${BASH_REMATCH[2]}"
}

# Writes each watcher's config with a placeholder key id for the operators, makes its status key, and lists the three
# watchers and the fourth entry in the node's config `$1`. B reads the chain through proxies of its own, which the leg
# stops.
status_keys() {
  local node_config="$1" i dir pairs=()
  for port in "${starved_ports[@]}"; do
    python3 "$root/scripts/dev-rpc-proxy.py" --port "$port" --target "$rpc" >"$work/proxy-$port.log" 2>&1 &
    starved_pids+=("$!")
  done
  for i in 0 1 2; do
    dir="$(status_dir "$i")"
    mkdir -p "$dir"
    status_certificate "$dir"
    status_config "$i" "0x0000000000000000000000000000000000000000000000000000000000000000"
    pairs+=("$(status_pair "$dir/watch.toml")")
  done
  local unlisted="0x00000000000000000000000000000000000000d4"
  {
    for i in 0 1 2; do
      read -r address id <<<"${pairs[$i]}"
      printf '\n[[watchers]]\nurl = "https://localhost:%s"\naddress = "%s"\npq_key_id = "%s"\n' \
        "${status_ports[$i]}" "$address" "$id"
      printf 'danger_accept_invalid_certs = true\n'
    done
    # A's listener, listed under an address that nobody signs with. The node reads A's status and finds it unverified.
    read -r _ id <<<"${pairs[1]}"
    printf '\n[[watchers]]\nurl = "https://127.0.0.1:%s"\naddress = "%s"\npq_key_id = "%s"\n' \
      "${status_ports[0]}" "$unlisted" "$id"
    printf 'danger_accept_invalid_certs = true\n'
  } >>"$node_config"
}

# Writes watcher `$1`'s config with `$2` as the operators' ML-DSA key id. A's config is the scenario's own. B's and C's
# have data directories and metrics ports of their own. B reads the chain through its own proxies.
status_config() {
  local dir
  dir="$(status_dir "$1")"
  case "$1" in
    0) watch_config "$dir" "$rpc_a_port" "$rpc_b_port" "$rpc_c_port" "$watch_metrics_port" "$2" ;;
    1) watch_config "$dir" "${starved_ports[0]}" "${starved_ports[1]}" "${starved_ports[2]}" "${status_metrics[1]}" "$2" ;;
    2) watch_config "$dir" "$rpc_a_port" "$rpc_b_port" "$rpc_c_port" "${status_metrics[2]}" "$2" ;;
  esac
  status_listen "$1" "$dir/watch.toml"
}

# Prints the node's view of the watchers, as `GET /v1/watchers` serves it.
watchers_view() { curl -skf --max-time 5 "$api/v1/watchers"; }
# Prints the state of watcher `$1` in the node's view, or the states of every watcher.
watcher_state() { watchers_view | jq -r ".watchers[$1].state // \"none\""; }
watcher_states() { watchers_view | jq -r '[.watchers[].state] | join(" ")'; }
# Prints the node's gauge of the watchers in state `$1`.
watchers_gauge() {
  curl -sf --max-time 5 "http://127.0.0.1:$metrics_port/metrics" | awk -v want="engine_watchers{state=\"$1\"}" '$1 == want { print $2 }'
}
# Counts the lines of the node's log after line `$1` that raise (`alert`) or resolve (`alert_resolved`)
# `watchers_below_two`.
below_two() { tail -n +"$(($1 + 1))" "$work/node.log" | grep -c "$2=\"watchers_below_two\"" || true; }
now_ms() { python3 -c 'import time; print(int(time.time() * 1000))'; }

# Waits up to `$1` seconds for the node's view to show `$2`, the four states in order, and prints the time it took.
wait_for_states() {
  local started
  started="$(now_ms)"
  for _ in $(seq 1 $(($1 * 2))); do
    [[ "$(watcher_states 2>/dev/null)" == "$2" ]] && { echo $(($(now_ms) - started)); return; }
    sleep 0.5
  done
  fail "the node's view of the watchers is \"$(watcher_states 2>/dev/null)\", not \"$2\", after ${1}s: $(watchers_view | jq -c '[.watchers[] | {state, reason, reasons}]')"
}

status_leg() {
  step "Leg 2c (status): three watchers sign their status; the node sorts them, pages below two healthy, and resolves"
  local i dir lines took signed seen
  # A is running since leg 2. B and C start now, with the operators' real key id, and catch their copies up.
  for i in 1 2; do
    dir="$(status_dir "$i")"
    status_config "$i" "$pq_key_id"
    "$engine" watch --config "$dir/watch.toml" --allow-mock >>"$dir/watch.log" 2>&1 &
    status_pids[i]=$!
  done
  status_pids[0]="$watch_pid"
  lines="$(wc -l <"$work/node.log" | tr -d ' ')"
  took="$(wait_for_states 300 "healthy healthy healthy unverified")"
  [[ "$(watchers_view | jq -r '.watchers[3].reason')" == *"another address"* ]] \
    || fail "the fourth entry is unverified for another reason: $(watchers_view | jq -c '.watchers[3]')"
  sleep 2
  [[ "$(watchers_gauge healthy)" == 3 && "$(watchers_gauge unverified)" == 1 ]] \
    || fail "the gauge counts $(watchers_gauge healthy) healthy and $(watchers_gauge unverified) unverified"
  [[ "$(below_two "$lines" alert_resolved)" -ge 1 ]] || fail "the node did not resolve watchers_below_two once three were healthy"
  echo "three healthy and one unverified after ${took} ms"

  # C stops. Its newest status turns silent two intervals after C signed it.
  signed="$(watchers_view | jq -r '.watchers[2].status.signed_at_ms')"
  kill -TERM "${status_pids[2]}" 2>/dev/null || true
  wait "${status_pids[2]}" 2>/dev/null || true
  status_pids[2]=""
  lines="$(wc -l <"$work/node.log" | tr -d ' ')"
  wait_for_states 90 "healthy healthy silent unverified" >/dev/null
  seen="$(now_ms)"
  [[ $((seen - signed)) -le 62000 ]] || fail "C turned silent $((seen - signed)) ms after its last status, more than two intervals"
  [[ "$(below_two "$lines" alert)" == 0 ]] || fail "the node paged watchers_below_two with two watchers healthy"
  echo "C silent $((seen - signed)) ms after its last status; two healthy, no page"

  # B's providers stop. B's next status has no majority of them, and the node pages.
  local stopped
  stopped="$(now_ms)"
  for pid in "${starved_pids[@]}"; do kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true; done
  starved_pids=()
  wait_for_states 90 "healthy behind silent unverified" >/dev/null
  seen="$(now_ms)"
  [[ $((seen - stopped)) -le 60000 ]] || fail "B turned behind $((seen - stopped)) ms after its providers stopped"
  [[ "$(watchers_view | jq -r '.watchers[1].reasons | join("; ")')" == *"no majority of its 3 chain providers"* ]] \
    || fail "B is behind for another reason: $(watchers_view | jq -c '.watchers[1]')"
  for _ in $(seq 1 10); do [[ "$(below_two "$lines" alert)" -ge 1 ]] && break; sleep 0.5; done
  [[ "$(below_two "$lines" alert)" == 1 ]] || fail "the node did not page watchers_below_two once with one watcher healthy"
  echo "B behind $((seen - stopped)) ms after its providers stopped; watchers_below_two paged"
  # The runbook's step 1 for watchers_below_two reads the states with this filter.
  echo "the runbook's filter of the node's view gives:"
  watchers_view | jq '.watchers[] | {url, state, reason, reasons}'

  # B's providers come back, and two watchers are healthy again.
  lines="$(wc -l <"$work/node.log" | tr -d ' ')"
  for port in "${starved_ports[@]}"; do
    python3 "$root/scripts/dev-rpc-proxy.py" --port "$port" --target "$rpc" >>"$work/proxy-$port.log" 2>&1 &
    starved_pids+=("$!")
  done
  wait_for_states 90 "healthy healthy silent unverified" >/dev/null
  for _ in $(seq 1 10); do [[ "$(below_two "$lines" alert_resolved)" -ge 1 ]] && break; sleep 0.5; done
  [[ "$(below_two "$lines" alert_resolved)" == 1 ]] || fail "the node did not resolve watchers_below_two"
  kill -TERM "${status_pids[1]}" 2>/dev/null || true
  wait "${status_pids[1]}" 2>/dev/null || true
  status_pids[1]=""
  echo "PASS: leg 2c (status): the node's view and watchers_below_two followed each change within two intervals"
}

# Stops B, C and B's proxies, for the scenario's cleanup. It returns success whatever it finds, so that the cleanup
# that calls it under `set -e` goes on to stop the rest.
status_cleanup() {
  local pid
  for pid in "${status_pids[1]:-}" "${status_pids[2]:-}" ${starved_pids[@]+"${starved_pids[@]}"}; do
    if [[ -n "$pid" ]]; then
      kill "$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
    fi
  done
  return 0
}
