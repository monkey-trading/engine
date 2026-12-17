"""Prints the README's proving tables from the proofs a results directory holds: each proof's cost, the rate
it gives and the estimate for every command measured at 100,000 accounts.

    python -I analysis/proving.py results [proofs file, default proofs-snp-host.jsonl]

Each line of the proofs file is one run of `scripts/measure.py`. A run that finished has `exit` 0. The
cycles of an SP1 proof come from the step's execution (`exec-a100k.jsonl`, the `sp1-keccak` line of the
witness); a RISC Zero proof reports its own, `user_cycles` and `total_cycles`, which includes the padding of
each segment to a power of two. The CPU time is the user and system time of every thread of the prover.

Where a zkVM proved two steps of different sizes, its CPU time is taken as a line in the cycles through the
two (fixed + per_cycle x cycles), which carries the prover's fixed cost, and each command's CPU time is the
line's value at its cycles. The line through two points is an estimate: the README says so wherever it uses it.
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


def finished(runs):
    return [r for r in runs if r.get("exit") == 0 and not r.get("stopped_by_cap") and not r.get("stopped_by_timeout")]


def main():
    results = sys.argv[1]
    runs = load(os.path.join(results, sys.argv[2] if len(sys.argv) > 2 else "proofs-snp-host.jsonl"))
    cycles = step_cycles(results)
    print("| Run | Cycles | Padded cycles | Wall time | CPU time | Cores busy | Peak memory | Load at start | Proof |")
    print("| --- | --- | --- | --- | --- | --- | --- | --- | --- |")
    points = {"sp1-keccak": [], "risc0": []}
    for run in runs:
        zkvm = "sp1-keccak" if run["run"].startswith("sp1") else "risc0"
        command = command_of(run["witness"]) if "witness" in run else None
        if command is None and "-order-" in run["run"]:
            command = "order_open"
        if zkvm == "sp1-keccak" and command in {c for c, _ in cycles}:
            n, padded = cycles[(command, zkvm)]
        else:
            n, padded = run.get("user_cycles", 0), run.get("total_cycles", 0)
        cpu = run["user_s"] + run["sys_s"]
        status = "stopped by the memory cap" if run.get("stopped_by_cap") else (
            "stopped by the time limit" if run.get("stopped_by_timeout") else "")
        size = run.get("proof_bytes") or run.get("seal_bytes") or 0
        print(f"| {run['run']} | {n / 1e6:.1f}M | {padded / 1e6:.1f}M | {run['wall_s'] / 3600:.2f} h | {cpu / 3600:.1f} h | "
              f"{cpu / run['wall_s']:.1f} | {run['peak_footprint_mib']:,} MiB | {run['load_average_at_start']} | "
              f"{status or f'{size:,} bytes'} |")
        usable = command in {c for c, _ in cycles} or (zkvm == "risc0" and "loop" in run["run"])
        if not status and usable:
            points[zkvm].append((padded if zkvm == "risc0" else n, cpu, run["wall_s"]))
    print()
    for zkvm, pts in points.items():
        for n, cpu, wall in pts:
            print(f"{zkvm}: {n / 1e6:.1f}M cycles, {n / cpu:.0f} cycles per CPU-second, {cpu / n * 1e6 / 3600:.2f} CPU-hours "
                  f"a million cycles, {n / wall:.0f} cycles per second of wall time")
    print()
    print("| Command | zkVM | Cycles | CPU-hours, estimated | Hours on the host, estimated | Hours on 64 cores, estimated |")
    print("| --- | --- | --- | --- | --- | --- |")
    for zkvm, pts in points.items():
        if len(pts) < 2:
            continue
        (n1, c1, w1), (n2, c2, w2) = sorted(pts)[:2]
        per = (c2 - c1) / (n2 - n1)
        fixed = c1 - per * n1
        busy = (c1 + c2) / (w1 + w2)
        print(f"<!-- {zkvm}: CPU seconds = {fixed:.0f} + {per * 1e6:.1f} a million cycles; {busy:.1f} cores busy -->")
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
