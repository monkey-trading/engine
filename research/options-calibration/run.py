"""Options calibration (#640, groundwork): the volatility source, the smile's bounds, the house's risk
budget, the settlement average and the maths reference.

Usage (from a virtualenv with requirements.txt, in this directory, after `python -I fetch.py ...`):
    python -I run.py smiles                  daily and hourly smile fits from the raw trades
    python -I run.py bounds                  level, step and staleness bounds and how often history hit them
    python -I run.py house                   the house book's Monte Carlo and the delta, gamma and vega caps
    python -I run.py settle                  the 30-minute settlement average against a single print
    python -I run.py mathvec                 the known-answer vectors for exp, ln, the normal CDF and Black-Scholes
    python -I run.py proposal                results/proposal.toml, the genesis-format proposal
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
    dom = vectors.domain(lo, hi, tenor_max_days=45, listing_sd=1.6)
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


STAGES = {"smiles": stage_smiles, "bounds": stage_bounds, "house": stage_house, "settle": stage_settle,
          "mathvec": stage_mathvec, "proposal": stage_proposal}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("stage", choices=list(STAGES))
    args = ap.parse_args()
    RESULTS.mkdir(exist_ok=True)
    STAGES[args.stage](args)


if __name__ == "__main__":
    main()
