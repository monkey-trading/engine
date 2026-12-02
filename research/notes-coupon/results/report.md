# Senior notes: coupon, tier boosts and cut notice

Every value here is proposed. See `README.md` for the method.

```toml
# Proposed by research/notes-coupon for the owner's decision; not applied.
# The senior notes' coupon, tier boosts and cut notice, in the genesis's names.
[genesis.notes]
coupon_bps = 600
tier_boosts_bps = [0, 1, 28, 289]
cut_notice_ms = 4838400000 # 56 days
```

### The tranche at k = 3 and a coupon of 600 bps

| Scenario | Stakers a year, no coupon | Stakers keep | Held-back days, no coupon | Held-back days | Years with 7+ days below floor, no coupon | 7+ days | 14+ days | Longest run, days | Deepest shortfall | Years that impair the notes |
|---|---|---|---|---|---|---|---|---|---|---|
| t0 current baseline | $575.9M | 99.2% | 0.0% | 0.0% | 0.00% | 0.00% | 0.00% | 1 | 0.9% | 0.00% |
| t0 target baseline | $219.1M | 98.0% | 1.4% | 1.5% | 0.00% | 0.00% | 0.00% | 4 | 4.4% | 0.00% |
| t3 current baseline | $1,760.1M | 99.7% | 0.0% | 0.0% | 0.00% | 0.00% | 0.00% | 0 | 0.0% | 0.00% |
| t3 target baseline | $588.1M | 99.2% | 1.1% | 1.1% | 0.00% | 0.00% | 0.00% | 3 | 10.8% | 0.00% |
| t0 target flow x0.25 | $54.7M | 91.8% | 1.4% | 1.8% | 0.00% | 0.00% | 0.00% | 3 | 0.9% | 0.00% |
| t3 target flow x0.25 | $147.0M | 97.0% | 1.1% | 1.2% | 0.00% | 0.00% | 0.00% | 3 | 2.5% | 0.00% |
| t0 target no farming | $93.1M | 95.2% | 13.6% | 14.9% | 48.34% | 55.15% | 0.19% | 20 | 10.2% | 0.00% |
| t3 target no farming | $274.5M | 98.4% | 7.2% | 7.5% | 18.70% | 18.70% | 0.01% | 14 | 17.9% | 0.00% |
| t0 target vol x2 | $273.3M | 98.4% | 6.2% | 6.5% | 8.01% | 8.02% | 0.01% | 14 | 15.8% | 0.00% |
| t3 target vol x2 | $667.9M | 99.3% | 3.9% | 3.9% | 0.00% | 0.00% | 0.00% | 6 | 29.3% | 0.00% |
| t0 target one client direction | $218.6M | 98.0% | 1.7% | 1.8% | 0.00% | 0.00% | 0.00% | 4 | 5.6% | 0.00% |
| t3 target one client direction | $586.8M | 99.2% | 1.3% | 1.3% | 0.00% | 0.00% | 0.00% | 3 | 11.8% | 0.00% |

### The coupon grid at k = 3

| Coupon, bps | Stakers keep, worst scenario | Held-back days, a quarter of target flow, tier 0 | Years with 14+ days below floor, worst scenario |
|---|---|---|---|
| 0 | 100.0% | 1.4% | 0.15% |
| 200 | 97.3% | 1.5% | 0.17% |
| 400 | 94.6% | 1.6% | 0.18% |
| 600 | 91.8% | 1.8% | 0.19% |
| 800 | 89.0% | 2.0% | 0.21% |
| 1000 | 86.1% | 2.1% | 0.21% |
| 1200 | 83.2% | 2.4% | 0.22% |
| 1600 | 77.1% | 2.9% | 0.26% |
| 2000 | 70.8% | 3.8% | 0.34% |

### Notes and stakers at the same flow (k = 3, a year)

| Scenario | Stakers' distributions, no coupon | Coupon paid | Stakers' distributions, with the coupon | Coupon as a share of what stakers and notes receive |
|---|---|---|---|---|
| t0 current baseline | $575.9M | $5.6M | $571.5M | 1.0% |
| t0 target baseline | $219.1M | $5.6M | $214.6M | 2.5% |
| t3 current baseline | $1,760.1M | $5.6M | $1,755.6M | 0.3% |
| t3 target baseline | $588.1M | $5.6M | $583.7M | 0.9% |
| t0 target flow x0.25 | $54.7M | $5.6M | $50.3M | 10.0% |
| t3 target flow x0.25 | $147.0M | $5.6M | $142.5M | 3.8% |
| t0 target no farming | $93.1M | $5.6M | $88.6M | 5.9% |
| t3 target no farming | $274.5M | $5.6M | $270.0M | 2.0% |
| t0 target vol x2 | $273.3M | $5.6M | $268.8M | 2.0% |
| t3 target vol x2 | $667.9M | $5.6M | $663.4M | 0.8% |
| t0 target one client direction | $218.6M | $5.6M | $214.1M | 2.5% |
| t3 target one client direction | $586.8M | $5.6M | $582.3M | 0.9% |

### What the notes' capital adds to the house

| Scenario | Coverage | Distributed a year, no notes | Flow refused, no notes | Flow refused | Marginal return a year on the notes |
|---|---|---|---|---|---|
| t0 current baseline | k = 1 | $727.6M | 0.20% | 0.07% | 3.1% |
| t0 current baseline | k = 3 | $727.6M | 0.20% | 0.00% | 2.0% |
| t0 current baseline | k = 5 | $727.6M | 0.20% | 0.00% | 1.2% |
| t0 target baseline | k = 1 | $276.7M | 0.20% | 0.07% | 1.0% |
| t0 target baseline | k = 3 | $276.7M | 0.20% | 0.00% | 0.6% |
| t0 target baseline | k = 5 | $276.7M | 0.20% | -0.00% | 0.4% |
| t3 current baseline | k = 1 | $2,215.8M | 0.72% | 0.70% | 1.0% |
| t3 current baseline | k = 3 | $2,215.8M | 0.72% | 0.16% | 14.1% |
| t3 current baseline | k = 5 | $2,215.8M | 0.72% | 0.01% | 9.8% |
| t3 target baseline | k = 1 | $742.8M | 0.81% | 0.77% | 0.2% |
| t3 target baseline | k = 3 | $742.8M | 0.81% | 0.21% | 2.3% |
| t3 target baseline | k = 5 | $742.8M | 0.81% | 0.01% | 1.5% |
| t0 current flow x4 | k = 1 | $2,813.9M | 5.07% | 4.50% | 43.3% |
| t0 current flow x4 | k = 3 | $2,813.9M | 5.07% | 2.33% | 64.9% |
| t0 current flow x4 | k = 5 | $2,813.9M | 5.07% | 0.25% | 63.8% |
| t0 target flow x4 | k = 1 | $1,079.4M | 5.58% | 4.70% | 13.0% |
| t0 target flow x4 | k = 3 | $1,079.4M | 5.58% | 2.62% | 17.1% |
| t0 target flow x4 | k = 5 | $1,079.4M | 5.58% | 0.31% | 17.2% |
| t3 current flow x4 | k = 1 | $7,544.4M | 16.32% | 12.92% | 1022.4% |
| t3 current flow x4 | k = 3 | $7,544.4M | 16.32% | 9.89% | 704.5% |
| t3 current flow x4 | k = 5 | $7,544.4M | 16.32% | 5.74% | 673.2% |
| t3 target flow x4 | k = 1 | $2,618.8M | 18.53% | 13.71% | 389.2% |
| t3 target flow x4 | k = 3 | $2,618.8M | 18.53% | 11.00% | 216.9% |
| t3 target flow x4 | k = 5 | $2,618.8M | 18.53% | 6.44% | 197.6% |
| t0 target flow x10 | k = 1 | $2,318.8M | 20.14% | 15.11% | 499.9% |
| t0 target flow x10 | k = 3 | $2,318.8M | 20.14% | 12.50% | 269.6% |
| t0 target flow x10 | k = 5 | $2,318.8M | 20.14% | 7.83% | 233.2% |
| t3 target flow x10 | k = 1 | $5,028.7M | 37.00% | 27.50% | 2046.1% |
| t3 target flow x10 | k = 3 | $5,028.7M | 37.00% | 20.62% | 1227.7% |
| t3 target flow x10 | k = 5 | $5,028.7M | 37.00% | 16.10% | 998.6% |

### What an instantaneous loss does to the notes (k = 3, junior equity at the floor)

| Loss to the house | Loss to the notes | A note's value |
|---|---|---|
| $10.0M | 0.0% | 100.0% |
| $30.5M | 0.0% | 100.0% |
| $45.0M | 15.8% | 84.2% |
| $61.0M | 33.3% | 66.7% |
| $91.5M | 66.7% | 33.3% |
| $122.0M | 100.0% | 0.0% |

### The boost no holder of a given size profits from farming, at a coupon of 600 bps

| Largest holding guarded | Principal | Tier 0 | Tier 1 | Tier 2 | Tier 3 |
|---|---|---|---|---|---|
| whole tranche | $91.5M | 0 | 1 | 28 | 289 |
| whole tranche at k = 5 | $152.5M | 0 | 0 | 17 | 173 |
| a quarter | $22.9M | 0 | 4 | 115 | 1159 |
| a tenth | $9.2M | 0 | 11 | 289 | 2898 |
| $5M | $5.0M | 0 | 21 | 530 | 5304 |
| $1M | $1.0M | 0 | 106 | 2652 | 10000 |
| whole tranche, coupon 2,000 bps | $91.5M | 0 | 0 | 8 | 86 |

### What each tier costs to hold by farming

| Tier's counted volume | Cost a year |
|---|---|
| $1.0M a 30 days | $637 |
| $25.0M a 30 days | $15,915 |
| $250.0M a 30 days | $0.2M |

### The principal above which farming pays, for boosts of 1,000, 2,500 and 5,000 bps at tiers 1 to 3

| Boosts | Tier 1 | Tier 2 | Tier 3 |
|---|---|---|---|
| [0, 1000, 2500, 5000] | $0.1M | $1.1M | $5.3M |

### The cheapest markets to farm

| Market | First band, bps | One-second sigma, bps | Farming cost, bps of counted volume |
|---|---|---|---|
| GBP-USD | 0.4 | 0.124 | 0.523 |
| EUR-USD | 0.4 | 0.130 | 0.529 |
| USD-JPY | 0.5 | 0.166 | 0.664 |
| AUD-USD | 0.5 | 0.171 | 0.670 |
| US30 | 0.7 | 0.291 | 0.988 |
| US500 | 0.7 | 0.312 | 1.010 |

### The cut notice, redemption notice 28 days, coupon 600 bps

| Cut notice, days | Days to ask to redeem after the vote is logged | Days a coupon runs on after stakers decide | Shortfall if the house earns nothing meanwhile | Share of floor |
|---|---|---|---|---|
| 35 | 14 | 42 | $0.6M | 2.1% |
| 42 | 21 | 49 | $0.7M | 2.4% |
| 56 | 35 | 63 | $1.0M | 3.1% |
| 70 | 49 | 77 | $1.2M | 3.8% |
| 90 | 69 | 97 | $1.5M | 4.8% |
| 120 | 99 | 127 | $1.9M | 6.3% |
| 180 | 159 | 187 | $2.9M | 9.4% |

### A quiet stretch, then income again

| Quiet days | Income afterwards | Day | Daily income | Shortfall | Share of floor | Days to close it |
|---|---|---|---|---|---|---|
| 30 | target flow, tier 0 | p10 | $0.4M | $0.5M | 1.5% | 1.2 |
| 30 | target flow, tier 0 | p50 | $0.7M | $0.5M | 1.5% | 0.7 |
| 30 | a quarter of target flow, tier 0 | p10 | $0.1M | $0.5M | 1.5% | 5.3 |
| 30 | a quarter of target flow, tier 0 | p50 | $0.2M | $0.5M | 1.5% | 2.8 |
| 90 | target flow, tier 0 | p10 | $0.4M | $1.4M | 4.5% | 3.5 |
| 90 | target flow, tier 0 | p50 | $0.7M | $1.4M | 4.5% | 2.0 |
| 90 | a quarter of target flow, tier 0 | p10 | $0.1M | $1.4M | 4.5% | 15.9 |
| 90 | a quarter of target flow, tier 0 | p50 | $0.2M | $1.4M | 4.5% | 8.6 |
| 180 | target flow, tier 0 | p10 | $0.4M | $2.7M | 9.0% | 7.1 |
| 180 | target flow, tier 0 | p50 | $0.7M | $2.7M | 9.0% | 4.0 |
| 180 | a quarter of target flow, tier 0 | p10 | $0.1M | $2.7M | 9.0% | 32.1 |
| 180 | a quarter of target flow, tier 0 | p50 | $0.2M | $2.7M | 9.0% | 17.3 |
| 365 | target flow, tier 0 | p10 | $0.4M | $5.7M | 18.5% | 14.7 |
| 365 | target flow, tier 0 | p50 | $0.7M | $5.7M | 18.5% | 8.3 |
| 365 | a quarter of target flow, tier 0 | p10 | $0.1M | $5.7M | 18.5% | 66.6 |
| 365 | a quarter of target flow, tier 0 | p50 | $0.2M | $5.7M | 18.5% | 35.7 |
