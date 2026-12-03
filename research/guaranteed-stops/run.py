"""Guaranteed-stop premium, minimum distance and caps (#636).

Usage (from a virtualenv with requirements.txt, in this directory):
    python -I run.py fetch      the US shares' daily bars and earnings filings (public sources; raw pulls in gitignored data/raw/)
    python -I run.py derive     data/derived/share_days.npz and earnings_gaps.csv from them
    python -I run.py gaps       closure gaps, intraday jumps and the long history's tail ratios (results/gaps.csv, jumps.csv, tail_ratio.csv)
    python -I run.py stops      trigger rates and shortfalls of a stop at each distance (results/stops.csv)
    python -I run.py premium    the premium, minimum distance and what one premium does at other distances (results/premium*.csv)
    python -I run.py hold       the premium and minimum distance with random entries held 1, 2 and 10 days (results/premium_hold.csv)
    python -I run.py slope      the premium's slope per bp of distance and the maximum distance it allows (results/slope.csv)
    python -I run.py stress     the minimum distance's widening at stress levels 1 and 2 (results/stress_widening*.csv)
    python -I run.py caps       the caps per market and in total, and the worst joint weeks (results/caps_*.csv)
    python -I run.py events     the largest gaps behind a share's row (results/earnings_window.csv, largest_gaps.csv, gap_sensitivity.csv)
    python -I run.py proposal   results/proposal.toml
    python -I run.py report     results/report.md
    python -I run.py all        every stage after `derive`, from the committed data (about 40 seconds)

Each stage reads committed data and earlier stages' results and is deterministic (seed 636).
"""

import argparse
import sys
from pathlib import Path

STAGES = ("gaps", "stops", "premium", "hold", "slope", "stress", "caps", "events", "proposal", "report")
HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))


def main():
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
