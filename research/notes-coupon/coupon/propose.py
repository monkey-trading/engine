"""The proposal's rules, applied to the stages' results.

Coupon: the largest coupon on the grid, below the first that a scenario refuses, at which, in every unswept scenario of the study at coverage
`COVERAGE` (k = 3, the owner's launch design),
- the stakers keep at least `KEEP` of the distributions they would receive with no notes' coupon,
- the share of years with a below-floor run of `RUN_DAYS` or more rises by at most `RUN_RISE` over a house
  with no coupon, and
- no path impairs the notes.

Boosts: `coupon.boost.table` at the whole tranche, so that no holder profits from farming a tier.

Cut notice: the notice that leaves holders `WINDOW_DAYS` between a vote being logged and the last day they
can ask to redeem and be paid before it applies.
"""

KEEP = 0.90
RUN_DAYS = 14
RUN_RISE = 0.05
COVERAGE = "3"
COVERAGE_MULTIPLE = 3
WINDOW_DAYS = 35


def coupon(runs: dict, coupons: list[int], keep: float = KEEP, run_days: int = RUN_DAYS, run_rise: float = RUN_RISE) -> dict:
    """The proposed coupon, and for each coupon whether each scenario allows it. `runs` is `tranche.json`'s."""
    verdicts = {}
    for c in coupons:
        worst_keep, worst_rise, impaired = 1.0, 0.0, 0.0
        binding = None
        for name, run in runs.items():
            grid = run["coverage"][COVERAGE]
            base = grid["0"]["stakers_mean"]
            kept = grid[str(c)]["stakers_mean"] / base if base > 0 else 1.0
            rise = grid[str(c)].get(f"p_episode_{run_days}_over_none", 0.0)
            if kept < worst_keep:
                worst_keep, binding = kept, name
            worst_rise = max(worst_rise, rise)
            impaired = max(impaired, grid[str(c)]["impaired_paths"])
        verdicts[c] = {"stakers_keep_worst": worst_keep, "binding": binding, "run_rise_worst": worst_rise, "impaired_paths_worst": impaired,
                       "allowed": worst_keep >= keep and worst_rise <= run_rise and impaired == 0.0}
    best = 0
    for c in sorted(verdicts):  # the grid's coupons from the lowest, up to the first one a scenario refuses
        if not verdicts[c]["allowed"]:
            break
        best = c
    return {"coupon_bps": best, "verdicts": verdicts}
