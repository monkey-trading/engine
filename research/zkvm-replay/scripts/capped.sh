#!/bin/sh
# Runs a command, polls the memory of it and its children each second (`footprint.py`: on macOS the
# physical footprint, compressed pages included), stops it once that passes <limit MiB>, and prints the
# peak on stderr as `peak_footprint_mib=<n>`. A proof is run under it so a prover that outgrows the
# machine is stopped before it swaps the machine to a halt.
#   capped.sh <limit MiB> <command> [args ...]
limit_kib=$(( $1 * 1024 ))
shift
"$@" &
pid=$!
peak=0
while kill -0 "$pid" 2>/dev/null; do
  # The command and its children and grandchildren, by PID.
  children="$(pgrep -P "$pid" | tr '\n' ' ')"
  grandchildren="$(for c in $children; do pgrep -P "$c"; done | tr '\n' ' ')"
  pids="$pid $children $grandchildren"
  used=$(python3 -I "$(dirname "$0")/footprint.py" $pids)
  [ "$used" -gt "$peak" ] && peak=$used
  if [ "$used" -gt "$limit_kib" ]; then
    echo "capped: stopped at $((used / 1024)) MiB, over $((limit_kib / 1024)) MiB" >&2
    for p in $pids; do echo "capped: $(ps -o comm= -p "$p") $(python3 -I "$(dirname "$0")/footprint.py" "$p") KiB" >&2; done
    kill $pids 2>/dev/null
  fi
  sleep 1
done
wait "$pid"
status=$?
echo "peak_footprint_mib=$((peak / 1024))" >&2
exit $status
