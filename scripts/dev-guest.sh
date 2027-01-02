#!/usr/bin/env bash
# Runs the replay dispute guest's dev scenario, on a dev node on deterministic time with isolated temporary state.
#
# The scenario has five steps:
#   1. It builds the guest for SP1's target with `scripts/build-guest.sh`, and builds the guest's host in `guest/host`.
#      It prints the guest's program hash.
#   2. A dev node trades BTC. The node's keys are sealed for a release under the mock TEE, and every checkpoint in its
#      log binds that release.
#   3. `engine guest-inputs` writes the guest's input for the first micro-step of each kind in the log. It writes each
#      input beside the statement that was computed natively. The guest runs on each input in SP1's executor and
#      must reach that statement. The scenario also checks three rejections, all of which happen before any prover
#      starts and need no proof:
#      - `verify` rejects the program of another release.
#      - `prove` rejects the program of another release.
#      - `prove` rejects an input that specifies another release.
#   4. The guest proves the three micro-steps that the dev node names, under the program hash and the release that the
#      checkpoint binds. The steps are an order's dispatch, a price's dispatch and the unit that halts the order. The
#      statement file that `prove` writes beside each proof must equal the native statement. Each proof is then
#      verified natively under the program hash and the release.
#   5. `verify` rejects a proof that is checked against another release's program or against another release.
#
# `GUEST_PROOF_DIR` names a directory that keeps the proofs. Each proof is named `<seq>-<unit>-<kind>.proof` and sits
# beside its input and statement, with the ELF and its program hash. With `GUEST_PROVE=0`, the scenario runs the guest
# on every input but proves none, so it skips steps 4 and 5. A compressed proof needs more memory than a small machine
# or a CI runner holds. SP1's prover reads its worker settings from the environment, in variables that start with
# `SP1_WORKER_`. The defaults in step 4 give one worker of each kind and small buffers.
#
# The script prints `PASS: the guest proved and verified three micro-steps of a dev node's log under its release's
# program`. With `GUEST_PROVE=0`, it prints `PASS: the guest ran every kind of micro-step of a dev node's log to its
# native statement`.
#
# On a GitHub runner, the scenario runs in a systemd scope that may hold all of the runner's memory except 3 GiB. A
# scenario that needs more memory is slowed by swap, or loses the process that needs the memory. The runner then keeps
# the memory that it needs to report the step. Without the scope, a scenario that uses all of the runner's memory can
# cut the runner off from GitHub, and the step's log is lost. A runner that cannot create the scope runs the scenario
# without a memory limit, and the step warns.
#
# Every 30 seconds, the scenario prints the machine's available memory, the swap in use and the free disk space. Inside
# the scope, it also prints the memory that the scenario holds. It splits that memory into its processes' own memory
# and the page cache of the files that they read and write. The kernel reclaims that cache before it kills a process.
# When a scenario in a scope exits, it prints the most memory that the scope held and the most that its processes' own
# memory held. It also prints the most swap that the scope used, and how often the scope reached its limit or lost a
# process. On a machine without `/proc/meminfo`, such as macOS, the 30-second line has only the free disk space.
#
# `GUEST_NODE_TESTS` and `GUEST_NODE_ENGINE` name engine-node's library test binary and the `engine` binary. Both must
# be built beforehand, and the scenario then runs them instead of building them. CI builds them in a job of its own.
#
# Needs Cargo, curl and rustup with the image's pinned toolchain (`scripts/build-guest.sh`).
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
if [[ "${GITHUB_ACTIONS:-}" == true && -z "${GUEST_SCOPE_MIB:-}" && -r /proc/meminfo ]]; then
  limit_mib=$(($(awk '/^MemTotal:/ { print $2 }' /proc/meminfo) / 1024 - 3072))
  scope=(sudo -n --preserve-env systemd-run --scope --quiet --uid="$(id -u)" --gid="$(id -g)")
  scope+=(-p "MemoryMax=${limit_mib}M")
  # The script tries each scope setting in turn, and runs `true` under it as a probe. With `OOMPolicy=continue`, a
  # process that the kernel kills leaves the script running, so the script can report the kill. A systemd that does not
  # support that setting for a scope gets the scope without it.
  for tried in "-p OOMPolicy=continue" ""; do
    # shellcheck disable=SC2086 # `$tried` splits into `-p` and its setting, or is empty.
    if probe=$("${scope[@]}" $tried true 2>&1); then
      # shellcheck disable=SC2086
      exec "${scope[@]}" $tried env PATH="$PATH" HOME="$HOME" GUEST_SCOPE_MIB="$limit_mib" \
        "$PWD/scripts/dev-guest.sh" "$@"
    fi
  done
  # A GitHub workflow command, written through printf so that the test-name pattern of `scripts/ci-areas-test.py`
  # does not read it as a module path.
  printf '::%s::%s\n' warning "the guest dev scenario runs without a memory limit, as no systemd scope started: $probe"
fi
root="$(pwd)"
work="$(mktemp -d)"
prove="${GUEST_PROVE:-1}"

# The functions `resources` and `report` read the scenario's memory from its scope's control group, `group`. Outside a
# scope, or on a kernel without cgroup v2, they leave that memory out.
group="/sys/fs/cgroup$(sed -n 's/^0:://p' /proc/self/cgroup 2> /dev/null || true)"
scoped() { [[ -n "${GUEST_SCOPE_MIB:-}" && -r "$group/memory.stat" ]]; }
mib() { echo "$(($1 / 1048576)) MiB"; }
# The scenario's processes' own memory, in bytes. The reporter keeps the most it has seen in `$work/anon.peak`.
anon() { awk '$1 == "anon" { print $2 }' "$group/memory.stat"; }
resources() {
  local line=""
  if scoped; then
    local held own
    held=$(mib "$(cat "$group/memory.current")")
    own=$(anon)
    if [[ ! -s "$work/anon.peak" || $own -gt $(cat "$work/anon.peak") ]]; then echo "$own" > "$work/anon.peak"; fi
    line="held $held of ${GUEST_SCOPE_MIB} MiB, $(mib "$own") of it its processes' own, "
  fi
  if [[ -r /proc/meminfo ]]; then
    line+=$(awk '/^MemAvailable:/ { a = $2 } /^SwapTotal:/ { t = $2 } /^SwapFree:/ { f = $2 }
      END { printf "machine: %d MiB available, %d MiB of swap used, ", a / 1024, (t - f) / 1024 }' /proc/meminfo)
  fi
  echo "${line}$(df -Pm "$root" | awk 'NR == 2 { print $4 " MiB of disk free" }')"
}
# Prints the most memory that the scope held, including page cache, and the most that its processes' own memory reached
# as the reporter saw it. It also prints the most swap that the scope used, how often the scope reached its limit, and
# how many of its processes the kernel killed.
report() {
  scoped || return 0
  resources > /dev/null
  local events
  local events peak swap
  events=$(awk '$1 == "max" { m = $2 } $1 == "oom_kill" { k = $2 }
    END { printf "reached its limit %d times, lost %d processes", m, k }' "$group/memory.events")
  peak=$(mib "$(cat "$group/memory.peak")")
  swap=$(mib "$(cat "$group/memory.swap.peak" 2> /dev/null || echo 0)")
  echo "    the scenario's peak memory: $peak of the ${GUEST_SCOPE_MIB} MiB it may hold," \
    "$(mib "$(cat "$work/anon.peak")") of it its processes' own at most; $swap of swap at most; $events"
}
# The reporter ends its current sleep when it receives the TERM signal, so no sleep outlives the script.
(
  trap 'kill "$nap" 2> /dev/null; exit 0' TERM
  while true; do
    sleep 30 &
    nap=$!
    wait "$nap"
    echo "    resources: $(resources)"
  done
) &
watcher=$!
trap 'kill "$watcher" 2> /dev/null || true; report || true; rm -rf "$work"' EXIT

echo "==> 1. the guest, its host and its program hash"
./scripts/build-guest.sh "$work/guest"
host_target="${GUEST_HOST_TARGET_DIR:-$root/target/guest-host}"
./scripts/build-guest-host.sh "$host_target"
host="$host_target/release/engine-guest"
elf="$work/guest/engine-guest"
program="$("$host" program "$elf")"
echo "    the guest's program hash: $program"

# The scenario runs the node's library test binary and the `engine` binary. Compiling engine-node's tests takes about
# 17 GiB at its peak, while rustc checks the crate. In CI, another job therefore builds both binaries on a runner of its
# own, and the scenario runs what that job built. `GUEST_NODE_TESTS` names the library's test binary, and
# `GUEST_NODE_ENGINE` names the `engine` binary. Without them, the scenario builds both with Cargo.
node_test() {
  if [[ -n "${GUEST_NODE_TESTS:-}" ]]; then
    # Cargo runs a crate's tests from the crate's directory, so the prebuilt binary runs from there too.
    (cd "$root/crates/node" && CARGO_MANIFEST_DIR="$root/crates/node" "$GUEST_NODE_TESTS" "$@")
  else
    (cd "$root" && cargo test -p engine-node --lib --locked "$@")
  fi
}
engine() {
  if [[ -n "${GUEST_NODE_ENGINE:-}" ]]; then "$GUEST_NODE_ENGINE" "$@"; else cargo run -p engine-node --locked -- "$@"; fi
}
for name in GUEST_NODE_TESTS GUEST_NODE_ENGINE; do
  binary="${!name:-}"
  [[ -z "$binary" ]] && continue
  [[ -x "$binary" ]] || { echo "the prebuilt node binary $binary is not executable" >&2; exit 1; }
  # An absolute path, since the tests run from the crate's directory.
  printf -v "$name" '%s/%s' "$(cd "$(dirname "$binary")" && pwd)" "$(basename "$binary")"
done

echo "==> 2. a dev node's log, its checkpoints binding its release"
test=api::access_tests::guest_scenario::dev_scenario_a_dev_nodes_log_whose_checkpoints_bind_its_release
# The test's output goes to the log as it is written, so a step that stops part way shows where.
GUEST_SCENARIO_DIR="$work/node" node_test "$test" -- --exact --nocapture 2>&1 | tee "$work/node.out"
# The test must report that it ran, because a renamed or moved test would otherwise pass by running nothing.
if ! grep -q '^test result: ok. 1 passed' "$work/node.out"; then
  echo "the dev node's scenario test did not run" >&2
  exit 1
fi
echo "    resources: $(resources)"
release="$(cat "$work/node/release")"

echo "==> 3. each kind's input, run in SP1's executor to its native statement"
engine guest-inputs --log "$work/node/log" --each-kind --out "$work/inputs"
"$host" execute "$elf" "$work"/inputs/*.input
echo "    resources: $(resources)"
# The host checks the program before it reads any proof, so this call needs no proof file.
other_program="0x$(printf '%064x' 1)"
if "$host" verify "$elf" "$work/no.proof" --program "$other_program" 2> "$work/refused"; then
  echo "the guest verified under another release's program" >&2; exit 1
fi
grep -q "not $other_program, the one the release records" "$work/refused" || { cat "$work/refused"; exit 1; }
# `prove` checks the program and the input's release before any prover starts, so these rejections need no proof
# either.
kinds=("$work"/inputs/*.input)
if "$host" prove "$elf" "${kinds[0]}" "$work/no.proof" --program "$other_program" 2> "$work/refused"; then
  echo "the guest proved under another release's program" >&2; exit 1
fi
grep -q "not $other_program, the one the release records" "$work/refused" || { cat "$work/refused"; exit 1; }
other_release="0x$(printf '%064x' 2)"
if "$host" prove "$elf" "${kinds[0]}" "$work/no.proof" --program "$program" --release "$other_release" \
  2> "$work/refused"; then
  echo "the guest proved an input of another release" >&2; exit 1
fi
grep -q "the checkpoint binds $other_release" "$work/refused" || { cat "$work/refused"; exit 1; }

if [[ "$prove" == 0 ]]; then
  echo "PASS: the guest ran every kind of micro-step of a dev node's log to its native statement"
  exit 0
fi

echo "==> 4. three micro-steps proved on the CPU and verified under the release's program"
: "${SP1_WORKER_NUM_CORE_WORKERS:=1}" "${SP1_WORKER_CORE_BUFFER_SIZE:=1}" "${SP1_WORKER_NUM_SPLICING_WORKERS:=1}"
: "${SP1_WORKER_SPLICING_BUFFER_SIZE:=1}" "${SP1_WORKER_NUM_RECURSION_PROVER_WORKERS:=1}"
: "${SP1_WORKER_RECURSION_PROVER_BUFFER_SIZE:=1}"
export SP1_WORKER_NUM_CORE_WORKERS SP1_WORKER_CORE_BUFFER_SIZE SP1_WORKER_NUM_SPLICING_WORKERS \
  SP1_WORKER_SPLICING_BUFFER_SIZE SP1_WORKER_NUM_RECURSION_PROVER_WORKERS SP1_WORKER_RECURSION_PROVER_BUFFER_SIZE
steps=()
while read -r step; do steps+=(--at "$step"); done < "$work/node/steps"
[[ ${#steps[@]} == 6 ]] || { echo "the dev node named ${#steps[@]} arguments, not three steps" >&2; exit 1; }
engine guest-inputs --log "$work/node/log" "${steps[@]}" --out "$work/named"
inputs=("$work"/named/*.input)
[[ ${#inputs[@]} == 3 ]] || { echo "guest-inputs wrote ${#inputs[@]} inputs for three steps" >&2; exit 1; }
proved=()
for input in "${inputs[@]}"; do
  proof="${input%.input}.proof"
  "$host" prove "$elf" "$input" "$proof" --program "$program" --release "$release"
  cmp "$proof.statement" "$input.statement" || { echo "the proof of $input states other than its native statement" >&2; exit 1; }
  "$host" verify "$elf" "$proof" --program "$program" --release "$release" --statement "$input.statement"
  proved+=("$proof")
done
if [[ -n "${GUEST_PROOF_DIR:-}" ]]; then
  # Keeps the proofs, each beside its input and statement, with the guest and its program hash, for a verifier's tests.
  mkdir -p "$GUEST_PROOF_DIR"
  cp "$work"/named/* "$elf" "$GUEST_PROOF_DIR"/
  echo "$program" > "$GUEST_PROOF_DIR/engine-guest.program"
  echo "    the proofs are in $GUEST_PROOF_DIR"
fi

echo "==> 5. a proof against another release's program, or another release, is refused"
if "$host" verify "$elf" "${proved[0]}" --program "$other_program" 2> "$work/refused"; then
  echo "a proof verified under another release's program" >&2; exit 1
fi
grep -q "not $other_program, the one the release records" "$work/refused" || { cat "$work/refused"; exit 1; }
if "$host" verify "$elf" "${proved[0]}" --program "$program" --release "$other_release" 2> "$work/refused"; then
  echo "a proof verified for a checkpoint of another release" >&2; exit 1
fi
grep -q "the checkpoint binds $other_release" "$work/refused" || { cat "$work/refused"; exit 1; }
echo "PASS: the guest proved and verified three micro-steps of a dev node's log under its release's program"
