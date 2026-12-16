# Sourced by scripts/dev-watch.sh and scripts/dev-watch-load-test.sh: the bookkeeping of the watcher scenario's trading
# load. Each line of the file `$load_log` is one outcome: `<kind> <trader>`, or `refused <kind> <trader>: <why>`, for
# `$load_traders` traders numbered from 0.

# What every trader must keep doing: cancel a rested limit, fill a market order, and fill a limit through the book.
load_kinds=(cancelled market limit)

# Counts the outcomes labelled `$1`, a kind and a trader's index, so far: 0 before the file exists.
load_count() {
  [[ -f "$load_log" ]] || { echo 0; return; }
  grep -c "^$1\$" "$load_log" || true
}

# The outcomes so far, counted by kind and trader, refusals included.
load_summary() {
  [[ -f "$load_log" ]] || return 0
  cut -d' ' -f1-3 "$load_log" | tr -d ':' | sort | uniq -c | tr '\n' ' '
}

# The counts of each trader's cancels and fills so far, trader by trader and kind by kind.
load_counts() {
  local trader kind
  for ((trader = 0; trader < load_traders; trader++)); do
    for kind in "${load_kinds[@]}"; do printf '%s ' "$(load_count "$kind $trader")"; done
  done
}

# Whether every trader has cancelled an order and filled a market order and a limit since the counts `$1`, which must
# name every trader's every kind.
load_grew() {
  local before=($1) now=($(load_counts)) i
  ((${#now[@]} == load_traders * ${#load_kinds[@]} && ${#before[@]} == ${#now[@]})) || return 1
  for i in "${!now[@]}"; do [[ "${now[$i]}" -gt "${before[$i]}" ]] || return 1; done
}
