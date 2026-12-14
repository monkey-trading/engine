# Watcher calibration: every table

## Chain limits and costs

Arbitrum One read at block 533297970: base fee 0.020 gwei, Ethereum base fee estimate 0.006 gwei, a transaction's gas limit 32,000,000, the chain's sustained 7,000,000 gas a second, ETH-USD $1,441.43. The largest transaction data the sequencer included was 94,884 bytes.

| What | Transactions | Gas | Of it, data | At today's prices | At 10x | At 100x |
|---|---|---|---|---|---|---|
| range: 1,000 commands of 800 bytes | 10 | 16,637,700 | 778,673 | $0.48 | $4.80 | $47.96 |
| range: 1 MB of 800-byte commands | 12 | 20,785,000 | 972,063 | $0.60 | $5.99 | $59.92 |
| interval: 20 minutes at launch flow | 969 | 1,735,030,000 | 81,096,000 | $50.02 | $500.19 | $5k |
| interval: 20 minutes at 10x flow | 2928 | 5,244,940,000 | 245,149,000 | $151.20 | $2k | $15k |
| checkpoint v2 ECDSA | 1 | 167,242 | 2,820 | $0.00 | $0.05 | $0.48 |
| checkpoint v3 ECDSA | 1 | 260,278 | 2,984 | $0.01 | $0.08 | $0.75 |
| checkpoint v2 hybrid | 1 | 1,897,710 | 5,708 | $0.05 | $0.55 | $5.47 |
| checkpoint v3 hybrid | 1 | 1,990,750 | 5,872 | $0.06 | $0.57 | $5.74 |

## The window and the cap

Chance no challenge lands within the window, attack at a random time, launch flow:

| Watchers | 10 min | 15 min | 30 min | 60 min | 120 min | 240 min | 480 min |
|---|---|---|---|---|---|---|---|
| 2 watchers, 3 providers each | 5.0e-07 | 5.0e-07 | 5.0e-07 | 5.0e-07 | 5.0e-07 | 5.0e-07 | 0 |
| 3 watchers, 3 providers each | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| 1 watcher, 3 providers | 0.15% | 0.14% | 0.14% | 0.12% | 9.9e-04 | 6.2e-04 | 2.7e-04 |
| 2 watchers, one shared provider | 3.2e-04 | 2.9e-04 | 2.2e-04 | 1.4e-04 | 6.1e-05 | 2.3e-05 | 5.0e-06 |
| 3 watchers, one shared provider | 3.0e-04 | 2.8e-04 | 2.1e-04 | 1.3e-04 | 5.7e-05 | 2.2e-05 | 5.0e-06 |
| 2 watchers, a provider each | 2.0e-06 | 2.0e-06 | 1.5e-06 | 1.0e-06 | 1.0e-06 | 5.0e-07 | 5.0e-07 |

Chance no challenge lands within the window, attack as a provider's outage starts, launch flow:

| Watchers | 10 min | 15 min | 30 min | 60 min | 120 min | 240 min | 480 min |
|---|---|---|---|---|---|---|---|
| 2 watchers, 3 providers each | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| 3 watchers, 3 providers each | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| 1 watcher, 3 providers | 0.14% | 0.13% | 0.13% | 0.11% | 8.1e-04 | 5.4e-04 | 2.2e-04 |
| 2 watchers, one shared provider | 87.20% | 76.38% | 50.41% | 24.38% | 8.32% | 1.84% | 0.29% |
| 3 watchers, one shared provider | 87.20% | 76.38% | 50.41% | 24.38% | 8.32% | 1.83% | 0.28% |
| 2 watchers, a provider each | 0.18% | 0.15% | 8.5e-04 | 3.3e-04 | 1.0e-04 | 0 | 0 |

Mean take and the 99.9th percentile take per attack at a 60-minute window, launch vault:

| Watchers | Cap | Mean take | 99.9th percentile |
|---|---|---|---|
| 2 watchers, 3 providers each | 5.00% | $1.90 | $0.00 |
| 2 watchers, 3 providers each | 10.00% | $3.79 | $0.00 |
| 2 watchers, 3 providers each | 20.00% | $7.59 | $0.00 |
| 2 watchers, 3 providers each | 33.00% | $12.52 | $0.00 |
| 3 watchers, 3 providers each | 5.00% | $0.00 | $0.00 |
| 3 watchers, 3 providers each | 10.00% | $0.00 | $0.00 |
| 3 watchers, 3 providers each | 20.00% | $0.00 | $0.00 |
| 3 watchers, 3 providers each | 33.00% | $0.00 | $0.00 |
| 1 watcher, 3 providers | 5.00% | $7k | $3.79M |
| 1 watcher, 3 providers | 10.00% | $11k | $7.59M |
| 1 watcher, 3 providers | 20.00% | $20k | $15.17M |
| 1 watcher, 3 providers | 33.00% | $32k | $25.03M |
| 2 watchers, one shared provider | 5.00% | $549.99 | $0.00 |
| 2 watchers, one shared provider | 10.00% | $1k | $0.00 |
| 2 watchers, one shared provider | 20.00% | $2k | $0.00 |
| 2 watchers, one shared provider | 33.00% | $3k | $0.00 |
| 3 watchers, one shared provider | 5.00% | $563.26 | $0.00 |
| 3 watchers, one shared provider | 10.00% | $1k | $0.00 |
| 3 watchers, one shared provider | 20.00% | $2k | $0.00 |
| 3 watchers, one shared provider | 33.00% | $3k | $0.00 |
| 2 watchers, a provider each | 5.00% | $3.79 | $0.00 |
| 2 watchers, a provider each | 10.00% | $7.59 | $0.00 |
| 2 watchers, a provider each | 20.00% | $15.17 | $0.00 |
| 2 watchers, a provider each | 33.00% | $25.03 | $0.00 |

Honest withdrawals the cap holds for a day, over the reference venue's full days:

| Cap a day | Days it binds | Withdrawn dollars that wait |
|---|---|---|
| 5.00% | 100.00% | 81.72% |
| 10.00% | 90.00% | 63.57% |
| 20.00% | 80.00% | 32.04% |
| 33.00% | 20.00% | 15.32% |
| 50.00% | 10.00% | 8.53% |

## Bonds

| Kind | Hold |
|---|---|
| availability | 0.01 h |
| price | 24.00 h |
| replay | 15.07 h |

What one hold of an honest checkpoint costs at launch flow:

| Kind | Distributions | Flow lost while held | Withdrawals held | Users' time value | House | Interim bond |
|---|---|---|---|---|---|---|
| availability | low | 10.00% | $10k | $0.00 | $47.22 | $5k |
| price | low | 10.00% | $16.30M | $2k | $76k | $25k |
| replay | low | 10.00% | $10.23M | $879.99 | $47k | $25k |
| availability | low | 25.00% | $10k | $0.00 | $118.06 | $5k |
| price | low | 25.00% | $16.30M | $2k | $189k | $25k |
| replay | low | 25.00% | $10.23M | $879.99 | $119k | $25k |
| availability | low | 50.00% | $10k | $0.00 | $236.11 | $5k |
| price | low | 50.00% | $16.30M | $2k | $378k | $25k |
| replay | low | 50.00% | $10.23M | $879.99 | $237k | $25k |
| availability | high | 10.00% | $10k | $0.00 | $380.56 | $5k |
| price | high | 10.00% | $16.30M | $2k | $609k | $25k |
| replay | high | 10.00% | $10.23M | $879.99 | $382k | $25k |
| availability | high | 25.00% | $10k | $0.00 | $951.39 | $5k |
| price | high | 25.00% | $16.30M | $2k | $1.52M | $25k |
| replay | high | 25.00% | $10.23M | $879.99 | $956k | $25k |
| availability | high | 50.00% | $10k | $0.00 | $2k | $5k |
| price | high | 50.00% | $16.30M | $2k | $3.04M | $25k |
| replay | high | 50.00% | $10.23M | $879.99 | $1.91M | $25k |

The longest hold a griefer buys, each kind's bond doubling after every loss:

| Bonds | Budget | Votes end without quorum | Largest multiple | Hours held | Spent |
|---|---|---|---|---|---|
| interim | $100k | False | inf | 63 | $100k |
| interim | $100k | False | 32 | 63 | $100k |
| interim | $100k | False | 8 | 63 | $100k |
| interim | $100k | True | inf | 111 | $100k |
| interim | $100k | True | 32 | 111 | $100k |
| interim | $100k | True | 8 | 111 | $100k |
| interim | $1.00M | False | inf | 156 | $750k |
| interim | $1.00M | False | 32 | 156 | $750k |
| interim | $1.00M | False | 8 | 189 | $950k |
| interim | $1.00M | True | inf | 204 | $690k |
| interim | $1.00M | True | 32 | 261 | $970k |
| interim | $1.00M | True | 8 | 639 | $980k |
| interim | $10.00M | False | inf | 297 | $9.55M |
| interim | $10.00M | False | 32 | 435 | $9.55M |
| interim | $10.00M | False | 8 | 1,269 | $9.95M |
| interim | $10.00M | True | inf | 345 | $8.29M |
| interim | $10.00M | True | 32 | 1,605 | $9.93M |
| interim | $10.00M | True | 8 | 6,039 | $9.98M |
| interim | $100.00M | False | inf | 415 | $76.78M |
| interim | $100.00M | False | 32 | 3,147 | $99.95M |
| interim | $100.00M | False | 8 | 12,069 | $99.95M |
| interim | $100.00M | True | inf | 478 | $92.17M |
| interim | $100.00M | True | 32 | 15,093 | $99.85M |
| interim | $100.00M | True | 8 | 60,039 | $99.98M |
| proposed | $100k | False | inf | 15 | $50k |
| proposed | $100k | False | 32 | 15 | $50k |
| proposed | $100k | False | 8 | 15 | $50k |
| proposed | $100k | True | inf | 39 | $100k |
| proposed | $100k | True | 32 | 39 | $100k |
| proposed | $100k | True | 8 | 39 | $100k |
| proposed | $1.00M | False | inf | 93 | $650k |
| proposed | $1.00M | False | 32 | 93 | $650k |
| proposed | $1.00M | False | 8 | 93 | $650k |
| proposed | $1.00M | True | inf | 117 | $700k |
| proposed | $1.00M | True | 32 | 117 | $700k |
| proposed | $1.00M | True | 8 | 117 | $700k |
| proposed | $10.00M | False | inf | 234 | $9.45M |
| proposed | $10.00M | False | 32 | 241 | $9.45M |
| proposed | $10.00M | False | 8 | 449 | $9.85M |
| proposed | $10.00M | True | inf | 258 | $9.50M |
| proposed | $10.00M | True | 32 | 291 | $9.50M |
| proposed | $10.00M | True | 8 | 669 | $9.90M |
| proposed | $100.00M | False | inf | 352 | $76.69M |
| proposed | $100.00M | False | 32 | 1,084 | $99.05M |
| proposed | $100.00M | False | 8 | 3,839 | $99.85M |
| proposed | $100.00M | True | inf | 376 | $76.73M |
| proposed | $100.00M | True | 32 | 1,635 | $99.10M |
| proposed | $100.00M | True | 8 | 6,069 | $99.90M |

What raising a kind's bond costs before an attack:

| Kind | Multiple | Cost | Bond an honest challenger then posts |
|---|---|---|---|
| availability | 8 | $35k | $40k |
| availability | 32 | $155k | $160k |
| availability | 128 | $635k | $640k |
| availability | 1024 | $5.12M | $5.12M |
| price | 8 | $175k | $200k |
| price | 32 | $775k | $800k |
| price | 128 | $3.17M | $3.20M |
| price | 1024 | $25.57M | $25.60M |
| replay | 8 | $175k | $200k |
| replay | 32 | $775k | $800k |
| replay | 128 | $3.17M | $3.20M |
| replay | 1024 | $25.57M | $25.60M |

## Watchers' rewards

A watcher's costs a year: $5k for crypto only, $11k for every class.

| Watcher | Faults a year | Watchers racing | Break-even reward a fault | Self-bond at $0.01 a MONKEY |
|---|---|---|---|---|
| crypto only | 0 | 1 | never | never |
| crypto only | 0 | 3 | never | never |
| crypto only | 0 | 10 | never | never |
| crypto only | 0.1 | 1 | $52k | 5,150,000 |
| crypto only | 0.1 | 3 | $154k | 15,450,000 |
| crypto only | 0.1 | 10 | $515k | 51,500,000 |
| crypto only | 0.5 | 1 | $10k | 1,030,000 |
| crypto only | 0.5 | 3 | $31k | 3,090,000 |
| crypto only | 0.5 | 10 | $103k | 10,300,000 |
| crypto only | 1 | 1 | $5k | 515,000 |
| crypto only | 1 | 3 | $15k | 1,545,000 |
| crypto only | 1 | 10 | $52k | 5,150,000 |
| crypto only | 4 | 1 | $1k | 128,750 |
| crypto only | 4 | 3 | $4k | 386,250 |
| crypto only | 4 | 10 | $13k | 1,287,500 |
| every class | 0 | 1 | never | never |
| every class | 0 | 3 | never | never |
| every class | 0 | 10 | never | never |
| every class | 0.1 | 1 | $106k | 10,550,000 |
| every class | 0.1 | 3 | $316k | 31,650,000 |
| every class | 0.1 | 10 | $1.05M | 105,500,000 |
| every class | 0.5 | 1 | $21k | 2,110,000 |
| every class | 0.5 | 3 | $63k | 6,330,000 |
| every class | 0.5 | 10 | $211k | 21,100,000 |
| every class | 1 | 1 | $11k | 1,055,000 |
| every class | 1 | 3 | $32k | 3,165,000 |
| every class | 1 | 10 | $106k | 10,550,000 |
| every class | 4 | 1 | $3k | 263,750 |
| every class | 4 | 3 | $8k | 791,250 |
| every class | 4 | 10 | $26k | 2,637,500 |

## The vote

Staked value at which keeping a false checkpoint costs more than the vault ($75.86M), launch flow, the pool a tenth of the staked value, MONKEY falling by half:

| Rules | Owner's share | Others voting | Weight to block | Atomistic bribes | Bribes that count the fall |
|---|---|---|---|---|---|
| majority 1/2, quorum 20% | 0 | 10.00% | 0 | never | never |
| majority 1/2, quorum 20% | 0 | 30.00% | 30.00% | $25.29B | $495.82M |
| majority 1/2, quorum 20% | 25.00% | 10.00% | 32.50% | $23.34B | $457.68M |
| majority 1/2, quorum 20% | 25.00% | 30.00% | 47.50% | $15.97B | $313.15M |
| majority 1/2, quorum 20% | 51.00% | 10.00% | 55.90% | any | any |
| majority 1/2, quorum 20% | 51.00% | 30.00% | 65.70% | any | any |
| majority 2/3, quorum 20% | 0 | 10.00% | 0 | never | never |
| majority 2/3, quorum 20% | 0 | 30.00% | 15.00% | $50.57B | $991.63M |
| majority 2/3, quorum 20% | 25.00% | 10.00% | 16.25% | $46.68B | $915.35M |
| majority 2/3, quorum 20% | 25.00% | 30.00% | 23.75% | $31.94B | $626.29M |
| majority 2/3, quorum 20% | 51.00% | 10.00% | 27.95% | $27.14B | $532.18M |
| majority 2/3, quorum 20% | 51.00% | 30.00% | 32.85% | $23.09B | $452.80M |
| majority 1/2, quorum 10% | 0 | 10.00% | 10.00% | $75.86B | $1.49B |
| majority 1/2, quorum 10% | 0 | 30.00% | 30.00% | $25.29B | $495.82M |
| majority 1/2, quorum 10% | 25.00% | 10.00% | 32.50% | $23.34B | $457.68M |
| majority 1/2, quorum 10% | 25.00% | 30.00% | 47.50% | $15.97B | $313.15M |
| majority 1/2, quorum 10% | 51.00% | 10.00% | 55.90% | any | any |
| majority 1/2, quorum 10% | 51.00% | 30.00% | 65.70% | any | any |
| majority 1/2, quorum 30% | 0 | 10.00% | 0 | never | never |
| majority 1/2, quorum 30% | 0 | 30.00% | 30.00% | $25.29B | $495.82M |
| majority 1/2, quorum 30% | 25.00% | 10.00% | 32.50% | $23.34B | $457.68M |
| majority 1/2, quorum 30% | 25.00% | 30.00% | 47.50% | $15.97B | $313.15M |
| majority 1/2, quorum 30% | 51.00% | 10.00% | 55.90% | any | any |
| majority 1/2, quorum 30% | 51.00% | 30.00% | 65.70% | any | any |
| majority 1/2, quorum 20%, slash 25% | 0 | 10.00% | 0 | never | never |
| majority 1/2, quorum 20%, slash 25% | 0 | 30.00% | 30.00% | $10.11B | $481.65M |
| majority 1/2, quorum 20%, slash 25% | 25.00% | 10.00% | 32.50% | $9.34B | $444.60M |
| majority 1/2, quorum 20%, slash 25% | 25.00% | 30.00% | 47.50% | $6.39B | $304.20M |
| majority 1/2, quorum 20%, slash 25% | 51.00% | 10.00% | 55.90% | any | any |
| majority 1/2, quorum 20%, slash 25% | 51.00% | 30.00% | 65.70% | any | any |

Staked value at which keeping a false checkpoint costs more than the vault ($484.10M), 10x flow, the pool a tenth of the staked value, MONKEY falling by half:

| Rules | Owner's share | Others voting | Weight to block | Atomistic bribes | Bribes that count the fall |
|---|---|---|---|---|---|
| majority 1/2, quorum 20% | 0 | 10.00% | 0 | never | never |
| majority 1/2, quorum 20% | 0 | 30.00% | 30.00% | $161.37B | $3.16B |
| majority 1/2, quorum 20% | 25.00% | 10.00% | 32.50% | $148.95B | $2.92B |
| majority 1/2, quorum 20% | 25.00% | 30.00% | 47.50% | $101.92B | $2.00B |
| majority 1/2, quorum 20% | 51.00% | 10.00% | 55.90% | any | any |
| majority 1/2, quorum 20% | 51.00% | 30.00% | 65.70% | any | any |
| majority 2/3, quorum 20% | 0 | 10.00% | 0 | never | never |
| majority 2/3, quorum 20% | 0 | 30.00% | 15.00% | $322.73B | $6.33B |
| majority 2/3, quorum 20% | 25.00% | 10.00% | 16.25% | $297.91B | $5.84B |
| majority 2/3, quorum 20% | 25.00% | 30.00% | 23.75% | $203.83B | $4.00B |
| majority 2/3, quorum 20% | 51.00% | 10.00% | 27.95% | $173.20B | $3.40B |
| majority 2/3, quorum 20% | 51.00% | 30.00% | 32.85% | $147.37B | $2.89B |
| majority 1/2, quorum 10% | 0 | 10.00% | 10.00% | $484.10B | $9.49B |
| majority 1/2, quorum 10% | 0 | 30.00% | 30.00% | $161.37B | $3.16B |
| majority 1/2, quorum 10% | 25.00% | 10.00% | 32.50% | $148.95B | $2.92B |
| majority 1/2, quorum 10% | 25.00% | 30.00% | 47.50% | $101.92B | $2.00B |
| majority 1/2, quorum 10% | 51.00% | 10.00% | 55.90% | any | any |
| majority 1/2, quorum 10% | 51.00% | 30.00% | 65.70% | any | any |
| majority 1/2, quorum 30% | 0 | 10.00% | 0 | never | never |
| majority 1/2, quorum 30% | 0 | 30.00% | 30.00% | $161.37B | $3.16B |
| majority 1/2, quorum 30% | 25.00% | 10.00% | 32.50% | $148.95B | $2.92B |
| majority 1/2, quorum 30% | 25.00% | 30.00% | 47.50% | $101.92B | $2.00B |
| majority 1/2, quorum 30% | 51.00% | 10.00% | 55.90% | any | any |
| majority 1/2, quorum 30% | 51.00% | 30.00% | 65.70% | any | any |
| majority 1/2, quorum 20%, slash 25% | 0 | 10.00% | 0 | never | never |
| majority 1/2, quorum 20%, slash 25% | 0 | 30.00% | 30.00% | $64.55B | $3.07B |
| majority 1/2, quorum 20%, slash 25% | 25.00% | 10.00% | 32.50% | $59.58B | $2.84B |
| majority 1/2, quorum 20%, slash 25% | 25.00% | 30.00% | 47.50% | $40.77B | $1.94B |
| majority 1/2, quorum 20%, slash 25% | 51.00% | 10.00% | 55.90% | any | any |
| majority 1/2, quorum 20%, slash 25% | 51.00% | 30.00% | 65.70% | any | any |


## Price tolerances

Each vantage point's distance from the node's logged quotes, in bps, over every recorded hour:

| Vantage point | Market | Source | Quotes | Exact | No view | Median | 99th | 99.9th | 99.99th | Largest |
|---|---|---|---|---|---|---|---|---|---|---|
| local | BTC | coinbase | 37,334 | 45.27% | 10.58% | 0.01 | 0.75 | 1.46 | 2.94 | 4.22 |
| local | BTC | index | 27,629 | 0 | 0 | 0.21 | 2.09 | 4.05 | 4.94 | 5.01 |
| local | BTC | kraken | 48,667 | 49.49% | 15.50% | 0.01 | 1.14 | 2.09 | 3.04 | 3.18 |
| local | ETH | coinbase | 88,314 | 41.06% | 10.52% | 0.01 | 0.8 | 1.84 | 3.67 | 8.41 |
| local | ETH | index | 254,594 | 0 | 0 | 0.28 | 2.07 | 3.23 | 5.97 | 6.91 |
| local | ETH | kraken | 236,234 | 53.18% | 9.51% | 0.01 | 0.59 | 3.45 | 4.11 | 4.91 |
| local | SOL | coinbase | 24,299 | 50.58% | 13.89% | 0.01 | 1.77 | 3.53 | 9.69 | 13.16 |
| local | SOL | index | 20,238 | 0 | 0 | 0.44 | 3.09 | 7.49 | 14.46 | 17.09 |
| local | SOL | kraken | 31,087 | 55.44% | 17.54% | 0.01 | 0.88 | 2.65 | 4.42 | 4.42 |
| ovh | BTC | coinbase | 37,334 | 43.69% | 12.96% | 0.01 | 0.74 | 1.49 | 3.59 | 5.18 |
| ovh | BTC | index | 26,621 | 0 | 0 | 0.21 | 2.15 | 4.06 | 4.94 | 5.01 |
| ovh | BTC | kraken | 48,667 | 48.24% | 17.85% | 0.01 | 1.13 | 2.15 | 3.04 | 3.18 |
| ovh | ETH | coinbase | 88,314 | 40.77% | 12.91% | 0.01 | 0.77 | 2.53 | 6.35 | 9.79 |
| ovh | ETH | index | 248,318 | 0 | 0 | 0.28 | 2.06 | 3.19 | 6.04 | 6.91 |
| ovh | ETH | kraken | 236,234 | 52.34% | 10.94% | 0.01 | 0.59 | 3.21 | 4.7 | 5.5 |
| ovh | SOL | coinbase | 24,299 | 50.24% | 16.18% | 0.01 | 1.76 | 3.54 | 14.91 | 17.54 |
| ovh | SOL | index | 19,424 | 0 | 0 | 0.44 | 3.09 | 6.58 | 15.34 | 15.34 |
| ovh | SOL | kraken | 31,087 | 53.83% | 19.91% | 0.01 | 0.88 | 2.64 | 4.42 | 4.42 |

Each rule's honest distance outside the published trade range, in bps, and the windows with no trade:

| Market | Source | Rule | Quotes | Empty | 99.99th outside | Largest outside | Median room | 99th room |
|---|---|---|---|---|---|---|---|---|
| BTC | coinbase | candle 1m | 32,877 | 0 | 0.13 | 0.19 | 7.51 | 17.44 |
| BTC | coinbase | trades±10s | 32,877 | 0 | 0.15 | 0.21 | 3.85 | 10.48 |
| BTC | coinbase | trades±1s | 32,877 | 0 | 0.45 | 0.45 | 0.94 | 4.47 |
| BTC | coinbase | trades±2s | 32,877 | 0 | 0.41 | 0.45 | 1.43 | 5.87 |
| BTC | coinbase | trades±30s | 32,877 | 0 | 0.06 | 0.15 | 6.98 | 15.04 |
| BTC | coinbase | trades±5s | 32,877 | 0 | 0.18 | 0.21 | 2.51 | 8.5 |
| BTC | kraken | candle 1m | 42,607 | 0 | 2.03 | 2.03 | 6.69 | 17.33 |
| BTC | kraken | trades±10s | 42,607 | 0 | 1.05 | 1.33 | 3.57 | 9.04 |
| BTC | kraken | trades±1s | 42,607 | 6.96% | 4.11 | 4.11 | 1.08 | 5.28 |
| BTC | kraken | trades±2s | 42,607 | 1.34% | 4.11 | 4.11 | 1.44 | 6.13 |
| BTC | kraken | trades±30s | 42,607 | 0 | 0.85 | 0.88 | 6.28 | 15.11 |
| BTC | kraken | trades±5s | 42,607 | 1.4e-04 | 1.32 | 1.73 | 2.35 | 7.2 |
| ETH | coinbase | candle 1m | 76,801 | 0 | 1.91 | 2.98 | 8.34 | 19.54 |
| ETH | coinbase | trades±10s | 76,801 | 0 | 1.7 | 1.87 | 4.09 | 12.57 |
| ETH | coinbase | trades±1s | 76,801 | 11.19% | 3.64 | 5.2 | 0.94 | 4.0 |
| ETH | coinbase | trades±2s | 76,801 | 2.03% | 2.74 | 3.96 | 1.46 | 6.13 |
| ETH | coinbase | trades±30s | 76,801 | 0 | 1.05 | 1.56 | 7.84 | 16.68 |
| ETH | coinbase | trades±5s | 76,801 | 1.2e-04 | 1.88 | 2.05 | 2.67 | 9.94 |
| ETH | kraken | candle 1m | 200,277 | 0 | 3.95 | 4.34 | 7.5 | 17.35 |
| ETH | kraken | trades±10s | 200,277 | 0.43% | 5.73 | 5.97 | 3.44 | 9.65 |
| ETH | kraken | trades±1s | 200,277 | 45.85% | 6.06 | 6.65 | 0.77 | 4.79 |
| ETH | kraken | trades±2s | 200,277 | 22.03% | 6.06 | 6.65 | 0.97 | 5.92 |
| ETH | kraken | trades±30s | 200,277 | 0 | 2.78 | 3.62 | 7.03 | 13.78 |
| ETH | kraken | trades±5s | 200,277 | 3.84% | 7.66 | 8.21 | 1.91 | 7.68 |
| SOL | coinbase | candle 1m | 21,193 | 0 | 2.65 | 2.65 | 9.68 | 25.42 |
| SOL | coinbase | trades±10s | 21,193 | 0 | 2.65 | 2.65 | 5.28 | 14.98 |
| SOL | coinbase | trades±1s | 21,193 | 11.67% | 7.03 | 7.03 | 1.76 | 6.16 |
| SOL | coinbase | trades±2s | 21,193 | 2.03% | 5.28 | 6.16 | 2.64 | 7.92 |
| SOL | coinbase | trades±30s | 21,193 | 0 | 2.65 | 2.65 | 9.66 | 21.95 |
| SOL | coinbase | trades±5s | 21,193 | 0 | 2.65 | 2.65 | 3.52 | 12.3 |
| SOL | kraken | candle 1m | 26,960 | 0 | 6.15 | 6.15 | 7.93 | 20.2 |
| SOL | kraken | trades±10s | 26,960 | 0.26% | 6.17 | 6.17 | 4.39 | 14.91 |
| SOL | kraken | trades±1s | 26,960 | 53.73% | 7.03 | 7.03 | 0.89 | 8.79 |
| SOL | kraken | trades±2s | 26,960 | 30.11% | 7.04 | 7.04 | 1.76 | 10.53 |
| SOL | kraken | trades±30s | 26,960 | 0 | 5.28 | 5.28 | 7.93 | 17.56 |
| SOL | kraken | trades±5s | 26,960 | 5.03% | 9.67 | 9.67 | 2.64 | 11.43 |

Proposal: {"crypto": 7.0, "crypto_room_bps": 12.28, "crypto_rule": "trades\u00b110s"}

## A skew inside the tolerance

| Tolerance | Flow | Class | Skew | Skimming clients a day | Own round trips a day | At stress level 2 |
|---|---|---|---|---|---|---|
| interim | launch | crypto | 25.00 bps | $43.90M | $21.56M | $12.05M |
| interim | launch | fx | 5.00 bps | $24k | $0.00 | $0.00 |
| interim | launch | index | 10.00 bps | $3.55M | $658k | $0.00 |
| interim | launch | commodity | 10.00 bps | $1.59M | $0.00 | $0.00 |
| interim | launch | equity | 10.00 bps | $183k | $0.00 | $0.00 |
| interim | 10x | crypto | 25.00 bps | $439.01M | $21.56M | $12.05M |
| interim | 10x | fx | 5.00 bps | $236k | $0.00 | $0.00 |
| interim | 10x | index | 10.00 bps | $35.45M | $658k | $0.00 |
| interim | 10x | commodity | 10.00 bps | $15.88M | $0.00 | $0.00 |
| interim | 10x | equity | 10.00 bps | $1.83M | $0.00 | $0.00 |
| proposed per-quote rule | launch | crypto | 12.28 bps | $21.56M | $9.47M | $180k |
| proposed per-quote rule | launch | fx | 5.00 bps | $24k | $0.00 | $0.00 |
| proposed per-quote rule | launch | index | 10.00 bps | $3.55M | $658k | $0.00 |
| proposed per-quote rule | launch | commodity | 10.00 bps | $1.59M | $0.00 | $0.00 |
| proposed per-quote rule | launch | equity | 10.00 bps | $183k | $0.00 | $0.00 |
| proposed per-quote rule | 10x | crypto | 12.28 bps | $215.64M | $9.47M | $180k |
| proposed per-quote rule | 10x | fx | 5.00 bps | $236k | $0.00 | $0.00 |
| proposed per-quote rule | 10x | index | 10.00 bps | $35.45M | $658k | $0.00 |
| proposed per-quote rule | 10x | commodity | 10.00 bps | $15.88M | $0.00 | $0.00 |
| proposed per-quote rule | 10x | equity | 10.00 bps | $1.83M | $0.00 | $0.00 |
| hourly fill test | launch | crypto | 0.61 bps | $262k | $0.00 | $0.00 |
| hourly fill test | launch | fx | 5.00 bps | $24k | $0.00 | $0.00 |
| hourly fill test | launch | index | 10.00 bps | $3.55M | $6.63M | $0.00 |
| hourly fill test | launch | commodity | 10.00 bps | $1.59M | $0.00 | $0.00 |
| hourly fill test | launch | equity | 10.00 bps | $183k | $0.00 | $0.00 |
| hourly fill test | 10x | crypto | 0.61 bps | $2.62M | $0.00 | $0.00 |
| hourly fill test | 10x | fx | 5.00 bps | $236k | $0.00 | $0.00 |
| hourly fill test | 10x | index | 10.00 bps | $35.45M | $6.63M | $0.00 |
| hourly fill test | 10x | commodity | 10.00 bps | $15.88M | $0.00 | $0.00 |
| hourly fill test | 10x | equity | 10.00 bps | $1.83M | $0.00 | $0.00 |
