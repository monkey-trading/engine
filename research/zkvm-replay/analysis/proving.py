"""Prints the README's proving tables from the proofs in a results directory. The tables give each proof's
cost, the rate it achieves, and an estimate for every command measured at 100,000 accounts.

    python -I analysis/proving.py results [proofs file, default proofs-snp-host.jsonl]

Each line of the proofs file is one run of `scripts/measure.py`. A run that finished has `exit` 0.

The cycles of an SP1 proof come from the step's execution in `exec-a100k.jsonl`, on the line of the
`sp1-keccak` guest. A RISC Zero proof reports its own cycles, `user_cycles` and `total_cycles`. The
`total_cycles` count includes the padding of each segment to a power of two. The CPU time is the user time
plus the system time of every thread of the prover.

Where a zkVM proved at two or more distinct cycle counts, the script estimates the CPU time as a line in
the cycles. The line is fixed + per_cycle x cycles, and it passes through the smallest and the largest count.
The cycles on the line are the cycles of an SP1 proof and the padded cycles of a RISC Zero proof. Runs at
one count are averaged first. The CPU time of each command is the line's value at the command's cycles,
whether or not those cycles lie between the two points. Outside the two points the line is an
extrapolation. The README says wherever it uses the line that the line is an estimate.

The script also prints, for each zkVM, how many accounts processed or binary payouts fit in the proof budget.
It does so for the host and for 64 cores, as HTML comments.

The script does not run a proof. `scripts/measure.py` does.
"""

import json
import os
import sys

CORES_ESTIMATED = 64  # The core count of the cloud instance that the README's estimates use.
BUDGET_S = 6 * 3600  # The proof budget of the dispute, in seconds.
# The user cycles that each zkVM adds to a step for one more account processed, or for one more binary
# payout. The README's section "Commands whose work grows with state" gives the values.
WALKS = {
    "an account walked": {"sp1-keccak": 0.9e6, "risc0": 4.5e6},
    "a binary payout": {"sp1-keccak": 0.10e6, "risc0": 0.40e6},
}


def load(path):
    return [json.loads(line) for line in open(path)]


def step_cycles(results):
    """Returns each command's cycles in each zkVM as `{(command, zkvm): (cycles, padded cycles)}`.

    The cycles come from the executions of the 100,000-account book. A failed execution is skipped. A run with
    no `padded_cycles` gets its `cycles` as the padded count.
    """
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
    """Returns whether the proof ran to the end.

    A run finished when it exited with 0, neither the memory cap nor the time limit stopped it, and the
    sampler did not fail while it ran.
    """
    stopped = run.get("stopped_by_cap") or run.get("stopped_by_timeout") or run.get("sampler_failed")
    return run.get("exit") == 0 and not stopped


def average(by_cycles):
    """Returns one point `(cycles, CPU seconds, wall seconds)` for each distinct cycle count, smallest first.

    The seconds of a point are the means over the runs at that cycle count. `by_cycles` maps a cycle count to
    the `(CPU, wall)` seconds of each run at it.
    """
    return sorted((n, sum(c for c, _ in rs) / len(rs), sum(w for _, w in rs) / len(rs)) for n, rs in by_cycles.items())


def fit(points):
    """Returns the line CPU seconds = fixed + per x cycles through the smallest and the largest point.

    The result is a dict with the keys `fixed`, `per`, `busy`, `low` and `high`. The keys `low` and `high` are
    the cycle counts of the two end points. The key `busy` is the mean number of hardware threads busy. It is
    the two end points' total CPU seconds divided by their total wall seconds. The cycles are SP1 cycles or
    RISC Zero padded cycles, as the points hold them. Returns `None` when there are fewer than two points.
    """
    if len(points) < 2:
        return None
    (n1, c1, w1), (n2, c2, w2) = points[0], points[-1]
    per = (c2 - c1) / (n2 - n1)
    return {"fixed": c1 - per * n1, "per": per, "busy": (c1 + c2) / (w1 + w2), "low": n1, "high": n2}


def cycles_of(run, cycles):
    """Returns a run's `(cycles, padded cycles)`, or `None` when they are unknown.

    A RISC Zero proof reports its own cycles, and has none when `user_cycles` is missing. An SP1 proof reads
    the cycles of its witness's step from `cycles`, which holds the 100,000-account executions. An SP1 proof
    of any other book, or of a program with no execution in `cycles`, has none.

    A run that stopped before the host printed its witness has no `witness` field. Its name then gives the
    step, but only for an order run on the 100,000-account book, and that step is `order_open`.
    """
    if run["run"].startswith("risc0"):
        return (run["user_cycles"], run["total_cycles"]) if "user_cycles" in run else None
    witness = run.get("witness")
    if witness is None:  # The run stopped before the host printed; only an order run's name gives its step.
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
    points = {"sp1-keccak": {}, "risc0": {}}  # Maps cycles to the (CPU, wall) seconds of each finished run at them.
    for run in runs:
        zkvm = "sp1-keccak" if run["run"].startswith("sp1") else "risc0"
        known = cycles_of(run, cycles)
        n, padded = known if known else (None, None)
        cpu = run["user_s"] + run["sys_s"]
        status = "" if finished(run) else (
            "stopped by the memory cap" if run.get("stopped_by_cap") else (
                "stopped by the time limit" if run.get("stopped_by_timeout") else f"failed, exit {run.get('exit')}"))
        size = run.get("proof_bytes") or run.get("seal_bytes") or 0
        # The peak is the higher of the sampled peak and the kernel's own peak.
        peak = max(run["peak_footprint_mib"], run.get("maxrss_mib", 0))
        millions = lambda x: f"{x / 1e6:.1f}M" if x else "n/a"
        print(f"| {run['run']} | {millions(n)} | {millions(padded)} | {run['wall_s'] / 3600:.2f} h | {cpu / 3600:.1f} h | "
              f"{cpu / max(run['wall_s'], 1e-9):.1f} | {peak:,} MiB | {run['load_average_at_start']} | "
              f"{status or f'{size:,} bytes'} |")
        if not status and known:
            points[zkvm].setdefault(padded if zkvm == "risc0" else n, []).append((cpu, run["wall_s"]))
    print()
    # Runs of one step repeat its cycles. Each distinct cycle count becomes one point, the mean of its runs.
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
        # This loop computes how many of each walked unit fit in the proof budget after the `tick` step's own
        # cycles. A RISC Zero unit's user cycles are scaled to padded cycles by the ratio seen on `order_open`.
        # The host's CPU budget is the proof budget times its busy threads. The 64-core budget assumes that
        # all 64 cores are busy.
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
