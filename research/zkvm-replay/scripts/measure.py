"""Runs one proof under a memory cap, and appends to a results file one JSON line that records what the proof
cost.

    python -I scripts/measure.py <run name> <limit MiB> <out.jsonl> <command> [args ...]

The line holds the wall time, the CPU time of the process and its threads, the peak memory and the machine's
load. Any line that the command prints to standard output and that starts with `{`, such as the host
program's cycles and proof size, is merged into the record. The script also prints the record.

The CPU time is the `rusage` that `wait4` returns for the command, so it counts every thread of the prover.
The peak memory is the highest sum of `footprint.py`'s figure over the command and its descendants. That
figure is the resident set on Linux and the physical footprint on macOS. The sampler reads it each second.
The field `maxrss_mib` is the kernel's own peak for the one largest process.

The load is the one-minute load average at the start, and its highest value sampled while the proof ran. The
peak load includes the load of the proof's own threads.

The script stops the command, and records the run as such, when its memory passes the cap. It does the same
when its wall time passes the seconds in `MEASURE_TIMEOUT_S`, if that variable is set. The sampler needs
`pgrep` and `ps`, and the script checks for them before it starts the command. If the sampler fails while the
command runs, the script stops the command and records `sampler_failed`, because neither limit holds without
the sampler.

The script exits with 1 when it stopped the command or the sampler failed, and when `pgrep` or `ps` is
missing. Otherwise it exits with the command's own exit code. A command that a signal killed has a negative
`exit` in the record. The script does not prove anything itself. The command does.
"""

import json
import os
import shutil
import signal
import subprocess
import sys
import threading
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from footprint import footprint_kib  # noqa: E402


# The prefixes of the environment variables that a record stores. They set a prover's workers, buffers and
# trace sizes, except `MEASURE_TIMEOUT_S`, which is this script's own time limit. A variable whose name starts
# with none of them is not stored, so a key or a token in the environment never reaches a results file.
SETTINGS = ("MEASURE_TIMEOUT_S", "SP1_WORKER_", "RAYON_NUM_THREADS", "ELEMENT_THRESHOLD", "TRACE_CHUNK_SLOTS",
            "MINIMAL_TRACE_CHUNK_THRESHOLD", "GAS_TRACE_CHUNK_")


def descendants(pid):
    out = subprocess.run(["pgrep", "-P", str(pid)], capture_output=True, text=True).stdout.split()
    found = [int(p) for p in out]
    for child in list(found):
        found += descendants(child)
    return found


def missing_tools():
    """The programs the sampler runs that this host lacks."""
    return [tool for tool in ("pgrep", "ps") if shutil.which(tool) is None]


def main():
    run, limit_mib, out_path, command = sys.argv[1], int(sys.argv[2]), sys.argv[3], sys.argv[4:]
    if missing := missing_tools():
        sys.exit(f"measure.py needs {' and '.join(missing)} to enforce the memory cap and the time limit")
    load_start = os.getloadavg()[0]
    timeout_s = float(os.environ.get("MEASURE_TIMEOUT_S", "inf"))
    state = {"peak_kib": 0, "load_peak": load_start, "capped": False, "timed_out": False, "sampler_failed": None}
    done = threading.Event()
    began = time.monotonic()
    child = subprocess.Popen(command, stdout=subprocess.PIPE, text=True)

    def kill(pids):
        for p in pids:
            try:
                os.kill(p, signal.SIGKILL)
            except ProcessLookupError:
                pass

    def sample():
        pids = [child.pid]
        try:
            while not done.wait(1.0):
                pids = [child.pid] + descendants(child.pid)
                used = sum(footprint_kib(p) for p in pids)
                state["peak_kib"] = max(state["peak_kib"], used)
                state["load_peak"] = max(state["load_peak"], os.getloadavg()[0])
                state["timed_out"] = time.monotonic() - began > timeout_s
                if (used > limit_mib * 1024 or state["timed_out"]) and not state["capped"]:
                    state["capped"] = True
                    kill(pids)
        except Exception as error:  # noqa: BLE001
            # Neither limit holds without the sampler, so the script stops the command and records the failure.
            state["sampler_failed"] = f"{type(error).__name__}: {error}"
            kill(pids)

    watcher = threading.Thread(target=sample, daemon=True)
    watcher.start()
    stdout = child.stdout.read()
    _, status, usage = os.wait4(child.pid, 0)
    child.returncode = os.waitstatus_to_exitcode(status)
    wall = time.monotonic() - began
    done.set()
    watcher.join()
    record = {
        "run": run,
        # Each argument is recorded by its base name.
        "command": [os.path.basename(command[0])] + [os.path.basename(a) for a in command[1:]],
        "wall_s": round(wall, 1),
        "user_s": round(usage.ru_utime, 1),
        "sys_s": round(usage.ru_stime, 1),
        "peak_footprint_mib": state["peak_kib"] // 1024,
        "maxrss_mib": usage.ru_maxrss // 1024 if sys.platform != "darwin" else usage.ru_maxrss // (1024 * 1024),
        "limit_mib": limit_mib,
        "stopped_by_cap": state["capped"] and not state["timed_out"],
        "stopped_by_timeout": state["timed_out"],
        "sampler_failed": state["sampler_failed"],
        "exit": child.returncode,
        "load_average_at_start": round(load_start, 2),
        "load_average_peak": round(state["load_peak"], 2),
    }
    settings = {k: v for k, v in os.environ.items() if k.startswith(SETTINGS)}
    if settings:
        record["env"] = settings
    for line in stdout.splitlines():
        if line.startswith("{"):
            record.update(json.loads(line))
    with open(out_path, "a") as out:
        out.write(json.dumps(record) + "\n")
    print(json.dumps(record))
    sys.exit(child.returncode if not (state["capped"] or state["sampler_failed"]) else 1)


if __name__ == "__main__":
    main()
