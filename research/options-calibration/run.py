"""This command runs the stages of the options calibration, one at a time, and writes their results into `results/`,
the derived data directory or `vectors/`.

The first group of stages is the options study. It covers the volatility source, the smile's limits, the house's risk
budget, the settlement average and the maths reference. The second group is the binary options study.

Run it from a virtualenv with `requirements.txt`, in this directory, after `python -I fetch.py ...`.

    python -I run.py smiles                  daily and hourly smile fits from the raw trades
    python -I run.py bounds                  level, step and staleness limits and how often history hit them
    python -I run.py house                   the house book's Monte Carlo and the delta, gamma and vega caps
    python -I run.py settle                  the 30-minute settlement average against a single print
    python -I run.py mathvec                 the known-answer vectors for exp, ln, the normal CDF and Black-Scholes
    python -I run.py proposal                results/proposal.toml, the genesis-format proposal

The binary options stages run in this order, after `fetch.py short`, `fetch.py depth` and the stages above:

    python -I run.py shortvol                short-dated levels, limits and the index's tails by horizon
    python -I run.py ladder [--spot BTC=P --spot ETH=P]   strike spacing and length for each expiry, at the index given
    python -I run.py window                  the settlement average's lag, flips and what moving it costs
    python -I run.py binrules                window, cut-off, base spread and payout ceiling for each expiry
    python -I run.py binhouse                the house's day against client flow, and the payout caps
    python -I run.py binproposal             results/binary_proposal.toml, the genesis-format proposal

This command does not fetch data. `fetch.py` does. It does not compute anything itself. Each stage's module in
`opts/` does.
"""

import argparse
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

from opts.common import CURRENCIES, RAW, RESULTS  # noqa: E402

DERIVED = RAW.parent / "derived"


def stage_smiles(args):
    from opts import fits

    for cur in CURRENCIES:
        fits.write(DERIVED / f"daily_{cur}.csv", fits.daily(cur))
        f, a = fits.hourly(cur)
        if not f:  # A pull of the two-hour windows alone holds no whole day, and the hourly fits and the quote ages need whole days.
            print(f"{cur}: no day fetched whole; hourly fits and quote ages skipped")
            continue
        fits.write(DERIVED / f"hourly_{cur}.csv", f)
        fits.write(DERIVED / f"ages_{cur}.csv", a)


def stage_bounds(args):
    from opts import stage_bounds

    stage_bounds.run(DERIVED)


def stage_house(args):
    from opts import stage_house

    stage_house.run(DERIVED)


def stage_settle(args):
    from opts import stage_settle

    stage_settle.write(*stage_settle.run())


def stage_mathvec(args):
    from opts import vectors

    prop = json.loads((RESULTS / "proposal.json").read_text())
    lo = min(v["level_floor_pts"] for v in prop.values()) / 100
    hi = max(v["level_ceiling_pts"] for v in prop.values()) / 100
    dom = vectors.domain(lo, hi, tenor_max_days=45)
    out = RESULTS.parent / "vectors"
    out.mkdir(exist_ok=True)
    vectors.write(out / "math_vectors.json", vectors.build(dom))


def stage_proposal(args):
    from opts import proposal
    from opts.stage_bounds import read_csv

    bounds = json.loads((RESULTS / "bounds.json").read_text())
    house = json.loads((RESULTS / "house.json").read_text())
    drift = read_csv(RESULTS / "staleness_drift.csv")
    for cur in CURRENCIES:
        bounds[cur]["staleness_drift"] = {str(int(r["age_min"])): r["weekly_q99.9"] for r in drift if r["currency"] == cur}
    vals = proposal.pick(bounds, house)
    from opts.stage_bounds import proposal_hits, write_csv

    write_csv(RESULTS / "proposal_hits.csv", proposal_hits(DERIVED, vals, bounds))
    (RESULTS / "proposal.json").write_text(json.dumps(vals, indent=1))
    (RESULTS / "proposal.toml").write_text(proposal.toml(vals))


def stage_shortvol(args):
    from opts import stage_short

    stage_short.run(DERIVED)


def stage_ladder(args):
    from opts import stage_ladder

    stage_ladder.run(DERIVED, stage_ladder.parse_spots(args.spot))


def stage_window(args):
    from opts import stage_window

    stage_window.run()


def stage_binrules(args):
    from opts import stage_binrules

    stage_binrules.run()


def stage_binhouse(args):
    from opts import stage_binhouse

    stage_binhouse.run(DERIVED)


def stage_binproposal(args):
    from opts import stage_binproposal

    stage_binproposal.run(DERIVED)


STAGES = {"smiles": stage_smiles, "bounds": stage_bounds, "house": stage_house, "settle": stage_settle,
          "mathvec": stage_mathvec, "proposal": stage_proposal, "shortvol": stage_shortvol, "ladder": stage_ladder,
          "window": stage_window, "binrules": stage_binrules, "binhouse": stage_binhouse, "binproposal": stage_binproposal}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("stage", choices=list(STAGES))
    ap.add_argument("--spot", action="append", default=[], metavar="CUR=PRICE", help="the index to derive the ladder at (ladder stage), once per currency")
    args = ap.parse_args()
    RESULTS.mkdir(exist_ok=True)
    STAGES[args.stage](args)


if __name__ == "__main__":
    main()
