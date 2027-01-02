"""Models how the engine adjusts a fill's price for spread, in the execution paths of `V17` and `V52`.

A price adjustment is the spread that an order pays, added to the index price for a buy and subtracted for a sell.
Amounts are in raw units, where one raw unit is one billionth (`SCALE`) of a whole unit.

`adjustment` is the path of protocol versions `V17` to `V51`. A pure close pays no size spread, the spread bands
are in whole bps, and no ceiling applies.

`adjustment_v52` is the path of protocol version `V52` and later. The spread bands are in tenths of a bp. The slice
that closes a position pays through the same bands as the slice that grows it. The stress multiplier applies once to
the sum of the two costs. The charge of a pure close is clamped to the market's ceiling before the check that the
spread stays under the price. The engine rejects a reversal whose charge is over the ceiling.

The models cover price formation only. They do not cover admission, margin, profit fees or the selection of
positions to liquidate. A model must agree with `Engine::apply` before it is used to recommend a ceiling.
`tests/test_execution.py` checks that agreement against the engine's fills in `fixtures/engine-v17.json` and
`fixtures/engine-v52.json`.
"""

from decimal import Decimal

SCALE = 1_000_000_000


def raw(value):
    """Returns `value` in raw units.

    Raises `ValueError` when `value` is not finite or has more than nine decimal places.
    """
    scaled = Decimal(str(value)) * SCALE
    if not scaled.is_finite() or scaled != scaled.to_integral_value():
        raise ValueError("expected finite value with at most nine decimal places")
    return int(scaled)


def divide(numerator, denominator, up):
    """Returns `numerator / denominator` as an integer, rounded up when `up` is true and down otherwise.

    Raises `ValueError` for a negative numerator or a denominator that is not positive.
    """
    if numerator < 0 or denominator <= 0:
        raise ValueError("charge arithmetic requires non-negative numerator and positive denominator")
    return (numerator + denominator - 1) // denominator if up else numerator // denominator


def growth(current, delta):
    """Returns the range of absolute position size that a trade opens, as `(begin, end)`.

    `current` is the signed position and `delta` is the signed trade. A trade in the position's direction opens
    from the size of `current` to the new size. A trade that reverses the position opens from zero to the size
    of the new position. A trade that only reduces the position, or closes it exactly, returns `(0, 0)`.
    """
    new = current + delta
    if current == 0 or (current > 0) == (delta > 0):
        return abs(current), abs(new)
    if new and (new > 0) == (delta > 0):
        return 0, abs(new)
    return 0, 0


def staircase(tiers, start, stop, up):
    """Returns the band cost of moving the notional from `start` to `stop`, with band rates in whole bps.

    Each band in `tiers` is `(upper limit, rate)`, and the last band's limit is `None`. Each band's cost is rounded
    on its own, up when `up` is true and down otherwise, and the result is their sum.
    """
    total, low = 0, 0
    for high, bps in tiers:
        end = stop if high is None else min(stop, high)
        begin = max(start, low)
        if end > begin:
            total += divide((end - begin) * bps, 10_000, up)
        if high is not None:
            low = high
    return total


def convert(amount, currency, fx, to_usd, up):
    """Converts `amount` between `currency` and USD at the FX index `fx`, rounding up when `up` is true.

    `to_usd` gives the direction. To USD, EUR and GBP amounts multiply by `fx`, and JPY amounts divide by it. From
    USD, EUR and GBP amounts divide by `fx`, and JPY amounts multiply by it. A USD amount is returned as it is.

    Raises `ValueError` for a currency other than USD, EUR, GBP and JPY, or when `fx` is missing or not positive.
    """
    if currency == "USD":
        return amount
    if currency not in ("EUR", "GBP", "JPY") or fx is None or fx <= 0:
        raise ValueError("non-USD amount needs a supported positive FX index")
    multiply = (currency in ("EUR", "GBP")) == to_usd
    return divide(amount * fx, SCALE, up) if multiply else divide(amount * SCALE, fx, up)


def adjustment(*, mid, current, quantity, buy, tiers, minimum_bps, toxicity_bps,
               multiplier_bps=10_000, liquidation=False, reduce_only=False, currency="USD", fx=None):
    """Returns the price adjustment of an admitted order in the `V17` path, in raw units.

    The result has the adjustment, the reported spread in whole bps, the price and the quantity. A reduce-only order
    is limited to the size of the position. A liquidation does not pay the toxicity add-on. Only the slice that
    grows the position pays the size spread, and the stress multiplier applies to it. A sell's adjustment is at most
    one raw unit less than the index.

    Raises `ValueError` for an invalid price, quantity or rate, for a reduce-only order that does not reduce the
    position, and when the spread, rounded down, reaches the price.
    """
    if mid <= 0 or quantity <= 0 or min(minimum_bps, toxicity_bps, multiplier_bps) < 0:
        raise ValueError("invalid price, quantity or spread")
    if reduce_only:
        if not current or (current > 0) == buy:
            raise ValueError("reduce-only order does not reduce")
        quantity = min(quantity, abs(current))
    delta = quantity if buy else -quantity
    begin, end = growth(current, delta)
    add_on = 0 if liquidation else toxicity_bps

    def charge(up):
        start_usd = convert(divide(begin * mid, SCALE, False), currency, fx, True, False)
        end_usd = convert(divide(end * mid, SCALE, up), currency, fx, True, True)
        size_usd = divide(staircase(tiers, start_usd, end_usd, up) * multiplier_bps, 10_000, up)
        size_quote = convert(size_usd, currency, fx, False, True)
        return divide(mid * (minimum_bps + add_on), 10_000, up) + divide(size_quote * SCALE, quantity, up)

    if charge(False) >= mid:
        raise ValueError("spread at this size reaches the price")
    value = charge(True)
    if not buy:
        value = min(value, mid - 1)
    return {"adjustment_raw": value, "reported_spread_bps": value * 10_000 // mid,
            "price_raw": mid + value if buy else mid - value, "quantity_raw": quantity}


class CeilingRefusal(ValueError):
    """Raised when a reversal's blended charge exceeds the market's close-spread ceiling.

    The engine rejects such an order with `Reject::CloseSpreadCeiling`.
    """


def closing(current, delta):
    """Returns the range of absolute position size that a trade closes, as `(begin, end)`.

    The range is `(0, 0)` when the position is flat or the trade is in the position's direction.
    """
    if current == 0 or (current > 0) == (delta > 0):
        return 0, 0
    held = abs(current)
    return held - min(abs(delta), held), held


def staircase_tenths(tiers, start, stop, up):
    """Returns the band cost of moving the notional from `start` to `stop`, with band rates in tenths of a bp.

    Each band's cost is rounded on its own, up when `up` is true and down otherwise, and the result is their sum.
    """
    total, low = 0, 0
    for high, tenth_bps in tiers:
        end = stop if high is None else min(stop, high)
        begin = max(start, low)
        if end > begin:
            total += divide((end - begin) * tenth_bps, 100_000, up)
        if high is not None:
            low = high
    return total


def adjustment_v52(*, mid, current, quantity, buy, tiers, minimum_bps, toxicity_bps, multiplier_bps=10_000,
                   ceiling_bps=None, liquidation=False, reduce_only=False, currency="USD", fx=None):
    """Returns the price adjustment of an admitted order in the `V52` path, in raw units.

    The result has the adjustment, the reported spread in whole bps, the price and the quantity. `tiers` are
    `(upper limit in raw USD or None, rate in tenths of a bp)`. When `ceiling_bps` is `None`, the order has no
    ceiling and pays the unbounded charge.

    The closing slice and the growing slice each pay through the bands. The stress multiplier applies once to the
    sum of the two costs. The toxicity add-on is not paid on a liquidation, and a reduce-only order is limited to
    the size of the position. A sell's adjustment is at most one raw unit less than the index.

    With a ceiling, a pure close pays at most the ceiling, and the check that the spread stays under the price
    uses the clamped charge. A reversal whose charge is over the ceiling raises `CeilingRefusal`, even when the
    charge would also reach the price. A trade with no closing slice pays what it is priced at.

    Raises `ValueError` for an invalid price, quantity or rate, and for a ceiling outside 0 to 9,999 bps. It also
    raises it for a reduce-only order that does not reduce the position, and when the truncated spread reaches the
    price.
    """
    if mid <= 0 or quantity <= 0 or min(minimum_bps, toxicity_bps, multiplier_bps) < 0:
        raise ValueError("invalid price, quantity or spread")
    if ceiling_bps is not None and not 0 <= ceiling_bps <= 9_999:
        raise ValueError("a close-spread ceiling is 0 to 9999 bps")
    if reduce_only:
        if not current or (current > 0) == buy:
            raise ValueError("reduce-only order does not reduce")
        quantity = min(quantity, abs(current))
    delta = quantity if buy else -quantity
    grow = growth(current, delta)
    close = closing(current, delta)
    increases = grow[1] > grow[0]
    closes = current != 0 and buy != (current > 0)
    add_on = 0 if liquidation else toxicity_bps

    def slice_cost(begin, end, up):
        start_usd = convert(divide(begin * mid, SCALE, False), currency, fx, True, False)
        end_usd = convert(divide(end * mid, SCALE, up), currency, fx, True, True)
        return staircase_tenths(tiers, start_usd, end_usd, up)

    def charge(up):
        size_usd = divide((slice_cost(*grow, up) + slice_cost(*close, up)) * multiplier_bps, 10_000, up)
        size_quote = convert(size_usd, currency, fx, False, True)
        return divide(mid * (minimum_bps + add_on), 10_000, up) + divide(size_quote * SCALE, quantity, up)

    bounded = closes and ceiling_bps is not None
    bound = mid * ceiling_bps // 10_000 if bounded else None
    truncated = charge(False)
    # A reversal over its ceiling is classified before the price check; a pure close is clamped first.
    over_ceiling = bounded and increases and truncated * 10_000 > mid * ceiling_bps
    checked = min(truncated, bound) if bounded and not increases else truncated
    if not over_ceiling and checked >= mid:
        raise ValueError("spread at this size reaches the price")
    value = charge(True)
    if bounded and increases and value * 10_000 > mid * ceiling_bps:
        raise CeilingRefusal("blended spread exceeds the close-spread ceiling")
    if bounded and not increases:
        value = min(value, bound)
    if not buy:
        value = min(value, mid - 1)
    return {"adjustment_raw": value, "reported_spread_bps": value * 10_000 // mid,
            "price_raw": mid + value if buy else mid - value, "quantity_raw": quantity}
