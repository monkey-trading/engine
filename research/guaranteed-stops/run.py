"""Runs the stages of the guaranteed-stops study, which sets the premium, the minimum distance and the caps of guaranteed stops.

Run it from a virtualenv that has the packages of `requirements.txt`, in this directory. Each command runs one stage:
    python -I run.py fetch      downloads the US shares' daily bars and earnings filings from public sources, into the ignored data/raw/
    python -I run.py derive     writes data/derived/share_days.npz, earnings_gaps.csv and ex_dividends.csv from the downloads
    python -I run.py gaps       writes the closure gaps, intraday jumps and long-history tail ratios (results/gaps.csv, jumps.csv, tail_ratio.csv, roll_flags.csv)
    python -I run.py stops      writes the trigger rates and shortfalls of a stop at each distance (results/stops.csv, gap_sigma.csv)
    python -I run.py premium    writes the premium, the minimum distance and what one premium does at other distances (results/premium*.csv)
    python -I run.py hold       writes the premium and minimum distance with random entries held 1, 2 and 10 days (results/premium_hold.csv)
    python -I run.py slope      writes the premium's slope per bp of distance and the maximum distance it allows (results/slope.csv)
    python -I run.py stress     writes the minimum distance's widening at stress levels 1 and 2 (results/stress_widening*.csv)
    python -I run.py caps       writes the caps per market and in total, and the worst joint weeks (results/caps_*.csv)
    python -I run.py events     writes the largest gaps behind a share's row (results/earnings_window.csv, largest_gaps.csv, gap_sensitivity.csv)
    python -I run.py proposal   writes results/proposal.toml
    python -I run.py report     writes results/report.md
    python -I run.py all        runs every stage after `derive`, from the committed data, in about 40 seconds

Each stage after `derive` reads committed data and the results of earlier stages. Those stages are deterministic.
The bootstrap in `stops.py` uses the fixed seed `stops.SEED`, which is 636.

The module does not define the stages. `gstops/stages.py` does, and `gstops/fetch.py` and `gstops/shares.py` define
`fetch` and `derive`.
"""

import argparse
import sys
from pathlib import Path

STAGES = ("gaps", "stops", "premium", "hold", "slope", "stress", "caps", "events", "proposal", "report")
HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))


def main():
    """Runs the stage that the command line specifies."""
    p = argparse.ArgumentParser()
    p.add_argument("stage", choices=["fetch", "derive", *STAGES, "all"])
    args = p.parse_args()
    if args.stage == "fetch":
        from gstops import fetch

        fetch.fetch_all()
    elif args.stage in STAGES:
        from gstops import stages

        getattr(stages, f"stage_{args.stage}")()
    elif args.stage == "all":
        from gstops import stages

        for stage in STAGES:
            getattr(stages, f"stage_{stage}")()
    elif args.stage == "derive":
        from gstops import shares

        shares.derive()


if __name__ == "__main__":
    main()
