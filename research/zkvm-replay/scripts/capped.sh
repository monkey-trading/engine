#!/bin/sh
# Runs a command under a memory cap, so that a prover that outgrows the machine is stopped before it swaps the
# machine to a halt.
#   capped.sh <limit MiB> <command> [args ...]
# Each second, the script sums the memory of the command, its children and its grandchildren, as
# `footprint.py` measures it. On macOS that is the physical footprint, which includes compressed pages.
# When the sum passes <limit MiB>, the script prints the memory of each process to stderr and sends each of
# them SIGTERM. When the command ends, the script prints the highest sum, in MiB, to stderr as `peak_footprint_mib=<n>`
# and exits with the command's exit status.
# The script does not count processes deeper than grandchildren. `measure.py` counts every descendant.
limit_kib=$(( $1 * 1024 ))
shift
"$@" &
pid=$!
peak=0
while kill -0 "$pid" 2>/dev/null; do
  # The processes to sum are the command, its children and its grandchildren, found by their parent PIDs.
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
