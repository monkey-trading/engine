<!-- prose-check -->
# Close-spread ceiling representation: a proposal

A market's close-spread ceiling is the most that the engine may charge, in basis points of the
index price, when a trader closes a position. This page is the proposal, as it was put to the owner,
for how the engine should store and apply those ceilings. It answers five choices, with the evidence
for each.

The engine applies the five choices that this proposal recommends. It adopts a new market's ceiling
through a signed instruction or a passed vote. The log records that instruction at least seven days
before the ceiling takes effect.

Some of the engine's rules differ from the proposal's. For example, its floor for a ceiling also
counts the first spread band, so it rejects a ceiling of zero.
[How the engine applies a ceiling](README.md#how-the-engine-applies-a-ceiling) gives its rules.

The figures here come from the calibration that the proposal was written against. That calibration
had 37 launch markets and a lowest ceiling of 13 bps. Every launch figure on this page, such as a
launch charge or a launch parameter, is that calibration's and not today's. The current ceilings,
recomputed for the current launch parameters, are in [results/report.md](results/report.md).

Every figure below traces to `results/ceilings.json`, `results/reversal_blended_spread.csv` or
`results/ceiling_effects.csv`, as that calibration wrote them. The repository holds them as
[the calibration's results](https://github.com/monkey-trading/engine/tree/100230fd07a562dd8354e4397fb5e357e8d59d76/research/close-spread-calibration/results)
of 3 November 2026.

## Terms

The page uses these terms, beside those of the study's [README](README.md#terms):

- **Basis points (bps)** are hundredths of a percent.
- **The log** is the trading server's public record of every instruction that it processes, and
  **the stream** is its live feed of events.
- **Genesis** is the configuration that a new log starts from, at launch.
- **`MarketSpec`** is a market's listing: its symbol, asset class, quote currency, price rules and
  margins. **`UpsertMarket`** is the operator's instruction that lists a market, or relists it with
  a new `MarketSpec`.
- **`SetParams`** is the operator's instruction that changes the global trading parameters, such as
  the stress levels and toxicity tiers.
- **The opening slice** of a trade is the part that opens a position, and the closing slice is the
  part that closes one. A trade that reverses a position has both.
- **Reference risk** is the pricing risk of closing a position, which a market's ceiling must cover.
- **The one-second tail** is how far the index can move in one second, at a high percentile.

## The five choices

| # | Choice | Recommendation |
|---|---|---|
| 1 | Registry or global | A per-market registry, kept apart from `MarketSpec` |
| 2 | Global `SetParams` | Clamp each charge for closing a position to its market's ceiling, and do not reject a `SetParams` against the strictest ceiling |
| 3 | Reversals | Reject a trade that reverses a position when its blended spread exceeds the ceiling, and still accept trades that only close a position |
| 4 | Rounding | Floor the adjustment to the exact limit, with no allowance of one unit |
| 5 | Listing without a ceiling | Reject it, with no fallback |

Choices 1 and 2 depend on each other, as [section 2](#2-clamp-not-reject) explains.

## 1. Per-market registry

The proposed ceilings span 13 to 35 bps by class:

| Asset class | Proposed ceiling (bps) |
|---|---|
| FX | 13 |
| Indices | 13 to 15 |
| Commodities | 15 to 20 |
| Shares | 15 to 20 |
| Crypto | 30 to 35 |

The ceilings differ because the genesis price rules do. The divergence limit, the most by which the
venues' quotes may differ, is 5 bps for FX, 10 for indices, commodities and shares, and 25 for
crypto. A market's ceiling covers that limit plus the one-second tail.

The calibration's objective aims to keep each ceiling within 30% of the market's minimum margin,
which this page calls the 30% limit. A ceiling set to cover a market's reference risk can exceed
that target. One global value fails whichever way it is set:

- At the largest value, 35 bps, closing a position would cost more than 30% of margin on 16 of 37
  markets. Those are every FX, index and commodity market, and BTC-USD and ETH-USD at their 1%
  margin. On EUR-USD, whose minimum margin is 50 bps, closing would cost 70% of that margin.
- At the strictest value, 13 bps, 30 of 37 markets may charge less than their reference risk needs.

The recommended representation has these parts:

- Genesis carries a list of `{ market_id, max_close_spread_bps }` entries. The engine stores it in
  its state apart from `MarketSpec`, so `UpsertMarket` cannot replace, erase or raise an entry. The
  calibrated values stay in `results/ceilings.csv`, and the protocol carries only the number.
- Genesis rejects a duplicate id, an id with no listed market and a listed market with no entry. It
  also rejects a ceiling outside 0 to 9,999 bps, which is an arithmetic limit and not an economic
  range.
- Genesis also rejects a value below the genesis parameters' largest charge for closing a position.
  That charge is the stress minimum plus the top toxicity add-on, 13 bps here. No charge for closing
  a position at launch is therefore clamped by more than the rounding unit.
- At a ceiling equal to that charge, flooring the adjustment to the exact limit (choice 4) trims the
  unit that the engine's upward rounding adds. Closing a position at launch then costs one raw unit
  less. A ceiling strictly above the charge leaves the launch charge for closing untouched.
- A lower FX or index ceiling is possible under the clamp. Such a ceiling would then clamp charges
  for closing at the top stress level. The floor of 13 bps on ceilings is a choice that the owner
  may revisit, not a technical limit.
- Zero is a legal ceiling, and makes closing free. No charge above zero meets it.
- An entry follows its market id. `UpsertMarket` must not change the `asset_class` or the
  `quote_currency` of an id that has an entry. The calibration is per instrument, so a different
  instrument is a new id with its own entry.
- Routine calendar corrections, price-rule edits and margin changes leave an entry alone. A
  price-rule or margin change does call for running this study's calibration again before the next
  adoption.
- A ceiling that moves with volatility would be a limit that the operator could adjust. This
  proposal gives none. An automatic adjustment needs an explicit decision of its own.

## 2. Clamp, not reject

Under the pricing that the calibration modelled, a trader who only closes a position pays no size
spread, and is charged the stress minimum plus the toxicity add-on. That charge is therefore a
function of the global parameters alone, at most 13 bps on every market.

Rejecting a `SetParams` whose largest charge for closing exceeds the strictest ceiling would hold
that sum at 13 bps for every market, whatever the registry says. For trades that only close a
position, 30 of 37 markets would then have headroom that they can never use. That headroom is 17 to
22 bps for crypto, and up to 7 for shares and commodities.

The registry would still decide which reversing trades pass (choice 3). It would not change the most
that a trade that only closes a position can be charged.

Clamping each closing fill's charge to `min(charge, ceiling)`, where the engine prices the trade,
keeps the per-market values meaningful. The clamp turns the ceiling into a guarantee, because
closing a position never costs a trader more than its market's ceiling. That holds whichever
instruction changed the parameters, stress levels, toxicity tiers or spread tiers. The clamp needs
no change to what `SetParams` validates.

Nothing about launch behaviour changes but the rounding unit. No charge for closing a position at
the launch parameters is above 13 bps, and every ceiling is at least 13. At a ceiling of 13 bps,
though, flooring the adjustment to the exact limit trims the engine's upward-rounding unit. Closing
a position at launch then costs one raw unit less than it does without the floor.

The cost is a change in how the engine handles a `SetParams` that would raise a charge for closing
above a ceiling. Such a signed `SetParams` is accepted, instead of being rejected as
`admin_rejected`. The trader pays the ceiling, and the fill records the charge actually paid.

If the owner wants the rejection, the rejection is sound. The registry still matters for reversing
trades. The study priced a grid of reversing trades for each market, with 6 position sizes and 4
opening fractions. An opening fraction is the size of the new opposite position as a share of the
closed one. The grid is not a distribution of flow. This table gives the share of the grid's
reversing trades that a ceiling rejects:

| Stress level | Every ceiling at 13 bps | With the registry |
|---|---|---|
| Calm | 0% | 0% |
| Elevated | 4.5% | 1.1% |
| Top | 24.5% | 13.1% |

An uncapped charge for closing would protect the house only weakly against a gap. Consider a 5% gap
on EUR-USD, with no house capital. An uncapped charge of 105 bps would cut the house's shortfall by
only a fifth to a third. That part of the shortfall is what the ceiling costs the house, and the
ceiling is not a tool against gap risk (`results/ceiling_effects.csv`).

## 3. Reversals: reject, and still allow closing

A trade that reverses a position fills at one blended price. The opening slice's size spread is
divided over the whole quantity, so it lands on the closing slice too.

On the grid, the share of reversing trades whose blended spread exceeds the market's ceiling is 0%
at the calm level. It is 1.1% at the elevated stress level and 13.1% at the top level. At the top
level, it is 23% for shares, 3% for commodities, 2% for indices, and 0% for FX and crypto. Rejection
therefore costs nothing at the calm level, which covers normal conditions.

The recommended rule has two steps. First, clamp the stress and toxicity part, which applies to
every fill. Then reject a reversing trade when that part plus the opening slice's size cost per unit
exceeds the ceiling.

A trader whose reversing trade is rejected can send the reduce-only order that closes the position,
which stays within the ceiling. The trader can then send an order that opens the new position. The
trader pays that order's full size charge, and the order must pass the margin and risk checks that
every new position meets. The protection therefore never traps a position that a person is present
to close.

A stop-and-reverse order can trigger while the trader is away, and nobody is then present to send
the two orders. Without a rule for triggered orders, the engine would cancel a triggered order as
`Unfillable` when it is rejected. A rejected stop-and-reverse order would therefore cancel, and
leave the position open. The one exception is a rejection for slippage, which leaves the order
working.

The recommendation for a triggered order is to fill the closing slice and cancel the rest. That is a
small addition to the rejection. If the owner would rather not add it, splitting the reversing trade
is the alternative that handles the case naturally.

Splitting a reversing trade into a closing fill and an opening fill gives the same protection, and
still reverses the position. It turns one order into two fills, though. The account history, the
stream and the markouts would each have to handle that second fill, to serve a case that arises
mostly at the top stress level. A markout measures how far the index moves after a fill.

Clamping the blended spread instead would silently discard size spread that the house priced to
cover large openings. Rejection is the smallest exact change.

## 4. Rounding: floor to the exact limit

Charges round upward at nine decimals. The price adjustment for closing a position can therefore
exceed, by one raw price unit, the exact adjustment that its rate in basis points implies.
`adjustment_raw` is the charge's adjustment to the price, and `index_raw` is the index, both in raw
units. `ceiling_bps` is the market's ceiling in whole basis points. The exact check is this:

```text
adjustment_raw * 10_000 <= index_raw * ceiling_bps
```

The check needs integers wide enough for the products, with a check for overflow. Flooring the
adjustment to `index_raw * ceiling_bps / 10_000` meets the check exactly.

- A seeded search of 20,000 trades that only close a position found at most 1 raw unit above the
  exact limit.
- The unit matters only at tiny prices. At an index of 0.65, one raw unit is 0.000015 bps. At an
  index of 777 raw units, it is 12.7 bps.
- Flooring makes closing free only below 770 raw units (7.7e-7), which no launch market approaches.
- On a fill that sits exactly at the ceiling, the house forgoes at most one raw unit of price per
  unit of quantity.

An allowance would need a tolerance in every test and proof, and an unscaled allowance of one unit
is huge at an index of one unit. Flooring meets the exact limit with no tolerance and no allowance.
A fill reports its spread in `Fill.spread_bps`, truncated to a whole value, so that field must not
be the quantity checked.

## 5. A listing with no ceiling: reject

The calibration's requirements forbid hiding missing evidence behind a uniform fallback. The figures
in section 1 show that no fallback is defensible. A single value of 35 bps breaks the 30% limit for
16 markets. A value of 13 bps is below the need of 30 markets.

A fallback by class would extend one asset class's evidence to an instrument that was never
calibrated. After genesis, the engine therefore rejects an `UpsertMarket` instruction for an id
with no entry.

That leaves a policy question that this research cannot answer. The question is how an entry for a
new market is adopted. Letting the operator assign any new ceiling would let it raise what closing a
position costs, which the limits on the operator's powers prevent.

One candidate is a signed instruction that carries the market id and its ceiling, after the notice
period that the operator's other limits use. The value would come from this study's calibration, run
on the new instrument. The proposal leaves the owner to decide who may sign the adoption. It also
leaves the owner to set the notice and any limit on the ceiling.

## Decisions for the owner

The proposal put these decisions to the owner:

- Adopt or amend the objective. Its parts are the floor of 13 bps, the 30% limit, the step of 5 bps
  and the tail statistic. A market's ceiling is its need, rounded up to a multiple of the step and
  never below the floor. The tail statistic is the upper end of a bootstrap interval around the
  hourly 99th percentile move, as [the README's method](README.md#the-need) describes.
- The FX ceilings and the US500, US30 and UK100 ceilings sit at 26% of their margin of 50 bps,
  because the launch charge for closing itself does. Consider a lower launch stress minimum for
  them.
- Adopt the per-market values, or ask for specific markets to wait for reference-price data measured
  over the closing trade's execution horizon. DE40 and UK100 are of low confidence.
- Decide the five choices above, and the path for a new market's entry. The engine applies both, as
  the top of this page describes.

## Development, migration and promotion

Anvil is a local test chain. The development configuration carries unequal, labelled test ceilings,
and the configuration for Anvil carries labelled ones. They exercise these cases:

- a clamped charge for closing under raised parameters;
- a rejected reversing trade, after which a trade that only closes the position is still accepted;
- an `UpsertMarket` that tries to change an entry;
- a rejected unlisted market;
- closing a position at a tiny price.

Those values are fixtures, never calibrated estimates. The engine applies the representation under a
protocol version of its own, with its own reference log. The research itself changes no protocol,
log or configuration.
