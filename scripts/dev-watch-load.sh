# This file is sourced by `scripts/dev-watch.sh` and `scripts/dev-watch-load-test.sh`. It holds the bookkeeping for
# the trading load of the watcher scenario.
#
# The file `$load_log` records one outcome on each line. A line is either `<kind> <trader>` or
# `refused <kind> <trader>: <why>`. The variable `$load_traders` is the number of traders, numbered from 0.

# Each trader must keep doing three things: cancel a resting limit order, fill a market order, and fill a limit order
# through the book.
load_kinds=(cancelled market limit)

# Prints the number of outcomes so far that have the label `$1`, which is a kind and a trader's index. It prints 0
# when the file does not exist yet.
load_count() {
  [[ -f "$load_log" ]] || { echo 0; return; }
  grep -c "^$1\$" "$load_log" || true
}

# Prints the outcomes so far, counted for each kind and trader. The count includes the rejections.
load_summary() {
  [[ -f "$load_log" ]] || return 0
  cut -d' ' -f1-3 "$load_log" | tr -d ':' | sort | uniq -c | tr '\n' ' '
}

# Prints the counts of each trader's cancels and fills so far, trader by trader and kind by kind.
load_counts() {
  local trader kind
  for ((trader = 0; trader < load_traders; trader++)); do
    for kind in "${load_kinds[@]}"; do printf '%s ' "$(load_count "$kind $trader")"; done
  done
}

# Returns success when every trader has cancelled an order, filled a market order and filled a limit order since the
# counts in `$1`. The counts in `$1` must contain a number for every kind of every trader.
load_grew() {
  local before=($1) now=($(load_counts)) i
  ((${#now[@]} == load_traders * ${#load_kinds[@]} && ${#before[@]} == ${#now[@]})) || return 1
  for i in "${!now[@]}"; do [[ "${now[$i]}" -gt "${before[$i]}" ]] || return 1; done
}
