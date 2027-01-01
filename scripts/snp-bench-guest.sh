#!/usr/bin/env bash
# This script builds and runs the benchmark guest (`ops/runbooks/sev-snp-host.md`, "Measure inside the guest"). The
# guest runs the engine's benchmark and load tests as static x86_64 binaries. The script builds them with the release
# profile, with the musl libc and allocator of the image's own engine. The guest is an SEV-SNP guest that boots the
# image's firmware and kernel. The script also runs the same binaries on the host, outside the guest.
#
#   build <out-dir> <bench-list>  Builds the binaries that the list names into `<out-dir>/initramfs/bench/`. Then writes
#                                 `<out-dir>/bench-initramfs.cpio.gz`, which holds busybox, the binaries and an init
#                                 that runs the list and powers off. Also writes `<out-dir>/disk/`, which holds HEAD's
#                                 tree and the list. The tests read the tree at the path that they were built at. The
#                                 guest's data disk is made from `disk/`.
#   host <out-dir> <cpus>         Runs the list on this host, pinned to the CPUs in taskset's list <cpus>. Writes
#                                 `<out-dir>/host-results/<name>.txt` for each benchmark.
#
# A bench list has one benchmark on each line. The line holds the benchmark's name, and then a command that runs a
# binary under `/bench/` with its arguments. Environment assignments may come before the binary. A binary is named after
# its test target. `engine_node` is `engine-node`'s library tests. `engine_core` is `engine-core`'s library tests. Any
# other name is the `engine-core` integration test of that name, such as `hot_path_benchmark`. The script skips blank
# lines and lines that start with `#`.
#
# The script needs a checkout with no uncommitted changes. It also needs cargo with the `x86_64-unknown-linux-musl`
# target, `musl-gcc` (Debian's `musl-tools`), a static busybox, jq, git, tar, GNU cpio and gzip. The variable `BUSYBOX`
# names the busybox, and is `/bin/busybox` from `busybox-static` by default. The `host` command also needs taskset.
#
# Usage: scripts/snp-bench-guest.sh build <out-dir> <bench-list>
#        scripts/snp-bench-guest.sh host <out-dir> <cpus>

set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"

usage() {
  echo "usage: $0 build <out-dir> <bench-list> | host <out-dir> <cpus>" >&2
  exit 2
}
die() {
  echo "$*" >&2
  exit 1
}
# Exits unless the checkout has no changes and no untracked files. The binaries and the guest's tree are HEAD's, so a
# change would not be in them.
clean_tree() {
  [[ -z "$(git -C "$root" status --porcelain)" ]] || die "commit or stash your changes first: the guest's disk holds HEAD's tree"
}
# Prints the benchmarks of bench list $1 as `<name> <command>` lines, without blank lines and comment lines.
benchmarks() { awk '!/^[[:space:]]*(#|$)/' "$1"; }

# Builds the test binaries for the cargo package and target options in `$@`, and copies each into `$bench` under its
# target's name.
build_tests() {
  CC_x86_64_unknown_linux_musl=musl-gcc cargo test --locked --release --no-run --target x86_64-unknown-linux-musl \
    --manifest-path "$root/Cargo.toml" --message-format=json "$@" |
    jq -r 'select(.reason == "compiler-artifact" and .profile.test and .executable != null) | "\(.target.name) \(.executable)"' |
    while read -r name executable; do
      cp "$executable" "$bench/$name"
    done
}

build() {
  local out="$1" list="$2" busybox="${BUSYBOX:-/bin/busybox}" target core_args=() node=
  clean_tree
  # The `ldd` command exits with an error on a static binary, and its message says that the binary is static. The
  # check looks for that message.
  { ldd "$busybox" 2>&1 || true; } | grep -qE 'not a dynamic executable|statically linked' || die "$busybox is not a static binary"
  mkdir -p "$out"
  out="$(cd "$out" && pwd)"
  rm -rf "$out/initramfs" "$out/disk"
  mkdir -p "$out/initramfs/bin" "$out/initramfs/usr/local/bin" "$out/initramfs/bench" "$out/initramfs/data" \
    "$out/initramfs/dev" "$out/initramfs/proc" "$out/initramfs/sys" "$out/disk/src"
  bench="$out/initramfs/bench"

  for target in $(benchmarks "$list" | grep -oE '/bench/[A-Za-z0-9_]+' | sed 's|^/bench/||' | sort -u); do
    case $target in
      engine_node) node=1 ;;
      engine_core) core_args+=(--lib) ;;
      *) core_args+=(--test "$target") ;;
    esac
  done
  if [[ -n "$node" ]]; then build_tests -p engine-node --lib; fi
  if [[ ${#core_args[@]} -gt 0 ]]; then build_tests -p engine-core "${core_args[@]}"; fi
  for target in $(benchmarks "$list" | grep -oE '/bench/[A-Za-z0-9_]+' | sed 's|^/bench/||' | sort -u); do
    [[ -x "$bench/$target" ]] || die "cargo built no test binary named $target"
  done

  cp "$busybox" "$out/initramfs/bin/busybox"
  # The benchmarks read their own resident memory and CPU time with `ps -o rss=,time= -p <pid>`. Busybox's `ps` does not
  # accept those options. The `ps` below answers `-o` and `-p` from `/proc`. It runs busybox's `ps` for any other
  # argument, and with no arguments when `-o` or `-p` is missing. It exits with an error for a field other than `rss`
  # or `time`, and when `/proc/<pid>/stat` cannot be read.
  cat > "$out/initramfs/usr/local/bin/ps" << 'PS'
#!/bin/busybox sh
fields= pid=
while [ $# -gt 0 ]; do
  case $1 in
    -o) fields=$2; shift 2 ;;
    -p) pid=$2; shift 2 ;;
    *) exec busybox ps "$@" ;;
  esac
done
{ [ -n "$fields" ] && [ -n "$pid" ]; } || exec busybox ps
[ -r "/proc/$pid/stat" ] || exit 1
out=
for field in $(echo "$fields" | tr , ' '); do
  case ${field%=} in
    # Resident memory in KiB.
    rss) out="$out $(awk '/^VmRSS:/ { print $2 }' "/proc/$pid/status")" ;;
    # The process's user and system CPU time, every thread's, in clock ticks of 1/100 s, as mm:ss.ss, read after
    # the command name, which may hold spaces.
    time) out="$out $(sed 's/^.*) //' "/proc/$pid/stat" | awk '{ s = ($12 + $13) / 100; m = int(s / 60); printf "%d:%05.2f", m, s - m * 60 }')" ;;
    *) exit 1 ;;
  esac
done
echo $out
PS
  chmod 0755 "$out/initramfs/usr/local/bin/ps"
  cat > "$out/initramfs/init" << 'INIT'
#!/bin/busybox sh
# PID 1 of the benchmark guest: runs each benchmark of /data/bench.list from the source tree's build
# path, its output to the console and to /data/results/<name>.txt, then powers the guest off. The data
# disk is /data, and a second disk, when attached, /log.
/bin/busybox --install -s /bin
export PATH=/usr/local/bin:/bin
mount -t devtmpfs devtmpfs /dev
mount -t proc proc /proc
mount -t sysfs sysfs /sys
mount -t ext4 /dev/vda /data
# A second disk, when the launch attaches one, is the log's own drive: a soak names it with SOAK_LOG_DIR=/log/...
if [ -b /dev/vdb ]; then
  mkdir -p /log
  mount -t ext4 /dev/vdb /log
fi
ip link set lo up 2> /dev/null || true
src=$(cat /data/src-path)
mkdir -p "${src%/*}" /data/results /data/tmp
ln -s /data/src "$src"
export TMPDIR=/data/tmp HOME=/data
ulimit -n 65536
cd "$src"
{
  echo "clocksource: $(cat /sys/devices/system/clocksource/clocksource0/current_clocksource)"
  echo "vcpus: $(nproc)"
  grep MemTotal /proc/meminfo
  dmesg | grep -E 'SEV: Status|Memory Encryption Features active'
  df -h /data /log 2> /dev/null
} | tee /data/results/guest.txt
: > /data/results/status.txt
awk '!/^[[:space:]]*(#|$)/' /data/bench.list > /data/tmp/bench.list
while read -r name command; do
  echo "=== $name: $command"
  start=$(date +%s)
  { sh -c "$command" < /dev/null; echo $? > /data/tmp/status; } 2>&1 | tee "/data/results/$name.txt"
  echo "$name exited $(cat /data/tmp/status) after $(($(date +%s) - start)) s" | tee -a /data/results/status.txt
done < /data/tmp/bench.list
sync
poweroff -f
INIT
  chmod 0755 "$out/initramfs/init"
  (cd "$out/initramfs" && find . -print0 | LC_ALL=C sort -z | cpio --quiet --null -o -H newc --owner=0:0) |
    gzip -1 > "$out/bench-initramfs.cpio.gz"

  git -C "$root" archive --format=tar HEAD | tar -x -C "$out/disk/src"
  echo "$root" > "$out/disk/src-path"
  cp "$list" "$out/disk/bench.list"
  echo "built $out/bench-initramfs.cpio.gz and the data disk's files in $out/disk" >&2
}

host() {
  local out="$1" cpus="$2" results name command start status
  clean_tree
  out="$(cd "$out" && pwd)"
  results="$out/host-results"
  mkdir -p "$results" "$out/host-tmp"
  : > "$results/status.txt"
  cd "$(cat "$out/disk/src-path")"
  benchmarks "$out/disk/bench.list" > "$out/host-tmp/bench.list"
  while read -r name command; do
    command=${command//\/bench\//$out/initramfs/bench/}
    echo "=== $name: $command"
    start=$(date +%s)
    status=0
    TMPDIR="$out/host-tmp" taskset -c "$cpus" sh -c "$command" < /dev/null 2>&1 | tee "$results/$name.txt" || status=$?
    echo "$name exited $status after $(($(date +%s) - start)) s" | tee -a "$results/status.txt"
  done < "$out/host-tmp/bench.list"
}

case "${1:-}" in
  build) [[ $# -eq 3 ]] || usage; build "$2" "$3" ;;
  host) [[ $# -eq 3 ]] || usage; host "$2" "$3" ;;
  *) usage ;;
esac
