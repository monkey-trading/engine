<!-- prose-check -->
# Close-spread ceiling representation: a proposal

This page recommends an answer to each of the five open choices in how the engine represents the
close-spread ceilings, with its evidence. It is a proposal: the owner decides, and the ceilings'
design records the result.

The values are in [results/report.md](results/report.md). Every figure below traces to
`results/ceilings.json`, `reversal_blended_spread.csv` or `ceiling_effects.csv`.

| # | Choice | Recommendation |
|---|---|---|
| 1 | Registry or global | A per-market registry, kept apart from `MarketSpec` |
| 2 | Global `SetParams` | Clamp each close's charge to its market's ceiling, and do not reject against the strictest ceiling |
| 3 | Reversals | Reject a reversal whose blended spread exceeds the ceiling, and keep pure closes open |
| 4 | Rounding | Floor the adjustment to the exact limit, with no one-unit allowance |
| 5 | Listing without a ceiling | Reject it, with no fallback |

Choices 1 and 2 depend on each other, as the second section explains.

## 1. Per-market registry

The ceilings span 13 to 35 bps by class:

- FX, 13;
- indices, 13 to 15;
- commodities, 15 to 20;
- shares, 15 to 20;
- crypto, 30 to 35.

The ceilings differ because the genesis price rules do. The divergence limit is 5 bps for FX, 10 for
indices, commodities and shares, and 25 for crypto. A market's ceiling covers that limit plus a
one-second tail. One global value fails whichever way it is set:

- At the largest value, 35 bps, 16 of 37 markets exceed the limit of 30% of margin that closing may
  cost. They are every FX, index and commodity market, and BTC-USD and ETH-USD at their 1% margin.
  EUR-USD's minimum margin of 50 bps would pay 70% of itself to close.
- At the strictest value, 13 bps, 30 of 37 markets may charge less than they need to cover their
  reference risk.

The recommended representation:

- A list of `{ market_id, max_close_spread_bps }` in genesis. The engine stores it in its state
  apart from the market specification, so `UpsertMarket` cannot replace, erase or raise an entry.
  The calibrated values stay in `results/ceilings.csv`, and the protocol carries only the number.
- Genesis rejects a duplicate id, an id with no listed market and a listed market with no entry. It
  also rejects a value outside 0 to 9,999, which is an arithmetic limit and not an economic range.
- Genesis also rejects a value below the genesis parameters' largest close charge. That charge is
  the stress minimum plus the top toxicity add-on, 13 bps here. No launch close is therefore clamped
  by more than the rounding unit.
- At a ceiling equal to that charge, flooring the adjustment to the exact limit (choice 4) trims the
  unit that the engine's upward rounding adds. A launch close then pays one raw unit less. A ceiling
  strictly above the charge leaves launch closes untouched.
- A lower FX or index ceiling is possible under the clamp, which would then clamp closes at the top
  stress level. The floor is a choice that the owner may revisit, not a technical limit.
- Zero is a legal ceiling, and means free closes: no charge above zero meets it.
- An entry follows its market id. `UpsertMarket` must not change the `asset_class` or the
  `quote_currency` of an id that has an entry. The calibration is per instrument, so a different
  instrument is a new id with its own entry.
- Routine calendar corrections, price-rule edits and margin changes leave an entry alone. A
  price-rule or margin change does call for running this pipeline again before the next adoption.
- A ceiling that moves with volatility would be a limit that the operator could adjust. This
  proposal gives none. An automatic adjustment needs an explicit decision of its own.

## 2. Clamp, not reject

A pure close's charge is the stress minimum plus the toxicity add-on. It is therefore a function of
the global parameters alone, at most 13 bps on every market.

Rejecting a `SetParams` whose largest close charge exceeds the strictest ceiling would hold that sum
at 13 bps for every market, whatever the registry says. For pure closes, 30 of 37 markets would then
have headroom that they can never use: 17 to 22 bps for crypto, and up to 7 for shares and
commodities. The registry would still decide which reversals pass (choice 3), but it would add
nothing to what a close can be charged.

Clamping each close fill to `min(charge, ceiling)` at the pricing site keeps the per-market values
meaningful. It also makes the guarantee structural: every close pays at most its ceiling, whichever
command changed the parameters, stress levels, toxicity tiers or spread tiers. It needs no change to
what `SetParams` validates.

Nothing about launch behaviour changes but the rounding unit. No close pays above 13 bps at the
launch parameters, and every ceiling is at least 13. At a ceiling of 13 bps, though, flooring the
adjustment to the exact limit trims the engine's upward-rounding unit. A launch close then pays one
raw unit less than it does without the floor.

The cost is a change to the ceilings' development scenario. A signed `SetParams` that would raise a
close above its ceiling is accepted, instead of being rejected as `admin_rejected`. The close pays
the ceiling, and the fill records the charge actually paid.

If the owner wants the rejection, it is sound, and the registry still matters for reversals. With
every ceiling at 13 bps, the share of grid reversals rejected is 0%, 4.5% and 24.5% (calm, elevated,
top). With the registry, it is 0%, 1.1% and 13.1%.

The cap protects what the house forgoes only weakly. Consider a 5% gap on EUR-USD, with no house
capital. An uncapped close charge of 105 bps would cut the shortfall by a fifth to a third. That is
the price of the protection, and the ceiling is not a tool against gap risk
(`ceiling_effects.csv`).

## 3. Reversals: reject, and keep the pure close

A reversal fills at one blended price. The opening slice's size spread is divided over the whole
quantity, so it lands on the closing slice too.

The study took a grid of 6 position sizes and 4 opening fractions per market. The share of reversals
whose blended spread exceeds the market's ceiling is 0% at calm, 1.1% at the elevated stress level
and 13.1% at the top level. At the top level, it is 23% for shares, 3% for commodities, 2% for
indices, and 0% for FX and crypto. The grid is not a distribution of flow, but it shows that
rejection costs nothing in normal conditions.

The recommended rule has two steps. First, clamp the stress and toxicity part, which applies to
every fill. Then reject a reversal when that part plus the opening slice's size cost per unit
exceeds the ceiling.

A trader whose reversal is rejected can send the reduce-only close, which stays within the ceiling.
The trader can then open, which still pays its full size charge and passes the admission checks.
The protection therefore never traps a position that a person is present to close.

A working stop that triggers as a reversal has no such person. The engine cancels a triggered order
as `Unfillable` on any rejection but slippage. A rejected stop-and-reverse would therefore cancel,
and leave the position open.

The recommendation for a triggered order is to fill the closing slice and cancel the rest. That is a
small addition to the rejection. If the owner would rather not add it, splitting the reversal is the
alternative that handles the case naturally.

Splitting a reversal into a closing fill and an opening fill gives the same protection and keeps the
flip. It turns one order into two fills, though. That is a new event shape for the trading server's
history index, stream and markouts, to serve a case that arises mostly at the top stress level.

Clamping the blended spread instead would silently discard size spread that the house priced to
cover large openings. Rejection is the smallest exact change.

## 4. Rounding: floor to the exact limit

Charges round upward at nine decimals, so a close's adjustment can sit one raw unit above its
nominal bps. The exact check is `adjustment_raw * 10_000 <= index_raw * ceiling_bps`, in checked
wide arithmetic. Flooring the adjustment to `index_raw * ceiling_bps / 10_000` meets it exactly.

- A seeded search of 20,000 pure closes found at most 1 raw unit above the exact limit.
- The unit matters only at tiny prices. At an index of 0.65, one raw unit is 0.000015 bps. At an
  index of 777 raw units, it is 12.7 bps.
- Flooring makes a close free only below 770 raw units (7.7e-7), which no launch market approaches.
- On a fill that sits exactly at the ceiling, the house forgoes at most one raw unit of price per
  unit of quantity.

An allowance would need a tolerance in every test and proof, and an unscaled allowance of one unit
is huge at an index of one unit. The floor needs neither. The truncated `Fill.spread_bps` must not
be the checked quantity.

## 5. A listing with no ceiling: reject

The calibration forbids hiding missing evidence behind a uniform fallback, and the table shows that
no fallback is defensible. A single value of 35 bps is above the cost limit for 16 markets, and a
value of 13 bps is below the need of 30. A fallback by class would extend one asset class's evidence
to an instrument that was never calibrated. A `UpsertMarket` after genesis of an id with no entry is
therefore rejected.

That leaves a policy question that this research cannot answer: how an entry for a new market is
adopted. Letting the ordinary operator assign any new ceiling would reopen the power that the
operator's bounds limit.

One candidate is a signed command that carries the market id and its ceiling, after the notice
period that the other bounds use. The value would come from this pipeline, run on the new
instrument. The owner decides the signer, the notice and any limit before the ceilings are designed.

## Decisions for the owner

- Adopt or amend the objective: the floor of 13 bps, the limit of 30% of margin on what closing
  costs, the step of 5 bps and the tail statistic.
- The FX ceilings and the US500, US30 and UK100 ceilings sit at 26% of their 50-bp margin, because
  the launch close charge itself does. Consider a lower launch stress minimum for them.
- Adopt the per-market values, or ask for specific markets to wait for reference data at the horizon
  of execution. DE40 and UK100 are of low confidence.
- Decide the five choices above, and the path for a new market's entry.

## Development, migration and promotion

The development and Anvil configurations carry unequal, labelled test ceilings. They exercise these
cases:

- a clamped close under raised parameters;
- a rejected reversal, with a pure close still open;
- an `UpsertMarket` that tries to change an entry;
- a rejected unlisted market;
- a close at a tiny price.

Those values are fixtures, never calibrated estimates. The change ships as a new protocol version
with its own reference log, assigned when the change is built. The research changes no protocol, log
or configuration.
