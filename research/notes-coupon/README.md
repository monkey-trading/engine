<!-- prose-check -->
# Senior notes: coupon, tier boosts and cut notice

This study proposes three of the senior notes' terms. They are the coupon, the boost that each
volume tier adds to the coupon, and the cut notice. A volume tier is a level that a client reaches
by trading a set volume over the last 30 days. A passed vote on the terms is logged in the trading
server's public log, and the change applies seven days later. While any note is outstanding, a
change that is worse for holders also waits out the cut notice after those seven days.

- [Results](#results): [the coupon](#the-coupon),
  [the stakers and the notes](#the-stakers-and-the-notes),
  [what the notes lose](#what-the-notes-lose), [tier boosts](#tier-boosts),
  [the cut notice](#the-cut-notice)
- [Method](#method)
- [Data and sources](#data-and-sources)
- [Limits](#limits)
- [Re-running](#re-running)

The house is the account that takes the other side of every trade. Holders of senior notes lend USDC
to the house for a coupon, a yearly rate of interest. What the notes are owed is their claims. The
junior equity is the house's net asset value (NAV) above the claims. It belongs to MONKEY's stakers.
Each day's distribution pays out the junior equity above the $30.5M liquidity floor. The notes take
losses only after the junior equity is gone.

The production genesis, `config/production-genesis.toml`, is the configuration that the trading
server starts from.

A basis point (bps) is one hundredth of one percent. The study proposes a coupon of 6% a year, tier
boosts of 0, 1, 28 and 289 bps of the coupon, and a cut notice of 56 days. The production genesis
sets these values. `results/proposal.toml` holds them in the genesis's format.

k is the limit that the engine applies when it accepts a subscription to the notes. A subscription
may take the claims to at most k times the junior equity. Because the coupon accrues into the
claims, the claims can later grow past that limit. The production genesis sets k to 0, so the notes
are closed until a vote raises k. The notes are designed to open at k = 3, which a vote must set,
and the study runs k = 3.

The tranche is the notes as a whole. At k = 3, subscriptions can take the tranche to $91.5M, three
times the $30.5M floor. The study assumes the tranche full from the start, and its claims then grow
as the coupon accrues.

The study runs two client flows. The cap study's flow is the flow of the
[cap calibration](../cap-calibration/README.md). The target client's flow is the client flow that
the [spread calibration](../spread-calibration/README.md) targets. A chained year is four 90-day
simulated paths, run one after another.

| Value | Proposed | In the genesis |
|---|---|---|
| Coupon | 600 bps a year | `coupon_bps = 600` |
| Boost for volume tiers 0 to 3, in bps of the coupon | 0, 1, 28, 289 | `tier_boosts_bps = [0, 1, 28, 289]` |
| Cut notice | 56 days | `cut_notice_ms = 4838400000` |

- A coupon of 6% leaves the stakers at least 91.8% of the distributions that they would receive with
  the notes and no coupon. That holds in every scenario that the study runs. The worst is a quarter
  of the target client's flow at tier 0. At the cap study's flow, the coupon costs them 0.3% to
  0.8%.
- No scenario impairs the notes. In 12 scenarios and 20,000 chained years each, at every coupon up
  to the protocol's 20%, the junior equity never goes below zero. The deepest shortfall below the
  floor is 29% of it, in a year with doubled volatility. The notes lose their first dollar only
  after a loss of $30.5M, which is 3.4 times that shortfall.
- At tier 0, the coupon is a cost to the stakers at the cap study's flow and the target client's
  flow. At those flows, with k = 3, the notes add 0.6% to 2.0% a year to the house's income on their
  principal. At four or more times either flow, the coupon is a gain to the stakers. At tier 0 and k
  = 3, the notes add 17% to 65% at four times either flow, because the exposure caps start to reject
  trades.
- The boosts are the largest that no holder profits from earning by wash trading. Holding tier 3 by
  trading costs at least $159k a year, so a holder of the whole $91.5M tranche earns no more than
  that from the boost. The boosts are computed on that principal. As the coupon accrues, a holding
  can grow past that principal. The extra coupon that a boost pays on the holding then grows with
  it.
- Suppose that a vote passes a change that is worse for holders. A cut notice of 56 days gives each
  holder 35 days after the vote is logged to ask to redeem. A redemption asked for in that time
    falls due no later than the change applies.


## Results

At k = 3, the claims start at $91.5M over a $30.5M floor. A staking period lasts one day. It
ends with the day's distribution. A held-back day is a day on which the junior equity
ends below the floor, so that the day's distribution pays nothing. Each table named below is in
`results/report.md`.

### The coupon

The study tests a grid of coupons, up to the protocol's maximum of 2,000 bps. The proposed coupon is
the largest on that grid below the first coupon that any scenario rejects. A scenario rejects a
coupon in three cases:

- the stakers keep less than 90% of the distributions that they would receive without it;
- the share of years with a run of 14 or more held-back days rises by more than 5 percentage points;
- any year impairs the notes.

| Coupon, bps | Stakers keep, worst scenario | Years with 14+ held-back days, worst scenario |
|---|---|---|
| 0 | 100.0% | 0.15% |
| 200 | 97.3% | 0.17% |
| 400 | 94.6% | 0.18% |
| **600** | **91.8%** | **0.19%** |
| 800 | 89.0% | 0.21% |
| 1,200 | 83.2% | 0.22% |
| 2,000 | 70.8% | 0.34% |

Only the stakers' test rejects any coupon on the grid. A quarter of the target client's flow at tier
0 is the worst scenario at every coupon. A flow lower than every flow that the study runs would
therefore lower the coupon that the stakers' test allows.

The coupon paid is $5.6M in the first year, whatever the flow, because the claims are $91.5M at the
start and grow with the coupon. The stakers bear four fifths of it, $4.5M, and the operator in
office, who runs the trading server, bears the rest. Over the scenarios the stakers keep between
91.8% and 99.7% of their distributions at 600 bps.

The coupon seldom holds the junior equity below the floor, because the house's days are almost
always positive. At the target client's flow at tier 0, the house earns $0.76M a day on average, and
the coupon accrues $15k a day. The held-back days are the house's own losing days, 1.4% of days with
no coupon and 1.5% with one. The scenario without hedged farming has the most, 13.6% of days with no
coupon and 14.9% with one, and its longest run of held-back days is 20 days.

After a quiet stretch with no trading income the junior equity falls short of the floor by the
coupon accrued, and the next income closes the gap. Ninety quiet days leave a shortfall of $1.4M,
4.5% of the floor. The shortfall closes in 2 to 4 days at the target client's flow at tier 0, and in
9 to 16 days at a quarter of it. A year of quiet leaves a shortfall of $5.7M. That shortfall closes
in 8 to 15 days at the target flow, and in 36 to 67 days at a quarter of it.

### The stakers and the notes

The stakers share four fifths of each distribution, and the operator in office is paid a fifth. At
the same flow, with the notes at k = 3, a year of results with no coupon and with a coupon of 600
bps is:

| Scenario | Stakers a year, no coupon | Coupon paid | Stakers a year, with the coupon | Coupon as a share of the coupon plus the stakers' distributions with it |
|---|---|---|---|---|
| Cap study's flow, tier 0 | $575.9M | $5.6M | $571.5M | 1.0% |
| Target client, tier 0 | $219.1M | $5.6M | $214.6M | 2.5% |
| Target client, tier 3 | $588.1M | $5.6M | $583.7M | 0.9% |
| A quarter of the target client, tier 0 | $54.7M | $5.6M | $50.3M | 10.0% |
| Target client, no hedged farming, tier 0 | $93.1M | $5.6M | $88.6M | 5.9% |

The notes pay for themselves only where the exposure caps bind. At the production caps the house
rejects 0.2% to 0.8% of directional notional at the floor, so lifting the caps with the notes'
capital adds little. The notes' marginal return compares the house with the floor alone and
the house with the floor and the notes. It is the extra distribution a year that the notes bring,
divided by their principal:

| Flow | Tier 0 | Tier 3 |
|---|---|---|
| Cap study's, k = 3 | 2.0% | 14% |
| Target client, k = 3 | 0.6% | 2.3% |
| Cap study's, four times, k = 3 | 65% | 700% |
| Target client, four times, k = 3 | 17% | 220% |
| Target client, ten times, k = 3 | 270% | 1,200% |

The figures at tier 3 and at four times the flow rest on 150 to 200 paths. They move by a factor of
two between values of k, so they give an order of magnitude only.

The conclusion does not depend on them. The 6% coupon is above the notes' return at tier 0, at the
cap study's flow and the target client's flow. It is below that return once flow is a few times the
target client's, which is when the caps bind. At tier 3 on the cap study's flow, the return is
already 14%. The notes stay closed in production until a vote raises k, so the stakers choose when
to open them.

### What the notes lose

In no scenario does a year impair the notes. The study's worst day for the house is a loss of $6.3M,
and its deepest junior shortfall is 29% of the floor, $8.9M. A loss to the house first uses up the
$30.5M of junior equity at the floor. Any further loss lowers the notes' value, as below at k = 3:

| Loss to the house | Loss to the notes | A note's value |
|---|---|---|
| $30.5M | 0.0% | 100.0% |
| $45.0M | 15.8% | 84.2% |
| $61.0M | 33.3% | 66.7% |
| $91.5M | 66.7% | 33.3% |
| $122.0M | 100.0% | 0.0% |

The [launch-caps study](../launch-caps/README.md#paired-positions-across-unpriced-moves) runs an
attack from the [rogue-operator study](../rogue-operator/README.md) under the launch rules. In that
attack, pairs of positions are opened ahead of a market that the operator leaves unpriced.

A market's stress level runs from 0 to 2. The engine raises it when the market is under strain, for
example when its price moves 75 bps or more within 60 seconds. Each higher level widens the spread
that a trade pays.

Under the launch rules, the largest house loss that the launch-caps study measures for this attack
is $12.9M to $18.2M, over the four stress hours of 10 October 2025. The largest loss depends on the
volume tier of the attacking accounts, 2 or 3. It also depends on the stress level at which both
positions of each pair close when the market is priced again. That loss stays inside the junior
equity.

For a worse event, the table above gives a holder's loss. The notes then recover as the house does.

### Tier boosts

A holder may want a tier's boost without trading for its own sake. The holder can then earn the
tier's counted volume with opposite positions in two accounts that the holder controls. Each
position is held at least 60 seconds, so that neither is a round trip. The holder pays both spreads
on each leg, and the profit fee on the leg's gain. On the cheapest market, GBP-USD, that costs 0.52
bps of the volume counted.

A tier is set by the volume counted over the trailing 30 days. To keep a tier, the holder must
therefore trade the tier's volume every 30 days:

| Tier | Counted volume over 30 days | Cost a year to hold it by trading |
|---|---|---|
| 1 | $1M | $637 |
| 2 | $25M | $15,915 |
| 3 | $250M | $159,147 |

The boost is safe against farming for a holder of principal P when the extra coupon it pays on P in
a year is at most that cost. The farming's spreads and fees then pay the house at least what the
boost costs it. The largest holding is the whole tranche, so the proposed boosts are those for
$91.5M at a coupon of 600 bps, rounded down: 0, 1, 28 and 289 bps. The table shows the largest boost
that is safe for each largest holding:

| Largest holding | Tier 1 | Tier 2 | Tier 3 |
|---|---|---|---|
| The whole tranche, $91.5M | 1 | 28 | 289 |
| A quarter, $22.9M | 4 | 115 | 1,159 |
| A tenth, $9.2M | 11 | 289 | 2,898 |
| $5M | 21 | 530 | 5,304 |
| $1M | 106 | 2,652 | 10,000 |

The guarantee holds only for the terms the study runs. A vote may raise k to 5, or the coupon to its
maximum of 20%. Every vote on the notes' terms applies seven days after it is logged. A vote that
only raises the coupon helps holders. Such a vote waits for no cut notice on top of
those seven days. A vote that raises k is worse for holders. While any note is outstanding, such a
vote also waits out the cut notice.

Raising k enlarges the largest holding, and raising the coupon enlarges the extra coupon on a
holding. After either change, the proposed boosts are no longer safe against a holder of the whole
tranche:

| Terms | Tier 1 | Tier 2 | Tier 3 |
|---|---|---|---|
| k = 3 and a coupon of 600 bps, as proposed | 1 | 28 | 289 |
| k = 5 ($152.5M) and 600 bps | 0 | 17 | 173 |
| k = 3 and 2,000 bps | 0 | 8 | 86 |

A vote that raises either term should lower the boosts with it. Otherwise, a holder of most of the
tranche profits from farming tier 3. The profit is the extra coupon a year less the cost of holding
the tier.

Boosts of 1,000, 2,500 and 5,000 bps at tiers 1 to 3 have the shape of the emissions boosts. They
are worth farming above holdings of $0.1M, $1.1M and $5.3M.

The proposed boosts start small, because a boost is quicker to raise than to cut. A vote that only
raises a boost applies seven days after it is logged. While any note is outstanding, a vote that
cuts a boost also waits out the cut notice. The boosts can therefore be
raised once the tranche is spread over many holders and no single holding is large.

If every holder were at tier 3, the boosts would cost the stakers $159k a year. That is 0.07% of
their distributions at the target client's flow at tier 0.

### The cut notice

A passed vote applies seven days after it is logged. While any note is outstanding, a change that is
worse for holders then waits out the cut notice. It never takes effect before the last redemption
already queued is due. A redemption is due 28 days after it is asked for. A redemption asked for
within `7 + cut - 28` days of the vote being logged therefore falls due no later than the change
applies. Here `cut` is the cut notice in days.

The redemption is paid once house cash covers it, after the redemptions queued before it.

| Cut notice | Days to ask after the vote is logged | Shortfall if the house earns nothing meanwhile |
|---|---|---|
| 35 days | 14 | 2.1% of the floor |
| 42 days | 21 | 2.4% |
| **56 days** | **35** | **3.1%** |
| 90 days | 69 | 4.8% |
| 180 days | 159 | 9.4% |

The proposed 56 days leaves a holder five weeks. That is longer than the 28-day cooldown that a
staker needs to unstake. It also allows a month between checks of a position, with a week to spare.

The cost to the stakers of waiting is small. Suppose the house earned nothing for the 63 days from
the vote being logged to the change applying. The coupon would then hold the junior equity $1.0M
under the floor. That is 3.1% of the floor.

The longest run of held-back days in the study, 20 days, is shorter than the notice. A vote called
by a dip would therefore apply after the dip had healed.

## Method

The results were computed at commit
[66a44ebc7](https://github.com/monkey-trading/engine/commit/66a44ebc7), at protocol version V96
([version list](../../crates/core/src/protocol/versions.rs)). The notes need protocol version V95 or
later.

### The house

`run.py sim` runs the cap calibration's hourly house model through `research/launch-caps`. The
launch-caps study's code prices every fill through the genesis's spread bands, at a volume tier's
best-price size, and charges the launch fee curve.

`run.py sim` runs at both ends of the tier range, as the launch-caps study does:

- every account at tier 0, like a new wallet. Such an account pays the most spread, and may take at
  most 20 times leverage.
- every account at tier 3. Such an account pays the least spread, and may take the market's own
  leverage.

The simulation runs on the cap study's flow and on the target client's. Its sensitivities are these,
each at both tiers:

- a quarter of the target client's flow;
- no hedged farming;
- doubled volatility;
- one client direction for all markets;
- four and ten times the flow.

Each level of gross capital that the simulation gives the house is called a lane. A lane at
coverage k opens with the liquidity floor of junior
equity and k times the floor in notes, so the lanes are $30.5M, $61M, $122M and $183M. Every lane
trades the same paths under the genesis's exposure caps. Each cap is the larger of a share of NAV
and a dollar floor, so the notes lift the caps through NAV, as the engine reads them.

Two kinds of run answer two questions. An unswept run keeps everything that the house earns, and
records each day's NAV. A day's change in NAV is the house's result that day.

A swept run distributes the NAV above each lane's capital at the end of every day, as the engine
does at the end of each staking period. It gives the income that a lane distributes, and the flow
that its caps reject.

The 90-day gain of an unswept run matches the swept run's distribution. For example, it is $68M over
90 days, against $277M a year, at the target client's flow at tier 0. That checks that the unswept
run's growing NAV does not loosen the caps materially.

### The tranche

`coupon/tranche.py` carries the notes through the house's days with the engine's rules, in the
engine's order. Each day the coupon accrues into the claims, which compound. Then the day's
distribution pays out the junior equity above the floor:

```
junior = junior + result - coupon accrued
paid   = max(junior - floor, 0)
junior = junior - paid
```

A note is worth `min(1, max(0, NAV) / claims)`. A note therefore loses value only when the junior
equity is negative. It then loses the shortfall as a share of the claims. The tranche starts at the
floor with every claim outstanding. That is the worst case for the coupon, because the coupon is
then paid on every claim from the first day. Each chained year joins four 90-day paths, drawn at
random from a run's paths. The study builds 20,000 chained years from each run.

The run records each path's lowest hourly NAV once. The study therefore measures how far that hourly
low fell below the path's lowest end-of-day NAV. It subtracts that fall from the path's deepest
junior equity. That is an allowance
for an intraday fall, not a bound on one. A fall inside a day that recovers by its close is seen
only when it is the path's lowest.

### The coupon, the boosts and the cut notice

`coupon/propose.py` states each rule. The coupon is the largest on the grid at which three things
hold in every unswept scenario at k = 3:

- the stakers keep at least 90% of their distributions with no coupon;
- the share of years with 14 or more held-back days rises by at most 5 percentage points;
- no year impairs the notes.

`coupon/boost.py` computes the boost table for a holder of the whole tranche, at that coupon. The
cut notice is chosen to leave holders 35 days after a vote is logged to ask to redeem. With a 28-day
redemption notice, that is 56 days, which is eight weeks.

Farming costs use `calib.carrot.farming_cost_bps` from the spread calibration. The cost is a spread
on each fill, and the profit fee on the winning leg's expected gain over a 60-second hold, at the
launch fee curve.

A market's annualised volatility gives two readings of its one-second volatility. The first reading
spreads the annualised volatility over every second of the calendar year. The second reading spreads
it over the seconds when the market is open. A market that is open fewer hours moves more in each
open second, so the first reading is the smaller. The study uses the first reading, which gives the
lower farming cost.

## Data and sources

- The production genesis, `config/production-genesis.toml`, gives the markets, spread bands,
  exposure caps, volume tiers and the notes' terms.
- The liquidity floor comes from `ops/runbooks/production-deployment.toml`.
- The notes' limits and rules come from `crates/core/src/notes/`. A test checks that the limits that
  the study reads match the engine's.
- These are all read in place:
  - the cap calibration's hourly bars, flow and house model (`research/cap-calibration/`);
  - the launch pricing and the target client's flow (`research/launch-caps/`,
    `research/spread-calibration/`);
  - the farming cost of volume (`research/spread-calibration/calib/carrot.py`).
- `data/` holds each run's saved arrays and manifest and is not committed. `results/` holds the
  proposal, `report.md` with every table, and the stages' JSON.

## Limits

- **The flow is the cap study's.** Income scales with the flow, and the study's flow is a reference
  venue's, not the trading server's. The coupon rule is stated as a share of the stakers'
  distributions, so that it can be re-read at another flow. The coupon costs the stakers $4.5M a
  year. They keep 90% when their distributions with the notes and no coupon are at least $45M.
- **Few paths.** Unswept runs use 500 paths, and the sensitivity runs use 200. A chained year draws
  from these paths. A loss rarer than a few in a thousand paths is therefore not measured. The loss
  table under [What the notes lose](#what-the-notes-lose) covers such a loss.
- **NAV is measured once a day.** The tranche model measures the NAV at the end of each day. The
  hourly dip is added as an allowance, not simulated hour by hour. The worst day in the study is a
  $6.3M loss, and the deepest shortfall leaves $21.6M of junior equity. The notes would lose only
  after an intraday fall about three times the worst day's, on the deepest day.
- **House cash.** The coupon accrues at the end of each staking period, as the engine does. The
  engine's distribution at that time also needs house cash to cover it, which the model does not
  track.
- **No exits.** The claims start at k = 3 times the floor and compound. No holder
  redeems in the study. A holder who redeems lowers the
  coupon paid, and redemptions are paid from house cash, which the study does not constrain.
- **Farming is priced at the cheapest market.** The farming cost leaves out the margin that a
  farmer ties up. It also leaves out the rise in the farmer's toxicity score from the wash fills.
  The toxicity score raises a client's spread when the index tends to move in the
  client's favour after its fills. Both would raise
  the cost, so the proposed boosts are lower than the cost allows.
- **The coupon is not priced against any outside rate.** The study bounds what the stakers can pay.
  It does not say what rate attracts holders.
- **Marginal returns are noisy** at tier 3 and at higher flow, as the stakers' section says.

## Re-running

The scripts need Python 3.12 or newer. From the repository root, create a virtual environment
outside the repository and install the requirements. Then run the stages from
`research/notes-coupon`:

```shell
python3 -m venv ../notes-coupon-venv
. ../notes-coupon-venv/bin/activate
pip install -r research/notes-coupon/requirements.txt
cd research/notes-coupon
nice python -I run.py sim     # about two hours on three workers
python -I run.py tranche
python -I run.py income
python -I run.py boost
python -I run.py notice
python -I run.py report
python -I -m pytest tests
```

`sim` saves the house simulation's runs in `data/`. Four stages each write a file in `results/`:

- `tranche` writes `results/tranche.json`;
- `income` writes `results/income.json`;
- `boost` writes `results/boost.json`;
- `notice` writes `results/notice.json`.

`report` writes `results/report.md` and `results/proposal.toml`, and the tests then pass.

`sim` skips a run that `data/` already holds and `--only` limits it to runs whose names start with a
given prefix. Every stage is deterministic, and each run's manifest in `data/` names its inputs.
