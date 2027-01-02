"""Builds the target client's flow from the cap calibration's flow, with most holds under 15 minutes removed.

The target client holds positions for 15 to 30 minutes or longer. The short holds of the reference venue
are flow that a zero fee pays for, and the holding-time fee is meant to make that flow uneconomic.

The cap calibration's flow keeps everything that is opened and closed within an hour in one class for
each kind and leverage bin, marked by `hold_h == 0`. This module splits each such class by the
notional shares of the holding-time profile. It takes the holds inside each profile bucket as log-uniform.
The split gives three cases:
- The part held for 15 to 60 minutes stays. It takes the mean hold and the mean square-root hold of that
  range.
- The part held for under 15 minutes keeps a share `KEEP_SHORT` of its margin, with the class's own holds.
- Classes held for an hour or more are unchanged.

The split is by notional, and it is applied to margin shares. This treats the holds within an hour as
independent of leverage.
"""

from dataclasses import replace

import numpy as np

TARGET_FROM_S = 900.0
KEEP_SHORT = 0.10


def within_hour_split(holding_rows: list[dict]) -> float:
    """Returns the share of the within-hour notional that is held `TARGET_FROM_S` or more.

    Each row of `holding_rows` is a bucket of holds with its share of notional. A row that starts at an hour
    or more is skipped, and a row that reaches past an hour is cut at an hour. The holds inside each bucket
    are log-uniform.
    """
    short = target = 0.0
    for r in holding_rows:
        lo, hi = max(float(r["hold_from_s"]), 0.5), float(r["hold_to_s"])
        if lo >= 3600:
            continue
        hi = min(hi, 3600.0)
        share = float(r["notional_share"])
        cut = min(max(TARGET_FROM_S, lo), hi)
        part = np.log(hi / cut) / np.log(hi / lo)
        target += share * part
        short += share * (1 - part)
    return target / (short + target)


def target_flow(flow, holding_rows: list[dict], keep_short: float = KEEP_SHORT):
    """Returns `flow` with each within-hour class split into its long-hold and short-hold parts.

    The long-hold part keeps the share of margin that `within_hour_split` gives and holds for 15 to 60
    minutes. The short-hold part keeps `keep_short` of the remaining margin share.
    """
    from model.flow import FlowClass

    held = within_hour_split(holding_rows)
    lo, hi = TARGET_FROM_S / 3600, 1.0
    mean_h = (hi - lo) / np.log(hi / lo)
    mean_sqrt_h = 2 * (np.sqrt(hi) - np.sqrt(lo)) / np.log(hi / lo)
    classes = []
    for c in flow.classes:
        if c.hold_h != 0:
            classes.append(c)
            continue
        classes.append(replace(c, margin_share=c.margin_share * (1 - held) * keep_short))
        classes.append(FlowClass(c.kind, 0, c.bucket, c.margin_share * held, float(mean_h), float(mean_sqrt_h), c.long_share,
                                 min_hold_s=TARGET_FROM_S))
    return replace(flow, classes=classes)
