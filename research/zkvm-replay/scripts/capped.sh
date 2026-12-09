#!/bin/sh
# Runs a command, polls the resident memory of it and its children each second, stops it once that
# passes <limit MiB>, and prints the peak on stderr as `peak_rss_mib=<n>`. A proof is run under it so a
# prover that outgrows the machine is stopped before it swaps the machine to a halt.
#   capped.sh <limit MiB> <command> [args ...]
limit_kib=$(( $1 * 1024 ))
shift
"$@" &
pid=$!
peak=0
while kill -0 "$pid" 2>/dev/null; do
  pids="$pid $(pgrep -P "$pid" | tr '\n' ' ')"
  rss=0
  for p in $pids; do
    r=$(ps -o rss= -p "$p" 2>/dev/null | tr -d ' ')
    [ -n "$r" ] && rss=$((rss + r))
  done
  [ "$rss" -gt "$peak" ] && peak=$rss
  if [ "$rss" -gt "$limit_kib" ]; then
    echo "capped: stopped at $((rss / 1024)) MiB, over $((limit_kib / 1024)) MiB" >&2
    pkill -P "$pid" 2>/dev/null
    kill "$pid" 2>/dev/null
  fi
  sleep 1
done
wait "$pid"
status=$?
echo "peak_rss_mib=$((peak / 1024))" >&2
exit $status
