"""Prints the README's proving tables from the proofs a results directory holds: each proof's cost, the rate
it gives and the estimate for every command measured at 100,000 accounts.

    python -I analysis/proving.py results [proofs file, default proofs-snp-host.jsonl]

Each line of the proofs file is one run of `scripts/measure.py`. A run that finished has `exit` 0. The
cycles of an SP1 proof come from the step's execution (`exec-a100k.jsonl`, the `sp1-keccak` line of the
witness); a RISC Zero proof reports its own, `user_cycles` and `total_cycles`, which includes the padding of
each segment to a power of two. The CPU time is the user and system time of every thread of the prover.

Where a zkVM proved at two or more distinct cycle counts, its CPU time is taken as a line in the cycles
through the smallest and the largest count (fixed + per_cycle x cycles; runs at one count are averaged), and
each command's CPU time is the line's value at its cycles, whether or not they lie between the two. The line
is an estimate: the README says so wherever it uses it, and outside the two points it is an extrapolation.
"""

import json
import os
import sys

CORES_ESTIMATED = 64  # the cloud instance of the README's estimates
BUDGET_S = 6 * 3600  # the dispute's proof budget
# What one more account walked, or one binary payout, adds to a step, in each zkVM's user cycles
# (README, "Commands whose work grows with state").
WALKS = {
    "an account walked": {"sp1-keccak": 0.9e6, "risc0": 4.5e6},
    "a binary payout": {"sp1-keccak": 0.10e6, "risc0": 0.40e6},
}


def load(path):
    return [json.loads(line) for line in open(path)]


def step_cycles(results):
    """Each command's cycles in each zkVM: {(command, zkvm): (cycles, padded cycles)}."""
    out = {}
    for run in load(os.path.join(results, "exec-a100k.jsonl")):
        if run.get("failed"):
            continue
        command = run["witness"].split("/")[1].removesuffix(".pruned.bin")
        out[(command, run["zkvm"])] = (run["cycles"], run.get("padded_cycles", run["cycles"]))
    return out


def command_of(witness):
    return os.path.basename(witness).removesuffix(".pruned.bin")


def finished(run):
    """Whether the proof ran to the end: it exited 0, neither the cap nor the time limit stopped it and the
    watchdog sampled it throughout."""
    stopped = run.get("stopped_by_cap") or run.get("stopped_by_timeout") or run.get("sampler_failed")
    return run.get("exit") == 0 and not stopped


def average(by_cycles):
    """The points of finished runs: (cycles, CPU seconds, wall seconds), one per distinct cycle count, the mean
    of the runs at it, smallest first. `by_cycles` maps cycles to the (CPU, wall) seconds of each run."""
    return sorted((n, sum(c for c, _ in rs) / len(rs), sum(w for _, w in rs) / len(rs)) for n, rs in by_cycles.items())


def fit(points):
    """The line CPU seconds = fixed + per x cycles through the smallest and the largest point, and the mean
    hardware threads busy; None unless there are two distinct cycle counts."""
    if len(points) < 2:
        return None
    (n1, c1, w1), (n2, c2, w2) = points[0], points[-1]
    per = (c2 - c1) / (n2 - n1)
    return {"fixed": c1 - per * n1, "per": per, "busy": (c1 + c2) / (w1 + w2), "low": n1, "high": n2}


def cycles_of(run, cycles):
    """A run's (cycles, padded cycles), or None when they are unknown: an SP1 proof takes its step's from the
    100,000-account executions, a RISC Zero proof reports its own, and an SP1 proof of any other book, or of a
    program with no execution here, has none."""
    if run["run"].startswith("risc0"):
        return (run["user_cycles"], run["total_cycles"]) if "user_cycles" in run else None
    witness = run.get("witness")
    if witness is None:  # stopped before the host printed: the run's name says the step
        witness = "a100k/order_open.pruned.bin" if "a100k" in run["run"] and "-order-" in run["run"] else None
    if witness is None or witness.split("/")[0] != "a100k":
        return None
    return cycles.get((command_of(witness), "sp1-keccak"))


def main():
    results = sys.argv[1]
    runs = load(os.path.join(results, sys.argv[2] if len(sys.argv) > 2 else "proofs-snp-host.jsonl"))
    cycles = step_cycles(results)
    print("| Run | Cycles | Padded cycles | Wall time | CPU time | Hardware threads busy | Peak memory | Load at start | Proof |")
    print("| --- | --- | --- | --- | --- | --- | --- | --- | --- |")
    points = {"sp1-keccak": {}, "risc0": {}}  # cycles -> the CPU and wall seconds of each finished run at them
    for run in runs:
        zkvm = "sp1-keccak" if run["run"].startswith("sp1") else "risc0"
        known = cycles_of(run, cycles)
        n, padded = known if known else (None, None)
        cpu = run["user_s"] + run["sys_s"]
        status = "" if finished(run) else (
            "stopped by the memory cap" if run.get("stopped_by_cap") else (
                "stopped by the time limit" if run.get("stopped_by_timeout") else f"failed, exit {run.get('exit')}"))
        size = run.get("proof_bytes") or run.get("seal_bytes") or 0
        peak = max(run["peak_footprint_mib"], run.get("maxrss_mib", 0))  # the sample or the kernel's own, if higher
        millions = lambda x: f"{x / 1e6:.1f}M" if x else "n/a"
        print(f"| {run['run']} | {millions(n)} | {millions(padded)} | {run['wall_s'] / 3600:.2f} h | {cpu / 3600:.1f} h | "
              f"{cpu / max(run['wall_s'], 1e-9):.1f} | {peak:,} MiB | {run['load_average_at_start']} | "
              f"{status or f'{size:,} bytes'} |")
        if not status and known:
            points[zkvm].setdefault(padded if zkvm == "risc0" else n, []).append((cpu, run["wall_s"]))
    print()
    # Runs of one step repeat its cycles; each distinct cycle count is one point, the mean of its runs.
    points = {z: average(by) for z, by in points.items()}
    for zkvm, pts in points.items():
        for n, cpu, wall in pts:
            print(f"{zkvm}: {n / 1e6:.1f}M cycles, {n / cpu:.0f} cycles per CPU-second, {cpu / n * 1e6 / 3600:.2f} CPU-hours "
                  f"a million cycles, {n / wall:.0f} cycles per second of wall time")
    print()
    print("| Command | zkVM | Cycles | CPU-hours, estimated | Hours on the host, estimated | Hours on 64 cores, estimated |")
    print("| --- | --- | --- | --- | --- | --- |")
    for zkvm, pts in points.items():
        line = fit(pts)
        if line is None:
            print(f"<!-- {zkvm}: fewer than two distinct cycle counts proved, so no line -->")
            continue
        fixed, per, busy, n1, n2 = line["fixed"], line["per"], line["busy"], line["low"], line["high"]
        print(f"<!-- {zkvm}: CPU seconds = {fixed:.0f} + {per * 1e6:.1f} a million cycles, through {n1 / 1e6:.1f}M and "
              f"{n2 / 1e6:.1f}M cycles; {busy:.1f} cores busy -->")
        for (command, z), (n, padded) in sorted(cycles.items(), key=lambda kv: kv[1][0]):
            if z != zkvm:
                continue
            x = padded if zkvm == "risc0" else n
            cpu = fixed + per * x
            print(f"| {command} | {zkvm} | {x / 1e6:.1f}M | {cpu / 3600:.1f} | {cpu / busy / 3600:.2f} | "
                  f"{cpu / CORES_ESTIMATED / 3600:.2f} |")
        base_cycles = cycles[("tick", zkvm)]
        base = base_cycles[1] if zkvm == "risc0" else base_cycles[0]
        scale = cycles[("order_open", zkvm)][1] / cycles[("order_open", zkvm)][0] if zkvm == "risc0" else 1
        for name, each in WALKS.items():
            x = each[zkvm] * scale
            for label, cpu_budget in (("host", BUDGET_S * busy), (f"{CORES_ESTIMATED} cores", BUDGET_S * CORES_ESTIMATED)):
                n_each = (cpu_budget - fixed - per * base) / (per * x)
                print(f"<!-- {zkvm} {name}: {n_each:,.0f} in {BUDGET_S / 3600:.0f} h on the {label} -->")


if __name__ == "__main__":
    main()
