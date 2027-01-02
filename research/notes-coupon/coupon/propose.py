"""This module applies the proposal's rules to the stages' results.

The coupon is the largest coupon on the grid that is below the first coupon that any scenario refuses. It must meet three
conditions in every unswept scenario of the study, at coverage `COVERAGE` (k = 3, the launch design):

- The stakers keep at least `KEEP` of the distributions that they would receive with no coupon on the notes.
- The share of years that have a below-floor run of `RUN_DAYS` days or more rises by at most `RUN_RISE`, compared with a
  house that has no coupon.
- No path impairs the notes.

The boosts come from `coupon.boost.table` at the whole tranche. No holder then profits from farming a tier.

The cut notice is the notice that gives holders `WINDOW_DAYS` days after the vote is logged. The last day of the window is the
last day on which they can ask to redeem and be paid before the change applies.

This module does not run the stages. `run.py` runs them, and `coupon/report.py` writes the proposal."""

KEEP = 0.90  # The least share of the no-coupon distributions that the stakers keep.
RUN_DAYS = 14  # The length in days of a below-floor run that the proposal limits.
RUN_RISE = 0.05  # The largest rise in the share of years that have such a run.
COVERAGE = "3"  # The coverage k that the proposal uses, as the key of the results.
COVERAGE_MULTIPLE = 3  # The same coverage k as a number.
WINDOW_DAYS = 35  # The days that holders have to ask to redeem after a vote is logged.


def coupon(runs: dict, coupons: list[int], keep: float = KEEP, run_days: int = RUN_DAYS, run_rise: float = RUN_RISE) -> dict:
    """Returns the proposed coupon, and for each coupon whether every scenario allows it.

    `runs` is the `runs` entry of `tranche.json`. A coupon is allowed when it meets three conditions in every scenario. The stakers keep at least `keep`
    of their no-coupon distributions. The share of years with a run of `run_days` rises by at most `run_rise`. No path
    impairs the notes."""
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
    for c in sorted(verdicts):  # This takes the grid's coupons from the lowest, up to the first one that a scenario refuses.
        if not verdicts[c]["allowed"]:
            break
        best = c
    return {"coupon_bps": best, "verdicts": verdicts}
