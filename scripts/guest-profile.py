#!/usr/bin/env python3
"""Summarises a Gecko trace that SP1's executor writes, as the functions that cost the most cycles.

Each sample stands for TRACE_SAMPLE_RATE cycles, so a share of the samples is a share of the cycles. Self is the
cycles spent in a function's own code, and inclusive adds its callees'.

Build the host tool with SP1's profiler, which the committed manifest leaves off so the tool's lockfile stays as it is:
set `features = ["blocking", "profiling"]` on `sp1-sdk` in guest/host/Cargo.toml, build without `--locked` into a
target directory of its own, and restore both files. Then run the guest on one input, which writes the trace:

    TRACE_FILE=trace.json TRACE_SAMPLE_RATE=1000 engine-guest execute out/guest/engine-guest <input>
    python3 -I scripts/guest-profile.py trace.json [top]

A rate of 1000 suits 1.5 billion cycles, and 4000 suits 6 billion: the trace is about 50 MB either way.
"""
import collections
import json
import re
import sys


def main():
    trace, top = sys.argv[1], int(sys.argv[2]) if len(sys.argv) > 2 else 25
    thread = json.load(open(trace))["threads"][0]
    strings = thread["stringTable"]
    frames = [strings[row[0]] for row in thread["frameTable"]["data"]]
    stacks = thread["stackTable"]["data"]  # [prefix, frame]
    samples = [row[0] for row in thread["samples"]["data"] if row[0] is not None]
    name = lambda stack: re.sub(r"\[[0-9a-f]{16}\]", "", frames[stacks[stack][1]])
    own, inclusive = collections.Counter(), collections.Counter()
    for stack in samples:
        own[name(stack)] += 1
        seen, at = set(), stack
        while at is not None:
            if (function := name(at)) not in seen:
                inclusive[function] += 1
                seen.add(function)
            at = stacks[at][0]
    print(f"samples {len(samples)}")
    for title, counts in (("SELF", own), ("INCLUSIVE", inclusive)):
        print(title)
        for function, count in counts.most_common(top):
            print(f"{count / len(samples) * 100:6.2f}% {function[:120]}")


main()
