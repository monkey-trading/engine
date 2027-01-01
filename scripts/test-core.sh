#!/usr/bin/env bash
# Runs one group of engine-core's tests, as CI's `test-core` matrix does: `scripts/test-core.sh <group>`. Each test
# binary belongs to exactly one group, by the area it tests, and a run refuses to start while any binary is in no
# group or in two, so a new binary needs its group named below. `scripts/test-core.sh check` runs that check alone,
# and `scripts/test-core.sh groups` lists the groups. Needs cargo and jq.
set -euo pipefail
# The patterns below are matched against names, never expanded against files.
set -f
root="$(cd "$(dirname "$0")/.." && pwd)"
groups="state replay trading custody"

# The shell patterns naming each group's test binaries.
patterns() {
  case "$1" in
    # The state tree, the command machinery and the latency benchmarks. This group also runs the library's unit and doc
    # tests and the examples. Two of its longer test binaries, `witness` and `guest`, run in `trading` and `custody`
    # to balance the groups' times.
    state)
      echo "root_* state_root invariants protocol micro_steps resumable_walks resumable_custody
        activation_steps guest_budget step_statement_vector read_classes batch_equivalence batch_max_input
        size_caps input_records input_counters carried_genesis mass_event_due *_benchmark launch_book* bench_rerun
        trace_horizon" ;;
    # The replay of every committed reference log to its roots and events. It has a group of its own because it takes
    # about as long as all the other state tests together, and each protocol version adds a log to it.
    replay)
      echo "reference_logs" ;;
    # Orders, pricing, spreads, margin and close-outs, positions and their levels, and the markets they trade in.
    trading)
      echo "batch_orders binaries binary_maths close_spread_* earned_leverage fill_* financing_aggregate futures*
        guaranteed_stops holding_fee* hot_indexes knock_out* levels listed_sources margin margin_discount market_cap
        multi_orders oco_orders option_knock_outs options portfolio_closeouts portfolio_grid portfolio_margin
        portfolio_new_risk pre_open pricing quote* resting* risk rounding sessions settlement* split_markout_legs
        tier_* toxicity* trailing_stops volume_tier* weekend_margin* witness" ;;
    # Accounts and their access, custody, staking and emissions, the operator and governance, benchmark rates and
    # corporate actions, and the house's loss, stress and solvency.
    custody)
      echo "access auth eip712* session_keys* request_limits screening_decisions sub_accounts custody_indexes deposit_*
        withdrawal_* exit
        staking* emissions* operator* rogue_operator election_order daily_turns short_turns parameter_votes *notice*
        benchmark* bounty_awards senior_notes rollover_bounds price_rule_bounds corporate_* house_loss* stress*
        solvency guest" ;;
    *) echo "unknown group '$1': one of $groups" >&2; exit 2 ;;
  esac
}

# engine-core's test binaries, as cargo builds them.
binaries() {
  cargo metadata --manifest-path "$root/Cargo.toml" --no-deps --format-version 1 --locked \
    | jq -r '.packages[] | select(.name == "engine-core") | .targets[] | select(.kind == ["test"]) | .name'
}

# The groups whose patterns name binary $1.
groups_of() {
  local group pattern
  for group in $groups; do
    for pattern in $(patterns "$group"); do
      # shellcheck disable=SC2053 # the pattern is matched, not compared as a string.
      if [[ "$1" == $pattern ]]; then echo "$group"; break; fi
    done
  done
}

# Fails unless every binary is in exactly one group and every group has a binary, leaving the binaries in `all`.
check() {
  local name found failed=0 group seen=" "
  all=$(binaries)
  [[ -n "$all" ]] || { echo "cargo lists no engine-core test binary" >&2; exit 1; }
  for name in $all; do
    found=$(groups_of "$name" | xargs)
    case $(wc -w <<<"$found" | tr -d ' ') in
      1) seen+="$found " ;;
      0) echo "engine-core test binary $name is in no group: name it in one of scripts/test-core.sh's" >&2; failed=1 ;;
      *) echo "engine-core test binary $name is in more than one group ($found): keep it in one" >&2; failed=1 ;;
    esac
  done
  for group in $groups; do
    [[ "$seen" == *" $group "* ]] || { echo "group $group names no engine-core test binary" >&2; failed=1; }
  done
  return "$failed"
}

run() {
  local group=$1 args=() name
  patterns "$group" > /dev/null
  check
  for name in $all; do
    if [[ "$(groups_of "$name")" == "$group" ]]; then args+=(--test "$name"); fi
  done
  if [[ "$group" == state ]]; then args+=(--lib --examples); fi
  cd "$root"
  cargo test -p engine-core --locked "${args[@]}"
  if [[ "$group" == state ]]; then cargo test -p engine-core --locked --doc; fi
}

case "${1:-}" in
  groups) echo "$groups" ;;
  check) check ;;
  "") echo "usage: scripts/test-core.sh <group>|check|groups" >&2; exit 2 ;;
  *) run "$1" ;;
esac
