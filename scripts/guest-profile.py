#!/usr/bin/env python3
"""Summarises a Gecko trace that SP1's executor writes, as the functions that cost the most cycles.

The executor writes one sample for each `TRACE_SAMPLE_RATE` cycles, so a share of the samples is the same share of the
cycles. The script prints two tables. The first table, `SELF`, counts the samples whose innermost function is the
named function, which is the cycles spent in that function's own code. The second table, `INCLUSIVE`, counts each
sample once for every distinct function on its stack, so it adds in the cycles spent in the function's callees. Each
row gives a share of all samples and a function name. The script first prints the number of samples. It removes each
`[` followed by 16 hexadecimal digits and `]` from a name, and it cuts a name at 120 characters.

To build the host tool with SP1's profiler, set `features = ["blocking", "profiling"]` on `sp1-sdk` in
`guest/host/Cargo.toml`. The committed manifest does not enable profiling, so that the tool's lockfile stays as it
is. Build without `--locked` into a target directory of its own, and then restore both files. Then run the guest on
one input, which writes the trace:

    TRACE_FILE=trace.json TRACE_SAMPLE_RATE=1000 engine-guest execute out/guest/engine-guest <input>
    python3 -I scripts/guest-profile.py trace.json [top]

The optional `top` is the number of rows in each table, and it is 25 when omitted. A rate of 1000 suits 1.5 billion
cycles, and a rate of 4000 suits 6 billion cycles. The trace is about 50 MB in both cases.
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
