<!-- prose-check -->
# Close-spread ceilings

For each market, the trading server caps the total spread that a trader pays to close a position. No
change that the operator makes to the trading settings can raise this cap. The cap is the market's
close-spread ceiling. This study asks how high each ceiling must be, so that the trading server can
charge for closing a position what the market's pricing risk justifies, and nothing more.

- [Terms](#terms)
- [Results](#results)
- [Method](#method)
- [Data and sources](#data-and-sources)
- [Limits](#limits)
- [Re-running](#re-running)

The study proposes a ceiling for each of the 34 launch markets. The launch genesis,
`config/production-genesis.toml`, is the configuration that the trading server starts from at
launch, and it carries every one of these ceilings. In basis points (bps), where one basis point is
one hundredth of one percent, the proposed ceilings are as follows:

- 30 to 35 bps on crypto;
- 17 bps on FX;
- 18 to 19 bps on indices;
- 23 bps on commodities;
- 23 to 27 bps on shares.

The measured pricing risk sets the ceilings of three markets, BTC-USD, ETH-USD and SOL-USD. The
other 31 markets have their ceiling at their floor. A market's floor is the most that the launch
settings can charge for closing a position in the market's first spread band, rounded up to a whole
basis point. [The floor](#the-floor) gives the detail. [results/report.md](results/report.md) gives
every market's figures.

## Terms

The page uses the following terms:

- The **engine** is the part of the trading server that applies the trading rules.
- The **house** is the account that takes the other side of every trade.
- The **index price** is the reference price that the engine takes from the venues' quotes. A **raw
  unit** is one billionth of a whole price unit, the precision of the engine's prices and amounts.
- A position's **notional** is its value at the index price. A position's **margin** is the
  collateral that it requires. The initial margin is what opening the position requires.
- The **size spread** rises in **spread bands** as a position's notional grows. Each band covers a
  range of notional and has its own rate. The first band covers the smallest notionals, from zero up
  to its upper limit.
- The engine's **stress levels** widen spreads in fast markets. This page calls them the calm, the
  elevated and the top level. Each level sets a **stress minimum**. The stress minimum is a number
  of basis points that the engine charges on every trade at that level, before any ceiling or
  rounding clamps the charge. Each level also sets a **size multiplier**, which multiplies the size
  spread.
- The **toxicity add-on** is an extra spread for an account whose trades are consistently followed
  by price moves in its favour.
- The study's **need** is the spread that the pricing risk of closing a position justifies.
  [The need](#the-need) gives its formula.

## Results

| Markets | Pricing-risk need | Ceiling | Set by | Share of the smallest initial margin |
| --- | ---: | ---: | --- | ---: |
| BTC-USD | 29.4 bps | 30 bps | Need | 30% |
| ETH-USD | 30.9 bps | 35 bps | Need | 35% |
| SOL-USD | 31.9 bps | 35 bps | Need | 3.5% |
| EUR-USD, GBP-USD, USD-JPY, AUD-USD | 6.6 to 6.8 bps | 17 bps | Floor | 34% |
| US500, US30 | 12.7 to 12.8 bps | 18 bps | Floor | 36% |
| US100, JP225 | 13.2 bps | 19 bps | Floor | 38% |
| XAU-USD, XAG-USD, WTI | 13.5 to 16.8 bps | 23 bps | Floor | 23% |
| AMD, AVGO, LLY, NVDA, ORCL, TSLA | 15.8 to 18.3 bps | 27 bps | Floor | 2.7% |
| The other 14 shares | 13.7 to 16.1 bps | 23 bps | Floor | 2.3% |

The ceilings differ by asset class mainly because the launch price rules allow the venues' quotes to
differ by different amounts. The divergence limit is 5 bps on FX, 10 bps on indices, commodities and
shares, and 25 bps on crypto. Volatility matters much less. Doubling the volatility input raises 3
of the 34 ceilings, by at most 5 bps, and the floor absorbs the change in the other 31.

### Validation

The study fixes its method on the first 78 weeks of data, and tests it on the last 24 weeks. A
ceiling fitted on the first 78 weeks alone is fitted to the upper end of that sample's bootstrap
interval. For every market, it is at or above the need that the last 24 weeks' 99th percentile of
hourly moves gives.

In individual validation hours, the need can exceed that calibration-only ceiling. BTC-USD's need
exceeds it most often, in at most 0.2% of validation hours. The proposed ceiling uses the tails of
both samples, whichever is larger. The validation sample therefore does not test the proposed
ceiling independently.

### Cost to the trader

The study's objective keeps each ceiling within 30% of the market's smallest initial margin. The 30%
limit is an assumption of the study, not a rule of the engine. Every proposed ceiling is at most 38%
of that margin.

ETH-USD exceeds the 30% limit at 35%, because its need sets its ceiling. FX, at 34%, and the
indices, at 36% to 38%, exceed it because their floors set their ceilings. A floor is the launch
settings' own charge for closing a first-band position at the top stress level. The engine rejects a
ceiling below that charge. Only lower launch spreads or stress minimums could therefore bring those
markets within the limit.

### Price gaps

A price jump over a gap, a market closure or a futures roll is not a spread. Such a jump changes a
position's profit or loss at once, and can take the position past its close-out level.
`results/ceiling_effects.csv` shows that a higher spread on closing cannot cover the loss that such
a jump leaves.

Consider a 5% gap on EUR-USD, with no house capital. Compared with the charge at the ceiling, an
uncapped charge of 105 bps for closing cuts the house's shortfall by a fifth to a third. The trader
pays about six times as much as at the ceiling.

The engine's stress levels already widen spreads during fast moves. The study does not propose a
ceiling that moves with volatility. Such a ceiling would be a limit that the operator could adjust,
and a ceiling exists to be a limit that the operator cannot raise.

### How the engine applies a ceiling

The engine applies the representation that [the proposal](ceiling-representation-proposal.md)
recommends:

- The engine keeps the ceilings in a registry of their own, apart from each market's listing.
  Relisting a market can therefore neither replace nor raise its ceiling.
- When the charge for closing a position would exceed the ceiling, the engine charges the ceiling
  instead, rounded down to a whole raw unit. The engine applies this clamp before it checks that
  the spread stays below the price. Closing a position therefore always has a price.
- The engine rejects a trade that reverses a position when the trade's blended spread exceeds the
  ceiling. The blended spread covers the part that closes and the part that opens. Closing the
  position on its own stays possible.
- The engine rejects a ceiling below the market's launch charge for closing. After launch, a ceiling
  can only be lowered. A lower ceiling takes effect only through a signed adoption, or a passed
  vote, that the log records at least seven days before it applies.

The study priced a grid of reversals for each market and stress level. A reversal closes a position
and opens one in the opposite direction. The grid's reversals close a long position and open a short
one. The grid has 6 position sizes and 4 sizes of the new short position, at 10%, 50%, 100% and 200%
of the closed position.

The engine would reject none of those reversals at the calm level, 0.7% at the elevated level and
34.8% at the top level. By asset class at the top level, it would reject 21% on commodities, 7% on
crypto, 54% on shares, none on FX and 4% on indices.

For closing the same positions outright at the proposed ceilings, the charge exceeds the ceiling in
none of the cases at the calm and elevated levels. At the top level, it exceeds the ceiling in 31.4%
of the cases, and the trader pays the ceiling instead. The grid is not a distribution of real
trades.

Suppose instead that every ceiling sat at its market's floor. The engine would then reject 0.0% of
the reversals at the calm level, 0.7% at the elevated level and 37.0% at the top level.

A single ceiling for every market would not work. That ceiling would have to be at least 35 bps. A
single ceiling of 35 bps would put 13 of the 34 markets above the 30% limit, and cost up to 70% of a
market's margin. A single ceiling of 17 bps, the strictest value, would sit below the need of 30
markets.

The rounding of the clamp is small. At an index price of 0.65 units, one raw unit is 0.000015 bp. A
seeded search of 20,000 positions closed outright found the engine's rounded-up charge at most 1 raw
unit above the exact charge. At the strictest ceiling, 17 bps, rounding the ceiling's charge down to
a whole raw unit makes closing free only below an index of 589 raw units. `rounding` in
`results/ceilings.json` gives the detail.

## Method

The study reads a pinned inventory of the launch genesis in the repository, checked against the
inventory's recorded digest `INVENTORY_SHA256`, and prices reversals as protocol version V52 does. A
protocol version is a numbered set of the engine's rules
([version list](../../crates/core/src/protocol/versions.rs)).

### The need

To close a position, a trader pays the stress minimum, the account's toxicity add-on, and the size
spread on the part that closes. A close-out does not pay the toxicity add-on. The stress minimum and
the add-on cover the risk that the reference price is stale, or differs from the true price, when a
trader closes a position.

The launch price rules limit that risk for each market. A venue's quote may be up to `max_age_ms`
old, the maximum quote age in milliseconds. The quotes from which the engine takes the median may
differ by up to `max_divergence_bps`. The study therefore sets:

```
need    = (max_divergence_bps + 1) + hourly tail move * sqrt(max_age_ms / 1 hour)
floor   = the market's launch close charge in tenths of a bp, rounded up to a whole bp
ceiling = need rounded up to a multiple of 5 bps, never below the floor
```

The divergence limit counts whole basis points. `compute_index` truncates the spread between the
venues' quotes before comparing it with `max_divergence_bps`. A market limited to 10 bps therefore
admits quotes 10.9 bps apart, and the need adds one basis point to the limit.

The tail move comes from each bar's move, from the bar's open to its close. The study takes the
hourly 99th percentile of that move in the calibration sample. It then takes the upper end of a
weekly block-bootstrap interval around that percentile, with 200 resamples. A weekly block bootstrap
resamples whole weeks, so it keeps the hours of a week together.

The move from the previous bar's close to the bar's open carries session gaps. The study leaves that
move out, and reports it separately.

The study scales the hourly move to the one-second quote age by the square root of time, which no
hourly data can test. The square root of one second over one hour is 1/60, so the tail move adds
little.

### The floor

The floor is the launch charge for closing, below which the engine rejects a ceiling. The charge is
the sum of three parts, in tenths of a basis point:

- the widest stress minimum in the launch genesis, 10 bps;
- the top toxicity add-on in the launch genesis, 5 bps;
- the market's first spread band at the widest size multiplier, 4 times.

EUR-USD's first band of 0.4 bps adds 1.6 bps, for a charge of 16.6 bps and a floor of 17 bps. A
first band of 2 bps adds 8 bps, for a floor of 23 bps.

The engine compares `ceiling_bps * 10` with the charge in tenths of a basis point. The floor is
therefore the charge rounded up to a whole basis point. A ceiling at its floor is at least the exact
charge for closing a first-band position at the launch settings. When such a position is closed, the
clamp removes at most what the engine's upward rounding adds.

A larger position pays a higher band's rate when it is closed. Its charge can exceed the ceiling,
which then clamps the charge.

### The split and its uncertainty

The study splits the data in time before any selection. The first 78 weeks, from 28 October 2024 to
27 April 2026, are for calibration. The last 24 weeks, to 12 October 2026, are for validation.

The weekly bootstrap describes the sensitivity of the estimate to sampling, assuming each week is
drawn from the same distribution. It does not cover error in the proxy data, missing feeds or tails
that the sample has not seen.

### The pricing model and its agreement with the engine

The study prices closing and reversing positions with two models in `execution.py`.

`adjustment` models the engine's pricing as it stood at commit
[41a9ef4a52cb26ac592c5a0e372f610d8d1ba067](https://github.com/monkey-trading/engine/commit/41a9ef4a52cb26ac592c5a0e372f610d8d1ba067).
That pricing applies through protocol version V51. The rounding evidence uses this model.

- A trade that only reduces a position pays no size spread. It pays the stress minimum plus the
  account's toxicity add-on, and a close-out does not pay the add-on.
- A reversal also pays the size spread on the part that opens. That cost is divided over the whole
  quantity traded. The stress level's size multiplier applies only to the size spread on the
  quantity that opens the opposite position.
- Bands are in whole basis points. The model leaves out the ceilings themselves.

`adjustment_v52` models the pricing of protocol version V52, which the reversal grid uses.

- Bands are in tenths of a basis point. The part that closes a position pays through the same bands
  as the part that grows one. The closing part pays over the notional that it closes, from the
  position's size down to what is left.
- Each band's charge rounds on its own. The costs of the closing and opening parts are summed and
  multiplied once by the stress level's size multiplier. The result is divided by the quantity
  traded, which gives the spread for each unit traded.
- The charge for closing a position outright is clamped to its ceiling before the check that the
  spread stays under the price. Closing a position therefore always has a price.
- A reversal whose blended charge exceeds the ceiling is rejected, even when that charge reaches the
  price.

Two fixture files compare the models with the engine's own fills, through `Engine::apply`.

`fixtures/engine-v17.json` holds 13 vectors that compare `adjustment` with fills at protocol
versions V17 and V21. They include reversals across bounded size-spread bands in US dollars and
euros, and a reduce-only clamp. They also include quotes in euros and yen, an index of one raw unit,
and a close-out gap that creates bad debt.

`fixtures/engine-v52.json` holds 26 vectors that compare `adjustment_v52` with fills at protocol
version V52, through the order path with account screening. A listed market's bands and stress
settings change only after notice. Each vector therefore sets its settings, listing and ceiling
before the activation of protocol version V52.

The V52 vectors cover these cases:

- partial closing of positions in every band, at the calm, elevated and top stress levels;
- reversals within and over the ceiling, including one whose blended charge reaches the price;
- a reduce-only clamp, and positions closed outright whose unclamped charge reaches the price;
- close-outs with and without bad debt;
- quotes in euros and yen, with bands below one basis point;
- bands listed in whole basis points before the activation of protocol version V52;
- adding to a position, which no ceiling limits.

The final vector in the file closes a position at an index of so few raw units that the clamp rounds
the charge down to zero.

The Python tests and `crates/core/tests/close_spread_calibration.rs` both read these files. The
files are research fixtures, kept apart from the protocol's reference logs.

Charges round up at nine decimal places. A price adjustment is the amount by which the spread moves
a trade's price away from the index. A sell's adjustment is at most the index less one raw unit, so
a sell's price is never below one raw unit. `Fill.spread_bps` reports the spread in whole basis
points. It discards any fraction of a basis point, so checking it alone can miss an excess of a
fraction of a basis point. A ceiling must therefore limit the price adjustment in raw units.

### The gap sweep

`sweep.py` starts from two opposite positions that are already open, in separate accounts. It moves
the price by one jump that no quote shows, and then closes both positions. It sweeps candidate
charges for closing from 0 to 100 bps (`results/conditional_gap_sweep.csv.gz`). Each winning trade
pays the genesis's base profit fee.

`results/ceiling_effects.csv` gives these figures in a 5% gap, at each market's ceiling and with no
cap:

- the trader's cost, in basis points, in dollars and as a share of margin;
- the house's bad debt and cash shortfall.

## Data and sources

- **Prices.** The study uses the hourly grid of the [cap calibration](../cap-calibration/README.md),
  from 28 October 2024 to 12 October 2026 UTC, 102 whole weeks. The grid is a transformed proxy.
  It sets selected gaps between bars, and presumed contract-roll gaps, to zero. It includes the
  overnight moves of cash indices in the following bars' movement, rather than as gaps.
- **Markets in the grid.** The grid also holds DE40, UK100 and Brent. The launch genesis does not
  list them, and the study reads only the launch markets.
- **Crypto.** Crypto prices come from Binance's USDT spot markets. They are not a reference price
  from several venues in US dollars.
- **FX, indices, commodities and shares.** These prices come from Yahoo Finance. Indices and
  commodities are priced from front-month futures, such as `ES=F` for US500. Those prices lack
  contract identifiers, and a record of rolls and corporate actions.
- **The launch settings.** The study reads `config/production-genesis.toml` through a pinned
  inventory, a fixed list of its parameters and of each market's margins, spreads and price rules.
  The inventory leaves out calendars, contract rolls and financing.

`run.py` hashes its inputs. It stops when the inventory or the hourly grid differs from the recorded
digest. A change to a rule that the study reads therefore shows as a failed run, until the digest is
updated.

The raw pulls, and the original acquisition scripts, are not committed.
[The source audit](source-audit.md) lists the providers, dates, time zones, checksums and licensing
of each source, and what is missing.

`observations.py` audits one retained response without network access:

```shell
python -I research/close-spread-calibration/observations.py <manifest> <body>
```

`<body>` is the response's bytes as retrieved, and `<manifest>` is the JSON file that describes
them. The manifest records these values:

- the exact HTTPS URL;
- the UTC start and end of the retrieval;
- the status, and flags for complete and truncated bodies;
- the byte count and the SHA-256 hash;
- the origin, and an explicit provider format.

The script never uses Coinbase's trade timestamps, or Kraken's book timestamps, as the time at which
the data arrived at the collector. Data from Dukascopy also requires an explicit verified price
scale, a UTC hour anchor and decompression limits.

The command needs a response retained during acquisition, which the repository does not hold. For a
complete input, it prints JSON with `"status": "decoded"` and the observations, and exits with
status 0. When an input is incomplete, the script produces no observations and exits with status 2.
The script never fills forward, suppresses a gap or salvages part of a batch.

## Limits

- The data has no simultaneous quotes from independent venues, and no quote ages. The study
  therefore does not measure how stale or divergent the reference price is. The quote-age and
  divergence limits in the launch genesis stand in for those measurements.
- That missing measurement is the main gap in the evidence. It is the reason that no market's
  confidence in [results/report.md](results/report.md) is above moderate.
- Scaling hourly moves to one second by the square root of time is an assumption that hourly data
  cannot test.
- The sweep assumes two positions that are already open, and one price jump. Each position is
  margined on its own. The sweep does not simulate order admission or margin shared across
  positions, and its counts of scenarios are not probabilities.
- The sweep charges every winning trade the genesis's base profit fee of 10%. The engine charges
  more on a position held for less than 15 minutes. The sweep's positions are held across the gap
  for longer than that.
- A position held for less than 15 minutes pays a higher fee, which leaves the house a smaller
  shortfall than the sweep shows.
- At volume tiers 2 and 3, the engine takes 10% and 20% off the base fee on a position held for 15
  minutes or more. This discount leaves the house a slightly larger shortfall than the sweep shows.
- The fee curve and the toxicity score's markout floors are in the pinned inventory, but no ceiling
  depends on them.
- The study gives every market's first band the range of notional that it has at volume tier 2.
  Tiers 0 and 1 have a narrower first band, so more of their positions reach a higher band when they
  are closed. Tier 3 has a wider first band, so fewer of its positions do.
- `reversal_summary`, a section of `results/ceilings.json`, counts the positions whose charge for
  closing exceeds the ceiling. That count is therefore tier 2's. No ceiling or floor depends on the
  band's range, because the floor uses only the first band's rate.
- The sweep margins each position at its market's normal margin across every gap. The engine does
  the same, because no launch market carries a weekend margin. A gap across a weekend therefore
  leaves the house as much bad debt as the sweep shows.
- The house-loss trigger moves a market to the top stress level, level 2, sooner than the other
  triggers would. It changes no stress level's spread, so the floor's widest stress minimum is
  unaffected.
- Each volume tier's margin floor raises the initial requirement for opening a position. It changes
  no spread on closing and no close-out level, so the sweep's results hold under it. Both the
  trigger and the margin floors are in the pinned inventory. No result of the study changes with
  either setting.
- No historical calibration guarantees future outcomes. A market with too thin a sample, or no
  bootstrap interval, would be blocked. The study would then propose no ceiling for that market, and
  would not borrow a value from another market. No market is blocked in this sample.
- A change to a price rule, a margin band or the hourly grid makes the results stale until the study
  is re-run.

## Re-running

The scripts need Python 3.12 or newer, and the exact dependencies in `requirements.txt`. The
engine's test needs the latest stable Rust toolchain, as the [root README](../../README.md)
describes.

From the repository root, create a virtual environment outside the repository, install the
requirements, and run the study:

```shell
python3 -m venv ../close-spread-venv
. ../close-spread-venv/bin/activate
pip install -r research/close-spread-calibration/requirements.txt
python -I research/close-spread-calibration/run.py        # inventory, hourly statistics, gap sweep
python -I research/close-spread-calibration/calibrate.py  # ceilings, reversals, rounding, effects
python -I research/close-spread-calibration/report.py     # report.md and figures
python -I -m unittest discover -s research/close-spread-calibration/tests
cargo test -p engine-core --test close_spread_calibration --locked
```

The three Python scripts take about ten seconds together and need no network. They rewrite the
study's outputs under `results/` with the same contents. The unit tests and the engine's test then
pass.

The simulation seed is fixed at 147, and the outputs are deterministic. A second run changes no
committed file.

`run.py` records `INVENTORY_SHA256`, the digest of the parameters and of each market's margins,
spreads and price rules in `config/production-genesis.toml`. `run.py` stops when those fields differ
from the digest. A later genesis change to those fields needs a re-run and a new digest.
`calibrate.py` and `report.py` read the committed statistics and reproduce the committed results.
