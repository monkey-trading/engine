"""Measures how a close charge changes the house's loss when a price gaps, for two opposite positions.

The scenarios are conditional. Each one takes two accounts that hold opposite positions of equal size. It applies
one unobserved price jump and a cap on the close charge, and it works out the house's cash afterwards. The module
sweeps the cap, the charge that the operator requests, the size of the jump and the house's capital.

The scenario counts are not probabilities. The module does not simulate admission, cross-margin or how often gaps
happen.
"""

from decimal import Decimal, ROUND_CEILING

D = Decimal
ATOM = D("0.000000001")
BPS = D(10_000)
CANDIDATES_BPS = (0, 1, 2, 3, 5, 10, 15, 25, 50, 100)


def charge(amount, rate_bps):
    """Returns `amount` times `rate_bps` bps, rounded up to nine decimals."""
    return (amount * D(rate_bps) / BPS).quantize(ATOM, rounding=ROUND_CEILING)


def margin_cost(notional, tiers):
    """Returns the initial margin of a position of `notional`.

    Each band of `tiers` charges its own rate, `bps`, on the part of the notional that lies inside the band. The
    last band has no `up_to` limit.
    """
    result, low = D(0), D(0)
    for tier in tiers:
        high = D(tier["up_to"]) if "up_to" in tier else None
        end = notional if high is None else min(notional, high)
        if end > low:
            result += charge(end - low, tier["bps"])
        if high is not None:
            low = high
    return result


def paired_gap(*, notional, margin_bps, move, cap_bps, minimum_bps, toxicity_bps,
               closeout_level_bps, profit_fee_bps, capital, margin_tiers=None, self_quoted_jpy=False):
    """Closes two opposite positions of equal `notional` after one unobserved price jump, and returns the outcome.

    Each account holds one of the positions. The jump `move` is a fraction of the index, and it must be above -1.
    An account is liquidated when its equity at the index, before the close charge, is below `closeout_level_bps`
    of the margin that the moved position requires. A liquidation does not pay the toxicity add-on. Each close pays
    the requested charge, `minimum_bps` plus the add-on, capped at `cap_bps`. The profit fee applies to a positive
    profit after the close charge. The house's cash is `capital` plus the close charges and profit fees, less the
    bad debt.

    The result gives the largest account cost, the initial margin of one account, and the total close cost. It also
    gives the number of liquidations, the bad debt and the profit fees. Finally, it gives the house's cash and
    shortfall after the close.

    `self_quoted_jpy` is true for USD-JPY, whose profit in yen converts at its own moved index. The position's
    notional in USD then stays constant, and a move of `m` is worth `m / (1 + m)` of it. The function assumes that
    the FX index of any other market quoted in another currency does not move in the gap.

    Raises `ValueError` for a non-positive notional, a move of -1 or below, or a negative rate or capital.
    """
    if notional <= 0 or move <= -1 or min(margin_bps, cap_bps, minimum_bps, toxicity_bps,
                                         closeout_level_bps, profit_fee_bps, capital) < 0:
        raise ValueError("invalid paired-gap scenario")
    tiers = margin_tiers if margin_tiers is not None else [{"bps": margin_bps}]
    margin = margin_cost(notional, tiers)
    bad_debt, profit_fees, total_cost, largest_cost = D(0), D(0), D(0), D(0)
    liquidations = 0
    value = notional if self_quoted_jpy else notional * (1 + move)
    pnl_move = move / (1 + move) if self_quoted_jpy else move
    for direction in (1, -1):
        at_index_equity = margin + notional * pnl_move * direction
        required = margin_cost(value, tiers)
        liquidation = at_index_equity < charge(required, closeout_level_bps)
        liquidations += int(liquidation)
        requested = minimum_bps + (0 if liquidation else toxicity_bps)
        close_cost = charge(value, min(cap_bps, requested))
        total_cost += close_cost
        largest_cost = max(largest_cost, close_cost)
        pnl = notional * pnl_move * direction - close_cost
        fee = charge(max(pnl, D(0)), profit_fee_bps)
        profit_fees += fee
        bad_debt += max(-(margin + pnl - fee), D(0))
    cash = capital + total_cost + profit_fees - bad_debt
    return {
        "largest_account_cost_usd": largest_cost,
        "initial_margin_per_account_usd": margin,
        "largest_cost_percent_initial_margin": largest_cost / margin * 100 if margin else None,
        "total_close_cost_usd": total_cost,
        "liquidations": D(liquidations),
        "bad_debt_usd": bad_debt,
        "profit_fees_usd": profit_fees,
        "house_cash_after_usd": cash,
        "house_cash_shortfall_usd": max(-cash, D(0)),
    }


def frontier(market, profit_fee_bps, closeout_level_bps, toxicity_bps):
    """Returns one row for each combination of scenario inputs for one market.

    The combinations have five parts. They are each margin band of the market and each candidate cap in
    `CANDIDATES_BPS`. They also include each requested stress minimum of 0, 10 and 100 bps, and each shock. The
    last part is house capital of 0, 1% and 10% of the two legs' gross notional. The notional of a band is the middle of the band, or the larger of twice its lower limit and 100,000
    for the last band.

    The shocks are synthetic moves of 0, 1% and 5% up and down. They also include the largest hourly move and the
    largest gap of the calibration and validation samples, up, and down when the move is below 100%. These moves
    come from the proxy data that the study inherits.
    """
    spec = market["market"]
    shocks = {"synthetic_flat": D(0), "synthetic_up_1pct": D("0.01"),
              "synthetic_down_1pct": D("-0.01"), "synthetic_up_5pct": D("0.05"),
              "synthetic_down_5pct": D("-0.05")}
    for sample in ("calibration", "validation"):
        for field in ("abs_hourly_max_bps", "abs_gap_max_bps"):
            value = market[sample].get(field)
            if value is not None:
                magnitude = D(str(value)) / BPS
                shocks[f"{sample}_{field}_up"] = magnitude
                if magnitude < 1:
                    shocks[f"{sample}_{field}_down"] = -magnitude
    rows = []
    low = D(0)
    for band, tier in enumerate(spec["margin_tiers"]):
        high = D(tier["up_to"]) if "up_to" in tier else None
        notional = (low + high) / 2 if high is not None else max(low * 2, D(100_000))
        low = high if high is not None else low
        for cap in CANDIDATES_BPS:
            for requested in (0, 10, 100):
                for shock, move in shocks.items():
                    for capital_fraction in (D(0), D("0.01"), D("0.1")):
                        result = paired_gap(notional=notional, margin_bps=tier["bps"], move=move,
                                            cap_bps=cap, minimum_bps=requested, toxicity_bps=toxicity_bps,
                                            closeout_level_bps=closeout_level_bps,
                                            margin_tiers=spec["margin_tiers"],
                                            profit_fee_bps=profit_fee_bps,
                                            capital=2 * notional * capital_fraction,
                                            self_quoted_jpy=spec["symbol"] == "USD-JPY")
                        rows.append({"symbol": spec["symbol"], "margin_band": band,
                                     "notional_per_leg_usd": str(notional), "marginal_margin_bps": tier["bps"],
                                     "candidate_cap_bps": cap, "requested_stress_minimum_bps": requested,
                                     "requested_toxicity_bps": toxicity_bps,
                                     "shock": shock, "move_fraction": str(move),
                                     "capital_fraction_gross_notional": str(capital_fraction),
                                     **{key: None if value is None else str(value) for key, value in result.items()}})
    return rows
