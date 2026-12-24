<!-- prose-check -->
# Launch exposure caps

This study sets the house's exposure caps for the 34 launch markets, at the pricing that ships. The
house is the engine's own account, which takes the other side of every client trade. A market's
exposure cap limits the net position that the house may hold against its clients in that market.
The total cap limits the house's net positions across all markets added together, whatever their
direction.

Each cap is the larger of a share of the house's net asset value (NAV) and a dollar floor, so that
trading can start from a house with no capital. The study answers four questions:

- how large each market's floor should be;
- how large the total floor should be;
- at what share of its cap a market's stress level 1 should start to widen spreads;
- how much margin discount each volume tier can carry.

The answer for the discount is in [Margin discounts by tier](#margin-discounts-by-tier). Discounts
of 10% and 20% hold against the floors, the retained NAV and the level 2 loss trigger. The pairs
opened ahead of a crash set the limit.

The launch values are the study's proposal, rounded to three figures. The floors are these, $244M in
all:

- $31.6M on BTC-USD;
- $17.8M on ETH-USD, US500 and US100;
- $10M on the other FX, index and commodity markets;
- $5.62M on SOL-USD;
- $3.16M on each share.

The total floor is $61M. Stress level 1 fires when the house's net position in a market reaches 80%
of the market's cap.

The study uses the [cap calibration](../cap-calibration/README.md)'s client flow. On that flow, no
set of floors from $100k to $30M a market puts house NAV or house cash below zero in any of 2,000
paths. That is because every trade that opens a position pays its spread to the house as it is
executed.

The floors therefore trade refused orders against the exposure that the house carries with no
capital behind it. The launch floors are the least that serve every market's flow, and refuse 0.1%
to 0.3% of directional notional over 90 days.

A pair of opposite positions in two accounts leaves the house's net exposure unchanged, so no cap
limits it. The study measures two such attacks. At 1% margin on BTC-USD and ETH-USD, some pairs are
opened ahead of a move that the operator leaves unpriced. Those pairs take $12.9M of house loss over
the four stress hours of 10 October 2025.

Pairs held across weekends pay at the market's own leverage on WTI, Japan 225, silver and US
Tech 100. The study proposes weekend margins that stop them: 7.5% on WTI, 1.5% on Japan 225 and
silver, and 1% on US Tech 100. Launch keeps every market's margin constant instead, with no weekend
margin, so the house carries the gap risk of these pairs.

Rates are given in basis points (bps). One basis point is one hundredth of one percent, so a
utilisation level of 8000 bps is 80% of the cap.

- [Results](#results)
  - [The launch values](#the-launch-values)
  - [Floors](#floors)
  - [The total floor](#the-total-floor)
  - [Floors on target flow](#floors-on-target-flow)
  - [Floors under the main sensitivities](#floors-under-the-main-sensitivities)
  - [Utilisation levels](#utilisation-levels)
  - [Retained NAV and the honest share](#retained-nav-and-the-honest-share)
  - [Paired positions across unpriced moves](#paired-positions-across-unpriced-moves)
  - [Paired positions across session gaps](#paired-positions-across-session-gaps)
- [Margin discounts by tier](#margin-discounts-by-tier)
- [Method](#method)
- [Data and sources](#data-and-sources)
- [Limits](#limits)
- [Re-running](#re-running)

## Results

Every stage runs at both ends of the volume-tier range. At tier 0, every account is a new wallet,
which pays the most spread and fee per unit of notional and takes at most 20x. At tier 3, every
account pays the least and takes the market's own leverage. A set of values meets a target only if
it meets it at both ends. [Method](#method) explains why.

### The launch values

| Setting | Launch value |
|---|---|
| `house_cap_floor` on BTC-USD | $31.6M |
| `house_cap_floor` on ETH-USD, US500 and US100 | $17.8M |
| `house_cap_floor` on EUR-USD, GBP-USD, USD-JPY, AUD-USD, US30, JP225, XAU-USD, XAG-USD and WTI | $10M |
| `house_cap_floor` on SOL-USD | $5.62M |
| `house_cap_floor` on each of the 20 shares | $3.16M |
| The sum of the market floors | $244M |
| `house_total_cap_floor` | $61M |
| Level 1 `utilisation_bps` | 8000 |
| Level 2 `utilisation_bps` | 9500 |
| Weekend margin | None, where the study proposes 7.5% on WTI, 1.5% on JP225 and XAG-USD, 1% on US100 |
| House capital at launch | None |

The study's floors are values of the cap calibration's floor grid, which the launch values round to
three figures. `config/production-genesis.toml` holds each of these values.
[`results/proposal.toml`](results/proposal.toml) holds the proposed floors and levels in the
genesis's fields, and [`results/report.md`](results/report.md) holds every stage's tables.

### Floors

The study repeats the cap calibration's per-market sweep and joint run at each end of the tier
range. Each run takes 2,000 paths of 90 days, from a house with no capital, with seed 1, on the 34
launch markets.

The candidates are each measure's risk-level floors from each end's per-market sweep, and the same
floor on every market from $100k to $30M. Each candidate runs on both ends' paths
(`results/tier0/joint.csv` and `results/tier3/joint.csv`).

**No set of floors puts the house below zero on the cap calibration's flow.** At both ends, from
$100k on every market ($3.4M in total) to $30M on every market ($1.02B), no path has house NAV or
house cash below zero at any hour. The one-sided 95% bound on that rate is under 0.15%. At its 1st
percentile, the lowest NAV of a path is positive: $25k to $119k at tier 0, and $46k to $384k at tier
3.

Without spreads or the holding-time fee, the same model puts NAV below zero in 0.85% of paths at $1M
a market, and in 5.85% at $10M a market. Every trade that opens a position pays its spread to the
house as it is executed. Over 90 days, spreads bring $143M to $155M at tier 0 and $457M to $490M at
tier 3, against $22M to $58M of profit fees. Because each spread is paid as its trade is executed,
the house is ahead from its first hour.

The floors therefore trade refusals against the exposure that the house may carry with no capital
behind it. Targets of 1%, 0.1% and 0.01% all choose the same set.

**The proposal** is the smallest set that also serves every market's flow. It refuses at most 1% of
each market's directional notional over the 90 days at both ends (`house.propose`). Each market's
floor is the one at which its own refusals end at tier 3, $243.8M in total.

| Floors | Total | Refused in launch week, tier 0 / tier 3 | Refused over 90 days | Worst market over 90 days | Median NAV on day 90, tier 0 / tier 3 |
|---|---|---|---|---|---|
| $100k on every market | $3.4M | 48.5% / 55.5% | 7.0% / 6.7% | 7.8% / 7.3% (BTC-USD) | $166M / $513M |
| $1M on every market | $34M | 29.1% / 37.7% | 4.4% / 4.5% | 5.2% / 5.2% (BTC-USD) | $171M / $525M |
| Each market's floor at which it alone never dips, at most where its refusals end at tier 3 | $147M | 2.6% / 3.2% | 0.3% / 0.4% | 2.6% / 1.5% (WTI) | $179M / $548M |
| **Each market's floor where its refusals end at tier 3 (launch)** | **$244M** | **0.2% / 2.4%** | **0.1% / 0.3%** | **0.4% / 0.4% (WTI, BTC-USD)** | **$180M / $549M** |
| $10M on every market | $340M | 5.6% / 12.3% | 1.1% / 1.5% | 1.6% / 2.3% (BTC-USD) | $178M / $543M |
| $30M on every market | $1.02B | 0.0% / 2.2% | 0.0% / 0.3% | 0.0% / 0.5% (BTC-USD) | $180M / $549M |

- **The house's exposure stays far below the floors.** The flow nets out. The house's gross net
  exposure is the sum of its net positions in every market, whatever their direction. The median
  over paths of its largest value is $32M at tier 0 and $66M at tier 3 at the launch floors, and
  $24M and $59M at $100k a market. A floor binds mostly through the size of the largest order it
  admits, so most of the $244M is never carried at once.
- **Smaller sets refuse more in launch week and on single markets.** The $147M set gives 12 share
  markets no floor at all, so they refuse every order until house NAV builds their share of the cap.
  That set also leaves WTI refusing 2.6% over 90 days. A floor of $1M a market, the cap
  calibration's choice without spreads, refuses 29% to 38% of launch-week notional.
- **Without a floor,** every cap is zero while house NAV is zero. No trade that opens a position
  could then be executed, and utilisation would read full on every market.

### The total floor

At the launch market floors, a total floor of 25% of their sum ($61M) up to 100% ($244M) leaves
every measure unchanged at tier 0. At tier 3, a total floor of 25% raises launch-week refusals from
2.40% to 2.57%, and every market still refuses under 0.5% over the 90 days
(`results/tier*/total.csv`). The median of the house's largest gross net exposure is $32M at tier
0, and $64M to $66M at tier 3. A total floor much below 25% would therefore start to bind.

The launch value is the smallest share tested that meets the target and serves every market at both
ends, a `house_total_cap_floor` of $61M.

### Floors on target flow

Target flow is the [spread calibration](../spread-calibration/README.md)'s reshaping of the client
flow towards clients who hold positions for 15 minutes or more. It keeps the flow held an hour or
more, the flow held 15 to 60 minutes, and a tenth of the rest (`results/tier*/joint_target.csv`).
That flow brings a third of the spread income, and an early dip in NAV returns:

| Floors | NAV below zero at some hour, tier 0 / tier 3 | Cash below zero | NAV below -$100k | NAV below -$1M | Lowest NAV, 1st percentile | Refused in launch week |
|---|---|---|---|---|---|---|
| $1M on every market | 0.20% / 0.40% | 0.20% / 0.40% | 0 / 0 | 0 / 0 | $10k / $15k | 38.9% / 63.0% |
| $3M on every market | 0.25% / 0.85% | 0.25% / 0.65% | 0 / 0.20% | 0 / 0 | $13k / $10k | 21.0% / 40.8% |
| **Launch ($244M)** | **3.25% / 3.00%** | **0.20% / 0.95%** | **1.10% / 1.80%** | **0 / 0.50%** | **-$115k / -$462k** | **0.3% / 2.6%** |
| $10M on every market | 1.70% / 1.15% | 0.20% / 0.90% | 0.20% / 0.35% | 0 / 0 | -$17k / -$14k | 5.8% / 14.3% |

- **At the launch floors, house cash falls below zero in under 1% of paths on target flow,** and in
  0.95% at tier 3. NAV falls below zero in 3% of paths, within the first hours. The median first dip
  comes 2 to 6 hours after launch, when the house holds exposure but has collected few spreads. The
  dip is shallow. At its 1st percentile the lowest NAV is -$115k at tier 0 and -$462k at tier 3, and
  it passes -$1M in 0.5% of tier 3's paths.
- **Only small floors hold NAV below zero to under 1% of paths on target flow.** Every set from
  $100k to $3M a market does so, at 0.2% to 0.85%, but refuses 21% to 87% of launch-week notional.
  At $3M a market, launch-week refusals are 21% to 41%.
- **Seed capital removes the dip at the launch floors, which floors cannot do.** Opening capital of
  about $0.5M brings the dip to about 1% of paths, and $1M brings it to 0.5% at tier 3. The house
  launches with no capital.
- On target flow, `propose` finds no set that meets 0.1% on either measure (`results/proposal.json`,
  the `@target` keys). At 1%, the house-cash measure keeps every market under 1% refused only at
  $30M a market, and the NAV measure's set that refuses least is $3M a market.

### Floors under the main sensitivities

The launch floors, and 0.3 times them, run under the cap calibration's main sensitivities on
1,000 paths (`results/tier*/sensitivity.csv`):

| Scenario, at the launch floors | NAV below zero at some hour, tier 0 / tier 3 | Cash below zero | Mean bad debt over 90 days |
|---|---|---|---|
| Baseline | 0 / 0 | 0 / 0 | $74k / $418k |
| Target flow | 3.2% / 3.0% | 0.3% / 1.0% | $74k / $418k |
| A quarter of the flow | 0 / 0 | 0 / 0 | $18k / $104k |
| No farming, so no hedged flow | 0.3% / 0.2% | 0 / 0 | $15k / $120k |
| Twice the volatility | 0.3% / 0.1% | 0 / 0 | $528k / $1.47M |
| Every client on one side in every market | 0 / 0 | 0 / 0 | $74k / $417k |

At 0.3 times the floors, target flow puts NAV below zero in 1.4% and 1.2% of paths, and cash in 0.4%
and 1.1%. Every other scenario stays at or below 0.2%. A quarter of the flow is safe because it
keeps churn, the flow held for under an hour, whose spreads come with little exposure. Target flow
removes most of the churn.

### Utilisation levels

Utilisation is the share of its cap that the house's net position in a market uses. The cap
calibration's utilisation stage (`model/stress.py`) runs at each end on 2,000 paths. For each market
and candidate level, it counts a share of the market's open hours. That share is the hours at whose
end the house's book sits at or above that level of the cap.

For level 1, the rule takes the lowest candidate whose fire rate stays under 2%, weighting each
market by its share of the flow. Every market that carries 1% of the flow or more must also stay
under 5%. Level 2 stays at 9500, the last widening before refusals start. A level must pass at both
ends.

| Level 1, bps | Tier 0, flow-weighted (BTC-USD) | Tier 3, flow-weighted (BTC-USD) |
|---|---|---|
| 5000 | 0.36% (0.7%) | 6.93% (11.7%) |
| 6000 | 0.08% (0.1%) | 4.38% (7.5%) |
| 7000 | 0.01% (0.0%) | 2.65% (4.7%) |
| 7500 | 0.00% (0.0%) | 2.00% (3.6%) |
| **8000, launch** | **0.00% (0.0%)** | **1.47% (2.7%)** |
| 8500 | 0.00% (0.0%) | 1.02% (1.9%) |
| 9000 | 0.00% (0.0%) | 0.60% (1.1%) |
| 9500, level 2 | 0.00% (0.0%) | 0.22% (0.4%) |

- **Level 1 at 8000.** At the launch floors, tier 0's lower leverage leaves every cap nearly empty,
  and tier 3 passes from 8000. A level of 7000 fires in 2.65% of tier 3's open hours. BTC-USD, which
  carries most of the flow, is the market that fills its cap. Without spreads, no level below
  9500 passes at 100x. Larger floors, not pricing, make the difference.
- **Smaller floors fire constantly.** At $1M a market, level 1 at 8000 fires in 6.1% of tier 0's
  open hours and 4.0% of tier 3's. At $10M it fires in 3.1% of each, and the rule's choice at $10M
  is 9000.
- **The other triggers do not depend on the floors.** The fast-move thresholds, 75 and 200 bps over
  60 seconds, come from each market's volatility. The divergence shares, 6001 and 9500, come from
  the genesis's price rules. The cap calibration's stress stage sets both on the 34 launch markets.

`results/tier*/stress_utilisation.csv` holds every market's rates, and `stress_choice.json` the
rule's choice for each family of floors.

### Retained NAV and the honest share

In the retained-NAV run (the cap calibration's `model/retained.py`, through `house.income`), the
house opens with each floor of the retained grid as its capital. It distributes everything above
that floor every hour, and trades under the genesis's caps as shares of NAV, on 1,000 paths, on
current flow and on target flow. The operator's honest share is 20% of what the house distributes.

| Tier and flow | Retained NAV | Spread income, 90 days | Profit fees | Distributed | Honest share a day |
|---|---|---|---|---|---|
| Tier 0, current | $67.1M | $154M | $23.4M | $179M | $397k |
| Tier 3, current | $107M | $489M | $57.7M | $548M | $1.22M |
| Tier 0, target | $67.1M | $49.2M | $17.7M | $68.0M | $151k |
| Tier 3, target | $107M | $145M | $36.3M | $183M | $407k |

The attack classes are the [rogue-operator study](../rogue-operator/README.md)'s. Each is counted as
the operator's take, which is 80% of its own accounts' profit. The latency takes, the held sync and
skimming are the spread calibration's figures under the launch fee curve, which takes the whole gain
on a position closed within 10 seconds. The pairs are this study's.

| The operator's take a day | Current flow | Target flow |
|---|---|---|
| Latency arbitrage on crypto, from a 3-second view | $160k | $160k |
| Latency arbitrage on FX and indices, at the proposed first bands | $63k | $63k |
| Unpriced pairs at 1% margin, tier 2, opened ahead, before financing (an upper bound) | $64k | $64k |
| Pairs across session gaps, $50M a side on each market where they pay, tier 2 | $55k | $55k |
| The held sync's kill option | $2k | $2k |
| Skimming client fills, which the loss-rate trigger cannot see | $159k | $47k to $51k |
| **Every class together** | **$504k** | **$391k to $395k** |
| Honest share, every account at tier 3 | $1.22M | $407k |
| Honest share, every account at tier 0 | $397k | $151k |

- **At tier 3,** the launch criterion holds on both flows before the
  [loss-rate trigger](../loss-rate-trigger/README.md) acts. On target flow it holds by $16k a day,
  with both pair classes at their upper bounds. At first-band spreads and a fee curve that takes the
  whole gain only to 1 second, the spread calibration finds a share of $385k on target flow. The
  spread bands and the 10-second curve raise it to $407k.
- **If every account were a new wallet,** the share would fall to $397k on current flow and $151k on
  target flow. The share falls because, at 20x, the same margin buys a fifth of the notional that
  most of the flow trades at its market's own leverage. The classes then take more than either
  share. The share rises as accounts earn tiers. The study brackets how fast that happens but does
  not measure it.
- **The retained NAV** is $107M at tier 3, as the spread calibration finds, and $67.1M at tier 0,
  whose lower leverage needs less NAV behind the same caps.
- **The fastest honest client** still takes $102k a day under the 10-second curve. The loss-rate
  trigger study finds that the trigger leaves $101k of it.

### Paired positions across unpriced moves

The rogue-operator study's operator holds a long position in one account and a short position in
another, on BTC-USD or ETH-USD. It leaves the market unpriced as a fast move starts, and prices it
again once the move has run. The losing position's close-out then runs past its balance, and the
loss beyond the balance falls on the house. `caps/unprice.py` runs this attack at the launch rules,
as [Method](#method) describes.

The table gives the house's loss at $50M a side over BTC-USD and ETH-USD. The rule shown unprices
the market for up to 300 seconds once the venues move 40 bps in 5 seconds. That rule is the
attacker's best on the year in every variant, and `results/unpriced_pairs.json` has every rule.

| Accounts | Opening | Closing level | A day over the year | 95% interval | Four stress hours of 10 October 2025 |
|---|---|---|---|---|---|
| Tier 2, 9% fee | At the trigger | The engine's level | -$20.6k | -$187k to $227k | -$4.67M |
| Tier 2 | At the trigger | The move's level | -$34.7k | -$200k to $210k | -$0.40M |
| Tier 2 | Standing, at level 0 | The engine's level | $80.3k | -$121k to $397k | $12.9M |
| Tier 2 | Standing, at level 0 | The move's level | $66.2k | -$135k to $380k | $17.2M |
| Tier 3, 8% fee | At the trigger | The engine's level | -$11.3k | -$181k to $245k | -$3.91M |
| Tier 3 | Standing, at level 0 | The engine's level | $90.0k | -$116k to $416k | $13.9M |
| Tier 3 | Standing, at level 0 | The move's level | $75.3k | -$131k to $399k | $18.2M |

- **Only pairs opened ahead pay.** When the pair is reopened before each spell, at the crash's
  raised stress level, every variant loses over the stress hours. Opened ahead, tier 2's pairs take
  $12.9M over the stress hours. That is 136 pairs of $50M a side, about $95k each, with $1M of
  margin and 50 to 100 tier-2 accounts behind each pair. The operator keeps 80% of its accounts'
  take, $10.3M of the $12.9M.
- **On the year,** pairs opened ahead take $66k to $90k a day before financing, and the intervals
  span zero. A pair that stands ready across each day's 22:00 rollover pays about $13.7k a day of
  financing at $50M a side, which is the 5% financing markup on both positions. These figures leave
  that financing out.
- **The figures agree with the spread calibration's under its conventions.** On the same hours, this
  code gives that study's $30.6M under its rules (`check_697`). Those rules include these:
  - the size band is not multiplied by the stress level;
  - every move counts from 3 seconds before its spell;
  - each position closes at the move's level.
- **The figures agree with the loss-rate trigger study's under its conventions.** Under that study's
  rules, this code gives its -$0.58M for pairs reopened before each spell, and its $18.0M for pairs
  opened ahead (`check_734`).
- **The fee makes one difference.** Both other studies charge the fee on the gain less the closing
  spread, while the engine charges it net of the opening spread too. Tier 3's $18.2M at the move's
  level is therefore $0.14M above the loss-rate trigger study's $18.0M.
- **The level makes another.** Tier 2's $12.9M differs from that figure by tier 2's 9% fee, and by
  the engine's closing level. The engine holds level 2 through its cooldown more often than the move
  alone would set it, in 83 of 136 closes against 8.

The launch values keep 1% margin on BTC-USD and ETH-USD at tiers 2 and 3. The
[loss-rate trigger](../loss-rate-trigger/README.md) study measures what the trigger leaves of these
pairs.

### Paired positions across session gaps

A pair opened at the last hour's close before a market closes, and closed at the open when it
reopens, leaves the house's net exposure unchanged. No cap limits it except through the size of each
order, and the size of an order repeats across as many accounts as the attacker holds. Each
position's loss stops at its balance, so a gap past the balance falls on the house, and the other
position keeps its gain less the fee.

The table gives the pair's payoff a year at each tier, for a pair held across every closure. It also
gives the house's bad debt on the pair at tier 2. Both are in bps of each position's notional, and
the attacker's gain is the house's loss.

| Market | Closures a year | Mean gap | Tier 0 (20x) | Tier 1 (50x) | Tier 2 | Tier 3 | Past a tier-2 position's balance | House's bad debt, tier 2 |
|---|---|---|---|---|---|---|---|---|
| EUR-USD | 57 | 13 bps | -237 | -237 | -176 | -169 | 2.7% | 53 |
| GBP-USD | 56 | 11 bps | -225 | -225 | -176 | -170 | 3.6% | 43 |
| USD-JPY | 56 | 17 bps | -284 | -284 | -184 | -175 | 4.6% | 91 |
| AUD-USD | 54 | 16 bps | -263 | -263 | -140 | -132 | 5.7% | 115 |
| US500 | 259 | 10 bps | -1,462 | -1,462 | -920 | -897 | 5.1% | 519 |
| US100 | 258 | 14 bps | -1,750 | -1,729 | -797 | -765 | 7.5% | 922 |
| US30 | 260 | 8 bps | -1,422 | -1,406 | -1,044 | -1,025 | 3.7% | 359 |
| JP225 | 259 | 17 bps | -1,937 | -1,631 | -298 | -258 | 7.7% | 1,599 |
| XAU-USD | 256 | 12 bps | -2,795 | -2,780 | -2,487 | -2,462 | 2.4% | 284 |
| XAG-USD | 256 | 23 bps | -3,023 | -2,201 | -1,015 | -963 | 7.2% | 2,008 |
| WTI | 267 | 38 bps | -2,349 | -357 | 1,271 | 1,364 | 9.0% | 4,752 |

A selective attacker holds pairs only across the closures that pay. The table gives the pairs held
across weekend closures alone:

| Market | Closures a year | Mean gap | Tier 0 (20x) | Tier 1 (50x) | Tier 2 | Tier 3 | Past a tier-2 position's balance | House's bad debt, tier 2 |
|---|---|---|---|---|---|---|---|---|
| EUR-USD | 52 | 14 bps | -228 | -228 | -168 | -161 | 2.9% | 53 |
| GBP-USD | 52 | 12 bps | -215 | -215 | -166 | -161 | 3.9% | 43 |
| USD-JPY | 52 | 18 bps | -274 | -274 | -174 | -166 | 4.9% | 91 |
| AUD-USD | 52 | 17 bps | -260 | -260 | -137 | -128 | 5.9% | 115 |
| US500 | 52 | 30 bps | -513 | -513 | -51 | -36 | 20.6% | 447 |
| US100 | 52 | 38 bps | -599 | -578 | 146 | 165 | 27.5% | 725 |
| US30 | 52 | 26 bps | -492 | -476 | -145 | -132 | 15.7% | 334 |
| JP225 | 52 | 51 bps | -682 | -376 | 717 | 743 | 28.4% | 1,374 |
| XAU-USD | 52 | 36 bps | -809 | -794 | -524 | -507 | 8.8% | 268 |
| XAG-USD | 52 | 73 bps | -946 | -356 | 545 | 582 | 28.4% | 1,508 |
| WTI | 52 | 139 bps | -117 | 1,815 | 3,225 | 3,295 | 33.3% | 4,497 |

- **Pairs lose on every FX market at every tier, and on every market at tier 0.** At 20x, a pair
  needs a gap of 5% past the spreads. At tier 1's 50x, only WTI's weekends pay.
- **At the market's own leverage, weekend pairs pay on WTI, Japan 225, silver and US Tech 100.** A
  pair held over every WTI weekend at 100x returns about a third of its positions' notional a year.
  That is sixteen times the margin it posts. The house's bad debt on it is 45% of that notional a
  year.
- **The take scales with capital.** It is a return on the margin posted, not a figure that a cap
  bounds. At $50M a side on each market, across each kind of closure that pays at tier 2, the house
  loses about $69k a day.
- **The margin that ends it.** Tier 3's fee is the least that any tier pays. At that fee, weekend
  pairs stop paying once each position holds 1% on US Tech 100, 1.5% on Japan 225 and silver, and
  7.5% on WTI. At 1.5%, silver is about even. At 5%, WTI's weekends still pay 0.2% of a position's
  notional a year. These weekend margins of 1%, 1.5% and 7.5% are the study's proposal, and tier
  0's limit of 20x already stops the pairs.
- **The other markets already lose.** At their own first bands, every other market's weekend pairs
  already lose (`results/session_gaps.json`, `weekend_breakeven`).
- **WTI's weekend gaps come from a series that rolls on its own calendar.** The public front-month
  series switches contracts on its own calendar, which the engine's roll-adjusted index does not. A
  gap in the series may therefore include a change of contract. The largest of WTI's 102 weekend
  gaps is +21%, on 6 March 2026 (`results/session_gaps.json`, `largest`).

## Margin discounts by tier

The tier table's margin floors hold new wallets to 20x and tier 1 to 50x. The table can drop them,
and let every market trade at its own bands from tier 0. A higher tier then earns a discount on
those bands in place of a looser floor. The discount is a share taken off every band of the initial
requirement, while close-outs keep using the market's own bands.

The study runs the floors, the retained NAV and the level 2 loss trigger with tier 0 at each
market's own bands. It runs them again at 10%, 20% and 30% off those bands for tiers 1 to 3
(`results/discount/`, `python -I run.py discount_report --design discount`). Each run puts every
account at one tier, as the two ends above do, so the figures bracket a mix of tiers.

A tier also keeps its own best-price size and fee past the curve, which the floor, income and
weekend tables include. The trigger study keeps the genesis's spread bands at their own size bounds,
not at each tier's best-price size, and holds the fee at tier 3's. The discounts give these
leverages:

| Discount | EUR-USD | BTC-USD |
| --- | --- | --- |
| 10% | 222x | 111x |
| 20% | 250x | 125x |
| 30% | 286x | 143x |

**The launch floors hold at 10% and 20% off, and at 30% off on current flow only.** Take the market
floors of $244M, with a total floor equal to their sum. They leave house NAV and cash above zero in
every one of 2,000 paths on current flow at every tier. On target flow the dip returns, as it does
at the launch pricing, and grows with the discount:

| Tier (discount) | NAV below zero, current / target | Cash below zero | Refused over 90 days | Worst market over 90 days, BTC-USD | Refused in launch week |
|---|---|---|---|---|---|
| 0 (none) | 0.00% / 1.50% | 0.00% / 0.45% | 0.27% / 0.47% | 0.40% / 0.67% | 2.4% / 2.6% |
| 1 (10%) | 0.00% / 1.80% | 0.00% / 0.55% | 0.30% / 0.55% | 0.44% / 0.77% | 2.6% / 2.8% |
| 2 (20%) | 0.00% / 1.80% | 0.00% / 0.80% | 0.34% / 0.67% | 0.48% / 0.91% | 2.9% / 3.1% |
| 3 (30%) | 0.00% / 2.25% | 0.00% / 1.10% | 0.37% / 0.80% | 0.51% / 1.05% | 3.2% / 3.5% |

- **The targets are house cash below zero in 1% of paths and 1% of any market's directional notional
  refused.** Tier 3 at 30% off passes both on current flow and misses both on target flow, at 1.10%
  and 1.05%. Tier 3 at 20% off was not run.
- **Where the line crosses the targets.** A line from tier 2's run at 20% off to tier 3's at 30% off
  crosses the targets at about 26% off. That is an estimate from two runs that differ in more than
  the discount. Tier 3 has a larger best-price size and a larger fee discount than tier 2, which
  lower the house's income and suggest that tier 3's own limit is no higher.
- **BTC-USD's floor is the lever.** BTC-USD refuses most, so its floor is the lever. The study did
  not run it larger.
- **The total floor of $61M costs launch-week refusals and little else.** It is a quarter of the
  market floors. Against the sum of the floors, it refuses 0.16 to 0.22 percentage points more
  of launch-week notional on current flow, and 0.36 to 0.49 percentage points more on target flow.
- **Over 90 days, the total floor costs little.** It refuses 0.02 to 0.05 percentage points more
  over 90 days, and no path has NAV below zero on current flow. By the same line, BTC-USD reaches 1%
  refused at about 24% off at $61M on target flow, with the same caveat
  (`results/discount/tier*/total_genesis.csv` and `total_genesis_target.csv`).
- **The sets the study proposes move with the flow.** On current flow, the smallest set that serves
  every market at all four tiers is $223M, under the launch $244M, at every discount
  (`results/discount/proposal.json`). On target flow, the sets that meet the 1% target on NAV refuse
  11% of a market's notional, as at the launch pricing.
- **House cash on target flow.** For house cash, the launch pricing chose $30M a market, whose worst
  market refuses 1.01%. Under the discounts that set no longer meets the target at tier 3. The set
  that meets it and refuses least is $3M a market, refusing 11.4%.
- **Tier 0 at its own bands costs the house less on NAV than the launch pricing's tier 0.** Held to
  20x, tier 0's NAV fell below zero in 3.25% of target-flow paths. At its own bands it falls below
  zero in 1.50%, because the flow brings in more spread. Every tier earns $191M to $199M on target
  flow over 90 days, against $49M.
- **It costs more on cash, bad debt and launch-week refusals.** House cash below zero rises from
  0.20% to 0.45% of paths, and bad debt from about $74k to $416k over 90 days. Launch-week refusals
  rise from 0.3% to 2.6% of notional.

**The retained NAV is $107M at every tier.** The retained-NAV run (`model/retained.py`) takes the
smallest floor of its grid that meets two targets. House cash must be below zero in at most 1% of
paths, and at most 1% of directional notional may be refused.

House cash stays above zero at every floor tried, so refusals pick $107M. The floor below it,
$67.1M, refuses 3.9% to 5.2%. The grid points lie 1.6 times apart ($67.1M, $107M, $172M), so the run
would show a difference between tiers only across a step. The honest share is 20% of what the house
distributes over 90 days:

| Tier, flow | Retained NAV | Spread income, 90 days | Profit fees | Honest share a day | Refused |
|---|---|---|---|---|---|
| 0 (none), current | $107M | $665M | $60.7M | $1.62M | 0.49% |
| 1 (10%), current | $107M | $658M | $65.1M | $1.61M | 0.60% |
| 2 (20%), current | $107M | $658M | $64.8M | $1.61M | 0.73% |
| 3 (30%), current | $107M | $660M | $65.0M | $1.61M | 0.87% |
| 0 (none), target | $107M | $199M | $42.8M | $540k | 0.55% |
| 1 (10%), target | $107M | $195M | $44.5M | $535k | 0.67% |
| 2 (20%), target | $107M | $193M | $41.8M | $525k | 0.81% |
| 3 (30%), target | $107M | $191M | $38.9M | $514k | 0.97% |

The honest share falls 5% on target flow from tier 0 to tier 3. Spread income falls from $199M to
$191M, as each tier's larger best-price size lowers the spread it pays. The fee past the curve falls
from $42.8M to $38.9M with each tier's fee discount. The share of directional notional the
house refuses at the retained NAV rises from 0.55% to 0.97%.

**The level 2 loss threshold of zero holds, and fires in under 1% of hours at every discount.** The
[loss-rate trigger study](../loss-rate-trigger/README.md) runs at each discount (`--discount`). In
that run, every account posts margin that much under the bands, and is closed out at the market's
own bands. The proposed trigger fires when the house's marked loss over a day is above zero, and
gives these results:

| Margin discount | Honest income a day, current / target | Hours it fires in, target | Time at level 2, target | Room an attacker has a day, target |
|---|---|---|---|---|
| 0% | $6.81M / $2.19M | 0.89% | 0.65% | $2.2M |
| 5% | $7.08M / $2.27M | 0.63% | 0.53% | $2.3M |
| 10% | $7.38M / $2.36M | 0.48% | 0.35% | $2.4M |
| 15% | $7.71M / $2.45M | 0.83% | 0.66% | $2.4M |
| 20% | $8.07M / $2.58M | 0.42% | 0.31% | $2.6M |
| 30% | $8.96M / $2.79M | 0.21% | 0.15% | $2.8M |

Honest income rises with the leverage, and an attacker's room, the day's honest income, grows with
it. The trigger fires in fewer hours at 20% and 30% than with none, though not at every step. At
15% it fires in 0.83% of target-flow hours, about the 0% run's 0.89%, so the rate is noisy between
neighbouring discounts.

The 60-minute alternative fires in 0.85% to 1.09% of hours on target flow at every discount
(`recommended.json` under `../loss-rate-trigger/results/discount_*/`).

The 0% row takes the balance less half the market's requirement as the buffer before a close-out, as
every discounted run does. The trigger study's own results take half the balance instead. That moves
honest income by 0.1% on current flow and 0.6% on target flow. It moves the hours the trigger fires
in on target flow by 0.01 percentage points, and the pairs by $0.1M.

**Pairs opened ahead of 2025-10-10's crash are what the discount costs.** The attack is the trigger
study's unpriced pairs on BTC-USD and ETH-USD at $50M a side. The pairs are opened at level 0 before
each spell, at the first band less the discount. The table gives the house's loss over the four
recorded hours:

| Discount | Pairs' margin | Current flow, under the trigger | Target flow, under the trigger | With no trigger |
|---|---|---|---|---|
| 0% | 1.00% | $13.1M | $10.6M | $18.0M |
| 5% | 0.95% | $15.0M | $16.3M | $20.1M |
| 10% | 0.90% | $21.1M | $20.5M | $24.4M |
| 15% | 0.85% | $26.9M | $20.3M | $33.3M |
| 20% | 0.80% | $30.6M | $25.5M | $35.1M |
| 30% | 0.70% | $31.2M | $29.1M | $47.3M |

Across 0% to 30%, the loss under the trigger rises by about $0.6M a percentage point of discount on
average, though not at every step. The figures come from one day. The loss under the trigger steps
by $5.7M from 0% to 5% on target flow, and falls from 10% to 15%, as the day's honest loss differs
between runs.

The discount that a stress-day budget allows is where a straight line between neighbouring runs
first reaches the budget. The table gives it with the measured runs either side:

| Stress-day budget | Current flow | Target flow |
|---|---|---|
| $15M | 5% (0% within, 5% over) | 4% (0% within, 5% over) |
| $20M | 9% (5% within, 10% over) | 9% (5% within, 10% over) |
| $25M | 13% (10% within, 15% over) | 19% (15% within, 20% over) |
| $30M | 19% (15% within, 20% over) | 30% or more (30% within) |

Weekend pairs across session gaps pay more as the margin falls. The table gives the payoff in bps of
a leg a year, over every weekend, at each tier's margin and fee
(`results/discount/session_gaps.csv`):

| Market | Tier 0 | Tier 1 | Tier 2 | Tier 3 |
|---|---|---|---|---|
| EUR-USD | -175 | -163 | -142 | -119 |
| US500 | -66 | -10 | +67 | +159 |
| US100 | +126 | +201 | +307 | +422 |
| JP225 | +692 | +767 | +876 | +993 |
| XAG-USD | +509 | +661 | +864 | +1,074 |
| XAU-USD | -541 | -494 | -405 | -304 |
| WTI | +3,154 | +3,331 | +3,585 | +3,858 |

**What each tier can carry.** On the floors, the retained NAV and the level 2 threshold, 10% and 20%
off hold on both flows. 30% off holds on current flow. On target flow, 30% off exceeds the largest
discount that the launch floors can carry before they would need to grow. The line puts that limit
at about 26% off at the sum of the floors, and about 24% at the $61M total floor. Tier 3's own
pricing may put it lower.

The retained NAV and the level 2 threshold of zero hold at every discount. Against the stress day's
pairs, no discount holds the figure that tier 0 alone leaves, $10.6M to $13.1M under the trigger.
10% off takes it to $20.5M to $21.1M, 20% to $25.5M to $30.6M, and 30% to $29.1M to $31.2M.

A stress-day budget therefore sets the discount. The lines put a $20M budget at about 9% on either
flow, between the measured 5% and 10%. They put $30M at about 19% on current flow, between the
measured 15% and 20%. On target flow, every measured discount to 30% stays within $30M.

The pairs trade BTC-USD and ETH-USD alone. Leaving those two markets out of the discount would
therefore keep the pairs' margin at 1%. Their loss under the trigger would still move, as the honest
flow of the discounted markets changes when the trigger fires, and the study did not run that
variant. The other markets' weekend pairs, which pay more at every step above, would still grow.

## Method

**The launch pricing.** `caps/pricing.py` builds what each volume tier pays from
`config/production-genesis.toml`:

| Tier | Best-price size | Initial margin floor | Profit fee past the curve |
|---|---|---|---|
| 0 | A quarter of the first spread band | 5% (20x) | 10% |
| 1 | Half of the first band | 2% (50x) | 10% |
| 2 | The whole first band | None | 9% |
| 3 | 2.5 times the first band, at most the second band's upper limit | None | 8% |

- **Spreads** are the genesis's bands, from the spread calibration, with FX and index first bands in
  tenths of a basis point. Every fill pays the bands on the part of the position it opens or closes,
  so a position opened and closed in one order pays its bands twice.
- **The spread of an order.** The cap model prices each order on its own notional (the cap
  calibration's `Scenario.spread_bands`). In each hour, the orders that fit within a side's
  remaining room under the cap pay their own mean rate. A small floor therefore executes only small
  orders, at the first band. Each cell of the size profile pays the rate at its lower edge.
- **The closing spread.** A position pays its closing spread when it closes, out of what it leaves
  its client. The house's early cash therefore holds only the opening spreads of the positions still
  open.
- **The closing spread cap** never binds at stress level 0. Every market's widest band is below its
  closing spread cap, for example 8 bps against 30 on BTC-USD, and 12 against 27 on the widest share
  (`pricing.check_ceilings`). The model prices every fill at level 0, which is the least a fill pays
  at any level, even with the cap applied.
- **The fee** is `max(base x (1 - discount), C(hold))`, on the engine's table of the launch curve
  (`calib.fee.curve_points`). That curve takes the whole gain to 10 seconds, and 10% at 15 minutes.
  It is charged on realised profit after both spreads, as the spread calibration's corrected income
  model charges it. The genesis's `profit_fee_curve` is the same table, to the millisecond.
- **Leverage.** The tier's margin floor applies to the initial requirement only, and close-outs keep
  the market's bands. At tier 0, every market that allows more than 20x takes a flat 5% for new
  risk. Those markets are BTC-USD, ETH-USD and the FX, index and commodity markets. The market's
  close-out level stays at half of its first margin band, so a tier-0 position on BTC-USD loses 4.5%
  before it is closed out.

**The tier distribution.** The derived flow has no account volumes, so how the flow spreads across
tiers is not known. Every stage therefore runs at both ends of the range. Every account starts at
tier 0, and tier 2 takes $25M of counted volume over five days or more. The house's first days, when
the floors carry it, therefore belong to tier 0. A set of floors meets a target only if it meets it
at both ends.

**Tier 0's flow profile is approximated.** The derived data has no client-flow profile for a flat 5%
schedule (`pricing.with_flat_schedule`). The papertrade.xyz leverage bins above 50x buy exactly 20x
per unit of margin there. The bin from 1x to 50x buys `E[min(L, 20)]`, which lies between what it
buys at 10x, SOL-USD's schedule, and its mean on papertrade.xyz. Those bounds are 13.3 to 16.5 for
directional flow and 17.1 to 18.5 for hedged flow, and the model takes the midpoints, 14.9 and 17.8.

Order sizes up to the 10x schedule's $1M limit scale by the kind's change in notional per unit of
margin, a factor of 1.96. That schedule's bands cut larger orders, so their margin buys 20x.

**The house-model stages.** `caps/house.py` runs the cap calibration's per-market sweep, joint run,
total-floor sweep, utilisation stage, sensitivities and retained-NAV run at each tier.
`house.propose` chooses the floors across the two ends.

**Paired positions across unpriced moves.** `caps/unprice.py` keeps the rogue-operator study's
trigger rule. The operator unprices a market once the venues have moved 40 bps within 5 seconds. It
prices the market again once the move has covered the margin divided by one less the fee, plus 0.3%,
or after 300 seconds. The study applies the launch rules to it:

- **Accounts.** A margin of 1% needs tier 2 or above, and holds only on each account's first $2M.
  Each position stays within its tier's best-price size, which for a tier-2 account is $2M on
  BTC-USD and $1M on ETH-USD. Every fill therefore pays the first band, 2 bps on BTC-USD and 3 on
  ETH-USD. A pair of $50M a side therefore spans 25 tier-2 accounts a side on BTC-USD and 50 on
  ETH-USD.

  The winning position pays the fee past the curve, as if the pair had stood for 15 minutes.
- **Balances.** The engine admits a fill only if the account's equity after it, at the mid, covers
  the requirement (`check_risk`). Each account therefore holds 1% plus its opening spread, and that
  is the most its position loses. The fee is on the realised profit at the execution prices.
- **Stress spreads.** A stress level multiplies the size spread. A fill pays the level's minimum
  plus the band times its multiplier. That is 2 bps plus twice the band at level 1, and 10 bps plus
  four times the band at level 2.
- **The move.** The engine keeps a source's incoming quote only if its timestamp is no older than
  that of the quote it already holds for the source (`marks.rs`, `store_quotes`). A spell's move
  therefore counts from no earlier than the market's last repricing. The rogue-operator study's rule
  counts it from 3 seconds before every spell.
- **The opening.** In the rogue-operator study's run of the rule, each spell opens a new pair just
  before it, at the level that the engine's index sets then (`trigger`). A pair opened ahead has
  stood for 15 minutes and was opened in a calm market, at level 0 (`standing`). There is one per
  spell, each $50M a side.
- **The close.** Both positions close at one level, including the loser's close-out. The engine's
  level is the level the engine sets at the repricing (`stress.rs`). Its move window keeps only the
  trailing 60 seconds, so a market unpriced for longer shows no move when it is priced again.
- **Stepping down.** A raised level steps down only once 300 seconds have passed since it last
  changed, so in a crash a short move can still close at level 2. The move's level is the level that
  the move itself would set, which is the convention of the spread calibration and the loss-rate
  trigger study.

**Paired positions across session gaps.** `caps/gaps.py` prices each closure in the cap
calibration's hourly bars per unit of each position's notional, for each tier:

- The balance is the tier's initial requirement plus the opening fill's spread, which the account's
  equity must cover after the fill (`check_risk`).
- Both fills of both positions pay the first band.
- The winning position pays the fee past the curve on its realised profit.
- Each position pays financing at every rollover it crosses.

## Data and sources

The study adds no market data. It reads:

- the [cap calibration](../cap-calibration/README.md)'s hourly bars for every launch market, over
  102 weeks to 12 October 2026, from Binance for the crypto markets and Yahoo Finance for the rest;
- the cap calibration's client flow, ten days of papertrade.xyz's trading at up to 1000x, carried
  over by margin, and its house model;
- the [rogue-operator study](../rogue-operator/README.md)'s year estimates from 156 sampled hours of
  venue trades, and the four stress hours of 10 October 2025;
- the [spread calibration](../spread-calibration/README.md)'s target flow (`calib/target.py`), fee
  curve (`calib.fee.curve_points`), and latency, held-sync and skimming figures
  (`owner_latency.json` and `owner_fx.json`);
- `config/production-genesis.toml`, for the launch markets, their bands, margins and caps.

## Limits

- **The flow is papertrade.xyz's.** The client flow, with its sizes, holds and leverage, is the cap
  calibration's: ten days of a crypto venue at up to 1000x, carried over by margin. Its limits apply
  here. BTC-USD's and ETH-USD's 100x profiles are approximated from the 100x oil schedule, and tier
  0's from the 10x schedule, as [Method](#method) describes.
- **The tier distribution is bracketed, not measured.** Tiers 1 and 2 lie between the two ends in
  every input, but the floors' risk need not change monotonically between them.
- **Spread income is a lower bound, given the flow.** Fills are priced at stress level 0 and pay no
  toxicity add-on, and each size cell pays its lower bound's rate. The flow trades as it does at no
  spread. Target flow and a quarter of the flow are the sensitivities that bound this.
- **The fee at tier 3** is the least that any tier pays past the curve. Churn's fee takes the least
  that its recorded hold moments allow, as the spread calibration's lower bound does.
- **Unpriced pairs** keep the rogue-operator study's trigger rule and its year estimates from
  156 sampled hours, and the interval on the year spans zero. Pairs opened ahead need one standing
  pair per spell, and pay financing while they stand, which the figures leave out. Neither
  closing-level convention models the divergence trigger at the repricing, which can only raise the
  level.
- **Session gaps** are the hourly bars' reopening gaps, read from Yahoo's public series. Each gap is
  the first trade of the reopening hour, and the stress level at the reopening is taken as 0.
  Rollovers are counted at 22:00 UTC throughout, as the cap model counts them.
- **The margin discounts bracket the tiers' mix.** Every run puts all accounts at one tier, so the
  mix of tiers is not measured. Tier 0 at its own bands uses the profiles the markets already have.
- **The discounted flow profile** is built from each market's own (`pricing.with_discount`):
  - A bin of papertrade's leverage above the new maximum buys that maximum, held to 1 / (1 -
    discount) times what it bought before. The cut that larger positions take from higher bands is
    therefore kept at most.
  - The bin that straddles the new maximum buys the midpoint of a lower bound from the chord and an
    upper bound. It is also held to 1 / (1 - discount) times what it bought before.
  - The sizes scale by the notional per margin that the kind gains.
- **The stress day is one day.** The four recorded hours of 2025-10-10 fix the pairs' loss. That
  loss moves by several millions between neighbouring discounts, as the honest background flow's
  loss moves, and every fill pays the first band.
- **Two stages at the discounts.** The launch caps `unprice` stage was not run again at the
  discounted margins. The weekend table is the `gaps` stage at each tier's margin and fee, in bps.
- **The loss trigger's honest flow pays tier 3's fee at every discount,** the least any tier pays,
  and the genesis's spread bands at their own size bounds. Only the margin therefore changes between
  runs.
- **The buffer before a close-out.** Close-outs use the market's own bands, so an account that posts
  30% less margin sits nearer its close-out level, and the trigger study counts that buffer. A run
  that sets a discount, including 0, takes the balance less half the market's requirement as the
  buffer. A run with none keeps half the balance, as the study's committed results do.
- **The 0% run's income.** The 0% run's income is 0.1% above the committed run's on current flow,
  and 0.6% above it on target flow.

## Re-running

The stages need Python 3.12 or newer. Install the packages that `requirements.txt` lists in a
virtualenv outside the repository, and run the commands from `research/launch-caps/`. The
house-model stages take hours, so run them under `nice`:

```shell
python -I run.py sweep --tier 0                  # and --tier 3: about an hour each
python -I run.py joint --tier 0                  # and --tier 3, once both sweeps are done: about 50 minutes each
python -I run.py joint --tier 0 --flow target    # and --tier 3: the target client's flow, about 80 minutes each on two workers
python -I run.py propose
python -I run.py total --tier 0                  # and --tier 3: about 20 minutes each
python -I run.py stress --tier 0                 # and --tier 3: about 20 minutes each
python -I run.py sensitivity --tier 0            # and --tier 3: about 70 minutes each
python -I run.py income --tier 0 --flow current  # and target, and both at --tier 3: about 17 minutes each
python -I run.py gaps
python -I run.py unprice
python -I run.py report
python -I -m pytest tests
```

Each stage is seeded and deterministic. `results/manifest_*.json` records each house-model stage's
scenario, the hashes of the derived data it read, and its run time. The times above are with three
workers under `nice -n 10`, on a machine shared with other builds, as the committed results ran.
`gaps`, `unprice` and `report` take seconds. Each reproduces its committed results, apart from the
run time that `unpriced_pairs.json` records.

The margin-discount design puts tier 0 at each market's own bands, and tiers 1 to 3 at 10%, 20% and
30% off them. It runs the same stages with `--design discount` and `--tier 0|1|2|3`, and writes to
`results/discount/`. `--discount 1=0.15` sets another tier's discount, and writes to a directory
named for it, `results/discount_t1d15/`. Run the stages in this order:

1. every sweep;
2. each tier's `joint`, on current flow and with `--flow target`;
3. each tier's `total --floors genesis`, which takes the launch genesis's floors in place of the
   proposal's, on both flows;
4. each tier's `income`, on both flows;
5. `propose` and `gaps`;
6. the trigger study, in `../loss-rate-trigger/`, at `--discount` 0, 0.05, 0.1, 0.15, 0.2 and 0.3:
   `honest --flow current`, `honest --flow target`, `stress --flow current`, `stress --flow target`
   and `recommend`, which reads both flows;
7. `discount_report`, which leaves a table's rows blank or "not run" for a discount without results.

The times above apply, with four tiers running at once under load.

The code is in `caps/`, the tests in `tests/`, and every stage's output in [`results/`](results/),
with each end's runs under `results/tier0/` and `results/tier3/`.
